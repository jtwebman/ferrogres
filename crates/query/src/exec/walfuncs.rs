//! WAL file name functions (src/backend/access/transam/xlogfuncs.c:
//! `pg_split_walfile_name`, `pg_walfile_name`, `pg_walfile_name_offset`)
//! and the `pg_control_*` functions (src/backend/utils/misc/pg_controldata.c),
//! the latter from the control file read at startup.

use super::funcs::{FnCx, Native, Rows};
use errors::{Result, error, sqlstate};
use std::sync::atomic::Ordering;
use types::Datum;

fn text(s: String) -> Option<Datum> {
    Some(Datum::from_bytes(s.into_bytes()))
}

fn one(row: Vec<Option<Datum>>) -> Result<Rows> {
    Ok(Box::new(std::iter::once(Ok(row))))
}

/// `XLogFileName`.
fn file_name(tli: u32, segno: u64, seg_size: u64) -> String {
    let per_id = 0x1_0000_0000 / seg_size;
    format!("{:08X}{:08X}{:08X}", tli, segno / per_id, segno % per_id)
}

fn seg_geometry(cx: &FnCx) -> Result<(u64, u32)> {
    cx.env()?.xact.cluster().wal_geometry()
}

fn split_walfile_name(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let Some(name) = &a[0] else {
        return one(vec![None, None]);
    };
    let fname = String::from_utf8_lossy(name.as_bytes()).into_owned();
    let up = fname.to_ascii_uppercase();
    // IsXLogFileName
    if up.len() != 24
        || !up
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'A'..=b'F').contains(&c))
    {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid WAL file name \"%s\"",
            fname.as_str()
        ));
    }
    let (seg_size, _) = seg_geometry(cx)?;
    let hex = |r: std::ops::Range<usize>| u64::from_str_radix(&up[r], 16).unwrap();
    let (tli, log, seg) = (hex(0..8), hex(8..16), hex(16..24));
    let segno = log * (0x1_0000_0000 / seg_size) + seg;
    one(vec![
        Some(Datum::from_bytes(types::numeric_in(
            &segno.to_string(),
            -1,
        )?)),
        Some(Datum::from_i64(tli as i64)),
    ])
}

fn walfile_name(
    cx: &FnCx,
    a: &[Option<Datum>],
    offset: bool,
) -> Result<Option<Vec<Option<Datum>>>> {
    let lsn = a[0].as_ref().unwrap().as_i64() as u64;
    let (seg_size, tli) = seg_geometry(cx)?;
    let name = file_name(tli, lsn / seg_size, seg_size);
    Ok(Some(if offset {
        vec![text(name), Some(Datum::from_i32((lsn % seg_size) as i32))]
    } else {
        vec![text(name)]
    }))
}

fn lsn_or_null(l: u64) -> Option<Datum> {
    (l != 0).then(|| Datum::from_i64(l as i64))
}

/// xlogfuncs.c's `RecoveryInProgress()` check of the recovery control
/// functions.
fn check_recovery(c: &storage::Cluster) -> Result<()> {
    if c.in_recovery() {
        return Ok(());
    }
    Err(error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "recovery is not in progress"
    )
    .hint(
        "Recovery control functions can only be executed during recovery.",
        vec![],
    ))
}

/// The WAL control functions' `RecoveryInProgress()` check
/// (`pg_current_wal_lsn` & co.).
pub(crate) fn check_not_recovery(c: &storage::Cluster) -> Result<()> {
    if !c.in_recovery() {
        return Ok(());
    }
    Err(error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "recovery is in progress"
    )
    .hint(
        "WAL control functions cannot be executed during recovery.",
        vec![],
    ))
}

/// `pg_wal_replay_pause` / `pg_wal_replay_resume`: not once promotion began.
fn check_not_promoting(c: &storage::Cluster, f: &str) -> Result<()> {
    check_recovery(c)?;
    if c.recovery.promote.load(Ordering::SeqCst) {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "standby promotion is ongoing"
        )
        .hint(
            "%s cannot be executed after promotion is triggered.",
            errors::args![f.to_string()],
        ));
    }
    Ok(())
}

/// xlogfuncs.c `pg_promote(wait, wait_seconds)`.
fn promote(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let env = cx.env()?;
    let c = env.xact.cluster();
    check_recovery(c)?;
    let wait = a[0].as_ref().is_none_or(|d| d.as_bool());
    let secs = a.get(1).and_then(|d| d.as_ref()).map_or(60, |d| d.as_i32());
    if secs <= 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "\"wait_seconds\" must not be negative or zero"
        ));
    }
    c.recovery.promote.store(true, Ordering::SeqCst);
    c.recovery.wake();
    if !wait {
        return Ok(Some(Datum::from_bool(true)));
    }
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs as u64);
    while std::time::Instant::now() < end {
        if !c.in_recovery() {
            return Ok(Some(Datum::from_bool(true)));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    env.session.notices.borrow_mut().push(errors::PgError::new(
        errors::Severity::Warning,
        sqlstate::WARNING,
        if secs == 1 {
            "server did not promote within %d second"
        } else {
            "server did not promote within %d seconds"
        },
        errors::args![secs],
    ));
    Ok(Some(Datum::from_bool(false)))
}

/// walreceiver.c `pg_stat_get_wal_receiver`: no row without a receiver.
fn wal_receiver(cx: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    const ROLE_PG_READ_ALL_STATS: storage::Oid = 3375;
    let env = cx.env()?;
    let c = env.xact.cluster();
    let Some(w) = c.recovery.walrcv.lock().unwrap().clone() else {
        return Ok(Box::new(std::iter::empty()));
    };
    if w.pid == 0 {
        return Ok(Box::new(std::iter::empty()));
    }
    let mut r = vec![None; 15];
    r[0] = Some(Datum::from_i32(w.pid));
    if cx
        .io
        .cat
        .has_privs_of_role(env.role, ROLE_PG_READ_ALL_STATS)
    {
        let ts = |t: i64| (t != 0).then(|| Datum::from_i64(t));
        r[1] = text(w.status.to_string());
        r[2] = lsn_or_null(w.receive_start_lsn);
        r[3] = Some(Datum::from_i32(w.receive_start_tli as i32));
        r[4] = lsn_or_null(w.written);
        r[5] = lsn_or_null(w.flushed);
        r[6] = Some(Datum::from_i32(w.received_tli as i32));
        r[7] = ts(w.last_send);
        r[8] = ts(w.last_receipt);
        r[9] = lsn_or_null(w.latest_end);
        r[10] = ts(w.latest_end_time);
        r[11] = (!w.slot_name.is_empty())
            .then(|| text(w.slot_name.clone()))
            .flatten();
        r[12] = text(w.sender_host.clone());
        r[13] = Some(Datum::from_i32(w.sender_port));
        r[14] = text(w.conninfo.clone());
    }
    one(r)
}

/// `GetRecoveryPauseStateString`.
fn pause_state(c: &storage::Cluster) -> Option<Datum> {
    text(
        match c.recovery.pause.load(Ordering::SeqCst) {
            storage::standby::NOT_PAUSED => "not paused",
            storage::standby::PAUSE_REQUESTED => "pause requested",
            _ => "paused",
        }
        .to_string(),
    )
}

/// xlogfuncs.c `pg_stat_get_recovery`: no row out of recovery or without
/// `pg_read_all_stats`.
// ponytail: replayEndRecPtr (the record being replayed) is the last
// replayed one's end; no currentChunkStartTime.
fn stat_recovery(cx: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    const ROLE_PG_READ_ALL_STATS: storage::Oid = 3375;
    let env = cx.env()?;
    let c = env.xact.cluster();
    if !c.in_recovery()
        || !cx
            .io
            .cat
            .has_privs_of_role(env.role, ROLE_PG_READ_ALL_STATS)
    {
        return Ok(Box::new(std::iter::empty()));
    }
    let r = &c.recovery;
    let end = r.replay_end.load(Ordering::SeqCst);
    let tli = (end != 0).then(|| Datum::from_i32(r.replay_tli.load(Ordering::SeqCst) as i32));
    let xtime = r.last_xact_time.load(Ordering::SeqCst);
    one(vec![
        Some(Datum::from_bool(r.promote.load(Ordering::SeqCst))),
        lsn_or_null(r.replay_read.load(Ordering::SeqCst)),
        lsn_or_null(end),
        tli.clone(),
        lsn_or_null(end),
        tli,
        (xtime != 0).then(|| Datum::from_i64(xtime)),
        None,
        pause_state(c),
    ])
}

pub fn native(prosrc: &str) -> Option<Native> {
    Some(match prosrc {
        // xlogfuncs.c recovery information and control
        "pg_is_in_recovery" => Native::Scalar(|cx, _| {
            Ok(Some(Datum::from_bool(
                cx.env()?.xact.cluster().in_recovery(),
            )))
        }),
        "pg_last_wal_receive_lsn" => Native::Scalar(|cx, _| {
            let c = cx.env()?.xact.cluster().clone();
            Ok(lsn_or_null(c.recovery.received.load(Ordering::SeqCst)))
        }),
        "pg_last_wal_replay_lsn" => Native::Scalar(|cx, _| {
            let c = cx.env()?.xact.cluster().clone();
            Ok(lsn_or_null(c.recovery.replay_end.load(Ordering::SeqCst)))
        }),
        "pg_last_xact_replay_timestamp" => Native::Scalar(|cx, _| {
            let c = cx.env()?.xact.cluster().clone();
            let t = c.recovery.last_xact_time.load(Ordering::SeqCst);
            Ok((t != 0).then(|| Datum::from_i64(t)))
        }),
        "pg_promote" => Native::Scalar(promote),
        // xlogfuncs.c pg_create_restore_point
        "pg_create_restore_point" => Native::Scalar(|cx, a| {
            let env = cx.env()?;
            let c = env.xact.cluster();
            check_not_recovery(c)?;
            if env.guc.guc().enum_str("wal_level") == "minimal" {
                return Err(error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "WAL level not sufficient for creating a restore point"
                )
                .hint(
                    "\"wal_level\" must be set to \"replica\" or \"logical\" at server start.",
                    vec![],
                ));
            }
            let name = String::from_utf8_lossy(a[0].as_ref().map_or(&[][..], |d| d.as_bytes()))
                .into_owned();
            if name.len() >= 64 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "value too long for restore point (maximum %d characters)", 63
                ));
            }
            let lsn = c.restore_point(&name)?;
            env.session.notices.borrow_mut().push(errors::report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "restore point \"%s\" created at %X/%08X",
                name,
                (lsn >> 32) as u32,
                lsn as u32
            ));
            Ok(Some(Datum::from_i64(lsn as i64)))
        }),
        "pg_wal_replay_pause" => Native::Scalar(|cx, _| {
            let c = cx.env()?.xact.cluster().clone();
            check_not_promoting(&c, "pg_wal_replay_pause()")?;
            let r = &c.recovery;
            let _ = r.pause.compare_exchange(
                storage::standby::NOT_PAUSED,
                storage::standby::PAUSE_REQUESTED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
            // WakeupRecovery: the startup process confirms the pause
            r.wake();
            Ok(Some(Datum::ByVal(0)))
        }),
        "pg_wal_replay_resume" => Native::Scalar(|cx, _| {
            let c = cx.env()?.xact.cluster().clone();
            check_not_promoting(&c, "pg_wal_replay_resume()")?;
            c.recovery
                .pause
                .store(storage::standby::NOT_PAUSED, Ordering::SeqCst);
            c.recovery.wake();
            Ok(Some(Datum::ByVal(0)))
        }),
        "pg_is_wal_replay_paused" => Native::Scalar(|cx, _| {
            let c = cx.env()?.xact.cluster().clone();
            check_recovery(&c)?;
            let p = c.recovery.pause.load(Ordering::SeqCst);
            Ok(Some(Datum::from_bool(p != storage::standby::NOT_PAUSED)))
        }),
        "pg_get_wal_replay_pause_state" => Native::Scalar(|cx, _| {
            let c = cx.env()?.xact.cluster().clone();
            check_recovery(&c)?;
            Ok(pause_state(&c))
        }),
        "pg_stat_get_wal_receiver" => Native::Set(wal_receiver),
        "pg_stat_get_recovery" => Native::Set(stat_recovery),
        "pg_split_walfile_name" => Native::Set(split_walfile_name),
        // xlogfuncs.c pg_current_wal_insert_lsn, pg_current_wal_flush_lsn
        "pg_current_wal_insert_lsn" => Native::Scalar(|cx, _| {
            check_not_recovery(cx.env()?.xact.cluster())?;
            let lsn = cx.env()?.xact.cluster().insert_lsn()?;
            Ok(Some(Datum::from_i64(lsn as i64)))
        }),
        "pg_current_wal_flush_lsn" => Native::Scalar(|cx, _| {
            check_not_recovery(cx.env()?.xact.cluster())?;
            let lsn = cx.env()?.xact.cluster().wal_flush_info()?.0;
            Ok(Some(Datum::from_i64(lsn as i64)))
        }),
        "pg_walfile_name" => {
            Native::Scalar(|cx, a| Ok(walfile_name(cx, a, false)?.and_then(|mut r| r.remove(0))))
        }
        "pg_walfile_name_offset" => Native::Set(|cx, a| match walfile_name(cx, a, true)? {
            Some(r) => one(r),
            None => Ok(Box::new(std::iter::empty())),
        }),
        "pg_control_system" => Native::Set(|cx, _| {
            let c = &cx.env()?.xact.cluster().control;
            one(vec![
                Some(Datum::from_i32(c.pg_control_version as i32)),
                Some(Datum::from_i32(c.catalog_version_no as i32)),
                Some(Datum::from_i64(c.system_identifier as i64)),
                Some(Datum::from_i64(file_mtime(cx, "global/pg_control"))),
            ])
        }),
        "pg_control_checkpoint" => Native::Set(|cx, _| {
            let env = cx.env()?;
            // as of now: a restartpoint or promotion moves it
            let c = &storage::control::ControlFile::read(&env.xact.cluster().smgr)?;
            let (seg_size, _) = seg_geometry(cx)?;
            let xid = |x: u32| Some(Datum::from_i32(x as i32));
            one(vec![
                Some(Datum::from_i64(c.checkpoint as i64)),
                Some(Datum::from_i64(c.redo as i64)),
                text(file_name(c.timeline, c.redo / seg_size, seg_size)),
                Some(Datum::from_i32(c.timeline as i32)),
                Some(Datum::from_i32(c.timeline as i32)),
                Some(Datum::from_bool(env.guc.guc().bool("full_page_writes"))),
                Some(Datum::from_bool(false)),
                text(format!("{}:{}", c.next_xid >> 32, c.next_xid as u32)),
                Some(Datum::from_oid(c.next_oid)),
                xid(c.next_multi),
                Some(Datum::from_i64(c.next_multi_offset as i64)),
                xid(c.oldest_xid),
                Some(Datum::from_oid(c.oldest_xid_db)),
                xid(c.oldest_active_xid),
                xid(c.oldest_multi),
                Some(Datum::from_oid(c.oldest_multi_db)),
                xid(0),
                xid(0),
                Some(Datum::from_i64(file_mtime(cx, "global/pg_control"))),
            ])
        }),
        "pg_control_recovery" => Native::Set(|cx, _| {
            let c = storage::control::ControlFile::read(&cx.env()?.xact.cluster().smgr)?;
            let at = |o: usize| u64::from_le_bytes(c.raw[o..o + 8].try_into().unwrap());
            one(vec![
                Some(Datum::from_i64(at(144) as i64)),
                Some(Datum::from_i32(at(152) as u32 as i32)),
                Some(Datum::from_i64(at(160) as i64)),
                Some(Datum::from_i64(at(168) as i64)),
                Some(Datum::from_bool(c.raw[176] != 0)),
            ])
        }),
        "pg_control_init" => Native::Set(|cx, _| {
            let (seg_size, _) = seg_geometry(cx)?;
            let c = &cx.env()?.xact.cluster().control;
            let i = |v: i32| Some(Datum::from_i32(v));
            one(vec![
                i(8),
                i(8192),
                i(131072),
                i(8192),
                i(seg_size as i32),
                i(64),
                i(32),
                i(1996),
                i(2048),
                Some(Datum::from_bool(true)),
                i(c.data_checksum_version as i32),
                Some(Datum::from_bool(c.default_char_signedness)),
            ])
        }),
        _ => return None,
    })
}

/// A file's modification time as a timestamptz (microseconds since 2000).
pub(super) fn to_timestamptz(t: std::time::SystemTime) -> i64 {
    let d = t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    (d.as_secs() as i64 - 946_684_800) * 1_000_000 + d.subsec_micros() as i64
}

fn file_mtime(cx: &FnCx, rel: &str) -> i64 {
    cx.env()
        .ok()
        .and_then(|e| {
            std::fs::metadata(e.xact.cluster().smgr.root().join(rel))
                .and_then(|m| m.modified())
                .ok()
        })
        .map_or(0, to_timestamptz)
}
