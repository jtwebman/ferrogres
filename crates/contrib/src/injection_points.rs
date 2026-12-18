//! src/test/modules/injection_points (injection_points.c): the SQL
//! functions over the server's injection points. The callbacks
//! (`injection_error`, `injection_notice`, `injection_wait`) and the wait
//! slots live in the server (storage::injection); the control and script
//! files are ours (`share/extension/`), as stock installs don't ship them.

use ext::{Cx, Datum, Function, Library, Registry, Result, Rows, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "injection_points",
    register,
};

fn register(r: &mut Registry) {
    r.add("injection_points_attach", Function::WithCx(attach));
    r.add(
        "injection_points_attach_func",
        Function::WithCx(attach_func),
    );
    r.add("injection_points_load", Function::WithCx(load));
    // ponytail: no backend-local callback cache, so cached = run
    r.add("injection_points_run", Function::WithCx(run));
    r.add("injection_points_cached", Function::WithCx(run));
    r.add("injection_points_wakeup", Function::WithCx(wakeup));
    r.add("injection_points_set_local", Function::WithCx(set_local));
    r.add("injection_points_detach", Function::WithCx(detach));
    r.add("injection_points_list", Function::WithCxSet(list));
    r.add("removable_cutoff", Function::WithCx(removable_cutoff));
    r.add(
        "injection_points_kill_backend",
        Function::WithCx(kill_backend),
    );
}

/// Ours, not stock's: `pg_ctl kill QUIT|KILL <pid>` (signal 3 or 9) for a
/// backend. Sessions are threads, so a TAP test can't signal one; this
/// makes the server treat backend `pid` as dead of that signal (crash
/// restart). See DEVIATIONS.md.
fn kill_backend(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let int = |i: usize| a.get(i).and_then(|d| d.as_ref()).map_or(0, |d| d.as_i32());
    Ok(Some(Datum::from_bool(cx.kill_backend(int(0), int(1))?)))
}

/// `removable_cutoff` (regress_injection.c): `GetOldestNonRemovableTransactionId(rel)`.
// ponytail: epoch 0 only (xid8 = the 32-bit xid); no autovacuum warning
fn removable_cutoff(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let Some(rel) = a.first().and_then(|d| d.as_ref()) else {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "removable_cutoff(NULL) is not supported"
        ));
    };
    let (i, r) = crate::inspect::open(cx, rel.as_oid())?;
    Ok(Some(Datum::from_i64(
        i.oldest_nonremovable(&r, false)? as i64
    )))
}

type Args<'a> = &'a [Option<Datum>];

fn text(a: Args, i: usize) -> Option<String> {
    (a.get(i)?.as_ref()).map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned())
}

fn void() -> Result<Option<Datum>> {
    Ok(None)
}

/// `injection_point_local`: points attached from now on are this session's.
#[derive(Default)]
struct Local(bool);

fn local(cx: &dyn Cx) -> Result<bool> {
    Ok(ext::lang::session_state::<Local>(cx, "injection_points")?
        .borrow()
        .0)
}

fn attach(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let (name, action) = (
        text(a, 0).unwrap_or_default(),
        text(a, 1).unwrap_or_default(),
    );
    let function = match action.as_str() {
        "error" => "injection_error",
        "notice" => "injection_notice",
        "wait" => "injection_wait",
        _ => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "incorrect action \"%s\" for injection point creation", action
            ));
        }
    };
    cx.injection_point_attach(&name, "injection_points", function, &[], local(cx)?)?;
    void()
}

fn attach_func(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let need = |i, m: &'static str| {
        text(a, i)
            .ok_or_else(|| ext::Error::new(ext::Level::Error, sqlstate::INTERNAL_ERROR, m, vec![]))
    };
    let name = need(0, "injection point name cannot be NULL")?;
    let lib = need(1, "injection point library cannot be NULL")?;
    let function = need(2, "injection point function cannot be NULL")?;
    let data = a
        .get(3)
        .and_then(|d| d.as_ref())
        .map_or(&[][..], |d| d.as_bytes());
    cx.injection_point_attach(&name, &lib, &function, data, false)?;
    void()
}

/// `INJECTION_POINT_LOAD`: nothing to load (the callbacks are built in).
fn load(_: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    void()
}

fn run(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    if let Some(name) = text(a, 0) {
        cx.injection_point_run(&name, text(a, 1).as_deref())?;
    }
    void()
}

fn wakeup(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    cx.injection_point_wakeup(&text(a, 0).unwrap_or_default())?;
    void()
}

/// Points attached by this session from now on run only in it and are
/// detached when it ends (the server's session exit does that).
fn set_local(cx: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    ext::lang::session_state::<Local>(cx, "injection_points")?
        .borrow_mut()
        .0 = true;
    void()
}

fn detach(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let name = text(a, 0).unwrap_or_default();
    if !cx.injection_point_detach(&name)? {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "could not detach injection point \"%s\"", name
        ));
    }
    void()
}

fn list(cx: &dyn Cx, _: Args) -> Result<Rows> {
    let rows = cx.injection_point_list()?.into_iter().map(|p| {
        Ok(p.into_iter()
            .map(|s| Some(Datum::from_bytes(s.into_bytes())))
            .collect())
    });
    Ok(Box::new(rows.collect::<Vec<_>>().into_iter()))
}
