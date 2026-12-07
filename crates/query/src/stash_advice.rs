//! contrib/pg_stash_advice: named stashes of advice strings by query ID,
//! shared by all sessions (pg_stash_advice.c, stashfuncs.c), which
//! supply pg_plan_advice's advice for the session's
//! `pg_stash_advice.stash_name` (`pgsa_advisor`).
//!
//! ponytail: stashes live in memory only (no pg_stash_advice.persist dump
//! file or worker); query IDs are [`query_id`]'s hash of the statement
//! text, not a jumble of its tree.

use crate::exec::funcs::{FnCx, Native, Rows};
use errors::{Result, error, sqlstate};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use types::Datum;

/// The stashes: name -> (query ID -> advice string), in creation order.
#[derive(Debug, Default)]
pub struct Stashes {
    stashes: Vec<(String, BTreeMap<i64, String>)>,
}

/// Shared by all sessions (the server hands each session its `Arc`).
pub type SharedStashes = Arc<Mutex<Stashes>>;

/// The query identifier EXPLAIN (VERBOSE) shows for `sql`.
// ponytail: hash of the statement text (queryjumblefuncs.c ignores
// constants and the EXPLAIN around it; this doesn't).
pub(crate) fn query_id(sql: &str) -> i64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    statement_text(sql).hash(&mut h);
    (h.finish() as i64) | 1
}

/// `pgsa_advisor`: the stashed advice for this statement, if any.
pub(crate) fn advice_for(ctx: &crate::QueryCtx, g: &guc::Guc, sql: &str) -> Option<String> {
    if !g.is_loaded("pg_stash_advice") {
        return None;
    }
    let name = g.get("pg_stash_advice.stash_name").unwrap_or_default();
    if name.is_empty() || g.show_opt("compute_query_id").is_some_and(|v| v == "off") {
        return None;
    }
    let st = ctx.session.advice_stashes.lock().unwrap();
    let (_, m) = st.stashes.iter().find(|s| s.0 == name)?;
    m.get(&query_id(sql)).cloned()
}

/// `sql` without a leading EXPLAIN and its options, trailing semicolons
/// and whitespace differences, so EXPLAIN and plain runs share an ID.
fn statement_text(sql: &str) -> String {
    let mut s = sql.trim_start();
    if s.len() >= 7 && s[..7].eq_ignore_ascii_case("explain") {
        s = s[7..].trim_start();
        if let Some(r) = s.strip_prefix('(') {
            s = r.split_once(')').map_or("", |(_, t)| t);
        } else {
            while let Some((w, t)) = s.split_once(char::is_whitespace) {
                if !["analyze", "analyse", "verbose"]
                    .iter()
                    .any(|k| w.eq_ignore_ascii_case(k))
                {
                    break;
                }
                s = t.trim_start();
            }
        }
    }
    let words: Vec<&str> = s
        .trim_end()
        .trim_end_matches(';')
        .split_whitespace()
        .collect();
    words.join(" ")
}

fn is_identifier(s: &str) -> bool {
    !s.starts_with(|c: char| c.is_ascii_digit())
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// `pgsa_check_stash_name`.
fn check_name(s: &str) -> Result<()> {
    let bad = |m: &'static str| {
        Err(errors::PgError::new(
            errors::Severity::Error,
            sqlstate::INVALID_PARAMETER_VALUE,
            m,
            vec![],
        ))
    };
    if s.is_empty() {
        return bad("advice stash name may not be zero length");
    }
    if s.len() + 1 > 64 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "advice stash names may not be longer than %d bytes", 63
        ));
    }
    if !s.is_ascii() {
        return bad("advice stash name must not contain non-ASCII characters");
    }
    if !is_identifier(s) {
        return bad(
            "advice stash name must begin with a letter or underscore and contain only letters, digits, and underscores",
        );
    }
    Ok(())
}

/// `pgsa_check_stash_name_guc`.
pub(crate) fn check_name_guc(
    _: &guc::Guc,
    v: &mut guc::Val,
) -> std::result::Result<(), guc::HookErr> {
    let guc::Val::Str(Some(s)) = v else {
        return Ok(());
    };
    let d = |id: &'static str, args: Vec<errors::Arg>| {
        Err(guc::HookErr::detail(errors::Msg { id, args }))
    };
    if s.len() + 1 > 64 {
        return d(
            "Advice stash names may not be longer than %d bytes.",
            errors::args![63],
        );
    }
    if !s.is_ascii() {
        return d(
            "Advice stash name must not contain non-ASCII characters.",
            vec![],
        );
    }
    if !is_identifier(s) {
        return d(
            "Advice stash name must begin with a letter or underscore and contain only letters, digits, and underscores.",
            vec![],
        );
    }
    Ok(())
}

fn not_exist(name: &str) -> errors::PgError {
    error!(
        sqlstate::INVALID_PARAMETER_VALUE,
        "advice stash \"%s\" does not exist", name
    )
}

/// Load the library the way calling one of its functions does (fmgr's
/// `load_external_function`), and lock the stashes.
fn stashes<'a>(cx: &FnCx<'a, '_>) -> Result<std::sync::MutexGuard<'a, Stashes>> {
    let env = cx.env()?;
    crate::modules::load(&mut env.guc.guc(), "pg_stash_advice");
    Ok(env.session.advice_stashes.lock().unwrap())
}

fn s(d: &Datum) -> String {
    String::from_utf8_lossy(d.as_bytes()).into_owned()
}

fn text_arg(a: &Option<Datum>) -> String {
    a.as_ref().map(s).unwrap_or_default()
}

fn txt(v: &str) -> Option<Datum> {
    Some(Datum::from_bytes(v.as_bytes().to_vec()))
}

fn i64d(v: i64) -> Option<Datum> {
    Some(Datum::from_i64(v))
}

fn rows(v: Vec<crate::exec::expr::Row>) -> Result<Rows> {
    Ok(Box::new(v.into_iter().map(Ok)))
}

fn void() -> Result<Option<Datum>> {
    Ok(Some(Datum::ByVal(0)))
}

/// stashfuncs.c, by symbol.
pub(crate) fn native(prosrc: &str) -> Option<Native> {
    use Native::{Scalar, Set};
    Some(match prosrc {
        "pg_create_advice_stash" => Scalar(|cx, a| {
            let mut st = stashes(cx)?;
            let name = text_arg(&a[0]);
            check_name(&name)?;
            if st.stashes.iter().any(|s| s.0 == name) {
                return Err(error!(
                    sqlstate::DUPLICATE_OBJECT,
                    "advice stash \"%s\" already exists", name
                ));
            }
            st.stashes.push((name, BTreeMap::new()));
            void()
        }),
        "pg_drop_advice_stash" => Scalar(|cx, a| {
            let mut st = stashes(cx)?;
            let name = text_arg(&a[0]);
            check_name(&name)?;
            let Some(i) = st.stashes.iter().position(|s| s.0 == name) else {
                return Err(not_exist(&name));
            };
            st.stashes.remove(i);
            void()
        }),
        "pg_set_stashed_advice" => Scalar(|cx, a| {
            let mut st = stashes(cx)?;
            if a[0].is_none() || a[1].is_none() {
                return Ok(None);
            }
            let name = text_arg(&a[0]);
            check_name(&name)?;
            let qid = a[1].as_ref().unwrap().as_i64();
            if qid == 0 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "cannot set advice string for query ID 0"
                ));
            }
            let Some((_, m)) = st.stashes.iter_mut().find(|s| s.0 == name) else {
                return Err(not_exist(&name));
            };
            match &a[2] {
                None => m.remove(&qid),
                Some(d) => m.insert(qid, s(d)),
            };
            void()
        }),
        "pg_get_advice_stashes" => Set(|cx, _| -> Result<Rows> {
            let st = stashes(cx)?;
            rows(
                st.stashes
                    .iter()
                    .map(|(n, m)| vec![txt(n), i64d(m.len() as i64)])
                    .collect(),
            )
        }),
        "pg_get_advice_stash_contents" => Set(|cx, a| -> Result<Rows> {
            let st = stashes(cx)?;
            let name = a[0].as_ref().map(s);
            if let Some(n) = &name {
                check_name(n)?;
            }
            if let Some(n) = &name
                && !st.stashes.iter().any(|s| s.0 == *n)
            {
                return Err(not_exist(n));
            }
            let mut out = Vec::new();
            for (n, m) in st
                .stashes
                .iter()
                .filter(|s| name.as_ref().is_none_or(|x| *x == s.0))
            {
                for (q, adv) in m {
                    out.push(vec![txt(n), i64d(*q), txt(adv)]);
                }
            }
            rows(out)
        }),
        "pg_start_stash_advice_worker" => Scalar(|_, _| {
            // ponytail: no persistence worker
            void()
        }),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn statement_text_ignores_explain_and_spacing() {
        let a = super::statement_text("EXPLAIN (VERBOSE, FORMAT TEXT) \nSELECT 1\n\tFROM t;\n");
        assert_eq!(a, "SELECT 1 FROM t");
        assert_eq!(
            super::statement_text("explain analyze verbose SELECT 1 FROM t"),
            a
        );
        assert_eq!(super::statement_text("SELECT 1   FROM t;"), a);
    }
}
