//! `pg_restore_relation_stats`, `pg_clear_relation_stats`,
//! `pg_restore_attribute_stats`, `pg_clear_attribute_stats`
//! (src/backend/statistics/stat_utils.c, relation_stats.c,
//! attribute_stats.c). Problems with one statistics kind are WARNINGs and
//! the rest is still stored; the function then returns false.

use crate::exec::funcs::{FnCx, Native};
use crate::exec::typeio;
use catalog::{CatalogSnapshot, PG_STATISTIC_RELID, Tuple};
use errors::{Arg, PgError, Result, Severity, args, error, sqlstate};
use parser::ast::ObjectType;
use std::sync::Arc;
use storage::Oid;
use types::Datum;

pub(crate) const TEXT: Oid = 25;
const INT2: Oid = 21;
pub(crate) const INT4: Oid = 23;
pub(crate) const FLOAT4: Oid = 700;
pub(crate) const FLOAT8: Oid = 701;
pub(crate) const BOOL: Oid = 16;
const FLOAT4_ARRAY: Oid = 1021;
const UNKNOWN: Oid = 705;
pub(crate) const TSVECTOR: Oid = 3614;
pub(crate) const DEFAULT_COLLATION: Oid = 100;
pub(crate) const FLOAT8_LESS_OPERATOR: Oid = 672;

pub(crate) const STATISTIC_KIND_MCV: i16 = 1;
pub(crate) const STATISTIC_KIND_HISTOGRAM: i16 = 2;
pub(crate) const STATISTIC_KIND_CORRELATION: i16 = 3;
pub(crate) const STATISTIC_KIND_MCELEM: i16 = 4;
pub(crate) const STATISTIC_KIND_DECHIST: i16 = 5;
pub(crate) const STATISTIC_KIND_RANGE_LENGTH_HISTOGRAM: i16 = 6;
pub(crate) const STATISTIC_KIND_BOUNDS_HISTOGRAM: i16 = 7;

pub(crate) struct ArgInfo {
    pub name: &'static str,
    pub typ: Oid,
}

pub(crate) const fn ai(name: &'static str, typ: Oid) -> ArgInfo {
    ArgInfo { name, typ }
}

const REL_ARGS: &[ArgInfo] = &[
    ai("schemaname", TEXT),
    ai("relname", TEXT),
    ai("relpages", INT4),
    ai("reltuples", FLOAT4),
    ai("relallvisible", INT4),
    ai("relallfrozen", INT4),
];

const ATT_ARGS: &[ArgInfo] = &[
    ai("schemaname", TEXT),
    ai("relname", TEXT),
    ai("attname", TEXT),
    ai("attnum", INT2),
    ai("inherited", BOOL),
    ai("null_frac", FLOAT4),
    ai("avg_width", INT4),
    ai("n_distinct", FLOAT4),
    ai("most_common_vals", TEXT),
    ai("most_common_freqs", FLOAT4_ARRAY),
    ai("histogram_bounds", TEXT),
    ai("correlation", FLOAT4),
    ai("most_common_elems", TEXT),
    ai("most_common_elem_freqs", FLOAT4_ARRAY),
    ai("elem_count_histogram", FLOAT4_ARRAY),
    ai("range_length_histogram", TEXT),
    ai("range_empty_frac", FLOAT4),
    ai("range_bounds_histogram", TEXT),
];

pub(crate) fn native(prosrc: &str) -> Option<Native> {
    use Native::Scalar;
    Some(match prosrc {
        "pg_restore_relation_stats" => Scalar(|cx, a| restore(cx, a, REL_ARGS, relation_update)),
        "pg_restore_attribute_stats" => Scalar(|cx, a| restore(cx, a, ATT_ARGS, attribute_update)),
        "pg_clear_relation_stats" => Scalar(clear_relation),
        "pg_clear_attribute_stats" => Scalar(clear_attribute),
        _ => return None,
    })
}

type Args = Vec<Option<Datum>>;
type Update = fn(&Ctx, &Args) -> Result<bool>;

/// The session behind a call and what it changes.
pub(crate) struct Ctx<'a, 'b> {
    pub cx: &'a FnCx<'a, 'b>,
    pub env: crate::exec::typeio::Env<'b>,
}

impl<'a, 'b> Ctx<'a, 'b> {
    pub fn new(cx: &'a FnCx<'a, 'b>) -> Result<Self> {
        let env = cx.io.env.ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "function needs a session but has none"
            )
        })?;
        Ok(Ctx { cx, env })
    }

    /// The session's current catalogs (earlier calls of this statement
    /// may have changed them).
    pub fn cat(&self) -> Arc<CatalogSnapshot> {
        (self.env.session.catalog.borrow().clone())
            .unwrap_or_else(|| Arc::new(self.cx.io.cat.clone_snapshot()))
    }

    pub fn set_cat(&self, c: CatalogSnapshot) {
        self.env.session.set_catalog(Arc::new(c));
    }

    pub fn warn(&self, e: PgError) {
        self.env.session.notices.borrow_mut().push(e);
    }

    pub fn warning(&self, id: &'static str, a: Vec<Arg>) {
        self.warn(PgError::new(Severity::Warning, sqlstate::WARNING, id, a));
    }

    pub fn warning_inval(&self, id: &'static str, a: Vec<Arg>) {
        self.warn(PgError::new(
            Severity::Warning,
            sqlstate::INVALID_PARAMETER_VALUE,
            id,
            a,
        ));
    }

    pub fn type_name(&self, t: Oid) -> String {
        crate::analyze::format_type_be(self.cx.io.cat, self.cx.io.sp, t)
    }
}

/// The target relation held open for the length of an import.
pub(crate) struct Held<'a>(&'a crate::Session, Oid);

impl<'a> Held<'a> {
    pub fn new(c: &Ctx<'a, '_>, relid: Oid) -> Held<'a> {
        c.env.session.rels_open.borrow_mut().push(relid);
        Held(c.env.session, relid)
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let mut v = self.0.rels_open.borrow_mut();
        if let Some(i) = v.iter().rposition(|&r| r == self.1) {
            v.remove(i);
        }
    }
}

pub(crate) fn text_of(d: &Datum) -> String {
    String::from_utf8_lossy(d.as_bytes())
        .trim_end_matches('\0')
        .to_string()
}

pub(crate) fn required(args: &Args, info: &[ArgInfo], n: usize) -> Result<()> {
    if args[n].is_none() {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "argument \"%s\" must not be null", info[n].name
        ));
    }
    Ok(())
}

/// `stats_fill_fcinfo_from_arg_pairs`.
pub(crate) fn fill_from_pairs(
    c: &Ctx,
    a: &[Option<Datum>],
    info: &[ArgInfo],
) -> Result<(Args, bool)> {
    let mut out: Args = vec![None; info.len()];
    let (items, types) =
        c.cx.variadic_args(a, 0)?
            .unwrap_or_else(|| (vec![], vec![]));
    let nargs = if c.cx.variadic && a[0].is_none() {
        -1
    } else {
        items.len() as i64
    };
    if nargs % 2 != 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "variadic arguments must be name/value pairs"
        )
        .hint(
            "Provide an even number of variadic arguments that can be divided into pairs.",
            vec![],
        ));
    }
    let mut result = true;
    let mut i = 0;
    while i < items.len() {
        let pos = (i + 1) as i32;
        if items[i].is_none() {
            return Err(error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "name at variadic position %d is null", pos
            ));
        }
        let nt = if types[i] == UNKNOWN { TEXT } else { types[i] };
        if nt != TEXT {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "name at variadic position %d has type %s, expected type %s",
                pos,
                c.type_name(types[i]),
                c.type_name(TEXT)
            ));
        }
        if items[i + 1].is_none() {
            i += 2;
            continue;
        }
        let argname = text_of(items[i].as_ref().unwrap());
        i += 2;
        if argname.eq_ignore_ascii_case("version") {
            continue;
        }
        let Some(n) = info
            .iter()
            .position(|x| x.name.eq_ignore_ascii_case(&argname))
        else {
            c.warning("unrecognized argument name: \"%s\"", args![argname]);
            result = false;
            continue;
        };
        let vt = types[i - 1];
        let vt = if vt == UNKNOWN && info[n].typ == TEXT {
            TEXT
        } else {
            vt
        };
        if vt != info[n].typ {
            c.warning(
                "argument \"%s\" has type %s, expected type %s",
                args![argname, c.type_name(types[i - 1]), c.type_name(info[n].typ)],
            );
            result = false;
            continue;
        }
        out[n] = items[i - 1].clone();
    }
    Ok((out, result))
}

pub(crate) fn restore(
    cx: &FnCx,
    a: &[Option<Datum>],
    info: &[ArgInfo],
    upd: Update,
) -> Result<Option<Datum>> {
    let c = Ctx::new(cx)?;
    let (args, mut result) = fill_from_pairs(&c, a, info)?;
    if !upd(&c, &args)? {
        result = false;
    }
    Ok(Some(Datum::from_bool(result)))
}

/// `RangeVarGetRelidExtended(..., RangeVarCallbackForStats)`: the
/// relation named, after the checks that it may be changed.
pub(crate) fn lookup_target(c: &Ctx, schema: &str, rel: &str) -> Result<Oid> {
    let cat = c.cat();
    let relid = cat
        .range_var_get_relid(c.cx.io.sp, None, Some(schema), rel, false)?
        .unwrap();
    let r = cat.rel(relid).unwrap();
    let table = if matches!(r.relkind, b'i' | b'I') {
        cat.index(relid).map_or(relid, |i| i.indrelid)
    } else {
        relid
    };
    let t = cat.rel(table).unwrap();
    if !matches!(t.relkind, b'r' | b'm' | b'f' | b'p') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot modify statistics for relation \"%s\"",
            t.relname.as_str()
        )
        .detail(crate::tablecmds::relkind_detail(t.relkind), vec![]));
    }
    if t.relisshared {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot modify statistics for shared relation"
        ));
    }
    let db_owner = c.env.superuser
        || cat
            .database(cat.db.oid)
            .is_some_and(|d| cat.has_privs_of_role(c.env.role, d.datdba));
    if !db_owner
        && cat.pg_class_aclmask(
            table,
            c.env.role,
            catalog::ACL_MAINTAIN,
            catalog::MaskHow::Any,
        ) == 0
    {
        return Err(crate::aclchk::aclcheck_error(
            crate::aclchk::relkind_objtype(t.relkind),
            &t.relname,
        ));
    }
    Ok(relid)
}

fn relation_update(c: &Ctx, a: &Args) -> Result<bool> {
    required(a, REL_ARGS, 0)?;
    required(a, REL_ARGS, 1)?;
    let relid = lookup_target(
        c,
        &text_of(a[0].as_ref().unwrap()),
        &text_of(a[1].as_ref().unwrap()),
    )?;
    relation_update_internal(c, relid, a)
}

fn relation_update_internal(c: &Ctx, relid: Oid, a: &Args) -> Result<bool> {
    let mut result = true;
    let cat = c.cat();
    let r = cat.rel(relid).unwrap().clone();
    let mut set: Vec<(&'static str, Option<Datum>)> = Vec::new();
    if let Some(d) = &a[2]
        && d.as_i32() != r.relpages
    {
        set.push(("relpages", Some(Datum::from_i32(d.as_i32()))));
    }
    if let Some(d) = &a[3] {
        let t = d.as_f32();
        if t.is_nan() || t.is_infinite() {
            c.warning_inval("argument \"%s\" must be a finite value", args!["reltuples"]);
            result = false;
        } else if t < -1.0 {
            c.warning_inval(
                "argument \"%s\" must not be less than -1.0",
                args!["reltuples"],
            );
            result = false;
        } else if t != r.reltuples {
            set.push(("reltuples", Some(Datum::from_f32(t))));
        }
    }
    if let Some(d) = &a[4]
        && d.as_i32() != r.relallvisible
    {
        set.push(("relallvisible", Some(Datum::from_i32(d.as_i32()))));
    }
    if let Some(d) = &a[5]
        && d.as_i32() != r.relallfrozen
    {
        set.push(("relallfrozen", Some(Datum::from_i32(d.as_i32()))));
    }
    if !set.is_empty() {
        c.set_cat(cat.update_rel_columns(c.env.xact, relid, &set)?);
    }
    c.env.xact.command_counter_increment()?;
    Ok(result)
}

fn clear_relation(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let c = Ctx::new(cx)?;
    let args: Args = vec![
        a[0].clone(),
        a[1].clone(),
        Some(Datum::from_i32(0)),
        Some(Datum::from_f32(-1.0)),
        Some(Datum::from_i32(0)),
        Some(Datum::from_i32(0)),
    ];
    relation_update(&c, &args)?;
    Ok(Some(Datum::ByVal(0)))
}

// --- attribute statistics ---------------------------------------------------

const ATTRELSCHEMA: usize = 0;
const ATTRELNAME: usize = 1;
const ATTNAME: usize = 2;
const ATTNUM: usize = 3;
const INHERITED: usize = 4;
const NULL_FRAC: usize = 5;
const AVG_WIDTH: usize = 6;
const N_DISTINCT: usize = 7;
const MOST_COMMON_VALS: usize = 8;
const MOST_COMMON_FREQS: usize = 9;
const HISTOGRAM_BOUNDS: usize = 10;
const CORRELATION: usize = 11;
const MOST_COMMON_ELEMS: usize = 12;
const MOST_COMMON_ELEM_FREQS: usize = 13;
const ELEM_COUNT_HISTOGRAM: usize = 14;
const RANGE_LENGTH_HISTOGRAM: usize = 15;
const RANGE_EMPTY_FRAC: usize = 16;
const RANGE_BOUNDS_HISTOGRAM: usize = 17;

/// pg_statistic column positions.
pub(crate) const STANULLFRAC: usize = 3;
pub(crate) const STAWIDTH: usize = 4;
pub(crate) const STADISTINCT: usize = 5;
const STAKIND1: usize = 6;
const STAOP1: usize = 11;
const STACOLL1: usize = 16;
const STANUMBERS1: usize = 21;
const STAVALUES1: usize = 26;
const NATTS_PG_STATISTIC: usize = 31;
const STATISTIC_NUM_SLOTS: usize = 5;

/// `stats_check_arg_array`.
fn check_arg_array(c: &Ctx, a: &Args, info: &[ArgInfo], n: usize) -> Result<bool> {
    let Some(d) = &a[n] else { return Ok(true) };
    let e = typeio::elem_info(c.cx.io.cat, FLOAT4)?;
    let arr = types::array::Array::decode(d.as_bytes(), &e)?;
    if arr.dims.len() != 1 {
        c.warning_inval(
            "argument \"%s\" must be a non-empty one-dimensional array",
            args![info[n].name],
        );
        return Ok(false);
    }
    if arr.items.iter().any(|i| i.is_none()) {
        c.warning_inval(
            "argument \"%s\" array must not contain null values",
            args![info[n].name],
        );
        return Ok(false);
    }
    Ok(true)
}

/// `stats_check_arg_pair`.
fn check_arg_pair(c: &Ctx, a: &Args, info: &[ArgInfo], n1: usize, n2: usize) -> bool {
    match (a[n1].is_none(), a[n2].is_none()) {
        (true, true) | (false, false) => true,
        (null1, _) => {
            let (nullarg, other) = if null1 { (n1, n2) } else { (n2, n1) };
            c.warning_inval(
                "argument \"%s\" must be specified when argument \"%s\" is specified",
                args![info[nullarg].name, info[other].name],
            );
            false
        }
    }
}

struct AttType {
    typid: Oid,
    typmod: i32,
    coll: Oid,
    base: Oid,
    eq_opr: Oid,
    lt_opr: Oid,
}

/// `statatt_get_type`.
fn get_type(c: &Ctx, cat: &CatalogSnapshot, relid: Oid, attnum: i16) -> Result<AttType> {
    let rel = cat.rel(relid).unwrap();
    let a = cat
        .attribute(relid, attnum)
        .filter(|a| !a.attisdropped)
        .ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_COLUMN,
                "column %d of relation \"%s\" does not exist",
                attnum as i32,
                rel.relname.as_str()
            )
        })?;
    let mut expr = None;
    if matches!(rel.relkind, b'i' | b'I')
        && let Some(ix) = cat.index(relid)
        && let Some(s) = &ix.indexprs
        && ix.indkey.get(attnum as usize - 1) == Some(&0)
    {
        let n = ix.indkey[..attnum as usize - 1]
            .iter()
            .filter(|&&k| k == 0)
            .count();
        expr = crate::nodes::read::string_to_list(s)?.into_iter().nth(n);
    }
    let (typid, typmod, coll) = match &expr {
        None => (a.atttypid, a.atttypmod, a.attcollation),
        Some(e) => (
            e.typ(),
            e.typmod(),
            if a.attcollation != 0 {
                a.attcollation
            } else {
                e.collation()
            },
        ),
    };
    let base = cat.base_type(typid);
    let (lt, eq, _) = crate::analyze::sort_group_ops(cat, base)?;
    let _ = c;
    Ok(AttType {
        typid,
        typmod,
        coll: if base == TSVECTOR {
            DEFAULT_COLLATION
        } else {
            coll
        },
        base,
        eq_opr: eq,
        lt_opr: lt,
    })
}

/// `statatt_get_elem_type`: the element type of `base` and its `=` operator.
pub(crate) fn elem_type_of(cat: &CatalogSnapshot, base: Oid) -> Result<Option<(Oid, Oid)>> {
    let et = if base == TSVECTOR {
        TEXT
    } else {
        cat.typ(base)
            .filter(|t| t.typlen == -1 && t.typelem != 0)
            .map_or(0, |t| t.typelem)
    };
    if et == 0 {
        return Ok(None);
    }
    let eq = crate::analyze::sort_group_ops(cat, cat.base_type(et))?.1;
    Ok((eq != 0).then_some((et, eq)))
}

/// `statatt_get_range_type`.
pub(crate) fn range_type_of(cat: &CatalogSnapshot, base: Oid) -> Oid {
    cat.typ(base).map_or(0, |t| match t.typtype {
        b'm' => (cat.rows.range.iter())
            .find(|r| r.rngmultitypid == base)
            .map_or(0, |r| r.rngtypid),
        b'r' => base,
        _ => 0,
    })
}

/// An error from a user-visible input function: a soft error (what stock's
/// `ErrorSaveContext` catches) becomes a WARNING; one raised by user code
/// (it has a CONTEXT) stays an error.
pub(crate) fn soft_to_warning(c: &Ctx, mut e: PgError) -> Result<()> {
    if e.context.is_some() {
        return Err(e);
    }
    e.severity = Severity::Warning;
    c.warn(e);
    Ok(())
}

/// `statatt_build_stavalues`: the array of `typid` from `s`, or a WARNING.
fn build_stavalues(
    c: &Ctx,
    staname: &'static str,
    s: &Datum,
    typid: Oid,
    typmod: i32,
    allow_empty: bool,
) -> Result<Option<Datum>> {
    let r = typeio::array_input(c.cx.io, typid, &text_of(s), typmod);
    let d = match r {
        Ok(d) => d,
        Err(e) => {
            soft_to_warning(c, e)?;
            return Ok(None);
        }
    };
    let Ok(e) = typeio::elem_info(c.cx.io.cat, typid) else {
        return Ok(None);
    };
    let Ok(arr) = types::array::Array::decode(d.as_bytes(), &e) else {
        return Ok(None);
    };
    let ndim = arr.dims.len();
    if ndim != 1 && !(allow_empty && ndim == 0) {
        if allow_empty {
            c.warning_inval(
                "\"%s\" must be an empty or one-dimensional array",
                args![staname],
            );
        } else {
            c.warning_inval("\"%s\" must be a one-dimensional array", args![staname]);
        }
        return Ok(None);
    }
    if arr.items.iter().any(|i| i.is_none()) {
        c.warning_inval("\"%s\" array must not contain null values", args![staname]);
        return Ok(None);
    }
    Ok(Some(d))
}

fn array_len(c: &Ctx, d: &Datum, elem: Oid) -> usize {
    typeio::elem_info(c.cx.io.cat, elem)
        .ok()
        .and_then(|e| types::array::Array::decode(d.as_bytes(), &e).ok())
        .map_or(0, |a| a.items.len())
}

/// `statatt_set_slot`.
pub(crate) fn set_slot(
    t: &mut Tuple,
    stakind: i16,
    staop: Oid,
    stacoll: Oid,
    stanumbers: Option<Datum>,
    stavalues: Option<Datum>,
) -> Result<()> {
    let kind = |t: &Tuple, i: usize| t[STAKIND1 + i].as_ref().map_or(0, |d| d.as_i16());
    let mut slot = STATISTIC_NUM_SLOTS;
    let mut first_empty = None;
    for i in 0..STATISTIC_NUM_SLOTS {
        if first_empty.is_none() && kind(t, i) == 0 {
            first_empty = Some(i);
        }
        if kind(t, i) == stakind {
            slot = i;
            break;
        }
    }
    if slot >= STATISTIC_NUM_SLOTS
        && let Some(f) = first_empty
    {
        slot = f;
    }
    if slot >= STATISTIC_NUM_SLOTS {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "maximum number of statistics slots exceeded: %d",
            slot as i32 + 1
        ));
    }
    t[STAKIND1 + slot] = Some(Datum::from_i16(stakind));
    t[STAOP1 + slot] = Some(Datum::from_oid(staop));
    t[STACOLL1 + slot] = Some(Datum::from_oid(stacoll));
    if stanumbers.is_some() {
        t[STANUMBERS1 + slot] = stanumbers;
    }
    if stavalues.is_some() {
        t[STAVALUES1 + slot] = stavalues;
    }
    Ok(())
}

/// `statatt_init_empty_tuple`.
pub(crate) fn empty_statistic(relid: Oid, attnum: i16, inherited: bool) -> Tuple {
    let mut t: Tuple = vec![None; NATTS_PG_STATISTIC];
    t[0] = Some(Datum::from_oid(relid));
    t[1] = Some(Datum::from_i16(attnum));
    t[2] = Some(Datum::from_bool(inherited));
    t[STANULLFRAC] = Some(Datum::from_f32(0.0));
    t[STAWIDTH] = Some(Datum::from_i32(0));
    t[STADISTINCT] = Some(Datum::from_f32(0.0));
    for s in 0..STATISTIC_NUM_SLOTS {
        t[STAKIND1 + s] = Some(Datum::from_i16(0));
        t[STAOP1 + s] = Some(Datum::from_oid(0));
        t[STACOLL1 + s] = Some(Datum::from_oid(0));
    }
    t
}

pub(crate) fn float4_array(vals: &[f32]) -> Datum {
    let e: Vec<Datum> = vals.iter().map(|&v| Datum::from_f32(v)).collect();
    catalog::make_array(FLOAT4, 1, &e, 4, b'i')
}

fn attribute_update(c: &Ctx, a: &Args) -> Result<bool> {
    required(a, ATT_ARGS, ATTRELSCHEMA)?;
    required(a, ATT_ARGS, ATTRELNAME)?;
    let relname = text_of(a[ATTRELNAME].as_ref().unwrap());
    let relid = lookup_target(c, &text_of(a[ATTRELSCHEMA].as_ref().unwrap()), &relname)?;
    let _held = Held::new(c, relid);
    let cat = c.cat();
    let (attname, attnum);
    if let Some(n) = &a[ATTNAME] {
        if a[ATTNUM].is_some() {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "cannot specify both \"%s\" and \"%s\"", "attname", "attnum"
            ));
        }
        attname = text_of(n);
        attnum = match cat.attribute_by_name(relid, &attname) {
            Some(x) if !x.attisdropped => x.attnum,
            _ => {
                return Err(error!(
                    sqlstate::UNDEFINED_COLUMN,
                    "column \"%s\" of relation \"%s\" does not exist",
                    attname.as_str(),
                    relname.as_str()
                ));
            }
        };
    } else if let Some(n) = &a[ATTNUM] {
        attnum = n.as_i16();
        match cat.attribute(relid, attnum) {
            Some(x) if !x.attisdropped => attname = x.attname.clone(),
            _ => {
                return Err(error!(
                    sqlstate::UNDEFINED_COLUMN,
                    "column %d of relation \"%s\" does not exist",
                    attnum as i32,
                    relname.as_str()
                ));
            }
        }
    } else {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "must specify either \"%s\" or \"%s\"", "attname", "attnum"
        ));
    }
    if attnum < 0 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot modify statistics on system column \"%s\"",
            attname.as_str()
        ));
    }
    required(a, ATT_ARGS, INHERITED)?;
    let inherited = a[INHERITED].as_ref().unwrap().as_bool();
    attribute_update_internal(c, &cat, relid, &attname, attnum, inherited, a)
}

fn attribute_update_internal(
    c: &Ctx,
    cat: &CatalogSnapshot,
    relid: Oid,
    attname: &str,
    attnum: i16,
    inherited: bool,
    a: &Args,
) -> Result<bool> {
    let has = |n: usize| a[n].is_some();
    let mut do_mcv = has(MOST_COMMON_FREQS) && has(MOST_COMMON_VALS);
    let do_histogram = has(HISTOGRAM_BOUNDS);
    let do_correlation = has(CORRELATION);
    let mut do_mcelem = has(MOST_COMMON_ELEMS) && has(MOST_COMMON_ELEM_FREQS);
    let mut do_dechist = has(ELEM_COUNT_HISTOGRAM);
    let do_bounds_histogram = has(RANGE_BOUNDS_HISTOGRAM);
    let mut do_range_length_histogram = has(RANGE_LENGTH_HISTOGRAM) && has(RANGE_EMPTY_FRAC);
    let mut result = true;
    let mut do_histogram = do_histogram;
    let mut do_correlation = do_correlation;
    let mut do_bounds_histogram = do_bounds_histogram;

    if !check_arg_array(c, a, ATT_ARGS, MOST_COMMON_FREQS)? {
        do_mcv = false;
        result = false;
    }
    if !check_arg_array(c, a, ATT_ARGS, MOST_COMMON_ELEM_FREQS)? {
        do_mcelem = false;
        result = false;
    }
    if !check_arg_array(c, a, ATT_ARGS, ELEM_COUNT_HISTOGRAM)? {
        do_dechist = false;
        result = false;
    }
    if !check_arg_pair(c, a, ATT_ARGS, MOST_COMMON_VALS, MOST_COMMON_FREQS) {
        do_mcv = false;
        result = false;
    }
    if !check_arg_pair(c, a, ATT_ARGS, MOST_COMMON_ELEMS, MOST_COMMON_ELEM_FREQS) {
        do_mcelem = false;
        result = false;
    }
    if !check_arg_pair(c, a, ATT_ARGS, RANGE_LENGTH_HISTOGRAM, RANGE_EMPTY_FRAC) {
        do_range_length_histogram = false;
        result = false;
    }

    let ty = get_type(c, cat, relid, attnum)?;
    let (mut elemtypid, mut elem_eq_opr) = (0, 0);
    if do_mcelem || do_dechist {
        let et = if ty.base == TSVECTOR {
            TEXT
        } else {
            cat.typ(ty.base)
                .filter(|t| t.typlen == -1 && t.typelem != 0)
                .map_or(0, |t| t.typelem)
        };
        let eq = if et != 0 {
            crate::analyze::sort_group_ops(cat, cat.base_type(et))?.1
        } else {
            0
        };
        if et == 0 || eq == 0 {
            c.warning(
                "could not determine element type of column \"%s\"",
                args![attname],
            );
            // the detail goes with the same warning
            if let Some(w) = c.env.session.notices.borrow_mut().last_mut() {
                w.detail = Some(errors::Msg {
                    id: "Cannot set %s or %s.",
                    args: args!["STATISTIC_KIND_MCELEM", "STATISTIC_KIND_DECHIST"],
                });
            }
            do_mcelem = false;
            do_dechist = false;
            result = false;
        } else {
            elemtypid = et;
            elem_eq_opr = eq;
        }
    }
    if (do_histogram || do_correlation) && ty.lt_opr == 0 {
        let e = PgError::new(
            Severity::Warning,
            sqlstate::INVALID_PARAMETER_VALUE,
            "could not determine less-than operator for column \"%s\"",
            args![attname],
        )
        .detail(
            "Cannot set %s or %s.",
            args!["STATISTIC_KIND_HISTOGRAM", "STATISTIC_KIND_CORRELATION"],
        );
        c.warn(e);
        do_histogram = false;
        do_correlation = false;
        result = false;
    }
    let mut bounds_typid = 0;
    if do_range_length_histogram || do_bounds_histogram {
        let bt = cat.typ(ty.base).map_or(0, |t| match t.typtype {
            b'm' => (cat.rows.range.iter())
                .find(|r| r.rngmultitypid == ty.base)
                .map_or(0, |r| r.rngtypid),
            b'r' => ty.base,
            _ => 0,
        });
        if bt == 0 {
            let e = PgError::new(
                Severity::Warning,
                sqlstate::INVALID_PARAMETER_VALUE,
                "column \"%s\" is not a range type",
                args![attname],
            )
            .detail(
                "Cannot set %s or %s.",
                args![
                    "STATISTIC_KIND_RANGE_LENGTH_HISTOGRAM",
                    "STATISTIC_KIND_BOUNDS_HISTOGRAM"
                ],
            );
            c.warn(e);
            do_bounds_histogram = false;
            do_range_length_histogram = false;
            result = false;
        }
        bounds_typid = bt;
    }

    let key = |v: &[Option<Datum>]| {
        v[0].as_ref().map(|d| d.as_oid()) == Some(relid)
            && v[1].as_ref().map(|d| d.as_i16()) == Some(attnum)
            && v[2].as_ref().map(|d| d.as_bool()) == Some(inherited)
    };
    let x = c.env.xact;
    let mut t = match cat.catalog_tuple(x, PG_STATISTIC_RELID, key)? {
        Some(t) => t,
        None => empty_statistic(relid, attnum, inherited),
    };
    if let Some(d) = &a[NULL_FRAC] {
        t[STANULLFRAC] = Some(d.clone());
    }
    if let Some(d) = &a[AVG_WIDTH] {
        t[STAWIDTH] = Some(d.clone());
    }
    if let Some(d) = &a[N_DISTINCT] {
        t[STADISTINCT] = Some(d.clone());
    }

    if do_mcv {
        let nums = a[MOST_COMMON_FREQS].clone().unwrap();
        match build_stavalues(
            c,
            "most_common_vals",
            a[MOST_COMMON_VALS].as_ref().unwrap(),
            ty.typid,
            ty.typmod,
            false,
        )? {
            Some(vals) => {
                if array_len(c, &vals, ty.typid) != array_len(c, &nums, FLOAT4) {
                    c.warning_inval(
                        "could not parse \"%s\": incorrect number of elements (same as \"%s\" required)",
                        args!["most_common_vals", "most_common_freqs"],
                    );
                    result = false;
                } else {
                    set_slot(
                        &mut t,
                        STATISTIC_KIND_MCV,
                        ty.eq_opr,
                        ty.coll,
                        Some(nums),
                        Some(vals),
                    )?;
                }
            }
            None => result = false,
        }
    }
    if do_histogram {
        match build_stavalues(
            c,
            "histogram_bounds",
            a[HISTOGRAM_BOUNDS].as_ref().unwrap(),
            ty.typid,
            ty.typmod,
            false,
        )? {
            Some(vals) => set_slot(
                &mut t,
                STATISTIC_KIND_HISTOGRAM,
                ty.lt_opr,
                ty.coll,
                None,
                Some(vals),
            )?,
            None => result = false,
        }
    }
    if do_correlation {
        let nums = float4_array(&[a[CORRELATION].as_ref().unwrap().as_f32()]);
        set_slot(
            &mut t,
            STATISTIC_KIND_CORRELATION,
            ty.lt_opr,
            ty.coll,
            Some(nums),
            None,
        )?;
    }
    if do_mcelem {
        let nums = a[MOST_COMMON_ELEM_FREQS].clone().unwrap();
        match build_stavalues(
            c,
            "most_common_elems",
            a[MOST_COMMON_ELEMS].as_ref().unwrap(),
            elemtypid,
            ty.typmod,
            true,
        )? {
            Some(vals) => set_slot(
                &mut t,
                STATISTIC_KIND_MCELEM,
                elem_eq_opr,
                ty.coll,
                Some(nums),
                Some(vals),
            )?,
            None => result = false,
        }
    }
    if do_dechist {
        set_slot(
            &mut t,
            STATISTIC_KIND_DECHIST,
            elem_eq_opr,
            ty.coll,
            a[ELEM_COUNT_HISTOGRAM].clone(),
            None,
        )?;
    }
    // BOUNDS_HISTOGRAM comes before RANGE_LENGTH_HISTOGRAM in stock
    if do_bounds_histogram {
        match build_stavalues(
            c,
            "range_bounds_histogram",
            a[RANGE_BOUNDS_HISTOGRAM].as_ref().unwrap(),
            bounds_typid,
            ty.typmod,
            false,
        )? {
            Some(vals) => set_slot(
                &mut t,
                STATISTIC_KIND_BOUNDS_HISTOGRAM,
                0,
                0,
                None,
                Some(vals),
            )?,
            None => result = false,
        }
    }
    if do_range_length_histogram {
        let nums = float4_array(&[a[RANGE_EMPTY_FRAC].as_ref().unwrap().as_f32()]);
        match build_stavalues(
            c,
            "range_length_histogram",
            a[RANGE_LENGTH_HISTOGRAM].as_ref().unwrap(),
            FLOAT8,
            0,
            true,
        )? {
            Some(vals) => set_slot(
                &mut t,
                STATISTIC_KIND_RANGE_LENGTH_HISTOGRAM,
                FLOAT8_LESS_OPERATOR,
                0,
                Some(nums),
                Some(vals),
            )?,
            None => result = false,
        }
    }
    // parsing can run user code that drops the column (DROP DOMAIN ... CASCADE)
    if !c
        .cat()
        .attribute_by_name(relid, attname)
        .is_some_and(|x| !x.attisdropped)
    {
        return Err(error!(
            sqlstate::UNDEFINED_COLUMN,
            "could not restore statistics for column \"%s\": it was dropped during the import",
            attname
        ));
    }
    cat.catalog_upsert(x, PG_STATISTIC_RELID, key, &t)?;
    x.command_counter_increment()?;
    Ok(result)
}

fn clear_attribute(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let c = Ctx::new(cx)?;
    const INFO: &[ArgInfo] = &[
        ai("schemaname", TEXT),
        ai("relname", TEXT),
        ai("attname", TEXT),
        ai("inherited", BOOL),
    ];
    let args: Args = a.to_vec();
    for i in 0..4 {
        required(&args, INFO, i)?;
    }
    let relname = text_of(a[1].as_ref().unwrap());
    let relid = lookup_target(&c, &text_of(a[0].as_ref().unwrap()), &relname)?;
    let cat = c.cat();
    let attname = text_of(a[2].as_ref().unwrap());
    let att = cat
        .attribute_by_name(relid, &attname)
        .filter(|x| !x.attisdropped);
    match att {
        Some(x) if x.attnum < 0 => {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot clear statistics on system column \"%s\"",
                attname.as_str()
            ));
        }
        Some(_) => {}
        None => {
            return Err(error!(
                sqlstate::UNDEFINED_COLUMN,
                "column \"%s\" of relation \"%s\" does not exist",
                attname.as_str(),
                cat.rel(relid).map_or("", |r| r.relname.as_str())
            ));
        }
    }
    let attnum = att.unwrap().attnum;
    let inh = a[3].as_ref().unwrap().as_bool();
    cat.catalog_delete(c.env.xact, PG_STATISTIC_RELID, 3, |v| {
        v[0].as_ref().map(|d| d.as_oid()) == Some(relid)
            && v[1].as_ref().map(|d| d.as_i16()) == Some(attnum)
            && v[2].as_ref().map(|d| d.as_bool()) == Some(inh)
    })?;
    c.env.xact.command_counter_increment()?;
    Ok(Some(Datum::ByVal(0)))
}

#[allow(dead_code)]
fn _unused(_: ObjectType) {}
