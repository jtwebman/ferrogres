//! A partition key operator class whose support function (btree 1,
//! hash 2) is a SQL-language function: fmgr would call it; we inline its
//! body (inline.rs) and evaluate the resulting expression over built-in
//! functions with no executor context, so a [`types::Support`] can hold it
//! (the planner, DDL and tuple routing all compare bounds through one).
//!
//! ponytail: only bodies that inline to built-in calls, CASE, COALESCE,
//! AND/OR/NOT and NULL tests; a plpgsql function or a body that needs the
//! executor (volatile calls, subqueries) is "not supported yet".

use crate::nodes::*;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use parser::ast::{BoolExprType, NullTestType};
use storage::Oid;
use types::{Builtin, Datum, Support};

enum Node {
    Const(Option<Datum>),
    /// Argument `n` (0-based).
    Arg(usize),
    CaseTest,
    Call(Builtin, bool, Vec<Node>),
    Bool(BoolExprType, Vec<Node>),
    Case(Option<Box<Node>>, Vec<(Node, Node)>, Box<Node>),
    Coalesce(Vec<Node>),
    NullTest(NullTestType, Box<Node>),
}

fn compile(cat: &CatalogSnapshot, e: &Expr) -> Option<Node> {
    let all = |args: &[Expr]| args.iter().map(|a| compile(cat, a)).collect::<Option<Vec<_>>>();
    Some(match e {
        Expr::Const(c) => Node::Const(c.value.clone()),
        Expr::Param(p) if p.paramkind == ParamKind::Extern => Node::Arg(p.paramid - 1),
        Expr::CaseTest(_) => Node::CaseTest,
        Expr::Func(f) if !f.funcretset => {
            let strict = cat.proc(f.funcid)?.proisstrict;
            Node::Call(cat.builtin(f.funcid)?, strict, all(&f.args)?)
        }
        Expr::Op(o) if o.kind == OpKind::Op && !o.opretset => {
            let strict = cat.proc(o.opfuncid)?.proisstrict;
            Node::Call(cat.builtin(o.opfuncid)?, strict, all(&o.args)?)
        }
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

fn eval(n: &Node, args: &[Datum], case: &Option<Datum>) -> Result<Option<Datum>> {
    Ok(match n {
        Node::Const(v) => v.clone(),
        Node::Arg(i) => args.get(*i).cloned(),
        Node::CaseTest => case.clone(),
        Node::Call(f, strict, a) => {
            let mut vals = Vec::with_capacity(a.len());
            for x in a {
                match eval(x, args, case)? {
                    Some(v) => vals.push(v),
                    None if *strict => return Ok(None),
                    // a non-strict built-in with a NULL argument
                    None => return Ok(None),
                }
            }
            Some(f(&vals)?)
        }
        Node::Bool(op, a) => {
            let mut null = false;
            for x in a {
                match (eval(x, args, case)?.map(|d| d.as_bool()), op) {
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
                Some(a) => eval(a, args, case)?,
                None => None,
            };
            for (w, r) in whens {
                if eval(w, args, &c)?.is_some_and(|d| d.as_bool()) {
                    return eval(r, args, &c);
                }
            }
            eval(def, args, &c)?
        }
        Node::Coalesce(a) => {
            for x in a {
                if let Some(v) = eval(x, args, case)? {
                    return Ok(Some(v));
                }
            }
            None
        }
        Node::NullTest(t, a) => {
            let isnull = eval(a, args, case)?.is_none();
            Some(Datum::from_bool(isnull == (*t == NullTestType::IsNull)))
        }
    })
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
    let args = (p.proargtypes.iter().enumerate())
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
    let mut call = Expr::Func(FuncExpr {
        funcid: proc,
        funcresulttype: p.prorettype,
        funcretset: false,
        funcvariadic: false,
        funcformat: parser::ast::CoercionForm::ExplicitCall,
        funccollid: 0,
        inputcollid: 0,
        args,
        location: Loc(-1),
    });
    crate::inline::inline_one(cat, &sp, &dt, &mut call)?;
    if matches!(&call, Expr::Func(f) if f.funcid == proc) {
        return Ok(None);
    }
    let Some(node) = compile(cat, &call) else {
        return Ok(None);
    };
    Ok(Some(Support::new(move |a| {
        eval(&node, a, &None)?.ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "function %u returned NULL", proc
            )
        })
    })))
}
