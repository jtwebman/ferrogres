//! src/test/modules/test_custom_stats: custom cumulative statistics of a
//! variable-sized kind (named entries with a description) and a
//! fixed-amount kind (one entry, with a reset time), kept on the ext API's
//! custom stats entries (written at clean shutdown, lost after a crash).

use ext::{Cx, Datum, Function, Library, Registry, Result, Rows, args, error, sqlstate};

type Args<'a> = &'a [Option<Datum>];

fn text(a: Args, i: usize) -> String {
    String::from_utf8_lossy(a[i].as_ref().unwrap().as_bytes()).into_owned()
}

fn rows(v: Vec<Vec<Option<Datum>>>) -> Result<Rows> {
    Ok(Box::new(v.into_iter().map(Ok)))
}

fn s(v: &str) -> Option<Datum> {
    Some(Datum::from_bytes(v.as_bytes().to_vec()))
}

// --- test_custom_var_stats (PGSTAT_KIND_TEST_CUSTOM_VAR_STATS) ---

const VAR: &str = "test_custom_var_stats";

pub const VAR_LIBRARY: Library = Library {
    name: VAR,
    register: |r: &mut Registry| {
        r.add("test_custom_stats_var_create", Function::WithCx(var_create));
        r.add("test_custom_stats_var_update", Function::WithCx(var_update));
        r.add("test_custom_stats_var_drop", Function::WithCx(var_drop));
        r.add(
            "test_custom_stats_var_report",
            Function::WithCxSet(var_report),
        );
    },
};

/// An entry: numcalls (8 bytes), then the description if there is one.
fn var_encode(calls: i64, desc: Option<&str>) -> Vec<u8> {
    let mut v = calls.to_le_bytes().to_vec();
    if let Some(d) = desc {
        v.extend(d.as_bytes());
        v.push(0);
    }
    v
}

fn var_decode(b: &[u8]) -> (i64, Option<String>) {
    let calls = i64::from_le_bytes(b[..8].try_into().unwrap());
    let desc = b
        .get(8..)
        .filter(|d| !d.is_empty())
        .map(|d| String::from_utf8_lossy(&d[..d.len() - 1]).into_owned());
    (calls, desc)
}

// matches test_custom_var_stats.c test_custom_stats_var_create
fn var_create(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let (name, desc) = (text(a, 0), text(a, 1));
    if name.len() >= 64 {
        return Err(error!(
            sqlstate::NAME_TOO_LONG,
            "custom statistic name \"%s\" is too long",
            name.as_str()
        )
        .detail("Name must be less than %d characters.", args![64]));
    }
    cx.custom_stat_update(VAR, &name, &mut |_| Some(var_encode(0, Some(&desc))))?;
    Ok(None)
}

// matches test_custom_var_stats.c test_custom_stats_var_update: a missing
// entry is made, without a description
fn var_update(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    cx.custom_stat_update(VAR, &text(a, 0), &mut |old| {
        let (calls, desc) = old.map_or((0, None), var_decode);
        Some(var_encode(calls + 1, desc.as_deref()))
    })?;
    Ok(None)
}

fn var_drop(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    cx.custom_stat_update(VAR, &text(a, 0), &mut |_| None)?;
    Ok(None)
}

fn var_report(cx: &dyn Cx, a: Args) -> Result<Rows> {
    let name = text(a, 0);
    let Some(b) = cx.custom_stat_get(VAR, &name)? else {
        return rows(vec![]);
    };
    let (calls, desc) = var_decode(&b);
    rows(vec![vec![
        s(&name),
        Some(Datum::from_i64(calls)),
        desc.as_deref().and_then(s),
    ]])
}

// --- test_custom_fixed_stats (PGSTAT_KIND_TEST_CUSTOM_FIXED_STATS) ---

const FIXED: &str = "test_custom_fixed_stats";

pub const FIXED_LIBRARY: Library = Library {
    name: FIXED,
    register: |r: &mut Registry| {
        r.add(
            "test_custom_stats_fixed_update",
            Function::WithCx(fixed_update),
        );
        r.add(
            "test_custom_stats_fixed_reset",
            Function::WithCx(fixed_reset),
        );
        r.add(
            "test_custom_stats_fixed_report",
            Function::WithCxSet(fixed_report),
        );
    },
};

/// numcalls and the reset time (0: none) of the one entry; with no entry,
/// the crash-recovery reset time stands in.
fn fixed_get(cx: &dyn Cx) -> Result<(i64, i64)> {
    Ok(match cx.custom_stat_get(FIXED, "")? {
        Some(b) => (
            i64::from_le_bytes(b[..8].try_into().unwrap()),
            i64::from_le_bytes(b[8..16].try_into().unwrap()),
        ),
        None => (0, cx.custom_stats_reset_time()?),
    })
}

fn fixed_put(cx: &dyn Cx, f: impl Fn(i64, i64) -> (i64, i64)) -> Result<()> {
    let (calls, ts) = fixed_get(cx)?;
    let (c, t) = f(calls, ts);
    let mut v = c.to_le_bytes().to_vec();
    v.extend(t.to_le_bytes());
    cx.custom_stat_update(FIXED, "", &mut |_| Some(v.clone()))
}

fn fixed_update(cx: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    fixed_put(cx, |c, t| (c + 1, t))?;
    Ok(None)
}

fn fixed_reset(cx: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    // GetCurrentTimestamp
    let d = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
    let now = (d.as_secs() as i64 - 946_684_800) * 1_000_000 + i64::from(d.subsec_micros());
    fixed_put(cx, |_, _| (0, now))?;
    Ok(None)
}

fn fixed_report(cx: &dyn Cx, _: Args) -> Result<Rows> {
    let (calls, ts) = fixed_get(cx)?;
    rows(vec![vec![
        Some(Datum::from_i64(calls)),
        (ts != 0).then(|| Datum::from_i64(ts)),
    ]])
}
