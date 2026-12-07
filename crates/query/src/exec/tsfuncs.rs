//! Text search built-ins: the ones that need a configuration or
//! dictionary (`types::tsearch::registry::builtin_ts`), `ts_lexize`, the
//! set-returning `unnest(tsvector)`, `ts_parse`, `ts_token_type`, `ts_stat`
//! and `ts_rewrite(query, text)`. `ts_debug` is a SQL function in the
//! catalog. Matches tsvector_op.c, tsquery_rewrite.c, wparser.c, ts_cache.c.

use super::funcs::{FnCx, Native, Rows};
use super::typeio::qualified_name_list;
use crate::spi::Spi;
use errors::{Result, error, sqlstate};
use parser::RawParseMode;
use std::path::PathBuf;
use storage::Oid;
use types::Datum;
use types::tsearch::config::TsCache;
use types::tsearch::{dict, registry, tsquery, tsvector, wparser};

const TSVECTOR: Oid = 3614;
const TSQUERY: Oid = 3615;

/// The default parser's OID (`pg_ts_parser` row `default`).
const DEFAULT_PARSER: Oid = 3722;

type Row = Vec<Option<Datum>>;

fn bytes(d: &Option<Datum>) -> &[u8] {
    d.as_ref().unwrap().as_bytes()
}

fn text(b: &[u8]) -> Option<Datum> {
    Some(Datum::from_bytes(b.to_vec()))
}

/// The snapshot's text search cache; dictionary files live in the share
/// directory's `tsearch_data`.
fn cache<'a>(cx: &'a FnCx) -> &'a TsCache {
    cache_io(cx.io)
}

fn cache_io<'a>(cx: &'a super::typeio::IoCx) -> &'a TsCache {
    let dir: PathBuf = cx
        .env
        .and_then(|env| env.guc.guc().share_dir().map(|d| d.join("tsearch_data")))
        .or_else(dict::DictEnv::find_stock_dir)
        .unwrap_or_default();
    cx.cat.ts_cache(&dir)
}

/// `getTSCurrentConfig(true)`.
fn default_config(cx: &FnCx) -> Result<Oid> {
    let name = match cx.io.env {
        Some(env) => env.guc.guc().str("default_text_search_config").to_string(),
        None => String::new(),
    };
    if name.is_empty() {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "text search configuration isn't set"
        ));
    }
    let names = qualified_name_list(&name)?;
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    cx.io
        .cat
        .ts_config_oid_by_names(cx.io.sp, &refs)?
        .ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "text search configuration \"%s\" does not exist",
                names.join(".")
            )
        })
}

/// A `builtin_ts` function: resolve the configuration, run, and queue its
/// notices.
fn ts_call(cx: &FnCx, name: &str, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let Some(args) = a.iter().cloned().collect::<Option<Vec<_>>>() else {
        return Ok(None);
    };
    let (f, has_cfg) = registry::builtin_ts(name).expect("text search function");
    let (oid, rest) = if has_cfg {
        (args[0].as_oid(), &args[1..])
    } else {
        (default_config(cx)?, &args[..])
    };
    let cfg = cache(cx).config(oid)?;
    let mut notices = Vec::new();
    let r = f(&cfg, rest, &mut notices);
    if let Some(env) = cx.io.env {
        env.session.notices.borrow_mut().extend(notices);
    }
    r.map(Some)
}

macro_rules! ts_fns {
    ($prosrc:expr; $($n:literal)*) => {
        match $prosrc {
            $($n => Some(Native::Scalar(|cx, a| ts_call(cx, $n, a))),)*
            _ => None,
        }
    };
}

/// contrib/unaccent `unaccent_dict`: `unaccent([dictionary,] text)`.
pub(crate) fn unaccent_function(symbol: &str) -> Option<Native> {
    (symbol == "unaccent_dict").then_some(Native::Scalar(|cx, a| {
        let c = cache(cx);
        let (oid, arg) = match a.len() {
            // ponytail: the "unaccent" dictionary on the search path, not the one in
            // the function's own schema
            1 => (
                c.data.dict_oid("unaccent").ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "text search dictionary \"%s.%s\" does not exist", "public", "unaccent"
                    )
                })?,
                &a[0],
            ),
            _ => (a[0].as_ref().unwrap().as_oid(), &a[1]),
        };
        let d = c.dictionary(oid)?;
        Ok(Some(match d.lexize(bytes(arg), None)? {
            None => arg.clone().unwrap(),
            Some(r) => match r.first() {
                Some(l) => Datum::from_bytes(l.lexeme.clone()),
                None => Datum::from_bytes(Vec::new()),
            },
        }))
    }))
}

/// `ts_lexize(regdictionary, text)`.
fn ts_lexize(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let d = cache(cx).dictionary(a[0].as_ref().unwrap().as_oid())?;
    match dict::ts_lexize(&d, bytes(&a[1]))? {
        None => Ok(None),
        Some(l) => Ok(Some(types::regexp::text_array(
            l.into_iter().map(Some).collect(),
        )?)),
    }
}

/// `ts_parse` / `ts_token_type`'s parser argument: only the default one
/// exists.
fn check_parser(a: &Option<Datum>, by_id: bool) -> Result<()> {
    if by_id {
        let oid = a.as_ref().unwrap().as_oid();
        if oid != DEFAULT_PARSER {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for text search parser %u", oid
            ));
        }
        return Ok(());
    }
    let s = String::from_utf8_lossy(bytes(a)).into_owned();
    let names = qualified_name_list(&s)?;
    if matches!(
        names.iter().map(String::as_str).collect::<Vec<_>>()[..],
        ["default"] | ["pg_catalog", "default"]
    ) {
        Ok(())
    } else {
        Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "text search parser \"%s\" does not exist",
            names.join(".")
        ))
    }
}

fn rows(v: Vec<Row>) -> Result<Rows> {
    Ok(Box::new(v.into_iter().map(Ok)))
}

fn unnest(_: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let out = tsvector::unnest(bytes(&a[0]))
        .map(|(w, pos, wt)| {
            let (p, q) = match (pos, wt) {
                (Some(p), Some(w)) => {
                    let (p, q) = tsvector::unnest_arrays(&p, &w);
                    (Some(p), Some(q))
                }
                _ => (None, None),
            };
            vec![text(&w), p, q]
        })
        .collect();
    rows(out)
}

fn ts_parse(a: &[Option<Datum>], by_id: bool) -> Result<Rows> {
    check_parser(&a[0], by_id)?;
    rows(
        wparser::parse(bytes(&a[1]))
            .into_iter()
            .map(|(ty, tok)| vec![Some(Datum::from_i32(ty)), text(tok)])
            .collect(),
    )
}

fn ts_token_type(a: &[Option<Datum>], by_id: bool) -> Result<Rows> {
    check_parser(&a[0], by_id)?;
    rows(
        wparser::token_types()
            .map(|(i, al, ds)| {
                vec![
                    Some(Datum::from_i32(i)),
                    text(al.as_bytes()),
                    text(ds.as_bytes()),
                ]
            })
            .collect(),
    )
}

/// Runs the query text `sql` (SPI_prepare, SPI_cursor_open) and checks
/// that it returns `want` columns of type `typ`.
fn run_query(cx: &FnCx, sql: &[u8], want: usize, typ: Oid, msg: &'static str) -> Result<Vec<Row>> {
    let spi = Spi::from_io(cx.io).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "function needs a session but has none"
        )
    })?;
    let sql = String::from_utf8_lossy(sql).into_owned();
    let plan = spi.prepare(&sql, RawParseMode::Default, None)?;
    let r = spi.execute(&plan, &[], 0)?;
    if r.columns.len() != want || r.columns.iter().any(|c| c.typ != typ) {
        return Err(errors::PgError::new(
            errors::Severity::Error,
            sqlstate::INVALID_PARAMETER_VALUE,
            msg,
            vec![],
        ));
    }
    Ok(r.rows)
}

fn ts_stat(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let r = run_query(
        cx,
        bytes(&a[0]),
        1,
        TSVECTOR,
        "ts_stat query must return one tsvector column",
    )?;
    let mut st = tsvector::TsStat::new(a.get(1).map(bytes));
    for row in &r {
        if let Some(v) = &row[0] {
            st.accum(v.as_bytes());
        }
    }
    rows(
        st.rows()
            .map(|(w, nd, ne)| {
                vec![
                    text(w),
                    Some(Datum::from_i32(nd)),
                    Some(Datum::from_i32(ne)),
                ]
            })
            .collect(),
    )
}

/// `tsquery_rewrite_query`: `ts_rewrite(query, 'select target, substitute ...')`.
fn ts_rewrite(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let q = bytes(&a[0]);
    if tsquery::numnode(q) == 0 {
        return Ok(a[0].clone());
    }
    let r = run_query(
        cx,
        bytes(&a[1]),
        2,
        TSQUERY,
        "ts_rewrite query must return two tsquery columns",
    )?;
    let pairs = r.into_iter().map(|row| {
        (
            row[0].as_ref().map(|d| d.as_bytes().to_vec()),
            row[1].as_ref().map(|d| d.as_bytes().to_vec()),
        )
    });
    Ok(Some(Datum::from_bytes(tsquery::tsquery_rewrite_rows(
        q, pairs,
    )?)))
}

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::*;
    match prosrc {
        "ts_lexize" => Some(Scalar(ts_lexize)),
        "get_current_ts_config" => Some(Scalar(|cx, _| {
            Ok(Some(Datum::from_oid(default_config(cx)?)))
        })),
        "tsquery_rewrite_query" => Some(Scalar(ts_rewrite)),
        "tsvector_unnest" => Some(Set(unnest)),
        "ts_parse_byname" => Some(Set(|_, a| ts_parse(a, false))),
        "ts_parse_byid" => Some(Set(|_, a| ts_parse(a, true))),
        "ts_token_type_byname" => Some(Set(|_, a| ts_token_type(a, false))),
        "ts_token_type_byid" => Some(Set(|_, a| ts_token_type(a, true))),
        "ts_stat1" | "ts_stat2" => Some(Set(ts_stat)),
        _ => ts_fns!(prosrc;
            "to_tsvector_byid" "to_tsvector" "to_tsquery_byid" "to_tsquery"
            "plainto_tsquery_byid" "plainto_tsquery" "phraseto_tsquery_byid"
            "phraseto_tsquery" "websearch_to_tsquery_byid" "websearch_to_tsquery"
            "ts_headline_byid" "ts_headline" "ts_headline_byid_opt" "ts_headline_opt"
            "jsonb_string_to_tsvector_byid" "jsonb_string_to_tsvector"
            "jsonb_to_tsvector_byid" "jsonb_to_tsvector"
            "json_string_to_tsvector_byid" "json_string_to_tsvector"
            "json_to_tsvector_byid" "json_to_tsvector"
            "ts_headline_jsonb_byid" "ts_headline_jsonb"
            "ts_headline_jsonb_byid_opt" "ts_headline_jsonb_opt"
            "ts_headline_json_byid" "ts_headline_json"
            "ts_headline_json_byid_opt" "ts_headline_json_opt"
            "ts_match_tt" "ts_match_tq"),
    }
}

/// `tsvector_update_trigger` / `tsvector_update_trigger_column`
/// (tsvector_op.c): `new` (a row over `cols`) with the tsvector column
/// recomputed from the text columns named in `args`.
// ponytail: an UPDATE recomputes when a text column's value changed, not
// when it merely appears in the SET list (tg_updatedcols).
pub(crate) fn tsvector_update_trigger(
    io: &super::typeio::IoCx,
    cols: &[crate::spi::SpiColumn],
    args: &[String],
    by_column: bool,
    old: Option<&Row>,
    new: &Row,
) -> Result<Row> {
    if args.len() < 3 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "tsvector_update_trigger: arguments must be tsvector_field, ts_config, text_field1, ...)"
        ));
    }
    let find = |n: &str| cols.iter().position(|c| c.name == n);
    let ts_attr = find(&args[0]).ok_or_else(|| {
        error!(
            sqlstate::UNDEFINED_COLUMN,
            "tsvector column \"%s\" does not exist", &args[0]
        )
    })?;
    if cols[ts_attr].typ != TSVECTOR {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "column \"%s\" is not of tsvector type", &args[0]
        ));
    }
    let cfg_oid = if by_column {
        let a = find(&args[1]).ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_COLUMN,
                "configuration column \"%s\" does not exist", &args[1]
            )
        })?;
        if !matches!(cols[a].typ, 3734 | 26) {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "column \"%s\" is not of regconfig type", &args[1]
            ));
        }
        new[a].as_ref().map(|d| d.as_oid()).ok_or_else(|| {
            error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "configuration column \"%s\" must not be null", &args[1]
            )
        })?
    } else {
        let names = qualified_name_list(&args[1])?;
        if names.len() < 2 {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "text search configuration name \"%s\" must be schema-qualified", &args[1]
            ));
        }
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        io.cat
            .ts_config_oid_by_names(io.sp, &refs)?
            .ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "text search configuration \"%s\" does not exist",
                    names.join(".")
                )
            })?
    };
    let cfg = cache_io(io).config(cfg_oid)?;
    let mut prs = types::tsearch::config::ParsedText::default();
    let mut notices = Vec::new();
    let mut needed = old.is_none();
    for a in &args[2..] {
        let i = find(a).ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_COLUMN,
                "column \"%s\" does not exist", a
            )
        })?;
        if !matches!(cols[i].typ, 25 | 1043) {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "column \"%s\" is not of a character type", a
            ));
        }
        if old.is_some_and(|o| o[i] != new[i]) {
            needed = true;
        }
        if let Some(d) = &new[i] {
            types::tsearch::config::parsetext(&cfg, &mut prs, d.as_bytes(), &mut notices)?;
        }
    }
    let mut out = new.clone();
    if needed {
        out[ts_attr] = Some(Datum::from_bytes(types::tsearch::config::make_tsvector(
            prs,
        )?));
    }
    Ok(out)
}
