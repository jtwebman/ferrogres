//! Slot synchronization (replication/logical/slotsync.c): a standby keeps
//! copies of the primary's failover logical slots (`synced`), so that
//! logical replication can go on from it after a promotion. Done by
//! `pg_sync_replication_slots()` and by the slotsync worker (the server's),
//! both over a plain connection to `primary_conninfo`'s database.
//!
//! A new synced slot starts temporary and becomes persistent once the
//! remote slot is at or past what the standby reserved for it and the
//! standby's own decoding of the WAL in between reached a consistent
//! snapshot ("sync-ready").

use crate::exec::typeio::IoCx;
use errors::{PgError, Result, error, report, sqlstate};
use pgclient::Conn;
use storage::slot::{self, Slot};
use storage::xlog::Lsn;

fn hi(l: Lsn) -> u32 {
    (l >> 32) as u32
}
fn lo(l: Lsn) -> u32 {
    l as u32
}

/// slotsync.c `RemoteSlot`.
#[derive(Clone, Debug, Default)]
pub struct RemoteSlot {
    pub name: String,
    pub plugin: String,
    pub database: String,
    pub two_phase: bool,
    pub failover: bool,
    pub restart_lsn: Lsn,
    pub confirmed_lsn: Lsn,
    pub two_phase_at: Lsn,
    pub catalog_xmin: u32,
    /// `ReplicationSlotInvalidationCause` (0: valid).
    pub invalidated: u32,
}

/// `ValidateSlotSyncParams`: the error (at ERROR) if slot
/// synchronization isn't set up; the worker logs it instead.
pub fn validate_params(g: &guc::Guc, logical_decoding: bool) -> std::result::Result<(), PgError> {
    if !logical_decoding {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "replication slot synchronization requires \"effective_wal_level\" >= \"logical\" on the primary"
        )
        .hint(
            "To enable logical decoding on primary, set \"wal_level\" >= \"logical\" or create at least one logical slot when \"wal_level\" = \"replica\".",
            vec![],
        ));
    }
    let to_be_set = |guc: &str| {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "replication slot synchronization requires \"%s\" to be set", guc
        )
    };
    if g.str("primary_slot_name").is_empty() {
        return Err(to_be_set("primary_slot_name"));
    }
    if !g.bool("hot_standby_feedback") {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "replication slot synchronization requires \"%s\" to be enabled",
            "hot_standby_feedback"
        ));
    }
    if g.str("primary_conninfo").is_empty() {
        return Err(to_be_set("primary_conninfo"));
    }
    Ok(())
}

/// `GetOldestSafeDecodingTransactionId(true)` in recovery: nextXid, or
/// an older slot's xmin.
pub fn oldest_safe_decoding_xid_in_recovery(c: &storage::Cluster) -> u32 {
    let mut xmin = c.next_full_xid() as u32;
    for s in c.slots.list() {
        for x in [s.xmin(), s.catalog_xmin()] {
            if x != 0 && storage::xact::xid_precedes(x, xmin) {
                xmin = x;
            }
        }
    }
    xmin
}

/// `IsLogicalDecodingEnabled` (on a standby: the primary's status, as
/// replayed).
pub fn logical_decoding_enabled(c: &storage::Cluster) -> bool {
    c.slots.decoding_enabled()
}

/// `CheckAndGetDbnameFromConninfo`.
pub fn dbname_from_conninfo(conninfo: &str) -> Result<String> {
    let db = (pgclient::conninfo::parse(conninfo).ok())
        .and_then(|o| o.into_iter().rev().find(|(k, _)| k == "dbname"))
        .map(|(_, v)| v)
        .filter(|v| !v.is_empty());
    db.ok_or_else(|| {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "replication slot synchronization requires \"%s\" to be specified in \"%s\"",
            "dbname",
            "primary_conninfo"
        )
    })
}

/// `walrcv_connect(PrimaryConnInfo, replication = false, ...)`: a plain
/// connection with an always-secure search_path. `primary_conninfo`'s
/// options aren't restricted (CVE-2026-14661: the DBA's to set).
pub fn connect(conninfo: &str, appname: &str) -> Result<Conn> {
    let failed = |e: &str| {
        error!(
            sqlstate::CONNECTION_FAILURE,
            "synchronization worker \"%s\" could not connect to the primary server: %s", appname, e
        )
    };
    let mut opts = pgclient::conninfo::parse(conninfo).map_err(|e| failed(&e))?;
    opts.insert(0, ("fallback_application_name".into(), appname.into()));
    let mut conn = Conn::connect_opts(opts, &|_| None).map_err(|e| failed(e.trim_end()))?;
    let r = conn.exec("SELECT pg_catalog.set_config('search_path', '', false);");
    if !r.ok() {
        // stock's own "could not clear search path: %s" in the %s
        let e = format!(
            "could not clear search path: {}",
            r.error_message().trim_end()
        );
        return Err(failed(&e));
    }
    Ok(conn)
}

/// `validate_remote_info`: the primary is no standby and has the
/// physical slot `primary_slot_name`.
pub fn validate_remote_info(conn: &mut Conn, primary_slot: &str) -> Result<()> {
    let sql = format!(
        "SELECT pg_is_in_recovery(), count(*) = 1 FROM pg_catalog.pg_replication_slots WHERE slot_type='physical' AND slot_name={}",
        crate::walrcv::quote_literal(primary_slot)
    );
    let r = crate::walrcv::exec(conn, &sql).map_err(|e| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "could not fetch primary slot name \"%s\" info from the primary server: %s",
            primary_slot,
            e.as_str()
        )
        .hint(
            "Check if \"primary_slot_name\" is configured correctly.",
            vec![],
        )
    })?;
    if r.rows.is_empty() {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "failed to fetch tuple for the primary server slot specified by \"primary_slot_name\""
        ));
    }
    if r.value(0, 0) == Some("t") {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot synchronize replication slots from a standby server"
        ));
    }
    if r.value(0, 1) != Some("t") {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "replication slot \"%s\" specified by \"%s\" does not exist on primary server",
            primary_slot,
            "primary_slot_name"
        ));
    }
    Ok(())
}

fn parse_lsn(s: Option<&str>) -> Lsn {
    let Some((h, l)) = s.and_then(|s| s.split_once('/')) else {
        return 0;
    };
    (u64::from_str_radix(h, 16).unwrap_or(0) << 32) | u64::from_str_radix(l, 16).unwrap_or(0)
}

/// `GetSlotInvalidationCause`.
fn invalidation_cause(name: Option<&str>) -> u32 {
    match name {
        Some("wal_removed") => slot::RS_INVAL_WAL_REMOVED,
        Some("rows_removed") => slot::RS_INVAL_HORIZON,
        Some("wal_level_insufficient") => slot::RS_INVAL_WAL_LEVEL,
        Some("idle_timeout") => slot::RS_INVAL_IDLE_TIMEOUT,
        _ => 0,
    }
}

/// `fetch_remote_slots`: the primary's failover slots (only those named,
/// if `names`).
pub fn fetch_remote_slots(conn: &mut Conn, names: Option<&[String]>) -> Result<Vec<RemoteSlot>> {
    let mut sql = String::from(
        "SELECT slot_name, plugin, confirmed_flush_lsn, restart_lsn, catalog_xmin, two_phase, two_phase_at, failover, database, invalidation_reason FROM pg_catalog.pg_replication_slots WHERE failover and NOT temporary",
    );
    if let Some(n) = names {
        let list: Vec<String> = n.iter().map(|n| crate::walrcv::quote_literal(n)).collect();
        sql += &format!(" AND slot_name IN ({})", list.join(", "));
    }
    let r = crate::walrcv::exec(conn, &sql).map_err(|e| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "could not fetch failover logical slots info from the primary server: %s",
            e.as_str()
        )
    })?;
    let mut out = Vec::new();
    for i in 0..r.rows.len() {
        let v = |c: usize| r.value(i, c);
        let s = RemoteSlot {
            name: v(0).unwrap_or("").into(),
            plugin: v(1).unwrap_or("").into(),
            confirmed_lsn: parse_lsn(v(2)),
            restart_lsn: parse_lsn(v(3)),
            catalog_xmin: v(4).and_then(|x| x.parse().ok()).unwrap_or(0),
            two_phase: v(5) == Some("t"),
            two_phase_at: parse_lsn(v(6)),
            failover: v(7) == Some("t"),
            database: v(8).unwrap_or("").into(),
            invalidated: invalidation_cause(v(9)),
        };
        // a slot still being created (RS_EPHEMERAL): next time
        if (s.restart_lsn == 0 || s.confirmed_lsn == 0 || s.catalog_xmin == 0) && s.invalidated == 0
        {
            continue;
        }
        out.push(s);
    }
    Ok(out)
}

/// The session parts slot synchronization uses.
struct Cx<'a> {
    io: &'a IoCx<'a>,
    env: crate::exec::typeio::Env<'a>,
    c: &'a std::sync::Arc<storage::Cluster>,
    pid: i32,
}

impl Cx<'_> {
    fn log(&self, e: PgError) {
        self.env.xact.log_now(e);
    }

    fn slot(&self, name: &str) -> Option<Slot> {
        self.c.slots.list().into_iter().find(|s| s.name() == name)
    }

    /// `update_slotsync_skip_stats`.
    fn skip(&self, name: &str, reason: u8) -> Result<()> {
        if reason != slot::SS_SKIP_NONE
            && let Some(h) = &self.env.session.stats_hub
        {
            h.report_slotsync_skip(name);
        }
        (self.c.slots).modify(&self.c.smgr, name, |s| s.slotsync_skip_reason = reason)?;
        Ok(())
    }

    /// `update_local_synced_slot`: whether the slot changed.
    fn update_local(&self, r: &RemoteSlot, dbid: u32) -> Result<bool> {
        let Some(s) = self.slot(&r.name) else {
            return Ok(false);
        };
        let flushed = self.c.standby_flush().0;
        if r.confirmed_lsn > flushed {
            self.skip(&r.name, slot::SS_SKIP_WAL_NOT_FLUSHED)?;
            self.log(report!(
                Log,
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "skipping slot synchronization because the received slot sync LSN %X/%08X for slot \"%s\" is ahead of the standby position %X/%08X",
                hi(r.confirmed_lsn),
                lo(r.confirmed_lsn),
                r.name.as_str(),
                hi(flushed),
                lo(flushed)
            ));
            return Ok(false);
        }
        use storage::xact::xid_precedes;
        if r.restart_lsn < s.restart_lsn() || xid_precedes(r.catalog_xmin, s.catalog_xmin()) {
            self.skip(&r.name, slot::SS_SKIP_WAL_OR_ROWS_REMOVED)?;
            let mut e = report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "could not synchronize replication slot \"%s\"",
                r.name.as_str()
            )
            .detail(
                "Synchronization could lead to data loss, because the remote slot needs WAL at LSN %X/%08X and catalog xmin %u, but the standby has LSN %X/%08X and catalog xmin %u.",
                errors::args![
                    hi(r.restart_lsn),
                    lo(r.restart_lsn),
                    r.catalog_xmin,
                    hi(s.restart_lsn()),
                    lo(s.restart_lsn()),
                    s.catalog_xmin()
                ],
            );
            if !s.temporary() {
                e.severity = errors::Severity::Debug1;
            }
            self.log(e);
            return Ok(false);
        }
        let mut reason = slot::SS_SKIP_NONE;
        let mut updated = false;
        if r.confirmed_lsn > s.confirmed_flush()
            || r.restart_lsn > s.restart_lsn()
            || xid_precedes(s.catalog_xmin(), r.catalog_xmin)
        {
            // ponytail: no SnapBuildSnapshotExists shortcut (our builder
            // state lives with the slot): always advanced by decoding
            let consistent = crate::exec::logicalfuncs::advance_and_check_snap_state(
                self.io,
                &s,
                r.confirmed_lsn,
            )?;
            let after = self.slot(&r.name).unwrap_or_else(|| s.clone());
            if after.confirmed_flush() != r.confirmed_lsn {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "synchronized confirmed_flush for slot \"%s\" differs from remote slot",
                    r.name.as_str()
                ));
            }
            if !consistent {
                self.log(
                    report!(
                        Log,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "could not synchronize replication slot \"%s\"",
                        r.name.as_str()
                    )
                    .detail(
                        "Synchronization could lead to data loss, because the standby could not build a consistent snapshot to decode WALs at LSN %X/%08X.",
                        errors::args![hi(after.restart_lsn()), lo(after.restart_lsn())],
                    ),
                );
                reason = slot::SS_SKIP_NO_CONSISTENT_SNAPSHOT;
            }
            updated = after.confirmed_flush() != s.confirmed_flush()
                || after.restart_lsn() != s.restart_lsn()
                || after.catalog_xmin() != s.catalog_xmin();
        }
        self.skip(&r.name, reason)?;
        let config = (self.c.slots).modify(&self.c.smgr, &r.name, |s| {
            let before = (
                s.database(),
                s.plugin(),
                s.two_phase(),
                s.two_phase_at(),
                s.failover(),
            );
            s.set_config(dbid, &r.plugin, (r.two_phase, r.two_phase_at), r.failover);
            before
                != (
                    s.database(),
                    s.plugin(),
                    s.two_phase(),
                    s.two_phase_at(),
                    s.failover(),
                )
        })?;
        Ok(updated || config == Some(true))
    }

    /// `update_and_persist_local_synced_slot`: whether it is sync-ready now.
    fn update_and_persist(&self, r: &RemoteSlot, dbid: u32, pending: &mut bool) -> Result<bool> {
        self.update_local(r, dbid)?;
        if self
            .slot(&r.name)
            .is_none_or(|s| s.slotsync_skip_reason != slot::SS_SKIP_NONE)
        {
            *pending = true;
            return Ok(false);
        }
        (self.c.slots).modify(&self.c.smgr, &r.name, Slot::persist)?;
        self.log(report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "newly created replication slot \"%s\" is sync-ready now",
            r.name.as_str()
        ));
        Ok(true)
    }

    /// `synchronize_one_slot`: whether the local slot changed.
    fn sync_one(&self, r: &RemoteSlot, dbid: u32, pending: &mut bool) -> Result<bool> {
        let c = self.c;
        if let Some(s) = self.slot(&r.name) {
            if !s.synced() {
                return Err(error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "exiting from slot synchronization because same name slot \"%s\" already exists on the standby",
                    r.name.as_str()
                ));
            }
            c.slots.acquire(&r.name, self.pid)?;
            let _held = Held(self, &r.name);
            let mut updated = false;
            if s.invalidated() == 0 && r.invalidated != 0 {
                (c.slots).modify(&c.smgr, &r.name, |s| s.set_invalidated(r.invalidated))?;
                updated = true;
            }
            let Some(s) = self.slot(&r.name) else {
                return Ok(updated);
            };
            if s.invalidated() != 0 {
                self.skip(&r.name, slot::SS_SKIP_INVALID)?;
                return Ok(updated);
            }
            if s.temporary() {
                return self.update_and_persist(r, dbid, pending);
            }
            if r.confirmed_lsn < s.confirmed_flush() {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "cannot synchronize local slot \"%s\"",
                    r.name.as_str()
                ));
            }
            return self.update_local(r, dbid);
        }
        if r.invalidated != 0 {
            return Ok(false);
        }
        // reserve_wal_for_local_slot: not before what the standby keeps
        // (its redo pointer, or an older slot's restart_lsn)
        let mut min_safe = storage::control::ControlFile::read(&c.smgr).map_or(0, |cf| cf.redo);
        let slot_min = c.slots.min_restart_lsn();
        if slot_min != 0 && min_safe > slot_min {
            min_safe = slot_min;
        }
        let xmin = oldest_safe_decoding_xid_in_recovery(c);
        let max = self.env.guc.guc().int("max_replication_slots").max(0) as usize;
        storage::injection_point!(self.env.xact, "replication-slot-create-begin")?;
        c.slots.create_synced(
            &c.smgr,
            &r.name,
            max,
            self.pid,
            (dbid, &r.plugin, r.two_phase, r.failover),
            (r.restart_lsn.max(min_safe), xmin),
        )?;
        // The remote slot's information can predate a status change
        // replayed since: WAL after its restart_lsn may lack what decoding
        // needs. (Checked once replay is past that LSN, with our slot
        // visible, so a later deactivation invalidates it.)
        let replayed = c
            .recovery
            .replay_end
            .load(std::sync::atomic::Ordering::SeqCst);
        if r.restart_lsn <= replayed && !c.slots.decoding_enabled_since(r.restart_lsn) {
            self.log(
                report!(
                    Log,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "could not synchronize replication slot \"%s\"",
                    r.name.as_str()
                )
                .detail(
                    "Logical decoding was disabled after the remote slot's restart LSN %X/%08X.",
                    errors::args![hi(r.restart_lsn), lo(r.restart_lsn)],
                ),
            );
            c.slots.drop_slot(&c.smgr, &r.name, self.pid)?;
            *pending = true;
            return Ok(false);
        }
        let _held = Held(self, &r.name);
        self.update_and_persist(r, dbid, pending)?;
        Ok(true)
    }
}

/// `ReplicationSlotRelease` when dropped.
struct Held<'a>(&'a Cx<'a>, &'a str);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.c.slots.release(self.1, self.0.pid);
    }
}

/// `synchronize_slots`: drop the synced slots no longer wanted, create or
/// update the others. Whether any changed; `pending`: some aren't
/// sync-ready yet.
pub fn synchronize_slots(io: &IoCx, remote: &[RemoteSlot], pending: &mut bool) -> Result<bool> {
    let env = io.env.ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "function needs a session but has none"
        )
    })?;
    let cx = Cx {
        io,
        env,
        c: env.xact.cluster(),
        pid: env.session.backend_pid,
    };
    let c = cx.c;
    // drop_local_obsolete_slots
    for s in c.slots.list().into_iter().filter(|s| s.synced()) {
        let r = remote.iter().find(|r| r.name == s.name());
        if r.is_some_and(|r| r.invalidated != 0 || s.invalidated() == 0) {
            continue;
        }
        c.slots.drop_slot(&c.smgr, &s.name(), cx.pid)?;
        cx.log(report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "dropped replication slot \"%s\" of database with OID %u",
            s.name(),
            s.database()
        ));
    }
    let mut updated = false;
    for r in remote {
        let Some(db) = io.cat.database_by_name(&r.database) else {
            return Err(error!(
                sqlstate::UNDEFINED_DATABASE,
                "database \"%s\" does not exist",
                r.database.as_str()
            ));
        };
        updated |= cx.sync_one(r, db.oid, pending)?;
    }
    Ok(updated)
}

/// `check_and_set_sync_info`: `pid` syncs now (`worker`: the slotsync
/// worker). `Ok(false)`: the worker must not start (promotion).
pub fn start_syncing(c: &storage::Cluster, pid: i32, worker: bool) -> Result<bool> {
    let mut ctx = c.slots.sync.lock().unwrap_or_else(|e| e.into_inner());
    if ctx.stop_signaled {
        if worker {
            return Ok(false);
        }
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "replication slot synchronization will not start because promotion was triggered"
        ));
    }
    if ctx.syncing {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot synchronize replication slots concurrently"
        ));
    }
    ctx.syncing = true;
    ctx.pid = pid;
    Ok(true)
}

/// `reset_syncing_flag`.
pub fn stop_syncing(c: &storage::Cluster) {
    let mut ctx = c.slots.sync.lock().unwrap_or_else(|e| e.into_inner());
    ctx.syncing = false;
    ctx.pid = 0;
}

/// Promotion asked slot synchronization to stop (`ShutDownSlotSync`).
pub fn stop_signaled(c: &storage::Cluster) -> bool {
    c.slots
        .sync
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .stop_signaled
}

/// slotsync.c `wait_for_slot_activity`'s naptime: back to 200 ms after a
/// change, else doubled up to 30 s.
pub fn next_naptime(ms: u64, updated: bool) -> u64 {
    if updated { 200 } else { (ms * 2).min(30_000) }
}

/// `SyncReplicationSlots`: synchronize until every failover slot of the
/// primary is sync-ready (`pg_sync_replication_slots()`).
pub fn sync_replication_slots(io: &IoCx, conn: &mut Conn, primary_slot: &str) -> Result<()> {
    let env = io.env.ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "function needs a session but has none"
        )
    })?;
    let c = env.xact.cluster();
    let pid = env.session.backend_pid;
    start_syncing(c, pid, false)?;
    // slotsync_failure_callback / the end: the synced temporary slots go
    struct Done<'a>(&'a storage::Cluster, i32);
    impl Drop for Done<'_> {
        fn drop(&mut self) {
            self.0.slots.cleanup_synced(&self.0.smgr, self.1);
            stop_syncing(self.0);
        }
    }
    let _done = Done(c, pid);
    validate_remote_info(conn, primary_slot)?;
    let mut names: Option<Vec<String>> = None;
    let mut nap = 200;
    loop {
        env.xact.check_cancel()?;
        if stop_signaled(c) {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "replication slot synchronization will stop because promotion is triggered"
            ));
        }
        let remote = fetch_remote_slots(conn, names.as_deref())?;
        let mut pending = false;
        let updated = synchronize_slots(io, &remote, &mut pending)?;
        if !pending {
            return Ok(());
        }
        if names.is_none() {
            names = Some(remote.iter().map(|r| r.name.clone()).collect());
        }
        // wait_for_slot_activity
        nap = next_naptime(nap, updated);
        let until = std::time::Instant::now() + std::time::Duration::from_millis(nap);
        while std::time::Instant::now() < until && !stop_signaled(c) {
            env.xact.check_cancel()?;
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}
