//! Expression evaluation: src/backend/executor/execExpr.c (compile an
//! [`Expr`] against its input row layout) and execExprInterp.c (evaluate).

use super::ExecCx;
use super::agg::ArrayBuild;
use super::funcs::{FnCx, Native, ScalarFn, SetFn};
use super::typeio::{self, IoCx, elem_info};
use crate::nodes::*;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use parser::ast::{BoolExprType, BoolTestType, NullTestType};
use std::collections::HashMap;
use storage::Oid;
use types::array::{Array, Elem};
use types::{Builtin, BuiltinCx, BuiltinFull, Datum, SmallNum};

pub type Row = Vec<Option<Datum>>;

/// An argument of [`ExprState::FuncLeaves`]: a column or a non-NULL constant.
pub enum Leaf {
    Slot(usize),
    Const(Datum),
}

impl Leaf {
    #[inline(always)]
    fn get<'r>(&'r self, row: &'r [Option<Datum>]) -> Option<&'r Datum> {
        match self {
            Leaf::Slot(i) => row[*i].as_ref(),
            Leaf::Const(v) => Some(v),
        }
    }
}

/// A comparison operator's built-in that [`ExprState::FuncLeaves`] runs
/// inline (no argument clones, no call): how to compare, and which of
/// less/equal/greater (bits 0-2) are true.
#[derive(Clone, Copy)]
pub struct Cmp(CmpKind, u8);

#[derive(Clone, Copy)]
enum CmpKind {
    I16,
    I32,
    I64,
    Oid,
    DateTs,
    TsDate,
    Numeric,
    /// text (bytewise: the builtin, not a collation's)
    Text,
    /// bpchar equality (trailing blanks ignored): eq/ne only
    BpcharEq,
}

impl Cmp {
    /// The operator's result for two non-NULL arguments.
    #[inline(always)]
    fn test(self, x: &Datum, y: &Datum) -> bool {
        use types::datetime::date::date_cmp_timestamp;
        let o = match self.0 {
            CmpKind::I16 => x.as_i16().cmp(&y.as_i16()),
            CmpKind::I32 => x.as_i32().cmp(&y.as_i32()),
            CmpKind::I64 => x.as_i64().cmp(&y.as_i64()),
            CmpKind::Oid => x.as_oid().cmp(&y.as_oid()),
            CmpKind::DateTs => date_cmp_timestamp(x.as_i32(), y.as_i64()),
            CmpKind::TsDate => date_cmp_timestamp(y.as_i32(), x.as_i64()).reverse(),
            CmpKind::Numeric => types::numeric_cmp(x.as_bytes(), y.as_bytes()),
            CmpKind::Text => types::text_cmp(x.as_bytes(), y.as_bytes()),
            CmpKind::BpcharEq => match types::bpchar_eq(x.as_bytes(), y.as_bytes()) {
                true => std::cmp::Ordering::Equal,
                false => std::cmp::Ordering::Less,
            },
        };
        self.1 >> (o as i8 + 1) & 1 != 0
    }

    /// `f` if it is one of the comparisons [`Self::test`] knows (the
    /// same functions `types::builtin` registers under these names).
    fn of(f: &types::Support) -> Option<Cmp> {
        static T: std::sync::LazyLock<Vec<(types::Support, Cmp)>> =
            std::sync::LazyLock::new(|| {
                let ops = [
                    ("eq", 0b010),
                    ("ne", 0b101),
                    ("lt", 0b001),
                    ("le", 0b011),
                    ("gt", 0b100),
                    ("ge", 0b110),
                ];
                let kinds = [
                    ("int2", "", CmpKind::I16),
                    ("int4", "", CmpKind::I32),
                    ("date_", "", CmpKind::I32),
                    ("int8", "", CmpKind::I64),
                    ("timestamp_", "", CmpKind::I64),
                    ("oid", "", CmpKind::Oid),
                    ("date_", "_timestamp", CmpKind::DateTs),
                    ("timestamp_", "_date", CmpKind::TsDate),
                    ("numeric_", "", CmpKind::Numeric),
                ];
                let mut names: Vec<(String, Cmp)> = Vec::new();
                for (pre, post, k) in kinds {
                    for (op, mask) in ops {
                        names.push((format!("{pre}{op}{post}"), Cmp(k, mask)));
                    }
                }
                for (op, mask) in ops {
                    let name = match op {
                        "eq" | "ne" => format!("text{op}"),
                        _ => format!("text_{op}"),
                    };
                    names.push((name, Cmp(CmpKind::Text, mask)));
                }
                names.push(("bpchareq".into(), Cmp(CmpKind::BpcharEq, 0b010)));
                names.push(("bpcharne".into(), Cmp(CmpKind::BpcharEq, 0b101)));
                (names.into_iter())
                    .filter_map(|(n, c)| Some((types::builtin(&n)?.into(), c)))
                    .collect()
            });
        T.iter().find(|(g, _)| g.same(f)).map(|(_, c)| *c)
    }
}

/// numeric `+`, `-`, `*`: what [`ExprState::Num`] chains unpacked.
#[derive(Clone, Copy)]
pub enum NumOp {
    Add,
    Sub,
    Mul,
}

impl NumOp {
    fn of(f: &types::Support) -> Option<NumOp> {
        static T: std::sync::LazyLock<Vec<(types::Support, NumOp)>> =
            std::sync::LazyLock::new(|| {
                [
                    ("numeric_add", NumOp::Add),
                    ("numeric_sub", NumOp::Sub),
                    ("numeric_mul", NumOp::Mul),
                ]
                .into_iter()
                .filter_map(|(n, op)| Some((types::builtin(n)?.into(), op)))
                .collect()
            });
        T.iter().find(|(g, _)| g.same(f)).map(|(_, op)| *op)
    }

    #[inline(always)]
    fn apply(self, a: SmallNum, b: SmallNum) -> Option<SmallNum> {
        match self {
            NumOp::Add => a.checked_add(b),
            NumOp::Sub => a.checked_sub(b),
            NumOp::Mul => a.checked_mul(b),
        }
    }
}

/// An [`ExprState::Num`] operand on the fast path: NULL, a value that
/// fits, or `Slow` (anything else: evaluate the general way).
enum NumOut {
    Null,
    Small(SmallNum),
    Slow,
}

#[inline(always)]
fn num_out(d: &Option<Datum>) -> NumOut {
    match d {
        None => NumOut::Null,
        Some(d) => SmallNum::of(d.as_bytes()).map_or(NumOut::Slow, NumOut::Small),
    }
}

/// A datum built from bytes (`SmallNum::pack`'s output).
struct Packed(Datum);
impl From<&[u8]> for Packed {
    fn from(b: &[u8]) -> Packed {
        Packed(Datum::from_slice(b))
    }
}

/// A built-in's call, [`ExprState::FuncLeaves`] when it fits.
fn func(f: Builtin, strict: bool, args: Vec<ExprState>) -> ExprState {
    // (operands the fast path reads; others would make every row Slow)
    let num_arg = |a: &ExprState| {
        matches!(
            a,
            ExprState::Slot(_) | ExprState::Const(_) | ExprState::Num(..)
        )
    };
    if strict
        && args.len() == 2
        && args.iter().all(num_arg)
        && let Some(op) = NumOp::of(&f.into())
    {
        let Ok(ab) = <[ExprState; 2]>::try_from(args) else {
            unreachable!()
        };
        return ExprState::Num(f, op, Box::new(ab));
    }
    let leaf = |a: &ExprState| match a {
        ExprState::Slot(i) => Some(Leaf::Slot(*i)),
        ExprState::Const(Some(v)) => Some(Leaf::Const(v.clone())),
        _ => None,
    };
    if let (true, [a, b]) = (strict, &args[..])
        && let (Some(a), Some(b)) = (leaf(a), leaf(b))
    {
        return ExprState::FuncLeaves(f, [a, b], Cmp::of(&f.into()));
    }
    match <[ExprState; 2]>::try_from(args) {
        Ok(ab) if strict => ExprState::Func2(f, Box::new(ab)),
        Ok(ab) => ExprState::Func {
            f,
            strict,
            args: ab.into(),
        },
        Err(args) => ExprState::Func { f, strict, args },
    }
}

/// A compiled expression (`ExprState`).
pub enum ExprState {
    /// An expression the current user may not run (a function without
    /// EXECUTE): the error, raised when first evaluated, as stock
    /// compiles these at the first row ([`compile_checked`]).
    Denied(Box<errors::PgError>),
    Slot(usize),
    Const(Option<Datum>),
    Func {
        f: Builtin,
        strict: bool,
        args: Vec<ExprState>,
    },
    /// A strict built-in of two leaves, the usual qual's shape: no
    /// general-path checks per row (execExprInterp.c's `ExecJust*` fast
    /// paths), a common comparison inline ([`Cmp`]). Built by [`func`].
    FuncLeaves(Builtin, [Leaf; 2], Option<Cmp>),
    /// Any other strict built-in of two arguments, also evaluated in
    /// [`ExprState::eval`]. Built by [`func`].
    Func2(Builtin, Box<[ExprState; 2]>),
    /// numeric `+`/`-`/`*` (built-in `f`, strict): nested ones (`a * (1 -
    /// b)`, TPC-H Q1) pass values that fit on unpacked ([`SmallNum`]), packed
    /// once at the top. A step that doesn't fit calls `f` on the packed
    /// operands, so results and errors are `f`'s. Built by [`func`].
    Num(Builtin, NumOp, Box<[ExprState; 2]>),
    /// A string comparison under an ICU collation (`collated_builtin`), or
    /// a strict function on the extension API.
    Collated {
        f: types::Support,
        strict: bool,
        args: Vec<ExprState>,
    },
    /// A function that reads DateStyle/TimeZone/the statement clock.
    FuncCx {
        f: BuiltinCx,
        strict: bool,
        args: Vec<ExprState>,
    },
    /// A function that sees its NULL arguments and may return NULL
    /// (`types::builtin_full`).
    FuncFull {
        f: BuiltinFull,
        strict: bool,
        args: Vec<ExprState>,
    },
    /// CURRENT_DATE, LOCALTIMESTAMP(p), ...
    DateTimeValue(parser::ast::SqlValueFunctionOp, i32),
    /// An identity column's `nextval` (`ExecEvalNextValueExpr`): the
    /// sequence and the column type.
    NextValue(Oid, Oid),
    /// A function from [`super::funcs`].
    Native(Box<NativeCall>),
    /// An extension's function with the session ([`ext::Function::WithCx`]).
    Ext {
        f: crate::funccmds::ExtFn,
        funcid: Oid,
        strict: bool,
        args: Vec<ExprState>,
        argtypes: Vec<Oid>,
        rettype: Oid,
    },
    /// A record-returning function outside FROM: its (single) row.
    RowCall(Box<SetCall>),
    Distinct(types::Support, Box<[ExprState; 2]>),
    /// A collation-aware text function called with no collation (the
    /// parser could not resolve a conflict): evaluating it for non-NULL
    /// arguments is the error of `check_collation_set` (varlena.c, varchar.c).
    NeedColl(Box<ExprState>),
    /// NULLIF / IS DISTINCT FROM whose operator function is SQL or PL
    /// (`true` = NULLIF); the call's own args are never evaluated.
    SqlCmp(bool, Box<[ExprState; 2]>, Box<super::sqlfunc::SqlFnCall>),
    NullIf(types::Support, Box<[ExprState; 2]>),
    ScalarArrayOp {
        f: types::Support,
        /// Set instead of `f` for a function that reads DateStyle/TimeZone
        /// (`timestamp = ANY(timestamptz[])`).
        fcx: Option<BuiltinCx>,
        /// The operator function when it's SQL or PL (its own args unused).
        sql: Option<Box<super::sqlfunc::SqlFnCall>>,
        strict: bool,
        use_or: bool,
        scalar: Box<ExprState>,
        array: Box<ExprState>,
        /// The elements of a constant array, decoded once.
        items: Option<Box<[Option<Datum>]>>,
        elem: Elem,
        /// `f` compared inline (a plain built-in comparison).
        cmp: Option<Cmp>,
    },
    /// `ARRAY[...]` (`ExecEvalArrayExpr`).
    Array {
        elem: Elem,
        multidims: bool,
        elems: Vec<ExprState>,
    },
    /// `elemexpr` over each element (`ExecEvalArrayCoerce`).
    ArrayCoerce {
        arg: Box<ExprState>,
        elemexpr: Box<ExprState>,
        from: Elem,
        to: Elem,
    },
    Subscript(Box<SubscriptState>),
    /// `CoerceToDomain`: the value, checked against domain `typ`'s
    /// constraints (`CoerceToDomainValue` inside them is the value).
    Domain {
        arg: Box<ExprState>,
        typ: Oid,
        notnull: bool,
        checks: Vec<(String, ExprState)>,
    },
    And(Vec<ExprState>),
    Or(Vec<ExprState>),
    Not(Box<ExprState>),
    CoerceViaIO {
        arg: Box<ExprState>,
        from: Oid,
        to: Oid,
    },
    /// `ConvertRowtypeExpr` (`ExecEvalConvertRowtype`): the input row's
    /// columns picked by name into composite type `to`.
    ConvertRowtype {
        arg: Box<ExprState>,
        to: Oid,
        desc: Vec<storage::heap::Attr>,
        stamp: super::record::Stamp,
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
        cmp: types::Support,
        greatest: bool,
        args: Vec<ExprState>,
    },
    NullTest(Box<ExprState>, bool),
    /// `IS [NOT] NULL` on a composite: (arg, is_null).
    RowNullTest(Box<ExprState>, bool),
    /// NULL when the RETURNING OLD/NEW row at this slot is absent, else
    /// the expression (a whole-row reference to it).
    IfPresent(usize, Box<ExprState>),
    /// `ROW(...)`: the type and its column layout.
    Row {
        typid: Oid,
        /// a table's whole row (`record::form_datum`)
        whole_row: bool,
        desc: Vec<storage::heap::Attr>,
        stamp: super::record::Stamp,
        args: Vec<ExprState>,
    },
    /// `(composite).field` (1-based) of type `resulttype`.
    Field(Box<ExprState>, usize, Oid),
    /// `FieldStore` (`ExecEvalFieldStoreDeForm` / `ExecEvalFieldStoreForm`):
    /// `arg` (NULL: all fields NULL) with fields (1-based) replaced in
    /// order; each new value sees the field's old value as its CaseTest.
    FieldStore {
        desc: Vec<storage::heap::Attr>,
        stamp: super::record::Stamp,
        arg: Box<ExprState>,
        fields: Vec<(usize, ExprState)>,
    },
    /// `ExecEvalRowCompare`: a btree comparison per column pair, then the
    /// strategy (1 `<`, 2 `<=`, 4 `>=`, 5 `>`) applied to the first nonzero.
    RowCompare {
        strategy: i16,
        cmps: Vec<types::Support>,
        l: Vec<ExprState>,
        r: Vec<ExprState>,
    },
    BoolTest(Box<ExprState>, BoolTestType),
    /// `PARAM_EXEC` parameter `n`.
    Param(usize),
    /// `PARAM_EXTERN` parameter `n` (1-based).
    ExtParam(usize),
    /// A SQL-language function.
    SqlFunc(Box<super::sqlfunc::SqlFnCall>),
    SubPlan(Box<SubPlanState>),
    JsonCtor(Box<super::sqljson::JsonCtor>),
    JsonExpr(Box<super::sqljson::JsonExprState>),
    JsonIs(Box<super::sqljson::JsonIs>),
    Xml(Box<super::xmlfuncs::XmlState>),
}

/// A compiled [`SubPlan`] (`SubPlanState`, nodeSubplan.c). A correlated
/// one rescans its plan per evaluation (`ExecReScan`, where its nodes
/// can); without parameters the answer (or, for ANY/ALL/ROWCOMPARE, the
/// rows) is kept after the first.
pub struct SubPlanState {
    kind: SubLinkType,
    testexpr: Option<ExprState>,
    param_ids: Vec<usize>,
    /// MULTIEXPR: the output column this reads (0: nothing, NULL).
    out_col: usize,
    plan: std::sync::Arc<Plan>,
    par_params: Vec<usize>,
    args: Vec<ExprState>,
    ctes: std::ops::Range<usize>,
    /// ARRAY: the result's element type and whether the rows are arrays.
    array: Option<(Elem, bool)>,
    cache: std::cell::OnceCell<Cached>,
    /// A hashed ANY (`useHashTable`): per test operator, the outer
    /// expression with its hash function and the subquery output column
    /// with its.
    hash: Option<Vec<HashKey>>,
    unknown_eq_false: bool,
}

/// A hashed ANY key: outer expression, its hash function, subquery column, its hash function.
type HashKey = (ExprState, types::Support, usize, types::Support);

enum Cached {
    Value(Option<Datum>),
    Rows(Vec<Row>),
    /// `buildSubPlanHash`: rows whose keys are all non-NULL by hash value,
    /// and those with a NULL key (only they can make the answer NULL).
    Hashed {
        rows: Vec<Row>,
        table: HashMap<u32, Vec<usize>, catalog::FastHash>,
        nulls: Vec<usize>,
    },
}

/// A compiled `SubscriptingRef` (`ExecInitSubscriptingRef`).
pub struct SubscriptState {
    container: ExprState,
    upper: Vec<Option<ExprState>>,
    lower: Vec<Option<ExprState>>,
    slice: bool,
    assign: Option<ExprState>,
    /// `assign` is a nested FieldStore/SubscriptingRef over the old
    /// element (`isAssignmentIndirectionExpr`): it gets that as CaseTest.
    nested: bool,
    elem: Elem,
    /// jsonb subscripting (jsonbsubs.c): which subscripts are integers.
    jsonb: Option<Vec<bool>>,
    /// raw_array_subscript_handler: the container's fixed `typlen`.
    fixed: Option<i32>,
    /// An extension's subscripting handler ([`ext::Subscripting`]).
    ext: Option<std::sync::Arc<dyn ext::Subscripting>>,
}

/// A call of a [`super::funcs`] function.
pub struct NativeCall {
    pub f: ScalarFn,
    pub strict: bool,
    pub args: Vec<ExprState>,
    pub argtypes: Vec<Oid>,
    pub rettype: Oid,
    pub variadic: bool,
    pub collation: Oid,
    /// Reads the catalogs through SPI with the statement's snapshot, so
    /// not DDL a function earlier in the statement ran (pg_get_viewdef,
    /// pg_get_ruledef): runs with the statement's catalogs.
    pub stale: bool,
}

/// A compiled set-returning (or record-returning) call: ProjectSet and
/// FunctionScan run these.
pub struct SetCall {
    pub f: SetImpl,
    pub funcid: Oid,
    pub strict: bool,
    pub args: Vec<ExprState>,
    pub argtypes: Vec<Oid>,
    pub rettype: Oid,
    pub variadic: bool,
    pub collation: Oid,
    /// The FROM item's column definition list (functions returning `record`).
    pub coldefs: Vec<(String, Oid, i32)>,
    /// Outside FROM, a row of columns is one composite value: how to form it.
    pub form: Option<std::sync::Arc<RowForm>>,
    /// Called outside FROM (see [`FnCx::scalar`]).
    pub scalar: bool,
    /// A strict function that isn't set-returning yields one row of this
    /// many NULLs for a NULL argument (a NULL record), not no rows.
    pub null_row: Option<usize>,
    /// For functions that cache their row type at the first call (the
    /// populate_record family's fn_extra): the catalogs that call saw
    /// (`None`: the statement's), kept for the later calls.
    pub first_cat: Option<std::cell::OnceCell<Option<std::sync::Arc<CatalogSnapshot>>>>,
}

/// How a function's result row becomes one composite datum.
pub struct RowForm {
    desc: Vec<storage::heap::Attr>,
    stamp: super::record::Stamp,
}

impl SetCall {
    /// Make the call give one composite value per row (a function
    /// returning a named composite type or OUT parameters, used outside FROM).
    pub fn make_record(&mut self, cat: &CatalogSnapshot, f: &FuncExpr) -> Result<()> {
        use super::record;
        self.scalar = true;
        if let SetImpl::Native(_) = self.f
            && cat
                .proc(f.funcid)
                .is_some_and(|p| super::jsonfuncs::forms_own_record(&p.prosrc))
        {
            return Ok(());
        }
        let typid = f.funcresulttype;
        let desc = if cat.typ(typid).is_some_and(|t| t.typrelid != 0) {
            record::named_desc(cat, typid)?
        } else if typid == catalog::pseudo::RECORD {
            let Some(p) = cat.proc(f.funcid) else {
                return Ok(());
            };
            let (Some(modes), Some(types)) = (&p.proargmodes, &p.proallargtypes) else {
                return Ok(());
            };
            let outs: Vec<Oid> = (modes.iter().zip(types))
                .filter(|(m, _)| matches!(m, b'o' | b'b' | b't'))
                .map(|(_, &t)| t)
                .collect();
            // resolve_polymorphic_tupdesc: from the actual arguments
            let outs = if outs.iter().any(|&t| crate::analyze::is_polymorphic(t)) {
                let actual: Vec<Oid> = expand_function_arguments(cat, f)?
                    .iter()
                    .map(Expr::typ)
                    .collect();
                resolve_polymorphic(cat, &actual, &p.proargtypes, outs)?
            } else {
                outs
            };
            outs.into_iter()
                .map(|t| record::attr_of_type(cat, t))
                .collect()
        } else {
            return Ok(());
        };
        self.form = Some(std::sync::Arc::new(RowForm {
            stamp: record::stamp(cat, typid, &desc)?,
            desc,
        }));
        Ok(())
    }
}

impl SetCall {
    /// Start the call on `row`: its rows (none if strict and an argument
    /// is NULL).
    pub fn start(&self, row: &[Option<Datum>], cx: &ExecCx) -> Result<super::funcs::Rows> {
        let io = &cx.io;
        let vals = self
            .args
            .iter()
            .map(|a| a.eval(row, cx, None))
            .collect::<Result<Vec<_>>>()?;
        if self.strict && vals.iter().any(Option::is_none) {
            return Ok(match self.null_row {
                Some(n) => Box::new(std::iter::once(Ok(vec![None; n]))),
                None => Box::new(std::iter::empty()),
            });
        }
        let rows: super::funcs::Rows = match &self.f {
            SetImpl::Native(f) => {
                let now = io.current_catalog();
                let now = match &self.first_cat {
                    Some(c) => {
                        (c.get_or_init(|| now.filter(|n| io.refreshed(Some(n)).is_some()))).clone()
                    }
                    None => now,
                };
                let fresh = io.refreshed(now.as_deref());
                let io = fresh.as_ref().unwrap_or(io);
                let cx = FnCx {
                    io,
                    argtypes: &self.argtypes,
                    funcid: self.funcid,
                    rettype: self.rettype,
                    variadic: self.variadic,
                    collation: self.collation,
                    coldefs: &self.coldefs,
                    scalar: self.scalar,
                };
                f(&cx, &vals)?
            }
            SetImpl::Ext(f) => f.call(&crate::funccmds::ExtCx::set_call(cx, self), &vals)?,
            SetImpl::Sql(s) => {
                let (rows, tuple) = s.rows(row, cx)?;
                let rettype = io.cat.base_type(self.rettype);
                let rowtype = rettype == catalog::pseudo::RECORD
                    || io.cat.typ(rettype).is_some_and(|t| t.typrelid != 0);
                if tuple && self.scalar && self.form.is_none() && rowtype {
                    // a row of columns the final SELECT decides, as one value
                    // (an anonymous record, ExecMakeFunctionResultSet)
                    let desc: Vec<storage::heap::Attr> = (s.last_types.borrow().iter())
                        .map(|&t| super::record::attr_of_type(io.cat, t))
                        .collect();
                    let stamp = super::record::stamp(io.cat, rettype, &desc)?;
                    let out = rows
                        .into_iter()
                        .map(|r| Ok(vec![Some(super::record::form(&stamp, &desc, &r)?)]))
                        .collect::<Result<Vec<_>>>()?;
                    return Ok(Box::new(out.into_iter().map(Ok)));
                } else if tuple && rettype != catalog::pseudo::RECORD {
                    // check_sql_fn_retval: the row type's dropped columns
                    // are NULLs
                    let desc = super::record::named_desc(io.cat, rettype)?;
                    if desc.iter().all(|a| a.typid != 0) {
                        Box::new(rows.into_iter().map(Ok))
                    } else {
                        Box::new(rows.into_iter().map(move |r| {
                            let mut it = r.into_iter();
                            Ok((desc.iter())
                                .map(|a| {
                                    if a.typid == 0 {
                                        None
                                    } else {
                                        it.next().flatten()
                                    }
                                })
                                .collect())
                        }))
                    }
                } else if tuple || !rowtype {
                    // tupledesc_match on the count (a language handing back
                    // rows of another width than the column definition list)
                    let n = self.coldefs.len();
                    if let Some(r) = rows.iter().find(|r| tuple && n != 0 && r.len() != n) {
                        let attrs: Vec<_> = (r.iter())
                            .map(|_| super::record::attr_of_type(io.cat, 0))
                            .collect();
                        let want: Vec<Oid> = self.coldefs.iter().map(|c| c.1).collect();
                        super::record::tupledesc_match(io, &want, &attrs)?;
                    }
                    Box::new(rows.into_iter().map(Ok))
                } else if self.scalar {
                    // already one composite value per row
                    return Ok(Box::new(rows.into_iter().map(Ok)));
                } else {
                    // ExecMakeTableFunctionResult: a composite result in FROM
                    // is its columns
                    let expected: Option<Vec<Oid>> = if !self.coldefs.is_empty() {
                        Some(self.coldefs.iter().map(|c| c.1).collect())
                    } else {
                        io.cat
                            .proc(s.funcid)
                            .and_then(|p| super::sqlfunc::result_columns(io.cat, p, rettype))
                            .map(|c| c.iter().map(|c| c.map_or(0, |c| c.0)).collect())
                    };
                    let rows = rows
                        .into_iter()
                        .map(|r| {
                            let v = r.into_iter().next().flatten();
                            super::record::split_result(io, v, expected.as_deref())
                        })
                        .collect::<Result<Vec<_>>>()?;
                    Box::new(rows.into_iter().map(Ok))
                }
            }
        };
        Ok(match &self.form {
            None => rows,
            Some(rf) => {
                let rf = rf.clone();
                Box::new(rows.map(move |r| {
                    let r = r?;
                    // a native's PG_RETURN_NULL: the NULL record itself
                    if r.len() == 1 && r[0].is_none() && rf.desc.len() != 1 {
                        return Ok(r);
                    }
                    if r.len() != rf.desc.len() {
                        return Err(error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "returned record type does not match expected record type"
                        )
                        .detail(
                            "Number of returned columns (%d) does not match expected column count (%d).",
                            vec![errors::Arg::from(r.len() as i32), errors::Arg::from(rf.desc.len() as i32)],
                        ));
                    }
                    Ok(vec![Some(super::record::form(&rf.stamp, &rf.desc, &r)?)])
                }))
            }
        })
    }
}

/// How a set-returning call runs.
pub enum SetImpl {
    Native(SetFn),
    Ext(crate::funccmds::ExtSetFn),
    Sql(Box<super::sqlfunc::SqlFnCall>),
}

/// A FROM function that gives rows (a set, or several columns) rather
/// than one value.
pub fn returns_rows(cat: &CatalogSnapshot, f: &FuncExpr) -> Result<bool> {
    Ok(match implementation(cat, f.funcid)?.0 {
        Impl::Native(Native::Set(_) | Native::ExtSet(_)) => true,
        Impl::Sql => cat
            .proc(f.funcid)
            .is_some_and(|p| super::sqlfunc::result_columns(cat, p, f.funcresulttype).is_some()),
        _ => false,
    })
}

/// How a function runs.
#[derive(Clone)]
pub enum Impl {
    Builtin(Builtin),
    Cx(BuiltinCx),
    Full(BuiltinFull),
    Native(Native),
    /// An extension's function with the session (crates/ext).
    Ext(crate::funccmds::ExtFn),
    /// A strict function on the extension API (`ext::Function::Strict`).
    Support(types::Support),
    /// LANGUAGE sql ([`super::sqlfunc`]), or a procedural language
    /// (its call handler, [`crate::extlang`]).
    Sql,
}

/// Where each `(varno, attno)` sits in the input row. (A map with a fast
/// hasher: every statement's executor startup builds several.)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout(storage::FastMap<(usize, i16), usize>);

impl Layout {
    pub fn new() -> Layout {
        Layout::default()
    }
}

impl std::ops::Deref for Layout {
    type Target = storage::FastMap<(usize, i16), usize>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Layout {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl FromIterator<((usize, i16), usize)> for Layout {
    fn from_iter<I: IntoIterator<Item = ((usize, i16), usize)>>(it: I) -> Layout {
        Layout(it.into_iter().collect())
    }
}

impl Extend<((usize, i16), usize)> for Layout {
    fn extend<I: IntoIterator<Item = ((usize, i16), usize)>>(&mut self, it: I) {
        self.0.extend(it)
    }
}

impl<'a> IntoIterator for &'a Layout {
    type Item = (&'a (usize, i16), &'a usize);
    type IntoIter = std::collections::hash_map::Iter<'a, (usize, i16), usize>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

/// Layout keys of RETURNING's OLD and NEW rows: the target's `varno` with
/// one of these bits set; `varattno` 0 is whether the row exists.
pub const OLD_VARNO: usize = 1 << 40;
pub const NEW_VARNO: usize = 1 << 41;

/// The layout key of a Var (`varreturningtype` picks the OLD/NEW row).
pub fn var_key(v: &Var) -> (usize, i16) {
    let bit = match v.varreturningtype {
        ReturningType::Default => 0,
        ReturningType::Old => OLD_VARNO,
        ReturningType::New => NEW_VARNO,
    };
    (v.varno | bit, v.varattno)
}

pub fn layout_of(cols: &[(usize, i16)]) -> Layout {
    cols.iter().enumerate().map(|(i, &k)| (k, i)).collect()
}

/// Built-ins that live here until the types crate has them.
fn local_builtin(prosrc: &str) -> Option<Builtin> {
    match prosrc {
        // Aggregate transition functions (int8.c, bool.c).
        "int8inc" | "int8inc_any" => Some(|a| {
            a[0].as_i64()
                .checked_add(1)
                .map(Datum::from_i64)
                .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "bigint out of range"))
        }),
        // mbutils.c; ponytail: only UTF8 (6) is multibyte here.
        "pg_encoding_max_length_sql" => {
            Some(|a| Ok(Datum::from_i32(if a[0].as_i32() == 6 { 4 } else { 1 })))
        }
        "booland_statefunc" => Some(|a| Ok(Datum::from_bool(a[0].as_bool() && a[1].as_bool()))),
        "boolor_statefunc" => Some(|a| Ok(Datum::from_bool(a[0].as_bool() || a[1].as_bool()))),
        _ => None,
    }
}

/// The Rust implementation of function `funcid` and whether it's strict.
pub fn implementation(cat: &CatalogSnapshot, funcid: Oid) -> Result<(Impl, bool)> {
    implementation_in(cat, funcid, true)
}

/// [`implementation`]; `ctx` false: only plain [`Builtin`]s for the
/// comparisons that otherwise need the catalog (see [`function`]). Kept
/// per catalog snapshot (fmgr_info's lookup by `prosrc` is per call in
/// stock too, but a hash probe of the builtin table, not this chain).
fn implementation_in(cat: &CatalogSnapshot, funcid: Oid, ctx: bool) -> Result<(Impl, bool)> {
    struct Found<const CX: bool>(Impl, bool);
    Ok(match ctx {
        true => {
            let f = cat.rel_derived(funcid, || {
                implementation_find(cat, funcid, true).map(|(f, s)| Found::<true>(f, s))
            })?;
            (f.0.clone(), f.1)
        }
        false => {
            let f = cat.rel_derived(funcid, || {
                implementation_find(cat, funcid, false).map(|(f, s)| Found::<false>(f, s))
            })?;
            (f.0.clone(), f.1)
        }
    })
}

fn implementation_find(cat: &CatalogSnapshot, funcid: Oid, ctx: bool) -> Result<(Impl, bool)> {
    let p = cat.proc(funcid).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for function %u", funcid
        )
    })?;
    if p.prolang == catalog::SQL_LANGUAGE_ID || crate::spi::is_proc_language(cat, p.prolang) {
        return Ok((Impl::Sql, p.proisstrict));
    }
    if p.prolang == catalog::C_LANGUAGE_ID {
        // an extension's C symbol: the extension API, else crates/contrib
        if let Some(s) = cat.ext_strict(funcid) {
            return Ok((Impl::Support(s), p.proisstrict));
        }
        use crate::funccmds::{ExtFn, ExtSetFn};
        let set = |f| Ok((Impl::Native(Native::ExtSet(f)), p.proisstrict));
        match (p.probin.as_deref()).and_then(|l| crate::funccmds::ext_function(cat, l, &p.prosrc)) {
            Some(ext::Function::WithCx(f)) => return Ok((Impl::Ext(ExtFn(f)), p.proisstrict)),
            Some(ext::Function::WithCxSet(f)) => return set(ExtSetFn(f)),
            _ => {}
        }
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "C-language function %s is not implemented", &p.proname
        ));
    }
    if p.prolang != catalog::INTERNAL_LANGUAGE_ID {
        let lang = cat.language(p.prolang).map_or("", |l| l.lanname.as_str());
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "functions in language \"%s\" are not supported yet", lang
        ));
    }
    if let Some(n) = super::funcs::regex_native(&p.prosrc) {
        return Ok((Impl::Native(n), p.proisstrict));
    }
    // long loops that poll for cancel (CHECK_FOR_INTERRUPTS)
    if matches!(p.prosrc.as_str(), "repeat" | "replace_text")
        && let Some(n) = super::funcs::native(&p.prosrc)
    {
        return Ok((Impl::Native(n), p.proisstrict));
    }
    // case mapping depends on the call's collation
    if matches!(
        p.prosrc.as_str(),
        "lower"
            | "upper"
            | "initcap"
            | "casefold"
            | "texticlike"
            | "texticnlike"
            | "nameiclike"
            | "nameicnlike"
    ) && let Some(n) = super::funcs::native(&p.prosrc)
    {
        return Ok((Impl::Native(n), p.proisstrict));
    }
    // functions of text's bytes in a database that stores other bytes than UTF8
    if matches!(
        p.prosrc.as_str(),
        "textoctetlen"
            | "bpcharoctetlen"
            | "md5_text"
            | "ascii"
            | "chr"
            | "hashtext"
            | "hashtextextended"
            | "hashbpchar"
            | "hashbpcharextended"
            | "hashname"
            | "hashnameextended"
            | "jsonb_lt"
            | "jsonb_le"
            | "jsonb_gt"
            | "jsonb_ge"
            | "jsonb_cmp"
            | "jsonb_hash"
            | "jsonb_hash_extended"
    ) && types::mb::stored_differently(cat.encoding())
        && let Some(n) = super::funcs::native(&p.prosrc)
    {
        return Ok((Impl::Native(n), p.proisstrict));
    }
    // SQL_ASCII: a character is a byte (P1-350e)
    if matches!(
        p.prosrc.as_str(),
        "textlen" | "bpcharlen" | "textpos" | "ascii" | "chr"
    ) && cat.encoding() == "SQL_ASCII"
        && let Some(n) = super::funcs::native(&p.prosrc)
    {
        return Ok((Impl::Native(n), p.proisstrict));
    }
    // comparisons of types whose ordering needs the catalog
    if ctx {
        let n = (super::record::cmp_native(&p.prosrc))
            .or_else(|| super::arrayfuncs::cmp_native(&p.prosrc));
        if let Some(n) = n {
            return Ok((Impl::Native(n), p.proisstrict));
        }
    }
    let f = match (types::builtin_full(&p.prosrc).map(Impl::Full))
        .or_else(|| cat.builtin(funcid).map(Impl::Builtin))
        .or_else(|| local_builtin(&p.prosrc).map(Impl::Builtin))
        .or_else(|| types::builtin_cx(&p.prosrc).map(Impl::Cx))
    {
        Some(f) => f,
        None => match super::funcs::native(&p.prosrc) {
            Some(n) if p.prolang == catalog::INTERNAL_LANGUAGE_ID => Impl::Native(n),
            // typinput / typoutput of a built-in type, called by name
            _ if p.prosrc.ends_with("in")
                && p.proargtypes.first() == Some(&2275)
                && p.prorettype != 2275 =>
            {
                Impl::Native(Native::Scalar(super::funcs::io_in))
            }
            _ if p.prosrc.ends_with("out") && p.prorettype == 2275 && p.proargtypes.len() == 1 => {
                Impl::Native(Native::Scalar(super::funcs::io_out))
            }
            _ if p.prosrc.ends_with("send") && p.prorettype == 17 && p.proargtypes.len() == 1 => {
                Impl::Native(Native::Scalar(super::adminfuncs::io_send))
            }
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

/// The comparison function `funcid` (a btree support function 1) for
/// sorting and merging: for types whose ordering needs the catalog (enum
/// sort order, records, arrays and ranges of any type) the catalog-aware
/// one, else the plain built-in. Under ICU collation `coll`, the string
/// comparisons compare with the collator.
pub fn sort_function(cat: &CatalogSnapshot, funcid: Oid, coll: Oid) -> Result<types::Support> {
    if let Some(f) = cat.collated_builtin(funcid, coll) {
        return Ok(f);
    }
    if let Some(s) = cat.cmp_support_any(funcid)? {
        return Ok(s);
    }
    Ok(function_support(cat, funcid)?.0)
}

/// `ExecInitExprRec`'s RowCompareExpr: each column's btree comparison
/// function, under its own collation (out of [`compile`]'s stack frame).
fn row_compare_procs(cat: &CatalogSnapshot, r: &RowCompareExpr) -> Result<Vec<types::Support>> {
    let mut cmps = Vec::new();
    let colls = r.inputcollids.iter().copied().chain(std::iter::repeat(0));
    for ((op, fam), coll) in r.opnos.iter().zip(&r.opfamilies).zip(colls) {
        let o = cat.oper(*op).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for operator %u", *op
            )
        })?;
        let p = cat.amproc(*fam, o.oprleft, o.oprright, 1).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "missing support function %d(%u,%u) in opfamily %u", 1, o.oprleft, o.oprright, *fam
            )
        })?;
        cmps.push(collated_support(cat, p.amproc, coll)?);
    }
    Ok(cmps)
}

/// [`function_support`] under collation `coll`: ICU string comparisons,
/// equality and hashing as the collation has them (`collated_builtin`).
pub fn collated_support(cat: &CatalogSnapshot, funcid: Oid, coll: Oid) -> Result<types::Support> {
    match cat.collated_builtin(funcid, coll) {
        Some(f) => Ok(f),
        None => Ok(function_support(cat, funcid)?.0),
    }
}

/// [`function`], with the comparison and hash functions of records (and
/// arrays of them) resolved against the catalog's record directory.
pub fn function_support(cat: &CatalogSnapshot, funcid: Oid) -> Result<(types::Support, bool)> {
    // text hashes of the bytes stored (P1-350a, types::encoded_hash)
    let enc = cat.encoding();
    if types::mb::stored_differently(enc)
        && let Some(p) = cat.proc(funcid)
        && let Some(s) = types::encoded_hash(&p.prosrc, enc)
    {
        return Ok((s, p.proisstrict));
    }
    if let Some(p) = cat.proc(funcid)
        && p.prolang == catalog::INTERNAL_LANGUAGE_ID
        && let Some(s) = super::record::record_support(cat, &p.prosrc)
    {
        return Ok((s, p.proisstrict));
    }
    // user SQL-language support functions (hash opclass procs)
    if let Some(p) = cat.proc(funcid)
        && matches!(implementation(cat, funcid), Ok((Impl::Sql, _)))
        && let Some(s) = crate::partsupport::sql_support(cat, funcid)?
    {
        return Ok((s, p.proisstrict));
    }
    if let Some(s) = cat.ext_strict(funcid) {
        return Ok((s, cat.proc(funcid).is_some_and(|p| p.proisstrict)));
    }
    // a user function the executor calls with a context (types::SupportCx)
    if let Some(p) = cat.proc(funcid)
        && matches!(implementation(cat, funcid), Ok((Impl::Sql, _)))
    {
        return Ok((types::Support::proc(funcid), p.proisstrict));
    }
    let (f, strict) = function(cat, funcid)?;
    Ok((types::Support::from(f), strict))
}

/// A strict [`types::Builtin`] function `funcid` (operators, sort and
/// aggregate support functions) and whether it's strict.
pub fn function(cat: &CatalogSnapshot, funcid: Oid) -> Result<(Builtin, bool)> {
    match implementation_in(cat, funcid, false)? {
        (Impl::Builtin(f), strict) => Ok((f, strict)),
        // json/jsonb comparison and hashing: registered in the full form too
        (Impl::Full(_), strict) if cat.builtin(funcid).is_some() => {
            Ok((cat.builtin(funcid).unwrap(), strict))
        }
        // regexp operators (session cache natives): the cache-free built-in
        (Impl::Native(_), strict)
            if cat
                .proc(funcid)
                .is_some_and(|p| types::builtin(&p.prosrc).is_some()) =>
        {
            Ok((
                types::builtin(&cat.proc(funcid).unwrap().prosrc).unwrap(),
                strict,
            ))
        }
        // range and enum comparisons: the catalog-free versions
        (_, strict)
            if cat
                .proc(funcid)
                .is_some_and(|p| types::range::sort_builtin(&p.prosrc).is_some()) =>
        {
            Ok((
                types::range::sort_builtin(&cat.proc(funcid).unwrap().prosrc).unwrap(),
                strict,
            ))
        }
        _ => Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "function %s is not implemented yet",
            cat.proc(funcid).map_or("", |p| p.proname.as_str())
        )),
    }
}

/// A function written in SQL or a procedural language (not built in).
pub fn is_sql_impl(cat: &CatalogSnapshot, funcid: Oid) -> bool {
    matches!(implementation(cat, funcid), Ok((Impl::Sql, _)))
}

/// The arguments of a call, defaults added, compiled, and their types.
fn call_args(
    cat: &CatalogSnapshot,
    f: &FuncExpr,
    layout: &Layout,
) -> Result<(Vec<ExprState>, Vec<Oid>)> {
    // (all arguments given, none named: they are already in parameter
    // order with no defaults to add, so compile them in place instead of
    // from a deep copy, which each nested call level would copy again)
    let all_given = cat
        .proc(f.funcid)
        .is_some_and(|p| f.args.len() >= p.pronargs as usize);
    if all_given && !f.args.iter().any(|a| matches!(a, Expr::NamedArg(_))) {
        let args = (f.args.iter())
            .map(|e| compile(cat, e, layout))
            .collect::<Result<_>>()?;
        return Ok((args, f.args.iter().map(Expr::typ).collect()));
    }
    let exprs = expand_function_arguments(cat, f)?;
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
    let set = match imp {
        Impl::Native(Native::Set(set)) => SetImpl::Native(set),
        Impl::Native(Native::ExtSet(set)) => SetImpl::Ext(set),
        Impl::Sql => {
            // The call evaluates its arguments itself.
            let call = super::sqlfunc::SqlFnCall::new(
                f.funcid,
                f.funcresulttype,
                f.inputcollid,
                false,
                args,
                argtypes.clone(),
            );
            return Ok(SetCall {
                f: SetImpl::Sql(Box::new(call)),
                funcid: f.funcid,
                strict: false,
                args: Vec::new(),
                argtypes,
                rettype: f.funcresulttype,
                variadic: f.funcvariadic,
                collation: f.inputcollid,
                coldefs: Vec::new(),
                form: None,
                scalar: false,
                null_row: None,
                first_cat: None,
            });
        }
        _ => {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "function %s is not implemented yet",
                cat.proc(f.funcid).map_or("", |p| p.proname.as_str())
            ));
        }
    };
    Ok(SetCall {
        f: set,
        funcid: f.funcid,
        strict,
        args,
        argtypes,
        rettype: f.funcresulttype,
        variadic: f.funcvariadic,
        collation: f.inputcollid,
        coldefs: Vec::new(),
        form: None,
        scalar: false,
        null_row: cat.proc(f.funcid).filter(|p| !p.proretset).map(|p| {
            p.proargmodes.as_ref().map_or(1, |m| {
                m.iter()
                    .filter(|&&c| matches!(c, b'o' | b'b' | b't'))
                    .count()
            })
        }),
        // matches src/backend/utils/adt/jsonfuncs.c populate_record_worker
        // (fn_extra) / update_cached_tupdesc: the row type of the first call
        first_cat: cat
            .proc(f.funcid)
            .filter(|p| super::jsonfuncs::caches_rowtype(&p.prosrc))
            .map(|_| Default::default()),
    })
}

/// The default btree comparison function of `typ`
/// (`TYPECACHE_CMP_PROC`).
pub(super) fn type_cmp(cat: &CatalogSnapshot, typ: Oid, coll: Oid) -> Result<types::Support> {
    let opc = cat
        .default_opclass(typ, crate::analyze::BTREE_AM_OID)?
        .and_then(|o| cat.opclass(o));
    let proc = opc.and_then(|o| cat.amproc(o.opcfamily, o.opcintype, o.opcintype, 1));
    match proc {
        Some(p) => match cat.collated_builtin(p.amproc, coll) {
            Some(f) => Ok(f),
            None => Ok(function_support(cat, p.amproc)?.0),
        },
        None => Err(error!(
            sqlstate::UNDEFINED_FUNCTION,
            "could not identify a comparison function for type %s",
            cat.typ(typ).map_or(String::new(), |t| t.typname.clone())
        )),
    }
}

/// The default expressions of parameters `params` (0-based) of function
/// `funcid` (`fetch_function_defaults`, clauses.c).
pub fn function_defaults(
    cat: &CatalogSnapshot,
    funcid: Oid,
    params: impl IntoIterator<Item = usize>,
) -> Result<Vec<Expr>> {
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
    let first = (p.pronargs as usize).checked_sub(defaults.len());
    params
        .into_iter()
        .map(|i| {
            first
                .and_then(|f| defaults.get(i.checked_sub(f)?).cloned())
                .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "not enough default arguments"))
        })
        .collect()
}

/// `expand_function_arguments` (clauses.c): the arguments of a call in
/// parameter order, named ones moved into place
/// (`reorder_function_arguments`) and defaults filled in.
// ponytail: no recheck_cast_function_args, so a default of a polymorphic
// parameter keeps its stored type.
pub fn expand_function_arguments(cat: &CatalogSnapshot, f: &FuncExpr) -> Result<Vec<Expr>> {
    expand_args(cat, f.funcid, &f.args)
}

/// [`expand_function_arguments`] of a call of `funcid` with `args` (also
/// window functions).
pub fn expand_args(cat: &CatalogSnapshot, funcid: Oid, args: &[Expr]) -> Result<Vec<Expr>> {
    let pronargs = cat.proc(funcid).map_or(0, |p| p.pronargs as usize);
    let mut slots: Vec<Option<Expr>> = vec![None; pronargs.max(args.len())];
    for (i, a) in args.iter().enumerate() {
        let (at, e) = match a {
            Expr::NamedArg(n) => (n.argnumber as usize, &n.arg),
            e => (i, e),
        };
        match slots.get_mut(at) {
            Some(s @ None) => *s = Some(e.clone()),
            _ => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "too many function arguments"
                ));
            }
        }
    }
    let missing: Vec<usize> = (0..slots.len()).filter(|&i| slots[i].is_none()).collect();
    let filled = !missing.is_empty();
    let mut defaults = function_defaults(cat, funcid, missing)?.into_iter();
    let mut out: Vec<Expr> = slots
        .into_iter()
        .map(|s| s.or_else(|| defaults.next()).expect("one default per hole"))
        .collect();
    if filled && let Some(p) = cat.proc(funcid) {
        recheck_cast_function_args(cat, &mut out, p)?;
    }
    Ok(out)
}

/// `recheck_cast_function_args` (parse_func.c): after defaults of a
/// polymorphic function are added, resolve the polymorphic types again and
/// coerce the arguments (an unknown-typed default, say) to them.
fn recheck_cast_function_args(
    cat: &CatalogSnapshot,
    args: &mut [Expr],
    p: &catalog::PgProc,
) -> Result<()> {
    let mut declared = p.proargtypes.clone();
    if args.len() != declared.len() || !declared.iter().any(|&t| crate::analyze::is_polymorphic(t))
    {
        return Ok(());
    }
    let sp = bare_search_path();
    let cx = bare_cx(cat, &sp);
    let actual: Vec<Oid> = args.iter().map(Expr::typ).collect();
    cx.enforce_generic_type_consistency(&actual, &mut declared, p.prorettype)?;
    cx.make_fn_arguments(args, &actual, &declared)
}

fn bare_search_path() -> catalog::SearchPath {
    catalog::SearchPath {
        path: vec![],
        creation: None,
        temp_creation_pending: false,
        temp: None,
        role: 0,
        backend: None,
    }
}

fn bare_cx<'a>(cat: &'a CatalogSnapshot, sp: &'a catalog::SearchPath) -> crate::analyze::Cx<'a> {
    crate::analyze::Cx {
        cat,
        sp,
        sql: "",
        dt: crate::exec::typeio::default_dt_in(cat.encoding()),
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    }
}

/// `resolve_polymorphic_tupdesc`: the polymorphic column types in `cols`
/// resolved from the call's actual argument types.
pub(crate) fn resolve_polymorphic(
    cat: &CatalogSnapshot,
    actual: &[Oid],
    declared: &[Oid],
    mut cols: Vec<Oid>,
) -> Result<Vec<Oid>> {
    let sp = bare_search_path();
    let cx = bare_cx(cat, &sp);
    for t in cols
        .iter_mut()
        .filter(|t| crate::analyze::is_polymorphic(**t))
    {
        *t = cx.enforce_generic_type_consistency(actual, &mut declared.to_vec(), *t)?;
    }
    Ok(cols)
}

/// `ExecInitExpr`.
/// A domain's NOT NULL and CHECK constraints, its base domains' first
/// (typcache.c `load_domaintype_info`), each level's by name.
pub(crate) fn domain_constraints(
    cat: &CatalogSnapshot,
    typ: Oid,
) -> Result<(bool, Vec<(String, Expr)>)> {
    let mut notnull = false;
    let mut out = Vec::new();
    let mut t = typ;
    while let Some(ty) = cat.typ(t).filter(|ty| ty.typtype == b'd') {
        notnull |= ty.typnotnull;
        let mut cs: Vec<_> = (cat.rows.constraint.iter())
            .filter(|c| c.contypid == t && c.contype == b'c')
            .collect();
        cs.sort_by(|a, b| b.conname.cmp(&a.conname));
        for c in cs {
            let bin = c.conbin.as_deref().unwrap_or_default();
            out.push((c.conname.clone(), crate::nodes::read::string_to_node(bin)?));
        }
        t = ty.typbasetype;
    }
    out.reverse();
    Ok((notnull, out))
}

/// `domain_check` with no session to run expressions in: the checks
/// constant-folded over `v` (built-in immutable functions only).
fn domain_check_folded(
    io: &super::typeio::IoCx,
    typ: Oid,
    notnull: bool,
    checks: Vec<(String, Expr)>,
    v: Option<Datum>,
) -> Result<()> {
    fn subst(e: &mut Expr, v: &Option<Datum>) {
        if let Expr::CoerceToDomainValue(c) = e {
            *e = Expr::Const(Const {
                consttype: c.type_id,
                consttypmod: c.type_mod,
                constcollid: c.collation,
                constlen: -1,
                value: v.clone(),
                location: c.location,
            });
            return;
        }
        for c in e.children_mut() {
            subst(c, v);
        }
    }
    let with_type = |mut e: errors::PgError, con: Option<&String>| {
        if let Some(t) = io.cat.typ(typ) {
            e.schema = io.cat.namespace(t.typnamespace).map(|n| n.nspname.clone());
            e.datatype = Some(t.typname.clone());
        }
        e.constraint = con.cloned();
        e
    };
    let name = || crate::analyze::format_type_be(io.cat, io.sp, typ);
    if notnull && v.is_none() {
        return Err(with_type(
            error!(
                sqlstate::NOT_NULL_VIOLATION,
                "domain %s does not allow null values",
                name()
            ),
            None,
        ));
    }
    for (con, mut chk) in checks {
        subst(&mut chk, &v);
        crate::plan::fold_consts(io.cat, &mut chk);
        match chk {
            Expr::Const(c) if c.value.as_ref().is_some_and(|b| !b.as_bool()) => {
                return Err(with_type(
                    error!(
                        sqlstate::CHECK_VIOLATION,
                        "value for domain %s violates check constraint \"%s\"",
                        name(),
                        &con
                    ),
                    Some(&con),
                ));
            }
            Expr::Const(_) => {}
            _ => {
                let t = io
                    .cat
                    .typ(typ)
                    .map_or(typ.to_string(), |t| t.typname.clone());
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "input of type %s is not supported yet", t
                ));
            }
        }
    }
    Ok(())
}

/// `domain_check`: `v` against the constraints of domain `typ`, where there
/// is no plan to hold a `CoerceToDomain` (type input, COPY).
pub(crate) fn domain_check(io: &super::typeio::IoCx, typ: Oid, v: Option<Datum>) -> Result<()> {
    let (notnull, checks) = domain_constraints(io.cat, typ)?;
    if !notnull && checks.is_empty() {
        return Ok(());
    }
    let base = io.cat.base_type(typ);
    let arg = Expr::Const(Const {
        consttype: base,
        consttypmod: -1,
        constcollid: 0,
        constlen: -1,
        value: v.clone(),
        location: Loc(-1),
    });
    let e = Expr::CoerceToDomain(CoerceToDomain {
        arg: Box::new(arg),
        resulttype: typ,
        resulttypmod: -1,
        resultcollid: 0,
        coercionformat: parser::ast::CoercionForm::ImplicitCast,
        location: Loc(-1),
    });
    let st = compile(io.cat, &e, &Layout::new())?;
    let Some(env) = io.env else {
        // Parse analysis (a domain inside a range or array literal): each
        // check folded over the value, if it folds.
        return domain_check_folded(io, typ, notnull, checks, v);
    };
    let snapshot = env.xact.snapshot();
    let ecx = super::ExecCx {
        cluster: env.xact.cluster(),
        xact: env.xact,
        snapshot: &snapshot,
        xact_snapshot: false,
        read_only: env.read_only,
        io: super::typeio::IoCx {
            cat: io.cat,
            sp: io.sp,
            cfg: io.cfg,
            dt: io.dt,
            env: io.env,
        },
        cancel: env.cancel,
        notices: Default::default(),
        params: Default::default(),
        ext_params: Vec::new(),
        root: std::ptr::null(),
        scan_read_only: false,
        epq: Default::default(),
        crosscheck: None,
        pscans: Default::default(),
        queues: Default::default(),
        cte_plans: &[],
        cte_params: &[],
        ctes: Vec::new(),
        worktables: Default::default(),
        instr: None,
        cte_after: Default::default(),
        cte_runs: Default::default(),
        select_after: Default::default(),
        modified_cols: Default::default(),
        direct_row: Default::default(),
        held: Default::default(),
        param_gen: Default::default(),
        subplans_cached: Default::default(),
        subplan_nodes: Default::default(),
        procs: Default::default(),
        fn_cache: Default::default(),
        initplans: Default::default(),
    };
    st.eval(&[], &ecx, None).map(drop)
}

/// Functions that call `check_collation_set`: text and bpchar comparisons.
fn collation_checked(cat: &CatalogSnapshot, funcid: Oid) -> bool {
    cat.proc(funcid).is_some_and(|p| {
        p.prolang == catalog::INTERNAL_LANGUAGE_ID
            && matches!(
                p.prosrc.as_str(),
                "texteq"
                    | "textne"
                    | "text_lt"
                    | "text_le"
                    | "text_gt"
                    | "text_ge"
                    | "bttextcmp"
                    | "text_larger"
                    | "text_smaller"
                    | "bpchareq"
                    | "bpcharne"
                    | "bpcharlt"
                    | "bpcharle"
                    | "bpchargt"
                    | "bpcharge"
                    | "bpcharcmp"
                    | "text_starts_with"
            )
    })
}

/// [`compile`] for an expression the executor reads from the catalogs
/// (CHECK constraints, index expressions, partition keys, trigger WHEN):
/// `ExecInitFunc`'s EXECUTE check as the current user, the error deferred
/// to the first evaluation.
pub(crate) fn compile_checked(cx: &ExecCx, e: &Expr, layout: &Layout) -> Result<ExprState> {
    let cat = cx.io.cat;
    let st = compile(cat, e, layout)?;
    Ok(match cx.io.env {
        Some(env) => match crate::aclchk::check_expr_funcs(cat, env.role, env.superuser, e) {
            Err(err) => ExprState::Denied(Box::new(err)),
            Ok(()) => st,
        },
        None => st,
    })
}

pub fn compile(cat: &CatalogSnapshot, e: &Expr, layout: &Layout) -> Result<ExprState> {
    errors::check_stack_depth()?;
    let c = |e: &Expr| compile(cat, e, layout);
    let all = |l: &[Expr]| l.iter().map(c).collect::<Result<Vec<_>>>();
    Ok(match e {
        Expr::Var(v) => ExprState::Slot(*layout.get(&var_key(v)).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "variable not found in subplan target list"
            )
        })?),
        // a copy of its own: the plan's is shared with parallel workers,
        // whose per-row clones would contend on one reference count
        Expr::Const(k) => ExprState::Const(match &k.value {
            Some(Datum::ByRef(b)) => Some(Datum::from_bytes(&b[..])),
            v => v.clone(),
        }),
        Expr::NamedArg(n) => c(&n.arg)?,
        Expr::Func(f) if f.inputcollid == 0 && collation_checked(cat, f.funcid) => {
            let mut f = f.clone();
            f.inputcollid = 100;
            ExprState::NeedColl(Box::new(c(&Expr::Func(f))?))
        }
        Expr::Op(o)
            if o.inputcollid == 0 && o.kind == OpKind::Op && collation_checked(cat, o.opfuncid) =>
        {
            let mut o = o.clone();
            o.inputcollid = 100;
            ExprState::NeedColl(Box::new(c(&Expr::Op(o))?))
        }
        Expr::Func(f) => {
            if f.funcretset {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "set-valued function called in context that cannot accept a set"
                ));
            }
            let (imp, strict) = implementation(cat, f.funcid)?;
            let f_funcid = f.funcid;
            let (args, mut argtypes) = call_args(cat, f, layout)?;
            let mut rettype = f.funcresulttype;
            if matches!(imp, Impl::Native(Native::Scalar(_))) {
                super::funcs::io_retarget(cat, f.funcid, &mut argtypes, &mut rettype);
            }
            match imp {
                Impl::Sql => ExprState::SqlFunc(Box::new(super::sqlfunc::SqlFnCall::new(
                    f.funcid,
                    f.funcresulttype,
                    f.inputcollid,
                    strict,
                    args,
                    argtypes,
                ))),
                Impl::Builtin(f_builtin) => match cat.collated_builtin(f.funcid, f.inputcollid) {
                    Some(c) => ExprState::Collated { f: c, strict, args },
                    None => func(f_builtin, strict, args),
                },
                Impl::Cx(f) => ExprState::FuncCx { f, strict, args },
                Impl::Support(f) => ExprState::Collated { f, strict, args },
                Impl::Full(f) => ExprState::FuncFull { f, strict, args },
                Impl::Ext(f) => ExprState::Ext {
                    f,
                    funcid: f_funcid,
                    strict,
                    args,
                    argtypes,
                    rettype,
                },
                Impl::Native(Native::Scalar(func)) => ExprState::Native(Box::new(NativeCall {
                    // pg_column_size of anything but a column is its in-memory size
                    // ponytail: a value from a slot counts as stored (short
                    // header); stock packs it only once a node stored the tuple
                    // (Sort, Material, Hash), not through a scan's projection
                    f: match (cat.proc(f.funcid), args.first()) {
                        (Some(p), Some(a))
                            if p.prosrc == "pg_column_size" && !matches!(a, ExprState::Slot(_)) =>
                        {
                            match super::funcs::native("pg_column_size_mem") {
                                Some(Native::Scalar(m)) => m,
                                _ => func,
                            }
                        }
                        _ => func,
                    },
                    strict,
                    args,
                    argtypes,
                    rettype,
                    variadic: f.funcvariadic,
                    collation: f.inputcollid,
                    stale: cat.proc(f.funcid).is_some_and(|p| {
                        p.prosrc.starts_with("pg_get_viewdef")
                            || p.prosrc.starts_with("pg_get_ruledef")
                    }),
                })),
                Impl::Native(Native::Set(_) | Native::ExtSet(_)) => {
                    let mut call = compile_set_call(cat, f, layout)?;
                    call.make_record(cat, f)?;
                    if call.form.is_none()
                        && !matches!(call.f, SetImpl::Native(_) | SetImpl::Ext(_))
                    {
                        return Err(crate::analyze::not_supported(
                            "functions returning records outside FROM",
                        ));
                    }
                    ExprState::RowCall(Box::new(call))
                }
            }
        }
        Expr::Op(o) => {
            if o.kind == OpKind::Op
                && let (Impl::Sql, strict) = implementation(cat, o.opfuncid)?
            {
                return Ok(ExprState::SqlFunc(Box::new(
                    super::sqlfunc::SqlFnCall::new(
                        o.opfuncid,
                        o.opresulttype,
                        o.inputcollid,
                        strict,
                        all(&o.args)?,
                        o.args.iter().map(Expr::typ).collect(),
                    ),
                )));
            }
            if o.kind == OpKind::Op
                && let (Impl::Native(Native::Scalar(func)), strict) =
                    implementation(cat, o.opfuncid)?
            {
                return Ok(ExprState::Native(Box::new(NativeCall {
                    f: func,
                    strict,
                    args: all(&o.args)?,
                    argtypes: o.args.iter().map(Expr::typ).collect(),
                    rettype: o.opresulttype,
                    variadic: false,
                    collation: o.inputcollid,
                    stale: false,
                })));
            }
            if o.kind == OpKind::Op {
                match implementation(cat, o.opfuncid)? {
                    (Impl::Cx(f), strict) => {
                        return Ok(ExprState::FuncCx {
                            f,
                            strict,
                            args: all(&o.args)?,
                        });
                    }
                    (Impl::Full(f), strict) => {
                        return Ok(ExprState::FuncFull {
                            f,
                            strict,
                            args: all(&o.args)?,
                        });
                    }
                    (Impl::Ext(f), strict) => {
                        return Ok(ExprState::Ext {
                            f,
                            funcid: o.opfuncid,
                            strict,
                            args: all(&o.args)?,
                            argtypes: o.args.iter().map(Expr::typ).collect(),
                            rettype: o.opresulttype,
                        });
                    }
                    (Impl::Support(f), strict) => {
                        return Ok(ExprState::Collated {
                            f,
                            strict,
                            args: all(&o.args)?,
                        });
                    }
                    _ => {}
                }
            }
            let args = all(&o.args)?;
            match o.kind {
                OpKind::Op => {
                    let (f, strict) = function(cat, o.opfuncid)?;
                    match cat.collated_builtin(o.opfuncid, o.inputcollid) {
                        Some(c) => ExprState::Collated { f: c, strict, args },
                        None => func(f, strict, args),
                    }
                }
                OpKind::Distinct | OpKind::NullIf
                    if matches!(implementation(cat, o.opfuncid)?, (Impl::Sql, _)) =>
                {
                    let (_, strict) = implementation(cat, o.opfuncid)?;
                    let [a, b]: [ExprState; 2] = args.try_into().ok().unwrap();
                    let call = super::sqlfunc::SqlFnCall::new(
                        o.opfuncid,
                        o.opresulttype,
                        o.inputcollid,
                        strict,
                        Vec::new(),
                        o.args.iter().map(Expr::typ).collect(),
                    );
                    ExprState::SqlCmp(o.kind == OpKind::NullIf, Box::new([a, b]), Box::new(call))
                }
                OpKind::Distinct | OpKind::NullIf => {
                    let func = collated_support(cat, o.opfuncid, o.inputcollid)?;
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
            let mut sql = None;
            let (func, strict, fcx) = match implementation(cat, o.opfuncid) {
                Ok((Impl::Cx(f), strict)) => (
                    types::Support::from(types::builtin("int4eq").unwrap()),
                    strict,
                    Some(f),
                ),
                Ok((Impl::Sql, strict)) => {
                    sql = Some(Box::new(super::sqlfunc::SqlFnCall::new(
                        o.opfuncid,
                        types::typoid::BOOL,
                        o.inputcollid,
                        strict,
                        Vec::new(),
                        vec![
                            o.args[0].typ(),
                            cat.element_type(cat.base_type(o.args[1].typ())),
                        ],
                    )));
                    (
                        types::Support::from(types::builtin("int4eq").unwrap()),
                        strict,
                        None,
                    )
                }
                _ => {
                    let (f, s) = function_support(cat, o.opfuncid)?;
                    let f = cat.collated_builtin(o.opfuncid, o.inputcollid).unwrap_or(f);
                    (f, s, None)
                }
            };
            let et = cat.element_type(cat.base_type(o.args[1].typ()));
            let elem = elem_info(cat, et)?;
            let array = c(&o.args[1])?;
            let items = match &array {
                ExprState::Const(Some(a)) => Array::decode(a.as_bytes(), &elem)
                    .ok()
                    .map(|a| a.items.into_boxed_slice()),
                _ => None,
            };
            let cmp = (fcx.is_none() && sql.is_none())
                .then(|| Cmp::of(&func))
                .flatten();
            ExprState::ScalarArrayOp {
                cmp,
                f: func,
                fcx,
                sql,
                strict,
                use_or: o.use_or,
                scalar: Box::new(c(&o.args[0])?),
                array: Box::new(array),
                items,
                elem,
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
        Expr::JsonValueExpr(j) => c(j.formatted_expr.as_ref().unwrap_or(&j.raw_expr))?,
        Expr::JsonConstructor(k) => {
            use crate::nodes::JsonCtorType as T;
            // JSON() without UNIQUE KEYS and JSON_SERIALIZE() are their first argument.
            if k.func.is_none()
                && ((k.ctype == T::Parse && !k.unique) || k.ctype == T::Serialize)
                && k.coercion.is_none()
            {
                return c(&k.args[0]);
            }
            ExprState::JsonCtor(Box::new(super::sqljson::JsonCtor {
                ctype: k.ctype,
                jsonb: k.returning.format.format_type == parser::ast::JsonFormatType::Jsonb,
                absent_on_null: k.absent_on_null,
                unique: k.unique,
                args: all(&k.args)?,
                argtypes: k.args.iter().map(Expr::typ).collect(),
                func: k.func.as_ref().map(c).transpose()?,
                coercion: k.coercion.as_ref().map(c).transpose()?,
            }))
        }
        Expr::JsonExpr(j) => {
            ExprState::JsonExpr(Box::new(super::sqljson::compile_json_expr(cat, j, &c)?))
        }
        Expr::JsonIsPredicate(p) => ExprState::JsonIs(Box::new(super::sqljson::JsonIs {
            arg: c(&p.expr)?,
            item_type: p.item_type,
            unique_keys: p.unique_keys,
            base_type: p.expr_base_type,
        })),
        Expr::Relabel(r) => c(&r.arg)?,
        Expr::Collate(r) => c(&r.arg)?,
        // NULL when the RETURNING OLD/NEW row doesn't exist
        Expr::Returning(r) => {
            let bit = if r.retold { OLD_VARNO } else { NEW_VARNO };
            match layout.get(&(bit, 0)) {
                Some(&m) => ExprState::IfPresent(m, Box::new(c(&r.retexpr)?)),
                None => c(&r.retexpr)?,
            }
        }
        Expr::ConvertRowtype(cr) => {
            let desc = super::record::named_desc(cat, cr.resulttype)?;
            ExprState::ConvertRowtype {
                arg: Box::new(c(&cr.arg)?),
                to: cr.resulttype,
                stamp: super::record::stamp(cat, cr.resulttype, &desc)?,
                desc,
            }
        }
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
            cmp: type_cmp(cat, m.minmaxtype, m.inputcollid)?,
            greatest: m.op == parser::ast::MinMaxOp::IsGreatest,
            args: all(&m.args)?,
        },
        Expr::Array(a) => ExprState::Array {
            elem: elem_info(cat, a.element_typeid)?,
            multidims: a.multidims,
            elems: all(&a.elements)?,
        },
        Expr::ArrayCoerce(a) => {
            let from = cat.element_type(cat.base_type(a.arg.typ()));
            let to = cat.element_type(a.resulttype);
            ExprState::ArrayCoerce {
                arg: Box::new(c(&a.arg)?),
                elemexpr: Box::new(c(&a.elemexpr)?),
                from: elem_info(cat, from)?,
                to: elem_info(cat, to)?,
            }
        }
        Expr::SubscriptingRef(r) => {
            let opt = |l: &[Option<Expr>]| {
                l.iter()
                    .map(|e| e.as_ref().map(c).transpose())
                    .collect::<Result<Vec<_>>>()
            };
            ExprState::Subscript(Box::new(SubscriptState {
                container: c(&r.refexpr)?,
                upper: opt(&r.refupperindexpr)?,
                lower: opt(&r.reflowerindexpr)?,
                slice: !r.reflowerindexpr.is_empty(),
                assign: r.refassgnexpr.as_ref().map(c).transpose()?,
                nested: r
                    .refassgnexpr
                    .as_ref()
                    .is_some_and(is_assignment_indirection),
                elem: elem_info(cat, r.refelemtype)?,
                ext: ext_subscripting(cat, r.refcontainertype),
                fixed: cat
                    .typ(r.refcontainertype)
                    .filter(|t| t.typsubscript == RAW_ARRAY_SUBSCRIPT_HANDLER)
                    .map(|t| t.typlen as i32),
                jsonb: (cat.typ(r.refcontainertype).map(|t| t.typsubscript)
                    == Some(JSONB_SUBSCRIPT_HANDLER))
                .then(|| {
                    r.refupperindexpr
                        .iter()
                        .map(|e| e.as_ref().is_some_and(|e| e.typ() == types::typoid::INT4))
                        .collect()
                }),
            }))
        }
        Expr::CoerceToDomain(d) => {
            let (notnull, cons) = domain_constraints(cat, d.resulttype)?;
            ExprState::Domain {
                arg: Box::new(c(&d.arg)?),
                typ: d.resulttype,
                notnull,
                checks: cons
                    .into_iter()
                    .map(|(n, e)| Ok((n, compile(cat, &e, layout)?)))
                    .collect::<Result<_>>()?,
            }
        }
        Expr::CoerceToDomainValue(_) => ExprState::CaseTest,
        Expr::SqlValueFunction(f)
            if types::datetime::sql_value_function(f.op, -1, typeio::default_dt()).is_some() =>
        {
            ExprState::DateTimeValue(f.op, f.typmod)
        }
        Expr::SqlValueFunction(f) => match super::funcs::sql_value_function(f.op) {
            Some(func) => ExprState::Native(Box::new(NativeCall {
                f: func,
                strict: false,
                args: Vec::new(),
                argtypes: Vec::new(),
                rettype: 0,
                variadic: false,
                collation: 0,
                stale: false,
            })),
            None => return Err(crate::analyze::not_supported("this SQL function")),
        },
        Expr::NextValue(n) => ExprState::NextValue(n.seqid, n.type_id),
        Expr::XmlExpr(x) => ExprState::Xml(Box::new(super::xmlfuncs::XmlState {
            x: (**x).clone(),
            args: x
                .args
                .iter()
                .map(|a| compile(cat, a, layout))
                .collect::<Result<_>>()?,
            argtypes: x.args.iter().map(Expr::typ).collect(),
        })),
        Expr::CurrentOf(c) => {
            use super::typeio::oid::TID;
            use types::typoid::{OID, TEXT};
            let mut args = vec![
                current_of_name(cat, c, layout)?,
                ExprState::Const(Some(Datum::from_oid(c.relid))),
            ];
            for a in &c.args {
                args.push(compile(cat, a, layout)?);
            }
            ExprState::Native(Box::new(NativeCall {
                f: crate::portalcmds::current_of,
                strict: true,
                args,
                argtypes: vec![TEXT, OID, TID, OID],
                rettype: types::typoid::BOOL,
                variadic: false,
                collation: 0,
                stale: false,
            }))
        }
        // The ModifyTable puts the action's name in the row (key (0, 0)).
        Expr::MergeSupportFunc(_) => ExprState::Slot(*layout.get(&(0, 0)).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "MergeSupportFunc found in non-merge plan node"
            )
        })?),
        Expr::Aggref(_) => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "Aggref found in non-Agg plan node"
            ));
        }
        Expr::GroupingFunc(_) => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "GroupingFunc found in non-Agg plan node"
            ));
        }
        Expr::WindowFunc(_) => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "WindowFunc found in non-WindowAgg plan node"
            ));
        }
        Expr::NullTest(n) if n.argisrow => {
            ExprState::RowNullTest(Box::new(c(&n.arg)?), n.nulltesttype == NullTestType::IsNull)
        }
        // a whole row its input returns whole (a foreign join's)
        Expr::Row(r)
            if r.wholerow.0 > 0
                && r.wholerow.2 == 0
                && let Some(&k) = layout.get(&(r.wholerow.0, 0)) =>
        {
            ExprState::Slot(k)
        }
        Expr::Row(r) => {
            let desc: Vec<_> = if r.row_typeid == catalog::pseudo::RECORD {
                // ExecTypeFromExprList + ExecTypeSetColNames
                (r.args.iter().enumerate())
                    .map(|(i, a)| storage::heap::Attr {
                        name: r.colnames.get(i).cloned().unwrap_or_default(),
                        ..super::record::attr_of_type(cat, a.typ())
                    })
                    .collect()
            } else {
                super::record::named_desc(cat, r.row_typeid)?
            };
            // execExpr.c T_RowExpr: columns added to the named type since
            // the ROW() was parsed read as NULL
            let mut args = all(&r.args)?;
            // a table's whole row: its dropped columns' stored values when
            // the scan read them (ExecEvalWholeRowVar copies the tuple)
            if let Some(v) = r.table_whole_row() {
                let (varno, _) = var_key(v);
                for (i, (a, e)) in desc.iter().zip(&r.args).enumerate() {
                    if a.typid == 0
                        && matches!(e, Expr::Const(c) if c.value.is_none())
                        && let Some(&k) = layout.get(&(varno, i as i16 + 1))
                    {
                        args[i] = ExprState::Slot(k);
                    }
                }
            }
            if args.len() < desc.len() {
                args.resize_with(desc.len(), || ExprState::Const(None));
            }
            ExprState::Row {
                typid: r.row_typeid,
                whole_row: r.table_whole_row().is_some(),
                stamp: super::record::stamp(cat, r.row_typeid, &desc)?,
                desc,
                args,
            }
        }
        Expr::FieldSelect(f) => {
            ExprState::Field(Box::new(c(&f.arg)?), f.fieldnum as usize, f.resulttype)
        }
        Expr::FieldStore(f) => {
            let desc = super::record::named_desc(cat, f.resulttype)?;
            ExprState::FieldStore {
                stamp: super::record::stamp(cat, f.resulttype, &desc)?,
                desc,
                arg: Box::new(c(&f.arg)?),
                fields: (f.fieldnums.iter().zip(&f.newvals))
                    .map(|(n, e)| Ok((*n as usize, c(e)?)))
                    .collect::<Result<_>>()?,
            }
        }
        Expr::RowCompare(r) => ExprState::RowCompare {
            strategy: r.rctype,
            cmps: row_compare_procs(cat, r)?,
            l: all(&r.largs)?,
            r: all(&r.rargs)?,
        },
        Expr::NullTest(n) => {
            ExprState::NullTest(Box::new(c(&n.arg)?), n.nulltesttype == NullTestType::IsNull)
        }
        Expr::BooleanTest(b) => ExprState::BoolTest(Box::new(c(&b.arg)?), b.booltesttype),
        Expr::Param(p) if p.paramkind == ParamKind::Exec => ExprState::Param(p.paramid),
        Expr::Param(p) if p.paramkind == ParamKind::Extern => ExprState::ExtParam(p.paramid),
        Expr::Param(_) | Expr::SubLink(_) => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "unexpected SubLink or sublink parameter in a plan"
            ));
        }
        Expr::SubPlan(sp) => ExprState::SubPlan(Box::new(SubPlanState {
            kind: sp.sub_link_type,
            testexpr: sp.testexpr.as_ref().map(c).transpose()?,
            param_ids: sp.param_ids.clone(),
            out_col: sp.out_col,
            plan: sp.plan.clone(),
            par_params: sp.par_params.clone(),
            args: all(&sp.args)?,
            ctes: sp.ctes.clone(),
            array: match sp.sub_link_type {
                SubLinkType::Array => Some((
                    elem_info(cat, cat.element_type(sp.typ))?,
                    sp.first_col_type == sp.typ,
                )),
                _ => None,
            },
            cache: Default::default(),
            hash: if sp.use_hash_table {
                hashed_keys(cat, sp, &c)?
            } else {
                None
            },
            unknown_eq_false: sp.unknown_eq_false,
        })),
    })
}

/// The hash keys of a hashed ANY's test operators; `None` if the test
/// isn't in the plain `outer op $param` form (then it's scanned).
fn hashed_keys(
    cat: &CatalogSnapshot,
    sp: &SubPlan,
    c: &dyn Fn(&Expr) -> Result<ExprState>,
) -> Result<Option<Vec<HashKey>>> {
    let Some(t) = &sp.testexpr else {
        return Ok(None);
    };
    let ops: Vec<&Expr> = match t {
        Expr::Bool(b) => b.args.iter().collect(),
        e => vec![e],
    };
    let mut keys = Vec::new();
    for e in ops {
        let Expr::Op(o) = e else { return Ok(None) };
        let (Some((lf, rf)), [l, r]) =
            (super::hashjoin::hash_procs(cat, o.opno), o.args.as_slice())
        else {
            return Ok(None);
        };
        let mut r = r;
        while let Expr::Relabel(x) = r {
            r = &x.arg;
        }
        let Expr::Param(p) = r else { return Ok(None) };
        let Some(col) = sp.param_ids.iter().position(|&i| i == p.paramid) else {
            return Ok(None);
        };
        // hashtext, hashbpchar: check_collation_set-like error for "string hashing"
        let hashfn = |f| {
            if o.inputcollid == 0
                && cat
                    .proc(f)
                    .is_some_and(|p| matches!(p.prosrc.as_str(), "hashtext" | "hashbpchar"))
            {
                return Ok(types::Support::new(|_| {
                    Err(error!(
                        sqlstate::INDETERMINATE_COLLATION,
                        "could not determine which collation to use for string hashing"
                    )
                    .hint(
                        "Use the COLLATE clause to set the collation explicitly.",
                        vec![],
                    ))
                }));
            }
            collated_support(cat, f, o.inputcollid)
        };
        keys.push((c(l)?, hashfn(lf)?, col, hashfn(rf)?));
    }
    Ok(Some(keys))
}

/// A strict function's call: `f` on the values of `args`, NULL if one is
/// NULL (one or two arguments stay on the stack).
fn call_strict(
    args: &[ExprState],
    strict: bool,
    ev: impl Fn(&ExprState) -> Result<Option<Datum>>,
    f: impl FnOnce(&[Datum]) -> Result<Datum>,
) -> Result<Option<Datum>> {
    let arg = |a| match ev(a)? {
        Some(v) => Ok(Some(v)),
        None if strict => Ok(None),
        None => Err(crate::analyze::not_supported("non-strict functions")),
    };
    Ok(Some(match args {
        [a] => {
            let Some(x) = arg(a)? else { return Ok(None) };
            f(&[x])?
        }
        [a, b] => {
            let Some(x) = arg(a)? else { return Ok(None) };
            let Some(y) = arg(b)? else { return Ok(None) };
            f(&[x, y])?
        }
        _ => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                let Some(v) = arg(a)? else { return Ok(None) };
                vals.push(v);
            }
            f(&vals)?
        }
    }))
}

impl ExprState {
    /// An [`ExprState::Num`] tree's value without errors or packing:
    /// operands left to right, NULL at the first NULL one (strict, as the
    /// general path stops there too), `Slow` when some step doesn't fit.
    fn num_fast(&self, row: &[Option<Datum>]) -> NumOut {
        match self {
            ExprState::Num(_, op, ab) => {
                let x = match ab[0].num_fast(row) {
                    NumOut::Small(x) => x,
                    o => return o,
                };
                let y = match ab[1].num_fast(row) {
                    NumOut::Small(y) => y,
                    o => return o,
                };
                op.apply(x, y).map_or(NumOut::Slow, NumOut::Small)
            }
            ExprState::Slot(i) => num_out(&row[*i]),
            ExprState::Const(v) => num_out(v),
            _ => NumOut::Slow,
        }
    }

    /// Add the row slots this reads to `out`. `false` if it might read the
    /// row some other way than through the slots of the nodes walked here.
    pub fn slots(&self, out: &mut Vec<usize>) -> bool {
        let all = |es: &[ExprState], out: &mut Vec<usize>| es.iter().all(|e| e.slots(out));
        match self {
            ExprState::Slot(i) => {
                out.push(*i);
                true
            }
            ExprState::FuncLeaves(_, args, _) => {
                out.extend(args.iter().filter_map(|a| match a {
                    Leaf::Slot(i) => Some(*i),
                    Leaf::Const(_) => None,
                }));
                true
            }
            ExprState::Const(_)
            | ExprState::Param(_)
            | ExprState::ExtParam(_)
            | ExprState::CaseTest => true,
            ExprState::Func { args, .. }
            | ExprState::Collated { args, .. }
            | ExprState::FuncCx { args, .. }
            | ExprState::FuncFull { args, .. }
            | ExprState::MinMax { args, .. }
            | ExprState::And(args)
            | ExprState::Or(args)
            | ExprState::Coalesce(args) => all(args, out),
            ExprState::Not(e) | ExprState::NullTest(e, _) | ExprState::BoolTest(e, _) => {
                e.slots(out)
            }
            ExprState::Distinct(_, p)
            | ExprState::NullIf(_, p)
            | ExprState::Func2(_, p)
            | ExprState::Num(_, _, p) => all(&p[..], out),
            ExprState::ScalarArrayOp {
                sql: None,
                scalar,
                array,
                ..
            } => scalar.slots(out) && array.slots(out),
            ExprState::Case { arg, whens, def } => {
                arg.as_ref().is_none_or(|a| a.slots(out))
                    && whens.iter().all(|(w, t)| w.slots(out) && t.slots(out))
                    && def.slots(out)
            }
            _ => false,
        }
    }

    /// Evaluate against `row`; `case` is the innermost CASE's test value.
    /// The leaf shapes inline into the caller; the rest go through
    /// [`Self::eval_node`]'s big frame.
    #[inline]
    pub fn eval(
        &self,
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        match self {
            ExprState::Slot(i) => Ok(row[*i].clone()),
            ExprState::Const(v) => Ok(v.clone()),
            ExprState::FuncLeaves(f, [a, b], cmp) => {
                let (Some(x), Some(y)) = (a.get(row), b.get(row)) else {
                    return Ok(None);
                };
                if let Some(c) = cmp {
                    return Ok(Some(Datum::from_bool(c.test(x, y))));
                }
                let args = [x.clone(), y.clone()];
                let r = f(&args);
                if args.iter().all(|d| matches!(d, Datum::ByVal(_))) {
                    // nothing to drop: skip the out-of-line drop glue
                    std::mem::forget(args);
                }
                r.map(Some)
            }
            // strict: NULL without evaluating the rest (as call_strict);
            // as deep as the compile that checked the stack
            ExprState::Func2(f, ab) => {
                let Some(x) = ab[0].eval(row, cx, case)? else {
                    return Ok(None);
                };
                let Some(y) = ab[1].eval(row, cx, case)? else {
                    return Ok(None);
                };
                f(&[x, y]).map(Some)
            }
            ExprState::Num(f, _, ab) => match self.num_fast(row) {
                NumOut::Small(v) => v.pack::<Packed>().map(|p| Some(p.0)),
                NumOut::Null => Ok(None),
                // the strict call, as Func2 (the fast attempt had no
                // effects to repeat)
                NumOut::Slow => {
                    let Some(x) = ab[0].eval(row, cx, case)? else {
                        return Ok(None);
                    };
                    let Some(y) = ab[1].eval(row, cx, case)? else {
                        return Ok(None);
                    };
                    f(&[x, y]).map(Some)
                }
            },
            // a strict built-in of one column (a cast): read in the row
            ExprState::Func {
                f,
                strict: true,
                args,
            } if matches!(args[..], [ExprState::Slot(_)]) => {
                let [ExprState::Slot(i)] = args[..] else {
                    unreachable!()
                };
                match &row[i] {
                    Some(x) => f(std::slice::from_ref(x)).map(Some),
                    None => Ok(None),
                }
            }
            _ => self.eval_node(row, cx, case),
        }
    }

    #[inline(never)]
    fn eval_node(
        &self,
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        // leaves, and a function of leaves: no recursion to guard
        let leaf = |e: &ExprState| match e {
            ExprState::Slot(i) => Some(row[*i].clone()),
            ExprState::Const(v) => Some(v.clone()),
            _ => None,
        };
        if let ExprState::Func { f, strict, args } = self
            && args.len() <= 2
            && args
                .iter()
                .all(|a| matches!(a, ExprState::Slot(_) | ExprState::Const(_)))
        {
            return call_strict(args, *strict, |a| Ok(leaf(a).flatten()), f);
        }
        errors::check_stack_depth()?;
        let io = &cx.io;
        let ev = |e: &ExprState| e.eval(row, cx, case);
        Ok(match self {
            ExprState::Slot(_)
            | ExprState::Const(_)
            | ExprState::FuncLeaves(..)
            | ExprState::Func2(..)
            | ExprState::Num(..) => unreachable!(),
            ExprState::Func { f, strict, args } => call_strict(args, *strict, ev, f)?,
            ExprState::Collated { f, strict, args } => {
                call_strict(args, *strict, ev, |v| f.call(v))?
            }
            ExprState::FuncCx { f, strict, args } => {
                call_strict(args, *strict, ev, |v| f(v, io.dt))?
            }
            ExprState::FuncFull { f, strict, args } => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    let v = ev(a)?;
                    if v.is_none() && *strict {
                        return Ok(None);
                    }
                    vals.push(v);
                }
                let r = f(&vals, io.dt);
                super::typeio::drain_dt_warnings(io);
                r?
            }
            // the DEFAULT marker of a view column with no default
            ExprState::NextValue(0, _) => None,
            ExprState::NextValue(seqid, typid) => {
                let v = super::seqfuncs::nextval_internal(&cx.io, *seqid, false)?;
                Some(match *typid {
                    21 => Datum::from_i16(v as i16),
                    23 => Datum::from_i32(v as i32),
                    _ => Datum::from_i64(v),
                })
            }
            ExprState::DateTimeValue(op, typmod) => {
                // ExecEvalSQLValueFunction
                let r = types::datetime::sql_value_function(*op, *typmod, io.dt)
                    .expect("checked at compile time");
                Some(r?.1)
            }
            ExprState::RowCall(call) => match call.start(row, cx)?.next() {
                Some(r) => r?.into_iter().next().flatten(),
                None => None,
            },
            ExprState::Native(n) => {
                let mut vals = Vec::with_capacity(n.args.len());
                for a in &n.args {
                    let v = ev(a)?;
                    if v.is_none() && n.strict {
                        return Ok(None);
                    }
                    vals.push(v);
                }
                let now = (!n.stale).then(|| io.current_catalog()).flatten();
                let fresh = io.refreshed(now.as_deref());
                let io = fresh.as_ref().unwrap_or(io);
                let cx = FnCx {
                    io,
                    argtypes: &n.argtypes,
                    funcid: 0,
                    rettype: n.rettype,
                    variadic: n.variadic,
                    collation: n.collation,
                    coldefs: &[],
                    scalar: false,
                };
                let r = (n.f)(&cx, &vals)?;
                // palloc's size check on a varlena result (a function that
                // builds one in a plain Vec has no StringInfo limit)
                if let Some(Datum::ByRef(b)) = &r {
                    types::array::palloc_check(b.len() + 4)?;
                }
                r
            }
            ExprState::Ext {
                f,
                funcid,
                strict,
                args,
                argtypes,
                rettype,
            } => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    let v = ev(a)?;
                    if v.is_none() && *strict {
                        return Ok(None);
                    }
                    vals.push(v);
                }
                if let Some(e) = io.env {
                    crate::modules::load_for_func(io.cat, e.guc, *funcid);
                }
                f.call(
                    &crate::funccmds::ExtCx::call(io, argtypes, *rettype).for_func(*funcid),
                    &vals,
                )?
            }
            ExprState::Distinct(f, ab) => match (ev(&ab[0])?, ev(&ab[1])?) {
                (None, None) => Some(Datum::from_bool(false)),
                (None, _) | (_, None) => Some(Datum::from_bool(true)),
                (Some(a), Some(b)) => Some(Datum::from_bool(!f.call(&[a, b])?.as_bool())),
            },
            ExprState::SqlCmp(nullif, ab, call) => {
                let (a, b) = (ev(&ab[0])?, ev(&ab[1])?);
                if *nullif {
                    match (&a, b) {
                        (Some(x), Some(y)) => {
                            let r = call.eval_vals(vec![Some(x.clone()), Some(y)], cx)?;
                            if r.is_some_and(|d| d.as_bool()) {
                                None
                            } else {
                                a
                            }
                        }
                        _ => a,
                    }
                } else {
                    match (a, b) {
                        (None, None) => Some(Datum::from_bool(false)),
                        (None, _) | (_, None) => Some(Datum::from_bool(true)),
                        (Some(a), Some(b)) => call
                            .eval_vals(vec![Some(a), Some(b)], cx)?
                            .map(|d| Datum::from_bool(!d.as_bool())),
                    }
                }
            }
            ExprState::NeedColl(inner) => {
                if ev(inner)?.is_some() {
                    return Err(error!(
                        sqlstate::INDETERMINATE_COLLATION,
                        "could not determine which collation to use for string comparison"
                    )
                    .hint(
                        "Use the COLLATE clause to set the collation explicitly.",
                        vec![],
                    ));
                }
                None
            }
            ExprState::NullIf(f, ab) => {
                let a = ev(&ab[0])?;
                let b = ev(&ab[1])?;
                match (&a, b) {
                    (Some(x), Some(y)) if f.call(&[x.clone(), y.clone()])?.as_bool() => None,
                    _ => a,
                }
            }
            ExprState::ScalarArrayOp {
                f,
                fcx,
                sql,
                strict,
                use_or,
                scalar,
                array,
                items,
                elem,
                cmp,
            } => {
                // ExecEvalScalarArrayOp
                let s = ev(scalar)?;
                let decoded;
                let items: &[Option<Datum>] = match items {
                    Some(v) => v,
                    None => {
                        let Some(arr) = ev(array)? else {
                            return Ok(None);
                        };
                        decoded = Array::decode(arr.as_bytes(), elem)?.items;
                        &decoded
                    }
                };
                if items.is_empty() {
                    return Ok(Some(Datum::from_bool(!use_or)));
                }
                if s.is_none() && *strict {
                    return Ok(None);
                }
                let mut have_null = false;
                for x in items {
                    if let Some(call) = sql {
                        let x = x.clone();
                        // Non-strict operator functions see NULLs too.
                        if *strict && (s.is_none() || x.is_none()) {
                            have_null = true;
                            continue;
                        }
                        match call.eval_vals(vec![s.clone(), x], cx)? {
                            Some(d) if d.as_bool() == *use_or => {
                                return Ok(Some(Datum::from_bool(*use_or)));
                            }
                            Some(_) => {}
                            None => have_null = true,
                        }
                        continue;
                    }
                    let (Some(sv), Some(x)) = (&s, x) else {
                        have_null = true;
                        continue;
                    };
                    let r = match (cmp, fcx) {
                        (Some(c), _) => c.test(sv, x),
                        (_, Some(g)) => g(&[sv.clone(), x.clone()], io.dt)?.as_bool(),
                        _ => f.call(&[sv.clone(), x.clone()])?.as_bool(),
                    };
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
            ExprState::Array {
                elem,
                multidims,
                elems,
            } => {
                let mut vals = Vec::with_capacity(elems.len());
                for e in elems {
                    vals.push(ev(e)?);
                }
                Some(if *multidims {
                    array_of_arrays(io, elem, vals)?
                } else {
                    Array::from_items(elem.typ, vals).encode(elem)
                })
            }
            ExprState::ArrayCoerce {
                arg,
                elemexpr,
                from,
                to,
            } => match ev(arg)? {
                None => None,
                Some(a) => {
                    let mut a = Array::decode(a.as_bytes(), from)?;
                    for it in &mut a.items {
                        *it = elemexpr.eval(row, cx, Some(&it.take()))?;
                    }
                    a.elemtype = to.typ;
                    Some(a.encode(to))
                }
            },
            ExprState::Subscript(st) => st.eval(row, cx, case)?,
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
            ExprState::ConvertRowtype {
                arg,
                to,
                desc,
                stamp,
            } => match ev(arg)? {
                None => None,
                Some(d) => Some(super::record::convert_by_name(io, &d, *to, desc, stamp)?),
            },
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
                        Some(t) => cond.eval(row, cx, Some(t))?,
                        None => ev(cond)?,
                    };
                    if c.is_some_and(|c| c.as_bool()) {
                        return ev(result);
                    }
                }
                ev(def)?
            }
            ExprState::CaseTest => case.cloned().flatten(),
            ExprState::Denied(e) => return Err((**e).clone()),
            ExprState::JsonCtor(j) => j.eval(row, cx, case)?,
            ExprState::JsonIs(j) => j.eval(row, cx, case)?,
            ExprState::JsonExpr(j) => j.eval(row, cx, case)?,
            ExprState::Xml(x) => x.eval(row, cx, case)?,
            // ExecEvalConstraintNotNull, ExecEvalConstraintCheck
            ExprState::Domain {
                arg,
                typ,
                notnull,
                checks,
            } => {
                let v = ev(arg)?;
                let name = || crate::analyze::format_type_be(io.cat, io.sp, *typ);
                // errdatatype / errdomainconstraint
                let with_type = |mut e: errors::PgError, con: Option<&String>| {
                    if let Some(t) = io.cat.typ(*typ) {
                        e.schema = io.cat.namespace(t.typnamespace).map(|n| n.nspname.clone());
                        e.datatype = Some(t.typname.clone());
                    }
                    e.constraint = con.cloned();
                    e
                };
                if *notnull && v.is_none() {
                    return Err(with_type(
                        error!(
                            sqlstate::NOT_NULL_VIOLATION,
                            "domain %s does not allow null values",
                            name()
                        ),
                        None,
                    ));
                }
                for (con, chk) in checks {
                    if chk.eval(row, cx, Some(&v))?.is_some_and(|b| !b.as_bool()) {
                        return Err(with_type(
                            error!(
                                sqlstate::CHECK_VIOLATION,
                                "value for domain %s violates check constraint \"%s\"",
                                name(),
                                con
                            ),
                            Some(con),
                        ));
                    }
                }
                v
            }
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
                            let c = cmp.compare(&v, &b)?;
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
            ExprState::IfPresent(m, a) => match row[*m] {
                None => None,
                Some(_) => ev(a)?,
            },
            ExprState::RowNullTest(a, is_null) => Some(Datum::from_bool(match ev(a)? {
                None => *is_null,
                Some(d) => super::record::all_fields(io.cat, &d, *is_null)?,
            })),
            ExprState::Row {
                desc,
                stamp,
                args,
                whole_row,
                ..
            } => {
                let vals = args.iter().map(ev).collect::<Result<Vec<_>>>()?;
                Some(super::record::form_datum(stamp, desc, &vals, *whole_row)?)
            }
            ExprState::Field(a, n, rt) => match ev(a)? {
                None => None,
                Some(d) => {
                    super::record::check_field_type(io, &d, *n, *rt)?;
                    let mut r = super::record::deform_io(io, &d)?;
                    if *n == 0 || *n > r.vals.len() {
                        return Err(error!(
                            sqlstate::INTERNAL_ERROR,
                            "attribute number %d exceeds number of columns %d",
                            *n as i32,
                            r.vals.len() as i32
                        ));
                    }
                    r.vals.swap_remove(*n - 1)
                }
            },
            ExprState::FieldStore {
                desc,
                stamp,
                arg,
                fields,
            } => {
                let mut vals = match ev(arg)? {
                    Some(d) => super::record::deform_io(io, &d)?.vals,
                    None => Vec::new(),
                };
                vals.resize(desc.len(), None);
                for (n, e) in fields {
                    let old = vals[*n - 1].take();
                    vals[*n - 1] = e.eval(row, cx, Some(&old))?;
                }
                Some(super::record::form(stamp, desc, &vals)?)
            }
            ExprState::RowCompare {
                strategy,
                cmps,
                l,
                r,
            } => {
                let mut cmp = 0;
                for ((f, a), b) in cmps.iter().zip(l).zip(r) {
                    let (Some(a), Some(b)) = (ev(a)?, ev(b)?) else {
                        return Ok(None);
                    };
                    cmp = f.call(&[a, b])?.as_i32();
                    if cmp != 0 {
                        break;
                    }
                }
                Some(Datum::from_bool(match strategy {
                    1 => cmp < 0,
                    2 => cmp <= 0,
                    4 => cmp >= 0,
                    _ => cmp > 0,
                }))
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
            ExprState::Param(n) => cx.params.borrow()[*n].clone(),
            ExprState::ExtParam(n) => cx.ext_params.get(*n - 1).cloned().flatten(),
            ExprState::SqlFunc(f) => f.eval(row, cx, case)?,
            ExprState::SubPlan(sp) => sp.eval(row, cx)?,
        })
    }
}

/// `ExecEvalArrayExpr` with `multidims`: the sub-arrays stacked along a
/// new first dimension (NULL and empty ones only if all are).
fn array_of_arrays(io: &IoCx, elem: &Elem, vals: Vec<Option<Datum>>) -> Result<Datum> {
    let mismatch = || {
        error!(
            sqlstate::ARRAY_SUBSCRIPT_ERROR,
            "multidimensional arrays must have array expressions with matching dimensions"
        )
    };
    let mut first: Option<Array> = None;
    let mut items = Vec::new();
    let mut outer = 0;
    let mut have_empty = false;
    for v in vals {
        let Some(v) = v else {
            have_empty = true;
            continue;
        };
        let t = types::array::elemtype(v.as_bytes());
        if t != elem.typ {
            let f = |t| crate::analyze::format_type_be(io.cat, io.sp, t);
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "cannot merge incompatible arrays"
            )
            .detail(
                "Array with element type %s cannot be included in ARRAY construct with element type %s.",
                errors::args![f(t), f(elem.typ)],
            ));
        }
        let a = Array::decode(v.as_bytes(), elem)?;
        if a.ndim() == 0 {
            have_empty = true;
            continue;
        }
        match &first {
            None => {
                if a.ndim() + 1 > types::array::MAXDIM {
                    return Err(error!(
                        sqlstate::PROGRAM_LIMIT_EXCEEDED,
                        "number of array dimensions (%d) exceeds the maximum allowed (%d)",
                        a.ndim() as i32 + 1,
                        types::array::MAXDIM as i32
                    ));
                }
            }
            Some(f) if f.dims != a.dims || f.lbounds != a.lbounds => return Err(mismatch()),
            Some(_) => {}
        }
        items.extend(a.items.iter().cloned());
        outer += 1;
        if first.is_none() {
            first = Some(a);
        }
    }
    let Some(f) = first else {
        return Ok(Array::empty(elem.typ).encode(elem));
    };
    if have_empty {
        return Err(mismatch());
    }
    let mut dims = vec![outer];
    dims.extend(&f.dims);
    let mut lbounds = vec![1];
    lbounds.extend(&f.lbounds);
    Array {
        elemtype: elem.typ,
        dims,
        lbounds,
        items,
    }
    .build(elem)
}

/// `jsonb_subscript_handler`.
pub const JSONB_SUBSCRIPT_HANDLER: Oid = 6098;
/// `raw_array_subscript_handler`.
pub const RAW_ARRAY_SUBSCRIPT_HANDLER: Oid = 6180;

/// `typ`'s subscripting handler when it is an extension's.
pub(crate) fn ext_subscripting(
    cat: &CatalogSnapshot,
    typ: Oid,
) -> Option<std::sync::Arc<dyn ext::Subscripting>> {
    let t = cat.typ(typ).filter(|t| t.typsubscript > 16384)?;
    let p = cat.proc(t.typsubscript)?;
    match crate::funccmds::ext_function(cat, p.probin.as_deref()?, &p.prosrc)? {
        ext::Function::Subscript(f) => Some(f()),
        _ => None,
    }
}

impl SubscriptState {
    /// `ExecEvalSubscriptingRef` with the jsonb handlers (jsonbsubs.c).
    fn eval_jsonb(
        &self,
        ints: &[bool],
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        use types::jsonb::{self, Jv, funcs as jf};
        let ev = |e: &ExprState| e.eval(row, cx, case);
        let container = ev(&self.container)?;
        let assign = self.assign.is_some();
        if container.is_none() && !assign {
            return Ok(None);
        }
        // jsonb_subscript_check_subscripts
        let mut path = Vec::with_capacity(self.upper.len());
        for (e, &is_int) in self.upper.iter().zip(ints) {
            let Some(v) = e.as_ref().map(ev).transpose()? else {
                continue;
            };
            match v {
                None if assign => {
                    return Err(error!(
                        sqlstate::NULL_VALUE_NOT_ALLOWED,
                        "jsonb subscript in assignment must not be null"
                    ));
                }
                None => return Ok(None),
                Some(v) if is_int => path.push(v.as_i32().to_string()),
                Some(v) => path.push(String::from_utf8_lossy(v.as_bytes()).into_owned()),
            }
        }
        let src = container.as_ref().map(jsonb::from_datum).transpose()?;
        let Some(assign) = &self.assign else {
            let v = src.unwrap();
            return jf::get_path(&v, &path)
                .map(|v| jsonb::to_datum(&v))
                .transpose();
        };
        let new = match ev(assign)? {
            Some(d) => jsonb::from_datum(&d)?,
            None => Jv::Null,
        };
        let src = src.unwrap_or_else(|| {
            if ints.first() == Some(&true) {
                Jv::Array(vec![])
            } else {
                Jv::Object(vec![])
            }
        });
        let path: Vec<Option<String>> = path.into_iter().map(Some).collect();
        Ok(Some(jsonb::to_datum(&jf::set_element(
            &src,
            &path,
            &new,
            cx.io.cat.encoding(),
        )?)?))
    }

    /// `ExecEvalSubscriptingRef` with an extension's handler.
    fn eval_ext(
        &self,
        h: &dyn ext::Subscripting,
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        let ev = |e: &ExprState| e.eval(row, cx, case);
        let container = ev(&self.container)?;
        let subs = self
            .upper
            .iter()
            .map(|e| e.as_ref().map(ev).transpose().map(Option::flatten))
            .collect::<Result<Vec<_>>>()?;
        let (container, subs) = (
            container.as_ref().map(ext::host::datum),
            ext::host::opt_datums(&subs),
        );
        let Some(assign) = &self.assign else {
            let r = ext::host::host_result(h.fetch(container.as_ref(), &subs))?;
            return Ok(r.map(ext::host::host_datum));
        };
        let new = ev(assign)?.as_ref().map(ext::host::datum);
        let r = ext::host::host_result(h.assign(container.as_ref(), &subs, new.as_ref()))?;
        Ok(Some(ext::host::host_datum(r)))
    }

    /// Fixed-length arrays (arrayfuncs.c `array_get_element`/`array_set_element`
    /// with `arraytyplen > 0`): 1-d, 0-based, no slices, no extending.
    fn eval_fixed(
        &self,
        tl: usize,
        container: Option<Datum>,
        upper: &[Option<i32>],
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        let e = &self.elem;
        if self.slice {
            return Err(if self.assign.is_some() {
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "updates on slices of fixed-length arrays not implemented"
                )
            } else {
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "slices of fixed-length arrays not implemented"
                )
            });
        }
        let elen = e.len.max(1) as usize;
        let get = |c: &Datum, i: usize| -> Datum {
            let b = &c.as_bytes()[i * elen..(i + 1) * elen];
            if e.byval {
                let mut w = [0u8; 8];
                w[..elen].copy_from_slice(b);
                Datum::ByVal(u64::from_le_bytes(w))
            } else {
                Datum::from_bytes(b)
            }
        };
        let Some(assign) = &self.assign else {
            let (Some(c), [Some(i)]) = (&container, upper) else {
                return Ok(None);
            };
            if *i < 0 || (*i as usize) >= tl / elen || c.as_bytes().len() < tl {
                return Ok(None);
            }
            return Ok(Some(get(c, *i as usize)));
        };
        let Some(c) = container else {
            return Ok(None);
        };
        let [Some(i)] = upper else {
            return Err(error!(
                sqlstate::ARRAY_SUBSCRIPT_ERROR,
                "wrong number of array subscripts"
            ));
        };
        let isname = elen == 1 && tl == 64;
        let numelems = if isname { 63 } else { tl / elen };
        if *i < 0 || (*i as usize) >= numelems {
            return Err(error!(
                sqlstate::ARRAY_SUBSCRIPT_ERROR,
                "array subscript out of range"
            ));
        }
        let v = if self.nested {
            assign.eval(row, cx, Some(&Some(get(&c, *i as usize))))?
        } else {
            assign.eval(row, cx, case)?
        };
        // ExecEvalSubscriptingRefAssign: a NULL value keeps the original.
        let Some(v) = v else {
            return Ok(Some(c));
        };
        let mut out = c.as_bytes().to_vec();
        let at = *i as usize * elen;
        match &v {
            Datum::ByVal(w) => out[at..at + elen].copy_from_slice(&w.to_le_bytes()[..elen]),
            b => out[at..at + elen].copy_from_slice(&b.as_bytes()[..elen]),
        }
        Ok(Some(Datum::from_bytes(out)))
    }

    /// `ExecEvalSubscriptingRef` with the array handlers (arraysubs.c).
    fn eval(
        &self,
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        if let Some(ints) = &self.jsonb {
            return self.eval_jsonb(ints, row, cx, case);
        }
        if let Some(h) = &self.ext {
            return self.eval_ext(h.as_ref(), row, cx, case);
        }
        let ev = |e: &ExprState| e.eval(row, cx, case);
        let container = ev(&self.container)?;
        let assign = self.assign.is_some();
        if container.is_none() && !assign {
            return Ok(None);
        }
        // array_subscript_check_subscripts: NULL fetches NULL.
        let idx = |l: &[Option<ExprState>]| -> Result<Option<Vec<Option<i32>>>> {
            let mut out = Vec::with_capacity(l.len());
            for e in l {
                match e {
                    None => out.push(None),
                    Some(e) => match ev(e)? {
                        Some(v) => out.push(Some(v.as_i32())),
                        None if assign => {
                            return Err(error!(
                                sqlstate::NULL_VALUE_NOT_ALLOWED,
                                "array subscript in assignment must not be null"
                            ));
                        }
                        None => return Ok(None),
                    },
                }
            }
            Ok(Some(out))
        };
        let Some(upper) = idx(&self.upper)? else {
            return Ok(None);
        };
        let Some(lower) = idx(&self.lower)? else {
            return Ok(None);
        };
        let e = &self.elem;
        if let Some(tl) = self.fixed {
            return self.eval_fixed(tl as usize, container, &upper, row, cx, case);
        }
        let arr = match &container {
            Some(c) => Array::decode(c.as_bytes(), e)?,
            None => Array::empty(e.typ),
        };
        let Some(assign) = &self.assign else {
            return Ok(if self.slice {
                Some(types::array::get_slice(&arr, &upper, &lower).encode(e))
            } else {
                let ix: Vec<i32> = upper.iter().map(|u| u.unwrap()).collect();
                types::array::get_element(&arr, &ix)
            });
        };
        // ExecEvalSubscriptingRefOld (array_subscript_fetch_old)
        let v = if !self.nested {
            ev(assign)?
        } else {
            let old = match &container {
                None => None,
                Some(_) if self.slice => {
                    Some(types::array::get_slice(&arr, &upper, &lower).encode(e))
                }
                Some(_) => {
                    let ix: Vec<i32> = upper.iter().map(|u| u.unwrap()).collect();
                    types::array::get_element(&arr, &ix)
                }
            };
            assign.eval(row, cx, Some(&old))?
        };
        let r = if self.slice {
            match v {
                None => arr,
                Some(src) => {
                    let src = Array::decode(src.as_bytes(), e)?;
                    types::array::set_slice(arr, &upper, &lower, &src)?
                }
            }
        } else {
            let ix: Vec<i32> = upper.iter().map(|u| u.unwrap()).collect();
            types::array::set_element(arr, &ix, v)?
        };
        Ok(Some(r.encode(e)))
    }
}

/// execExpr.c `isAssignmentIndirectionExpr`.
fn is_assignment_indirection(e: &Expr) -> bool {
    match e {
        Expr::FieldStore(f) => matches!(f.arg, Expr::CaseTest(_)),
        Expr::SubscriptingRef(r) => matches!(r.refexpr, Expr::CaseTest(_)),
        Expr::CoerceToDomain(d) => is_assignment_indirection(&d.arg),
        Expr::Relabel(r) => is_assignment_indirection(&r.arg),
        _ => false,
    }
}

/// `ExecQual`: all true (NULL counts as false).
#[inline]
pub fn qual(q: &[ExprState], row: &[Option<Datum>], cx: &ExecCx) -> Result<bool> {
    // (no call for the usual empty filter)
    if q.is_empty() {
        return Ok(true);
    }
    qual_n(q, row, cx, 1)
}

/// [`qual_n`] of one qual (a seq scan's stage), the usual comparison
/// inline in the caller.
#[inline]
pub fn qual_one(e: &ExprState, row: &[Option<Datum>], cx: &ExecCx, which: u8) -> Result<bool> {
    let ExprState::FuncLeaves(_, [a, b], Some(c)) = e else {
        return qual_n(std::slice::from_ref(e), row, cx, which);
    };
    let pass = matches!((a.get(row), b.get(row)), (Some(x), Some(y)) if c.test(x, y));
    if !pass && which > 0 {
        cx.filtered(which);
    }
    Ok(pass)
}

/// [`qual`], counting a failure in the running node's `nfiltered1` or
/// `nfiltered2` (`which`; 0 = not counted, as for hash clauses).
pub fn qual_n(q: &[ExprState], row: &[Option<Datum>], cx: &ExecCx, which: u8) -> Result<bool> {
    for e in q {
        let pass = match e {
            // the usual qual: no Datum made, no call
            ExprState::FuncLeaves(_, [a, b], Some(c)) => match (a.get(row), b.get(row)) {
                (Some(x), Some(y)) => c.test(x, y),
                _ => false,
            },
            _ => e.eval(row, cx, None)?.is_some_and(|v| v.as_bool()),
        };
        if !pass {
            if which > 0 {
                cx.filtered(which);
            }
            return Ok(false);
        }
    }
    Ok(true)
}

impl SubPlanState {
    /// `ExecSubPlan`.
    fn eval(&self, row: &[Option<Datum>], cx: &ExecCx) -> Result<Option<Datum>> {
        if self.kind == SubLinkType::MultiExpr && self.out_col == 0 {
            return Ok(None);
        }
        let correlated = !self.par_params.is_empty();
        if !correlated && let Some(c) = self.cache.get() {
            return self.cached(c, row, cx);
        }
        // an initplan proper: one value for every expression reading it
        let key = (std::sync::Arc::as_ptr(&self.plan) as usize, self.out_col);
        let initplan = !correlated
            && matches!(
                self.kind,
                SubLinkType::Exists
                    | SubLinkType::Expr
                    | SubLinkType::MultiExpr
                    | SubLinkType::Array
            );
        if initplan
            && let Some((g, v, _)) = cx.initplans.borrow().get(&key)
            && *g == cx.param_gen.get()
        {
            // kept here too: the next rows skip the map
            cx.subplans_cached.set(cx.subplans_cached.get() + 1);
            let c = self.cache.get_or_init(|| Cached::Value(v.clone()));
            return self.cached(c, row, cx);
        }
        if correlated {
            let vals = self
                .args
                .iter()
                .map(|a| a.eval(row, cx, None))
                .collect::<Result<Vec<_>>>()?;
            let mut p = cx.params.borrow_mut();
            for (&id, v) in self.par_params.iter().zip(vals) {
                p[id] = v;
            }
            cx.param_gen.set(cx.param_gen.get() + 1);
        }
        cx.reset_ctes(self.ctes.clone());
        // EvalPlanQual's test tuples are the outer query's: a subplan
        // scans its own range table normally.
        let _epq = super::EpqOff::new(cx);
        if correlated {
            // matches nodeSubplan.c ExecScanSubPlan: ExecReScan of the plan
            // with its parameters changed (out of the map while it runs:
            // it may run this SubPlan again)
            let kept = cx.subplan_nodes.borrow_mut().remove(&key.0);
            let mut node = match kept {
                Some((_, mut n)) => match n.rescan() {
                    true => n,
                    false => super::init(cx, &self.plan)?,
                },
                None => super::init(cx, &self.plan)?,
            };
            let cached = cx.subplans_cached.get();
            let r = self.scan(&mut || node.next(cx), row, cx);
            if r.is_ok() && cx.subplans_cached.get() == cached {
                let e = (self.plan.clone(), node);
                cx.subplan_nodes.borrow_mut().insert(key.0, e);
            }
            return r;
        }
        let mut node = super::init(cx, &self.plan)?;
        let c = match self.kind {
            SubLinkType::Any if self.hash.is_some() => {
                let keys = self.hash.as_ref().unwrap();
                let (mut rows, mut table, mut nulls) = (Vec::new(), HashMap::default(), Vec::new());
                while let Some(r) = node.next(cx)? {
                    cx.check_cancel()?;
                    let mut h = Some(0u32);
                    for (_, _, col, f) in keys {
                        h = match (h, &r[*col]) {
                            (Some(h), Some(v)) => Some(
                                h.rotate_left(1) ^ f.call(std::slice::from_ref(v))?.as_i32() as u32,
                            ),
                            _ => None,
                        };
                    }
                    match h {
                        Some(h) => table.entry(h).or_insert_with(Vec::new).push(rows.len()),
                        None => nulls.push(rows.len()),
                    }
                    rows.push(r);
                }
                Cached::Hashed { rows, table, nulls }
            }
            SubLinkType::Exists
            | SubLinkType::Expr
            | SubLinkType::MultiExpr
            | SubLinkType::Array => Cached::Value(self.scan(&mut || node.next(cx), row, cx)?),
            _ => {
                let mut rows = Vec::new();
                while let Some(r) = node.next(cx)? {
                    cx.check_cancel()?;
                    rows.push(r);
                }
                Cached::Rows(rows)
            }
        };
        if initplan && let Cached::Value(v) = &c {
            let e = (cx.param_gen.get(), v.clone(), self.plan.clone());
            cx.initplans.borrow_mut().insert(key, e);
        }
        cx.subplans_cached.set(cx.subplans_cached.get() + 1);
        let c = self.cache.get_or_init(|| c);
        self.cached(c, row, cx)
    }

    fn cached(&self, c: &Cached, row: &[Option<Datum>], cx: &ExecCx) -> Result<Option<Datum>> {
        match c {
            Cached::Value(v) => Ok(v.clone()),
            Cached::Rows(rows) => {
                let mut it = rows.iter();
                self.scan(&mut || Ok(it.next().cloned()), row, cx)
            }
            // `ExecHashSubPlan`
            Cached::Hashed { rows, table, nulls } => {
                let keys = self.hash.as_ref().unwrap();
                let mut h = Some(0u32);
                for (l, f, _, _) in keys {
                    h = match (h, l.eval(row, cx, None)?) {
                        (Some(h), Some(v)) => Some(
                            h.rotate_left(1) ^ f.call(std::slice::from_ref(&v))?.as_i32() as u32,
                        ),
                        _ => None,
                    };
                }
                // matches nodeSubplan.c ExecHashSubPlan: no hashnulls table
                // when UNKNOWN may be FALSE
                let Some(h) = h else {
                    if self.unknown_eq_false {
                        return Ok(Some(Datum::from_bool(false)));
                    }
                    // a NULL outer key: NULL unless the subquery is empty
                    let mut it = rows.iter();
                    return self.scan(&mut || Ok(it.next().cloned()), row, cx);
                };
                let mut it = table.get(&h).into_iter().flatten().map(|&i| &rows[i]);
                let r = self.scan(&mut || Ok(it.next().cloned()), row, cx)?;
                if r.as_ref().is_some_and(|d| d.as_bool()) || self.unknown_eq_false {
                    return Ok(r.or(Some(Datum::from_bool(false))));
                }
                // not found: NULL if a row with a NULL key could match
                let mut it = nulls.iter().map(|&i| &rows[i]);
                self.scan(&mut || Ok(it.next().cloned()), row, cx)
            }
        }
    }

    /// Set the output-column parameters from a subquery row.
    fn set_params(&self, r: &[Option<Datum>], cx: &ExecCx) {
        let mut p = cx.params.borrow_mut();
        for (i, &id) in self.param_ids.iter().enumerate() {
            p[id] = r[i].clone();
        }
        cx.param_gen.set(cx.param_gen.get() + 1);
    }

    /// `ExecScanSubPlan` over the subquery's rows.
    fn scan(
        &self,
        next: &mut dyn FnMut() -> Result<Option<Row>>,
        row: &[Option<Datum>],
        cx: &ExecCx,
    ) -> Result<Option<Datum>> {
        let more_than_one = || {
            error!(
                sqlstate::CARDINALITY_VIOLATION,
                "more than one row returned by a subquery used as an expression"
            )
        };
        let mut found = false;
        let mut value = None;
        let mut is_null = false;
        let mut arr = ArrayBuild::default();
        while let Some(r) = next()? {
            cx.check_cancel()?;
            match self.kind {
                SubLinkType::Exists => return Ok(Some(Datum::from_bool(true))),
                SubLinkType::Expr => {
                    if found {
                        return Err(more_than_one());
                    }
                    found = true;
                    value = r.into_iter().next().flatten();
                }
                SubLinkType::MultiExpr => {
                    if found {
                        return Err(more_than_one());
                    }
                    found = true;
                    value = r.into_iter().nth(self.out_col - 1).flatten();
                }
                SubLinkType::Array => {
                    let (elem, arrays) = self.array.as_ref().unwrap();
                    arr.add(elem, *arrays, r.into_iter().next().flatten())?;
                }
                SubLinkType::RowCompare => {
                    if found {
                        return Err(more_than_one());
                    }
                    found = true;
                    self.set_params(&r, cx);
                    value = self.testexpr.as_ref().unwrap().eval(row, cx, None)?;
                }
                SubLinkType::Any | SubLinkType::All => {
                    self.set_params(&r, cx);
                    let any = self.kind == SubLinkType::Any;
                    match self.testexpr.as_ref().unwrap().eval(row, cx, None)? {
                        None => is_null = true,
                        Some(b) if b.as_bool() == any => return Ok(Some(b)),
                        Some(_) => {}
                    }
                }
            }
        }
        Ok(match self.kind {
            SubLinkType::Exists => Some(Datum::from_bool(false)),
            SubLinkType::Expr | SubLinkType::MultiExpr | SubLinkType::RowCompare => value,
            SubLinkType::Array => {
                let elem = &self.array.as_ref().unwrap().0;
                match arr.finish(elem)? {
                    Some(a) => Some(a),
                    None => Some(Array::empty(elem.typ).encode(elem)),
                }
            }
            SubLinkType::Any | SubLinkType::All if is_null => None,
            SubLinkType::Any => Some(Datum::from_bool(false)),
            SubLinkType::All => Some(Datum::from_bool(true)),
        })
    }
}

/// The cursor name of `WHERE CURRENT OF`: its name, or the refcursor
/// parameter's value (`fetch_cursor_param_value`).
pub(crate) fn current_of_name(
    cat: &CatalogSnapshot,
    c: &CurrentOfExpr,
    layout: &Layout,
) -> Result<ExprState> {
    if c.cursor_param == 0 {
        return Ok(ExprState::Const(Some(Datum::from_bytes(
            c.cursor_name.as_bytes(),
        ))));
    }
    let p = Expr::Param(Param {
        paramkind: ParamKind::Extern,
        paramid: c.cursor_param,
        paramtype: super::typeio::oid::REFCURSOR,
        paramtypmod: -1,
        paramcollid: 0,
        location: Loc(-1),
    });
    compile(cat, &p, layout)
}
