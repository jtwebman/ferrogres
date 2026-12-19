//! Aggregation: src/backend/executor/nodeAgg.c (sorted, plain, hashed).
//! The transition and final functions whose state is `internal` or an
//! array (numeric.c, float.c, varlena.c) run natively here; the others are
//! ordinary built-ins called with nodeAgg.c's NULL rules.
//!
//! Hashed aggregation past `hash_mem` spills as stock's does: once the
//! table's groups (stock's units: bucket array, group key tuples and
//! per-group states) pass the limit, rows of new groups go to partition
//! files by their hash bits, and each partition is a batch aggregated
//! later, spilling again on more bits if need be. The memory counted is a
//! model of stock's three contexts (the bucket arrays' AllocSet, the
//! entries' bump context, the by-reference transition states' AllocSet),
//! fed the allocations stock's code would make. ponytail: each hashed
//! grouping set runs on its own.
//! Finished groups go through a tuplestore, grouping sets' input too.

use super::expr::{ExprState, Layout, Row, compile};
use super::logtape::{LogSet, LogTape};
use super::sort::{ColTy, Hll, Tuplesort, datum_end, hash_uint32, maxalign, mintuple_len_ty};
use super::spill::{self, Spill};
use super::tuplehash::{Keys, SimpleHash};
use super::tuplestore::Tuplestore;
use super::typeio::IoCx;
use super::{ExecCx, Node, compare};
use crate::nodes::{AggSets, AggSplit, Aggref, SortKey};
use crate::plan::cost::Params;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use std::cmp::Ordering;
use storage::BLCKSZ;
use storage::Oid;
use storage::buffile::BufFile;
use types::array::{Array, Elem};
use types::{Builtin, Datum, NumericAggState, Support, typoid};

/// How a transition function runs.
enum Trans {
    /// A function over a plain state value: the built-in `f` when there
    /// is one, else (and for NULL arguments of a non-strict one) `call`.
    Generic {
        f: Option<Support>,
        call: Option<Call>,
        strict: bool,
        /// `int8inc` / `int8inc_any` (count): adds 1 inline.
        count: bool,
    },
    /// `int2_sum` / `int4_sum`: non-strict, int8 state.
    IntSum,
    /// `int2_avg_accum` / `int4_avg_accum`: (count, sum).
    IntAvg,
    /// `numeric_avg_accum`, `numeric_accum`, `int8_avg_accum`,
    /// `int2/4/8_accum`: exact sums (`x2`: and sums of squares).
    Numeric { x2: bool },
    /// `float4_accum` / `float8_accum`: (N, Sx, Sxx), Youngs-Cramer.
    Float,
    /// `interval_avg_accum`.
    IntervalAgg,
    /// `string_agg_transfn` / `bytea_string_agg_transfn`.
    StringAgg,
    /// `array_agg_transfn` (`elem`: the input type) or, with `arrays`,
    /// `array_agg_array_transfn` (`elem`: the inputs' element type).
    ArrayAgg { elem: Elem, arrays: bool },
    /// `range_agg_transfn` / `multirange_agg_transfn` (`typ`: the input type,
    /// a built-in range or multirange type): collect the inputs.
    RangeAgg {
        typ: Oid,
        elem: Elem,
        from_multi: bool,
    },
    /// The json/jsonb aggregates (`jsonfuncs`), over the argument types.
    Json {
        kind: super::jsonfuncs::AggKind,
        types: Vec<Oid>,
    },
}

enum Final {
    /// The state is the result.
    None,
    /// `f` as for [`Trans::Generic`]; `nextra`: finalfunc_extra's NULL
    /// arguments.
    Generic {
        f: Option<Builtin>,
        call: Option<Call>,
        strict: bool,
        nextra: usize,
    },
    NumSum,
    NumAvg,
    NumVar {
        samp: bool,
        sqrt: bool,
    },
    Int8Avg,
    FloatAvg,
    IntervalAvg,
    IntervalSum,
    FloatVar {
        samp: bool,
        sqrt: bool,
    },
    StringAgg,
    ArrayAgg,
    RangeAgg,
    Json,
}

#[derive(Clone)]
pub(super) enum State {
    /// `transValue`; `no_value` = `noTransValue` (no initial value and no
    /// input yet).
    Value {
        v: Option<Datum>,
        no_value: bool,
    },
    IntAvg {
        count: i64,
        sum: i64,
    },
    // (the larger states boxed: hashed aggregation keeps a state per group
    // in one array, which stays small, as stock's 16-byte per-group data)
    Numeric(Box<NumericAggState>),
    Float([f64; 3]),
    Interval(Box<types::datetime::timestamp::IntervalAggState>),
    /// string_agg's buffer: every input after its delimiter, and the first
    /// delimiter's length (`cursor`), dropped at the end.
    Str(Option<(Vec<u8>, usize)>),
    Arr(Box<ArrayBuild>),
    Json(Box<Option<super::jsonfuncs::AggState>>),
}

/// `ArrayBuildState` / `ArrayBuildStateArr`: the inputs so far (`None`
/// before the first), and for array inputs their shape.
#[derive(Clone, Default)]
pub(crate) struct ArrayBuild {
    items: Option<Vec<Option<Datum>>>,
    n: i32,
    dims: Vec<i32>,
    lbs: Vec<i32>,
}

impl ArrayBuild {
    /// `accumArrayResult` (`arrays`: `accumArrayResultArr`).
    pub(crate) fn add(&mut self, elem: &Elem, arrays: bool, v: Option<Datum>) -> Result<()> {
        let items = self.items.get_or_insert_with(Vec::new);
        if !arrays {
            if items.len() >= types::array::MAX_ARRAY_SIZE {
                return Err(error!(
                    sqlstate::PROGRAM_LIMIT_EXCEEDED,
                    "array size exceeds the maximum allowed (%zu)",
                    types::array::MAX_ARRAY_SIZE
                ));
            }
            items.push(v);
            self.n += 1;
            return Ok(());
        }
        let Some(v) = &v else {
            return Err(error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "cannot accumulate null arrays"
            ));
        };
        let x = Array::decode(v.as_bytes(), elem)?;
        if self.n == 0 {
            if x.ndim() == 0 {
                return Err(error!(
                    sqlstate::ARRAY_SUBSCRIPT_ERROR,
                    "cannot accumulate empty arrays"
                ));
            }
            if x.ndim() + 1 > types::array::MAXDIM {
                return Err(error!(
                    sqlstate::PROGRAM_LIMIT_EXCEEDED,
                    "number of array dimensions (%d) exceeds the maximum allowed (%d)",
                    x.ndim() as i32 + 1,
                    types::array::MAXDIM as i32
                ));
            }
            self.dims = x.dims.clone();
            self.lbs = x.lbounds.clone();
        } else if self.dims != x.dims || self.lbs != x.lbounds {
            return Err(error!(
                sqlstate::ARRAY_SUBSCRIPT_ERROR,
                "cannot accumulate arrays of different dimensionality"
            ));
        }
        items.extend(x.items);
        self.n += 1;
        Ok(())
    }

    /// The inputs added.
    pub(crate) fn into_items(self) -> Vec<Option<Datum>> {
        self.items.unwrap_or_default()
    }

    /// `makeArrayResult`: `None` if nothing was added.
    pub(crate) fn finish(self, elem: &Elem) -> Result<Option<Datum>> {
        let Some(items) = self.items else {
            return Ok(None);
        };
        let (mut d, mut l) = (vec![self.n], vec![1]);
        d.extend(self.dims);
        l.extend(self.lbs);
        Ok(Some(
            Array {
                elemtype: elem.typ,
                dims: d,
                lbounds: l,
                items,
            }
            .build(elem)?,
        ))
    }
}

/// An ordered-set aggregate's final function (orderedsetaggs.c).
#[derive(Clone, Copy, PartialEq)]
enum OrderedSet {
    PercentileDisc { multi: bool },
    PercentileCont { multi: bool, interval: bool },
    Mode,
    Rank,
    DenseRank,
    PercentRank,
    CumeDist,
}

/// One aggregate call (`AggStatePerTrans` + `AggStatePerAgg`).
pub struct AggRun {
    /// An ordered-set aggregate: its kind and direct arguments.
    ordered_set: Option<(OrderedSet, Vec<ExprState>)>,
    /// The sorted column's type (ordered-set results).
    elem: Option<Elem>,
    /// Every argument entry, junk ORDER BY ones too.
    pub(super) args: Vec<ExprState>,
    /// The non-junk arguments come first.
    pub(super) nargs: usize,
    pub(super) filter: Option<ExprState>,
    argtype: Oid,
    /// Sort the group's inputs by these (ORDER BY, or DISTINCT's keys).
    order: Vec<(SortKey, Support)>,
    distinct: bool,
    /// The input arrives sorted by `order` (`aggpresorted`).
    presorted: bool,
    trans: Trans,
    /// A by-reference transition type's `typlen` (not `internal`).
    transref: Option<i16>,
    init: Option<Datum>,
    fin: Final,
    /// Moving-aggregate mode (windows): the inverse transition function
    /// and whether it's strict.
    pub(super) inv: Option<(Call, bool)>,
    /// `Initial`: [`finish`](Self::finish) returns the serialized state;
    /// `Final`: [`advance`](Self::advance) combines such a state (the one
    /// argument) into the group's.
    split: AggSplit,
}

/// The `internal` pseudo-type.
const INTERNAL: Oid = 2281;

/// A support function called the fmgr way (nodeAgg.c
/// `build_aggregate_transfn_expr` + `FunctionCallInvoke`): any language,
/// NULL arguments, a NULL result. A call over slots 0.. of a scratch row.
pub(super) struct Call(ExprState);

impl Call {
    pub(super) fn new(
        cat: &CatalogSnapshot,
        funcid: Oid,
        argtypes: &[Oid],
        rettype: Oid,
        inputcollid: Oid,
    ) -> Result<Call> {
        use crate::nodes::{Expr, FuncExpr, Loc};
        let args = (argtypes.iter().enumerate())
            .map(|(i, &t)| crate::analyze::var(1, i as i16 + 1, t, -1, inputcollid))
            .collect();
        let e = Expr::Func(FuncExpr {
            syn: Default::default(),
            funcid,
            funcresulttype: rettype,
            funcretset: false,
            // a VARIADIC argument arrives as its array
            funcvariadic: cat.proc(funcid).is_some_and(|p| p.provariadic != 0),
            funcformat: parser::ast::CoercionForm::ExplicitCall,
            funccollid: 0,
            inputcollid,
            args,
            location: Loc(-1),
        });
        let layout = (0..argtypes.len())
            .map(|i| ((1, i as i16 + 1), i))
            .collect();
        Ok(Call(compile(cat, &e, &layout)?))
    }

    pub(super) fn call(&self, cx: &ExecCx, args: &[Option<Datum>]) -> Result<Option<Datum>> {
        self.0.eval(args, cx, None)
    }
}

/// `resolve_aggregate_transtype`: a polymorphic transition type from the
/// actual input types.
fn resolve_transtype(io: &IoCx, a: &Aggref, transtype: Oid) -> Result<Oid> {
    if !crate::analyze::is_polymorphic(transtype) {
        return Ok(transtype);
    }
    let Some(p) = io.cat.proc(a.aggfnoid) else {
        return Ok(transtype);
    };
    let acx = crate::analyze::Cx {
        cat: io.cat,
        sp: io.sp,
        dt: io.dt,
        sql: "",
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let n = p.proargtypes.len().min(a.aggargtypes.len());
    acx.enforce_generic_type_consistency(
        &a.aggargtypes[..n],
        &mut p.proargtypes[..n].to_vec(),
        transtype,
    )
}

/// A plain built-in `f`, called directly; others go through [`Call`]
/// (catalog-aware comparisons of records and arrays, other languages).
fn plain_builtin(cat: &CatalogSnapshot, f: Oid) -> Option<Builtin> {
    match super::expr::implementation(cat, f) {
        Ok((super::expr::Impl::Builtin(b), _)) => Some(b),
        _ => None,
    }
}

fn proc_src(cat: &CatalogSnapshot, oid: Oid) -> &str {
    cat.proc(oid).map_or("", |p| p.prosrc.as_str())
}

fn float_overflow() -> errors::PgError {
    error!(
        sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
        "value out of range: overflow"
    )
}

impl AggRun {
    /// `ExecInitAgg`'s per-aggregate setup; `layout` is the input row's.
    pub fn new(io: &IoCx, a: &Aggref, layout: &Layout) -> Result<AggRun> {
        Self::build(io, a, layout, false, AggSplit::Simple)
    }

    /// For a Partial (`Initial`) or Finalize (`Final`) Agg; a `Final`
    /// one's `a` has the partial state column as its one argument.
    pub fn new_split(io: &IoCx, a: &Aggref, layout: &Layout, split: AggSplit) -> Result<AggRun> {
        Self::build(io, a, layout, false, split)
    }

    /// For a window aggregate: with `moving`, the moving-aggregate
    /// implementation (`aggm*`, nodeWindowAgg.c `initialize_peragg`'s
    /// `use_ma_code`) when it has an inverse we can run; else the plain one.
    pub(super) fn new_window(
        io: &IoCx,
        a: &Aggref,
        layout: &Layout,
        moving: bool,
    ) -> Result<AggRun> {
        if moving
            && let Ok(r) = Self::build(io, a, layout, true, AggSplit::Simple)
            && r.inv.is_some()
        {
            return Ok(r);
        }
        Self::build(io, a, layout, false, AggSplit::Simple)
    }

    fn build(
        io: &IoCx,
        a: &Aggref,
        layout: &Layout,
        moving: bool,
        split: AggSplit,
    ) -> Result<AggRun> {
        let cat = io.cat;
        let agg = cat.aggregate(a.aggfnoid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for aggregate %u", a.aggfnoid
            )
        })?;
        if moving && agg.aggminvtransfn == 0 {
            return Err(not_implemented(cat, agg.aggminvtransfn));
        }
        let (transfn, finalfn, decl_transtype, initval, finalextra) = if moving {
            (
                agg.aggmtransfn,
                agg.aggmfinalfn,
                agg.aggmtranstype,
                &agg.aggminitval,
                agg.aggmfinalextra,
            )
        } else {
            (
                agg.aggtransfn,
                agg.aggfinalfn,
                agg.aggtranstype,
                &agg.agginitval,
                agg.aggfinalextra,
            )
        };
        let transtype = resolve_transtype(io, a, decl_transtype)?;
        let ordered_set = if agg.aggkind == b'n' {
            None
        } else {
            let kind = match proc_src(cat, finalfn) {
                "percentile_disc_final" => OrderedSet::PercentileDisc { multi: false },
                "percentile_disc_multi_final" => OrderedSet::PercentileDisc { multi: true },
                "percentile_cont_float8_final" => OrderedSet::PercentileCont {
                    multi: false,
                    interval: false,
                },
                "percentile_cont_interval_final" => OrderedSet::PercentileCont {
                    multi: false,
                    interval: true,
                },
                "percentile_cont_float8_multi_final" => OrderedSet::PercentileCont {
                    multi: true,
                    interval: false,
                },
                "percentile_cont_interval_multi_final" => OrderedSet::PercentileCont {
                    multi: true,
                    interval: true,
                },
                "mode_final" => OrderedSet::Mode,
                "hypothetical_rank_final" => OrderedSet::Rank,
                "hypothetical_dense_rank_final" => OrderedSet::DenseRank,
                "hypothetical_percent_rank_final" => OrderedSet::PercentRank,
                "hypothetical_cume_dist_final" => OrderedSet::CumeDist,
                _ => return Err(not_implemented(cat, finalfn)),
            };
            let direct = (a.aggdirectargs.iter())
                .map(|e| compile(cat, e, layout))
                .collect::<Result<_>>()?;
            Some((kind, direct))
        };
        let trans = match proc_src(cat, transfn) {
            // The rows are kept and sorted (ordered_set_transition[_multi]).
            _ if ordered_set.is_some() => Trans::IntSum,
            // (finalizing, only when combined by int8pl)
            "int2_sum" | "int4_sum"
                if split != AggSplit::Final || proc_src(cat, agg.aggcombinefn) == "int8pl" =>
            {
                Trans::IntSum
            }
            "int2_avg_accum" | "int4_avg_accum" => Trans::IntAvg,
            "numeric_avg_accum" | "int8_avg_accum" => Trans::Numeric { x2: false },
            "numeric_accum" | "int2_accum" | "int4_accum" | "int8_accum" => {
                Trans::Numeric { x2: true }
            }
            "float4_accum" | "float8_accum" => Trans::Float,
            "interval_avg_accum" => Trans::IntervalAgg,
            "string_agg_transfn" | "bytea_string_agg_transfn" => Trans::StringAgg,
            src @ ("array_agg_transfn" | "array_agg_array_transfn") => {
                let t = a.aggargtypes.first().copied().unwrap_or(0);
                let arrays = src == "array_agg_array_transfn";
                let et = if arrays {
                    cat.element_type(cat.base_type(t))
                } else {
                    t
                };
                if et == 0 {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "could not determine input data type"
                    ));
                }
                Trans::ArrayAgg {
                    elem: super::typeio::elem_info(cat, et)?,
                    arrays,
                }
            }
            src @ ("range_agg_transfn" | "multirange_agg_transfn") => {
                let t = cat.base_type(a.aggargtypes.first().copied().unwrap_or(0));
                Trans::RangeAgg {
                    typ: t,
                    elem: super::typeio::elem_info(cat, t)?,
                    from_multi: src == "multirange_agg_transfn",
                }
            }
            src if super::jsonfuncs::agg_kind(src).is_some() => Trans::Json {
                kind: super::jsonfuncs::agg_kind(src).unwrap(),
                types: a.aggargtypes.clone(),
            },
            _ => {
                if decl_transtype == INTERNAL {
                    // An internal state only works natively.
                    return Err(not_implemented(cat, transfn));
                }
                // A Finalize Agg advances by the combine function, over
                // two states.
                let (transfn, argtypes) = if split == AggSplit::Final {
                    (agg.aggcombinefn, &[transtype][..])
                } else {
                    (transfn, &a.aggargtypes[..])
                };
                let builtin = cat
                    .collated_builtin(transfn, a.inputcollid)
                    .or(plain_builtin(cat, transfn).map(Support::from));
                let strict = cat.proc(transfn).is_some_and(|p| p.proisstrict);
                // max/min of an enum order by pg_enum.enumsortorder
                let f = match proc_src(cat, transfn) {
                    "enum_larger" => Some(cat.enum_minmax_support(true)),
                    "enum_smaller" => Some(cat.enum_minmax_support(false)),
                    _ => builtin,
                };
                let call = if f.is_none() || !strict {
                    let mut types = vec![transtype];
                    types.extend(argtypes);
                    Some(Call::new(cat, transfn, &types, transtype, a.inputcollid)?)
                } else {
                    None
                };
                let count = matches!(proc_src(cat, transfn), "int8inc" | "int8inc_any");
                Trans::Generic {
                    f,
                    call,
                    strict,
                    count,
                }
            }
        };
        let fin = match (finalfn, proc_src(cat, finalfn)) {
            _ if ordered_set.is_some() => Final::None,
            (0, _) => Final::None,
            (_, "numeric_sum" | "numeric_poly_sum") => Final::NumSum,
            (_, "numeric_avg" | "numeric_poly_avg") => Final::NumAvg,
            (_, "int8_avg") => Final::Int8Avg,
            (_, "float8_avg") => Final::FloatAvg,
            (_, "interval_avg") => Final::IntervalAvg,
            (_, "interval_sum") => Final::IntervalSum,
            (_, "string_agg_finalfn" | "bytea_string_agg_finalfn") => Final::StringAgg,
            (_, "array_agg_finalfn" | "array_agg_array_finalfn") => Final::ArrayAgg,
            (_, "range_agg_finalfn") => Final::RangeAgg,
            (_, f) if super::jsonfuncs::is_agg_final(f) => Final::Json,
            (_, "numeric_var_pop" | "numeric_poly_var_pop") => Final::NumVar {
                samp: false,
                sqrt: false,
            },
            (_, "numeric_var_samp" | "numeric_poly_var_samp") => Final::NumVar {
                samp: true,
                sqrt: false,
            },
            (_, "numeric_stddev_pop" | "numeric_poly_stddev_pop") => Final::NumVar {
                samp: false,
                sqrt: true,
            },
            (_, "numeric_stddev_samp" | "numeric_poly_stddev_samp") => Final::NumVar {
                samp: true,
                sqrt: true,
            },
            (_, "float8_var_pop") => Final::FloatVar {
                samp: false,
                sqrt: false,
            },
            (_, "float8_var_samp") => Final::FloatVar {
                samp: true,
                sqrt: false,
            },
            (_, "float8_stddev_pop") => Final::FloatVar {
                samp: false,
                sqrt: true,
            },
            (_, "float8_stddev_samp") => Final::FloatVar {
                samp: true,
                sqrt: true,
            },
            (fid, _) => {
                let p = cat.proc(fid);
                let strict = p.is_some_and(|p| p.proisstrict);
                let nextra = if finalextra {
                    p.map_or(0, |p| p.proargtypes.len().saturating_sub(1))
                } else {
                    0
                };
                let f = plain_builtin(cat, fid);
                let call = if f.is_none() || !strict {
                    // build_aggregate_finalfn_expr: the extra arguments
                    // have the input types
                    let mut types = vec![transtype];
                    for i in 0..nextra {
                        let declared = p.map_or(0, |p| p.proargtypes[i + 1]);
                        types.push(a.aggargtypes.get(i).copied().unwrap_or(declared));
                    }
                    Some(Call::new(cat, fid, &types, a.aggtype, a.inputcollid)?)
                } else {
                    None
                };
                Final::Generic {
                    f,
                    call,
                    strict,
                    nextra,
                }
            }
        };
        // A native transition needs its matching native final.
        let ok = match &trans {
            Trans::Generic { .. } | Trans::IntSum => {
                matches!(fin, Final::None | Final::Generic { .. })
            }
            Trans::IntAvg => matches!(fin, Final::Int8Avg),
            Trans::Numeric { .. } => {
                matches!(fin, Final::NumSum | Final::NumAvg | Final::NumVar { .. })
            }
            Trans::Float => matches!(fin, Final::FloatAvg | Final::FloatVar { .. }),
            Trans::IntervalAgg => matches!(fin, Final::IntervalAvg | Final::IntervalSum),
            Trans::StringAgg => matches!(fin, Final::StringAgg),
            Trans::ArrayAgg { .. } => matches!(fin, Final::ArrayAgg),
            Trans::RangeAgg { .. } => matches!(fin, Final::RangeAgg),
            Trans::Json { .. } => matches!(fin, Final::Json),
        };
        if !ok {
            return Err(not_implemented(cat, finalfn));
        }
        let init = match (&trans, initval) {
            (Trans::Generic { .. } | Trans::IntSum, Some(s)) => {
                Some(super::typeio::input(io, transtype, s, -1)?)
            }
            _ => None,
        };
        let keys = if a.aggdistinct.is_empty() {
            &a.aggorder
        } else {
            &a.aggdistinct
        };
        let order = keys
            .iter()
            .map(|sc| {
                let col = crate::plan::sort_group_col(&a.args, sc);
                let k = crate::plan::sort_key(cat, sc, col, Some(a.args[col].expr.collation()))?;
                super::sort_fn(cat, &k)
            })
            .collect::<Result<_>>()?;
        let elem = match &ordered_set {
            Some((
                OrderedSet::PercentileDisc { multi: true }
                | OrderedSet::PercentileCont { multi: true, .. },
                _,
            )) => Some(super::typeio::elem_info(
                cat,
                a.aggargtypes[a.aggdirectargs.len()],
            )?),
            _ => None,
        };
        let inv = match &trans {
            Trans::Generic { .. } if moving => {
                let f = agg.aggminvtransfn;
                let mut types = vec![transtype];
                types.extend(&a.aggargtypes);
                let strict = cat.proc(f).is_some_and(|p| p.proisstrict);
                Some((Call::new(cat, f, &types, transtype, a.inputcollid)?, strict))
            }
            _ => None,
        };
        Ok(AggRun {
            ordered_set,
            elem,
            args: a
                .args
                .iter()
                .map(|t| compile(cat, &t.expr, layout))
                .collect::<Result<_>>()?,
            nargs: a.args.iter().filter(|t| !t.resjunk).count(),
            filter: a
                .aggfilter
                .as_ref()
                .map(|f| compile(cat, f, layout))
                .transpose()?,
            // int2/int4_sum's combine function adds int8 states
            argtype: if split == AggSplit::Final {
                typoid::INT8
            } else {
                a.aggargtypes.first().copied().unwrap_or(0)
            },
            order,
            distinct: !a.aggdistinct.is_empty(),
            presorted: a.aggpresorted,
            trans,
            transref: (transtype != INTERNAL)
                .then(|| cat.typ(transtype))
                .flatten()
                .filter(|t| !t.typbyval)
                .map(|t| t.typlen),
            init,
            fin,
            inv,
            split,
        })
    }

    /// Whether a row with arguments `a` enters the transition state
    /// (a strict transition function skips NULL inputs).
    pub(super) fn counts(&self, a: &[Option<Datum>]) -> bool {
        match &self.trans {
            Trans::Generic { strict, .. } => !(*strict && a.iter().any(Option::is_none)),
            _ => true,
        }
    }

    /// nodeWindowAgg.c `advance_windowaggregate_base`: remove a row's
    /// arguments `a` with the inverse transition function. `Ok(false)`:
    /// it couldn't (returned NULL), so the aggregate must restart.
    pub(super) fn retreat(&self, cx: &ExecCx, st: &mut State, a: &[Option<Datum>]) -> Result<bool> {
        let (Some((inv, _)), State::Value { v, .. }) = (&self.inv, st) else {
            return Ok(false);
        };
        if v.is_none() {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "aggregate transition value is NULL before inverse transition"
            ));
        }
        let mut row = Vec::with_capacity(a.len() + 1);
        row.push(v.clone());
        row.extend_from_slice(a);
        match inv.call(cx, &row)? {
            None => Ok(false),
            n => {
                *v = n;
                Ok(true)
            }
        }
    }

    pub(super) fn new_state(&self) -> State {
        match self.trans {
            Trans::Generic { .. } | Trans::IntSum => State::Value {
                v: self.init.clone(),
                no_value: self.init.is_none(),
            },
            Trans::IntAvg => State::IntAvg { count: 0, sum: 0 },
            Trans::Numeric { x2 } => State::Numeric(Box::new(NumericAggState::new(x2))),
            Trans::Float => State::Float([0.0; 3]),
            Trans::IntervalAgg => State::Interval(Default::default()),
            Trans::StringAgg => State::Str(None),
            Trans::ArrayAgg { .. } | Trans::RangeAgg { .. } => State::Arr(Default::default()),
            Trans::Json { .. } => State::Json(Default::default()),
        }
    }

    /// `initialize_aggregate`'s copy of a by-reference initial value into
    /// the aggregate context: float8_accum's `{0,0,0}` (a 48-byte float8
    /// array), int2/int4_avg_accum's `{0,0}` (40 bytes of int8 array).
    fn track_init(&self, m: &mut Aset, g: &mut Group) {
        let size = match (&self.trans, self.transref, &self.init) {
            (Trans::Float, ..) => 48,
            (Trans::IntAvg, ..) => 40,
            (Trans::Generic { .. }, Some(len), Some(d)) => datum_size(len, d, false),
            _ => return,
        };
        g.more().mem.c[0] = m.alloc(size);
    }

    /// The allocations the transition function made for input `a` in the
    /// aggregate context, now that `st` has taken it (`old`: a by-reference
    /// plain state's value before). ponytail: plain by-reference values,
    /// string_agg, array_agg of scalars and the numeric/int128 accumulators;
    /// other `internal` states (array_agg of arrays, range_agg, the json
    /// aggregates, interval avg) and numeric's carry digit after 9999 inputs
    /// aren't counted.
    fn track(&self, m: &mut Aset, g: &mut Group, a: &[Option<Datum>], old: Option<Option<Datum>>) {
        let (st, more) = (g.state.as_ref().unwrap(), &mut g.more);
        // (the group's chunks, made when one is first counted)
        fn mem(more: &mut Option<Box<GroupMore>>) -> &mut TransMem {
            &mut more.get_or_insert_default().mem
        }
        // (a Finalize Agg's combine functions: not counted)
        if self.split == AggSplit::Final {
            return;
        }
        match (&self.trans, st) {
            // execExprInterp.c ExecAggInitGroup, ExecAggCopyTransValue: a
            // new value (the input's, or one the function made) copied in,
            // then the old one freed. ponytail: a function returning its
            // input on a tie (text_larger's arg2) is taken as the rule.
            (Trans::Generic { .. }, State::Value { v, .. }) => {
                let (Some(len), Some(old)) = (self.transref, old) else {
                    return;
                };
                let input = a.first().and_then(Option::as_ref);
                let from_input = |v: &Datum| input.is_some_and(|i| i.bytes() == v.bytes());
                let changed = match (&old, v) {
                    (_, Some(n)) if from_input(n) => true,
                    (Some(o), Some(n)) => o.bytes() != n.bytes(),
                    (None, None) => false,
                    _ => true,
                };
                if changed {
                    let c = match v {
                        Some(n) => m.alloc(datum_size(len, n, from_input(n))),
                        None => Chunk::None,
                    };
                    m.free(std::mem::replace(&mut mem(more).c[0], c));
                }
            }
            // varlena.c makeStringAggState, stringinfo.c enlargeStringInfo
            (Trans::StringAgg, State::Str(Some((buf, _)))) => {
                let g = mem(more);
                if g.c[0] == Chunk::None {
                    g.c[0] = m.alloc(24);
                    g.c[1] = m.alloc(1024);
                    g.n = 1024;
                }
                if buf.len() + 1 > g.n {
                    let mut n = g.n * 2;
                    while buf.len() + 1 > n {
                        n *= 2;
                    }
                    g.c[1] = m.realloc(g.c[1], n);
                    g.n = n;
                }
            }
            // arrayfuncs.c initArrayResult (no subcontext: 8 elements),
            // accumArrayResult
            (
                Trans::ArrayAgg {
                    elem,
                    arrays: false,
                },
                State::Arr(b),
            ) => {
                let g = mem(more);
                if g.c[0] == Chunk::None {
                    g.c[0] = m.alloc(48);
                    g.c[1] = m.alloc(64);
                    g.c[2] = m.alloc(8);
                    g.n = 8;
                }
                if b.n as usize > g.n {
                    g.n *= 2;
                    g.c[1] = m.realloc(g.c[1], g.n * 8);
                    g.c[2] = m.realloc(g.c[2], g.n);
                }
                // a by-reference element's copy (a varlena detoasted)
                if !elem.byval
                    && let Some(Some(d)) = a.first()
                {
                    m.alloc(datum_size(elem.len, d, false));
                }
            }
            // numeric.c makeNumericAggState, do_numeric_accum,
            // accum_sum_rescale (int8_accum's NumericAggState too)
            (Trans::Numeric { x2 }, _)
                if self.argtype == typoid::NUMERIC || (*x2 && self.argtype == typoid::INT8) =>
            {
                let g = mem(more);
                if g.c[0] == Chunk::None {
                    g.c[0] = m.alloc(144);
                }
                let Some(Some(d)) = a.first() else { return };
                let int8;
                let x = if self.argtype == typoid::NUMERIC {
                    d.as_bytes()
                } else {
                    int8 = types::int8_numeric(d.as_i64());
                    &int8[..]
                };
                let Some(shape) = numeric_shape(x) else {
                    return;
                };
                let TransMem {
                    c,
                    n,
                    weight,
                    n2,
                    weight2,
                } = g;
                accum_rescale(m, (weight, n), &mut c[1..3], shape);
                // mul_var(X, X, dscale * 2): the square's shape
                if *x2
                    && let Ok(sq) = types::numeric_mul(x, x)
                    && let Some(shape) = numeric_shape(&sq)
                {
                    accum_rescale(m, (weight2, n2), &mut c[3..5], shape);
                }
            }
            // numeric.c makeInt128AggState (int8_avg_accum, int2/4_accum)
            (Trans::Numeric { .. }, _) if mem(more).c[0] == Chunk::None => {
                mem(more).c[0] = m.alloc(48)
            }
            _ => {}
        }
    }

    /// Whether [`Self::track`] can count anything (else hashed
    /// aggregation advances it like a plain one: no copy of the input).
    #[inline]
    fn tracks(&self) -> bool {
        self.split != AggSplit::Final
            && match self.trans {
                Trans::Generic { .. } => self.transref.is_some(),
                Trans::StringAgg | Trans::Numeric { .. } => true,
                Trans::ArrayAgg { arrays, .. } => !arrays,
                _ => false,
            }
    }

    /// A by-reference transition value before an advance, when tracking
    /// memory.
    fn old_value(&self, mem: &Option<&mut Aset>, g: &Group) -> Option<Option<Datum>> {
        match (mem, self.transref, &g.state) {
            (Some(_), Some(_), Some(State::Value { v, .. })) => Some(v.clone()),
            _ => None,
        }
    }

    /// `int8inc`/`int8inc_any` (count) advanced in the group's row.
    #[inline]
    fn count(&self) -> bool {
        matches!(self.trans, Trans::Generic { count: true, .. }) && self.split != AggSplit::Final
    }

    /// `int2_sum`/`int4_sum` advanced in the group's row.
    #[inline]
    fn int_sum(&self) -> bool {
        matches!(self.trans, Trans::IntSum) && self.split != AggSplit::Final
    }

    #[inline]
    fn int_arg(&self, d: &Datum) -> i64 {
        match self.argtype {
            typoid::INT2 => d.as_i16().into(),
            typoid::INT4 => d.as_i32().into(),
            _ => d.as_i64(),
        }
    }

    /// `advance_transition_function` for one input row's arguments.
    pub(super) fn advance(&self, cx: &ExecCx, st: &mut State, a: &[Option<Datum>]) -> Result<()> {
        if self.split == AggSplit::Final && !matches!(st, State::Value { .. }) {
            return self.combine(st, &a[0]);
        }
        let io = &cx.io;
        match (&self.trans, st) {
            (
                Trans::Generic {
                    f,
                    call,
                    strict,
                    count,
                },
                State::Value { v, no_value },
            ) => {
                if *strict {
                    if a.iter().any(Option::is_none) {
                        return Ok(());
                    }
                    if *no_value {
                        // The first input becomes the state.
                        *v = a[0].clone();
                        *no_value = false;
                        return Ok(());
                    }
                    if v.is_none() {
                        return Ok(());
                    }
                }
                let nulls = v.is_none() || a.iter().any(Option::is_none);
                // count: int8inc's work without the call (its overflow
                // error comes from the call below)
                if *count
                    && !nulls
                    && let Some(n) = v.as_ref().and_then(|s| s.as_i64().checked_add(1))
                {
                    *v = Some(Datum::from_i64(n));
                    return Ok(());
                }
                match (f, call) {
                    (Some(f), _) if !nulls => {
                        // No Vec per row for the usual zero/one-argument case.
                        let s = v.take().unwrap();
                        *v = Some(match a {
                            [] => f.call(std::slice::from_ref(&s))?,
                            [x] => f.call(&[s, x.clone().unwrap()])?,
                            _ => {
                                let mut vals = Vec::with_capacity(a.len() + 1);
                                vals.push(s);
                                vals.extend(a.iter().map(|x| x.clone().unwrap()));
                                f.call(&vals)?
                            }
                        });
                    }
                    (_, Some(c)) => {
                        let mut row = Vec::with_capacity(a.len() + 1);
                        row.push(v.take());
                        row.extend_from_slice(a);
                        *v = c.call(cx, &row)?;
                        if v.is_none() && self.inv.is_some() {
                            return Err(error!(
                                sqlstate::NULL_VALUE_NOT_ALLOWED,
                                "moving-aggregate transition function must not return null"
                            ));
                        }
                    }
                    _ => unreachable!("a strict built-in has no NULL arguments"),
                }
            }
            (Trans::IntSum, State::Value { v, .. }) => {
                if let Some(x) = &a[0] {
                    let x = self.int_arg(x);
                    match v {
                        // (in place: no old value to drop)
                        Some(Datum::ByVal(s)) => *s = (*s as i64).wrapping_add(x) as u64,
                        _ => *v = Some(Datum::from_i64(x)),
                    }
                }
            }
            (Trans::IntAvg, State::IntAvg { count, sum }) => {
                if let Some(x) = &a[0] {
                    *count += 1;
                    *sum = sum.wrapping_add(self.int_arg(x));
                }
            }
            (Trans::Numeric { .. }, State::Numeric(s)) => {
                if let Some(x) = &a[0] {
                    if self.argtype == crate::exec::typeio::oid::NUMERIC {
                        s.accum(x.as_bytes());
                    } else {
                        s.accum_i64(self.int_arg(x));
                    }
                }
            }
            (Trans::Float, State::Float(t)) => {
                // float8_accum
                if let Some(x) = &a[0] {
                    let x = if self.argtype == typoid::FLOAT4 {
                        x.as_f32().into()
                    } else {
                        x.as_f64()
                    };
                    let [n0, sx0, mut sxx] = *t;
                    let n = n0 + 1.0;
                    let sx = sx0 + x;
                    if n0 > 0.0 {
                        let tmp = x * n - sx;
                        sxx += tmp * tmp / (n * n0);
                        if sx.is_infinite() || sxx.is_infinite() {
                            if !sx0.is_infinite() && !x.is_infinite() {
                                return Err(float_overflow());
                            }
                            sxx = f64::NAN;
                        }
                    } else if x.is_nan() || x.is_infinite() {
                        sxx = f64::NAN;
                    }
                    *t = [n, sx, sxx];
                }
            }
            (Trans::IntervalAgg, State::Interval(s)) => {
                if let Some(x) = &a[0] {
                    s.accum(&types::datetime::Interval::from_bytes(x.as_bytes()))?;
                }
            }
            (Trans::StringAgg, State::Str(s)) => {
                // string_agg_transfn: the delimiter, then the value
                if let Some(x) = &a[0] {
                    let d = a[1].as_ref().map_or(&[][..], |d| d.as_bytes());
                    let (buf, _) = s.get_or_insert_with(|| (Vec::new(), d.len()));
                    types::array::enlarge_string_info(buf.len(), d.len())?;
                    buf.extend_from_slice(d);
                    types::array::enlarge_string_info(buf.len(), x.as_bytes().len())?;
                    buf.extend_from_slice(x.as_bytes());
                }
            }
            (Trans::ArrayAgg { elem, arrays }, State::Arr(b)) => {
                b.add(elem, *arrays, a[0].clone())?
            }
            (Trans::RangeAgg { elem, .. }, State::Arr(b)) => {
                if a[0].is_some() {
                    b.add(elem, false, a[0].clone())?
                }
            }
            (Trans::Json { kind, types }, State::Json(s)) => {
                super::jsonfuncs::agg_advance(*kind, types, io, s, a)?
            }
            _ => unreachable!("state of another transition"),
        }
        Ok(())
    }

    /// An ordered-set aggregate's final function over the group's
    /// argument rows as its sort returns them (`next`; `n` of them), with
    /// its direct arguments `direct`. Rows are read once, forward, as
    /// orderedsetaggs.c reads its tuplesort.
    fn finish_ordered_set(
        &self,
        kind: OrderedSet,
        next: &mut dyn FnMut() -> Result<Option<Row>>,
        n: usize,
        direct: &[Option<Datum>],
        cx: &ExecCx,
    ) -> Result<Option<Datum>> {
        let out_of_range = |p: f64| {
            error!(
                sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                "percentile value %g is not between 0 and 1", p
            )
        };
        let bad = |p: f64| !(0.0..=1.0).contains(&p);
        match kind {
            OrderedSet::Rank
            | OrderedSet::DenseRank
            | OrderedSet::PercentRank
            | OrderedSet::CumeDist => {
                // hypothetical_rank_common: the hypothetical row sorts before
                // its peers (after them for cume_dist).
                let h: Row = direct[direct.len() - self.nargs..].to_vec();
                let (mut rank, mut dups) = (1i64, 0i64);
                let mut prev: Option<Row> = None;
                while let Some(r) = next()? {
                    let o = compare(Some(cx), &self.order, &r, &h)?;
                    if o == Ordering::Less || (o == Ordering::Equal && kind == OrderedSet::CumeDist)
                    {
                        rank += 1;
                        if kind == OrderedSet::DenseRank {
                            // minus the duplicates among the rows before
                            if let Some(p) = &prev
                                && compare(Some(cx), &self.order, p, &r)? == Ordering::Equal
                            {
                                dups += 1;
                            }
                            prev = Some(r);
                        }
                    }
                }
                let n = n as i64;
                Ok(Some(match kind {
                    OrderedSet::Rank => Datum::from_i64(rank),
                    OrderedSet::PercentRank => Datum::from_f64(if n == 0 {
                        0.0
                    } else {
                        (rank - 1) as f64 / n as f64
                    }),
                    OrderedSet::CumeDist => Datum::from_f64(rank as f64 / (n + 1) as f64),
                    _ => Datum::from_i64(rank - dups),
                }))
            }
            OrderedSet::Mode => {
                // (NULL inputs were left out by ordered_set_transition)
                let one = |v: &Datum| -> Row { vec![Some(v.clone())] };
                let (mut mode, mut mode_freq) = (None, 0);
                let (mut last, mut freq): (Option<Datum>, usize) = (None, 0);
                while let Some(r) = next()? {
                    let Some(v) = r.into_iter().next().flatten() else {
                        continue;
                    };
                    match &last {
                        Some(l)
                            if compare(Some(cx), &self.order, &one(&v), &one(l))?
                                == Ordering::Equal =>
                        {
                            freq += 1
                        }
                        _ => {
                            last = Some(v);
                            freq = 1;
                        }
                    }
                    if freq > mode_freq {
                        mode.clone_from(&last);
                        mode_freq = freq;
                    }
                }
                Ok(mode)
            }
            _ => {
                // the values at the row numbers wanted, read in one pass
                // (tuplesort_skiptuples)
                let mut pick = |want: &[usize]| -> Result<std::collections::HashMap<usize, Datum>> {
                    let mut got = std::collections::HashMap::new();
                    let last = want.iter().copied().max().unwrap_or(0);
                    let mut i = 0;
                    while i <= last {
                        let Some(r) = next()? else { break };
                        let Some(v) = r.into_iter().next().flatten() else {
                            continue;
                        };
                        if want.contains(&i) {
                            got.insert(i, v);
                        }
                        i += 1;
                    }
                    Ok(got)
                };
                let lerp = |lo: Datum, hi: Datum, p: f64, interval: bool| -> Result<Datum> {
                    if !interval {
                        let (l, h) = (lo.as_f64(), hi.as_f64());
                        return Ok(Datum::from_f64(l + p * (h - l)));
                    }
                    use types::datetime::Interval;
                    use types::datetime::timestamp::{interval_mi, interval_mul, interval_pl};
                    let (l, h) = (
                        Interval::from_bytes(lo.as_bytes()),
                        Interval::from_bytes(hi.as_bytes()),
                    );
                    Ok(interval_pl(interval_mul(interval_mi(h, l)?, p)?, l)?.datum())
                };
                /// A percentile's row, or the two rows it lies between.
                enum Want {
                    Null,
                    One(usize),
                    Lerp(usize, usize, f64),
                }
                let want = |p: f64| match kind {
                    OrderedSet::PercentileCont { .. } => {
                        let x = p * (n - 1) as f64;
                        let (first, second) = (x.floor() as usize, x.ceil() as usize);
                        if second > first {
                            Want::Lerp(first, second, x - x.floor())
                        } else {
                            Want::One(first)
                        }
                    }
                    _ => Want::One(((p * n as f64).ceil() as usize).max(1) - 1),
                };
                let interval = matches!(kind, OrderedSet::PercentileCont { interval: true, .. });
                let value = |w: &Want, got: &std::collections::HashMap<usize, Datum>| match *w {
                    Want::Null => Ok(None),
                    Want::One(i) => Ok(got.get(&i).cloned()),
                    Want::Lerp(a, b, f) => match (got.get(&a), got.get(&b)) {
                        (Some(x), Some(y)) => lerp(x.clone(), y.clone(), f, interval).map(Some),
                        _ => Ok(None),
                    },
                };
                let rows = |w: &Want| match *w {
                    Want::Null => vec![],
                    Want::One(i) => vec![i],
                    Want::Lerp(a, b, _) => vec![a, b],
                };
                match kind {
                    OrderedSet::PercentileDisc { multi: false }
                    | OrderedSet::PercentileCont { multi: false, .. } => {
                        let Some(p) = &direct[0] else {
                            return Ok(None);
                        };
                        let p = p.as_f64();
                        if bad(p) {
                            return Err(out_of_range(p));
                        }
                        if n == 0 {
                            return Ok(None);
                        }
                        let w = want(p);
                        let got = pick(&rows(&w))?;
                        value(&w, &got)
                    }
                    OrderedSet::PercentileDisc { multi: true }
                    | OrderedSet::PercentileCont { multi: true, .. } => {
                        if n == 0 {
                            return Ok(None);
                        }
                        let Some(param) = &direct[0] else {
                            return Ok(None);
                        };
                        let f8 = types::array::Elem {
                            typ: typoid::FLOAT8,
                            len: 8,
                            byval: true,
                            align: b'd',
                            delim: b',',
                        };
                        let pa = Array::decode(param.as_bytes(), &f8)?;
                        let elem = self.elem.as_ref().unwrap();
                        let mut wants = Vec::with_capacity(pa.items.len());
                        for p in &pa.items {
                            let Some(p) = p else {
                                wants.push(Want::Null);
                                continue;
                            };
                            let p = p.as_f64();
                            if bad(p) {
                                return Err(out_of_range(p));
                            }
                            wants.push(want(p));
                        }
                        if wants.is_empty() {
                            return Ok(Some(Array::empty(elem.typ).build(elem)?));
                        }
                        let all: Vec<usize> = wants.iter().flat_map(rows).collect();
                        let got = pick(&all)?;
                        let items =
                            (wants.iter().map(|w| value(w, &got))).collect::<Result<_>>()?;
                        Ok(Some(
                            Array {
                                elemtype: elem.typ,
                                dims: pa.dims,
                                lbounds: pa.lbounds,
                                items,
                            }
                            .build(elem)?,
                        ))
                    }
                    _ => unreachable!(),
                }
            }
        }
    }

    /// The combine function of a state other than a plain value (those
    /// run through [`Trans::Generic`] / [`Trans::IntSum`]), over partial
    /// state `p` from [`serialize`](Self::serialize).
    fn combine(&self, st: &mut State, p: &Option<Datum>) -> Result<()> {
        let Some(p) = p else {
            return Ok(());
        };
        let b = p.as_bytes();
        let i64_at = |i: usize| i64::from_le_bytes(b[8 * i..8 * i + 8].try_into().unwrap());
        match st {
            State::IntAvg { count, sum } => {
                // int4_avg_combine
                *count += i64_at(0);
                *sum = sum.wrapping_add(i64_at(1));
            }
            State::Numeric(s) => s.combine(&NumericAggState::deserialize(b)),
            State::Float(t) => {
                // float8_combine
                let [n1, sx1, sxx1] = *t;
                let [n2, sx2, sxx2] = [0, 1, 2].map(|i| f64::from_bits(i64_at(i) as u64));
                if n1 == 0.0 {
                    *t = [n2, sx2, sxx2];
                } else if n2 != 0.0 {
                    let n = n1 + n2;
                    let sx = sx1 + sx2;
                    if sx.is_infinite() && !sx1.is_infinite() && !sx2.is_infinite() {
                        return Err(float_overflow());
                    }
                    let tmp = sx1 / n1 - sx2 / n2;
                    let sxx = sxx1 + sxx2 + n1 * n2 * tmp * tmp / n;
                    if sxx.is_infinite() && !sxx1.is_infinite() && !sxx2.is_infinite() {
                        return Err(float_overflow());
                    }
                    *t = [n, sx, sxx];
                }
            }
            State::Interval(s) => s.combine(
                &types::datetime::timestamp::IntervalAggState::deserialize(b)?,
            )?,
            State::Str(s) => {
                // string_agg_combine: the cursor is the first state's
                let cur = u32::from_le_bytes(b[..4].try_into().unwrap()) as usize;
                match s {
                    None => *s = Some((b[4..].to_vec(), cur)),
                    Some((buf, _)) => {
                        types::array::enlarge_string_info(buf.len(), b.len() - 4)?;
                        buf.extend_from_slice(&b[4..])
                    }
                }
            }
            State::Arr(st) => {
                // array_agg_combine / array_agg_array_combine
                let Trans::ArrayAgg { elem, arrays } = &self.trans else {
                    return Err(no_partial());
                };
                let arr = Array::decode(b, elem)?;
                let o = ArrayBuild {
                    n: arr.dims[0],
                    dims: arr.dims[1..].to_vec(),
                    lbs: arr.lbounds[1..].to_vec(),
                    items: Some(arr.items),
                };
                match &mut st.items {
                    None => **st = o,
                    Some(items) => {
                        if *arrays && (st.dims != o.dims || st.lbs != o.lbs) {
                            return Err(error!(
                                sqlstate::ARRAY_SUBSCRIPT_ERROR,
                                "cannot accumulate arrays of different dimensionality"
                            ));
                        }
                        items.extend(o.items.unwrap());
                        st.n += o.n;
                    }
                }
            }
            _ => return Err(no_partial()),
        }
        Ok(())
    }

    /// A Partial Agg's output: the group's transition state as a datum
    /// (`serialfn`), for [`combine`](Self::combine).
    fn serialize(&self, st: State) -> Result<Option<Datum>> {
        let bytes = |b: Vec<u8>| Some(Datum::from_bytes(b));
        let le = |v: &[i64]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        Ok(match st {
            State::Value { v, .. } => v,
            State::IntAvg { count, sum } => bytes(le(&[count, sum])),
            State::Numeric(s) => bytes(s.serialize()?),
            State::Float(t) => bytes(le(&t.map(|f| f.to_bits() as i64))),
            State::Interval(s) => bytes(s.serialize()),
            State::Str(s) => s.map(|(b, cur)| {
                let mut out = (cur as u32).to_le_bytes().to_vec();
                out.extend(b);
                Datum::from_bytes(out)
            }),
            State::Arr(b) => match (&self.trans, b.items.is_some()) {
                (_, false) => None,
                (Trans::ArrayAgg { elem, .. }, true) => b.finish(elem)?,
                _ => return Err(no_partial()),
            },
            State::Json(_) => return Err(no_partial()),
        })
    }

    /// `finalize_aggregate`.
    pub(super) fn finish(&self, cx: &ExecCx, st: State) -> Result<Option<Datum>> {
        if self.split == AggSplit::Initial {
            return self.serialize(st);
        }
        let bytes = |r: Option<Vec<u8>>| r.map(Datum::from_bytes);
        Ok(match (&self.fin, st) {
            (Final::None, State::Value { v, .. }) => v,
            (
                Final::Generic {
                    f,
                    call,
                    strict,
                    nextra,
                },
                State::Value { v, .. },
            ) => match (f, call, v) {
                // a strict final function of NULL arguments
                (_, _, None) if *strict => None,
                _ if *strict && *nextra > 0 => None,
                (Some(f), _, Some(v)) => Some(f(&[v])?),
                (_, Some(c), v) => {
                    let mut row = vec![v];
                    row.resize(nextra + 1, None);
                    c.call(cx, &row)?
                }
                _ => unreachable!("a strict built-in has no NULL arguments"),
            },
            (Final::NumSum, State::Numeric(s)) => bytes(s.sum()?),
            (Final::NumAvg, State::Numeric(s)) => bytes(s.avg()?),
            (Final::NumVar { samp, sqrt }, State::Numeric(s)) => bytes(if *sqrt {
                s.stddev(*samp)?
            } else {
                s.variance(*samp)?
            }),
            (Final::Int8Avg, State::IntAvg { count, sum }) => bytes(types::int8_avg(count, sum)?),
            (Final::FloatAvg, State::Float([n, sx, _])) => {
                (n != 0.0).then(|| Datum::from_f64(sx / n))
            }
            (Final::FloatVar { samp, sqrt }, State::Float([n, _, sxx])) => {
                let d = if *samp { n - 1.0 } else { n };
                (d > 0.0).then(|| {
                    let v = sxx / d;
                    Datum::from_f64(if *sqrt { v.sqrt() } else { v })
                })
            }
            (Final::IntervalAvg, State::Interval(s)) => s.avg()?.map(|i| i.datum()),
            (Final::IntervalSum, State::Interval(s)) => s.sum()?.map(|i| i.datum()),
            (Final::StringAgg, State::Str(s)) => bytes(s.map(|(b, cur)| b[cur..].to_vec())),
            (Final::ArrayAgg, State::Arr(b)) => {
                let Trans::ArrayAgg { elem, .. } = &self.trans else {
                    unreachable!()
                };
                b.finish(elem)?
            }
            (Final::RangeAgg, State::Arr(b)) => {
                let Trans::RangeAgg {
                    typ, from_multi, ..
                } = &self.trans
                else {
                    unreachable!()
                };
                let items: Vec<Datum> = b.into_items().into_iter().flatten().collect();
                super::rangefuncs::range_agg(cx.io.cat, *typ, *from_multi, &items)?
            }
            (Final::Json, State::Json(s)) => super::jsonfuncs::agg_finish(*s)?,
            _ => unreachable!("final function of another transition"),
        })
    }
}

/// Subexpressions of `e` equal to group key `keys[i]` become a reference
/// to that input column (`(AGG_VARNO, i + 1)` in the Agg's input layout).
pub(super) fn group_refs(e: &mut crate::nodes::Expr, keys: &[crate::nodes::Expr]) {
    use crate::nodes::Expr;
    if let Some(i) = keys.iter().position(|k| k == e) {
        *e = crate::analyze::var(
            crate::nodes::AGG_VARNO,
            i as i16 + 1,
            e.typ(),
            e.typmod(),
            e.collation(),
        );
        return;
    }
    if matches!(e, Expr::Aggref(_) | Expr::SubLink(_) | Expr::SubPlan(_)) {
        return;
    }
    for c in e.children_mut() {
        group_refs(c, keys);
    }
}

fn not_implemented(cat: &CatalogSnapshot, f: Oid) -> errors::PgError {
    let name = cat.proc(f).map_or("?", |p| p.proname.as_str());
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "function %s is not implemented yet", name
    )
}

/// prepagg.c `find_compatible_agg` + `find_compatible_trans`: per
/// aggregate, an earlier one with the same inputs and the same transition
/// function, state type, combine function and initial value, whose
/// transition state it reuses (its final function only reads the state).
pub(super) fn shared_trans(cat: &CatalogSnapshot, aggs: &[Aggref]) -> Vec<Option<usize>> {
    let same_input = |a: &Aggref, b: &Aggref| {
        a.inputcollid == b.inputcollid
            && a.aggstar == b.aggstar
            && a.aggkind == b.aggkind
            && a.args == b.args
            && a.aggorder == b.aggorder
            && a.aggdistinct == b.aggdistinct
            && a.aggfilter == b.aggfilter
    };
    let volatile = |a: &Aggref| {
        let mut v = false;
        for t in &a.args {
            v |= crate::tablecmds::is_volatile(cat, &t.expr);
        }
        v || a
            .aggfilter
            .as_ref()
            .is_some_and(|f| crate::tablecmds::is_volatile(cat, f))
    };
    let mut out = vec![None; aggs.len()];
    for (i, a) in aggs.iter().enumerate() {
        let Some(ag) = cat.aggregate(a.aggfnoid) else {
            continue;
        };
        if a.aggkind != b'n' || ag.aggfinalmodify == b'w' || volatile(a) {
            continue;
        }
        // ponytail: initial values compared as text, not as datums
        out[i] = (0..i).find(|&j| {
            out[j].is_none()
                && same_input(a, &aggs[j])
                && cat.aggregate(aggs[j].aggfnoid).is_some_and(|o| {
                    o.aggtransfn == ag.aggtransfn
                        && o.aggtranstype == ag.aggtranstype
                        && o.aggcombinefn == ag.aggcombinefn
                        && o.aggserialfn == ag.aggserialfn
                        && o.agginitval == ag.agginitval
                        && o.aggfinalmodify != b'w'
                })
        });
    }
    out
}

/// An aggregate state with no combine function (the planner only splits
/// aggregates that have one).
fn no_partial() -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "aggregate state cannot be combined"
    )
}

/// One group's aggregate states.
#[derive(Default)]
struct Group {
    state: Option<State>,
    /// The rest, made when first needed (a group of hashed aggregation
    /// stays small).
    more: Option<Box<GroupMore>>,
}

#[derive(Default)]
struct GroupMore {
    /// The last argument row (presorted DISTINCT).
    rows: Vec<Row>,
    /// The argument rows, when the aggregate sorts or de-duplicates its
    /// input (`sortstates`: a tuplesort bounded by `work_mem`), and how
    /// many.
    sort: Option<Tuplesort>,
    n: usize,
    /// Its transition state's chunks in hashed aggregation's memory.
    mem: TransMem,
}

impl Group {
    fn more(&mut self) -> &mut GroupMore {
        self.more.get_or_insert_default()
    }
}

type SortKeys = Vec<(SortKey, Support)>;

/// A hashed set's groups, by number: first rows, a lone int4 key's value
/// (compared without reading the row), the aggregates' states one group
/// after another (no allocation per group; a group's states and key are
/// found from its number, not through its row).
#[derive(Default)]
struct Groups {
    first: Vec<Row>,
    int4: Vec<u64>,
    states: Vec<Group>,
}

/// Hashed aggregation's state across its passes: the tables (a pass
/// resets them, keeping the size they grew to: ResetTupleHashTable), the
/// memory limits, the spilled batches still to read.
// matches src/backend/executor/nodeAgg.c lookup_hash_entries,
// hash_agg_check_limits, hash_agg_enter_spill_mode,
// hashagg_spill_tuple, hashagg_finish_initial_spills,
// hashagg_spill_finish, agg_refill_hash_table, hash_agg_update_metrics
struct HashRun {
    hash_mem: f64,
    spill: Option<Spill>,
    entrysize: f64,
    mem_limit: f64,
    ngroups_limit: f64,
    tables: Vec<SimpleHash>,
    meta: Meta,
    batches: Vec<Batch>,
    /// The batch the pass reads (none: the input).
    source: Option<Batch>,
    /// hash_tapeset
    lset: LogSet,
    started: bool,
}

/// One pass's groups, by set, and the order they come out in
/// (`agg_retrieve_hash_table_in_memory`: set by set, each table in
/// stock's order).
struct HashPass {
    groups: Vec<Groups>,
    order: Vec<(usize, Vec<usize>)>,
    at: (usize, usize),
}

impl HashPass {
    fn next(&mut self) -> Option<(usize, usize)> {
        while let Some((set, gs)) = self.order.get(self.at.0) {
            if let Some(&g) = gs.get(self.at.1) {
                self.at.1 += 1;
                return Some((*set, g));
            }
            self.at = (self.at.0 + 1, 0);
        }
        None
    }
}

/// A hashed Agg node's output in progress.
pub(super) struct HashOut {
    run: HashRun,
    st: HashStats,
    pass: Option<HashPass>,
}

impl HashRun {
    fn new(cx: &ExecCx, hp: &HashPlan, st: &mut HashStats) -> Result<HashRun> {
        let cp =
            (cx.io.env.as_ref()).map_or_else(Params::default, |e| Params::from_guc(&e.guc.guc()));
        let hash_mem = cp.hash_mem();
        let spill = Spill::new(cx)?;
        st.batches = st.batches.max(1);
        // ExecInitAgg: the limits for all the sets' planned groups
        // together, from the planner's entry size
        let entrysize = hp.entry as f64;
        let total: f64 = hp.sets.iter().map(|h| h.groups).sum();
        let (mem_limit, ngroups_limit) = if hp.entry > 0 {
            set_limits(hash_mem, entrysize, total, 0)
        } else {
            let m = if hp.planned > 0 {
                limit_for(hash_mem, hp.planned as usize)
            } else {
                hash_mem
            };
            (m, f64::INFINITY)
        };
        // build_hash_tables: each set's table sized for its planned groups
        // in its share of the memory (hash_choose_num_buckets)
        let guess = if entrysize > 0.0 {
            entrysize
        } else {
            (TUPLE_HASH_ENTRY + 48) as f64
        };
        let cap = (mem_limit / hp.sets.len() as f64 / guess / 2.0).max(1.0) as u32;
        let tables: Vec<SimpleHash> = (hp.sets.iter())
            .map(|h| SimpleHash::new(h.nbuckets.min(cap)))
            .collect();
        let meta = Meta::new(&tables, &hp.sets);
        let lset_space = spill.as_ref().map(|s| s.space());
        Ok(HashRun {
            hash_mem,
            spill,
            entrysize,
            mem_limit,
            ngroups_limit,
            tables,
            meta,
            batches: Vec::new(),
            source: None,
            lset: LogSet::preallocating(lset_space),
            started: false,
        })
    }

    /// The next pass: the first over `input`'s rows (the sets' tables
    /// filled together, one memory limit for all, rows of groups not in
    /// them spilled per set), then one per spilled batch, newest first,
    /// each of one set. `None`: no batch left.
    fn pass<'a>(
        &mut self,
        node: &AggNode,
        cx: &ExecCx<'a>,
        hp: &HashPlan,
        input: &mut dyn FnMut(Option<Row>) -> Result<Option<Row>>,
        st: &mut HashStats,
    ) -> Result<Option<HashPass>> {
        if self.started {
            let Some(b) = self.batches.pop() else {
                return Ok(None);
            };
            (self.mem_limit, self.ngroups_limit) =
                set_limits(self.hash_mem, self.entrysize, b.input_card, b.used_bits);
            inject(cx, "hash-aggregate-process-batch")?;
            self.source = Some(b);
        }
        self.started = true;
        let hash_mem = self.hash_mem;
        // the tables this pass fills: every set's, or the batch's set's
        let active: Vec<usize> = match &self.source {
            None => (0..hp.sets.len()).collect(),
            Some(b) => vec![b.set],
        };
        self.tables.iter_mut().for_each(SimpleHash::reset);
        // each set's groups by number
        let mut groups: Vec<Groups> = hp.sets.iter().map(|_| Groups::default()).collect();
        let naggs = node.aggs.len();
        // hash_tuplescxt
        let block = work_block_size(spill::work_mem(cx));
        let mut bump = Bump::new(block);
        // hashcontext's per-tuple memory: by-reference transition
        // states (ReScanExprContext each pass)
        let mut aset = Aset::new(block);
        let mut ngroups = 0;
        let mut spill_mode = false;
        let mut outs: Vec<Option<HashSpill>> = hp.sets.iter().map(|_| None).collect();
        let (used_bits, card) =
            (self.source.as_ref()).map_or((0, 0.0), |b| (b.used_bits, b.input_card));
        let mut prev = None;
        loop {
            cx.check_cancel()?;
            let (stored, r) = match &mut self.source {
                None => match input(prev.take())? {
                    Some(r) => (None, r),
                    None => break,
                },
                Some(b) => match spill::read_row::<4>(&mut b.file)? {
                    Some((h, r)) => {
                        b.lt.read(&mut self.lset, 4 + node.spill_len(&r));
                        (Some(u32::from_le_bytes(h)), r)
                    }
                    None => {
                        // the read that finds the end
                        b.lt.read(&mut self.lset, 4);
                        break;
                    }
                },
            };
            for &set in &active {
                let keys = &hp.sets[set].keys;
                let h = match stored {
                    Some(h) => h,
                    None => keys.hash(&r)?,
                };
                let gs = &mut groups[set];
                let int4 = keys.int4_key(&r);
                let eq = |gs: &Groups, g: usize| match int4 {
                    Some(k) => Ok(gs.int4[g] == k),
                    None => keys.equal(&gs.first[g], &r),
                };
                let table = &mut self.tables[set];
                let g = if spill_mode {
                    table.lookup(h, |g| eq(gs, g))?
                } else {
                    let size = table.buckets();
                    let (g, found) = table.insert(h, gs.first.len(), |g| eq(gs, g))?;
                    if table.buckets() != size {
                        self.meta.grow(set, table.buckets());
                    }
                    if !found {
                        bump.alloc(node.entry_bytes(keys, &r));
                        ngroups += 1;
                        // hash_agg_check_limits
                        let meta = self.meta.allocated();
                        let forced = ngroups >= 1000 && attached(cx, "hash-aggregate-spill-1000");
                        if forced {
                            inject(cx, "hash-aggregate-spill-1000")?;
                        }
                        spill_mode = self.spill.is_some()
                            && (forced
                                || meta + bump.allocated + aset.allocated as f64 > self.mem_limit
                                || ngroups as f64 > self.ngroups_limit);
                        if spill_mode {
                            inject(cx, "hash-aggregate-enter-spill-mode")?;
                        }
                        // initialize_aggregate: initial values copied in
                        for a in &node.aggs {
                            let mut g = Group {
                                state: Some(a.new_state()),
                                ..Default::default()
                            };
                            a.track_init(&mut aset, &mut g);
                            gs.states.push(g);
                        }
                        gs.first.push(r.clone());
                        gs.int4.push(int4.unwrap_or(0));
                    }
                    Some(g)
                };
                match g {
                    Some(g) => {
                        let states = &mut groups[set].states[g * naggs..(g + 1) * naggs];
                        node.advance(states, &r, cx, Some(&mut aset))?
                    }
                    None => {
                        let out = match &mut outs[set] {
                            Some(o) => o,
                            None => {
                                let (mut np, mut bits) = match &self.source {
                                    None => choose_num_partitions(
                                        hash_mem,
                                        hp.sets[set].groups,
                                        self.entrysize,
                                        0,
                                    ),
                                    Some(_) => choose_num_partitions(
                                        hash_mem,
                                        card,
                                        self.entrysize,
                                        used_bits,
                                    ),
                                };
                                if attached(cx, "hash-aggregate-single-partition") {
                                    (np, bits) = (1, 0);
                                    inject(cx, "hash-aggregate-single-partition")?;
                                }
                                let sp = self.spill.as_ref().unwrap();
                                outs[set].insert(HashSpill::new(sp, np, bits, used_bits)?)
                            }
                        };
                        out.put(&mut self.lset, h, &r, node.spill_len(&r))?;
                    }
                }
            }
            if stored.is_none() {
                prev = Some(r);
            }
        }
        // hash_agg_update_metrics
        let npart: usize = outs.iter().flatten().map(|o| o.parts.len()).sum();
        let meta = self.meta.allocated();
        let buffers = BUF * (npart + self.source.is_some() as usize) as f64;
        st.mem_peak = st
            .mem_peak
            .max((meta + bump.allocated + aset.allocated as f64 + buffers) as u64);
        let disk = self.lset.blocks();
        st.disk_kb = st.disk_kb.max(disk * (BLCKSZ as u64 / 1024));
        if ngroups > 0 {
            self.entrysize = TUPLE_HASH_ENTRY as f64 + aset.allocated as f64 / ngroups as f64;
        }
        // the batch read is done (LogicalTapeClose)
        drop(self.source.take());
        for (set, o) in outs.into_iter().enumerate() {
            if let Some(o) = o {
                st.batches += o.finish(&mut self.lset, &mut self.batches, set)?;
            }
        }
        let order = (active.iter())
            .map(|&set| (set, self.tables[set].order()))
            .collect();
        Ok(Some(HashPass {
            groups,
            order,
            at: (0, 0),
        }))
    }
}

/// One hashed grouping set (`AggStatePerHash`): its keys, initial table
/// size, the planner's group estimate and its key columns.
pub(super) struct Hashed {
    pub(super) keys: Keys,
    pub(super) nbuckets: u32,
    pub(super) groups: f64,
    pub(super) cols: Vec<usize>,
}

/// Hashed aggregation's sets (one without grouping sets), its planned
/// partitions and the planner's `hash_agg_entry_size` (0: unknown).
pub(super) struct HashPlan {
    pub(super) sets: Vec<Hashed>,
    pub(super) planned: i32,
    pub(super) entry: usize,
}

/// Grouping sets at run time (nodeAgg.c phases): the sorted rollups in
/// order (each after the first sorts the input again), then the hashed
/// sets (filled from the input while the first phase reads it).
pub struct SetsRun {
    /// Per sorted rollup: its keys and each set's number of leading keys.
    sorted: Vec<(SortKeys, Vec<usize>)>,
    /// The hashed sets, filled together.
    hashed: HashPlan,
    /// The number of group key columns (the first input columns).
    ngroup: usize,
}

impl SetsRun {
    pub(super) fn new(cat: &CatalogSnapshot, s: &AggSets, ngroup: usize) -> Result<SetsRun> {
        let f = |p, c: Option<Oid>| super::expr::collated_support(cat, p, c.unwrap_or(0));
        let mut run = SetsRun {
            sorted: Vec::new(),
            hashed: HashPlan {
                sets: Vec::new(),
                planned: 0,
                entry: 0,
            },
            ngroup,
        };
        for r in &s.rollups {
            match &r.hashed {
                Some(h) => {
                    run.hashed.planned = h.partitions;
                    run.hashed.entry = h.entry;
                    run.hashed.sets.push(Hashed {
                        keys: Keys::new(
                            (r.keys.iter().zip(&h.procs))
                                .map(|(k, &(hf, eq))| {
                                    Ok((k.col, f(hf, k.collation)?, f(eq, k.collation)?))
                                })
                                .collect::<Result<_>>()?,
                        ),
                        nbuckets: h.nbuckets,
                        groups: h.groups,
                        cols: r.keys.iter().map(|k| k.col).collect(),
                    })
                }
                None => run.sorted.push((
                    (r.keys.iter())
                        .map(|k| super::sort_fn(cat, k))
                        .collect::<Result<_>>()?,
                    r.lens.clone(),
                )),
            }
        }
        Ok(run)
    }
}

/// The `Agg` node's run-time state.
pub struct AggNode {
    pub(super) child: Node,
    /// A plain aggregate reading its input columns in its child's rows
    /// (no Result between): where they are.
    pub(super) proj: Option<Vec<usize>>,
    /// Group keys (the first input columns); empty for plain or hashed
    /// aggregation.
    pub(super) group: Vec<(SortKey, Support)>,
    /// Hashed aggregation: the keys, the initial table size and the
    /// planned partitions.
    pub(super) hash: Option<HashPlan>,
    /// GROUPING() calls: their arguments' group key columns.
    pub(super) grouping: Vec<Vec<usize>>,
    pub(super) sets: Option<SetsRun>,
    /// Hashed aggregation's (and grouping sets') result rows, and the
    /// next one to return.
    pub(super) out: Option<(Tuplestore, usize)>,
    /// Hashed aggregation's output in progress (not grouping sets).
    pub(super) hashed: Option<Box<HashOut>>,
    pub(super) aggs: Vec<AggRun>,
    /// Per aggregate: the earlier one whose transition state it shares.
    pub(super) share: Vec<Option<usize>>,
    /// Input row width.
    pub(super) width: usize,
    /// The first row of the next group, already read.
    pub(super) pending: Option<Row>,
    pub(super) done: bool,
    /// `AGG_SORTED` with no keys: no row for no input.
    pub(super) grouped: bool,
    /// The input rows' columns (for their stored sizes).
    pub(super) tys: super::sort::RowTy,
    /// The shape of stock's spilled tuples, when it differs from ours.
    pub(super) spill: Option<SpillShape>,
}

/// Stock's spilled tuple of an input row from a base relation scan with a
/// physical target list (createplan.c use_physical_tlist: every column of
/// the relation): `natts` columns, the ones the aggregation reads (our
/// row's, with their types) in attnum order, the rest NULL
/// (nodeAgg.c hashagg_spill_tuple, `!all_cols_needed`).
pub(super) struct SpillShape {
    natts: usize,
    cols: Vec<(usize, Option<ColTy>)>,
}

/// [`SpillShape`] of an Agg over `child`, if stock's child returns a
/// physical target list. ponytail: a plain base relation scan only (no
/// dropped, missing or virtual columns, no system columns); other
/// children's rows are taken to be stock's exact target list.
pub(super) fn spill_shape(cat: &CatalogSnapshot, child: &crate::nodes::Plan) -> Option<SpillShape> {
    use crate::nodes::{Expr, Plan};
    // a projection of plain columns is the scan's own target list
    let (scan, proj) = match child {
        Plan::Result {
            tlist,
            qual,
            child: Some(c),
        } if qual.is_empty() => (&**c, Some(tlist)),
        _ => (child, None),
    };
    let (relid, cols) = match scan {
        Plan::SeqScan {
            relid,
            cols,
            qual_only,
            fdw: None,
            ..
        } => (*relid, &cols[..cols.len() - qual_only]),
        Plan::IndexScan {
            relid,
            cols,
            index_only: false,
            ..
        }
        | Plan::BitmapHeapScan { relid, cols, .. }
        | Plan::TidScan { relid, cols, .. } => (*relid, &cols[..]),
        _ => return None,
    };
    let cols: Vec<i16> = match proj {
        None => cols.to_vec(),
        Some(tl) => (tl.iter())
            .map(|e| match e {
                Expr::Var(v) if v.varlevelsup == 0 => Some(v.varattno),
                _ => None,
            })
            .collect::<Option<_>>()?,
    };
    let rel = cat.columns(relid);
    if cols.iter().any(|&a| a <= 0)
        || rel
            .iter()
            .any(|a| a.attisdropped || a.atthasmissing || a.attgenerated == b'v')
    {
        return None;
    }
    let mut order: Vec<(i16, usize)> = cols.iter().enumerate().map(|(i, &a)| (a, i)).collect();
    order.sort_unstable();
    order.dedup_by_key(|c| c.0);
    let cols = (order.into_iter())
        .map(|(a, i)| {
            let ty = rel
                .get(a as usize - 1)
                .map(|a| ColTy::of(a.attlen, a.attalign));
            (i, ty)
        })
        .collect();
    Some(SpillShape {
        natts: rel.len(),
        cols,
    })
}

impl<'a> AggNode {
    fn new_groups(&self) -> Vec<Group> {
        self.aggs
            .iter()
            .map(|a| Group {
                state: Some(a.new_state()),
                ..Default::default()
            })
            .collect()
    }

    /// `advance_aggregates` for input row `r`.
    fn advance(
        &self,
        groups: &mut [Group],
        r: &Row,
        cx: &ExecCx<'a>,
        mut mem: Option<&mut Aset>,
    ) -> Result<()> {
        for ((a, g), share) in self.aggs.iter().zip(groups).zip(&self.share) {
            if share.is_some() {
                continue;
            }
            if let Some(f) = &a.filter
                && !f.eval(r, cx, None)?.is_some_and(|v| v.as_bool())
            {
                continue;
            }
            if a.order.is_empty() && a.args.len() <= 1 {
                // No argument or a column as is (read in the row, no copy
                // to drop), when no memory is counted for the state.
                let col = match a.args.first() {
                    None => Some(&[][..]),
                    Some(ExprState::Slot(i)) => Some(&std::slice::from_ref(&r[*i])[..a.nargs]),
                    _ => None,
                };
                if let (Some(v), true) = (col, mem.is_none() || !a.tracks()) {
                    // count and sum(int2/int4) in line: AggRun::advance's
                    // frame is big
                    if let Some(State::Value {
                        v: Some(Datum::ByVal(s)),
                        ..
                    }) = &mut g.state
                    {
                        if a.count()
                            && v.iter().all(Option::is_some)
                            && let Some(n) = (*s as i64).checked_add(1)
                        {
                            *s = n as u64;
                            continue;
                        }
                        if a.int_sum()
                            && let [Some(x)] = v
                        {
                            *s = (*s as i64).wrapping_add(a.int_arg(x)) as u64;
                            continue;
                        }
                    }
                    a.advance(cx, g.state.as_mut().unwrap(), v)?;
                    continue;
                }
                // The common zero/one-argument cases: no Vec per row.
                let v = match a.args.first() {
                    Some(e) => [e.eval(r, cx, None)?],
                    None => [None],
                };
                let old = a.old_value(&mem, g);
                a.advance(cx, g.state.as_mut().unwrap(), &v[..a.nargs])?;
                if let Some(m) = mem.as_deref_mut() {
                    a.track(m, g, &v, old);
                }
                continue;
            }
            let vals: Row = a
                .args
                .iter()
                .map(|e| e.eval(r, cx, None))
                .collect::<Result<_>>()?;
            if a.order.is_empty() {
                let old = a.old_value(&mem, g);
                a.advance(cx, g.state.as_mut().unwrap(), &vals[..a.nargs])?;
                if let Some(m) = mem.as_deref_mut() {
                    a.track(m, g, &vals, old);
                }
            } else if a.presorted {
                // Presorted DISTINCT only skips repeats of the last input.
                if a.distinct {
                    if let Some(p) = g.more.as_ref().and_then(|m| m.rows.last())
                        && compare(Some(cx), &a.order, p, &vals)? == Ordering::Equal
                    {
                        continue;
                    }
                    a.advance(cx, g.state.as_mut().unwrap(), &vals[..a.nargs])?;
                    g.more().rows = vec![vals];
                } else {
                    a.advance(cx, g.state.as_mut().unwrap(), &vals[..a.nargs])?;
                }
            } else {
                let hypothetical = matches!(
                    a.ordered_set,
                    Some((
                        OrderedSet::Rank
                            | OrderedSet::DenseRank
                            | OrderedSet::PercentRank
                            | OrderedSet::CumeDist,
                        _
                    ))
                );
                // ordered_set_transition leaves NULL inputs out
                if a.ordered_set.is_some() && !hypothetical && vals[0].is_none() {
                    continue;
                }
                let g = g.more();
                let sort = match &mut g.sort {
                    Some(s) => s,
                    None => g.sort.insert(Tuplesort::with_mem(
                        &a.order,
                        spill::work_mem(cx) as i64,
                        Spill::new(cx)?,
                        vals.len() == 1 && !hypothetical,
                    )),
                };
                sort.put(Some(cx), vals)?;
                g.n += 1;
            }
        }
        Ok(())
    }

    /// `prepare_projection_slot` + `finalize_aggregates`: `out` (the
    /// group's first row, its group key columns not in grouping set `set`
    /// NULL), the aggregates' results, then the GROUPING() values.
    fn finish_set(
        &self,
        cx: &ExecCx<'a>,
        mut out: Row,
        groups: impl IntoIterator<Item = Group>,
        set: &[usize],
    ) -> Result<Row> {
        let ngroup = self.sets.as_ref().map_or(0, |s| s.ngroup);
        for (c, v) in out.iter_mut().enumerate().take(ngroup) {
            if !set.contains(&c) {
                *v = None;
            }
        }
        let mut out = self.finish(cx, out, groups)?;
        for g in &self.grouping {
            let v = g.iter().fold(0, |v, c| (v << 1) | !set.contains(c) as i32);
            out.push(Some(Datum::from_i32(v)));
        }
        Ok(out)
    }

    /// `finalize_aggregates` without grouping sets.
    fn finish_all(
        &self,
        cx: &ExecCx<'a>,
        out: Row,
        groups: impl IntoIterator<Item = Group>,
    ) -> Result<Row> {
        let mut out = self.finish(cx, out, groups)?;
        out.extend(self.grouping.iter().map(|_| Some(Datum::from_i32(0))));
        Ok(out)
    }

    /// `agg_retrieve_direct` over every phase, then the hashed sets
    /// (`agg_retrieve_hash_table`): all output rows in stock's order.
    fn run_sets(&mut self, cx: &ExecCx<'a>) -> Result<Tuplestore> {
        let mut rows = Tuplestore::new(cx)?;
        while let Some(r) = self.child.next(cx)? {
            cx.check_cancel()?;
            rows.put(r)?;
        }
        let s = self.sets.as_ref().unwrap();
        let mut out = Tuplestore::new(cx)?;
        let mut hashed_out = Tuplestore::new(cx)?;
        let mut st = HashStats::default();
        if !s.hashed.sets.is_empty() {
            let naggs = self.aggs.len();
            let mut run = HashRun::new(cx, &s.hashed, &mut st)?;
            let mut next = 0;
            let mut input = |_| {
                next += 1;
                rows.get(next - 1)
            };
            while let Some(mut p) = run.pass(self, cx, &s.hashed, &mut input, &mut st)? {
                while let Some((set, g)) = p.next() {
                    let gs = &mut p.groups[set];
                    let first = std::mem::take(&mut gs.first[g]);
                    let states = gs.states[g * naggs..(g + 1) * naggs].iter_mut();
                    let cols = &s.hashed.sets[set].cols;
                    hashed_out.put(self.finish_set(
                        cx,
                        first,
                        states.map(std::mem::take),
                        cols,
                    )?)?;
                }
            }
            st.report(cx);
        }
        for (phase, (keys, lens)) in s.sorted.iter().enumerate() {
            if phase > 0 {
                // the next phase's sort of this phase's input (spills too)
                let mut sort =
                    Tuplesort::with_mem(keys, spill::work_mem(cx) as i64, Spill::new(cx)?, false);
                for i in 0..rows.len() {
                    sort.put(Some(cx), rows.get(i)?.unwrap())?;
                }
                sort.perform(Some(cx))?;
                rows = Tuplestore::new(cx)?;
                while let Some(r) = sort.next(Some(cx))? {
                    rows.put(r)?;
                }
            }
            let cols =
                |i: usize| -> Vec<usize> { keys[..lens[i]].iter().map(|k| k.0.col).collect() };
            if rows.len() == 0 {
                for _ in lens.iter().filter(|&&l| l == 0) {
                    out.put(self.finish_set(
                        cx,
                        vec![None; self.width],
                        self.new_groups(),
                        &[],
                    )?)?;
                }
                continue;
            }
            let mut states: Vec<Vec<Group>> = lens.iter().map(|_| self.new_groups()).collect();
            let mut first = rows.get(0)?.unwrap();
            for n in 0..rows.len() {
                cx.check_cancel()?;
                let r = rows.get(n)?.unwrap();
                if n > 0
                    && lens[0] > 0
                    && compare(Some(cx), &keys[..lens[0]], &first, &r)? != Ordering::Equal
                {
                    // The sets whose group ends here, finest first.
                    for i in 0..lens.len() {
                        if i > 0
                            && (lens[i] == 0
                                || compare(Some(cx), &keys[..lens[i]], &first, &r)?
                                    == Ordering::Equal)
                        {
                            break;
                        }
                        let st = std::mem::replace(&mut states[i], self.new_groups());
                        out.put(self.finish_set(cx, first.clone(), st, &cols(i))?)?;
                    }
                    first = r.clone();
                }
                for st in &mut states {
                    self.advance(st, &r, cx, None)?;
                }
            }
            for (i, st) in states.into_iter().enumerate() {
                out.put(self.finish_set(cx, first.clone(), st, &cols(i))?)?;
            }
        }
        for i in 0..hashed_out.len() {
            out.put(hashed_out.get(i)?.unwrap())?;
        }
        Ok(out)
    }

    /// `finalize_aggregates`: `out` (the group's first row) and then the
    /// aggregates' results.
    fn finish(
        &self,
        cx: &ExecCx<'a>,
        mut out: Row,
        groups: impl IntoIterator<Item = Group>,
    ) -> Result<Row> {
        // the advanced states others share
        let shared = self.share.iter().any(Option::is_some);
        let mut kept: Vec<Option<State>> = match shared {
            true => vec![None; self.aggs.len()],
            false => Vec::new(),
        };
        out.reserve(self.aggs.len() + self.grouping.len());
        for (i, (a, g)) in self.aggs.iter().zip(groups).enumerate() {
            if let Some(j) = self.share[i] {
                let state = kept[j].clone().unwrap();
                out.push(a.finish(cx, state)?);
                continue;
            }
            if let Some((kind, direct)) = &a.ordered_set {
                let d: Row = direct
                    .iter()
                    .map(|e| e.eval(&out, cx, None))
                    .collect::<Result<_>>()?;
                let (sort, n) = g.more.map_or((None, 0), |m| (m.sort, m.n));
                let mut sort = sort.unwrap_or_else(|| Tuplesort::new(&a.order));
                sort.perform(Some(cx))?;
                let v = a.finish_ordered_set(*kind, &mut || sort.next(Some(cx)), n, &d, cx)?;
                out.push(v);
                continue;
            }
            let mut state = g.state.unwrap();
            if !a.order.is_empty() && !a.presorted {
                // process_ordered_aggregate_{single,multi}
                let sort = g.more.and_then(|m| m.sort);
                let mut sort = sort.unwrap_or_else(|| Tuplesort::new(&a.order));
                sort.perform(Some(cx))?;
                let mut prev: Option<Row> = None;
                while let Some(r) = sort.next(Some(cx))? {
                    if a.distinct
                        && let Some(p) = &prev
                        && compare(Some(cx), &a.order, p, &r)? == Ordering::Equal
                    {
                        continue;
                    }
                    a.advance(cx, &mut state, &r[..a.nargs])?;
                    prev = Some(r);
                }
            }
            if self.share.contains(&Some(i)) {
                kept[i] = Some(state.clone());
            }
            out.push(a.finish(cx, state)?);
        }
        Ok(out)
    }

    /// `t_len` of stock's spilled tuple of input row `r`.
    // matches src/backend/access/common/heaptuple.c heap_form_minimal_tuple
    fn spill_len(&self, r: &[Option<Datum>]) -> usize {
        let Some(sh) = &self.spill else {
            return mintuple_len_ty(r, &self.tys);
        };
        let nulls = sh.cols.len() < sh.natts || sh.cols.iter().any(|c| r[c.0].is_none());
        let hoff = maxalign(23 + if nulls { sh.natts.div_ceil(8) } else { 0 });
        hoff - 8
            + sh.cols.iter().fold(0, |off, &(i, ty)| match &r[i] {
                Some(d) => datum_end(off, d, ty),
                None => off,
            })
    }

    /// The bytes stock charges a new group of `row`: its group key tuple
    /// (a bump context's MAXALIGNed minimal tuple) and its per-group
    /// states (`AggStatePerGroupData`).
    fn entry_bytes(&self, keys: &Keys, row: &[Option<Datum>]) -> f64 {
        // mintuple_len_ty over the key columns, without building them
        let nulls = keys.0.iter().any(|k| row[k.0].is_none());
        let hoff = maxalign(23 + if nulls { keys.0.len().div_ceil(8) } else { 0 });
        let len = hoff - 8
            + keys.0.iter().fold(0, |off, k| match &row[k.0] {
                Some(d) => datum_end(off, d, self.tys.get(k.0).copied().flatten()),
                None => off,
            });
        let ntrans = self.share.iter().filter(|s| s.is_none()).count();
        (maxalign(len) + 16 * ntrans) as f64
    }

    /// `agg_retrieve_hash_table`: the next group of the pass in memory;
    /// when it's done, the next pass (the input's, `agg_fill_hash_table`,
    /// then each spilled batch's, `agg_refill_hash_table`). Rows are
    /// finished as they are returned, not stored.
    fn next_hashed(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        let naggs = self.aggs.len();
        let mut h = match self.hashed.take() {
            Some(h) => h,
            None => {
                let mut st = HashStats::default();
                let run = HashRun::new(cx, self.hash.as_ref().unwrap(), &mut st)?;
                Box::new(HashOut {
                    run,
                    st,
                    pass: None,
                })
            }
        };
        let r = loop {
            let HashOut { run, st, pass } = &mut *h;
            if let Some(p) = pass
                && let Some((set, g)) = p.next()
            {
                let gs = &mut p.groups[set];
                let first = std::mem::take(&mut gs.first[g]);
                let states = gs.states[g * naggs..(g + 1) * naggs].iter_mut();
                break self
                    .finish_all(cx, first, states.map(std::mem::take))
                    .map(Some);
            }
            // (the done pass's groups freed before the next pass)
            *pass = None;
            // (the child is read from inside: take it out of `self`)
            let mut child = std::mem::replace(
                &mut self.child,
                Node::Append {
                    children: Vec::new(),
                    cur: 0,
                    begin: Vec::new(),
                },
            );
            let p = run.pass(
                self,
                cx,
                self.hash.as_ref().unwrap(),
                &mut |prev| {
                    if let Some(r) = prev {
                        child.recycle(r);
                    }
                    child.next(cx)
                },
                st,
            );
            self.child = child;
            st.report(cx);
            match p {
                Ok(Some(p)) => *pass = Some(p),
                Ok(None) => break Ok(None),
                Err(e) => break Err(e),
            }
        };
        self.hashed = Some(h);
        r
    }

    /// `ExecReScanAgg` of plain and sorted aggregation: the input starts
    /// over. Not for hashed aggregation or grouping sets.
    pub(super) fn rescan(&mut self) -> bool {
        if self.sets.is_some() || self.hash.is_some() || !self.child.rescan() {
            return false;
        }
        self.pending = None;
        self.done = false;
        true
    }

    pub fn next(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        if self.sets.is_none() && self.hash.is_some() {
            return self.next_hashed(cx);
        }
        if self.sets.is_some() {
            if self.out.is_none() {
                self.out = Some((self.run_sets(cx)?, 0));
            }
            let (rows, next) = self.out.as_mut().unwrap();
            *next += 1;
            return rows.get(*next - 1);
        }
        if self.done {
            return Ok(None);
        }
        let first = match self.pending.take() {
            Some(r) => Some(r),
            None => self.child.next(cx)?,
        };
        // matches nodeAgg.c agg_retrieve_direct: only AGG_PLAIN makes a
        // row of no input
        if first.is_none() && (self.grouped || !self.group.is_empty()) {
            self.done = true;
            return Ok(None);
        }
        let mut groups = self.new_groups();
        if let Some(f) = &first {
            // (the first row becomes the output row: no copy of it)
            cx.check_cancel()?;
            self.advance(&mut groups, f, cx, None)?;
            loop {
                let Some(n) = self.child.next(cx)? else {
                    self.done = true;
                    break;
                };
                if !self.group.is_empty()
                    && compare(Some(cx), &self.group, f, &n)? != Ordering::Equal
                {
                    self.pending = Some(n);
                    break;
                }
                cx.check_cancel()?;
                self.advance(&mut groups, &n, cx, None)?;
                self.child.recycle(n);
            }
        }
        if first.is_none() {
            self.done = true;
        }
        let out = match (first, &self.proj) {
            (Some(r), Some(p)) => {
                let out = p.iter().map(|&i| r[i].clone()).collect();
                self.child.recycle(r);
                out
            }
            (first, _) => first.unwrap_or_else(|| vec![None; self.width]),
        };
        Ok(Some(self.finish_all(cx, out, groups)?))
    }
}

/// A chunk of an [`Aset`]: none, one of a free list's size class, or a
/// block of its own of this many bytes.
#[derive(Clone, Copy, Default, PartialEq)]
enum Chunk {
    #[default]
    None,
    Small(u8),
    Large(u32),
}

/// A transition state's chunks (stock's palloc'd pieces of it) and the
/// sizes they were made for: string_agg's StringInfo (struct, buffer,
/// `maxlen`), array_agg's ArrayBuildState (struct, values, nulls,
/// `alen`), a NumericAggState (struct, `sumX`'s digit arrays, its weight
/// and `ndigits`).
#[derive(Default)]
struct TransMem {
    c: [Chunk; 5],
    n: usize,
    weight: i32,
    /// `sumX2`'s.
    n2: usize,
    weight2: i32,
}

/// numeric.c accum_sum_rescale: the accumulator (`weight`, `ndigits`)
/// widened for a value of `w`, `nd`; its two digit arrays (`pos`, `neg`)
/// palloc'd anew when it changes, then the old ones freed.
fn accum_rescale(
    m: &mut Aset,
    acc: (&mut i32, &mut usize),
    arrays: &mut [Chunk],
    (w, nd): (i32, i32),
) {
    let (ow, on) = (*acc.0, *acc.1 as i32);
    let (mut aw, mut an) = (ow, on);
    if w >= aw {
        aw = w + 1;
        an += aw - ow;
    }
    let (ar, vr) = (an - aw - 1, nd - w - 1);
    if vr > ar {
        an += vr - ar;
    }
    if an != on || aw != ow {
        let pos = m.alloc(an as usize * 4);
        let neg = m.alloc(an as usize * 4);
        m.free(arrays[0]);
        m.free(arrays[1]);
        arrays[0] = pos;
        arrays[1] = neg;
        *acc.0 = aw;
        *acc.1 = an as usize;
    }
}

/// The bytes `datumCopy` takes for `d` of a by-reference type of `typlen`:
/// a varlena as `stored` in a tuple keeps its short header.
fn datum_size(typlen: i16, d: &Datum, stored: bool) -> usize {
    let n = d.bytes().map_or(0, <[u8]>::len);
    match typlen {
        l if l > 0 => l as usize,
        -2 => n + 1,
        _ if stored && n < 127 => n + 1,
        _ => n + 4,
    }
}

/// `MemoryContextMemAllocated` of an AllocSet (aset.c) made with
/// `ALLOCSET_DEFAULT_MINSIZE`/`INITSIZE` and `max` blocks: hashed
/// aggregation's per-tuple memory (`hashcontext`, CreateWorkExprContext),
/// where by-reference transition states live. Free chunks are counted per
/// size class.
struct Aset {
    allocated: usize,
    /// Free bytes in the current block.
    free: usize,
    next: usize,
    max: usize,
    limit: usize,
    freelist: [u32; 11],
}

/// aset.c `ALLOC_BLOCKHDRSZ`, `ALLOC_CHUNKHDRSZ`.
const ALLOC_BLOCKHDRSZ: usize = 40;
const ALLOC_CHUNKHDRSZ: usize = 8;

impl Aset {
    // matches src/backend/utils/mmgr/aset.c AllocSetContextCreateInternal
    // (the keeper block holds the 200-byte context header),
    // AllocSetComputeChunkLimit
    fn new(max: usize) -> Aset {
        let mut limit = 8192;
        while limit + ALLOC_CHUNKHDRSZ > (max - ALLOC_BLOCKHDRSZ) / 4 {
            limit >>= 1;
        }
        Aset {
            allocated: 8192,
            free: 8192 - 200 - ALLOC_BLOCKHDRSZ,
            next: 8192,
            max,
            limit,
            freelist: [0; 11],
        }
    }

    /// `AllocSetFreeIndex`.
    fn fidx(size: usize) -> usize {
        if size > 8 {
            (usize::BITS - (size - 1).leading_zeros()) as usize - 3
        } else {
            0
        }
    }

    // matches src/backend/utils/mmgr/aset.c AllocSetAlloc,
    // AllocSetAllocLarge, AllocSetAllocFromNewBlock
    fn alloc(&mut self, size: usize) -> Chunk {
        if size > self.limit {
            let b = maxalign(size) + ALLOC_BLOCKHDRSZ + ALLOC_CHUNKHDRSZ;
            self.allocated += b;
            return Chunk::Large(b as u32);
        }
        let f = Aset::fidx(size);
        if self.freelist[f] > 0 {
            self.freelist[f] -= 1;
            return Chunk::Small(f as u8);
        }
        let cs = 8 << f;
        if self.free < cs + ALLOC_CHUNKHDRSZ {
            // the rest of the block goes to the free lists
            while self.free >= 8 + ALLOC_CHUNKHDRSZ {
                let mut a = Aset::fidx(self.free - ALLOC_CHUNKHDRSZ);
                if self.free - ALLOC_CHUNKHDRSZ != 8 << a {
                    a -= 1;
                }
                self.free -= (8 << a) + ALLOC_CHUNKHDRSZ;
                self.freelist[a] += 1;
            }
            let mut blk = self.next;
            self.next = (self.next * 2).min(self.max);
            while blk < cs + ALLOC_BLOCKHDRSZ + ALLOC_CHUNKHDRSZ {
                blk <<= 1;
            }
            self.allocated += blk;
            self.free = blk - ALLOC_BLOCKHDRSZ;
        }
        self.free -= cs + ALLOC_CHUNKHDRSZ;
        Chunk::Small(f as u8)
    }

    // matches src/backend/utils/mmgr/aset.c AllocSetFree
    fn free(&mut self, c: Chunk) {
        match c {
            Chunk::Small(f) => self.freelist[f as usize] += 1,
            Chunk::Large(b) => self.allocated -= b as usize,
            Chunk::None => {}
        }
    }

    // matches src/backend/utils/mmgr/aset.c AllocSetRealloc
    fn realloc(&mut self, c: Chunk, size: usize) -> Chunk {
        match c {
            Chunk::Large(b) => {
                let nb = maxalign(size) + ALLOC_BLOCKHDRSZ + ALLOC_CHUNKHDRSZ;
                self.allocated = self.allocated - b as usize + nb;
                Chunk::Large(nb as u32)
            }
            Chunk::Small(f) if 8 << f >= size => c,
            _ => {
                let n = self.alloc(size);
                self.free(c);
                n
            }
        }
    }
}

/// `MemoryContextMemAllocated` of the bump context holding the hash
/// entries (`hash_tuplescxt`, bump.c): a first 8kB block, then blocks
/// doubling to `max`, a chunk past `allocChunkLimit` in a block of its own.
struct Bump {
    allocated: f64,
    free: usize,
    next: usize,
    max: usize,
    chunk_limit: usize,
}

/// `maxBlockSize` of hashed aggregation's contexts (nodeAgg.c
/// hash_create_memory, execUtils.c CreateWorkExprContext): `work_mem`/16
/// rounded down to a power of two, within 8kB..8MB.
fn work_block_size(work_mem: usize) -> usize {
    let w = (work_mem / 16).max(1);
    (1usize << w.ilog2()).clamp(8192, 8 << 20)
}

impl Bump {
    // matches src/backend/utils/mmgr/bump.c BumpContextCreate: the keeper
    // block is 8192 less MAXALIGN(sizeof(BumpContext)) = 112, with a
    // 32-byte block header; allocChunkLimit halved while a chunk could take
    // over 1/8 of a block
    fn new(max: usize) -> Bump {
        let mut chunk_limit = max;
        while chunk_limit > (max - 32) / 8 {
            chunk_limit >>= 1;
        }
        Bump {
            allocated: 8192.0,
            free: 8192 - 112 - 32,
            next: 8192,
            max,
            chunk_limit,
        }
    }

    // matches src/backend/utils/mmgr/bump.c BumpAlloc, BumpAllocLarge,
    // BumpAllocFromNewBlock
    fn alloc(&mut self, size: f64) {
        let chunk = maxalign(size as usize);
        if chunk > self.chunk_limit {
            self.allocated += (chunk + 32) as f64;
        } else if chunk > self.free {
            let blk = self.next.max((chunk + 32).next_power_of_two());
            self.next = (self.next * 2).min(self.max);
            self.allocated += blk as f64;
            self.free = blk - 32 - chunk;
        } else {
            self.free -= chunk;
        }
    }
}

/// `MemoryContextMemAllocated` of `hash_metacxt` (an AllocSet of default
/// sizes), recursing: the tables' bucket arrays, which grow (a new array,
/// then the old one freed: simplehash.h SH_GROW) across passes as well, and
/// per table (execGrouping.c BuildTupleHashTable) its structs, slot and
/// expressions and its standalone ExprContext (a child context with an
/// 8kB block).
struct Meta {
    aset: Aset,
    arrays: Vec<Chunk>,
}

impl Meta {
    /// The tables of `sets` as BuildTupleHashTable makes them.
    // matches src/backend/executor/execGrouping.c BuildTupleHashTable,
    // execExpr.c ExecBuildHash32FromAttrs, ExecBuildGroupingEqual
    fn new(tables: &[SimpleHash], sets: &[Hashed]) -> Meta {
        let mut m = Aset::new(8 << 20);
        let arrays = (tables.iter().zip(sets))
            .map(|(t, h)| {
                // ponytail: the hash slot holds the group keys only
                let n = h.keys.0.len();
                // TupleHashTableData, tuplehash_hash, the buckets
                m.alloc(112);
                m.alloc(48);
                let c = m.alloc(t.buckets() * TUPLE_HASH_ENTRY);
                // the table slot's tuple descriptor (TupleDescSize: a
                // 32-byte header, CompactAttribute and FormData_pg_attribute
                // per column) and the slot (MinimalTupleTableSlot, values,
                // nulls)
                m.alloc(32 + 108 * n);
                m.alloc(120 + 8 * n + n.div_ceil(8) * 8);
                // the hash ExprState: its intermediate result, 16 steps of
                // 64 bytes (FETCHSOME, a VAR and a HASHDATUM per key, DONE),
                // a one-argument FunctionCallInfo per key
                m.alloc(120);
                if n > 1 {
                    m.alloc(16);
                }
                let steps = m.alloc(16 * 64);
                (0..n).for_each(|_| _ = m.alloc(48));
                if 2 * n + 2 > 16 {
                    m.realloc(steps, (2 * n + 2).next_power_of_two() * 64);
                }
                // the equality ExprState: two FETCHSOMEs, four steps per
                // key, DONE; per key an FmgrInfo and a two-argument
                // FunctionCallInfo (object_aclcheck's default ACL, palloc'd
                // and freed first, leaves the FmgrInfo its chunk), the jump
                // list (5 cells inline, then 16 more)
                m.alloc(120);
                let (mut steps, mut cap, mut len) = (m.alloc(16 * 64), 16, 2);
                for k in 0..n {
                    let acl = m.alloc(48);
                    m.free(acl);
                    m.alloc(48);
                    m.alloc(64);
                    len += 4;
                    if len > cap {
                        cap *= 2;
                        steps = m.realloc(steps, cap * 64);
                    }
                    if k == 0 {
                        m.alloc(64);
                    } else if k == 5 {
                        m.alloc(128);
                    }
                }
                // CreateStandaloneExprContext's ExprContext
                m.alloc(144);
                c
            })
            .collect();
        Meta { aset: m, arrays }
    }

    /// Table `set` has grown to `buckets`.
    fn grow(&mut self, set: usize, buckets: usize) {
        let c = self.aset.alloc(buckets * TUPLE_HASH_ENTRY);
        self.aset.free(std::mem::replace(&mut self.arrays[set], c));
    }

    fn allocated(&self) -> f64 {
        (self.aset.allocated + 8192 * self.arrays.len()) as f64
    }
}

/// `HASHAGG_MIN_PARTITIONS`, `HASHAGG_MAX_PARTITIONS`,
/// `HASHAGG_PARTITION_FACTOR`, `HASHAGG_HLL_BIT_WIDTH`.
const HASHAGG_MIN_PARTITIONS: f64 = 4.0;
const HASHAGG_MAX_PARTITIONS: f64 = 1024.0;
const HASHAGG_PARTITION_FACTOR: f64 = 1.5;
const HASHAGG_HLL_BIT_WIDTH: u32 = 5;
/// `HASHAGG_READ_BUFFER_SIZE` = `HASHAGG_WRITE_BUFFER_SIZE`.
const BUF: f64 = BLCKSZ as f64;
/// `sizeof(TupleHashEntryData)`: a bucket.
const TUPLE_HASH_ENTRY: usize = 16;

/// `hash_choose_num_partitions`: (partitions, their hash bits).
fn choose_num_partitions(
    hash_mem: f64,
    input_groups: f64,
    entrysize: f64,
    used_bits: u32,
) -> (usize, u32) {
    let partition_limit = (hash_mem * 0.25 - BUF) / BUF;
    let mem_wanted = HASHAGG_PARTITION_FACTOR * input_groups * entrysize;
    let d = (1.0 + mem_wanted / hash_mem)
        .min(partition_limit)
        .clamp(HASHAGG_MIN_PARTITIONS, HASHAGG_MAX_PARTITIONS);
    let mut bits = (d as u32).next_power_of_two().trailing_zeros();
    if bits + used_bits >= 32 {
        bits = 32 - used_bits;
    }
    (1 << bits, bits)
}

/// A numeric's (weight, ndigits), `None` for NaN and the infinities
/// (numeric.c init_var_from_num).
fn numeric_shape(b: &[u8]) -> Option<(i32, i32)> {
    let h = u16::from_le_bytes([*b.first()?, *b.get(1)?]);
    if h & 0xC000 == 0xC000 {
        return None;
    }
    if h & 0x8000 != 0 {
        // NUMERIC_SHORT: a 6-bit weight with its sign bit
        let w = (h & 0x3F) as i32;
        let w = if h & 0x40 != 0 { w | !0x3F } else { w };
        Some((w, (b.len() as i32 - 2) / 2))
    } else {
        Some((
            i16::from_le_bytes([b[2], b[3]]) as i32,
            (b.len() as i32 - 4) / 2,
        ))
    }
}

/// `INJECTION_POINT` in the statement's transaction.
fn inject(cx: &ExecCx, name: &str) -> Result<()> {
    match cx.io.env.as_ref() {
        Some(e) => storage::injection_point!(e.xact, name),
        None => Ok(()),
    }
}

/// `IS_INJECTION_POINT_ATTACHED`.
fn attached(cx: &ExecCx, name: &str) -> bool {
    (cx.io.env.as_ref()).is_some_and(|e| e.xact.injection_attached(name))
}

/// `hash_agg_set_limits`' memory limit with `npartitions` files open.
fn limit_for(hash_mem: f64, npartitions: usize) -> f64 {
    let partition_mem = BUF + BUF * npartitions as f64;
    if hash_mem > 4.0 * partition_mem {
        hash_mem - partition_mem
    } else {
        (hash_mem * 0.75).floor()
    }
}

/// `hash_agg_set_limits`: the memory and group limits for
/// `input_groups` groups.
fn set_limits(hash_mem: f64, entrysize: f64, input_groups: f64, used_bits: u32) -> (f64, f64) {
    if input_groups * entrysize <= hash_mem {
        return (hash_mem, (hash_mem / entrysize).floor());
    }
    let np = choose_num_partitions(hash_mem, input_groups, entrysize, used_bits).0;
    let m = limit_for(hash_mem, np);
    (
        m,
        if m > entrysize {
            (m / entrysize).floor()
        } else {
            1.0
        },
    )
}

/// `HashAggBatch`: a partition of grouping set `set` to aggregate later.
struct Batch {
    set: usize,
    file: BufFile,
    /// Stock's block accounting of the same tape.
    lt: LogTape,
    used_bits: u32,
    input_card: f64,
}

/// `HashAggSpill`: the partitions rows of groups not in memory go to.
struct HashSpill {
    parts: Vec<BufFile>,
    lts: Vec<LogTape>,
    ntuples: Vec<u64>,
    hll: Vec<Hll>,
    shift: u32,
    mask: u32,
}

impl HashSpill {
    /// `hashagg_spill_init`.
    fn new(spill: &Spill, npartitions: usize, bits: u32, used_bits: u32) -> Result<HashSpill> {
        let shift = 32 - used_bits - bits;
        Ok(HashSpill {
            parts: (0..npartitions)
                .map(|_| spill.tape_file())
                .collect::<Result<_>>()?,
            lts: (0..npartitions).map(|_| LogTape::default()).collect(),
            ntuples: vec![0; npartitions],
            hll: (0..npartitions)
                .map(|_| Hll::with_width(HASHAGG_HLL_BIT_WIDTH))
                .collect(),
            shift,
            mask: (npartitions as u32 - 1).checked_shl(shift).unwrap_or(0),
        })
    }

    /// `hashagg_spill_tuple`: the hash, then the row.
    fn put(
        &mut self,
        set: &mut LogSet,
        hash: u32,
        row: &[Option<Datum>],
        len: usize,
    ) -> Result<()> {
        let p = if self.shift < 32 {
            ((hash & self.mask) >> self.shift) as usize
        } else {
            0
        };
        self.ntuples[p] += 1;
        self.hll[p].add(hash_uint32(hash));
        // the hash, then the whole minimal tuple
        self.lts[p].write(set, 4 + len);
        spill::write_row(&mut self.parts[p], &hash.to_le_bytes(), row)
    }

    /// `hashagg_spill_finish`: each non-empty partition a batch of `set`
    /// on `batches`; returns how many.
    fn finish(self, lset: &mut LogSet, batches: &mut Vec<Batch>, set: usize) -> Result<u64> {
        let used_bits = 32 - self.shift;
        let mut n = 0;
        for (((mut file, mut lt), nt), hll) in (self.parts.into_iter().zip(self.lts))
            .zip(self.ntuples)
            .zip(self.hll)
        {
            if nt == 0 {
                continue;
            }
            file.rewind()?;
            lt.rewind_for_read(lset, BLCKSZ);
            batches.push(Batch {
                set,
                file,
                lt,
                used_bits,
                input_card: hll.estimate(),
            });
            n += 1;
        }
        Ok(n)
    }
}

/// `hash_batches_used`, `hash_mem_peak`, `hash_disk_used`.
#[derive(Default)]
struct HashStats {
    batches: u64,
    mem_peak: u64,
    disk_kb: u64,
}

impl HashStats {
    /// For `show_hashagg_info`.
    fn report(&self, cx: &ExecCx) {
        cx.instr(|i| {
            i.extra = super::instr::Extra::HashAgg {
                batches: self.batches,
                kb: self.mem_peak.div_ceil(1024),
                disk_kb: self.disk_kb,
            }
        });
    }
}
