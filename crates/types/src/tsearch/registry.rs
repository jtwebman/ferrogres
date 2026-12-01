//! The tsearch built-ins for the registries ([`crate::builtin`] for the
//! strict ones that need nothing else, [`builtin_ts`] for those that need
//! a text search configuration).
//!
//! Not in a registry (the executor calls the Rust functions directly):
//! the set-returning `unnest(tsvector)` ([`super::tsvector::unnest`]),
//! `ts_stat` ([`super::tsvector::TsStat`], needs SPI), `ts_parse` /
//! `ts_token_type` ([`super::wparser::parse`] / `token_types`),
//! `ts_rewrite(query, text)` (needs SPI;
//! [`super::tsquery::tsquery_rewrite_rows`]), `ts_lexize`
//! ([`super::dict::ts_lexize`], needs the dictionary), `ts_debug` (a SQL
//! function upstream; [`super::config::ts_debug`]), and
//! `tsvector_update_trigger`.

use std::collections::HashMap;

use errors::PgError;

use super::config::{self, TsConfig};
use super::rank::{DEFAULT_WEIGHTS, calc_rank, calc_rank_cd, get_weights};
use super::{exec, tsquery as q, tsvector as v};
use crate::{Builtin, Datum, Result};

fn b(d: &Datum) -> &[u8] {
    d.as_bytes()
}
fn out(v: Vec<u8>) -> Result<Datum> {
    Ok(Datum::from_bytes(v))
}

/// Strict tsearch built-ins for [`crate::builtin`].
pub(crate) fn strict(m: &mut HashMap<&'static str, Builtin>) {
    macro_rules! add {
        ($($name:literal => $f:expr),* $(,)?) => { $( m.insert($name, $f as Builtin); )* };
    }
    add! {
        "tsvector_lt" => |a: &[Datum]| Ok(Datum::from_bool(v::tsvector_cmp(b(&a[0]), b(&a[1])) < 0)),
        "tsvector_le" => |a: &[Datum]| Ok(Datum::from_bool(v::tsvector_cmp(b(&a[0]), b(&a[1])) <= 0)),
        "tsvector_eq" => |a: &[Datum]| Ok(Datum::from_bool(v::tsvector_cmp(b(&a[0]), b(&a[1])) == 0)),
        "tsvector_ne" => |a: &[Datum]| Ok(Datum::from_bool(v::tsvector_cmp(b(&a[0]), b(&a[1])) != 0)),
        "tsvector_ge" => |a: &[Datum]| Ok(Datum::from_bool(v::tsvector_cmp(b(&a[0]), b(&a[1])) >= 0)),
        "tsvector_gt" => |a: &[Datum]| Ok(Datum::from_bool(v::tsvector_cmp(b(&a[0]), b(&a[1])) > 0)),
        "tsvector_cmp" => |a: &[Datum]| Ok(Datum::from_i32(v::tsvector_cmp(b(&a[0]), b(&a[1])))),
        "tsvector_length" => |a: &[Datum]| Ok(Datum::from_i32(v::length(b(&a[0])))),
        "tsvector_strip" => |a: &[Datum]| out(v::strip(b(&a[0]))?),
        "tsvector_setweight" => |a: &[Datum]| out(v::setweight(b(&a[0]), a[1].as_char())?),
        "tsvector_setweight_by_filter" => |a: &[Datum]| out(v::setweight_by_filter(b(&a[0]), a[1].as_char(), b(&a[2]))?),
        "tsvector_concat" => |a: &[Datum]| out(v::concat(b(&a[0]), b(&a[1]))?),
        "tsvector_delete_str" => |a: &[Datum]| out(v::delete_str(b(&a[0]), b(&a[1]))?),
        "tsvector_delete_arr" => |a: &[Datum]| out(v::delete_arr(b(&a[0]), b(&a[1]))?),
        "tsvector_to_array" => |a: &[Datum]| Ok(v::to_array(b(&a[0]))),
        "array_to_tsvector" => |a: &[Datum]| out(v::array_to_tsvector(b(&a[0]))?),
        "tsvector_filter" => |a: &[Datum]| out(v::filter(b(&a[0]), b(&a[1]))?),
        "ts_match_vq" => |a: &[Datum]| Ok(Datum::from_bool(exec::ts_match_vq(b(&a[0]), b(&a[1])))),
        "ts_match_qv" => |a: &[Datum]| Ok(Datum::from_bool(exec::ts_match_vq(b(&a[1]), b(&a[0])))),
        "tsquery_lt" => |a: &[Datum]| Ok(Datum::from_bool(q::tsquery_cmp(b(&a[0]), b(&a[1])) < 0)),
        "tsquery_le" => |a: &[Datum]| Ok(Datum::from_bool(q::tsquery_cmp(b(&a[0]), b(&a[1])) <= 0)),
        "tsquery_eq" => |a: &[Datum]| Ok(Datum::from_bool(q::tsquery_cmp(b(&a[0]), b(&a[1])) == 0)),
        "tsquery_ne" => |a: &[Datum]| Ok(Datum::from_bool(q::tsquery_cmp(b(&a[0]), b(&a[1])) != 0)),
        "tsquery_ge" => |a: &[Datum]| Ok(Datum::from_bool(q::tsquery_cmp(b(&a[0]), b(&a[1])) >= 0)),
        "tsquery_gt" => |a: &[Datum]| Ok(Datum::from_bool(q::tsquery_cmp(b(&a[0]), b(&a[1])) > 0)),
        "tsquery_cmp" => |a: &[Datum]| Ok(Datum::from_i32(q::tsquery_cmp(b(&a[0]), b(&a[1])))),
        "tsquery_and" => |a: &[Datum]| out(q::tsquery_and(b(&a[0]), b(&a[1]))?),
        "tsquery_or" => |a: &[Datum]| out(q::tsquery_or(b(&a[0]), b(&a[1]))?),
        "tsquery_phrase" => |a: &[Datum]| out(q::tsquery_phrase(b(&a[0]), b(&a[1]))?),
        "tsquery_phrase_distance" => |a: &[Datum]| out(q::tsquery_phrase_distance(b(&a[0]), b(&a[1]), a[2].as_i32())?),
        "tsquery_not" => |a: &[Datum]| out(q::tsquery_not(b(&a[0]))?),
        "tsq_mcontains" => |a: &[Datum]| Ok(Datum::from_bool(q::tsq_mcontains(b(&a[0]), b(&a[1])))),
        "tsq_mcontained" => |a: &[Datum]| Ok(Datum::from_bool(q::tsq_mcontains(b(&a[1]), b(&a[0])))),
        "tsquery_numnode" => |a: &[Datum]| Ok(Datum::from_i32(q::numnode(b(&a[0])))),
        "tsquerytree" => |a: &[Datum]| out(q::querytree(b(&a[0]))),
        "tsquery_rewrite" => |a: &[Datum]| out(q::tsquery_rewrite(b(&a[0]), b(&a[1]), b(&a[2]))?),
        "ts_rank_wttf" => |a: &[Datum]| Ok(Datum::from_f32(calc_rank(&get_weights(b(&a[0]))?, b(&a[1]), b(&a[2]), a[3].as_i32()))),
        "ts_rank_wtt" => |a: &[Datum]| Ok(Datum::from_f32(calc_rank(&get_weights(b(&a[0]))?, b(&a[1]), b(&a[2]), 0))),
        "ts_rank_ttf" => |a: &[Datum]| Ok(Datum::from_f32(calc_rank(&DEFAULT_WEIGHTS, b(&a[0]), b(&a[1]), a[2].as_i32()))),
        "ts_rank_tt" => |a: &[Datum]| Ok(Datum::from_f32(calc_rank(&DEFAULT_WEIGHTS, b(&a[0]), b(&a[1]), 0))),
        "ts_rankcd_wttf" => |a: &[Datum]| Ok(Datum::from_f32(calc_rank_cd(&get_weights(b(&a[0]))?, b(&a[1]), b(&a[2]), a[3].as_i32())?)),
        "ts_rankcd_wtt" => |a: &[Datum]| Ok(Datum::from_f32(calc_rank_cd(&get_weights(b(&a[0]))?, b(&a[1]), b(&a[2]), 0)?)),
        "ts_rankcd_ttf" => |a: &[Datum]| Ok(Datum::from_f32(calc_rank_cd(&DEFAULT_WEIGHTS, b(&a[0]), b(&a[1]), a[2].as_i32())?)),
        "ts_rankcd_tt" => |a: &[Datum]| Ok(Datum::from_f32(calc_rank_cd(&DEFAULT_WEIGHTS, b(&a[0]), b(&a[1]), 0)?)),
    }
}

/// A built-in that needs a text search configuration: the caller resolves
/// it (the leading `regconfig` argument, or `default_text_search_config`
/// for the forms without one) and passes the remaining arguments.
/// Notices go to the vector.
pub type BuiltinTs = fn(&TsConfig, &[Datum], &mut Vec<PgError>) -> Result<Datum>;

/// The config-taking built-in for a `prosrc` name, and whether its first
/// SQL argument is the `regconfig` (`false`: use the session's
/// `default_text_search_config`).
pub fn builtin_ts(prosrc: &str) -> Option<(BuiltinTs, bool)> {
    macro_rules! t {
        ($f:expr) => {
            (|c: &TsConfig, a: &[Datum], n: &mut Vec<PgError>| out(($f)(c, b(&a[0]), n)?))
                as BuiltinTs
        };
    }
    let hl: BuiltinTs = |c, a, n| out(config::ts_headline(c, b(&a[0]), b(&a[1]), None, n)?);
    let hl_opt: BuiltinTs = |c, a, n| {
        out(config::ts_headline(
            c,
            b(&a[0]),
            b(&a[1]),
            Some(b(&a[2])),
            n,
        )?)
    };
    let tt: BuiltinTs = |c, a, n| {
        Ok(Datum::from_bool(config::ts_match_tt(
            c,
            b(&a[0]),
            b(&a[1]),
            n,
        )?))
    };
    let tq: BuiltinTs = |c, a, n| {
        Ok(Datum::from_bool(config::ts_match_tq(
            c,
            b(&a[0]),
            b(&a[1]),
            n,
        )?))
    };
    let jb_str: BuiltinTs = |c, a, n| {
        let v = config::jsonb_values(b(&a[0]), config::JTI_STRING)?;
        out(config::values_to_tsvector(c, &v, n)?)
    };
    let jb_flags: BuiltinTs = |c, a, n| {
        let f = config::jsonb_index_flags(b(&a[1]))?;
        let v = config::jsonb_values(b(&a[0]), f)?;
        out(config::values_to_tsvector(c, &v, n)?)
    };
    let j_str: BuiltinTs = |c, a, n| {
        let v = config::json_values(b(&a[0]), config::JTI_STRING)?;
        out(config::values_to_tsvector(c, &v, n)?)
    };
    let j_flags: BuiltinTs = |c, a, n| {
        let f = config::jsonb_index_flags(b(&a[1]))?;
        let v = config::json_values(b(&a[0]), f)?;
        out(config::values_to_tsvector(c, &v, n)?)
    };
    let hl_jb: BuiltinTs = |c, a, _| out(config::jsonb_headline(c, b(&a[0]), b(&a[1]), None)?);
    let hl_jb_opt: BuiltinTs = |c, a, _| {
        out(config::jsonb_headline(
            c,
            b(&a[0]),
            b(&a[1]),
            Some(b(&a[2])),
        )?)
    };
    let hl_j: BuiltinTs = |c, a, _| out(config::json_headline(c, b(&a[0]), b(&a[1]), None)?);
    let hl_j_opt: BuiltinTs = |c, a, _| {
        out(config::json_headline(
            c,
            b(&a[0]),
            b(&a[1]),
            Some(b(&a[2])),
        )?)
    };
    Some(match prosrc {
        "to_tsvector_byid" => (t!(config::to_tsvector), true),
        "to_tsvector" => (t!(config::to_tsvector), false),
        "to_tsquery_byid" => (t!(config::to_tsquery), true),
        "to_tsquery" => (t!(config::to_tsquery), false),
        "plainto_tsquery_byid" => (t!(config::plainto_tsquery), true),
        "plainto_tsquery" => (t!(config::plainto_tsquery), false),
        "phraseto_tsquery_byid" => (t!(config::phraseto_tsquery), true),
        "phraseto_tsquery" => (t!(config::phraseto_tsquery), false),
        "websearch_to_tsquery_byid" => (t!(config::websearch_to_tsquery), true),
        "websearch_to_tsquery" => (t!(config::websearch_to_tsquery), false),
        "ts_headline_byid" => (hl, true),
        "ts_headline" => (hl, false),
        "ts_headline_byid_opt" => (hl_opt, true),
        "ts_headline_opt" => (hl_opt, false),
        "jsonb_string_to_tsvector_byid" => (jb_str, true),
        "jsonb_string_to_tsvector" => (jb_str, false),
        "jsonb_to_tsvector_byid" => (jb_flags, true),
        "jsonb_to_tsvector" => (jb_flags, false),
        "json_string_to_tsvector_byid" => (j_str, true),
        "json_string_to_tsvector" => (j_str, false),
        "json_to_tsvector_byid" => (j_flags, true),
        "json_to_tsvector" => (j_flags, false),
        "ts_headline_jsonb_byid" => (hl_jb, true),
        "ts_headline_jsonb" => (hl_jb, false),
        "ts_headline_jsonb_byid_opt" => (hl_jb_opt, true),
        "ts_headline_jsonb_opt" => (hl_jb_opt, false),
        "ts_headline_json_byid" => (hl_j, true),
        "ts_headline_json" => (hl_j, false),
        "ts_headline_json_byid_opt" => (hl_j_opt, true),
        "ts_headline_json_opt" => (hl_j_opt, false),
        "ts_match_tt" => (tt, false),
        "ts_match_tq" => (tq, false),
        _ => return None,
    })
}
