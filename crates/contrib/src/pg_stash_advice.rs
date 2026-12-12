//! contrib/pg_stash_advice: named stashes of advice strings by query ID,
//! shared by all sessions (pg_stash_advice.c, stashfuncs.c), which
//! supply pg_plan_advice's advice for the session's
//! `pg_stash_advice.stash_name` (`pgsa_advisor`).
//!
//! ponytail: stashes live in memory only (no pg_stash_advice.persist dump
//! file or worker).

use crate::inspect::{i64d, rows, s, txt};
use ext::hooks::{GucCheck, GucCheckError, GucContext, GucDef, GucKind, GucUnit};
use ext::{Cx, Datum, Function, Library, Registry, Result, Rows, args, error, sqlstate};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

pub const LIBRARY: Library = Library {
    name: "pg_stash_advice",
    register,
};

// matches contrib/pg_stash_advice/pg_stash_advice.c _PG_init
// (pg_stash_advice.persist exists only when preloaded; not here)
static PERSIST_INTERVAL: GucDef = GucDef {
    name: "pg_stash_advice.persist_interval",
    short_desc: "Interval between advice stash saves, in seconds.",
    long_desc: None,
    context: GucContext::Sighup,
    unit: GucUnit::S,
    flags: 0,
    kind: GucKind::Int {
        boot: 30,
        min: 0,
        max: 3600,
    },
};

static STASH_NAME: GucDef = GucDef {
    name: "pg_stash_advice.stash_name",
    short_desc: "Name of the advice stash to be used in this session.",
    long_desc: None,
    context: GucContext::Userset,
    unit: GucUnit::None,
    flags: 0,
    kind: GucKind::Str {
        boot: Some(""),
        check: Some(check_name_guc),
    },
};

fn register(r: &mut Registry) {
    // (load_external_function("pg_plan_advice", ...): its advisor list)
    r.requires("pg_plan_advice");
    // If compute_query_id = auto, we would like query IDs.
    r.enable_query_id();
    r.guc(&PERSIST_INTERVAL);
    r.guc(&STASH_NAME);
    r.reserve_guc_prefix("pg_stash_advice");
    for (sym, f) in [
        ("pg_create_advice_stash", create as ext::CxFn),
        ("pg_drop_advice_stash", drop),
        ("pg_set_stashed_advice", set),
        // ponytail: no persistence worker
        ("pg_start_stash_advice_worker", |cx, _| {
            stashes(cx)?;
            void()
        }),
    ] {
        r.add(sym, Function::WithCx(f));
    }
    r.add("pg_get_advice_stashes", Function::WithCxSet(get_stashes));
    r.add(
        "pg_get_advice_stash_contents",
        Function::WithCxSet(get_contents),
    );
}

/// The stashes: name -> (query ID -> advice string), in creation order.
#[derive(Debug, Default)]
struct Stashes {
    stashes: Vec<(String, BTreeMap<i64, String>)>,
}

/// The stashes of the cluster (its dynamic shared memory); loads the
/// library the way calling one of its functions does.
fn stashes(cx: &dyn Cx) -> Result<Arc<Mutex<Stashes>>> {
    cx.load_library("pg_stash_advice")?;
    let st = cx.shared_state("pg_stash_advice", &mut || {
        Arc::new(Mutex::new(Stashes::default()))
    })?;
    Ok(st
        .downcast::<Mutex<Stashes>>()
        .expect("pg_stash_advice's shared state"))
}

/// `pgsa_advisor`: the stashed advice for query `query_id` (0: none) in
/// the session's stash.
pub(crate) fn advice_for(cx: &dyn Cx, query_id: i64) -> Result<Option<String>> {
    let name = cx.guc("pg_stash_advice.stash_name")?.unwrap_or_default();
    if query_id == 0 || name.is_empty() {
        return Ok(None);
    }
    let st = stashes(cx)?;
    let st = st.lock().unwrap();
    let Some((_, m)) = st.stashes.iter().find(|s| s.0 == name) else {
        return Ok(None);
    };
    Ok(m.get(&query_id).cloned())
}

fn is_identifier(s: &str) -> bool {
    !s.starts_with(|c: char| c.is_ascii_digit())
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// `pgsa_check_stash_name`.
fn check_name(s: &str) -> Result<()> {
    let bad = |m: &'static str| {
        Err(ext::Error::new(
            ext::Level::Error,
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
fn check_name_guc(_: &GucCheck, s: &str) -> std::result::Result<(), GucCheckError> {
    if s.len() + 1 > 64 {
        return Err(GucCheckError::detail(
            "Advice stash names may not be longer than %d bytes.",
            args![63],
        ));
    }
    if !s.is_ascii() {
        return Err(GucCheckError::detail(
            "Advice stash name must not contain non-ASCII characters.",
            vec![],
        ));
    }
    if !is_identifier(s) {
        return Err(GucCheckError::detail(
            "Advice stash name must begin with a letter or underscore and contain only letters, digits, and underscores.",
            vec![],
        ));
    }
    Ok(())
}

fn not_exist(name: &str) -> ext::Error {
    error!(
        sqlstate::INVALID_PARAMETER_VALUE,
        "advice stash \"%s\" does not exist", name
    )
}

fn text_arg(a: &Option<Datum>) -> String {
    a.as_ref().map(s).unwrap_or_default()
}

fn void() -> Result<Option<Datum>> {
    Ok(Some(Datum::from_word(0)))
}

// matches contrib/pg_stash_advice/stashfuncs.c pg_create_advice_stash
fn create(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let st = stashes(cx)?;
    let mut st = st.lock().unwrap();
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
}

// matches contrib/pg_stash_advice/stashfuncs.c pg_drop_advice_stash
fn drop(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let st = stashes(cx)?;
    let mut st = st.lock().unwrap();
    let name = text_arg(&a[0]);
    check_name(&name)?;
    let Some(i) = st.stashes.iter().position(|s| s.0 == name) else {
        return Err(not_exist(&name));
    };
    st.stashes.remove(i);
    void()
}

// matches contrib/pg_stash_advice/stashfuncs.c pg_set_stashed_advice
fn set(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let st = stashes(cx)?;
    let mut st = st.lock().unwrap();
    let (Some(_), Some(qid)) = (&a[0], &a[1]) else {
        return Ok(None);
    };
    let name = text_arg(&a[0]);
    check_name(&name)?;
    let qid = qid.as_i64();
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
}

// matches contrib/pg_stash_advice/stashfuncs.c pg_get_advice_stashes
fn get_stashes(cx: &dyn Cx, _: &[Option<Datum>]) -> Result<Rows> {
    let st = stashes(cx)?;
    let st = st.lock().unwrap();
    rows(
        (st.stashes.iter())
            .map(|(n, m)| vec![txt(n), i64d(m.len() as i64)])
            .collect(),
    )
}

// matches contrib/pg_stash_advice/stashfuncs.c pg_get_advice_stash_contents
fn get_contents(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let st = stashes(cx)?;
    let st = st.lock().unwrap();
    let name = a[0].as_ref().map(s);
    if let Some(n) = &name {
        check_name(n)?;
        if !st.stashes.iter().any(|s| s.0 == *n) {
            return Err(not_exist(n));
        }
    }
    let mut out = Vec::new();
    for (n, m) in (st.stashes.iter()).filter(|s| name.as_ref().is_none_or(|x| *x == s.0)) {
        for (q, adv) in m {
            out.push(vec![txt(n), i64d(*q), txt(adv)]);
        }
    }
    rows(out)
}
