//! Expression evaluation: src/backend/executor/execExpr.c (compile an
//! [`Expr`] against its input row layout) and execExprInterp.c (evaluate).

use super::funcs::{FnCx, Native, ScalarFn, SetFn};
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
    /// A function from [`super::funcs`].
    Native(Box<NativeCall>),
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
    /// GREATEST (`greatest`) or LEAST over the type's btree comparison.
    MinMax {
        cmp: Builtin,
        greatest: bool,
        args: Vec<ExprState>,
    },
    NullTest(Box<ExprState>, bool),
    BoolTest(Box<ExprState>, BoolTestType),
}

/// A call of a [`super::funcs`] function.
pub struct NativeCall {
    pub f: ScalarFn,
    pub strict: bool,
    pub args: Vec<ExprState>,
    pub argtypes: Vec<Oid>,
    pub variadic: bool,
}

/// A compiled set-returning (or record-returning) call: ProjectSet and
/// FunctionScan run these.
pub struct SetCall {
    pub f: SetFn,
    pub strict: bool,
    pub args: Vec<ExprState>,
    pub argtypes: Vec<Oid>,
    pub variadic: bool,
}

impl SetCall {
    /// Start the call on `row`: its rows (none if strict and an argument
    /// is NULL).
    pub fn start(&self, row: &[Option<Datum>], io: &IoCx) -> Result<super::funcs::Rows> {
        let vals = self
            .args
            .iter()
            .map(|a| a.eval(row, io, None))
            .collect::<Result<Vec<_>>>()?;
        if self.strict && vals.iter().any(Option::is_none) {
            return Ok(Box::new(std::iter::empty()));
        }
        let cx = FnCx {
            io,
            argtypes: &self.argtypes,
            variadic: self.variadic,
        };
        (self.f)(&cx, &vals)
    }
}

/// How a function runs.
pub enum Impl {
    Builtin(Builtin),
    Native(Native),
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
pub fn implementation(cat: &CatalogSnapshot, funcid: Oid) -> Result<(Impl, bool)> {
    let p = cat.proc(funcid).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for function %u", funcid
        )
    })?;
    let f = match cat.builtin(funcid).or_else(|| local_builtin(&p.prosrc)) {
        Some(f) => Impl::Builtin(f),
        None => match super::funcs::native(&p.prosrc) {
            Some(n) if p.prolang == catalog::INTERNAL_LANGUAGE_ID => Impl::Native(n),
            _ => {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "function %s is not implemented yet", &p.proname
                ));
            }
        },
    };
    Ok((f, p.proisstrict))
}

/// A strict [`types::Builtin`] function `funcid` (operators, sort and
/// aggregate support functions) and whether it's strict.
pub fn function(cat: &CatalogSnapshot, funcid: Oid) -> Result<(Builtin, bool)> {
    match implementation(cat, funcid)? {
        (Impl::Builtin(f), strict) => Ok((f, strict)),
        _ => Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "function %s is not implemented yet",
            cat.proc(funcid).map_or("", |p| p.proname.as_str())
        )),
    }
}

/// The arguments of a call, defaults added, compiled, and their types.
fn call_args(
    cat: &CatalogSnapshot,
    f: &FuncExpr,
    layout: &Layout,
) -> Result<(Vec<ExprState>, Vec<Oid>)> {
    let mut exprs = f.args.clone();
    if cat
        .proc(f.funcid)
        .is_some_and(|p| (p.pronargs as usize) > f.args.len())
    {
        exprs.extend(function_defaults(cat, f.funcid, f.args.len())?);
    }
    let args = exprs
        .iter()
        .map(|e| compile(cat, e, layout))
        .collect::<Result<_>>()?;
    Ok((args, exprs.iter().map(Expr::typ).collect()))
}

/// Compile a set-returning function call (or one returning a record) for
/// ProjectSet or FunctionScan.
pub fn compile_set_call(cat: &CatalogSnapshot, f: &FuncExpr, layout: &Layout) -> Result<SetCall> {
    let (imp, strict) = implementation(cat, f.funcid)?;
    let (args, argtypes) = call_args(cat, f, layout)?;
    let Impl::Native(Native::Set(set)) = imp else {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "function %s is not implemented yet",
            cat.proc(f.funcid).map_or("", |p| p.proname.as_str())
        ));
    };
    Ok(SetCall {
        f: set,
        strict,
        args,
        argtypes,
        variadic: f.funcvariadic,
    })
}

/// The default btree comparison function of `typ`
/// (`TYPECACHE_CMP_PROC`).
fn type_cmp(cat: &CatalogSnapshot, typ: Oid) -> Result<Builtin> {
    let opc = cat
        .default_opclass(typ, crate::analyze::BTREE_AM_OID)?
        .and_then(|o| cat.opclass(o));
    let proc = opc.and_then(|o| cat.amproc(o.opcfamily, o.opcintype, o.opcintype, 1));
    match proc {
        Some(p) => Ok(function(cat, p.amproc)?.0),
        None => Err(error!(
            sqlstate::UNDEFINED_FUNCTION,
            "could not identify a comparison function for type %s",
            cat.typ(typ).map_or(String::new(), |t| t.typname.clone())
        )),
    }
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
            if f.funcretset {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "set-valued function called in context that cannot accept a set"
                ));
            }
            let (imp, strict) = implementation(cat, f.funcid)?;
            let (args, argtypes) = call_args(cat, f, layout)?;
            match imp {
                Impl::Builtin(func) => ExprState::Func {
                    f: func,
                    strict,
                    args,
                },
                Impl::Native(Native::Scalar(func)) => ExprState::Native(Box::new(NativeCall {
                    f: func,
                    strict,
                    args,
                    argtypes,
                    variadic: f.funcvariadic,
                })),
                Impl::Native(Native::Set(_)) => {
                    return Err(crate::analyze::not_supported(
                        "functions returning records outside FROM",
                    ));
                }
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
        Expr::MinMax(m) => ExprState::MinMax {
            cmp: type_cmp(cat, m.minmaxtype)?,
            greatest: m.op == parser::ast::MinMaxOp::IsGreatest,
            args: all(&m.args)?,
        },
        Expr::Array(_) | Expr::ArrayCoerce(_) => {
            return Err(crate::analyze::not_supported("array values"));
        }
        Expr::CoerceToDomain(_) | Expr::CoerceToDomainValue(_) => {
            return Err(crate::analyze::not_supported("domains"));
        }
        Expr::SqlValueFunction(f) => match super::funcs::sql_value_function(f.op) {
            Some(func) => ExprState::Native(Box::new(NativeCall {
                f: func,
                strict: false,
                args: Vec::new(),
                argtypes: Vec::new(),
                variadic: false,
            })),
            None => return Err(crate::analyze::not_supported("this SQL function")),
        },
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
            ExprState::Native(n) => {
                let mut vals = Vec::with_capacity(n.args.len());
                for a in &n.args {
                    let v = ev(a)?;
                    if v.is_none() && n.strict {
                        return Ok(None);
                    }
                    vals.push(v);
                }
                let cx = FnCx {
                    io,
                    argtypes: &n.argtypes,
                    variadic: n.variadic,
                };
                (n.f)(&cx, &vals)?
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
            ExprState::MinMax {
                cmp,
                greatest,
                args,
            } => {
                let mut best: Option<Datum> = None;
                for a in args {
                    let Some(v) = ev(a)? else { continue };
                    best = Some(match best {
                        Some(b) => {
                            let c = cmp(&[v.clone(), b.clone()])?.as_i32();
                            if (*greatest && c > 0) || (!*greatest && c < 0) {
                                v
                            } else {
                                b
                            }
                        }
                        None => v,
                    });
                }
                best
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
