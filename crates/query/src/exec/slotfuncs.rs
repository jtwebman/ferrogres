//! Replication slot and walsender functions (replication/slotfuncs.c
//! `pg_create_physical_replication_slot`, `pg_drop_replication_slot`,
//! `pg_get_replication_slots`; walsender.c `pg_stat_get_wal_senders`),
//! over the cluster's [`storage::slot`] tables.

use super::funcs::{FnCx, Native, Rows};
use errors::{Result, error, sqlstate};
use types::Datum;
use types::datetime::Interval;

fn one(row: Vec<Option<Datum>>) -> Result<Rows> {
    Ok(Box::new(std::iter::once(Ok(row))))
}

fn text(s: &str) -> Option<Datum> {
    Some(Datum::from_bytes(s.as_bytes().to_vec()))
}

fn name(s: &str) -> Option<Datum> {
    Some(Datum::from_bytes(types::name_padded(s)))
}

fn lsn(l: u64) -> Option<Datum> {
    (l != 0).then(|| Datum::from_i64(l as i64))
}

fn ts(t: i64) -> Option<Datum> {
    (t != 0).then(|| Datum::from_i64(t))
}

fn name_arg(d: &Option<Datum>) -> String {
    let b = d.as_ref().map_or(&[][..], |d| d.as_bytes());
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

/// `CheckSlotRequirements`.
pub fn check_slot_requirements(guc: &guc::Guc) -> Result<()> {
    if guc.int("max_replication_slots") == 0 {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "replication slots can only be used if \"%s\" > 0", "max_replication_slots"
        ));
    }
    if guc.show_opt("wal_level").as_deref() == Some("minimal") {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "replication slots can only be used if \"wal_level\" >= \"replica\""
        ));
    }
    Ok(())
}

/// `CheckSlotPermissions` and `CheckSlotRequirements`.
pub(crate) fn check(cx: &FnCx) -> Result<()> {
    check_permissions(cx)?;
    check_slot_requirements(&cx.env()?.guc.guc())
}

/// `CheckSlotPermissions`.
pub(crate) fn check_permissions(cx: &FnCx) -> Result<()> {
    let env = cx.env()?;
    let ok = (cx.io.cat.authid(env.role)).is_some_and(|r| r.rolsuper || r.rolreplication);
    if !ok {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to use replication slots"
        )
        .detail(
            "Only roles with the %s attribute may use replication slots.",
            errors::args!["REPLICATION"],
        ));
    }
    Ok(())
}

/// `pg_create_physical_replication_slot(name, immediately_reserve, temporary)`.
fn create_physical(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    check(cx)?;
    let env = cx.env()?;
    let n = name_arg(&a[0]);
    let flag = |i: usize| {
        a.get(i)
            .and_then(|d| d.as_ref())
            .is_some_and(|d| d.as_bool())
    };
    let (reserve, temporary) = (flag(1), flag(2));
    let cluster = env.xact.cluster();
    let redo = match reserve {
        true => Some(cluster.wal_flush_info()?.3),
        false => None,
    };
    let max = env.guc.guc().int("max_replication_slots").max(0) as usize;
    let pid = env.session.backend_pid;
    (cluster.slots).create(&cluster.smgr, (&n, temporary), max, redo, pid)?;
    cluster.slots.release(&n, pid);
    one(vec![name(&n), redo.and_then(lsn)])
}

/// `pg_get_replication_slots`.
fn get_slots(cx: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    let cluster = cx.env()?.xact.cluster();
    let rows: Vec<_> = (cluster.slots.list().into_iter())
        .map(|s| {
            let physical = s.database() == 0;
            let restart = s.restart_lsn();
            let xid = |x: u32| (x != 0).then(|| Datum::from_i32(x as i32));
            use storage::xlog::WalAvailability as A;
            let (mut avail, safe) = match s.invalidated() {
                0 => (cluster.slot_wal_status(restart)).unwrap_or((
                    if restart == 0 {
                        A::InvalidLsn
                    } else {
                        A::Reserved
                    },
                    None,
                )),
                _ => (A::Removed, None),
            };
            // a live process may have moved on past the removed segment
            if avail == A::Removed && restart != 0 && s.active_pid.is_some() {
                avail = A::Unreserved;
            }
            let wal_status = match avail {
                A::InvalidLsn => None,
                A::Reserved => text("reserved"),
                A::Extended => text("extended"),
                A::Unreserved => text("unreserved"),
                A::Removed => text("lost"),
            };
            let safe = safe.filter(|_| avail != A::Removed).map(Datum::from_i64);
            let cause = s.invalidated();
            use storage::slot::{RS_INVAL_HORIZON, RS_INVAL_WAL_LEVEL};
            Ok(vec![
                name(&s.name()),
                if physical { None } else { name(&s.plugin()) },
                text(if physical { "physical" } else { "logical" }),
                (!physical).then(|| Datum::from_oid(s.database())),
                Some(Datum::from_bool(s.temporary())),
                Some(Datum::from_bool(s.active_pid.is_some())),
                s.active_pid.map(Datum::from_i32),
                xid(s.xmin()),
                xid(s.catalog_xmin()),
                lsn(restart),
                lsn(s.confirmed_flush()),
                wal_status,
                safe,
                Some(Datum::from_bool(s.two_phase())),
                if s.two_phase() {
                    lsn(s.two_phase_at())
                } else {
                    None
                },
                ts(s.inactive_since),
                (!physical).then(|| {
                    Datum::from_bool(matches!(cause, RS_INVAL_HORIZON | RS_INVAL_WAL_LEVEL))
                }),
                (cause != 0)
                    .then(|| text(storage::slot::invalidation_cause_name(cause)))
                    .flatten(),
                Some(Datum::from_bool(s.failover())),
                Some(Datum::from_bool(s.synced())),
                storage::slot::slotsync_skip_reason_name(s.slotsync_skip_reason).and_then(text),
            ])
        })
        .collect();
    Ok(Box::new(rows.into_iter()))
}

/// `pg_stat_get_wal_senders`.
fn wal_senders(cx: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    const ROLE_PG_READ_ALL_STATS: storage::Oid = 3375;
    let env = cx.env()?;
    let cluster = env.xact.cluster();
    let all = cx
        .io
        .cat
        .has_privs_of_role(env.role, ROLE_PG_READ_ALL_STATS);
    let lag = |us: i64| {
        (us >= 0).then(|| {
            Interval {
                time: us,
                day: 0,
                month: 0,
            }
            .datum()
        })
    };
    let sync = cluster.syncrep.states(&cluster.walsnds);
    let rows: Vec<_> = (cluster.walsnds.list().into_iter())
        .map(|w| {
            let (priority, sync_state) = (sync.iter())
                .find(|s| s.0 == w.pid)
                .map_or((0, "async"), |s| (s.1, s.2));
            let mut r = vec![None; 12];
            r[0] = Some(Datum::from_i32(w.pid));
            if all {
                r[1] = text(w.state);
                r[2] = lsn(w.sent);
                r[3] = lsn(w.write);
                r[4] = lsn(w.flush);
                r[5] = lsn(w.apply);
                r[6] = lag(w.write_lag);
                r[7] = lag(w.flush_lag);
                r[8] = lag(w.apply_lag);
                r[9] = Some(Datum::from_i32(priority));
                r[10] = text(sync_state);
                r[11] = ts(w.reply_time);
            }
            Ok(r)
        })
        .collect();
    Ok(Box::new(rows.into_iter()))
}

pub fn native(prosrc: &str) -> Option<Native> {
    Some(match prosrc {
        "pg_create_physical_replication_slot" => Native::Set(create_physical),
        "pg_drop_replication_slot" => Native::Scalar(|cx, a| {
            check(cx)?;
            let env = cx.env()?;
            let cluster = env.xact.cluster();
            let n = name_arg(&a[0]);
            (cluster.slots).check_not_synced(&n, cluster.in_recovery(), true)?;
            (cluster.slots).drop_slot(&cluster.smgr, &n, env.session.backend_pid)?;
            Ok(Some(Datum::ByVal(0)))
        }),
        "pg_get_replication_slots" => Native::Set(get_slots),
        "pg_stat_get_wal_senders" => Native::Set(wal_senders),
        _ => return None,
    })
}
