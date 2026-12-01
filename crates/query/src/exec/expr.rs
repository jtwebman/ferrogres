//! Expression evaluation: src/backend/executor/execExpr.c (compile an
//! [`Expr`] against its input row layout) and execExprInterp.c (evaluate).

use super::typeio::{self, IoCx};
use crate::nodes::*;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use parser::ast::{BoolExprType, BoolTestType, NullTestType};
use std::collections::HashMap;
use storage::Oid;
use types::{Builtin, Datum};

pub type Row = Vec<Option<Datum>>;

/// A compiled expression (`ExprState`).
pub enum ExprState {
    Slot(usize),
    Const(Option<Datum>),
    Func {
        f: Builtin,
        strict: bool,
        args: Vec<ExprState>,
    },
    Distinct(Builtin, Box<[ExprState; 2]>),
    NullIf(Builtin, Box<[ExprState; 2]>),
    ScalarArrayOp {
        f: Builtin,
        strict: bool,
        use_or: bool,
        scalar: Box<ExprState>,
        elems: Vec<ExprState>,
    },
    And(Vec<ExprState>),
    Or(Vec<ExprState>),
    Not(Box<ExprState>),
    CoerceViaIO {
        arg: Box<ExprState>,
        from: Oid,
        to: Oid,
    },
    Case {
        arg: Option<Box<ExprState>>,
        whens: Vec<(ExprState, ExprState)>,
        def: Box<ExprState>,
    },
    CaseTest,
    Coalesce(Vec<ExprState>),
    NullTest(Box<ExprState>, bool),
    BoolTest(Box<ExprState>, BoolTestType),
}

/// Where each `(varno, attno)` sits in the input row.
pub type Layout = HashMap<(usize, i16), usize>;

pub fn layout_of(cols: &[(usize, i16)]) -> Layout {
    cols.iter().enumerate().map(|(i, &k)| (k, i)).collect()
}

/// Built-ins that live here until the types crate has them.
fn local_builtin(prosrc: &str) -> Option<Builtin> {
    // ponytail: numeric constants are literal text (analyze::make_const);
    // numeric → float is float input of that text, which is exactly
    // float8in(numeric_out(x)) for a literal. Real numeric is Phase 3.
    fn text(d: &Datum) -> String {
        String::from_utf8_lossy(d.as_bytes()).into_owned()
    }
    match prosrc {
        "numeric_float8" => Some(|a| types::float8in(&text(&a[0])).map(Datum::from_f64)),
        "numeric_float4" => Some(|a| types::float4in(&text(&a[0])).map(Datum::from_f32)),
        // Aggregate transition functions (int8.c, bool.c).
        "int8inc" | "int8inc_any" => Some(|a| {
            a[0].as_i64()
                .checked_add(1)
                .map(Datum::from_i64)
                .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "bigint out of range"))
        }),
        "booland_statefunc" => Some(|a| Ok(Datum::from_bool(a[0].as_bool() && a[1].as_bool()))),
        "boolor_statefunc" => Some(|a| Ok(Datum::from_bool(a[0].as_bool() || a[1].as_bool()))),
        _ => None,
    }
}

/// The Rust implementation of function `funcid` and whether it's strict.
pub fn function(cat: &CatalogSnapshot, funcid: Oid) -> Result<(Builtin, bool)> {
    let p = cat.proc(funcid).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for function %u", funcid
        )
    })?;
    let f = cat
        .builtin(funcid)
        .or_else(|| local_builtin(&p.prosrc))
        .ok_or_else(|| {
            error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "function %s is not implemented yet", &p.proname
            )
        })?;
    Ok((f, p.proisstrict))
}

/// The defaults for the arguments after the first `nargs` of function
/// `funcid` (`add_function_defaults`, clauses.c).
// ponytail: no recheck_cast_function_args, so a default of a polymorphic
// parameter keeps its stored type.
pub fn function_defaults(cat: &CatalogSnapshot, funcid: Oid, nargs: usize) -> Result<Vec<Expr>> {
    let p = cat.proc(funcid).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for function %u", funcid
        )
    })?;
    let defaults = match &p.proargdefaults {
        Some(s) => crate::nodes::read::string_to_list(s)?,
        None => Vec::new(),
    };
    let pronargs = p.pronargs as usize;
    match (nargs + defaults.len()).checked_sub(pronargs) {
        Some(skip) if nargs <= pronargs => Ok(defaults[skip..].to_vec()),
        _ => Err(error!(
            sqlstate::INTERNAL_ERROR,
            "not enough default arguments"
        )),
    }
}

/// `ExecInitExpr`.
pub fn compile(cat: &CatalogSnapshot, e: &Expr, layout: &Layout) -> Result<ExprState> {
    let c = |e: &Expr| compile(cat, e, layout);
    let all = |l: &[Expr]| l.iter().map(c).collect::<Result<Vec<_>>>();
    Ok(match e {
        Expr::Var(v) => ExprState::Slot(*layout.get(&(v.varno, v.varattno)).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "variable not found in subplan target list"
            )
        })?),
        Expr::Const(k) => ExprState::Const(k.value.clone()),
        Expr::Func(f) => {
            let (func, strict) = function(cat, f.funcid)?;
            let mut args = all(&f.args)?;
            if cat
                .proc(f.funcid)
                .is_some_and(|p| (p.pronargs as usize) > f.args.len())
            {
                args.extend(all(&function_defaults(cat, f.funcid, f.args.len())?)?);
            }
            ExprState::Func {
                f: func,
                strict,
                args,
            }
        }
        Expr::Op(o) => {
            let (func, strict) = function(cat, o.opfuncid)?;
            let args = all(&o.args)?;
            match o.kind {
                OpKind::Op => ExprState::Func {
                    f: func,
                    strict,
                    args,
                },
                OpKind::Distinct | OpKind::NullIf => {
                    let [a, b]: [ExprState; 2] = args.try_into().ok().unwrap();
                    if o.kind == OpKind::Distinct {
                        ExprState::Distinct(func, Box::new([a, b]))
                    } else {
                        ExprState::NullIf(func, Box::new([a, b]))
                    }
                }
            }
        }
        Expr::ScalarArrayOp(o) => {
            let (func, strict) = function(cat, o.opfuncid)?;
            let Expr::Array(a) = &o.args[1] else {
                return Err(crate::analyze::not_supported("ANY/ALL over an array value"));
            };
            ExprState::ScalarArrayOp {
                f: func,
                strict,
                use_or: o.use_or,
                scalar: Box::new(c(&o.args[0])?),
                elems: all(&a.elements)?,
            }
        }
        Expr::Bool(b) => {
            let args = all(&b.args)?;
            match b.boolop {
                BoolExprType::And => ExprState::And(args),
                BoolExprType::Or => ExprState::Or(args),
                BoolExprType::Not => ExprState::Not(Box::new(args.into_iter().next().unwrap())),
            }
        }
        Expr::Relabel(r) => c(&r.arg)?,
        Expr::CoerceViaIO(io) => ExprState::CoerceViaIO {
            arg: Box::new(c(&io.arg)?),
            from: io.arg.typ(),
            to: io.resulttype,
        },
        Expr::Case(k) => ExprState::Case {
            arg: k.arg.as_ref().map(|a| c(a)).transpose()?.map(Box::new),
            whens: k
                .args
                .iter()
                .map(|w| Ok((c(&w.expr)?, c(&w.result)?)))
                .collect::<Result<_>>()?,
            def: Box::new(c(&k.defresult)?),
        },
        Expr::CaseTest(_) => ExprState::CaseTest,
        Expr::Coalesce(k) => ExprState::Coalesce(all(&k.args)?),
        Expr::Array(_) | Expr::ArrayCoerce(_) => {
            return Err(crate::analyze::not_supported("array values"));
        }
        Expr::CoerceToDomain(_) | Expr::CoerceToDomainValue(_) => {
            return Err(crate::analyze::not_supported("domains"));
        }
        Expr::SqlValueFunction(_) => {
            return Err(crate::analyze::not_supported("this SQL function"));
        }
        Expr::NextValue(_) => return Err(crate::analyze::not_supported("sequences")),
        Expr::Aggref(_) => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "Aggref found in non-Agg plan node"
            ));
        }
        Expr::NullTest(n) => {
            ExprState::NullTest(Box::new(c(&n.arg)?), n.nulltesttype == NullTestType::IsNull)
        }
        Expr::BooleanTest(b) => ExprState::BoolTest(Box::new(c(&b.arg)?), b.booltesttype),
    })
}

impl ExprState {
    /// Evaluate against `row`; `case` is the innermost CASE's test value.
    pub fn eval(
        &self,
        row: &[Option<Datum>],
        io: &IoCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        let ev = |e: &ExprState| e.eval(row, io, case);
        Ok(match self {
            ExprState::Slot(i) => row[*i].clone(),
            ExprState::Const(v) => v.clone(),
            ExprState::Func { f, strict, args } => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    match ev(a)? {
                        Some(v) => vals.push(v),
                        None if *strict => return Ok(None),
                        None => return Err(crate::analyze::not_supported("non-strict functions")),
                    }
                }
                Some(f(&vals)?)
            }
            ExprState::Distinct(f, ab) => match (ev(&ab[0])?, ev(&ab[1])?) {
                (None, None) => Some(Datum::from_bool(false)),
                (None, _) | (_, None) => Some(Datum::from_bool(true)),
                (Some(a), Some(b)) => Some(Datum::from_bool(!f(&[a, b])?.as_bool())),
            },
            ExprState::NullIf(f, ab) => {
                let a = ev(&ab[0])?;
                let b = ev(&ab[1])?;
                match (&a, b) {
                    (Some(x), Some(y)) if f(&[x.clone(), y.clone()])?.as_bool() => None,
                    _ => a,
                }
            }
            ExprState::ScalarArrayOp {
                f,
                strict,
                use_or,
                scalar,
                elems,
            } => {
                if elems.is_empty() {
                    return Ok(Some(Datum::from_bool(!use_or)));
                }
                let s = ev(scalar)?;
                if s.is_none() && *strict {
                    return Ok(None);
                }
                let mut have_null = false;
                for e in elems {
                    let (Some(sv), Some(x)) = (&s, ev(e)?) else {
                        have_null = true;
                        continue;
                    };
                    let r = f(&[sv.clone(), x])?.as_bool();
                    if r == *use_or {
                        return Ok(Some(Datum::from_bool(r)));
                    }
                }
                if have_null {
                    None
                } else {
                    Some(Datum::from_bool(!use_or))
                }
            }
            ExprState::And(args) | ExprState::Or(args) => {
                let is_and = matches!(self, ExprState::And(_));
                let mut any_null = false;
                for a in args {
                    match ev(a)? {
                        None => any_null = true,
                        Some(v) if v.as_bool() != is_and => return Ok(Some(v)),
                        Some(_) => {}
                    }
                }
                if any_null {
                    None
                } else {
                    Some(Datum::from_bool(is_and))
                }
            }
            ExprState::Not(a) => ev(a)?.map(|v| Datum::from_bool(!v.as_bool())),
            ExprState::CoerceViaIO { arg, from, to } => match ev(arg)? {
                None => None,
                Some(v) => {
                    let s = typeio::output(io, *from, &v)?;
                    Some(typeio::input(io, *to, &s, -1)?)
                }
            },
            ExprState::Case { arg, whens, def } => {
                let test = arg.as_ref().map(|a| ev(a)).transpose()?;
                for (cond, result) in whens {
                    let c = match &test {
                        Some(t) => cond.eval(row, io, Some(t))?,
                        None => ev(cond)?,
                    };
                    if c.is_some_and(|c| c.as_bool()) {
                        return ev(result);
                    }
                }
                ev(def)?
            }
            ExprState::CaseTest => case.cloned().flatten(),
            ExprState::Coalesce(args) => {
                for a in args {
                    if let Some(v) = ev(a)? {
                        return Ok(Some(v));
                    }
                }
                None
            }
            ExprState::NullTest(a, is_null) => Some(Datum::from_bool(ev(a)?.is_none() == *is_null)),
            ExprState::BoolTest(a, t) => {
                let v = ev(a)?.map(|v| v.as_bool());
                Some(Datum::from_bool(match t {
                    BoolTestType::IsTrue => v == Some(true),
                    BoolTestType::IsNotTrue => v != Some(true),
                    BoolTestType::IsFalse => v == Some(false),
                    BoolTestType::IsNotFalse => v != Some(false),
                    BoolTestType::IsUnknown => v.is_none(),
                    BoolTestType::IsNotUnknown => v.is_some(),
                }))
            }
        })
    }
}

/// `ExecQual`: all true (NULL counts as false).
pub fn qual(q: &[ExprState], row: &[Option<Datum>], io: &IoCx) -> Result<bool> {
    for e in q {
        if !e.eval(row, io, None)?.is_some_and(|v| v.as_bool()) {
            return Ok(false);
        }
    }
    Ok(true)
}
