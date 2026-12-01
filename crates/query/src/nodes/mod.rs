//! Analyzed queries, expressions and plans, named after upstream's
//! `primnodes.h` (expressions), `parsenodes.h` (`Query`, `RangeTblEntry`,
//! `TargetEntry`, `SortGroupClause`) and `plannodes.h` (plans). Only the
//! fields we use are here; add upstream's as features need them.
//! Expressions read from and write to `nodeToString` text ([`read`],
//! [`out`]), the format of `pg_attrdef.adbin` and the other
//! `pg_node_tree` catalog columns.

pub mod out;
pub mod read;

use parser::ast::{
    BoolExprType, BoolTestType, CoercionForm, JoinType, MinMaxOp, NullTestType, SqlValueFunctionOp,
};
use storage::Oid;
use types::Datum;

/// `C_COLLATION_OID`: the collation of `name` values.
pub const C_COLLATION_OID: Oid = 950;

/// A byte offset into the query text, -1 if unknown. Compares equal to
/// every other location, like `equal()` ignoring location fields
/// (equalfuncs.c `COMPARE_LOCATION_FIELD`), so `==` on expressions works
/// the way upstream's `equal()` does.
#[derive(Clone, Copy, Debug, Default)]
pub struct Loc(pub i32);

impl PartialEq for Loc {
    fn eq(&self, _: &Loc) -> bool {
        true
    }
}

/// An expression after parse analysis (`Expr *`). Collation fields are
/// filled in by `analyze::collate` (parse_collate.c) at the end of each
/// statement's analysis; until then they are 0.
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Var(Var),
    Const(Const),
    Func(FuncExpr),
    /// `OpExpr`, `DistinctExpr` and `NullIfExpr` (same struct upstream).
    Op(OpExpr),
    ScalarArrayOp(ScalarArrayOpExpr),
    Bool(BoolExpr),
    Relabel(RelabelType),
    CoerceViaIO(CoerceViaIO),
    ArrayCoerce(ArrayCoerceExpr),
    Case(CaseExpr),
    CaseTest(CaseTestExpr),
    Coalesce(CoalesceExpr),
    MinMax(MinMaxExpr),
    Array(ArrayExpr),
    SubscriptingRef(Box<SubscriptingRef>),
    NullTest(NullTest),
    BooleanTest(BooleanTest),
    CoerceToDomain(CoerceToDomain),
    CoerceToDomainValue(CoerceToDomainValue),
    SqlValueFunction(SqlValueFunction),
    NextValue(NextValueExpr),
    Aggref(Box<Aggref>),
}

/// A column of a range table entry. `varattno` < 0 is a system column.
#[derive(Clone, Debug, PartialEq)]
pub struct Var {
    /// 1-based index into `Query.rtable`.
    pub varno: usize,
    pub varattno: i16,
    pub vartype: Oid,
    pub vartypmod: i32,
    pub varcollid: Oid,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Const {
    pub consttype: Oid,
    pub consttypmod: i32,
    pub constcollid: Oid,
    /// `typlen` (-2 for `unknown` literals, which hold the C string bytes).
    pub constlen: i16,
    /// `None` is NULL.
    pub value: Option<Datum>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FuncExpr {
    pub funcid: Oid,
    pub funcresulttype: Oid,
    pub funcretset: bool,
    pub funcvariadic: bool,
    pub funcformat: CoercionForm,
    pub funccollid: Oid,
    pub inputcollid: Oid,
    /// The arguments given; defaults are added at execution (upstream:
    /// at plan time, `expand_function_arguments`).
    pub args: Vec<Expr>,
    pub location: Loc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    Op,
    /// `IS DISTINCT FROM` (an `=` operator, result inverted, NULL-aware).
    Distinct,
    /// `NULLIF(a, b)`: `opresulttype` is the type of `a`.
    NullIf,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OpExpr {
    pub kind: OpKind,
    pub opno: Oid,
    pub opfuncid: Oid,
    pub opresulttype: Oid,
    pub opretset: bool,
    pub opcollid: Oid,
    pub inputcollid: Oid,
    pub args: Vec<Expr>,
    pub location: Loc,
}

/// `scalar op ANY/ALL (array)`; `args` = [scalar, array].
#[derive(Clone, Debug, PartialEq)]
pub struct ScalarArrayOpExpr {
    pub opno: Oid,
    pub opfuncid: Oid,
    pub use_or: bool,
    pub inputcollid: Oid,
    pub args: Vec<Expr>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoolExpr {
    pub boolop: BoolExprType,
    pub args: Vec<Expr>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RelabelType {
    pub arg: Box<Expr>,
    pub resulttype: Oid,
    pub resulttypmod: i32,
    pub resultcollid: Oid,
    pub relabelformat: CoercionForm,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CoerceViaIO {
    pub arg: Box<Expr>,
    pub resulttype: Oid,
    pub resultcollid: Oid,
    pub coerceformat: CoercionForm,
    pub location: Loc,
}

/// Apply `elemexpr` (over a `CaseTestExpr`) to each element of an array.
#[derive(Clone, Debug, PartialEq)]
pub struct ArrayCoerceExpr {
    pub arg: Box<Expr>,
    pub elemexpr: Box<Expr>,
    pub resulttype: Oid,
    pub resulttypmod: i32,
    pub resultcollid: Oid,
    pub coerceformat: CoercionForm,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CaseWhen {
    pub expr: Expr,
    pub result: Expr,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CaseExpr {
    pub casetype: Oid,
    pub casecollid: Oid,
    pub arg: Option<Box<Expr>>,
    pub args: Vec<CaseWhen>,
    pub defresult: Box<Expr>,
    pub location: Loc,
}

/// The value of `CaseExpr.arg` inside its WHEN tests (or the element in
/// `ArrayCoerceExpr.elemexpr`).
#[derive(Clone, Debug, PartialEq)]
pub struct CaseTestExpr {
    pub type_id: Oid,
    pub type_mod: i32,
    pub collation: Oid,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CoalesceExpr {
    pub coalescetype: Oid,
    pub coalescecollid: Oid,
    pub args: Vec<Expr>,
    pub location: Loc,
}

/// `GREATEST(...)` / `LEAST(...)`: NULLs are ignored.
#[derive(Clone, Debug, PartialEq)]
pub struct MinMaxExpr {
    pub minmaxtype: Oid,
    pub minmaxcollid: Oid,
    pub inputcollid: Oid,
    /// `IS_GREATEST` (0) or `IS_LEAST` (1).
    pub op: MinMaxOp,
    pub args: Vec<Expr>,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ArrayExpr {
    pub array_typeid: Oid,
    pub array_collid: Oid,
    pub element_typeid: Oid,
    pub elements: Vec<Expr>,
    pub multidims: bool,
    pub location: Loc,
}

/// `container[...]` (fetch), or with `refassgnexpr` the container with
/// those elements replaced. `reflowerindexpr` is empty unless it's a
/// slice; `None` entries are omitted slice bounds (`a[:2]`).
#[derive(Clone, Debug, PartialEq)]
pub struct SubscriptingRef {
    pub refcontainertype: Oid,
    pub refelemtype: Oid,
    pub refrestype: Oid,
    pub reftypmod: i32,
    pub refcollid: Oid,
    pub refupperindexpr: Vec<Option<Expr>>,
    pub reflowerindexpr: Vec<Option<Expr>>,
    pub refexpr: Expr,
    pub refassgnexpr: Option<Expr>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NullTest {
    pub arg: Box<Expr>,
    pub nulltesttype: NullTestType,
    pub argisrow: bool,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BooleanTest {
    pub arg: Box<Expr>,
    pub booltesttype: BoolTestType,
    pub location: Loc,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CoerceToDomain {
    pub arg: Box<Expr>,
    pub resulttype: Oid,
    pub resulttypmod: i32,
    pub resultcollid: Oid,
    pub coercionformat: CoercionForm,
    pub location: Loc,
}

/// `VALUE` in a domain's CHECK constraint.
#[derive(Clone, Debug, PartialEq)]
pub struct CoerceToDomainValue {
    pub type_id: Oid,
    pub type_mod: i32,
    pub collation: Oid,
    pub location: Loc,
}

/// `CURRENT_DATE`, `CURRENT_USER`, ...
#[derive(Clone, Debug, PartialEq)]
pub struct SqlValueFunction {
    pub op: SqlValueFunctionOp,
    pub typ: Oid,
    pub typmod: i32,
    pub location: Loc,
}

/// `nextval()` of an identity column's sequence.
#[derive(Clone, Debug, PartialEq)]
pub struct NextValueExpr {
    pub seqid: Oid,
    pub type_id: Oid,
}

/// An aggregate call (`Aggref`). `args` are the aggregated arguments as
/// a target list (resno 1..); ORDER BY expressions that aren't arguments
/// follow as junk entries. Always of the current query level (no outer
/// references yet).
#[derive(Clone, Debug, PartialEq)]
pub struct Aggref {
    pub aggfnoid: Oid,
    pub aggtype: Oid,
    pub aggcollid: Oid,
    pub inputcollid: Oid,
    /// Types of the non-junk `args`.
    pub aggargtypes: Vec<Oid>,
    pub args: Vec<TargetEntry>,
    pub aggorder: Vec<SortGroupClause>,
    pub aggdistinct: Vec<SortGroupClause>,
    /// FILTER (WHERE ...): rows where it isn't true are skipped.
    pub aggfilter: Option<Expr>,
    pub aggstar: bool,
    pub aggkind: u8,
    pub location: Loc,
}

impl Expr {
    /// `exprType` (nodeFuncs.c).
    pub fn typ(&self) -> Oid {
        match self {
            Expr::Var(v) => v.vartype,
            Expr::Const(c) => c.consttype,
            Expr::Func(f) => f.funcresulttype,
            Expr::Op(o) => o.opresulttype,
            Expr::ScalarArrayOp(_) | Expr::Bool(_) | Expr::NullTest(_) | Expr::BooleanTest(_) => {
                types::typoid::BOOL
            }
            Expr::Relabel(r) => r.resulttype,
            Expr::CoerceViaIO(c) => c.resulttype,
            Expr::ArrayCoerce(c) => c.resulttype,
            Expr::Case(c) => c.casetype,
            Expr::CaseTest(c) => c.type_id,
            Expr::Coalesce(c) => c.coalescetype,
            Expr::MinMax(m) => m.minmaxtype,
            Expr::Array(a) => a.array_typeid,
            Expr::SubscriptingRef(r) => r.refrestype,
            Expr::CoerceToDomain(c) => c.resulttype,
            Expr::CoerceToDomainValue(c) => c.type_id,
            Expr::SqlValueFunction(f) => f.typ,
            Expr::NextValue(n) => n.type_id,
            Expr::Aggref(a) => a.aggtype,
        }
    }

    /// `exprTypmod` (nodeFuncs.c), for the node kinds we have.
    pub fn typmod(&self) -> i32 {
        match self {
            Expr::Var(v) => v.vartypmod,
            Expr::Const(c) => c.consttypmod,
            // A length coercion function: (arg, int4 typmod [, bool]).
            Expr::Func(f) => match f.args.get(1) {
                Some(Expr::Const(c))
                    if matches!(
                        f.funcformat,
                        CoercionForm::ExplicitCast | CoercionForm::ImplicitCast
                    ) && c.consttype == types::typoid::INT4
                        && f.args[0].typ() == f.funcresulttype =>
                {
                    c.value.as_ref().map_or(-1, |d| d.as_i32())
                }
                _ => -1,
            },
            Expr::Relabel(r) => r.resulttypmod,
            Expr::ArrayCoerce(c) => c.resulttypmod,
            Expr::SubscriptingRef(r) => r.reftypmod,
            Expr::CaseTest(c) => c.type_mod,
            Expr::Case(c) => {
                let t = c.defresult.typmod();
                if c.defresult.typ() == c.casetype
                    && t >= 0
                    && c.args.iter().all(|w| w.result.typmod() == t)
                {
                    t
                } else {
                    -1
                }
            }
            Expr::Coalesce(CoalesceExpr { args, .. }) | Expr::MinMax(MinMaxExpr { args, .. }) => {
                let t = args[0].typmod();
                if t >= 0 && args.iter().all(|a| a.typmod() == t) {
                    t
                } else {
                    -1
                }
            }
            Expr::CoerceToDomain(c) => c.resulttypmod,
            Expr::CoerceToDomainValue(c) => c.type_mod,
            Expr::SqlValueFunction(f) => f.typmod,
            _ => -1,
        }
    }

    /// `exprCollation` (nodeFuncs.c).
    pub fn collation(&self) -> Oid {
        match self {
            Expr::Var(v) => v.varcollid,
            Expr::Const(c) => c.constcollid,
            Expr::Func(f) => f.funccollid,
            Expr::Op(o) => o.opcollid,
            Expr::ScalarArrayOp(_)
            | Expr::Bool(_)
            | Expr::NullTest(_)
            | Expr::BooleanTest(_)
            | Expr::NextValue(_) => 0,
            Expr::Relabel(r) => r.resultcollid,
            Expr::CoerceViaIO(c) => c.resultcollid,
            Expr::ArrayCoerce(c) => c.resultcollid,
            Expr::Case(c) => c.casecollid,
            Expr::CaseTest(c) => c.collation,
            Expr::Coalesce(c) => c.coalescecollid,
            Expr::MinMax(m) => m.minmaxcollid,
            Expr::Array(a) => a.array_collid,
            Expr::SubscriptingRef(r) => r.refcollid,
            Expr::CoerceToDomain(c) => c.resultcollid,
            Expr::CoerceToDomainValue(c) => c.collation,
            // Only the `name` ones have a collation.
            Expr::SqlValueFunction(f) if f.typ == types::typoid::NAME => C_COLLATION_OID,
            Expr::SqlValueFunction(_) => 0,
            Expr::Aggref(a) => a.aggcollid,
        }
    }

    /// `exprLocation` (nodeFuncs.c): the leftmost known location.
    pub fn location(&self) -> i32 {
        fn leftmost(a: i32, b: i32) -> i32 {
            if a < 0 {
                b
            } else if b < 0 {
                a
            } else {
                a.min(b)
            }
        }
        let list = |l: &[Expr]| l.iter().map(Expr::location).find(|&l| l >= 0).unwrap_or(-1);
        match self {
            Expr::Var(v) => v.location.0,
            Expr::Const(c) => c.location.0,
            Expr::Func(f) => leftmost(f.location.0, list(&f.args)),
            Expr::Op(o) => leftmost(o.location.0, list(&o.args)),
            Expr::ScalarArrayOp(o) => leftmost(o.location.0, list(&o.args)),
            Expr::Bool(b) => leftmost(b.location.0, list(&b.args)),
            Expr::Relabel(r) => leftmost(r.location.0, r.arg.location()),
            Expr::CoerceViaIO(c) => leftmost(c.location.0, c.arg.location()),
            Expr::ArrayCoerce(c) => leftmost(c.location.0, c.arg.location()),
            Expr::Case(c) => c.location.0,
            Expr::CaseTest(_) | Expr::NextValue(_) => -1,
            Expr::Coalesce(c) => c.location.0,
            Expr::MinMax(m) => m.location.0,
            Expr::Array(a) => a.location.0,
            Expr::SubscriptingRef(r) => r.refexpr.location(),
            Expr::NullTest(n) => leftmost(n.location.0, n.arg.location()),
            Expr::BooleanTest(n) => leftmost(n.location.0, n.arg.location()),
            Expr::CoerceToDomain(c) => leftmost(c.location.0, c.arg.location()),
            Expr::CoerceToDomainValue(c) => c.location.0,
            Expr::SqlValueFunction(f) => f.location.0,
            Expr::Aggref(a) => a.location.0,
        }
    }

    /// The direct sub-expressions.
    pub fn children(&self) -> Vec<&Expr> {
        match self {
            Expr::Var(_)
            | Expr::Const(_)
            | Expr::CaseTest(_)
            | Expr::CoerceToDomainValue(_)
            | Expr::SqlValueFunction(_)
            | Expr::NextValue(_) => vec![],
            Expr::Func(f) => f.args.iter().collect(),
            Expr::Op(o) => o.args.iter().collect(),
            Expr::ScalarArrayOp(o) => o.args.iter().collect(),
            Expr::Bool(b) => b.args.iter().collect(),
            Expr::Relabel(r) => vec![&r.arg],
            Expr::CoerceViaIO(c) => vec![&c.arg],
            Expr::ArrayCoerce(c) => vec![&c.arg, &c.elemexpr],
            Expr::Case(c) => {
                let mut v: Vec<&Expr> = c.arg.iter().map(|a| &**a).collect();
                for w in &c.args {
                    v.push(&w.expr);
                    v.push(&w.result);
                }
                v.push(&c.defresult);
                v
            }
            Expr::Coalesce(c) => c.args.iter().collect(),
            Expr::MinMax(m) => m.args.iter().collect(),
            Expr::Array(a) => a.elements.iter().collect(),
            Expr::SubscriptingRef(r) => r
                .refupperindexpr
                .iter()
                .chain(&r.reflowerindexpr)
                .flatten()
                .chain([&r.refexpr])
                .chain(&r.refassgnexpr)
                .collect(),
            Expr::NullTest(n) => vec![&n.arg],
            Expr::BooleanTest(n) => vec![&n.arg],
            Expr::CoerceToDomain(c) => vec![&c.arg],
            Expr::Aggref(a) => a.args.iter().map(|t| &t.expr).chain(&a.aggfilter).collect(),
        }
    }

    /// The direct sub-expressions, mutable (in [`children`](Self::children) order).
    pub fn children_mut(&mut self) -> Vec<&mut Expr> {
        match self {
            Expr::Var(_)
            | Expr::Const(_)
            | Expr::CaseTest(_)
            | Expr::CoerceToDomainValue(_)
            | Expr::SqlValueFunction(_)
            | Expr::NextValue(_) => vec![],
            Expr::Func(f) => f.args.iter_mut().collect(),
            Expr::Op(o) => o.args.iter_mut().collect(),
            Expr::ScalarArrayOp(o) => o.args.iter_mut().collect(),
            Expr::Bool(b) => b.args.iter_mut().collect(),
            Expr::Relabel(r) => vec![&mut r.arg],
            Expr::CoerceViaIO(c) => vec![&mut c.arg],
            Expr::ArrayCoerce(c) => vec![&mut c.arg, &mut c.elemexpr],
            Expr::Case(c) => {
                let mut v: Vec<&mut Expr> = c.arg.iter_mut().map(|a| &mut **a).collect();
                for w in &mut c.args {
                    v.push(&mut w.expr);
                    v.push(&mut w.result);
                }
                v.push(&mut c.defresult);
                v
            }
            Expr::Coalesce(c) => c.args.iter_mut().collect(),
            Expr::MinMax(m) => m.args.iter_mut().collect(),
            Expr::Array(a) => a.elements.iter_mut().collect(),
            Expr::SubscriptingRef(r) => {
                let r = &mut **r;
                r.refupperindexpr
                    .iter_mut()
                    .chain(&mut r.reflowerindexpr)
                    .flatten()
                    .chain([&mut r.refexpr])
                    .chain(&mut r.refassgnexpr)
                    .collect()
            }
            Expr::NullTest(n) => vec![&mut n.arg],
            Expr::BooleanTest(n) => vec![&mut n.arg],
            Expr::CoerceToDomain(c) => vec![&mut c.arg],
            Expr::Aggref(a) => {
                let a = &mut **a;
                a.args
                    .iter_mut()
                    .map(|t| &mut t.expr)
                    .chain(&mut a.aggfilter)
                    .collect()
            }
        }
    }

    /// The first aggregate call in the tree, depth first (`locate_agg_of_level`).
    pub fn first_agg(&self) -> Option<&Aggref> {
        if let Expr::Aggref(a) = self {
            return Some(a);
        }
        self.children().into_iter().find_map(Expr::first_agg)
    }

    /// Every `Var` in the tree, depth first, left to right.
    pub fn vars(&self) -> Vec<&Var> {
        let mut out = Vec::new();
        fn walk<'a>(e: &'a Expr, out: &mut Vec<&'a Var>) {
            if let Expr::Var(v) = e {
                out.push(v);
            }
            for c in e.children() {
                walk(c, out);
            }
        }
        walk(self, &mut out);
        out
    }
}

/// `CmdType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmdType {
    Select,
    Insert,
    Update,
    Delete,
}

/// A table alias with optional column aliases (`Alias`).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Alias {
    pub aliasname: String,
    pub colnames: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RteKind {
    Relation {
        relid: Oid,
        relkind: u8,
    },
    Subquery(Box<Query>),
    /// `joinaliasvars`: what each join output column is.
    Join {
        jointype: JoinType,
        aliasvars: Vec<Expr>,
    },
    Values {
        lists: Vec<Vec<Expr>>,
        coltypes: Vec<Oid>,
        coltypmods: Vec<i32>,
    },
    /// Functions in FROM (`ROWS FROM (...)` has several), each with its
    /// result column count; then the ordinality column if asked for.
    Function {
        functions: Vec<RangeTblFunction>,
        ordinality: bool,
    },
}

/// One function of a [`RteKind::Function`].
#[derive(Clone, Debug, PartialEq)]
pub struct RangeTblFunction {
    pub funcexpr: Expr,
    pub colcount: usize,
}

/// `RangeTblEntry`. `eref.colnames` has one entry per column, `""` for a
/// dropped one.
#[derive(Clone, Debug, PartialEq)]
pub struct RangeTblEntry {
    pub kind: RteKind,
    pub alias: Option<Alias>,
    pub eref: Alias,
}

/// A node of the join tree (`RangeTblRef` or `JoinExpr`).
#[derive(Clone, Debug, PartialEq)]
pub enum JoinNode {
    Rel(usize),
    Join(Box<JoinTree>),
}

/// An analyzed `JoinExpr`.
#[derive(Clone, Debug, PartialEq)]
pub struct JoinTree {
    pub jointype: JoinType,
    pub larg: JoinNode,
    pub rarg: JoinNode,
    pub quals: Option<Expr>,
    /// Its own (join) range table entry.
    pub rtindex: usize,
}

/// `FromExpr`: the FROM list (implicitly cross-joined) and WHERE.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct FromExpr {
    pub fromlist: Vec<JoinNode>,
    pub quals: Option<Expr>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TargetEntry {
    pub expr: Expr,
    /// 1-based position (the target column's attnum for INSERT).
    pub resno: i16,
    pub resname: Option<String>,
    /// Nonzero if referenced by a sort or group clause.
    pub ressortgroupref: u32,
    /// The table and column a plain column reference comes from (for
    /// RowDescription), else 0.
    pub resorigtbl: Oid,
    pub resorigcol: i16,
    /// Not part of the output (e.g. an ORDER BY expression not in the list).
    pub resjunk: bool,
}

/// An ORDER BY, GROUP BY or DISTINCT item (`SortGroupClause`). GROUP BY
/// and DISTINCT items sort by `<` (0 if the type has no ordering).
#[derive(Clone, Debug, PartialEq)]
pub struct SortGroupClause {
    pub tle_sort_group_ref: u32,
    pub eqop: Oid,
    /// The `<` or `>` operator to sort by.
    pub sortop: Oid,
    pub nulls_first: bool,
}

/// An analyzed statement.
#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub command_type: CmdType,
    pub rtable: Vec<RangeTblEntry>,
    pub jointree: FromExpr,
    pub target_list: Vec<TargetEntry>,
    pub sort_clause: Vec<SortGroupClause>,
    pub group_clause: Vec<SortGroupClause>,
    pub having_qual: Option<Expr>,
    /// The target list or HAVING has aggregate calls.
    pub has_aggs: bool,
    pub limit_offset: Option<Expr>,
    pub limit_count: Option<Expr>,
    /// rtindex of the INSERT/UPDATE/DELETE target, else 0.
    pub result_relation: usize,
    /// RETURNING: expressions over the target relation's columns (Vars
    /// with `varno == result_relation`; system columns `ctid`, `tableoid`).
    pub returning_list: Vec<TargetEntry>,
}

impl Query {
    pub fn rte(&self, rti: usize) -> &RangeTblEntry {
        &self.rtable[rti - 1]
    }
}

/// One ORDER BY key of a [`Plan::Sort`]: a column of the input, compared
/// with a btree comparison function (`BTORDER_PROC`).
#[derive(Clone, Debug, PartialEq)]
pub struct SortKey {
    pub col: usize,
    pub cmp_proc: Oid,
    pub reverse: bool,
    pub nulls_first: bool,
}

/// `varno` of the columns an [`Plan::Agg`] computes: its group keys
/// (attno 1..) and then its aggregates (setrefs.c's `OUTER_VAR` role).
pub const AGG_VARNO: usize = usize::MAX;

/// `varno` of the set-returning function results of the first (lowest)
/// [`Plan::ProjectSet`]; the next one up uses one less, and so on.
pub const PROJSET_VARNO: usize = usize::MAX - 1;

/// A plan tree (plannodes.h). Scans and joins output rows laid out as the
/// concatenation of their range table entries' needed columns
/// ([`Plan::layout`]); `Result` and everything above it output the target
/// list in order, junk columns included.
#[derive(Clone, Debug, PartialEq)]
pub enum Plan {
    /// Projection (and filter) over `child`, or over one empty row.
    Result {
        tlist: Vec<Expr>,
        qual: Vec<Expr>,
        child: Option<Box<Plan>>,
    },
    SeqScan {
        scanrelid: usize,
        relid: Oid,
        /// The attnums we read, in output order (system columns too).
        cols: Vec<i16>,
        qual: Vec<Expr>,
    },
    ValuesScan {
        scanrelid: usize,
        lists: Vec<Vec<Expr>>,
        qual: Vec<Expr>,
    },
    /// A subquery's non-junk output columns as range table entry `scanrelid`.
    SubqueryScan {
        scanrelid: usize,
        ncols: usize,
        child: Box<Plan>,
        qual: Vec<Expr>,
    },
    NestLoop {
        jointype: JoinType,
        outer: Box<Plan>,
        inner: Box<Plan>,
        joinqual: Vec<Expr>,
        qual: Vec<Expr>,
    },
    Sort {
        keys: Vec<SortKey>,
        child: Box<Plan>,
    },
    Limit {
        offset: Option<Expr>,
        count: Option<Expr>,
        child: Box<Plan>,
    },
    /// Aggregation (`Agg`, nodeAgg.c). The child's rows are the group key
    /// values (`group.len()` of them, sorted on `group` unless plain) and
    /// then the columns the upper level reads. One output row per group (one
    /// row for plain aggregation, even with no input): the group's first
    /// input row (NULLs for plain aggregation over no rows), then each
    /// aggregate's result. `layout` names the output columns: group keys
    /// and aggregates as `(AGG_VARNO, n)`, the others as their Vars.
    Agg {
        group: Vec<SortKey>,
        /// Arguments are over the input row (the first columns of `layout`).
        aggs: Vec<Aggref>,
        layout: Vec<(usize, i16)>,
        child: Box<Plan>,
    },
    /// Set-returning functions in the target list (nodeProjectSet.c): per
    /// input row (from `child`, or one empty row) that passes `qual`, the
    /// calls in `srfs` run in lockstep, one output row per step until all
    /// are done (finished ones give NULL). Output: the input row, then each
    /// call's value as `(varno, 1..)`.
    ProjectSet {
        srfs: Vec<Expr>,
        varno: usize,
        qual: Vec<Expr>,
        child: Option<Box<Plan>>,
    },
    /// Functions in FROM (nodeFunctionscan.c): their rows side by side
    /// (`ROWS FROM`, shorter ones padded with NULLs), then the ordinality.
    /// With a `child` (a LATERAL reference: the functions read its
    /// columns), the functions run once per child row and each output row
    /// is the child row followed by the function columns.
    FunctionScan {
        scanrelid: usize,
        functions: Vec<RangeTblFunction>,
        ordinality: bool,
        qual: Vec<Expr>,
        child: Option<Box<Plan>>,
    },
    /// INSERT, UPDATE or DELETE on `relid`, one row per child row. INSERT:
    /// the child row holds the columns `attnums` (others are NULL).
    /// UPDATE/DELETE: the child row is the whole new (UPDATE) or old
    /// (DELETE) row, one value per attribute, then the old row's ctid.
    /// `returning` reads the written row as range table entry `rti`.
    ModifyTable {
        operation: CmdType,
        relid: Oid,
        rti: usize,
        attnums: Vec<i16>,
        returning: Vec<Expr>,
        child: Box<Plan>,
    },
}

impl Plan {
    /// The `(rtindex, attnum)` of each output column of a scan or join.
    pub fn layout(&self) -> Vec<(usize, i16)> {
        match self {
            Plan::SeqScan {
                scanrelid, cols, ..
            } => cols.iter().map(|&a| (*scanrelid, a)).collect(),
            Plan::ValuesScan {
                scanrelid, lists, ..
            } => (1..=lists[0].len() as i16)
                .map(|a| (*scanrelid, a))
                .collect(),
            Plan::SubqueryScan {
                scanrelid, ncols, ..
            } => (1..=*ncols as i16).map(|a| (*scanrelid, a)).collect(),
            Plan::NestLoop { outer, inner, .. } => {
                let mut l = outer.layout();
                l.extend(inner.layout());
                l
            }
            Plan::Agg { layout, .. } => layout.clone(),
            Plan::ProjectSet {
                srfs, varno, child, ..
            } => {
                let mut l = child.as_ref().map_or(Vec::new(), |c| c.layout());
                l.extend((1..=srfs.len() as i16).map(|a| (*varno, a)));
                l
            }
            Plan::FunctionScan {
                scanrelid,
                functions,
                ordinality,
                child,
                ..
            } => {
                let mut l = child.as_ref().map_or(Vec::new(), |c| c.layout());
                let n = functions.iter().map(|f| f.colcount).sum::<usize>() + *ordinality as usize;
                l.extend((1..=n as i16).map(|a| (*scanrelid, a)));
                l
            }
            _ => Vec::new(),
        }
    }
}
