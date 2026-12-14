//! WAIT FOR LSN (src/backend/commands/wait.c `ExecWaitStmt`,
//! src/backend/access/transam/xlogwait.c `WaitForLSN`).

use crate::analyze::Cx;
use crate::utility::UtilityResult;
use crate::{Column, QueryCtx};
use errors::{PgError, Result, args, error, sqlstate};
use parser::ast::Stmt;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use storage::Cluster;

pub(crate) fn handles(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Wait(_))
}

/// `WaitStmtResultDesc`: one text column.
pub fn result_columns() -> Vec<Column> {
    vec![Column {
        name: "status".into(),
        table_oid: 0,
        column: 0,
        type_oid: types::typoid::TEXT,
        type_size: -1,
        type_modifier: -1,
    }]
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Replay,
    Write,
    Flush,
    PrimaryFlush,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Replay => "standby_replay",
            Mode::Write => "standby_write",
            Mode::Flush => "standby_flush",
            Mode::PrimaryFlush => "primary_flush",
        }
    }
    fn verb(self) -> &'static str {
        match self {
            Mode::Replay => "replayed",
            Mode::Write => "written",
            _ => "flushed",
        }
    }
}

/// `GetCurrentLSNForWaitType`.
fn current(c: &Cluster, mode: Mode) -> Result<u64> {
    let rec = &c.recovery;
    let replay = rec.replay_end.load(Ordering::SeqCst);
    Ok(match mode {
        Mode::Replay => replay,
        Mode::Write => {
            let w = rec.walrcv.lock().unwrap_or_else(|e| e.into_inner());
            replay.max(w.as_ref().map_or(0, |s| s.written))
        }
        Mode::Flush => replay.max(rec.received.load(Ordering::SeqCst)),
        Mode::PrimaryFlush => c.wal_flush_info()?.0,
    })
}

enum Res {
    Success,
    Timeout,
    NotInRecovery,
}

/// `WaitForLSN`.
// ponytail: the sleep wakes at once on replay/receive/promotion; it also
// wakes every 100 ms to see a cancel (no latch for the cancel flag), and
// primary_flush has no flush signal, so it polls at that rate.
fn wait_for_lsn(ctx: &QueryCtx, mode: Mode, target: u64, timeout_ms: i32) -> Result<Res> {
    let c = ctx.xact.cluster();
    let end = (timeout_ms > 0).then(|| Instant::now() + Duration::from_millis(timeout_ms as u64));
    // matches src/backend/access/transam/xlogwait.c WaitLSNWaitEvents
    use storage::wait_event as we;
    let _w = c.io.wait.start(match mode {
        Mode::Replay => we::WAIT_FOR_WAL_REPLAY,
        Mode::Write => we::WAIT_FOR_WAL_WRITE,
        Mode::Flush | Mode::PrimaryFlush => we::WAIT_FOR_WAL_FLUSH,
    });
    let pid = ctx.session.backend_pid;
    struct Registered<'a>(&'a Cluster, i32);
    impl Drop for Registered<'_> {
        fn drop(&mut self) {
            self.0.recovery.remove_waiter(self.1);
        }
    }
    let _reg = Registered(c, pid);
    loop {
        let cur = current(c, mode)?;
        if mode != Mode::PrimaryFlush && !c.in_recovery() {
            let cur = current(c, mode)?;
            return Ok(
                if c.recovery.promote.load(Ordering::SeqCst) && target <= cur {
                    Res::Success
                } else {
                    Res::NotInRecovery
                },
            );
        }
        if target <= cur {
            return Ok(Res::Success);
        }
        ctx.xact.check_cancel()?;
        if ctx.cancel.load(Ordering::Relaxed) {
            return Err(error!(
                sqlstate::QUERY_CANCELED,
                "canceling statement due to user request"
            ));
        }
        // (re)register: a stale wakeup removed us though the target is not there
        c.recovery.add_waiter(pid, mode.name(), target);
        let mut slice = Duration::from_millis(100);
        if let Some(e) = end {
            let left = e.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(Res::Timeout);
            }
            slice = slice.min(left);
        }
        c.recovery.wait_progress(slice, || {
            ctx.cancel.load(Ordering::Relaxed)
                || !c.recovery.waiter_registered(pid, mode.name(), target)
                || (mode != Mode::PrimaryFlush && !c.in_recovery())
                || current(c, mode).map_or(true, |v| target <= v)
        });
    }
}

/// `test_wait_lsn`'s mode argument.
pub fn mode_name(m: &str) -> Result<&'static str> {
    [Mode::Replay, Mode::Write, Mode::Flush, Mode::PrimaryFlush]
        .iter()
        .map(|m| m.name())
        .find(|n| n.eq_ignore_ascii_case(m))
        .ok_or_else(|| {
            error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "unrecognized WAIT FOR LSN mode \"%s\"", m
            )
        })
}

fn hi(l: u64) -> u32 {
    (l >> 32) as u32
}
fn lo(l: u64) -> u32 {
    l as u32
}

pub(crate) fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let Stmt::Wait(w) = stmt else { unreachable!() };
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let target = types::pg_lsn::pg_lsn_in(&w.lsn_literal)?;
    let (mut timeout, mut throw) = (0, true);
    let mut mode = Mode::Replay;
    let (mut mode_set, mut timeout_set, mut throw_set) = (false, false, false);
    for d in &w.options {
        let pos = |e: PgError| cx.pos(e, d.location);
        let conflicting = || {
            pos(error!(
                sqlstate::SYNTAX_ERROR,
                "conflicting or redundant options"
            ))
        };
        match d.defname.as_str() {
            "mode" => {
                if mode_set {
                    return Err(conflicting());
                }
                mode_set = true;
                let m = crate::vacuum::def_string(d)?;
                mode = match m.to_ascii_lowercase().as_str() {
                    "standby_replay" => Mode::Replay,
                    "standby_write" => Mode::Write,
                    "standby_flush" => Mode::Flush,
                    "primary_flush" => Mode::PrimaryFlush,
                    _ => {
                        return Err(pos(error!(
                            sqlstate::INVALID_PARAMETER_VALUE,
                            "unrecognized value for %s option \"%s\": \"%s\"",
                            "WAIT",
                            &d.defname,
                            &m
                        )));
                    }
                };
            }
            "timeout" => {
                if timeout_set {
                    return Err(conflicting());
                }
                timeout_set = true;
                let t = crate::vacuum::def_string(d)?;
                timeout = match guc::parse_int(&t, guc::GUC_UNIT_MS) {
                    Ok(v) => v,
                    Err(h) => {
                        let mut e = error!(
                            sqlstate::INVALID_PARAMETER_VALUE,
                            "invalid timeout value: \"%s\"", &t
                        );
                        if let Some(h) = h {
                            e = e.hint("%s", args![h]);
                        }
                        return Err(pos(e));
                    }
                };
                if timeout < 0 {
                    return Err(pos(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "timeout cannot be negative"
                    )));
                }
            }
            "no_throw" => {
                if throw_set {
                    return Err(conflicting());
                }
                throw_set = true;
                throw = !crate::copy::def_bool(d)?;
            }
            _ => {
                return Err(pos(error!(
                    sqlstate::SYNTAX_ERROR,
                    "option \"%s\" not recognized", &d.defname
                )));
            }
        }
    }
    // The session holds no snapshot here: tcop runs WAIT without one and
    // refuses it while a REPEATABLE READ snapshot is fixed.
    let c = ctx.xact.cluster();
    if mode == Mode::PrimaryFlush && c.in_recovery() {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "recovery is in progress"
        )
        .hint(
            "Waiting for primary_flush can only be done on a primary server. Use standby_flush mode on a standby server.",
            vec![],
        ));
    }
    // wait.c: an unsatisfied standby wait while holding a lock could wait
    // for recovery that waits for us
    if mode != Mode::PrimaryFlush
        && c.in_recovery()
        && target > current(c, mode)?
        && let Some(m) = ctx
            .xact
            .any_granted_lock()
            .or_else(|| ctx.session.advisory.get().and_then(|s| s.any_held()))
    {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot wait for a standby LSN while holding locks"
        )
        .detail(
            "This session holds a lock on %s, which could make recovery wait for this session while this session waits for recovery.",
            args![m],
        )
        .hint(
            "Release the locks, or execute WAIT before acquiring them.",
            vec![],
        ));
    }
    let status = match wait_for_lsn(ctx, mode, target, timeout)? {
        Res::Success => "success",
        Res::Timeout if throw => {
            let cur = current(c, mode)?;
            let (t, k) = ((hi(target), lo(target)), (hi(cur), lo(cur)));
            return Err(match mode {
                Mode::Replay => error!(
                    sqlstate::QUERY_CANCELED,
                    "timed out while waiting for target LSN %X/%08X to be replayed; current standby_replay LSN %X/%08X",
                    t.0,
                    t.1,
                    k.0,
                    k.1
                ),
                Mode::Write => error!(
                    sqlstate::QUERY_CANCELED,
                    "timed out while waiting for target LSN %X/%08X to be written; current standby_write LSN %X/%08X",
                    t.0,
                    t.1,
                    k.0,
                    k.1
                ),
                Mode::Flush => error!(
                    sqlstate::QUERY_CANCELED,
                    "timed out while waiting for target LSN %X/%08X to be flushed; current standby_flush LSN %X/%08X",
                    t.0,
                    t.1,
                    k.0,
                    k.1
                ),
                Mode::PrimaryFlush => error!(
                    sqlstate::QUERY_CANCELED,
                    "timed out while waiting for target LSN %X/%08X to be flushed; current primary_flush LSN %X/%08X",
                    t.0,
                    t.1,
                    k.0,
                    k.1
                ),
            });
        }
        Res::Timeout => "timeout",
        Res::NotInRecovery if throw => {
            return Err(if c.recovery.promote.load(Ordering::SeqCst) {
                let cur = current(c, mode)?;
                error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "recovery is not in progress"
                )
                .detail(
                    "Recovery ended before target LSN %X/%08X was %s; last %s LSN %X/%08X.",
                    args![
                        hi(target),
                        lo(target),
                        mode.verb(),
                        mode.name(),
                        hi(cur),
                        lo(cur)
                    ],
                )
            } else {
                error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "recovery is not in progress"
                )
                .hint(
                    "Waiting for the %s LSN can only be executed during recovery.",
                    args![mode.name()],
                )
            });
        }
        Res::NotInRecovery => "not in recovery",
    };
    Ok(UtilityResult {
        tag: "WAIT".into(),
        catalog: None,
        notices: Vec::new(),
        rows: Some((result_columns(), vec![vec![Some(status.into())]])),
    })
}
