//! `pg_restore_extended_stats`' data import and `pg_mcv_list_items`
//! (src/backend/statistics/extended_stats_funcs.c `extended_statistics_update`,
//! `import_mcv`, `import_expressions`, `import_pg_statistic`; mcv.c
//! `statext_mcv_import`, `pg_stats_ext_mcvlist_items`).

use crate::exec::funcs::{FnCx, Rows};
use crate::exec::record;
use crate::exec::typeio;
use crate::statsext::{EXT_ARGS, find_statext, required_ext};
use crate::statsimport::*;
use catalog::{CatalogSnapshot, PG_STATISTIC_RELID, Tuple};
use errors::{Arg, Msg, PgError, Result, Severity, args, error, sqlstate};
use storage::Oid;
use types::jsonb::Jv;
use types::pgmcv::{self, McvItem, McvList, McvTypeInfo};
use types::pgstats;
use types::{Datum, array::Array};

type Args = Vec<Option<Datum>>;

const PG_STATISTIC_EXT_DATA_RELID: Oid = 3429;
const EXPRS: usize = 10;
const MCV_VALS: usize = 7;
const MCV_FREQS: usize = 8;
const MCV_BASE: usize = 9;

/// The element names of one `exprs` entry (`extexprargname`).
const EXPR_NAMES: [&str; 13] = [
    "null_frac",
    "avg_width",
    "n_distinct",
    "most_common_vals",
    "most_common_freqs",
    "histogram_bounds",
    "correlation",
    "most_common_elems",
    "most_common_elem_freqs",
    "elem_count_histogram",
    "range_length_histogram",
    "range_empty_frac",
    "range_bounds_histogram",
];
const N_NULL_FRAC: usize = 0;
const N_AVG_WIDTH: usize = 1;
const N_N_DISTINCT: usize = 2;
const N_MCV: usize = 3;
const N_MCF: usize = 4;
const N_HIST: usize = 5;
const N_CORR: usize = 6;
const N_MCELEM: usize = 7;
const N_MCELEM_FREQS: usize = 8;
const N_DECHIST: usize = 9;
const N_RLH: usize = 10;
const N_REF: usize = 11;
const N_RBH: usize = 12;

fn array_of(c: &Ctx, d: &Datum, typ: Oid) -> Result<Array> {
    let e = typeio::elem_info(c.cx.io.cat, typ)?;
    Array::decode(d.as_bytes(), &e)
}

pub(crate) fn statistic_typid(cat: &CatalogSnapshot) -> Oid {
    cat.rel(PG_STATISTIC_RELID).map_or(0, |r| r.reltype)
}

/// `extended_statistics_update`.
pub(crate) fn extended_update(c: &Ctx, a: &Args) -> Result<bool> {
    let mut success = true;
    let (mut has_nd, mut has_dep, mut has_expr) = (a[5].is_some(), a[6].is_some(), a[10].is_some());
    let mut has_mcv = a[7].is_some() && a[8].is_some() && a[9].is_some();
    required_ext(a)?;
    let relid = crate::statsimport::lookup_target(
        c,
        &text_of(a[0].as_ref().unwrap()),
        &text_of(a[1].as_ref().unwrap()),
    )?;
    let _held = c.env.session.hold_rels(vec![relid]); // held for the import
    let cat = c.cat();
    let Some(st) = find_statext(c, &cat, relid, a, true) else {
        return Ok(false);
    };
    let inherited = a[4].as_ref().unwrap().as_bool();
    let (nspname, stxname) = (
        text_of(a[2].as_ref().unwrap()),
        text_of(a[3].as_ref().unwrap()),
    );
    let enabled = |k: u8| st.stxkind.contains(&k);
    let exprs = match &st.stxexprs {
        Some(s) => crate::nodes::read::string_to_list(s)?,
        None => vec![],
    };
    let numexprs = exprs.len();
    let numattnums = st.stxkeys.len();
    let unsupported =
        |id: &'static str, args: Vec<Arg>| {
            c.warn(
            PgError::new(Severity::Warning, sqlstate::INVALID_PARAMETER_VALUE, id, args).hint(
                "Extended statistics object \"%s.%s\" does not support statistics of this type.",
                args![nspname.as_str(), stxname.as_str()],
            ),
        );
        };
    if has_nd && !enabled(b'd') {
        unsupported("cannot specify parameter \"%s\"", args![EXT_ARGS[5].name]);
        has_nd = false;
        success = false;
    }
    if has_dep && !enabled(b'f') {
        unsupported("cannot specify parameter \"%s\"", args![EXT_ARGS[6].name]);
        has_dep = false;
        success = false;
    }
    let any_mcv = a[7].is_some() || a[8].is_some() || a[9].is_some();
    if !enabled(b'm') {
        if any_mcv {
            unsupported(
                "cannot specify parameters \"%s\", \"%s\", or \"%s\"",
                args![EXT_ARGS[7].name, EXT_ARGS[8].name, EXT_ARGS[9].name],
            );
            has_mcv = false;
            success = false;
        }
    } else if !has_mcv && any_mcv {
        c.warn(PgError::new(
            Severity::Warning,
            sqlstate::INVALID_PARAMETER_VALUE,
            "could not use \"%s\", \"%s\", and \"%s\": missing one or more parameters",
            args![EXT_ARGS[7].name, EXT_ARGS[8].name, EXT_ARGS[9].name],
        ));
        success = false;
    }
    if has_expr && !enabled(b'e') {
        unsupported("cannot specify parameter \"%s\"", args![EXT_ARGS[10].name]);
        has_expr = false;
        success = false;
    }

    // (type, typmod, collation) of the attributes, then the expressions
    let mut atts: Vec<(Oid, i32, Oid)> = Vec::new();
    if has_mcv || has_expr {
        for &k in &st.stxkeys {
            let at = cat
                .attribute(relid, k)
                .ok_or_else(|| {
                    error!(
                        sqlstate::INTERNAL_ERROR,
                        "stxkeys references nonexistent attnum %d", k as i32
                    )
                })?
                .clone();
            if at.attisdropped {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "stxkeys references dropped attnum %d", k as i32
                ));
            }
            atts.push((at.atttypid, at.atttypmod, at.attcollation));
        }
        for e in &exprs {
            atts.push((e.typ(), e.typmod(), e.collation()));
        }
    }

    // pg_statistic_ext_data columns: stxoid, stxdinherit, then the four
    let mut set: [Option<Option<Datum>>; 4] = [None, None, None, None];
    let validate = |name: &'static str, attrs: &mut dyn Iterator<Item = i16>| -> bool {
        match pgstats::first_bad_attnum(attrs, &st.stxkeys, numexprs) {
            None => true,
            Some(bad) => {
                c.warn(PgError::new(
                    Severity::Warning,
                    sqlstate::INVALID_TEXT_REPRESENTATION,
                    "could not validate \"%s\" object: invalid attribute number %d found",
                    args![name, bad as i32],
                ));
                false
            }
        }
    };
    if has_nd {
        let d = a[5].clone().unwrap();
        let items = pgstats::ndistinct_deserialize(d.as_bytes())?;
        if validate(
            "pg_ndistinct",
            &mut items.iter().flat_map(|i| i.attrs.iter().copied()),
        ) {
            set[0] = Some(Some(d));
        } else {
            success = false;
        }
    }
    if has_dep {
        let d = a[6].clone().unwrap();
        let items = pgstats::dependencies_deserialize(d.as_bytes())?;
        if validate(
            "pg_dependencies",
            &mut items.iter().flat_map(|i| i.attrs.iter().copied()),
        ) {
            set[1] = Some(Some(d));
        } else {
            success = false;
        }
    }
    if has_mcv {
        match import_mcv(c, &cat, a, &atts)? {
            Some(d) => set[2] = Some(Some(d)),
            None => success = false,
        }
    }
    if has_expr {
        match import_expressions(
            c,
            &cat,
            numexprs,
            &atts[numattnums..],
            a[EXPRS].as_ref().unwrap(),
        )? {
            Some(d) => set[3] = Some(Some(d)),
            None => success = false,
        }
    }
    // user code run while parsing can drop the statistics object
    if c.cat().statext(st.oid).is_none() {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "could not restore extended statistics object \"%s.%s\": it was dropped during the import",
            nspname.as_str(),
            stxname.as_str()
        ));
    }
    let key = |v: &[Option<Datum>]| {
        v[0].as_ref().map(|d| d.as_oid()) == Some(st.oid)
            && v[1].as_ref().map(|d| d.as_bool()) == Some(inherited)
    };
    let x = c.env.xact;
    let mut t: Tuple = match cat.catalog_tuple(x, PG_STATISTIC_EXT_DATA_RELID, key)? {
        Some(t) => t,
        None => vec![
            Some(Datum::from_oid(st.oid)),
            Some(Datum::from_bool(inherited)),
            None,
            None,
            None,
            None,
        ],
    };
    for (i, v) in set.into_iter().enumerate() {
        if let Some(v) = v {
            t[2 + i] = v;
        }
    }
    cat.catalog_upsert(x, PG_STATISTIC_EXT_DATA_RELID, key, &t)?;
    x.command_counter_increment()?;
    Ok(success)
}

/// `check_mcvlist_array`.
fn check_mcvlist_array(c: &Ctx, arr: &Array, argindex: usize, ndims: usize, len: usize) -> bool {
    let name = EXT_ARGS[argindex].name;
    if arr.dims.len() != ndims {
        c.warning_inval(
            "could not parse array \"%s\": incorrect number of dimensions (%d required)",
            args![name, ndims as i32],
        );
        return false;
    }
    if arr.items.iter().any(|i| i.is_none()) {
        c.warning_inval(
            "could not parse array \"%s\": NULL value found",
            args![name],
        );
        return false;
    }
    if arr.dims[0] as usize != len {
        c.warning_inval(
            "could not parse array \"%s\": incorrect number of elements (same as \"%s\" required)",
            args![name, EXT_ARGS[MCV_VALS].name],
        );
        return false;
    }
    true
}

/// `import_mcv` and `statext_mcv_import`: the serialized MCV list, or
/// `None` after a WARNING.
fn import_mcv(
    c: &Ctx,
    cat: &CatalogSnapshot,
    a: &Args,
    atts: &[(Oid, i32, Oid)],
) -> Result<Option<Datum>> {
    let numattrs = atts.len();
    let vals = array_of(c, a[MCV_VALS].as_ref().unwrap(), TEXT)?;
    let freqs = array_of(c, a[MCV_FREQS].as_ref().unwrap(), FLOAT8)?;
    let base = array_of(c, a[MCV_BASE].as_ref().unwrap(), FLOAT8)?;
    let name = EXT_ARGS[MCV_VALS].name;
    if vals.dims.len() != 2 {
        c.warning_inval(
            "could not parse array \"%s\": incorrect number of dimensions (%d required)",
            args![name, 2],
        );
        return Ok(None);
    }
    if vals.dims[1] as usize != numattrs {
        c.warning_inval(
            "could not parse array \"%s\": found %d attributes but expected %d",
            args![name, vals.dims[1], numattrs as i32],
        );
        return Ok(None);
    }
    let nitems = vals.dims[0] as usize;
    if nitems > pgmcv::MCVLIST_MAX_ITEMS {
        c.warning_inval(
            "could not parse array \"%s\": number of items (%d) exceeds maximum (%d)",
            args![name, nitems as i32, pgmcv::MCVLIST_MAX_ITEMS as i32],
        );
        return Ok(None);
    }
    if !check_mcvlist_array(c, &freqs, MCV_FREQS, 1, nitems)
        || !check_mcvlist_array(c, &base, MCV_BASE, 1, nitems)
    {
        return Ok(None);
    }
    // statext_mcv_import: parse column by column
    let mut items: Vec<McvItem> = (0..nitems)
        .map(|i| McvItem {
            values: vec![None; numattrs],
            frequency: freqs.items[i].as_ref().unwrap().as_f64(),
            base_frequency: base.items[i].as_ref().unwrap().as_f64(),
        })
        .collect();
    for (j, &(typid, typmod, _)) in atts.iter().enumerate() {
        for (i, item) in items.iter_mut().enumerate() {
            if let Some(d) = &vals.items[j + i * numattrs] {
                let s = text_of(d);
                match typeio::input(c.cx.io, typid, &s, typmod) {
                    Ok(v) => item.values[j] = Some(v),
                    Err(_) => {
                        c.warning_inval(
                            "could not parse MCV element \"%s\": incorrect value",
                            args![s],
                        );
                        return Ok(None);
                    }
                }
            }
        }
    }
    let mut info = Vec::new();
    let mut cmps = Vec::new();
    for &(typid, _, _) in atts {
        let t = cat.typ(typid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for type %u", typid
            )
        })?;
        info.push(McvTypeInfo {
            typlen: t.typlen as i32,
            typbyval: t.typbyval,
        });
        let base = cat.base_type(typid);
        let amproc = cat
            .default_opclass(base, 403)?
            .and_then(|o| cat.opclass(o))
            .and_then(|o| cat.amproc(o.opcfamily, o.opcintype, o.opcintype, 1))
            .map(|f| f.amproc)
            .ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "could not identify an ordering operator for type %s",
                    c.type_name(typid)
                )
            })?;
        let cmp = crate::exec::expr::function_support(cat, amproc)?.0;
        cmps.push(cmp);
    }
    let list = McvList {
        types: atts.iter().map(|t| t.0).collect(),
        items,
    };
    let bytes = pgmcv::mcv_serialize(&list, &info, &mut |d, x, y| {
        let r = cmps[d].compare(x, y)?;
        Ok(r.cmp(&0))
    })?;
    Ok(Some(Datum::from_bytes(bytes)))
}

/// A WARNING from a failed input function, with the element named.
fn warn_element(c: &Ctx, mut e: PgError, element: &str, exprnum: i32) -> Result<()> {
    if e.context.is_some() {
        return Err(e);
    }
    e.hint = Some(Msg {
        id: "Element \"%s\" in expression %d could not be parsed.",
        args: args![element, exprnum],
    });
    soft_to_warning(c, e)
}

/// `array_in_safe`.
fn array_in_safe(
    c: &Ctx,
    s: &str,
    typid: Oid,
    typmod: i32,
    exprnum: i32,
    element: &str,
    allow_empty: bool,
) -> Result<Option<Datum>> {
    let d = match typeio::array_input(c.cx.io, typid, s, typmod) {
        Ok(d) => d,
        Err(e) => {
            warn_element(c, e, element, exprnum)?;
            return Ok(None);
        }
    };
    let Ok(arr) = array_of(c, &d, typid) else {
        return Ok(None);
    };
    let ndim = arr.dims.len();
    if ndim != 1 && !(allow_empty && ndim == 0) {
        if allow_empty {
            c.warning_inval(
                "could not import element \"%s\" in expression %d: must be an empty or one-dimensional array",
                args![element, exprnum],
            );
        } else {
            c.warning_inval(
                "could not import element \"%s\" in expression %d: must be a one-dimensional array",
                args![element, exprnum],
            );
        }
        return Ok(None);
    }
    if arr.items.iter().any(|i| i.is_none()) {
        c.warning_inval(
            "could not import element \"%s\" in expression %d: null value found",
            args![element, exprnum],
        );
        return Ok(None);
    }
    Ok(Some(d))
}

/// `import_expressions`: the `pg_statistic[]` datum, or `None` unless every
/// element was imported cleanly.
fn import_expressions(
    c: &Ctx,
    cat: &CatalogSnapshot,
    numexprs: usize,
    atts: &[(Oid, i32, Oid)],
    exprs: &Datum,
) -> Result<Option<Datum>> {
    let argname = EXT_ARGS[EXPRS].name;
    let root = types::jsonb::from_datum(exprs)?;
    let elems: Vec<Jv> = match &root {
        Jv::Array(v) => v.clone(),
        // a raw scalar is a one-element array
        Jv::String(_) | Jv::Numeric(_) | Jv::Bool(_) | Jv::Null => vec![root.clone()],
        _ => {
            c.warning_inval(
                "could not parse \"%s\": root-level array required",
                args![argname],
            );
            return Ok(None);
        }
    };
    if elems.len() != numexprs {
        c.warning_inval(
            "could not parse \"%s\": incorrect number of elements (%d required)",
            args![argname, numexprs as i32],
        );
        return Ok(None);
    }
    let typid = statistic_typid(cat);
    let desc = record::named_desc(cat, typid)?;
    let stamp = record::stamp(cat, typid, &desc)?;
    let mut out: Vec<Option<Datum>> = Vec::new();
    let mut num_ok = 0;
    for (i, elem) in elems.iter().enumerate() {
        let exprnum = -1 - i as i32;
        match elem {
            Jv::Object(_) | Jv::Array(_) => {
                match import_pg_statistic(c, cat, elem, exprnum, atts[i])? {
                    Some(t) => {
                        out.push(Some(record::form(&stamp, &desc, &t)?));
                        num_ok += 1;
                    }
                    None => out.push(None),
                }
            }
            Jv::Null => {
                out.push(None);
                num_ok += 1;
            }
            _ => {
                c.warning_inval(
                    "could not parse \"%s\": invalid element in expression %d",
                    args![argname, exprnum],
                );
                return Ok(None);
            }
        }
    }
    if num_ok != numexprs {
        return Ok(None);
    }
    let elem = types::array::Elem {
        typ: typid,
        len: -1,
        byval: false,
        align: b'd',
        delim: b',',
    };
    Ok(Some(Array::from_items(typid, out).encode(&elem)))
}

/// `import_pg_statistic`: one expression's `pg_statistic` row, or `None`
/// after a WARNING.
fn import_pg_statistic(
    c: &Ctx,
    cat: &CatalogSnapshot,
    cont: &Jv,
    exprnum: i32,
    (typid, typmod, mut typcoll): (Oid, i32, Oid),
) -> Result<Option<Tuple>> {
    let argname = EXT_ARGS[EXPRS].name;
    let invalid_element = |hint: Option<(&'static str, Vec<Arg>)>| {
        let mut e = PgError::new(
            Severity::Warning,
            sqlstate::INVALID_PARAMETER_VALUE,
            "could not parse \"%s\": invalid element in expression %d",
            args![argname, exprnum],
        );
        if let Some((id, a)) = hint {
            e = e.hint(id, a);
        }
        c.warn(e);
    };
    let Jv::Object(pairs) = cont else {
        invalid_element(None);
        return Ok(None);
    };
    let mut val: Vec<Option<String>> = vec![None; EXPR_NAMES.len()];
    for (i, n) in EXPR_NAMES.iter().enumerate() {
        match cont.get_key(n) {
            None | Some(Jv::Null) => {}
            Some(Jv::String(s)) => val[i] = Some(s.clone()),
            Some(_) => {
                invalid_element(Some((
                    "Value of element \"%s\" must be a null or a string.",
                    args![*n],
                )));
                return Ok(None);
            }
        }
    }
    // invalid keys
    if pairs.iter().any(|(k, _)| !EXPR_NAMES.contains(&k.as_str())) {
        c.warning_inval(
            "could not import element in expression %d: invalid key name",
            args![exprnum],
        );
        return Ok(None);
    }
    for (x, y) in [(N_MCV, N_MCF), (N_MCELEM, N_MCELEM_FREQS), (N_RLH, N_REF)] {
        if val[x].is_some() != val[y].is_some() {
            invalid_element(Some((
                "\"%s\" and \"%s\" must be both either strings or nulls.",
                args![EXPR_NAMES[x], EXPR_NAMES[y]],
            )));
            return Ok(None);
        }
    }
    let base = cat.base_type(typid);
    let (lt, eq, _) = crate::analyze::sort_group_ops(cat, base)?;
    let mut t = empty_statistic(0, 0, false);
    if base == TSVECTOR {
        typcoll = DEFAULT_COLLATION;
    }
    let (mut elemtypid, mut elemeqopr) = (0, 0);
    if val[N_MCELEM].is_some() || val[N_DECHIST].is_some() {
        match elem_type_of(cat, base)? {
            Some((et, eqo)) => {
                elemtypid = et;
                elemeqopr = eqo;
            }
            None => {
                c.warning_inval(
                    "could not parse \"%s\": invalid element type in expression %d",
                    args![argname, exprnum],
                );
                return Ok(None);
            }
        }
    }
    let mut rtypid = 0;
    if val[N_RLH].is_some() || val[N_REF].is_some() || val[N_RBH].is_some() {
        rtypid = range_type_of(cat, base);
        if rtypid == 0 {
            c.warn(
                PgError::new(
                    Severity::Warning,
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "could not parse \"%s\": invalid data in expression %d",
                    args![argname, exprnum],
                )
                .hint(
                    "\"%s\", \"%s\", and \"%s\" can only be set for a range type.",
                    args![EXPR_NAMES[N_RLH], EXPR_NAMES[N_REF], EXPR_NAMES[N_RBH]],
                ),
            );
            return Ok(None);
        }
    }
    // scalar element through an input function
    let scalar = |n: usize, f: &dyn Fn(&str) -> Result<Datum>| -> Result<Option<Datum>> {
        match f(val[n].as_deref().unwrap()) {
            Ok(d) => Ok(Some(d)),
            Err(e) => {
                warn_element(c, e, EXPR_NAMES[n], exprnum)?;
                Ok(None)
            }
        }
    };
    let f4 = |s: &str| types::float4in(s).map(Datum::from_f32);
    if val[N_NULL_FRAC].is_some() {
        let Some(d) = scalar(N_NULL_FRAC, &f4)? else {
            return Ok(None);
        };
        t[STANULLFRAC] = Some(d);
    }
    if val[N_AVG_WIDTH].is_some() {
        let Some(d) = scalar(N_AVG_WIDTH, &|s| types::int4in(s).map(Datum::from_i32))? else {
            return Ok(None);
        };
        t[STAWIDTH] = Some(d);
    }
    if val[N_N_DISTINCT].is_some() {
        let Some(d) = scalar(N_N_DISTINCT, &f4)? else {
            return Ok(None);
        };
        t[STADISTINCT] = Some(d);
    }
    let arr = |n: usize, typ: Oid, tm: i32, allow_empty: bool| -> Result<Option<Datum>> {
        array_in_safe(
            c,
            val[n].as_deref().unwrap(),
            typ,
            tm,
            exprnum,
            EXPR_NAMES[n],
            allow_empty,
        )
    };
    if val[N_MCV].is_some() {
        let vals = arr(N_MCV, typid, typmod, false)?;
        let nums = arr(N_MCF, FLOAT4, -1, false)?;
        let (Some(vals), Some(nums)) = (vals, nums) else {
            return Ok(None);
        };
        if array_of(c, &vals, typid)?.dims[0] != array_of(c, &nums, FLOAT4)?.dims[0] {
            c.warning_inval(
                "could not parse \"%s\": incorrect number of elements (same as \"%s\" required)",
                args!["most_common_vals", "most_common_freqs"],
            );
            return Ok(None);
        }
        set_slot(
            &mut t,
            STATISTIC_KIND_MCV,
            eq,
            typcoll,
            Some(nums),
            Some(vals),
        )?;
    }
    if val[N_HIST].is_some() {
        let Some(vals) = arr(N_HIST, typid, typmod, false)? else {
            return Ok(None);
        };
        set_slot(
            &mut t,
            STATISTIC_KIND_HISTOGRAM,
            lt,
            typcoll,
            None,
            Some(vals),
        )?;
    }
    if val[N_CORR].is_some() {
        let Some(d) = scalar(N_CORR, &f4)? else {
            return Ok(None);
        };
        let nums = float4_array(&[d.as_f32()]);
        set_slot(
            &mut t,
            STATISTIC_KIND_CORRELATION,
            lt,
            typcoll,
            Some(nums),
            None,
        )?;
    }
    if val[N_MCELEM].is_some() {
        let vals = arr(N_MCELEM, elemtypid, typmod, true)?;
        let nums = arr(N_MCELEM_FREQS, FLOAT4, -1, false)?;
        let (Some(vals), Some(nums)) = (vals, nums) else {
            return Ok(None);
        };
        set_slot(
            &mut t,
            STATISTIC_KIND_MCELEM,
            elemeqopr,
            typcoll,
            Some(nums),
            Some(vals),
        )?;
    }
    if val[N_DECHIST].is_some() {
        let Some(nums) = arr(N_DECHIST, FLOAT4, -1, false)? else {
            return Ok(None);
        };
        set_slot(
            &mut t,
            STATISTIC_KIND_DECHIST,
            elemeqopr,
            typcoll,
            Some(nums),
            None,
        )?;
    }
    if val[N_RBH].is_some() {
        let Some(vals) = arr(N_RBH, rtypid, typmod, false)? else {
            return Ok(None);
        };
        set_slot(
            &mut t,
            STATISTIC_KIND_BOUNDS_HISTOGRAM,
            0,
            0,
            None,
            Some(vals),
        )?;
    }
    if val[N_RLH].is_some() {
        let Some(d) = scalar(N_REF, &f4)? else {
            return Ok(None);
        };
        let nums = float4_array(&[d.as_f32()]);
        let Some(vals) = arr(N_RLH, FLOAT8, -1, true)? else {
            return Ok(None);
        };
        set_slot(
            &mut t,
            STATISTIC_KIND_RANGE_LENGTH_HISTOGRAM,
            FLOAT8_LESS_OPERATOR,
            0,
            Some(nums),
            Some(vals),
        )?;
    }
    Ok(Some(t))
}

/// `pg_stats_ext_mcvlist_items`: (index, values, nulls, frequency,
/// base_frequency) per item.
pub(crate) fn mcvlist_items(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let Some(d) = &a[0] else {
        return Ok(Box::new(std::iter::empty()));
    };
    let list = pgmcv::mcv_deserialize(d.as_bytes())?;
    let io = cx.io;
    let text_e = typeio::elem_info(io.cat, TEXT)?;
    let bool_e = typeio::elem_info(io.cat, BOOL)?;
    let mut rows = Vec::new();
    for (n, item) in list.items.iter().enumerate() {
        let mut vals = Vec::new();
        let mut nulls = Vec::new();
        for (i, v) in item.values.iter().enumerate() {
            nulls.push(Some(Datum::from_bool(v.is_none())));
            vals.push(match v {
                Some(v) => Some(Datum::from_bytes(
                    typeio::output(io, list.types[i], v)?.into_bytes(),
                )),
                None => None,
            });
        }
        rows.push(vec![
            Some(Datum::from_i32(n as i32)),
            Some(Array::from_items(TEXT, vals).encode(&text_e)),
            Some(Array::from_items(BOOL, nulls).encode(&bool_e)),
            Some(Datum::from_f64(item.frequency)),
            Some(Datum::from_f64(item.base_frequency)),
        ]);
    }
    Ok(Box::new(rows.into_iter().map(Ok)))
}
