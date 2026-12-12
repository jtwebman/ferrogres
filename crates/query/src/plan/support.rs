//! The planner's estimators and support functions by the symbol the
//! pg_proc row names (fmgr's lookup), never by the function's name: a
//! `LANGUAGE internal` row is the server's own function of that `prosrc`
//! ([`Rest`], the support functions matched by symbol), a `LANGUAGE C`
//! row an extension's symbol registered on the extension API
//! (`ext::planner`). Anything else (a SQL function named `eqsel` in some
//! schema) is no estimator at all.

use super::cost::{ColInfo, est_strip};
use crate::nodes::*;
use catalog::CatalogSnapshot;
use ext::planner as xp;
use storage::Oid;

/// What function `oid` runs: a built-in's symbol or an extension's.
pub(crate) enum Sym<'a> {
    Internal(&'a str),
    Ext(ext::Function),
}

pub(crate) fn sym(cat: &CatalogSnapshot, oid: Oid) -> Option<Sym<'_>> {
    let p = cat.proc(oid)?;
    if p.prolang == catalog::INTERNAL_LANGUAGE_ID {
        Some(Sym::Internal(&p.prosrc))
    } else if p.prolang == catalog::C_LANGUAGE_ID {
        cat.ext_function(p.probin.as_deref()?, &p.prosrc)
            .map(Sym::Ext)
    } else {
        None
    }
}

/// The built-in symbol of function `oid` (`""` if it is none).
pub(crate) fn internal(cat: &CatalogSnapshot, oid: Oid) -> &str {
    match sym(cat, oid) {
        Some(Sym::Internal(s)) => s,
        _ => "",
    }
}

/// An operator's restriction estimator (`oprrest`).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Rest {
    Eq,
    Neq,
    ScalarLt,
    ScalarLe,
    ScalarGt,
    ScalarGe,
    Like,
    ICLike,
    RegexEq,
    ICRegexEq,
    Prefix,
    NLike,
    ICNLike,
    RegexNe,
    ICRegexNe,
    ArrayCont,
    TsMatch,
    Matching,
    Area,
    Cont,
    Range,
    Network,
    Position,
    /// An extension's (`ext::Function::RestrictSel`).
    Ext(xp::RestrictSelFn),
    /// None, or one the planner doesn't implement: the default.
    Other,
}

// by kind (an extension's estimators all compare equal)
impl PartialEq for Rest {
    fn eq(&self, o: &Rest) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(o)
    }
}

impl Rest {
    /// One of the `scalar*sel` family.
    pub(crate) fn is_scalar_ineq(self) -> bool {
        matches!(
            self,
            Rest::ScalarLt | Rest::ScalarLe | Rest::ScalarGt | Rest::ScalarGe
        )
    }

    /// `(isgt, iseq)` of a `scalar*sel` (`scalarineqsel_wrapper`).
    pub(crate) fn ineq(self) -> (bool, bool) {
        match self {
            Rest::ScalarLt => (false, false),
            Rest::ScalarLe => (false, true),
            Rest::ScalarGt => (true, false),
            _ => (true, true),
        }
    }
}

/// The built-in restriction estimators, by symbol.
const BUILTIN_REST: &[(&str, Rest)] = &[
    ("eqsel", Rest::Eq),
    ("neqsel", Rest::Neq),
    ("scalarltsel", Rest::ScalarLt),
    ("scalarlesel", Rest::ScalarLe),
    ("scalargtsel", Rest::ScalarGt),
    ("scalargesel", Rest::ScalarGe),
    ("likesel", Rest::Like),
    ("iclikesel", Rest::ICLike),
    ("regexeqsel", Rest::RegexEq),
    ("icregexeqsel", Rest::ICRegexEq),
    ("prefixsel", Rest::Prefix),
    ("nlikesel", Rest::NLike),
    ("icnlikesel", Rest::ICNLike),
    ("regexnesel", Rest::RegexNe),
    ("icregexnesel", Rest::ICRegexNe),
    ("arraycontsel", Rest::ArrayCont),
    ("tsmatchsel", Rest::TsMatch),
    ("matchingsel", Rest::Matching),
    ("areasel", Rest::Area),
    ("contsel", Rest::Cont),
    ("rangesel", Rest::Range),
    ("networksel", Rest::Network),
    ("positionsel", Rest::Position),
];

/// Operator `opno`'s restriction estimator.
pub(crate) fn rest(cat: &CatalogSnapshot, opno: Oid) -> Rest {
    let Some(o) = cat.oper(opno) else {
        return Rest::Other;
    };
    match sym(cat, o.oprrest) {
        Some(Sym::Internal(s)) => (BUILTIN_REST.iter())
            .find(|(n, _)| *n == s)
            .map_or(Rest::Other, |(_, e)| *e),
        Some(Sym::Ext(ext::Function::RestrictSel(f))) => Rest::Ext(f),
        _ => Rest::Other,
    }
}

/// Operator `opno`'s join estimator, if an extension's (the built-in
/// ones are estimated through `oprrest`'s kind).
pub(crate) fn ext_join(cat: &CatalogSnapshot, opno: Oid) -> Option<xp::JoinSelFn> {
    match sym(cat, cat.oper(opno)?.oprjoin)? {
        Sym::Ext(ext::Function::JoinSel(f)) => Some(f),
        _ => None,
    }
}

/// Function `funcid`'s support function, if an extension's.
pub(crate) fn ext_support(
    cat: &CatalogSnapshot,
    funcid: Oid,
) -> Option<&'static dyn xp::SupportFunction> {
    match sym(cat, cat.proc(funcid)?.prosupport)? {
        Sym::Ext(ext::Function::Support(s)) => Some(s),
        _ => None,
    }
}

/// The built-in symbol of function `funcid`'s support function (`""`
/// if none).
pub(crate) fn internal_support(cat: &CatalogSnapshot, funcid: Oid) -> &str {
    cat.proc(funcid).map_or("", |p| internal(cat, p.prosupport))
}

/// `e` as an extension's estimator sees it.
pub(crate) fn arg(cat: &CatalogSnapshot, e: &Expr, col: ColInfo) -> xp::Arg {
    match est_strip(e) {
        Expr::Const(c) => xp::Arg::Const {
            typ: c.consttype,
            value: c.value.as_ref().map(ext::host::datum),
        },
        Expr::Var(v) if v.varlevelsup == 0 => match col(v) {
            Some(st) => xp::Arg::Column {
                typ: v.vartype,
                rel: v.varno as u32,
                tuples: st.tuples,
                // statistic_proc_security_check: hidden from a user
                // who may not read all rows
                stats: (!st.acl_denied)
                    .then(|| super::selfuncs::ext_stats(cat, st.relid, st.attno, st.inh))
                    .flatten(),
            },
            None => xp::Arg::Expr { typ: v.vartype },
        },
        e => xp::Arg::Expr { typ: e.typ() },
    }
}

/// An extension estimator's answer; an error counts as no answer.
/// ponytail: the planner's estimates can't fail, so an estimator's error
/// is dropped (upstream raises it); pass errors up when they can.
pub(crate) fn sel(r: ext::Result<f64>, default: f64) -> f64 {
    r.map_or(default, |s| s.clamp(0.0, 1.0))
}

/// The session as estimators and support functions see it: none (the
/// planner has none to give; GUCs read as unset).
pub(crate) fn no_cx() -> crate::funccmds::ExtCx<'static, 'static> {
    crate::funccmds::ExtCx::new(None)
}

/// [`xp::Planner`] for a call with arguments `args`.
pub(crate) struct CallPlanner<'a, 'c> {
    pub cat: &'a CatalogSnapshot,
    pub args: &'a [Expr],
    pub col: ColInfo<'a, 'c>,
    pub cpu_operator_cost: f64,
}

impl xp::Planner for CallPlanner<'_, '_> {
    fn operator_selectivity(&self, opno: Oid) -> f64 {
        super::cost::op_clause_selectivity(self.cat, opno, self.args, self.col)
    }
    fn cpu_operator_cost(&self) -> f64 {
        self.cpu_operator_cost
    }
}

/// The planner's default `cpu_operator_cost`.
pub(crate) const CPU_OPERATOR_COST: f64 = 0.0025;

/// No statistics.
pub(crate) fn no_col(_: &Var) -> Option<super::cost::ColStat<'static>> {
    None
}

/// Ask `s` about a call of `funcid` with `args`.
pub(crate) fn with_call<T>(
    cat: &CatalogSnapshot,
    funcid: Oid,
    args: &[Expr],
    collation: Oid,
    col: ColInfo,
    cpu_operator_cost: f64,
    ask: impl FnOnce(&dyn ext::Cx, &xp::Call) -> ext::Result<Option<T>>,
) -> Option<T> {
    let xargs: Vec<xp::Arg> = args.iter().map(|a| arg(cat, a, col)).collect();
    let planner = CallPlanner {
        cat,
        args,
        col,
        cpu_operator_cost,
    };
    let call = xp::Call {
        funcid,
        args: &xargs,
        collation,
        planner: &planner,
    };
    ask(&no_cx(), &call).ok().flatten()
}

/// An extension's [`xp::Expr`] as the planner's, its [`xp::Expr::Arg`]s
/// taken from `args` (`None`: an unknown operator or function, or an
/// argument out of range).
pub(crate) fn host_expr(cat: &CatalogSnapshot, x: &xp::Expr, args: &[Expr]) -> Option<Expr> {
    let all = |xs: &[xp::Expr]| -> Option<Vec<Expr>> {
        xs.iter().map(|x| host_expr(cat, x, args)).collect()
    };
    let boolean = |boolop, args| {
        Expr::Bool(BoolExpr {
            boolop,
            args,
            location: Loc(-1),
        })
    };
    use parser::ast::BoolExprType as B;
    Some(match x {
        xp::Expr::Arg(i) => args.get(*i)?.clone(),
        xp::Expr::Const { typ, value } => Expr::Const(Const {
            consttype: *typ,
            consttypmod: -1,
            constcollid: cat.typ(*typ).map_or(0, |t| t.typcollation),
            constlen: cat.typ(*typ)?.typlen,
            value: value.clone().map(ext::host::host_datum),
            location: Loc(-1),
        }),
        xp::Expr::Op { opno, args: a } => {
            let o = cat.oper(*opno)?;
            let a = all(a)?;
            let coll = a.iter().map(|e| e.collation()).find(|c| *c != 0);
            Expr::Op(OpExpr {
                kind: OpKind::Op,
                opno: *opno,
                opfuncid: o.oprcode,
                opresulttype: o.oprresult,
                opretset: false,
                opcollid: 0,
                inputcollid: coll.unwrap_or(0),
                args: a,
                location: Loc(-1),
            })
        }
        xp::Expr::Func { funcid, args: a } => {
            let p = cat.proc(*funcid)?;
            let a = all(a)?;
            let coll = a.iter().map(|e| e.collation()).find(|c| *c != 0);
            Expr::Func(FuncExpr {
                funcid: *funcid,
                funcresulttype: p.prorettype,
                funcretset: p.proretset,
                funcvariadic: false,
                funcformat: Default::default(),
                funccollid: 0,
                inputcollid: coll.unwrap_or(0),
                args: a,
                location: Loc(-1),
                syn: Default::default(),
            })
        }
        xp::Expr::And(xs) => boolean(B::And, all(xs)?),
        xp::Expr::Or(xs) => boolean(B::Or, all(xs)?),
        xp::Expr::Not(x) => boolean(B::Not, vec![host_expr(cat, x, args)?]),
    })
}
