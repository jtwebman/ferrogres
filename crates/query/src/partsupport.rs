//! A partition key operator class whose support function (btree 1,
//! hash 2) is a SQL-language function: fmgr would call it; we inline its
//! body (inline.rs) and evaluate the resulting expression over built-in
//! functions with no executor context, so a [`types::Support`] can hold it
//! (the planner, DDL and tuple routing all compare bounds through one).
//!
//! ponytail: only bodies that inline to built-in calls, CASE, COALESCE,
//! AND/OR/NOT and NULL tests; a plpgsql function or a body that needs the
//! executor (volatile calls, subqueries) is "not supported yet".

use crate::exec::expr::Impl;
use crate::nodes::*;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use parser::ast::{BoolExprType, NullTestType};
use storage::Oid;
use types::{Builtin, BuiltinCx, BuiltinFull, Datum, Support};

enum Node {
    Const(Option<Datum>),
    /// Argument `n` (0-based).
    Arg(usize),
    CaseTest,
    Call(Builtin, bool, Vec<Node>),
    CallCx(BuiltinCx, bool, Vec<Node>),
    CallFull(BuiltinFull, Vec<Node>),
    Bool(BoolExprType, Vec<Node>),
    Case(Option<Box<Node>>, Vec<(Node, Node)>, Box<Node>),
    Coalesce(Vec<Node>),
    NullTest(NullTestType, Box<Node>),
}

fn call(cat: &CatalogSnapshot, funcid: Oid, args: Vec<Node>) -> Option<Node> {
    Some(match crate::exec::expr::implementation(cat, funcid).ok()? {
        (Impl::Builtin(f), strict) => Node::Call(f, strict, args),
        (Impl::Cx(f), strict) => Node::CallCx(f, strict, args),
        (Impl::Full(f), _) => Node::CallFull(f, args),
        _ => return None,
    })
}

fn compile(cat: &CatalogSnapshot, e: &Expr) -> Option<Node> {
    let all = |args: &[Expr]| {
        args.iter()
            .map(|a| compile(cat, a))
            .collect::<Option<Vec<_>>>()
    };
    Some(match e {
        Expr::Const(c) => Node::Const(c.value.clone()),
        Expr::Param(p) if p.paramkind == ParamKind::Extern => Node::Arg(p.paramid - 1),
        Expr::CaseTest(_) => Node::CaseTest,
        Expr::Func(f) if !f.funcretset => call(cat, f.funcid, all(&f.args)?)?,
        Expr::Op(o) if o.kind == OpKind::Op && !o.opretset => call(cat, o.opfuncid, all(&o.args)?)?,
        Expr::Bool(b) => Node::Bool(b.boolop, all(&b.args)?),
        Expr::Relabel(r) => compile(cat, &r.arg)?,
        Expr::Collate(c) => compile(cat, &c.arg)?,
        Expr::Coalesce(c) => Node::Coalesce(all(&c.args)?),
        Expr::NullTest(n) if !n.argisrow => {
            Node::NullTest(n.nulltesttype, Box::new(compile(cat, &n.arg)?))
        }
        Expr::Case(c) => Node::Case(
            match &c.arg {
                Some(a) => Some(Box::new(compile(cat, a)?)),
                None => None,
            },
            c.args
                .iter()
                .map(|w| Some((compile(cat, &w.expr)?, compile(cat, &w.result)?)))
                .collect::<Option<Vec<_>>>()?,
            Box::new(compile(cat, &c.defresult)?),
        ),
        _ => return None,
    })
}

fn eval(
    n: &Node,
    args: &[Datum],
    case: &Option<Datum>,
    dt: &types::DateTimeConfig,
) -> Result<Option<Datum>> {
    Ok(match n {
        Node::Const(v) => v.clone(),
        Node::Arg(i) => args.get(*i).cloned(),
        Node::CaseTest => case.clone(),
        Node::Call(f, strict, a) => {
            let mut vals = Vec::with_capacity(a.len());
            for x in a {
                match eval(x, args, case, dt)? {
                    Some(v) => vals.push(v),
                    None if *strict => return Ok(None),
                    // a non-strict built-in with a NULL argument
                    None => return Ok(None),
                }
            }
            Some(f(&vals)?)
        }
        Node::CallCx(f, strict, a) => {
            let mut vals = Vec::with_capacity(a.len());
            for x in a {
                match eval(x, args, case, dt)? {
                    Some(v) => vals.push(v),
                    None => {
                        let _ = strict;
                        return Ok(None);
                    }
                }
            }
            Some(f(&vals, dt)?)
        }
        Node::CallFull(f, a) => {
            let mut vals = Vec::with_capacity(a.len());
            for x in a {
                vals.push(eval(x, args, case, dt)?);
            }
            f(&vals, dt)?
        }
        Node::Bool(op, a) => {
            let mut null = false;
            for x in a {
                match (eval(x, args, case, dt)?.map(|d| d.as_bool()), op) {
                    (Some(false), BoolExprType::And) => return Ok(Some(Datum::from_bool(false))),
                    (Some(true), BoolExprType::Or) => return Ok(Some(Datum::from_bool(true))),
                    (Some(b), BoolExprType::Not) => return Ok(Some(Datum::from_bool(!b))),
                    (None, BoolExprType::Not) => return Ok(None),
                    (None, _) => null = true,
                    _ => {}
                }
            }
            if null {
                None
            } else {
                Some(Datum::from_bool(*op == BoolExprType::And))
            }
        }
        Node::Case(arg, whens, def) => {
            let c = match arg {
                Some(a) => eval(a, args, case, dt)?,
                None => None,
            };
            for (w, r) in whens {
                if eval(w, args, &c, dt)?.is_some_and(|d| d.as_bool()) {
                    return eval(r, args, &c, dt);
                }
            }
            eval(def, args, &c, dt)?
        }
        Node::Coalesce(a) => {
            for x in a {
                if let Some(v) = eval(x, args, case, dt)? {
                    return Ok(Some(v));
                }
            }
            None
        }
        Node::NullTest(t, a) => {
            let isnull = eval(a, args, case, dt)?.is_none();
            Some(Datum::from_bool(isnull == (*t == NullTestType::IsNull)))
        }
    })
}

/// The btree descriptor of `index`, a user-defined opclass's comparison
/// function evaluated by [`sql_support`] (`CREATE OPERATOR CLASS ... USING
/// btree ... FUNCTION 1 my_cmp(...)`).
pub(crate) fn btree(
    cat: &CatalogSnapshot,
    c: &storage::Cluster,
    index: Oid,
) -> Result<storage::nbtree::BtIndex> {
    cat.btree_cached(c, index, &|p| sql_support(cat, p))
}

/// [`btree`] without copying it.
pub(crate) fn btree_shared(
    cat: &CatalogSnapshot,
    c: &storage::Cluster,
    index: Oid,
) -> Result<std::sync::Arc<storage::nbtree::BtIndex>> {
    cat.btree_shared(c, index, &|p| sql_support(cat, p))
}

/// The support function `proc` (a SQL function of `nargs` arguments of
/// `argtypes`) as a [`Support`], or `None` if its body isn't evaluable
/// here.
pub(crate) fn sql_support(cat: &CatalogSnapshot, proc: Oid) -> Result<Option<Support>> {
    let Some(p) = cat.proc(proc) else {
        return Ok(None);
    };
    if p.prolang != catalog::SQL_LANGUAGE_ID {
        return Ok(None);
    }
    let sp = cat.search_path("pg_catalog, public", 10, None)?;
    let dt = types::DateTimeConfig::default();
    let args: Vec<Expr> = (p.proargtypes.iter().enumerate())
        .map(|(i, &t)| {
            Expr::Param(Param {
                paramkind: ParamKind::Extern,
                paramid: i + 1,
                paramtype: t,
                paramtypmod: -1,
                paramcollid: 0,
                location: Loc(-1),
            })
        })
        .collect();
    let Some(call) = crate::inline::inline_call_lax(cat, &sp, &dt, proc, p.prorettype, &args)?
    else {
        return Ok(None);
    };
    let Some(node) = compile(cat, &call) else {
        return Ok(None);
    };
    Ok(Some(Support::new(move |a| {
        eval(&node, a, &None, &dt)?
            .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "function %u returned NULL", proc))
    })))
}
