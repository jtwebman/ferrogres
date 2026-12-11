//! The low-level backup functions (src/backend/access/transam/xlogfuncs.c
//! `pg_backup_start`, `pg_backup_stop`): the backup's state lives in the
//! session until stopped; a session that ends first aborts it (the
//! server's WARNING, xlog.c `do_pg_abort_backup`).

use super::funcs::{FnCx, Native, Rows};
use errors::{Result, error, sqlstate};
use std::sync::atomic::Ordering;
use storage::backup::{self, BackupState};
use types::Datum;

/// `pg_strftime("%Y-%m-%d %H:%M:%S %Z", pg_localtime(t, log_timezone))`:
/// the times of `backup_label` and the backup history file.
pub fn log_time(guc: &guc::Guc, t: i64) -> String {
    let tz = (guc.tzdb()).and_then(|d| d.tzset(guc.str("log_timezone")));
    let tm = tz
        .and_then(|z| z.localtime(t))
        .or_else(|| types::datetime::tz::gmtime(t));
    let Some(t) = tm else {
        return String::new();
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {}",
        t.year + 1900,
        t.mon + 1,
        t.mday,
        t.hour,
        t.min,
        t.sec,
        t.zone.unwrap_or_default()
    )
}

/// A session's running low-level backup: its state and `tablespace_map`.
pub type SessionBackup = Option<(BackupState, String)>;

fn start(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let env = cx.env()?;
    let label = String::from_utf8_lossy(a[0].as_ref().unwrap().as_bytes()).into_owned();
    if env.session.backup.borrow().is_some() {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "a backup is already in progress in this session"
        ));
    }
    // (fast: our checkpoints are always immediate)
    let (state, _, map) = env.xact.cluster().backup_start(&label)?;
    let lsn = state.start;
    *env.session.backup.borrow_mut() = Some((state, map));
    Ok(Some(Datum::from_i64(lsn as i64)))
}

fn stop(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let env = cx.env()?;
    let wait = a[0].as_ref().is_none_or(|d| d.as_bool());
    let Some((mut state, map)) = env.session.backup.borrow_mut().take() else {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "backup is not in progress"
        )
        .hint("Did you call pg_backup_start()?", vec![]));
    };
    let c = env.xact.cluster();
    let guc = env.guc.guc().clone();
    let time = |t| log_time(&guc, t);
    c.backup_stop(&mut state, &time)?;
    if wait {
        let notices = env.session.notices.clone();
        c.backup_wait_archived(&state, &mut |n| notices.borrow_mut().push(n), &|| {
            if env.cancel.load(Ordering::Relaxed) {
                return Err(error!(
                    sqlstate::QUERY_CANCELED,
                    "canceling statement due to user request"
                ));
            }
            Ok(())
        })?;
    }
    let seg = c.seg_size();
    let label = backup::label_content(&state, false, seg, &time);
    Ok(Box::new(std::iter::once(Ok(vec![
        Some(Datum::from_i64(state.stop as i64)),
        Some(Datum::from_bytes(label.into_bytes())),
        Some(Datum::from_bytes(map.into_bytes())),
    ]))))
}

pub fn native(prosrc: &str) -> Option<Native> {
    Some(match prosrc {
        "pg_backup_start" => Native::Scalar(start),
        "pg_backup_stop" => Native::Set(stop),
        _ => return None,
    })
}
