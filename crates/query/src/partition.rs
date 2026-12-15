//! Declarative partitioning: the partition key (utils/cache/partcache.c
//! `RelationBuildPartitionKey`), partition descriptors and bounds
//! (partitioning/partdesc.c `RelationBuildPartitionDesc`, partbounds.c
//! `partition_bounds_create`, `check_new_partition_bound`, the
//! `get_qual_for_*` partition constraints), bound analysis
//! (parse_utilcmd.c `transformPartitionBound`) and tuple routing
//! (executor/execPartition.c `get_partition_for_tuple`).
//!
//! Nothing is cached: descriptors are rebuilt from the catalog snapshot
//! when needed (once per statement for routing).

use crate::QueryCtx;
use crate::analyze::{CoercionContext, ExprKind, ParseState, var};
use crate::exec::expr::{ExprState, Layout, Row, compile};
use crate::nodes::*;
use catalog::CatalogSnapshot;
use errors::{PgError, Result, error, sqlstate};
use parser::ast::{self, BoolExprType, CoercionForm, NullTestType};
use storage::Oid;
use types::Datum;

pub(crate) const BTREE_AM: Oid = 403;
pub(crate) const HASH_AM: Oid = 405;
const BOOLOID: Oid = 16;
const OIDOID: Oid = 26;
const INT4OID: Oid = 23;
const F_SATISFIES_HASH_PARTITION: Oid = 5028;
/// partition.h `HASH_PARTITION_SEED`.
const HASH_PARTITION_SEED: u64 = 0x7A5B22367996DCFD;

/// One column of a partition key.
#[derive(Clone)]
pub(crate) struct KeyCol {
    /// The column, 0 for an expression.
    pub attnum: i16,
    pub expr: Option<Expr>,
    pub typid: Oid,
    pub typmod: i32,
    pub typcoll: Oid,
    pub typlen: i16,
    /// `partcollation`.
    pub collation: Oid,
    pub opfamily: Oid,
    pub opcintype: Oid,
    /// BTORDER_PROC (list, range) or HASHEXTENDED_PROC (hash).
    pub sup: types::Support,
    /// A hash opclass whose support function is a user SQL/plpgsql
    /// function: it needs an executor context, so only tuple routing
    /// (`hash_value` with a `cx`) can call it; `sup` just errors.
    pub user_hash: Option<Oid>,
}

/// `PartitionKeyData`.
#[derive(Clone)]
pub(crate) struct PartKey {
    pub strategy: u8,
    pub cols: Vec<KeyCol>,
}

/// `has_partition_attrs` for one column: is it in `relid`'s partition key
/// (as a column or inside an expression)?
pub(crate) fn key_uses(cat: &CatalogSnapshot, relid: Oid, attnum: i16) -> Result<bool> {
    if cat.partitioned_table(relid).is_none() {
        return Ok(false);
    }
    let key = part_key(cat, relid)?;
    Ok(key.cols.iter().any(|k| {
        k.attnum == attnum
            || k.expr
                .as_ref()
                .is_some_and(|e| e.vars().iter().any(|v| v.varattno == attnum))
    }))
}

/// `RelationBuildPartitionKey`.
pub(crate) fn part_key(cat: &CatalogSnapshot, relid: Oid) -> Result<PartKey> {
    let p = cat.partitioned_table(relid).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for partition key of relation %u", relid
        )
    })?;
    let mut exprs = match &p.partexprs {
        Some(s) => crate::nodes::read::string_to_list(s)?,
        None => Vec::new(),
    }
    .into_iter();
    let mut cols = Vec::new();
    for i in 0..p.partnatts as usize {
        let attnum = p.partattrs[i];
        let opc = cat.opclass(p.partclass[i]).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for opclass %u", p.partclass[i]
            )
        })?;
        let (expr, typid, typmod, typcoll) = if attnum != 0 {
            let a = cat.attribute(relid, attnum).unwrap();
            (None, a.atttypid, a.atttypmod, a.attcollation)
        } else {
            let e = exprs.next().ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "wrong number of partition key expressions"
                )
            })?;
            let (t, m, c) = (e.typ(), e.typmod(), e.collation());
            (Some(e), t, m, c)
        };
        let procnum = if p.partstrat == b'h' { 2 } else { 1 };
        let mut user_hash = None;
        let sup = match cat.amproc(opc.opcfamily, opc.opcintype, opc.opcintype, procnum) {
            Some(f) => {
                // FunctionCall2Coll with partcollation: ICU string support
                let s = match cat.collated_builtin(f.amproc, p.partcollation[i]) {
                    Some(c) => Some(c),
                    None if procnum == 2 => cat.hash_support(f.amproc, typid)?,
                    None => cat.cmp_support(f.amproc, typid)?,
                };
                match s {
                    Some(s) => Some(s),
                    None => match crate::partsupport::sql_support(cat, f.amproc)? {
                        Some(s) => Some(s),
                        // FunctionCall2Coll(partsupfunc) at routing time
                        None if procnum == 2
                            && matches!(
                                crate::exec::expr::implementation(cat, f.amproc),
                                Ok((crate::exec::expr::Impl::Sql, _))
                            ) =>
                        {
                            user_hash = Some(f.amproc);
                            Some(types::Support::new(|_| Err(not_yet())))
                        }
                        None => None,
                    },
                }
            }
            None => None,
        }
        .ok_or_else(|| {
            error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "partitioning with operator class \"%s\" is not supported yet", &opc.opcname
            )
        })?;
        let t = cat.typ(typid).unwrap();
        cols.push(KeyCol {
            attnum,
            expr,
            typid,
            typmod,
            typcoll,
            typlen: t.typlen,
            collation: p.partcollation[i],
            opfamily: opc.opcfamily,
            opcintype: opc.opcintype,
            sup,
            user_hash,
        });
    }
    Ok(PartKey {
        strategy: p.partstrat,
        cols,
    })
}

fn not_yet() -> errors::PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "%s is not supported yet", "a partition key operator class function here"
    )
}

fn cmp(k: &KeyCol, a: &Datum, b: &Datum) -> Result<i32> {
    k.sup.compare(a, b)
}

/// `PartitionBoundInfoData`.
#[derive(Clone, Debug)]
pub(crate) struct Bounds {
    /// Hash: (modulus, remainder); list: the value; range: one per key
    /// column (a placeholder where `kind` isn't a value).
    pub datums: Vec<Vec<Datum>>,
    pub kind: Vec<Vec<i32>>,
    pub indexes: Vec<i32>,
    pub null_index: i32,
    pub default_index: i32,
}

impl Bounds {
    fn has_default(&self) -> bool {
        self.default_index != -1
    }
    fn accepts_nulls(&self) -> bool {
        self.null_index != -1
    }
}

/// `PartitionDescData`: the partitions in bound order.
pub(crate) struct PartDesc {
    pub oids: Vec<Oid>,
    pub is_leaf: Vec<bool>,
    pub bounds: Option<Bounds>,
}

impl PartDesc {
    pub(crate) fn default_oid(&self) -> Option<Oid> {
        let b = self.bounds.as_ref()?;
        b.has_default().then(|| self.oids[b.default_index as usize])
    }
}

/// A partition's stored bound.
pub(crate) fn bound_of(cat: &CatalogSnapshot, relid: Oid) -> Result<PartitionBoundSpec> {
    let r = cat.rel(relid).unwrap();
    let s = r.relpartbound.as_deref().ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "missing relpartbound for relation %u", relid
        )
    })?;
    crate::nodes::read::string_to_partbound(s)
}

/// `RelationBuildPartitionDesc` (`RelationGetPartitionDesc(rel, true)`
/// under the statement's snapshot).
pub(crate) fn part_desc(cat: &CatalogSnapshot, key: &PartKey, relid: Oid) -> Result<PartDesc> {
    build_part_desc(cat, key, cat.inheritance_children(relid))
}

/// [`part_desc`] with partitions pending detach too
/// (`RelationGetPartitionDesc(rel, false)`).
pub(crate) fn part_desc_with_detached(
    cat: &CatalogSnapshot,
    key: &PartKey,
    relid: Oid,
) -> Result<PartDesc> {
    build_part_desc(cat, key, cat.children_with_detached(relid))
}

fn build_part_desc(cat: &CatalogSnapshot, key: &PartKey, kids: Vec<Oid>) -> Result<PartDesc> {
    let kids: Vec<Oid> = kids
        .into_iter()
        .filter(|&c| cat.rel(c).is_some_and(|r| r.relispartition))
        .collect();
    if kids.is_empty() {
        return Ok(PartDesc {
            oids: Vec::new(),
            is_leaf: Vec::new(),
            bounds: None,
        });
    }
    let specs: Vec<PartitionBoundSpec> = kids
        .iter()
        .map(|&k| bound_of(cat, k))
        .collect::<Result<_>>()?;
    let (bounds, mapping) = bounds_create(&specs, key)?;
    let mut oids = vec![0; kids.len()];
    let mut is_leaf = vec![false; kids.len()];
    for (i, &k) in kids.iter().enumerate() {
        let m = mapping[i] as usize;
        oids[m] = k;
        is_leaf[m] = cat.rel(k).is_some_and(|r| r.relkind != b'p');
    }
    Ok(PartDesc {
        oids,
        is_leaf,
        bounds: Some(bounds),
    })
}

/// A range bound (`PartitionRangeBound`).
struct RBound {
    index: usize,
    datums: Vec<Datum>,
    kind: Vec<i32>,
    lower: bool,
}

fn make_rbound(index: usize, datums: &[PartitionRangeDatum], lower: bool) -> RBound {
    RBound {
        index,
        datums: datums
            .iter()
            .map(|d| {
                d.value
                    .as_ref()
                    .and_then(|c| c.value.clone())
                    .unwrap_or(Datum::ByVal(0))
            })
            .collect(),
        kind: datums.iter().map(|d| d.kind).collect(),
        lower,
    }
}

/// `partition_rbound_cmp`: <0, 0, >0, its magnitude the 1-based column
/// that decided.
fn rbound_cmp(
    key: &PartKey,
    datums1: &[Datum],
    kind1: &[i32],
    lower1: bool,
    b2: &RBound,
) -> Result<i32> {
    let mut colnum = 0;
    let mut cmpval = 0;
    for i in 0..key.cols.len() {
        colnum += 1;
        if kind1[i] < b2.kind[i] {
            return Ok(-colnum);
        } else if kind1[i] > b2.kind[i] {
            return Ok(colnum);
        } else if kind1[i] != RANGE_VALUE {
            break;
        }
        cmpval = cmp(&key.cols[i], &datums1[i], &b2.datums[i])?;
        if cmpval != 0 {
            break;
        }
    }
    if cmpval == 0 && lower1 != b2.lower {
        cmpval = if lower1 { 1 } else { -1 };
    }
    Ok(if cmpval == 0 {
        0
    } else if cmpval < 0 {
        -colnum
    } else {
        colnum
    })
}

/// `partition_rbound_datum_cmp`.
pub(crate) fn rbound_datum_cmp(
    key: &PartKey,
    datums: &[Datum],
    kind: &[i32],
    vals: &[Datum],
) -> Result<i32> {
    let mut cmpval = -1;
    for i in 0..vals.len() {
        if kind[i] == RANGE_MINVALUE {
            return Ok(-1);
        } else if kind[i] == RANGE_MAXVALUE {
            return Ok(1);
        }
        cmpval = cmp(&key.cols[i], &datums[i], &vals[i])?;
        if cmpval != 0 {
            break;
        }
    }
    Ok(cmpval)
}

/// Sort with a fallible comparison.
fn try_sort<T>(v: &mut [T], mut f: impl FnMut(&T, &T) -> Result<i32>) -> Result<()> {
    let mut err = None;
    v.sort_by(|a, b| match f(a, b) {
        Ok(c) => c.cmp(&0),
        Err(e) => {
            err.get_or_insert(e);
            std::cmp::Ordering::Equal
        }
    });
    err.map_or(Ok(()), Err)
}

/// `partition_bounds_create`: the bounds and, per input spec, its
/// partition's index in bound order.
fn bounds_create(specs: &[PartitionBoundSpec], key: &PartKey) -> Result<(Bounds, Vec<i32>)> {
    let n = specs.len();
    let mut mapping = vec![-1i32; n];
    let mut b = Bounds {
        datums: Vec::new(),
        kind: Vec::new(),
        indexes: Vec::new(),
        null_index: -1,
        default_index: -1,
    };
    match key.strategy {
        b'h' => {
            let mut h: Vec<(i32, i32, usize)> = specs
                .iter()
                .enumerate()
                .map(|(i, s)| (s.modulus, s.remainder, i))
                .collect();
            h.sort();
            let greatest = h.last().unwrap().0;
            b.indexes = vec![-1; greatest as usize];
            for (i, &(m, r, orig)) in h.iter().enumerate() {
                b.datums.push(vec![Datum::from_i32(m), Datum::from_i32(r)]);
                let mut rem = r;
                while rem < greatest {
                    b.indexes[rem as usize] = i as i32;
                    rem += m;
                }
                mapping[orig] = i as i32;
            }
        }
        b'l' => {
            let mut vals: Vec<(usize, Datum)> = Vec::new();
            let (mut null_index, mut default_index) = (None, None);
            for (i, s) in specs.iter().enumerate() {
                if s.is_default {
                    default_index = Some(i);
                    continue;
                }
                for c in &s.listdatums {
                    match &c.value {
                        Some(d) => vals.push((i, d.clone())),
                        None => null_index = Some(i),
                    }
                }
            }
            try_sort(&mut vals, |a, b| cmp(&key.cols[0], &a.1, &b.1))?;
            let mut next = 0;
            for (orig, d) in vals {
                if mapping[orig] == -1 {
                    mapping[orig] = next;
                    next += 1;
                }
                b.datums.push(vec![d]);
                b.indexes.push(mapping[orig]);
            }
            if let Some(ni) = null_index {
                if mapping[ni] == -1 {
                    mapping[ni] = next;
                    next += 1;
                }
                b.null_index = mapping[ni];
            }
            if let Some(di) = default_index {
                mapping[di] = next;
                b.default_index = next;
            }
        }
        _ => {
            let mut all: Vec<RBound> = Vec::new();
            let mut default_index = None;
            for (i, s) in specs.iter().enumerate() {
                if s.is_default {
                    default_index = Some(i);
                    continue;
                }
                all.push(make_rbound(i, &s.lowerdatums, true));
                all.push(make_rbound(i, &s.upperdatums, false));
            }
            try_sort(&mut all, |a, b| {
                rbound_cmp(key, &a.datums, &a.kind, a.lower, b)
            })?;
            // Keep distinct bounds only (an upper equal to the next lower).
            let mut kept: Vec<RBound> = Vec::new();
            for cur in all {
                let distinct = match kept.last() {
                    None => true,
                    Some(prev) => {
                        let mut d = false;
                        for j in 0..key.cols.len() {
                            if cur.kind[j] != prev.kind[j] {
                                d = true;
                                break;
                            }
                            if cur.kind[j] != RANGE_VALUE {
                                break;
                            }
                            if cmp(&key.cols[j], &cur.datums[j], &prev.datums[j])? != 0 {
                                d = true;
                                break;
                            }
                        }
                        d
                    }
                };
                // Of equal bounds the first (an upper) is kept.
                if distinct {
                    kept.push(cur);
                }
            }
            let mut next = 0;
            for r in &kept {
                b.datums.push(r.datums.clone());
                b.kind.push(r.kind.clone());
                if r.lower {
                    b.indexes.push(-1);
                } else {
                    if mapping[r.index] == -1 {
                        mapping[r.index] = next;
                        next += 1;
                    }
                    b.indexes.push(mapping[r.index]);
                }
            }
            b.indexes.push(-1);
            if let Some(di) = default_index {
                mapping[di] = next;
                b.default_index = next;
            }
        }
    }
    Ok((b, mapping))
}

/// `partition_list_bsearch`.
pub(crate) fn list_bsearch(key: &PartKey, b: &Bounds, value: &Datum) -> Result<(i32, bool)> {
    let (mut lo, mut hi) = (-1i32, b.datums.len() as i32 - 1);
    let mut equal = false;
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let c = cmp(&key.cols[0], &b.datums[mid as usize][0], value)?;
        if c <= 0 {
            lo = mid;
            equal = c == 0;
            if equal {
                break;
            }
        } else {
            hi = mid - 1;
        }
    }
    Ok((lo, equal))
}

/// `partition_range_bsearch`.
fn range_bsearch(key: &PartKey, b: &Bounds, probe: &RBound) -> Result<(i32, i32)> {
    let (mut lo, mut hi) = (-1i32, b.datums.len() as i32 - 1);
    let mut cmpval = 0;
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let m = mid as usize;
        cmpval = rbound_cmp(key, &b.datums[m], &b.kind[m], b.indexes[m] == -1, probe)?;
        if cmpval <= 0 {
            lo = mid;
            if cmpval == 0 {
                break;
            }
        } else {
            hi = mid - 1;
        }
    }
    Ok((lo, cmpval))
}

/// `partition_range_datum_bsearch`: the greatest bound <= `vals`, and
/// whether it is equal.
pub(crate) fn range_datum_bsearch(
    key: &PartKey,
    b: &Bounds,
    vals: &[Datum],
) -> Result<(i32, bool)> {
    let (mut lo, mut hi) = (-1i32, b.datums.len() as i32 - 1);
    let mut equal = false;
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let m = mid as usize;
        let c = rbound_datum_cmp(key, &b.datums[m], &b.kind[m], vals)?;
        if c <= 0 {
            lo = mid;
            equal = c == 0;
            if equal {
                break;
            }
        } else {
            hi = mid - 1;
        }
    }
    Ok((lo, equal))
}

/// `partition_hash_bsearch`.
fn hash_bsearch(b: &Bounds, modulus: i32, remainder: i32) -> i32 {
    let (mut lo, mut hi) = (-1i32, b.datums.len() as i32 - 1);
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let d = &b.datums[mid as usize];
        let c = (d[0].as_i32(), d[1].as_i32()).cmp(&(modulus, remainder));
        if c.is_le() {
            lo = mid;
            if c.is_eq() {
                break;
            }
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// `compute_partition_hash_value`.
pub(crate) fn hash_value(
    key: &PartKey,
    cx: Option<&crate::exec::ExecCx>,
    vals: &[Option<Datum>],
) -> Result<u64> {
    let mut row: u64 = 0;
    for (k, v) in key.cols.iter().zip(vals) {
        if let Some(v) = v {
            let seed = Datum::from_i64(HASH_PARTITION_SEED as i64);
            let h = match (k.user_hash, cx) {
                (Some(f), Some(cx)) => {
                    let p = cx.io.cat.proc(f).ok_or_else(|| {
                        error!(
                            sqlstate::INTERNAL_ERROR,
                            "cache lookup failed for function %u", f
                        )
                    })?;
                    // ponytail: compiled per call; cache it with the
                    // router if routing through one is hot
                    let call = crate::exec::sqlfunc::SqlFnCall::new(
                        f,
                        p.prorettype,
                        k.collation,
                        p.proisstrict,
                        Vec::new(),
                        p.proargtypes.clone(),
                    );
                    call.eval_vals(vec![Some(v.clone()), Some(seed)], cx)?
                        .ok_or_else(|| {
                            error!(sqlstate::INTERNAL_ERROR, "function %u returned NULL", f)
                        })?
                        .as_i64() as u64
                }
                _ => k.sup.call(&[v.clone(), seed])?.as_i64() as u64,
            };
            // hash_combine64
            row ^= h
                .wrapping_add(0x49a0f4dd15e5a8e3)
                .wrapping_add(row << 54)
                .wrapping_add(row >> 7);
        }
    }
    Ok(row)
}

/// `get_partition_for_tuple`: the partition's index in `desc`, if any.
pub(crate) fn partition_for(
    key: &PartKey,
    desc: &PartDesc,
    cx: Option<&crate::exec::ExecCx>,
    vals: &[Option<Datum>],
) -> Result<Option<usize>> {
    let Some(b) = &desc.bounds else {
        return Ok(None);
    };
    let part = match key.strategy {
        b'h' => {
            let h = hash_value(key, cx, vals)?;
            b.indexes[(h % b.indexes.len() as u64) as usize]
        }
        b'l' => match &vals[0] {
            None => b.null_index,
            Some(v) => {
                let (off, equal) = list_bsearch(key, b, v)?;
                if off >= 0 && equal {
                    b.indexes[off as usize]
                } else {
                    -1
                }
            }
        },
        _ => {
            if vals.iter().any(Option::is_none) {
                -1
            } else {
                let v: Vec<Datum> = vals.iter().map(|d| d.clone().unwrap()).collect();
                let (off, _) = range_datum_bsearch(key, b, &v)?;
                b.indexes[(off + 1) as usize]
            }
        }
    };
    let part = if part < 0 { b.default_index } else { part };
    Ok((part >= 0).then_some(part as usize))
}

// --- bound analysis ---

/// A key column's name for errors: the column, or the deparsed expression.
fn key_col_name(ctx: &QueryCtx, cat: &CatalogSnapshot, parent: Oid, k: &KeyCol) -> String {
    match &k.expr {
        None => cat
            .attribute(parent, k.attnum)
            .map_or(String::new(), |a| a.attname.clone()),
        Some(e) => {
            let io = crate::tablecmds::ddl_io(cat, ctx);
            crate::ruleutils::deparse_expression(
                &io,
                e,
                parent,
                crate::ruleutils::Pretty {
                    paren: false,
                    indent: false,
                    schema: false,
                },
            )
        }
    }
}

/// `transformPartitionBoundValue`.
fn bound_value(
    ps: &mut ParseState,
    ctx: &QueryCtx,
    val: &ast::Node,
    colname: &str,
    k: &KeyCol,
) -> Result<Const> {
    let loc = val.location();
    let e = ps.with_kind(ExprKind::PartitionBound, |ps| ps.transform_expr(val))?;
    let t = e.typ();
    let Some(mut e) = ps.cx.coerce_to_target_type(
        e,
        t,
        k.typid,
        k.typmod,
        CoercionContext::Assignment,
        CoercionForm::ImplicitCast,
        -1,
    )?
    else {
        return Err(ps.pos(
            error!(
                sqlstate::DATATYPE_MISMATCH,
                "specified value cannot be cast to type %s for column \"%s\"",
                ps.cx.format_type(k.typid),
                colname
            ),
            loc,
        ));
    };
    let mut c = match e {
        Expr::Const(c) => Const {
            constcollid: k.collation,
            ..c
        },
        _ => {
            crate::analyze::collate::assign_expr_collations(ps.cx.cat, &mut e);
            let rows = crate::tablecmds::run_plan(
                ps.cx.cat,
                ctx,
                Plan::Result {
                    tlist: vec![e],
                    qual: Vec::new(),
                    child: None,
                },
            )?;
            Const {
                consttype: k.typid,
                consttypmod: k.typmod,
                constcollid: k.collation,
                constlen: k.typlen,
                value: rows
                    .into_iter()
                    .next()
                    .and_then(|r| r.into_iter().next())
                    .flatten(),
                location: Loc(-1),
            }
        }
    };
    c.location = Loc(loc);
    Ok(c)
}

/// `transformPartitionRangeBounds` (with `validateInfiniteBounds`).
fn range_bounds(
    ps: &mut ParseState,
    ctx: &QueryCtx,
    parent: Oid,
    key: &PartKey,
    blist: &[ast::Node],
) -> Result<Vec<PartitionRangeDatum>> {
    let mut out = Vec::new();
    for (i, expr) in blist.iter().enumerate() {
        let mut prd = None;
        if let ast::Node::ColumnRef(cr) = expr
            && let [ast::ColumnField::String(name)] = &cr.fields[..]
        {
            match name.as_str() {
                "minvalue" => prd = Some((RANGE_MINVALUE, None)),
                "maxvalue" => prd = Some((RANGE_MAXVALUE, None)),
                _ => {}
            }
        }
        let (kind, value) = match prd {
            Some(p) => p,
            None => {
                let k = &key.cols[i];
                let colname = key_col_name(ctx, ps.cx.cat, parent, k);
                let v = bound_value(ps, ctx, expr, &colname, k)?;
                if v.value.is_none() {
                    return Err(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "cannot specify NULL in range bound"
                    ));
                }
                (RANGE_VALUE, Some(v))
            }
        };
        out.push(PartitionRangeDatum {
            kind,
            value,
            location: Loc(expr.location()),
        });
    }
    let mut kind = RANGE_VALUE;
    for d in &out {
        if d.kind == kind {
            continue;
        }
        match kind {
            RANGE_VALUE => kind = d.kind,
            RANGE_MAXVALUE => {
                return Err(ps.pos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "every bound following MAXVALUE must also be MAXVALUE"
                    ),
                    d.location.0,
                ));
            }
            _ => {
                return Err(ps.pos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "every bound following MINVALUE must also be MINVALUE"
                    ),
                    d.location.0,
                ));
            }
        }
    }
    Ok(out)
}

/// `transformPartitionBound`.
pub(crate) fn transform_bound(
    ps: &mut ParseState,
    ctx: &QueryCtx,
    parent: Oid,
    key: &PartKey,
    spec: &ast::PartitionBoundSpec,
) -> Result<PartitionBoundSpec> {
    let strategy = key.strategy;
    let mut out = PartitionBoundSpec {
        strategy: spec.strategy,
        is_default: spec.is_default,
        modulus: spec.modulus,
        remainder: spec.remainder,
        location: Loc(spec.location),
        ..Default::default()
    };
    if spec.is_default {
        if strategy == b'h' {
            return Err(error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "a hash-partitioned table may not have a default partition"
            ));
        }
        out.strategy = strategy;
        return Ok(out);
    }
    let wrong = |ps: &ParseState, what: &str| {
        ps.pos(
            error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "invalid bound specification for a %s partition",
                what.to_string()
            ),
            spec.location,
        )
    };
    match strategy {
        b'h' => {
            if spec.strategy != b'h' {
                return Err(wrong(ps, "hash"));
            }
            if spec.modulus <= 0 {
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "modulus for hash partition must be an integer value greater than zero"
                ));
            }
            if spec.remainder >= spec.modulus {
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "remainder for hash partition must be less than modulus"
                ));
            }
        }
        b'l' => {
            if spec.strategy != b'l' {
                return Err(wrong(ps, "list"));
            }
            let k = &key.cols[0];
            let colname = key_col_name(ctx, ps.cx.cat, parent, k);
            for v in &spec.listdatums {
                let c = bound_value(ps, ctx, v, &colname, k)?;
                if !out.listdatums.contains(&c) {
                    out.listdatums.push(c);
                }
            }
        }
        _ => {
            if spec.strategy != b'r' {
                return Err(wrong(ps, "range"));
            }
            let n = key.cols.len();
            if spec.lowerdatums.len() != n {
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "FROM must specify exactly one value per partitioning column"
                ));
            }
            if spec.upperdatums.len() != n {
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "TO must specify exactly one value per partitioning column"
                ));
            }
            out.lowerdatums = range_bounds(ps, ctx, parent, key, &spec.lowerdatums)?;
            out.upperdatums = range_bounds(ps, ctx, parent, key, &spec.upperdatums)?;
        }
    }
    Ok(out)
}

/// `get_range_partbound_string`.
pub(crate) fn range_bound_string(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    datums: &[PartitionRangeDatum],
) -> String {
    let io = crate::tablecmds::ddl_io(cat, ctx);
    crate::ruleutils::range_partbound_string(&io, datums)
}

/// `check_new_partition_bound`: `relname`'s bound must not overlap the
/// other partitions of `parent`, those pending detach included
/// (`RelationGetPartitionDesc(parent, false)`).
pub(crate) fn check_new_bound(
    ps: &ParseState,
    ctx: &QueryCtx,
    relname: &str,
    key: &PartKey,
    parent: Oid,
    spec: &PartitionBoundSpec,
) -> Result<()> {
    let cat = ps.cx.cat;
    let desc = &part_desc_with_detached(cat, key, parent)?;
    let name = |oid: Oid| cat.rel(oid).map_or(String::new(), |r| r.relname.clone());
    let bi = desc.bounds.as_ref();
    if spec.is_default {
        let Some(b) = bi.filter(|b| b.has_default()) else {
            return Ok(());
        };
        return Err(ps.pos(
            error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "partition \"%s\" conflicts with existing default partition \"%s\"",
                relname,
                name(desc.oids[b.default_index as usize])
            ),
            spec.location.0,
        ));
    }
    let mut with: Option<i32> = None;
    let mut overlap_location = -1;
    match key.strategy {
        b'h' => {
            if let Some(b) = bi {
                let factor_err = |detail: &'static str, a: i32, m: i32, idx: usize| {
                    error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "every hash partition modulus must be a factor of the next larger modulus"
                    )
                    .detail(detail, errors::args![a, m, name(desc.oids[idx])])
                };
                let off = hash_bsearch(b, spec.modulus, spec.remainder);
                if off < 0 {
                    let next = b.datums[0][0].as_i32();
                    if next % spec.modulus != 0 {
                        return Err(factor_err(
                            "The new modulus %d is not a factor of %d, the modulus of existing partition \"%s\".",
                            spec.modulus,
                            next,
                            0,
                        ));
                    }
                } else {
                    let o = off as usize;
                    let prev = b.datums[o][0].as_i32();
                    if spec.modulus % prev != 0 {
                        return Err(factor_err(
                            "The new modulus %d is not divisible by %d, the modulus of existing partition \"%s\".",
                            spec.modulus,
                            prev,
                            o,
                        ));
                    }
                    if o + 1 < b.datums.len() {
                        let next = b.datums[o + 1][0].as_i32();
                        if next % spec.modulus != 0 {
                            return Err(factor_err(
                                "The new modulus %d is not a factor of %d, the modulus of existing partition \"%s\".",
                                spec.modulus,
                                next,
                                o + 1,
                            ));
                        }
                    }
                }
                let greatest = b.indexes.len() as i32;
                let mut rem = spec.remainder;
                if rem >= greatest {
                    rem %= greatest;
                }
                loop {
                    if b.indexes[rem as usize] != -1 {
                        with = Some(b.indexes[rem as usize]);
                        overlap_location = spec.location.0;
                        break;
                    }
                    rem += spec.modulus;
                    if rem >= greatest {
                        break;
                    }
                }
            }
        }
        b'l' => {
            if let Some(b) = bi {
                for val in &spec.listdatums {
                    overlap_location = val.location.0;
                    match &val.value {
                        Some(v) => {
                            let (off, equal) = list_bsearch(key, b, v)?;
                            if off >= 0 && equal {
                                with = Some(b.indexes[off as usize]);
                                break;
                            }
                        }
                        None if b.accepts_nulls() => {
                            with = Some(b.null_index);
                            break;
                        }
                        None => {}
                    }
                }
            }
        }
        _ => {
            let lower = make_rbound(0, &spec.lowerdatums, true);
            let upper = make_rbound(0, &spec.upperdatums, false);
            let c = rbound_cmp(key, &lower.datums, &lower.kind, true, &upper)?;
            if c > 0 {
                let d = &spec.lowerdatums[c as usize - 1];
                return Err(ps.pos(
                    error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "empty range bound specified for partition \"%s\"", relname
                    )
                    .detail(
                        "Specified lower bound %s is greater than or equal to upper bound %s.",
                        errors::args![
                            range_bound_string(cat, ctx, &spec.lowerdatums),
                            range_bound_string(cat, ctx, &spec.upperdatums)
                        ],
                    ),
                    d.location.0,
                ));
            }
            if let Some(b) = bi {
                let (off, cmpval) = range_bsearch(key, b, &lower)?;
                let next = (off + 1) as usize;
                if b.indexes[next] < 0 {
                    if next < b.datums.len() {
                        let is_lower = b.indexes[next] == -1;
                        let c = rbound_cmp(key, &b.datums[next], &b.kind[next], is_lower, &upper)?;
                        if c < 0 {
                            let d = &spec.upperdatums[c.unsigned_abs() as usize - 1];
                            overlap_location = d.location.0;
                            with = Some(b.indexes[next + 1]);
                        }
                    }
                } else {
                    let d = if cmpval == 0 {
                        &spec.lowerdatums[0]
                    } else {
                        &spec.lowerdatums[cmpval.unsigned_abs() as usize - 1]
                    };
                    overlap_location = d.location.0;
                    with = Some(b.indexes[next]);
                }
            }
        }
    }
    if let Some(w) = with {
        return Err(ps.pos(
            error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "partition \"%s\" would overlap partition \"%s\"",
                relname,
                name(desc.oids[w as usize])
            ),
            overlap_location,
        ));
    }
    Ok(())
}

// --- partition constraints ---

fn and(mut l: Vec<Expr>) -> Expr {
    if l.len() == 1 {
        return l.pop().unwrap();
    }
    Expr::Bool(BoolExpr {
        boolop: BoolExprType::And,
        args: l,
        location: Loc(-1),
    })
}

fn bool_expr(op: BoolExprType, args: Vec<Expr>) -> Expr {
    Expr::Bool(BoolExpr {
        boolop: op,
        args,
        location: Loc(-1),
    })
}

/// `make_ands_explicit`.
pub(crate) fn ands_explicit(l: Vec<Expr>) -> Expr {
    if l.is_empty() {
        return bool_const(true);
    }
    and(l)
}

fn bool_const(v: bool) -> Expr {
    Expr::Const(Const {
        consttype: BOOLOID,
        consttypmod: -1,
        constcollid: 0,
        constlen: 1,
        value: Some(Datum::from_bool(v)),
        location: Loc(-1),
    })
}

fn null_test(arg: Expr, t: NullTestType) -> Expr {
    Expr::NullTest(NullTest {
        arg: Box::new(arg),
        nulltesttype: t,
        argisrow: false,
        location: Loc(-1),
    })
}

fn key_expr(k: &KeyCol) -> Expr {
    match &k.expr {
        Some(e) => e.clone(),
        None => var(1, k.attnum, k.typid, k.typmod, k.typcoll),
    }
}

fn is_polymorphic(t: Oid) -> bool {
    matches!(
        t,
        2283 | 2277 | 2776 | 3500 | 3831 | 4537 | 5077 | 5078 | 5079 | 5080 | 4538
    )
}

/// `get_partition_operator` + the relabel decision.
fn partition_op(cat: &CatalogSnapshot, k: &KeyCol, strategy: i16) -> Result<(Oid, bool)> {
    let op = cat
        .amop(k.opfamily, k.opcintype, k.opcintype, strategy)
        .map(|a| a.amopopr)
        .ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "missing operator %d(%u,%u) in partition opfamily %u",
                strategy as i32,
                k.opcintype,
                k.opcintype,
                k.opfamily
            )
        })?;
    let relabel = k.typid != k.opcintype && k.opcintype != 2249 && !is_polymorphic(k.opcintype);
    Ok((op, relabel))
}

fn op_clause(cat: &CatalogSnapshot, opno: Oid, a: Expr, b: Expr, inputcollid: Oid) -> Expr {
    Expr::Op(OpExpr {
        kind: OpKind::Op,
        opno,
        opfuncid: cat.oper(opno).map_or(0, |o| o.oprcode),
        opresulttype: BOOLOID,
        opretset: false,
        opcollid: 0,
        inputcollid,
        args: vec![a, b],
        location: Loc(-1),
    })
}

/// `make_partition_op_expr`; `arg2` is the list of values for LIST.
fn partition_op_expr(
    cat: &CatalogSnapshot,
    key: &PartKey,
    keynum: usize,
    strategy: i16,
    arg1: Expr,
    arg2: Vec<Expr>,
) -> Result<Expr> {
    let k = &key.cols[keynum];
    let (op, relabel) = partition_op(cat, k, strategy)?;
    let arg1 = if !matches!(arg1, Expr::Const(_)) && (relabel || k.collation != k.typcoll) {
        Expr::Relabel(RelabelType {
            arg: Box::new(arg1),
            resulttype: k.opcintype,
            resulttypmod: -1,
            resultcollid: k.collation,
            relabelformat: CoercionForm::ExplicitCast,
            location: Loc(-1),
        })
    } else {
        arg1
    };
    if key.strategy == b'l' {
        let is_array =
            cat.element_type(k.typid) != 0 && cat.typ(k.typid).is_some_and(|t| t.typlen == -1);
        if arg2.len() > 1 && !is_array {
            let arr = Expr::Array(ArrayExpr {
                array_typeid: cat.typ(k.typid).map_or(0, |t| t.typarray),
                array_collid: k.typcoll,
                element_typeid: k.typid,
                elements: arg2,
                multidims: false,
                location: Loc(-1),
                list_start: Loc(-1),
                list_end: Loc(-1),
            });
            return Ok(Expr::ScalarArrayOp(ScalarArrayOpExpr {
                opno: op,
                opfuncid: cat.oper(op).map_or(0, |o| o.oprcode),
                use_or: true,
                inputcollid: k.collation,
                args: vec![arg1, arr],
                location: Loc(-1),
            }));
        }
        let mut ops: Vec<Expr> = arg2
            .into_iter()
            .map(|e| op_clause(cat, op, arg1.clone(), e, k.collation))
            .collect();
        return Ok(if ops.len() > 1 {
            bool_expr(BoolExprType::Or, ops)
        } else {
            ops.pop().unwrap()
        });
    }
    let arg2 = arg2.into_iter().next().unwrap();
    Ok(op_clause(cat, op, arg1, arg2, k.collation))
}

/// `get_qual_for_hash`.
fn qual_for_hash(parent: Oid, key: &PartKey, spec: &PartitionBoundSpec) -> Vec<Expr> {
    let c = |t: Oid, v: Datum| {
        Expr::Const(Const {
            consttype: t,
            consttypmod: -1,
            constcollid: 0,
            constlen: 4,
            value: Some(v),
            location: Loc(-1),
        })
    };
    let mut args = vec![
        c(OIDOID, Datum::from_oid(parent)),
        c(INT4OID, Datum::from_i32(spec.modulus)),
        c(INT4OID, Datum::from_i32(spec.remainder)),
    ];
    args.extend(key.cols.iter().map(key_expr));
    vec![Expr::Func(FuncExpr {
        syn: Default::default(),
        funcid: F_SATISFIES_HASH_PARTITION,
        funcresulttype: BOOLOID,
        funcretset: false,
        funcvariadic: false,
        funcformat: CoercionForm::ExplicitCall,
        funccollid: 0,
        inputcollid: 0,
        args,
        location: Loc(-1),
    })]
}

/// `get_qual_for_list`.
fn qual_for_list(
    cat: &CatalogSnapshot,
    parent: Oid,
    key: &PartKey,
    spec: &PartitionBoundSpec,
) -> Result<Vec<Expr>> {
    let k = &key.cols[0];
    let keycol = key_expr(k);
    let mut elems: Vec<Expr> = Vec::new();
    let mut has_null = false;
    if spec.is_default {
        let desc = part_desc_with_detached(cat, key, parent)?;
        let (mut nd, b) = (0, desc.bounds.as_ref());
        if let Some(b) = b {
            nd = b.datums.len();
            has_null = b.accepts_nulls();
        }
        if nd == 0 && !has_null {
            return Ok(Vec::new());
        }
        for i in 0..nd {
            elems.push(Expr::Const(Const {
                consttype: k.typid,
                consttypmod: k.typmod,
                constcollid: k.typcoll,
                constlen: k.typlen,
                value: Some(b.unwrap().datums[i][0].clone()),
                location: Loc(-1),
            }));
        }
    } else {
        for c in &spec.listdatums {
            if c.value.is_none() {
                has_null = true;
            } else {
                elems.push(Expr::Const(c.clone()));
            }
        }
    }
    let opexpr = if elems.is_empty() {
        None
    } else {
        Some(partition_op_expr(cat, key, 0, 3, keycol.clone(), elems)?)
    };
    let mut result = if !has_null {
        let nt = null_test(keycol, NullTestType::IsNotNull);
        match opexpr {
            Some(o) => vec![nt, o],
            None => vec![nt],
        }
    } else {
        let nt = null_test(keycol, NullTestType::IsNull);
        match opexpr {
            Some(o) => vec![bool_expr(BoolExprType::Or, vec![nt, o])],
            None => vec![nt],
        }
    };
    if spec.is_default {
        result = vec![bool_expr(BoolExprType::Not, vec![ands_explicit(result)])];
    }
    Ok(result)
}

/// `get_range_nulltest`.
fn range_nulltest(key: &PartKey) -> Vec<Expr> {
    key.cols
        .iter()
        .map(|k| null_test(key_expr(k), NullTestType::IsNotNull))
        .collect()
}

/// `get_qual_for_range`.
fn qual_for_range(
    cat: &CatalogSnapshot,
    parent: Oid,
    key: &PartKey,
    spec: &PartitionBoundSpec,
    for_default: bool,
) -> Result<Vec<Expr>> {
    if spec.is_default {
        let desc = part_desc_with_detached(cat, key, parent)?;
        let mut or_args = Vec::new();
        for &p in &desc.oids {
            let b = bound_of(cat, p)?;
            if !b.is_default {
                let q = qual_for_range(cat, parent, key, &b, true)?;
                or_args.push(and(q));
            }
        }
        if or_args.is_empty() {
            return Ok(Vec::new());
        }
        let mut other = range_nulltest(key);
        other.push(if or_args.len() > 1 {
            bool_expr(BoolExprType::Or, or_args)
        } else {
            or_args.pop().unwrap()
        });
        let other = bool_expr(BoolExprType::And, other);
        return Ok(vec![bool_expr(BoolExprType::Not, vec![other])]);
    }
    let n = key.cols.len();
    let mut result = if for_default {
        Vec::new()
    } else {
        range_nulltest(key)
    };
    let konst = |d: &PartitionRangeDatum| d.value.clone().map(Expr::Const);
    // Leading columns whose lower and upper bounds are equal: `col = val`.
    let mut i = 0;
    while i < n {
        let (l, u) = (&spec.lowerdatums[i], &spec.upperdatums[i]);
        let (Some(lv), Some(uv)) = (&l.value, &u.value) else {
            break;
        };
        if cmp(
            &key.cols[i],
            lv.value.as_ref().unwrap(),
            uv.value.as_ref().unwrap(),
        )? != 0
        {
            break;
        }
        if i == n - 1 {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "invalid range bound specification"
            ));
        }
        result.push(partition_op_expr(
            cat,
            key,
            i,
            3,
            key_expr(&key.cols[i]),
            vec![Expr::Const(lv.clone())],
        )?);
        i += 1;
    }
    let num_or_arms = n - i;
    let (mut lower_arms, mut upper_arms) = (Vec::new(), Vec::new());
    let (mut need_lower, mut need_upper) = (true, true);
    let mut current = 0;
    while current < num_or_arms {
        let (mut largs, mut uargs) = (Vec::new(), Vec::new());
        for j in i..n {
            let ldatum = &spec.lowerdatums[j];
            let udatum = &spec.upperdatums[j];
            let lnext = spec.lowerdatums.get(j + 1);
            let unext = spec.upperdatums.get(j + 1);
            let keycol = key_expr(&key.cols[j]);
            let (lower_val, upper_val) = (konst(ldatum), konst(udatum));
            if need_lower && let Some(lv) = &lower_val {
                let strategy = if j - i < current {
                    3
                } else if j == n - 1 || lnext.is_some_and(|d| d.kind == RANGE_MINVALUE) {
                    4
                } else {
                    5
                };
                largs.push(partition_op_expr(
                    cat,
                    key,
                    j,
                    strategy,
                    keycol.clone(),
                    vec![lv.clone()],
                )?);
            }
            if need_upper && let Some(uv) = &upper_val {
                let strategy = if j - i < current {
                    3
                } else if unext.is_some_and(|d| d.kind == RANGE_MAXVALUE) {
                    2
                } else {
                    1
                };
                uargs.push(partition_op_expr(
                    cat,
                    key,
                    j,
                    strategy,
                    keycol.clone(),
                    vec![uv.clone()],
                )?);
            }
            if j + 1 - i > current {
                if lower_val.is_none() || lnext.is_none_or(|d| d.kind != RANGE_VALUE) {
                    need_lower = false;
                }
                if upper_val.is_none() || unext.is_none_or(|d| d.kind != RANGE_VALUE) {
                    need_upper = false;
                }
                break;
            }
        }
        if !largs.is_empty() {
            lower_arms.push(and(largs));
        }
        if !uargs.is_empty() {
            upper_arms.push(and(uargs));
        }
        if !need_lower && !need_upper {
            break;
        }
        current += 1;
    }
    for mut arms in [lower_arms, upper_arms] {
        if !arms.is_empty() {
            result.push(if arms.len() > 1 {
                bool_expr(BoolExprType::Or, arms)
            } else {
                arms.pop().unwrap()
            });
        }
    }
    if result.is_empty() {
        result = if for_default {
            range_nulltest(key)
        } else {
            vec![bool_const(true)]
        };
    }
    Ok(result)
}

/// `get_qual_from_partbound`: the constraint `spec` puts on a partition
/// of `parent`, over the parent's columns (Vars of table 1).
pub(crate) fn qual_from_bound(
    cat: &CatalogSnapshot,
    parent: Oid,
    key: &PartKey,
    spec: &PartitionBoundSpec,
) -> Result<Vec<Expr>> {
    match key.strategy {
        b'h' => Ok(qual_for_hash(parent, key, spec)),
        b'l' => qual_for_list(cat, parent, key, spec),
        _ => qual_for_range(cat, parent, key, spec, false),
    }
}

/// `map_partition_varattnos`: Vars of table 1 over `from`'s columns, over
/// `to`'s (by name).
pub(crate) fn map_vars(cat: &CatalogSnapshot, e: &mut Expr, from: Oid, to: Oid) -> Result<()> {
    if from == to {
        return Ok(());
    }
    let map = crate::plan::inherit::translation(cat, from, to)?;
    fn walk(e: &mut Expr, map: &[i16]) {
        if let Expr::Var(v) = e
            && v.varno == 1
            && v.varlevelsup == 0
            && v.varattno > 0
        {
            v.varattno = map[v.varattno as usize - 1];
        }
        for c in e.children_mut() {
            walk(c, map);
        }
    }
    walk(e, &map);
    Ok(())
}

/// `generate_partition_qual`: a partition's whole constraint (its
/// ancestors' too), over its own columns; empty if not a partition.
pub(crate) fn partition_qual(cat: &CatalogSnapshot, relid: Oid) -> Result<Vec<Expr>> {
    // partitioned-index partitions have no relpartbound, so no qual
    if cat
        .rel(relid)
        .is_some_and(|r| matches!(r.relkind, b'i' | b'I'))
    {
        return Ok(Vec::new());
    }
    let Some(parent) = cat.partition_parent(relid) else {
        return Ok(Vec::new());
    };
    let key = part_key(cat, parent)?;
    let spec = bound_of(cat, relid)?;
    let mine = qual_from_bound(cat, parent, &key, &spec)?;
    let mut result = if cat.rel(parent).is_some_and(|r| r.relispartition) {
        partition_qual(cat, parent)?
    } else {
        Vec::new()
    };
    result.extend(mine);
    for e in &mut result {
        map_vars(cat, e, parent, relid)?;
    }
    Ok(result)
}

/// `satisfies_hash_partition(parent, modulus, remainder, values...)`.
// matches src/backend/partitioning/partbounds.c satisfies_hash_partition
pub(crate) fn satisfies_hash(
    fx: &crate::exec::funcs::FnCx,
    args: &[Option<Datum>],
) -> Result<Option<Datum>> {
    let cat = fx.io.cat;
    let (Some(p), Some(m), Some(r)) = (&args[0], &args[1], &args[2]) else {
        return Ok(Some(Datum::from_bool(false)));
    };
    let (m, r) = (m.as_i32(), r.as_i32());
    if m <= 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "modulus for hash partition must be an integer value greater than zero"
        ));
    }
    if r < 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "remainder for hash partition must be an integer value greater than or equal to zero"
        ));
    }
    if r >= m {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "remainder for hash partition must be less than modulus"
        ));
    }
    let relid = p.as_oid();
    let Some(rel) = cat.rel(relid) else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "could not open relation with OID %u", relid
        ));
    };
    if rel.relkind != b'p'
        || cat
            .partitioned_table(relid)
            .is_none_or(|p| p.partstrat != b'h')
    {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "\"%s\" is not a hash partitioned table", &rel.relname
        ));
    }
    let key = part_key(cat, relid)?;
    let mismatch = |j: usize, want: Oid, got: Oid, quote: bool| {
        let (w, g) = (
            crate::analyze::format_type_be(cat, fx.io.sp, want),
            crate::analyze::format_type_be(cat, fx.io.sp, got),
        );
        if quote {
            error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "column %d of the partition key has type \"%s\", but supplied value is of type \"%s\"",
                j as i32 + 1,
                w,
                g
            )
        } else {
            error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "column %d of the partition key has type %s, but supplied value is of type %s",
                j as i32 + 1,
                w,
                g
            )
        }
    };
    let count = |n: usize| {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "number of partitioning columns (%d) does not match number of partition keys provided (%d)",
            key.cols.len() as i32,
            n as i32
        )
    };
    let (key, vals) = if fx.variadic {
        let Some(arr) = &args[3] else {
            return Ok(Some(Datum::from_bool(false)));
        };
        let et = types::array::elemtype(arr.as_bytes());
        if let Some(j) = key.cols.iter().position(|c| c.typid != et) {
            return Err(mismatch(j, key.cols[j].typid, et, true));
        }
        let e = crate::exec::typeio::elem_info(cat, et)?;
        let items = types::array::Array::decode(arr.as_bytes(), &e)?.items;
        if items.len() != key.cols.len() {
            return Err(count(items.len()));
        }
        (key, items)
    } else {
        let vals = args[3..].to_vec();
        if vals.len() != key.cols.len() {
            return Err(count(vals.len()));
        }
        for (j, c) in key.cols.iter().enumerate() {
            let t = fx.argtypes[j + 3];
            if t != c.typid && !cat.is_binary_coercible(t, c.typid) {
                return Err(mismatch(j, c.typid, t, false));
            }
        }
        (key, vals)
    };
    // a user hash function needs an executor context: build one from the
    // calling statement's (as fmgr would call it with the caller's state)
    let h = match fx.io.env.filter(|e| e.snapshot.is_some()) {
        Some(env) if key.cols.iter().any(|k| k.user_hash.is_some()) => {
            let io = crate::exec::typeio::IoCx {
                cat,
                sp: fx.io.sp,
                cfg: fx.io.cfg,
                dt: fx.io.dt,
                env: Some(env),
            };
            // context-free is fine: an empty query reads no tables
            let planned = crate::plan::plan(cat, &crate::analyze::empty_query(CmdType::Select))?;
            let cx = crate::exec::ExecCx::new(
                env.xact.cluster(),
                env.xact,
                env.snapshot.unwrap(),
                io,
                env.cancel,
                &planned,
            );
            hash_value(&key, Some(&cx), &vals)?
        }
        _ => hash_value(&key, None, &vals)?,
    };
    Ok(Some(Datum::from_bool(h % m as u64 == r as u64)))
}

// --- tuple routing ---

/// One partitioned table on the way to a leaf (`PartitionDispatchData`).
pub(crate) struct Dispatch {
    pub relid: Oid,
    key: PartKey,
    desc: PartDesc,
    /// The key expressions over this table's row (columns by attnum - 1).
    exprs: Vec<Option<ExprState>>,
    /// Per partition: that partition's attnum of each of this table's
    /// columns.
    maps: Vec<Vec<i16>>,
}

/// Where rows inserted into a partitioned table go (`PartitionTupleRouting`).
pub(crate) struct Router {
    levels: std::collections::HashMap<Oid, Dispatch>,
    root: Oid,
    /// The partitions rows reached so far (locked).
    opened: std::cell::RefCell<std::collections::HashSet<Oid>>,
    /// The committed catalogs a lock took up, if they changed meanwhile
    /// ([`crate::Session::accepted_catalog`]); with the default
    /// partitions' constraints compiled from them.
    fresh: std::cell::RefCell<Option<Fresh>>,
    /// Rows may go to a foreign partition whose wrapper writes (INSERT,
    /// not COPY).
    foreign_ok: bool,
    /// The levels whose key expressions passed the EXECUTE check
    /// (`FormPartitionKeyDatum` compiles them at the first row).
    keys_checked: std::cell::RefCell<std::collections::HashSet<Oid>>,
}

struct Fresh {
    cat: std::sync::Arc<CatalogSnapshot>,
    checks: std::collections::HashMap<Oid, Option<ExprState>>,
}

impl Router {
    pub(crate) fn new(cat: &CatalogSnapshot, root: Oid) -> Result<Router> {
        let mut r = Router {
            levels: Default::default(),
            root,
            opened: Default::default(),
            fresh: Default::default(),
            foreign_ok: false,
            keys_checked: Default::default(),
        };
        r.add(cat, root)?;
        Ok(r)
    }

    /// A router for INSERT: foreign partitions take rows through their
    /// wrapper (`BeginForeignInsert`).
    pub(crate) fn for_insert(cat: &CatalogSnapshot, root: Oid) -> Result<Router> {
        let mut r = Router::new(cat, root)?;
        r.foreign_ok = true;
        Ok(r)
    }

    /// `ExecInitPartitionInfo` / `ExecInitPartitionDispatchInfo`: the
    /// first row reaching partition `p` opens it with RowExclusiveLock (a
    /// leaf's indexes too, `ExecOpenIndices`). The routing keeps the
    /// partition descriptors it started with (stock's
    /// `PartitionDirectory`), but a leaf changed by DDL committed before
    /// its lock was granted is the one the committed catalogs show: a
    /// statement that wrote nothing yet starts over (the lock asks for
    /// it, [`crate::Session::accept_invalidations`]).
    fn open(&self, cx: &crate::exec::ExecCx, p: Oid, leaf: bool) -> Result<()> {
        if self.opened.borrow().contains(&p) {
            return Ok(());
        }
        let cat = cx.io.cat;
        let mut rels = vec![p];
        if leaf && cat.rel(p).is_some_and(|r| r.relhasindex) {
            rels.extend(cat.indexes_of(p).map(|i| i.indexrelid));
        }
        for r in rels {
            (cx.xact).lock_relation(cat.db.oid, r, storage::lmgr::ROW_EXCLUSIVE)?;
        }
        if cat.rel(p).is_some_and(|r| r.relpersistence == b't') {
            cx.xact.note_temp_access();
        }
        self.opened.borrow_mut().insert(p);
        let now = (cx.io.env).and_then(|env| env.session.accepted_catalog(cat));
        if let Some(now) = now
            && !(self.fresh.borrow().as_ref()).is_some_and(|f| std::sync::Arc::ptr_eq(&f.cat, &now))
        {
            *self.fresh.borrow_mut() = Some(Fresh {
                cat: now,
                checks: Default::default(),
            });
        }
        if leaf && let Some(f) = &*self.fresh.borrow() {
            let now = &*f.cat;
            if now.rel(p).is_none() {
                // relation.c relation_open
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "could not open relation with OID %u", p
                ));
            }
            // ponytail: no mid-statement catalog swap; a leaf changed by
            // the DDL waited for (TRUNCATE, new index, constraint, trigger)
            // after the statement wrote rows fails it instead of being
            // written with stale catalogs.
            if crate::rel_changed(cat, now, p) {
                return Err(error!(
                    sqlstate::T_R_SERIALIZATION_FAILURE,
                    "could not serialize access due to concurrent update"
                ));
            }
        }
        Ok(())
    }

    /// `ExecFindPartition`'s check of the default partition `p`'s
    /// constraint (`row` in its columns), which partitions attached
    /// since the routing's descriptors were read may have narrowed.
    fn default_ok(&self, cx: &crate::exec::ExecCx, p: Oid, row: &Row) -> Result<bool> {
        let mut fresh = self.fresh.borrow_mut();
        let Some(f) = fresh.as_mut() else {
            return Ok(true);
        };
        if !f.checks.contains_key(&p) {
            let c = partition_check(&f.cat, p)?;
            f.checks.insert(p, c);
        }
        match &f.checks[&p] {
            Some(c) => Ok(c.eval(row, cx, None)?.is_none_or(|v| v.as_bool())),
            None => Ok(true),
        }
    }

    fn add(&mut self, cat: &CatalogSnapshot, relid: Oid) -> Result<()> {
        let key = part_key(cat, relid)?;
        let desc = part_desc(cat, &key, relid)?;
        let layout: Layout = cat
            .columns(relid)
            .iter()
            .enumerate()
            .map(|(i, a)| ((1, a.attnum), i))
            .collect();
        let exprs = key
            .cols
            .iter()
            .map(|k| {
                k.expr
                    .as_ref()
                    .map(|e| compile(cat, e, &layout))
                    .transpose()
            })
            .collect::<Result<_>>()?;
        let maps = desc
            .oids
            .iter()
            .map(|&p| crate::plan::inherit::translation(cat, relid, p))
            .collect::<Result<_>>()?;
        let subs: Vec<Oid> = (desc.oids.iter().zip(&desc.is_leaf))
            .filter(|(_, l)| !**l)
            .map(|(o, _)| *o)
            .collect();
        self.levels.insert(
            relid,
            Dispatch {
                relid,
                key,
                desc,
                exprs,
                maps,
            },
        );
        for s in subs {
            self.add(cat, s)?;
        }
        Ok(())
    }

    /// `ExecFindPartition`: the leaf for `row` (in the root's columns) and
    /// the row in the leaf's columns.
    pub(crate) fn route(&self, cx: &crate::exec::ExecCx, row: &Row) -> Result<(Oid, Row)> {
        let cat = cx.io.cat;
        let mut rel = self.root;
        let mut row = row.clone();
        loop {
            let d = &self.levels[&rel];
            if let Some(env) = cx.io.env
                && !self.keys_checked.borrow().contains(&rel)
            {
                for e in d.key.cols.iter().filter_map(|k| k.expr.as_ref()) {
                    crate::aclchk::check_expr_funcs(cat, env.role, env.superuser, e)?;
                }
                self.keys_checked.borrow_mut().insert(rel);
            }
            let vals: Vec<Option<Datum>> = (d.key.cols.iter().zip(&d.exprs))
                .map(|(k, e)| match e {
                    Some(e) => e.eval(&row, cx, None),
                    None => Ok(row[k.attnum as usize - 1].clone()),
                })
                .collect::<Result<_>>()?;
            let Some(i) = partition_for(&d.key, &d.desc, Some(cx), &vals)? else {
                return Err(no_partition(cx, d, &vals));
            };
            let p = d.desc.oids[i];
            self.open(cx, p, d.desc.is_leaf[i])?;
            // ExecInitPartitionInfo: CheckValidResultRel(leaf, CMD_INSERT)
            if d.desc.is_leaf[i]
                && cat.rel(p).is_some_and(|r| r.relkind == b'f')
                && !(self.foreign_ok
                    && crate::fdw::routine_by_relid(cat, p).is_ok_and(|r| r.can_modify()))
            {
                return Err(crate::fdw::result_rel_error(
                    cat,
                    p,
                    crate::nodes::CmdType::Insert,
                ));
            }
            let natts = cat.columns(p).len();
            let mut out: Row = vec![None; natts];
            for (j, &m) in d.maps[i].iter().enumerate() {
                if m > 0 {
                    out[m as usize - 1] = row[j].clone();
                }
            }
            // matches src/backend/executor/execPartition.c ExecFindPartition
            if d.desc.default_oid() == Some(p) && !self.default_ok(cx, p, &out)? {
                let rel = cat.rel(p).unwrap();
                let attrs = cat.columns(p);
                return Err(crate::exec::modify::partition_error(cx, rel, attrs, &out)?);
            }
            if d.desc.is_leaf[i] {
                return Ok((p, out));
            }
            rel = p;
            row = out;
        }
    }
}

/// The routing error with `ExecBuildSlotPartitionKeyDescription`'s detail.
fn no_partition(cx: &crate::exec::ExecCx, d: &Dispatch, vals: &[Option<Datum>]) -> PgError {
    let cat = cx.io.cat;
    let rel = cat.rel(d.relid).unwrap();
    let cols = crate::ruleutils::partkey_columns(&cx.io, d.relid);
    let vs: Vec<String> = (d.key.cols.iter().zip(vals))
        .map(|(k, v)| match v {
            None => "null".to_string(),
            Some(v) => {
                let s = crate::exec::typeio::output(&cx.io, k.typid, v).unwrap_or_default();
                crate::exec::modify::clip64(s)
            }
        })
        .collect();
    let mut e = error!(
        sqlstate::CHECK_VIOLATION,
        "no partition of relation \"%s\" found for row", &rel.relname
    );
    // Shown only to who may read the key columns (or the table).
    let shown = match &cx.io.env {
        Some(env) if !env.superuser => {
            let any = catalog::MaskHow::Any;
            cat.pg_class_aclmask(d.relid, env.role, catalog::ACL_SELECT, any) != 0
                || d.key.cols.iter().all(|k| {
                    k.attnum != 0
                        && cat.pg_attribute_aclcheck(
                            d.relid,
                            k.attnum,
                            env.role,
                            catalog::ACL_SELECT,
                        )
                })
        }
        _ => true,
    };
    if shown {
        e = e.detail(
            "Partition key of the failing row contains %s.",
            errors::args![format!("({cols}) = ({})", vs.join(", "))],
        );
    }
    e.schema = cat.namespace(rel.relnamespace).map(|n| n.nspname.clone());
    e.table = Some(rel.relname.clone());
    e
}

/// `ExecPartitionCheck` for a partition written directly: its compiled
/// constraint, `None` if it isn't a partition.
pub(crate) fn partition_check(cat: &CatalogSnapshot, relid: Oid) -> Result<Option<ExprState>> {
    partition_check_expr(cat, relid)?
        .map(|(e, layout)| compile(cat, &e, &layout))
        .transpose()
}

/// [`partition_check`] as the executor builds it (`ExecPartitionCheck`),
/// with the EXECUTE check of the functions it calls.
pub(crate) fn partition_check_as(
    cx: &crate::exec::ExecCx,
    relid: Oid,
) -> Result<Option<ExprState>> {
    partition_check_expr(cx.io.cat, relid)?
        .map(|(e, layout)| crate::exec::expr::compile_checked(cx, &e, &layout))
        .transpose()
}

fn partition_check_expr(cat: &CatalogSnapshot, relid: Oid) -> Result<Option<(Expr, Layout)>> {
    let q = partition_qual(cat, relid)?;
    if q.is_empty() {
        return Ok(None);
    }
    let layout: Layout = cat
        .columns(relid)
        .iter()
        .enumerate()
        .map(|(i, a)| ((1, a.attnum), i))
        .collect();
    Ok(Some((ands_explicit(q), layout)))
}

/// `PartitionMap` (partbounds.c): per partition of one join input, its
/// merged partition.
struct PartMap {
    merged_indexes: Vec<i32>,
    merged: Vec<bool>,
    /// A remapped partition's merged index before (`did_remapping`: any).
    old_indexes: Vec<i32>,
}

impl PartMap {
    fn new(n: usize) -> PartMap {
        PartMap {
            merged_indexes: vec![-1; n],
            merged: vec![false; n],
            old_indexes: vec![-1; n],
        }
    }
}

// matches src/backend/partitioning/partbounds.c merge_matching_partitions
fn merge_matching(o: &mut PartMap, i: &mut PartMap, oi: usize, ii: usize, next: &mut i32) -> i32 {
    let (om, im) = (o.merged_indexes[oi], i.merged_indexes[ii]);
    let (omd, imd) = (o.merged[oi], i.merged[ii]);
    if om >= 0 && im >= 0 {
        if om == im {
            return om;
        }
        if !omd && !imd {
            if om < im {
                o.merged[oi] = true;
                i.merged_indexes[ii] = om;
                i.merged[ii] = true;
                i.old_indexes[ii] = im;
                return om;
            }
            i.merged[ii] = true;
            o.merged_indexes[oi] = im;
            o.merged[oi] = true;
            o.old_indexes[oi] = om;
            return im;
        }
        return -1;
    }
    if om == -1 && im == -1 {
        let m = *next;
        o.merged_indexes[oi] = m;
        o.merged[oi] = true;
        i.merged_indexes[ii] = m;
        i.merged[ii] = true;
        *next += 1;
        return m;
    }
    if om >= 0 && !o.merged[oi] {
        i.merged_indexes[ii] = om;
        i.merged[ii] = true;
        o.merged[oi] = true;
        return om;
    }
    if im >= 0 && !i.merged[ii] {
        o.merged_indexes[oi] = im;
        o.merged[oi] = true;
        i.merged[ii] = true;
        return im;
    }
    -1
}

// matches partbounds.c merge_partition_with_dummy
fn merge_with_dummy(m: &mut PartMap, idx: usize, next: &mut i32) -> i32 {
    let r = *next;
    m.merged_indexes[idx] = r;
    *next += 1;
    r
}

/// An outer and an inner partition joined (either may be missing).
pub(crate) type PartPair = (Option<usize>, Option<usize>);

/// The join type as `partition_bounds_merge` needs it.
#[derive(Clone, Copy)]
pub(crate) struct MergeJoin {
    /// `IS_OUTER_JOIN` (LEFT, FULL, ANTI).
    pub outer: bool,
    pub full: bool,
}

/// The state of one `partition_bounds_merge` call.
struct Merger {
    o: PartMap,
    i: PartMap,
    next: i32,
    default_index: i32,
    null_index: i32,
    jt: MergeJoin,
    /// The merged bounds so far (`merged_datums`, `merged_kinds`,
    /// `merged_indexes`).
    datums: Vec<Vec<Datum>>,
    kinds: Vec<Vec<i32>>,
    indexes: Vec<i32>,
}

impl Merger {
    // matches partbounds.c process_outer_partition
    fn outer_part(&mut self, ohd: bool, ihd: bool, oi: usize, idef: usize) -> i32 {
        if ihd {
            if ohd {
                return -1;
            }
            let m = merge_matching(&mut self.o, &mut self.i, oi, idef, &mut self.next);
            if m == -1 {
                return -1;
            }
            if self.jt.full && self.default_index == -1 {
                self.default_index = m;
            }
            m
        } else {
            match self.o.merged_indexes[oi] {
                -1 => merge_with_dummy(&mut self.o, oi, &mut self.next),
                m => m,
            }
        }
    }

    // matches partbounds.c process_inner_partition
    fn inner_part(&mut self, ohd: bool, ihd: bool, ii: usize, odef: usize) -> i32 {
        if ohd {
            if ihd {
                return -1;
            }
            let m = merge_matching(&mut self.o, &mut self.i, odef, ii, &mut self.next);
            if m == -1 {
                return -1;
            }
            if self.jt.outer && self.default_index == -1 {
                self.default_index = m;
            }
            m
        } else {
            match self.i.merged_indexes[ii] {
                -1 => merge_with_dummy(&mut self.i, ii, &mut self.next),
                m => m,
            }
        }
    }

    // matches partbounds.c merge_default_partitions
    fn defaults(&mut self, ohd: bool, ihd: bool, odef: usize, idef: usize) {
        if ohd && !ihd {
            if self.jt.outer && self.o.merged_indexes[odef] == -1 {
                self.default_index = merge_with_dummy(&mut self.o, odef, &mut self.next);
            }
        } else if !ohd && ihd {
            if self.jt.full && self.i.merged_indexes[idef] == -1 {
                self.default_index = merge_with_dummy(&mut self.i, idef, &mut self.next);
            }
        } else {
            self.default_index =
                merge_matching(&mut self.o, &mut self.i, odef, idef, &mut self.next);
        }
    }

    /// A merged partition's bound (unless it is the default one).
    fn add(&mut self, m: i32, datum: Vec<Datum>) {
        if m >= 0 && m != self.default_index {
            self.datums.push(datum);
            self.indexes.push(m);
        }
    }

    // matches partbounds.c add_merged_range_bounds
    fn add_range(&mut self, key: &PartKey, m: i32, lb: &RBound, ub: &RBound) -> Result<()> {
        if m < 0 || m == self.default_index {
            return Ok(());
        }
        let higher = match (self.datums.last(), self.kinds.last()) {
            (Some(d), Some(k)) => {
                let prev = RBound {
                    index: 0,
                    datums: d.clone(),
                    kind: k.clone(),
                    lower: false,
                };
                rbound_cmp(key, &lb.datums, &lb.kind, false, &prev)? > 0
            }
            _ => true,
        };
        if higher {
            self.datums.push(lb.datums.clone());
            self.kinds.push(lb.kind.clone());
            self.indexes.push(-1);
        }
        self.datums.push(ub.datums.clone());
        self.kinds.push(ub.kind.clone());
        self.indexes.push(m);
        Ok(())
    }

    /// `fix_merged_indexes` + `generate_matching_part_pairs` +
    /// `build_merged_partition_bounds`: the pairs in merged order and the
    /// merged bounds, whose indexes are positions in the pairs.
    fn finish(mut self, range: bool) -> (Vec<PartPair>, Bounds) {
        let mut new = vec![-1; self.next as usize];
        for map in [&self.o, &self.i] {
            for (k, &old) in map.old_indexes.iter().enumerate() {
                if old >= 0 {
                    new[old as usize] = map.merged_indexes[k];
                }
            }
        }
        for m in &mut self.indexes {
            if *m >= 0 && new[*m as usize] >= 0 {
                *m = new[*m as usize];
            }
        }
        let pairs = self.pairs();
        // (a merged index left unused by remapping: positions shift)
        let mut at = vec![-1; self.next as usize];
        let mut n = 0;
        for (m, slot) in at.iter_mut().enumerate() {
            let used = (self.o.merged_indexes.iter())
                .chain(&self.i.merged_indexes)
                .any(|&x| x == m as i32);
            if used {
                *slot = n;
                n += 1;
            }
        }
        let pos = |m: i32| if m < 0 { -1 } else { at[m as usize] };
        let mut indexes: Vec<i32> = self.indexes.iter().map(|&m| pos(m)).collect();
        if range {
            indexes.push(-1);
        }
        let b = Bounds {
            datums: self.datums,
            kind: self.kinds,
            indexes,
            null_index: pos(self.null_index),
            default_index: pos(self.default_index),
        };
        (pairs, b)
    }

    /// `generate_matching_part_pairs`.
    fn pairs(&self) -> Vec<PartPair> {
        let mut out = vec![(None, None); self.next as usize];
        for (k, &m) in self.o.merged_indexes.iter().enumerate() {
            if m >= 0 {
                out[m as usize].0 = Some(k);
            }
        }
        for (k, &m) in self.i.merged_indexes.iter().enumerate() {
            if m >= 0 {
                out[m as usize].1 = Some(k);
            }
        }
        out.retain(|p| p.0.is_some() || p.1.is_some());
        out
    }
}

/// `get_range_partition`: the next live partition's index and bounds from
/// bound position `pos`.
fn next_range_part(b: &Bounds, live: &[bool], pos: &mut usize) -> Option<(usize, RBound, RBound)> {
    let bound = |p: usize, lower: bool| RBound {
        index: 0,
        datums: b.datums[p].clone(),
        kind: b.kind[p].clone(),
        lower,
    };
    loop {
        if *pos >= b.datums.len() {
            return None;
        }
        let (lb, ub) = (bound(*pos, true), bound(*pos + 1, false));
        let idx = b.indexes[*pos + 1];
        *pos = if *pos + 2 >= b.datums.len() {
            b.datums.len()
        } else if b.indexes[*pos + 2] < 0 {
            *pos + 2
        } else {
            *pos + 1
        };
        if idx >= 0 && live.get(idx as usize).copied().unwrap_or(false) {
            return Some((idx as usize, lb, ub));
        }
    }
}

/// `partition_bounds_merge` (list and range): the pairs of outer and inner
/// partitions (bound order indexes) to join, in merged order; None if
/// partitionwise join can't be done. `olive` / `ilive`: the partitions
/// neither pruned nor empty (`is_dummy_partition`). Also the merged
/// bounds, their indexes positions in the pairs.
pub(crate) fn bounds_merge(
    key: &PartKey,
    ob: &Bounds,
    ib: &Bounds,
    olive: &[bool],
    ilive: &[bool],
    jt: MergeJoin,
) -> Result<Option<(Vec<PartPair>, Bounds)>> {
    let dummy = |live: &[bool], i: i32| i < 0 || !live.get(i as usize).copied().unwrap_or(false);
    let mut m = Merger {
        o: PartMap::new(olive.len()),
        i: PartMap::new(ilive.len()),
        next: 0,
        default_index: -1,
        null_index: -1,
        jt,
        datums: Vec::new(),
        kinds: Vec::new(),
        indexes: Vec::new(),
    };
    let (odef, idef) = (ob.default_index, ib.default_index);
    let ohd = odef != -1 && !dummy(olive, odef);
    let ihd = idef != -1 && !dummy(ilive, idef);
    let (odu, idu) = (odef.max(0) as usize, idef.max(0) as usize);
    match key.strategy {
        b'l' => {
            // matches partbounds.c merge_list_bounds
            let (mut op, mut ip) = (0, 0);
            let (on, inn) = (ob.datums.len(), ib.datums.len());
            while op < on || ip < inn {
                if op < on && dummy(olive, ob.indexes[op]) {
                    op += 1;
                    continue;
                }
                if ip < inn && dummy(ilive, ib.indexes[ip]) {
                    ip += 1;
                    continue;
                }
                let c = if op >= on {
                    1
                } else if ip >= inn {
                    -1
                } else {
                    cmp(&key.cols[0], &ob.datums[op][0], &ib.datums[ip][0])?
                };
                if c == 0 {
                    let (oi, ii) = (ob.indexes[op] as usize, ib.indexes[ip] as usize);
                    let mi = merge_matching(&mut m.o, &mut m.i, oi, ii, &mut m.next);
                    if mi == -1 {
                        return Ok(None);
                    }
                    m.add(mi, ob.datums[op].clone());
                    op += 1;
                    ip += 1;
                } else if c < 0 {
                    let oi = ob.indexes[op] as usize;
                    if ihd || jt.outer {
                        let mi = m.outer_part(ohd, ihd, oi, idu);
                        if mi == -1 {
                            return Ok(None);
                        }
                        m.add(mi, ob.datums[op].clone());
                    }
                    op += 1;
                } else {
                    let ii = ib.indexes[ip] as usize;
                    if ohd || jt.full {
                        let mi = m.inner_part(ohd, ihd, ii, odu);
                        if mi == -1 {
                            return Ok(None);
                        }
                        m.add(mi, ib.datums[ip].clone());
                    }
                    ip += 1;
                }
            }
            // merge_null_partitions
            let onull = ob.null_index != -1 && !dummy(olive, ob.null_index);
            let inull = ib.null_index != -1 && !dummy(ilive, ib.null_index);
            let (on_i, in_i) = (ob.null_index.max(0) as usize, ib.null_index.max(0) as usize);
            let co = onull && m.o.merged_indexes[on_i] == -1;
            let ci = inull && m.i.merged_indexes[in_i] == -1;
            if co && !ci {
                if jt.outer {
                    m.null_index = merge_with_dummy(&mut m.o, on_i, &mut m.next);
                }
            } else if !co && ci {
                if jt.full {
                    m.null_index = merge_with_dummy(&mut m.i, in_i, &mut m.next);
                }
            } else if co && ci && jt.outer {
                m.null_index = merge_matching(&mut m.o, &mut m.i, on_i, in_i, &mut m.next);
            }
        }
        b'r' => {
            // matches partbounds.c merge_range_bounds
            let rcmp = |a: &RBound, b: &RBound| rbound_cmp(key, &a.datums, &a.kind, a.lower, b);
            let (mut opos, mut ipos) = (0, 0);
            let mut o = next_range_part(ob, olive, &mut opos);
            let mut i = next_range_part(ib, ilive, &mut ipos);
            while o.is_some() || i.is_some() {
                let (overlap, lbc, ubc) = match (&o, &i) {
                    (None, _) => (false, 1, 1),
                    (_, None) => (false, -1, -1),
                    // compare_range_partitions
                    (Some((_, olb, oub)), Some((_, ilb, iub))) => {
                        if rcmp(oub, ilb)? < 0 {
                            (false, -1, -1)
                        } else if rcmp(olb, iub)? > 0 {
                            (false, 1, 1)
                        } else {
                            (true, rcmp(olb, ilb)?, rcmp(oub, iub)?)
                        }
                    }
                };
                if overlap {
                    let (oi, olb, oub) = o.take().unwrap();
                    let (ii, ilb, iub) = i.take().unwrap();
                    let mi = merge_matching(&mut m.o, &mut m.i, oi, ii, &mut m.next);
                    if mi == -1 {
                        return Ok(None);
                    }
                    // get_merged_range_bounds
                    let (lb, ub) = match (jt.outer, jt.full) {
                        (false, _) => (
                            if lbc > 0 { &olb } else { &ilb },
                            if ubc < 0 { &oub } else { &iub },
                        ),
                        (true, false) => (&olb, &oub),
                        (true, true) => (
                            if lbc < 0 { &olb } else { &ilb },
                            if ubc > 0 { &oub } else { &iub },
                        ),
                    };
                    m.add_range(key, mi, lb, ub)?;
                    o = next_range_part(ob, olive, &mut opos);
                    i = next_range_part(ib, ilive, &mut ipos);
                    if ubc > 0
                        && let Some(x) = &i
                        && rcmp(&oub, &x.1)? > 0
                    {
                        return Ok(None);
                    }
                    if ubc < 0
                        && let Some(x) = &o
                        && rcmp(&x.1, &iub)? < 0
                    {
                        return Ok(None);
                    }
                    if (ohd && (lbc > 0 || ubc < 0)) || (ihd && (lbc < 0 || ubc > 0)) {
                        return Ok(None);
                    }
                } else if ubc < 0 {
                    let (oi, lb, ub) = o.take().unwrap();
                    if ihd || jt.outer {
                        let mi = m.outer_part(ohd, ihd, oi, idu);
                        if mi == -1 {
                            return Ok(None);
                        }
                        m.add_range(key, mi, &lb, &ub)?;
                    }
                    o = next_range_part(ob, olive, &mut opos);
                } else {
                    let (ii, lb, ub) = i.take().unwrap();
                    if ohd || jt.full {
                        let mi = m.inner_part(ohd, ihd, ii, odu);
                        if mi == -1 {
                            return Ok(None);
                        }
                        m.add_range(key, mi, &lb, &ub)?;
                    }
                    i = next_range_part(ib, ilive, &mut ipos);
                }
            }
        }
        _ => return Ok(None),
    }
    if ohd || ihd {
        m.defaults(ohd, ihd, odu, idu);
    }
    if m.next == 0 {
        return Ok(None);
    }
    Ok(Some(m.finish(key.strategy == b'r')))
}
