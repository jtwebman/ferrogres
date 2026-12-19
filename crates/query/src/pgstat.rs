//! The cumulative statistics system (src/backend/utils/activity/pgstat.c,
//! pgstat_relation.c, pgstat_function.c, pgstat_database.c,
//! backend_status.c).
//!
//! Each session counts into its [`Local`] (`pgStatPending`): scans and
//! returned/fetched tuples straight into the table's counts, inserts,
//! updates and deletes into a stack of per-(sub)transaction levels
//! (`PgStat_TableXactStatus`) that subtransaction and transaction end fold
//! down. At the end of each top-level transaction the counts go to the
//! shared [`StatsHub`] (`pgstat_report_stat`; stock waits up to a second
//! between flushes unless forced, we always flush). VACUUM and ANALYZE
//! write the shared entry directly. Reads go through the session's
//! snapshot as `stats_fetch_consistency` says.
//!
//! ponytail: entries aren't created by CREATE nor removed by DROP
//! (`pgstat_create_transactional`/`pgstat_drop_transactional`): an object
//! has stats once something is counted for it; shared relations count
//! under the session's database. A clean shutdown saves it all
//! (`pgstat_file.rs`).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use storage::Oid;

pub type Counter = i64;

use storage::twophase::{StatsItem, TabStat2pc};
/// pgstat_kind.h `PGSTAT_KIND_RELATION`, `PGSTAT_KIND_FUNCTION`.
const PGSTAT_KIND_RELATION: i32 = 2;
const PGSTAT_KIND_FUNCTION: i32 = 3;

/// `PgStat_TableCounts`.
#[derive(Default, Clone, Copy, PartialEq, Debug)]
pub struct TabCounts {
    pub numscans: Counter,
    pub tuples_returned: Counter,
    pub tuples_fetched: Counter,
    pub tuples_inserted: Counter,
    pub tuples_updated: Counter,
    pub tuples_deleted: Counter,
    pub tuples_hot_updated: Counter,
    pub tuples_newpage_updated: Counter,
    pub truncdropped: bool,
    pub delta_live_tuples: Counter,
    pub delta_dead_tuples: Counter,
    pub changed_tuples: Counter,
    pub blocks_fetched: Counter,
    pub blocks_hit: Counter,
}

/// `PgStat_TableXactStatus`.
#[derive(Default, Clone, Copy, Debug)]
struct XactLevel {
    ins: Counter,
    upd: Counter,
    del: Counter,
    truncdropped: bool,
    ins_pre: Counter,
    upd_pre: Counter,
    del_pre: Counter,
    nest: usize,
}

impl XactLevel {
    /// `save_truncdrop_counters` (truncate: first one per level only).
    fn save_truncdrop(&mut self) {
        if !self.truncdropped {
            (self.ins_pre, self.upd_pre, self.del_pre) = (self.ins, self.upd, self.del);
            self.truncdropped = true;
        }
    }

    /// `restore_truncdrop_counters`.
    fn restore_truncdrop(&mut self) {
        if self.truncdropped {
            (self.ins, self.upd, self.del) = (self.ins_pre, self.upd_pre, self.del_pre);
        }
    }
}

/// `PgStat_TableStatus`: the session's pending counts of one relation.
#[derive(Default, Debug)]
struct TabStatus {
    counts: TabCounts,
    /// Innermost level last.
    trans: Vec<XactLevel>,
}

/// `PgStat_StatTabEntry`. Times are timestamptz microseconds, 0 = never.
#[derive(Default, Clone, Copy, Debug)]
pub struct TabEntry {
    pub numscans: Counter,
    pub lastscan: i64,
    pub tuples_returned: Counter,
    pub tuples_fetched: Counter,
    pub tuples_inserted: Counter,
    pub tuples_updated: Counter,
    pub tuples_deleted: Counter,
    pub tuples_hot_updated: Counter,
    pub tuples_newpage_updated: Counter,
    pub live_tuples: Counter,
    pub dead_tuples: Counter,
    pub mod_since_analyze: Counter,
    pub ins_since_vacuum: Counter,
    pub blocks_fetched: Counter,
    pub blocks_hit: Counter,
    pub last_vacuum_time: i64,
    pub vacuum_count: Counter,
    pub last_autovacuum_time: i64,
    pub autovacuum_count: Counter,
    pub last_analyze_time: i64,
    pub analyze_count: Counter,
    pub last_autoanalyze_time: i64,
    pub autoanalyze_count: Counter,
    /// Milliseconds.
    pub total_vacuum_time: Counter,
    pub total_autovacuum_time: Counter,
    pub total_analyze_time: Counter,
    pub total_autoanalyze_time: Counter,
    pub stat_reset_time: i64,
}

/// `PgStat_FunctionCounts` / `PgStat_StatFuncEntry` (times in
/// microseconds).
#[derive(Default, Clone, Copy, Debug)]
pub struct FuncEntry {
    pub calls: Counter,
    pub total_time: Counter,
    pub self_time: Counter,
    pub stat_reset_time: i64,
}

/// `PgStat_StatDBEntry` (the counters we keep).
#[derive(Default, Clone, Copy, Debug)]
pub struct DbEntry {
    pub xact_commit: Counter,
    pub xact_rollback: Counter,
    pub blocks_fetched: Counter,
    pub blocks_hit: Counter,
    pub tuples_returned: Counter,
    pub tuples_fetched: Counter,
    pub tuples_inserted: Counter,
    pub tuples_updated: Counter,
    pub tuples_deleted: Counter,
    pub sessions: Counter,
    pub temp_files: Counter,
    pub temp_bytes: Counter,
    pub parallel_workers_to_launch: Counter,
    pub parallel_workers_launched: Counter,
    /// Recovery conflicts by `RecoveryConflictReason` (`conflict_lock`
    /// ...; database conflicts aren't counted).
    pub conflicts: [Counter; 8],
    pub checksum_failures: Counter,
    /// `checksum_last_failure` (0: never).
    pub checksum_last_failure: i64,
    pub stat_reset_time: i64,
}

/// A subscription's counts: apply, sequence sync and table sync errors,
/// then the conflicts by `ConflictType`; the reset time (0: never).
#[derive(Default, Clone, Copy, Debug)]
pub struct SubEntry {
    pub counts: [i64; 11],
    pub reset: i64,
}

/// `ConflictType` names, in `PgStat_StatSubEntry.conflict_count` order.
pub const CONFLICT_TYPES: [&str; 8] = [
    "insert_exists",
    "update_origin_differs",
    "update_exists",
    "update_deleted",
    "update_missing",
    "delete_origin_differs",
    "delete_missing",
    "multiple_unique_conflicts",
];

/// The shared statistics of all databases (`pgStatLocal.shared_hash`).
#[derive(Default, Clone, Debug)]
pub struct Store {
    pub tabs: HashMap<(Oid, Oid), TabEntry>,
    pub funcs: HashMap<(Oid, Oid), FuncEntry>,
    pub dbs: HashMap<Oid, DbEntry>,
    /// Subscription stats (`PgStat_StatSubEntry`), made by CREATE and
    /// removed by DROP SUBSCRIPTION.
    pub subs: HashMap<Oid, SubEntry>,
    /// Replication slot stats by slot name (`PgStat_StatReplSlotEntry`),
    /// with their reset time (0: never). Creating a slot clears its entry.
    pub slots: HashMap<String, (storage::logical::Stats, i64)>,
    pub fixed: Fixed,
    /// Custom statistics of loadable modules by (kind, key): opaque bytes.
    pub custom: HashMap<(String, String), Vec<u8>>,
    /// When the statistics were last discarded after a crash (0: never).
    pub custom_reset: i64,
}

/// The shared catalogs (`BKI_SHARED_RELATION`), their indexes and TOAST
/// tables: their entries are under database 0 (`IsSharedRelation`).
const SHARED_RELS: [Oid; 46] = [
    1213, 1214, 1232, 1233, 1260, 1261, 1262, 2396, 2397, 2671, 2672, 2676, 2677, 2694, 2695, 2697,
    2698, 2846, 2847, 2964, 2965, 2966, 2967, 3592, 3593, 4060, 4061, 4177, 4178, 4183, 4184, 4185,
    4186, 6000, 6001, 6002, 6100, 6114, 6115, 6243, 6244, 6245, 6246, 6247, 6302, 6303,
];

/// The database a relation's stats entry is under.
fn stat_db(db: Oid, rel: Oid) -> Oid {
    if SHARED_RELS.contains(&rel) { 0 } else { db }
}

/// The block I/O and WAL counts the statistics report, cumulative since
/// the cluster was opened (a reset records the counts as the new base).
#[derive(Default, Clone, Copy, Debug)]
pub struct IoView {
    pub hits: i64,
    pub reads: i64,
    pub extends: i64,
    pub writes: i64,
    pub fsyncs: i64,
    /// Shared buffers reused for another block, and the dirty ones of
    /// those written by the backend first.
    pub evictions: i64,
    pub evict_writes: i64,
    pub wal_writes: i64,
    pub wal_fsyncs: i64,
    pub wal_records: i64,
    pub wal_bytes: i64,
    pub wal_fpi: i64,
    pub wal_fpi_bytes: i64,
    /// WAL reads by walsenders.
    pub wal_sender_reads: i64,
    pub wal_receiver_writes: i64,
    /// Temporary-relation I/O: evictions, hits, extends, reads, writes.
    pub local: [i64; 5],
    /// Strategy contexts (bulkread 0, bulkwrite 1, vacuum 4): hits, reads,
    /// extends, reuses, evictions, writes.
    pub ctx: [[i64; 6]; 5],
    /// Relation locks that wanted a fast-path slot and found none.
    pub fastpath_exceeded: i64,
}

impl IoView {
    /// The cluster's counts plus the hits and reads sessions flushed.
    pub fn of(c: &storage::Cluster, hits: i64, reads: i64) -> IoView {
        let (io, wal) = c.io_counters();
        IoView {
            hits,
            reads,
            extends: io.extends as i64,
            writes: io.writes as i64,
            fsyncs: io.fsyncs as i64,
            evictions: io.evictions as i64,
            evict_writes: io.evict_writes as i64,
            wal_writes: wal.writes as i64,
            wal_fsyncs: wal.fsyncs as i64,
            wal_records: wal.records as i64,
            wal_bytes: wal.bytes as i64,
            wal_fpi: wal.fpi as i64,
            wal_fpi_bytes: wal.fpi_bytes as i64,
            wal_sender_reads: c
                .walsnds
                .wal_reads
                .load(std::sync::atomic::Ordering::Relaxed) as i64,
            wal_receiver_writes: (c.walsnds.wal_rcv_writes)
                .load(std::sync::atomic::Ordering::Relaxed) as i64,
            local: [
                io.local.evictions as i64,
                io.local.hits as i64,
                io.local.extends as i64,
                io.local.reads as i64,
                io.local.writes as i64,
            ],
            fastpath_exceeded: c.fastpath_exceeded() as i64,
            ctx: io.ctx.map(|c| {
                [c.hits, c.reads, c.extends, c.reuses, c.evictions, c.writes].map(|n| n as i64)
            }),
        }
    }

    pub fn since(&self, b: &IoView) -> IoView {
        IoView {
            hits: self.hits - b.hits,
            reads: self.reads - b.reads,
            extends: self.extends - b.extends,
            writes: self.writes - b.writes,
            fsyncs: self.fsyncs - b.fsyncs,
            evictions: self.evictions - b.evictions,
            evict_writes: self.evict_writes - b.evict_writes,
            wal_writes: self.wal_writes - b.wal_writes,
            wal_fsyncs: self.wal_fsyncs - b.wal_fsyncs,
            wal_records: self.wal_records - b.wal_records,
            wal_bytes: self.wal_bytes - b.wal_bytes,
            wal_fpi: self.wal_fpi - b.wal_fpi,
            wal_fpi_bytes: self.wal_fpi_bytes - b.wal_fpi_bytes,
            wal_sender_reads: self.wal_sender_reads - b.wal_sender_reads,
            wal_receiver_writes: self.wal_receiver_writes - b.wal_receiver_writes,
            local: std::array::from_fn(|i| self.local[i] - b.local[i]),
            ctx: std::array::from_fn(|c| std::array::from_fn(|i| self.ctx[c][i] - b.ctx[c][i])),
            fastpath_exceeded: self.fastpath_exceeded - b.fastpath_exceeded,
        }
    }
}

/// The fixed-amount statistics (archiver, bgwriter, checkpointer, I/O,
/// lock, recovery prefetch, SLRU and WAL; pgstat_*.c): reset times, the
/// counts we have activity for, and the bases a reset leaves.
// ponytail: no bgwriter, lock, SLRU or prefetch activity to
// count: those report zeros, with stock's shape and reset behaviour.
#[derive(Clone, Debug)]
pub struct Fixed {
    /// `stat_reset_timestamp` of archiver, bgwriter, checkpointer, io,
    /// lock, recovery_prefetch and wal, then of each SLRU.
    pub reset: [i64; 7],
    pub slru_reset: [i64; 8],
    /// `blks_zeroed` of each SLRU the sessions flushed.
    pub slru_zeroed: [i64; 8],
    pub ckpt_timed: i64,
    pub ckpt_requested: i64,
    pub ckpt_performed: i64,
    pub ckpt_buffers_written: i64,
    pub archiver: Archiver,
    /// Block hits and reads the sessions flushed (since the last reset).
    pub hits: i64,
    pub reads: i64,
    pub io_base: IoView,
    pub wal_base: IoView,
    pub lock_base: IoView,
}

impl Default for Fixed {
    fn default() -> Fixed {
        let t = now();
        Fixed {
            reset: [t; 7],
            slru_reset: [t; 8],
            slru_zeroed: [0; 8],
            ckpt_timed: 0,
            ckpt_requested: 0,
            ckpt_performed: 0,
            ckpt_buffers_written: 0,
            archiver: Archiver::default(),
            hits: 0,
            reads: 0,
            io_base: IoView::default(),
            wal_base: IoView::default(),
            lock_base: IoView::default(),
        }
    }
}

/// `PgStat_ArchiverStats`: times are timestamptz, 0 = never.
#[derive(Clone, Debug, Default)]
pub struct Archiver {
    pub archived_count: i64,
    pub last_archived_wal: String,
    pub last_archived_time: i64,
    pub failed_count: i64,
    pub last_failed_wal: String,
    pub last_failed_time: i64,
}

/// The kinds `pg_stat_reset_shared` takes, in [`Fixed::reset`] order.
pub const SHARED_KINDS: [&str; 7] = [
    "archiver",
    "bgwriter",
    "checkpointer",
    "io",
    "lock",
    "recovery_prefetch",
    "wal",
];

/// The SLRUs `pg_stat_slru` lists (`slru_names`).
pub const SLRU_NAMES: [&str; 8] = [
    "commit_timestamp",
    "multixact_member",
    "multixact_offset",
    "notify",
    "serializable",
    "subtransaction",
    "transaction",
    "other",
];

/// One session as `pg_stat_activity` shows it (`PgBackendStatus`).
#[derive(Default, Clone, Debug)]
pub struct Backend {
    pub db: Oid,
    pub user: Oid,
    pub application_name: String,
    /// `"active"`, `"idle"`, `"idle in transaction"`, ...
    pub state: &'static str,
    pub query: String,
    pub backend_start: i64,
    pub xact_start: i64,
    pub query_start: i64,
    pub state_change: i64,
    /// `client_addr`, `client_port` (None: Unix socket).
    pub client: Option<(String, i32)>,
    /// The local address the client connected to (None: Unix socket).
    pub server: Option<(String, i32)>,
    /// `st_progress_command`, `st_progress_command_target` and
    /// `st_progress_param` (backend_progress.c); None: no command reports.
    pub progress: Option<(ProgressCommand, Oid, [i64; 20])>,
    /// `ProcNumber`, the backend ID of `pg_stat_get_backend_idset`.
    pub proc_number: u32,
    /// `PGPROC.vxid.lxid`: the last local transaction id handed out, and
    /// whether the backend holds its virtual xid now (a transaction runs).
    pub lxid: u32,
    pub vxid_active: bool,
    /// The `backend_type` of an auxiliary process ("checkpointer"); empty
    /// for a client backend.
    pub aux: &'static str,
    /// TLS in use (`PgBackendSSLStatus`).
    pub ssl: Option<SslStatus>,
    /// What it waits on (`wait_event_info`), shared with the process.
    pub wait: storage::wait_event::WaitSlot,
}

/// `PgBackendSSLStatus`: what pg_stat_ssl shows of a TLS connection.
#[derive(Default, Clone, Debug)]
pub struct SslStatus {
    pub version: &'static str,
    pub cipher: String,
    pub bits: i32,
    /// The client certificate's subject, serial and issuer, if it sent one.
    pub client_dn: Option<String>,
    pub client_serial: Option<String>,
    pub issuer_dn: Option<String>,
}

/// `ProgressCommandType`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProgressCommand {
    Vacuum = 1,
    Analyze,
    Repack,
    CreateIndex,
    Basebackup,
    Copy,
}

/// A command reporting progress (`pgstat_progress_start_command` ..
/// `pgstat_progress_end_command`, which dropping this does).
pub struct Progress(Option<(std::sync::Arc<StatsHub>, i32)>);

impl Progress {
    pub fn start(
        hub: &Option<std::sync::Arc<StatsHub>>,
        pid: i32,
        cmd: ProgressCommand,
        relid: Oid,
    ) -> Progress {
        let Some(h) = hub else { return Progress(None) };
        h.set_backend(pid, |b| b.progress = Some((cmd, relid, [0; 20])));
        Progress(Some((h.clone(), pid)))
    }

    /// Adds to a parameter (`bytes_processed` of COPY TO).
    pub fn add(&self, index: usize, delta: i64) {
        if let Some((h, pid)) = &self.0 {
            h.set_backend(*pid, |b| {
                if let Some(p) = &mut b.progress {
                    p.2[index] += delta;
                }
            });
        }
    }

    /// `pgstat_progress_update_param`.
    pub fn set(&self, index: usize, val: i64) {
        if let Some((h, pid)) = &self.0 {
            h.set_backend(*pid, |b| {
                if let Some(p) = &mut b.progress {
                    p.2[index] = val;
                }
            });
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if let Some((h, pid)) = &self.0 {
            h.set_backend(*pid, |b| b.progress = None);
        }
    }
}

/// Committed-dropped (db, oid, is_func) keys, each with its drop number,
/// kept while a session that began holding pending counts before the
/// drop still holds them (stock: the shared entry's refcount,
/// pgstat_shmem.c `pgstat_drop_entry` / `pgstat_release_entry_ref`).
#[derive(Default)]
struct Dropped {
    keys: HashMap<(Oid, Oid, bool), u64>,
    /// The last drop number given out.
    seq: u64,
    /// Sessions holding pending counts, by the drop number when they began.
    holders: std::collections::BTreeMap<u64, usize>,
    /// The bound `keys` were last pruned at.
    pruned: u64,
}

impl Dropped {
    fn insert(&mut self, k: (Oid, Oid, bool)) {
        self.seq += 1;
        self.keys.insert(k, self.seq);
        // a session that began holding after a drop has no counts from
        // before it
        let bound = self.holders.keys().next().map_or(self.seq + 1, |&h| h + 1);
        if bound != self.pruned {
            self.pruned = bound;
            self.keys.retain(|_, d| *d >= bound);
        }
    }
    fn contains(&self, k: &(Oid, Oid, bool)) -> bool {
        self.keys.contains_key(k)
    }
    fn clear(&mut self) {
        self.keys.clear();
    }
}

/// A session's registration as holding pending counts since drop number
/// `since` ([`Dropped::holders`]), until they are flushed.
struct Holding(std::sync::Arc<StatsHub>, u64);

impl Holding {
    fn new(hub: &std::sync::Arc<StatsHub>) -> Holding {
        let mut d = hub.dropped.lock().unwrap();
        let since = d.seq;
        *d.holders.entry(since).or_default() += 1;
        Holding(hub.clone(), since)
    }
}

impl Drop for Holding {
    fn drop(&mut self) {
        let mut d = self.0.dropped.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = d.holders.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                d.holders.remove(&self.1);
            }
        }
    }
}

impl std::fmt::Debug for Holding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Holding({})", self.1)
    }
}

impl std::fmt::Debug for StatsHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StatsHub")
    }
}

/// State shared by all sessions.
#[derive(Default)]
pub struct StatsHub {
    store: Mutex<Store>,
    /// Each session's own slot, so sessions don't queue on each other
    /// (stock: one `PgBackendStatus` per backend).
    backends: std::sync::RwLock<HashMap<i32, Arc<Mutex<Backend>>>>,
    /// Committed-dropped relations and functions (db, oid, is_func): other
    /// sessions' pending counts for them are discarded at flush (stock marks
    /// the shared entry dropped, `pgstat_drop_entry`, and a flush of a
    /// pending ref to it is skipped).
    dropped: Mutex<Dropped>,
    /// `PgStartTime` and `PgReloadTime` (timestamptz; 0 = unset), set by the server.
    pub postmaster_start: std::sync::atomic::AtomicI64,
    pub conf_load: std::sync::atomic::AtomicI64,
}

impl StatsHub {
    /// Record `now` (a timestamptz) as the postmaster start or config load time.
    pub fn set_time(slot: &std::sync::atomic::AtomicI64, now: std::time::SystemTime) {
        let d = now
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let t = (d.as_secs() as i64 - 946_684_800) * 1_000_000 + d.subsec_micros() as i64;
        slot.store(t, std::sync::atomic::Ordering::Relaxed);
    }

    /// Crash recovery discards all statistics (pgstat.c `pgstat_discard_stats`
    /// from `StartupXLOG` after an unclean shutdown).
    pub fn discard_all(&self) {
        *self.store.lock().unwrap() = Store {
            custom_reset: now(),
            ..Default::default()
        };
        self.dropped.lock().unwrap().clear();
    }

    pub fn store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap()
    }

    /// `pgstat_bestart` / `pgstat_report_activity`.
    pub fn set_backend(&self, pid: i32, f: impl FnOnce(&mut Backend)) {
        f(&mut self.backend(pid).lock().unwrap());
    }

    /// Process `pid`'s slot (made on first use), for a session to keep
    /// and update without the map's lock.
    pub fn backend(&self, pid: i32) -> Arc<Mutex<Backend>> {
        if let Some(b) = self.backends.read().unwrap().get(&pid) {
            return b.clone();
        }
        (self.backends.write().unwrap().entry(pid).or_default()).clone()
    }

    /// Process `pid`'s wait event slot, for a process without a session
    /// cluster handle (an auxiliary process's `my_wait_event_info`).
    pub fn wait_slot(&self, pid: i32) -> storage::wait_event::WaitSlot {
        self.backend(pid).lock().unwrap().wait.clone()
    }

    /// The session ended (`pgstat_beshutdown_hook`).
    pub fn remove_backend(&self, pid: i32) {
        self.backends.write().unwrap().remove(&pid);
    }

    /// The sessions, by pid.
    pub fn backends(&self) -> Vec<(i32, Backend)> {
        let mut v: Vec<_> = (self.backends.read().unwrap().iter())
            .map(|(p, b)| (*p, b.lock().unwrap().clone()))
            .collect();
        v.sort_by_key(|b| b.0);
        v
    }

    /// `pgstat_report_tempfile`: a temporary file of `size` bytes was
    /// deleted (counted at once, not at the next flush).
    pub fn report_tempfile(&self, db: Oid, size: u64) {
        let mut s = self.store();
        let e = s.dbs.entry(db).or_default();
        e.temp_files += 1;
        e.temp_bytes += size as Counter;
    }

    /// `pgstat_report_checksum_failures_in_db` (counted at once).
    pub fn report_checksum_failures(&self, db: Oid, n: u32) {
        let mut s = self.store();
        let e = s.dbs.entry(db).or_default();
        e.checksum_failures += n as Counter;
        e.checksum_last_failure = now();
    }

    /// `pgstat_report_recovery_conflict` (counted at once).
    pub fn report_recovery_conflict(&self, db: Oid, reason: u32) {
        // RECOVERY_CONFLICT_BUFFERPIN_DEADLOCK counts as STARTUP_DEADLOCK
        let i = (reason as usize).min(6);
        if i > 0 {
            self.store().dbs.entry(db).or_default().conflicts[i] += 1;
        }
    }

    /// `pgstat_report_vacuum`: `live` < 0 if unknown; `auto`: run by an
    /// autovacuum worker.
    pub fn report_vacuum(
        &self,
        db: Oid,
        rel: Oid,
        live: Counter,
        dead: Counter,
        start: i64,
        auto: bool,
    ) {
        let ts = now();
        let mut s = self.store();
        let e = s.tabs.entry((stat_db(db, rel), rel)).or_default();
        if live >= 0 {
            e.live_tuples = live;
        }
        e.dead_tuples = dead;
        e.ins_since_vacuum = 0;
        let ms = (ts - start).max(0) / 1000;
        if auto {
            e.last_autovacuum_time = ts;
            e.autovacuum_count += 1;
            e.total_autovacuum_time += ms;
        } else {
            e.last_vacuum_time = ts;
            e.vacuum_count += 1;
            e.total_vacuum_time += ms;
        }
    }

    /// `pgstat_report_analyze`, with `live`/`dead` already corrected for
    /// the running transaction ([`Local::analyze_counts`]).
    #[allow(clippy::too_many_arguments)]
    pub fn report_analyze(
        &self,
        db: Oid,
        rel: Oid,
        live: Counter,
        dead: Counter,
        reset: bool,
        start: i64,
        auto: bool,
    ) {
        let ts = now();
        let mut s = self.store();
        let e = s.tabs.entry((stat_db(db, rel), rel)).or_default();
        e.live_tuples = live;
        e.dead_tuples = dead;
        if reset {
            e.mod_since_analyze = 0;
        }
        let ms = (ts - start).max(0) / 1000;
        if auto {
            e.last_autoanalyze_time = ts;
            e.autoanalyze_count += 1;
            e.total_autoanalyze_time += ms;
        } else {
            e.last_analyze_time = ts;
            e.analyze_count += 1;
            e.total_analyze_time += ms;
        }
    }

    /// `pg_stat_reset_shared`: kind `kind` (None: all) of fixed-amount
    /// stats, `cur` being the counts now.
    pub fn reset_shared(&self, kind: Option<&str>, cur: IoView) {
        let ts = now();
        let mut s = self.store();
        let f = &mut s.fixed;
        for (i, k) in SHARED_KINDS.iter().enumerate() {
            if kind.is_some_and(|x| x != *k) {
                continue;
            }
            f.reset[i] = ts;
            match *k {
                "archiver" => f.archiver = Archiver::default(),
                "checkpointer" => {
                    (f.ckpt_timed, f.ckpt_requested, f.ckpt_performed) = (0, 0, 0);
                    f.ckpt_buffers_written = 0;
                }
                "io" => {
                    f.hits = 0;
                    f.reads = 0;
                    f.io_base = IoView {
                        hits: 0,
                        reads: 0,
                        ..cur
                    };
                }
                "wal" => f.wal_base = cur,
                "lock" => f.lock_base = cur,
                _ => {}
            }
        }
        if kind == Some("slru") || kind.is_none() {
            f.slru_reset = [ts; 8];
            f.slru_zeroed = [0; 8];
        }
    }

    /// `pg_stat_reset_slru`: one SLRU, or all.
    pub fn reset_slru(&self, name: Option<usize>) {
        let ts = now();
        let mut s = self.store();
        match name {
            Some(i) => {
                s.fixed.slru_reset[i] = ts;
                s.fixed.slru_zeroed[i] = 0;
            }
            None => {
                s.fixed.slru_reset = [ts; 8];
                s.fixed.slru_zeroed = [0; 8];
            }
        }
    }

    /// `CHECKPOINT`: a requested checkpoint was performed.
    pub fn count_checkpoint(&self, written: u64) {
        let mut s = self.store();
        s.fixed.ckpt_requested += 1;
        s.fixed.ckpt_performed += 1;
        s.fixed.ckpt_buffers_written += written as i64;
    }

    /// The shutdown checkpoint counts as requested (checkpointer.c
    /// `ShutdownXLOGPending`).
    pub fn count_shutdown_checkpoint(&self) {
        self.store().fixed.ckpt_requested += 1;
    }

    /// `pgstat_report_archiver`: WAL file `xlog` was archived, or failed to be.
    pub fn report_archiver(&self, xlog: &str, failed: bool) {
        let t = now();
        let a = &mut self.store().fixed.archiver;
        if failed {
            a.failed_count += 1;
            a.last_failed_wal = xlog.to_string();
            a.last_failed_time = t;
        } else {
            a.archived_count += 1;
            a.last_archived_wal = xlog.to_string();
            a.last_archived_time = t;
        }
    }

    /// The checkpointer's `checkpoint_timeout` checkpoint was performed.
    pub fn count_timed_checkpoint(&self, written: u64) {
        let mut s = self.store();
        s.fixed.ckpt_timed += 1;
        s.fixed.ckpt_performed += 1;
        s.fixed.ckpt_buffers_written += written as i64;
    }

    /// `pgstat_copy_relation_stats`: relation `new` takes `old`'s shared
    /// counts (REINDEX CONCURRENTLY's swap).
    pub fn copy_tab(&self, db: Oid, old: Oid, new: Oid) {
        let mut s = self.store();
        let e = s.tabs.get(&(db, old)).copied().unwrap_or_default();
        s.tabs.insert((db, new), e);
    }

    /// `pgstat_drop_relation` of relations dropped outside the catalog
    /// diff (REINDEX CONCURRENTLY's dead indexes).
    pub fn drop_rels(&self, db: Oid, rels: &[Oid]) {
        let mut s = self.store();
        let mut dropped = self.dropped.lock().unwrap();
        for &r in rels {
            s.tabs.remove(&(db, r));
            dropped.insert((db, r, false));
        }
    }

    /// `pgstat_reset_counters`: every entry of database `db`.
    pub fn reset_db(&self, db: Oid) {
        let ts = now();
        let mut s = self.store();
        // pgstat_reset_matching_entries: existing entries are zeroed, not removed
        for (_, e) in s.tabs.iter_mut().filter(|(k, _)| k.0 == db) {
            *e = TabEntry {
                stat_reset_time: ts,
                ..Default::default()
            };
        }
        for (_, e) in s.funcs.iter_mut().filter(|(k, _)| k.0 == db) {
            *e = FuncEntry {
                stat_reset_time: ts,
                ..Default::default()
            };
        }
        s.dbs.insert(
            db,
            DbEntry {
                stat_reset_time: ts,
                ..Default::default()
            },
        );
    }

    /// `pgstat_reset` of a subscription's counters.
    pub fn reset_sub(&self, sub: Oid) {
        self.store().subs.insert(
            sub,
            SubEntry {
                reset: now(),
                ..Default::default()
            },
        );
    }

    /// `pgstat_create_subscription` (`create`) / `pgstat_drop_subscription`.
    pub fn create_sub(&self, sub: Oid, create: bool) {
        let mut s = self.store();
        match create {
            true => s.subs.insert(sub, SubEntry::default()),
            false => s.subs.remove(&sub),
        };
    }

    /// `pgstat_report_subscription_error` (`i`: 0 apply, 1 sequence sync,
    /// 2 table sync) or, `i` = 3 + its `CONFLICT_TYPES` index,
    /// `pgstat_report_subscription_conflict`.
    pub fn count_sub(&self, sub: Oid, i: usize) {
        self.store().subs.entry(sub).or_default().counts[i] += 1;
    }

    /// `pgstat_report_replslot`: slot `name`'s decoding counts.
    pub fn report_slot(&self, name: &str, d: &storage::logical::Stats) {
        let mut s = self.store();
        let e = &mut s.slots.entry(name.to_string()).or_default().0;
        e.spill_txns += d.spill_txns;
        e.spill_count += d.spill_count;
        e.spill_bytes += d.spill_bytes;
        e.mem_exceeded_count += d.mem_exceeded_count;
        e.total_txns += d.total_txns;
        e.total_bytes += d.total_bytes;
        e.stream_txns += d.stream_txns;
        e.stream_count += d.stream_count;
        e.stream_bytes += d.stream_bytes;
    }

    /// `pgstat_report_replslotsync`: a synchronization of slot `name`
    /// from the primary was skipped.
    pub fn report_slotsync_skip(&self, name: &str) {
        let mut s = self.store();
        let e = &mut s.slots.entry(name.to_string()).or_default().0;
        e.slotsync_skip_count += 1;
        e.slotsync_last_skip = now();
    }

    /// `pgstat_reset_replslot` (`reset`), or `pgstat_create_replslot`:
    /// slot `name`'s counts start again.
    pub fn reset_slot(&self, name: &str, reset: bool) {
        let mut s = self.store();
        match reset {
            true => s
                .slots
                .insert(name.to_string(), (Default::default(), now())),
            false => s.slots.remove(name),
        };
    }

    /// `pgstat_reset` of one relation or function (and the database's
    /// reset time).
    pub fn reset_one(&self, db: Oid, oid: Oid, func: bool) {
        let ts = now();
        let mut s = self.store();
        if func {
            s.funcs.insert(
                (db, oid),
                FuncEntry {
                    stat_reset_time: ts,
                    ..Default::default()
                },
            );
        } else {
            s.tabs.insert(
                (db, oid),
                TabEntry {
                    stat_reset_time: ts,
                    ..Default::default()
                },
            );
        }
        s.dbs.entry(db).or_default().stat_reset_time = ts;
    }
}

/// `GetCurrentTimestamp`.
pub fn now() -> i64 {
    types::datetime::current_timestamp()
}

/// `stats_fetch_consistency`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Consistency {
    None,
    Cache,
    Snapshot,
}

impl Consistency {
    pub fn from_guc(v: Option<String>) -> Consistency {
        match v.as_deref() {
            Some("none") => Consistency::None,
            Some("snapshot") => Consistency::Snapshot,
            _ => Consistency::Cache,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Key {
    Tab(Oid),
    Func(Oid),
    Db(Oid),
}

/// `pgStatLocal.snapshot`.
#[derive(Debug)]
struct Snap {
    mode: Consistency,
    /// Snapshot mode: when the whole store was copied.
    taken: Option<i64>,
    store: Store,
    /// Cache mode: keys looked up (found or not).
    seen: HashSet<Key>,
    /// Cache mode: the fixed-amount stats, copied at the first access.
    fixed: Option<Fixed>,
}

/// A session's pending statistics and stats snapshot.
#[derive(Default, Debug)]
pub struct Local {
    /// `MyDatabaseId`.
    pub db: Oid,
    tabs: HashMap<Oid, TabStatus, catalog::FastHash>,
    funcs: HashMap<Oid, FuncEntry>,
    /// The time spent in tracked functions called by each running one.
    fn_stack: Vec<Counter>,
    /// `pgStatXactCommit`, `pgStatXactRollback`.
    xact_commit: Counter,
    xact_rollback: Counter,
    /// `pgStatForceNextFlush`, and `pgstat_report_stat`'s `last_flush`
    /// and `pending_since`.
    force_next: bool,
    last_flush: i64,
    pending_since: i64,
    snap: Option<Snap>,
    /// Block hits and reads: since the session began or its backend stats
    /// were reset, and not yet flushed to the shared counts.
    pub io_hits: i64,
    pub io_reads: i64,
    /// Temp blocks (read, written) parallel workers counted: part of the
    /// leader's `pgBufferUsage` once they end.
    pub io_temp: (i64, i64),
    io_pend: (i64, i64),
    /// What `pg_stat_get_backend_io`/`_wal` count from (the cluster's
    /// counts when first asked or reset), and the reset time (0: never).
    // ponytail: WAL and extends are the cluster's, so concurrent sessions'
    // are counted too; storage keeps no per-session counters.
    pub backend_base: Option<IoView>,
    pub backend_reset: i64,
    /// `track_counts` is off (set per statement): relation counts go to
    /// `sink` and are thrown away (`rel->pgstat_enabled` is false).
    pub no_track: bool,
    /// `pgstat_count_slru_page_zeroed`, not yet flushed.
    slru_zeroed: [i64; 8],
    /// Where pending relation and function counts are flushed to: set,
    /// they register as held until then ([`Holding`]); unset (tests),
    /// nothing is registered.
    pub hub: Option<std::sync::Arc<StatsHub>>,
    holding: Option<Holding>,
    sink: TabStatus,
    /// Parallel workers wanted and launched (`pgstat_update_parallel_workers_stats`).
    parallel: (Counter, Counter),
}

/// What a parallel worker counted, for its leader to add to its own
/// (stock workers report their own; ours are threads of the leader).
#[derive(Default, Debug)]
pub struct WorkerCounts {
    tabs: Vec<(Oid, TabCounts)>,
    io: (i64, i64),
    /// Temp blocks read and written (the caller fills it in).
    pub temp: (i64, i64),
}

impl Local {
    fn tab(&mut self, rel: Oid) -> &mut TabStatus {
        if self.no_track {
            self.sink = TabStatus::default();
            return &mut self.sink;
        }
        self.hold();
        self.tabs.entry(rel).or_default()
    }

    /// Pending relation or function counts are about to be held.
    fn hold(&mut self) {
        if self.holding.is_none()
            && let Some(hub) = &self.hub
        {
            self.holding = Some(Holding::new(hub));
        }
    }

    /// `ensure_tabstat_xact_level`.
    fn level(&mut self, rel: Oid, nest: usize) -> &mut XactLevel {
        let t = self.tab(rel);
        if t.trans.last().is_none_or(|l| l.nest != nest) {
            t.trans.push(XactLevel {
                nest,
                ..Default::default()
            });
        }
        t.trans.last_mut().unwrap()
    }

    /// `pgstat_update_heap_dead_tuples`: pruning removed `n` dead tuples.
    /// A parallel worker's counts ([`Self::add_worker`]).
    pub fn worker_counts(&self) -> WorkerCounts {
        WorkerCounts {
            tabs: self.tabs.iter().map(|(r, t)| (*r, t.counts)).collect(),
            io: (self.io_hits, self.io_reads),
            temp: (0, 0),
        }
    }

    /// Add what a parallel worker counted (it reads, so only the
    /// non-transactional counts).
    pub fn add_worker(&mut self, w: &WorkerCounts) {
        for (rel, c) in &w.tabs {
            let t = &mut self.tab(*rel).counts;
            t.numscans += c.numscans;
            t.tuples_returned += c.tuples_returned;
            t.tuples_fetched += c.tuples_fetched;
            t.blocks_fetched += c.blocks_fetched;
            t.blocks_hit += c.blocks_hit;
            t.delta_dead_tuples += c.delta_dead_tuples;
        }
        self.io_hits += w.io.0;
        self.io_reads += w.io.1;
        self.io_temp.0 += w.temp.0;
        self.io_temp.1 += w.temp.1;
        self.io_pend.0 += w.io.0;
        self.io_pend.1 += w.io.1;
    }

    /// `pgstat_update_parallel_workers_stats`.
    pub fn count_parallel_workers(&mut self, to_launch: u32, launched: u32) {
        self.parallel.0 += to_launch as Counter;
        self.parallel.1 += launched as Counter;
    }

    pub fn count_pruned(&mut self, rel: Oid, n: u64) {
        self.tab(rel).counts.delta_dead_tuples -= n as Counter;
    }

    /// `pgstat_count_buffer_read` / `_hit`: `hits` of `hits + reads` blocks
    /// of `rel` were in the pool.
    pub fn count_blocks(&mut self, rel: Oid, hits: u32, reads: u32) {
        let c = &mut self.tab(rel).counts;
        c.blocks_fetched += (hits + reads) as Counter;
        c.blocks_hit += hits as Counter;
        self.io_hits += hits as i64;
        self.io_reads += reads as i64;
        self.io_pend.0 += hits as i64;
        self.io_pend.1 += reads as i64;
    }

    /// An index scan: the scan, and the index's metapage and a leaf page.
    // ponytail: the btree reads pages through storage without session
    // counters; a fixed two pages per scan stand in for them.
    pub fn count_index_scan(&mut self, index: Oid, n: Counter) {
        self.count_scan(index, n);
        self.count_blocks(index, 2 * n as u32, 0);
    }

    /// The session's pending counts of relations dropped without a catalog diff.
    pub fn forget_tabs(&mut self, rels: &[Oid]) {
        for r in rels {
            self.tabs.remove(r);
        }
    }

    /// `pgstat_count_slru_page_zeroed` for SLRU `i` of [`SLRU_NAMES`].
    pub fn count_slru_zeroed(&mut self, i: usize, n: i64) {
        self.slru_zeroed[i] += n;
    }

    /// `pgstat_count_heap_scan` / `pgstat_count_index_scan`.
    pub fn count_scan(&mut self, rel: Oid, n: Counter) {
        self.tab(rel).counts.numscans += n;
    }

    /// `pgstat_count_heap_getnext` / `pgstat_count_index_tuples`.
    pub fn count_returned(&mut self, rel: Oid, n: Counter) {
        self.tab(rel).counts.tuples_returned += n;
    }

    /// An index entry returned and, if `fetched`, its heap row fetched
    /// ([`Self::count_returned`] + [`Self::count_fetched`], one lookup).
    pub fn count_index_tuple(&mut self, rel: Oid, fetched: bool) {
        let c = &mut self.tab(rel).counts;
        c.tuples_returned += 1;
        c.tuples_fetched += fetched as Counter;
    }

    /// `pgstat_count_heap_fetch`.
    pub fn count_fetched(&mut self, rel: Oid, n: Counter) {
        self.tab(rel).counts.tuples_fetched += n;
    }

    /// `pgstat_count_heap_insert`; `nest` is
    /// `GetCurrentTransactionNestLevel` (1 at top level).
    pub fn count_insert(&mut self, rel: Oid, nest: usize, n: Counter) {
        self.level(rel, nest).ins += n;
    }

    /// `pgstat_count_heap_update`.
    pub fn count_update(&mut self, rel: Oid, nest: usize, hot: bool, newpage: bool) {
        self.level(rel, nest).upd += 1;
        let c = &mut self.tab(rel).counts;
        if hot {
            c.tuples_hot_updated += 1;
        } else if newpage {
            c.tuples_newpage_updated += 1;
        }
    }

    /// `pgstat_count_heap_delete`.
    pub fn count_delete(&mut self, rel: Oid, nest: usize) {
        self.level(rel, nest).del += 1;
    }

    /// Apply the catalog writes a transaction queued
    /// ([`storage::Transaction::take_catalog_stats`]).
    pub fn apply_catalog(&mut self, w: Vec<(Oid, u8, usize)>) {
        for (rel, kind, nest) in w {
            match kind {
                0 => self.count_insert(rel, nest, 1),
                1 => self.count_update(rel, nest, false, false),
                _ => self.count_delete(rel, nest),
            }
        }
    }

    /// `pgstat_count_truncate`.
    pub fn count_truncate(&mut self, rel: Oid, nest: usize) {
        let l = self.level(rel, nest);
        l.save_truncdrop();
        (l.ins, l.upd, l.del) = (0, 0, 0);
    }

    /// `pgstat_report_analyze`'s correction: ANALYZE saw this
    /// transaction's changes, which it reports itself at its end.
    pub fn analyze_counts(
        &self,
        rel: Oid,
        mut live: Counter,
        mut dead: Counter,
    ) -> (Counter, Counter) {
        if let Some(t) = self.tabs.get(&rel) {
            for l in &t.trans {
                live -= l.ins - l.del;
                dead -= l.upd + l.del;
            }
            dead -= t.counts.delta_dead_tuples;
        }
        (live.max(0), dead.max(0))
    }

    /// `pgstat_init_function_usage`: a tracked function starts.
    pub fn function_enter(&mut self) {
        self.fn_stack.push(0);
    }

    /// `pgstat_end_function_usage`: it took `total` microseconds (counted
    /// only if it returned: an error skips the end).
    pub fn function_exit(&mut self, func: Oid, total: Counter, ok: bool) {
        let inner = self.fn_stack.pop().unwrap_or(0);
        if let Some(up) = self.fn_stack.last_mut() {
            *up += total;
        }
        if ok {
            self.hold();
            let f = self.funcs.entry(func).or_default();
            f.calls += 1;
            f.total_time += total;
            f.self_time += total - inner;
        }
    }

    /// `AtEOSubXact_PgStat_Relations`: subtransaction level `nest` ended.
    pub fn at_eosubxact(&mut self, commit: bool, nest: usize) {
        for t in self.tabs.values_mut() {
            let Some(top) = t.trans.last().copied() else {
                continue;
            };
            if top.nest != nest {
                continue;
            }
            if commit {
                let n = t.trans.len();
                if n >= 2 && t.trans[n - 2].nest == nest - 1 {
                    t.trans.pop();
                    let up = t.trans.last_mut().unwrap();
                    if top.truncdropped {
                        up.save_truncdrop();
                        (up.ins, up.upd, up.del) = (top.ins, top.upd, top.del);
                    } else {
                        up.ins += top.ins;
                        up.upd += top.upd;
                        up.del += top.del;
                    }
                } else {
                    t.trans.last_mut().unwrap().nest = nest - 1;
                }
            } else {
                let mut top = t.trans.pop().unwrap();
                top.restore_truncdrop();
                let c = &mut t.counts;
                c.tuples_inserted += top.ins;
                c.tuples_updated += top.upd;
                c.tuples_deleted += top.del;
                c.delta_dead_tuples += top.ins + top.upd;
            }
        }
    }

    /// `AtPrepare_PgStat_Relations`: the transaction's pending table
    /// counts for the PREPARE record (its subtransactions all ended).
    pub fn at_prepare(&self) -> Vec<TabStat2pc> {
        let mut v: Vec<TabStat2pc> = (self.tabs.iter())
            .filter_map(|(&id, t)| {
                let l = t.trans.first()?;
                Some(TabStat2pc {
                    ins: l.ins,
                    upd: l.upd,
                    del: l.del,
                    ins_pre: l.ins_pre,
                    upd_pre: l.upd_pre,
                    del_pre: l.del_pre,
                    id,
                    shared: SHARED_RELS.contains(&id),
                    truncdropped: l.truncdropped,
                })
            })
            .collect();
        v.sort_by_key(|t| t.id);
        v
    }

    /// `PostPrepare_PgStat`: the transaction's counts are the prepared
    /// transaction's now (counted by whoever finishes it).
    pub fn post_prepare(&mut self) {
        for t in self.tabs.values_mut() {
            t.trans.clear();
        }
        self.snap = None;
    }

    /// COMMIT/ROLLBACK PREPARED in this session (`FinishPreparedTransaction`):
    /// the prepared transaction's table counts (`pgstat_twophase_postcommit`
    /// / `_postabort`), its commit or rollback counted (`AtEOXact_PgStat`).
    pub fn twophase_finish(&mut self, commit: bool, recs: &[TabStat2pc]) {
        for r in recs {
            let c = &mut self.tab(r.id).counts;
            let (mut ins, mut upd, mut del) = (r.ins, r.upd, r.del);
            if commit {
                c.truncdropped = r.truncdropped;
                if r.truncdropped {
                    c.delta_live_tuples = 0;
                    c.delta_dead_tuples = 0;
                }
                c.delta_live_tuples += ins - del;
                c.delta_dead_tuples += upd + del;
                c.changed_tuples += ins + upd + del;
            } else {
                if r.truncdropped {
                    (ins, upd, del) = (r.ins_pre, r.upd_pre, r.del_pre);
                }
                c.delta_dead_tuples += ins + upd;
            }
            c.tuples_inserted += ins;
            c.tuples_updated += upd;
            c.tuples_deleted += del;
        }
        self.snap = None;
        if commit {
            self.xact_commit += 1;
        } else {
            self.xact_rollback += 1;
        }
    }

    /// `pgstat_get_transactional_drops`: the stats entries of the objects
    /// a transaction dropped (gone at commit) and created (gone at abort),
    /// its catalogs having gone from `base` to `ours`.
    pub fn transactional_drops(
        &self,
        base: &catalog::CatalogSnapshot,
        ours: &catalog::CatalogSnapshot,
    ) -> (Vec<StatsItem>, Vec<StatsItem>) {
        let db = self.db;
        let items = |from: &catalog::CatalogSnapshot, to: &catalog::CatalogSnapshot| {
            let rels = (from.rows.class.iter())
                .filter(|c| to.rel(c.oid).is_none())
                .map(|c| (PGSTAT_KIND_RELATION, stat_db(db, c.oid), c.oid as u64));
            let procs = (from.rows.proc.iter())
                .filter(|p| to.proc(p.oid).is_none())
                .map(|p| (PGSTAT_KIND_FUNCTION, db, p.oid as u64));
            rels.chain(procs).collect()
        };
        (items(base, ours), items(ours, base))
    }

    /// `pgstat_execute_transactional_drops`.
    pub fn execute_drops(&mut self, hub: &StatsHub, drops: &[StatsItem]) {
        let mut s = hub.store();
        let mut dropped = hub.dropped.lock().unwrap();
        for &(kind, db, objid) in drops {
            let oid = objid as Oid;
            match kind {
                PGSTAT_KIND_RELATION => {
                    s.tabs.remove(&(db, oid));
                    self.tabs.remove(&oid);
                    dropped.insert((db, oid, false));
                }
                PGSTAT_KIND_FUNCTION => {
                    s.funcs.remove(&(db, oid));
                    self.funcs.remove(&oid);
                    dropped.insert((db, oid, true));
                }
                _ => {}
            }
        }
    }

    /// `AtEOXact_PgStat`: fold the transaction's levels into the counts,
    /// count the commit or rollback, drop the snapshot.
    pub fn at_eoxact(&mut self, commit: bool) {
        // levels left by subtransactions nobody reported ending
        let deepest = (self.tabs.values())
            .filter_map(|t| t.trans.last().map(|l| l.nest))
            .max()
            .unwrap_or(0);
        for nest in (2..=deepest).rev() {
            self.at_eosubxact(commit, nest);
        }
        for t in self.tabs.values_mut() {
            let Some(mut l) = t.trans.pop() else {
                continue;
            };
            t.trans.clear();
            if !commit {
                l.restore_truncdrop();
            }
            let c = &mut t.counts;
            c.tuples_inserted += l.ins;
            c.tuples_updated += l.upd;
            c.tuples_deleted += l.del;
            if commit {
                c.truncdropped = l.truncdropped;
                if l.truncdropped {
                    c.delta_live_tuples = 0;
                    c.delta_dead_tuples = 0;
                }
                c.delta_live_tuples += l.ins - l.del;
                c.delta_dead_tuples += l.upd + l.del;
                c.changed_tuples += l.ins + l.upd + l.del;
            } else {
                c.delta_dead_tuples += l.ins + l.upd;
            }
        }
        self.snap = None;
        if commit {
            self.xact_commit += 1;
        } else {
            self.xact_rollback += 1;
        }
    }

    /// `pgstat_force_next_flush`.
    pub fn force_next_flush(&mut self) {
        self.force_next = true;
    }

    /// `pgstat_report_stat`, when the session goes idle outside a
    /// transaction: flush the pending counts to `hub` unless the last
    /// flush was less than a second ago (`PGSTAT_MIN_INTERVAL`) and they
    /// have waited less than a minute (`PGSTAT_MAX_INTERVAL`), or `force`
    /// or `pg_stat_force_next_flush()`.
    // ponytail: no idle timeout flush (stock's after 10 s idle): counts
    // held back wait for the session's next transaction or its end.
    pub fn report(&mut self, hub: &StatsHub, force: bool) {
        let force = std::mem::take(&mut self.force_next) || force;
        if self.tabs.is_empty()
            && self.funcs.is_empty()
            && self.xact_commit == 0
            && self.xact_rollback == 0
            && self.slru_zeroed == [0; 8]
        {
            return;
        }
        let now = now();
        let overdue = self.pending_since > 0 && now - self.pending_since > 60_000_000;
        let recent = self.last_flush > 0 && now - self.last_flush < 1_000_000;
        if !force && !overdue && recent {
            if self.pending_since == 0 {
                self.pending_since = now;
            }
            return;
        }
        self.flush(hub);
        self.last_flush = now;
        self.pending_since = 0;
    }

    /// An ending transaction changed the catalogs from `base` to `ours`
    /// (`pgstat_create_transactional`/`pgstat_drop_transactional`, done at
    /// transaction end by comparing the catalogs instead of at each
    /// CREATE/DROP). The relations and functions it created start without
    /// stats if it commits, and lose the ones it counted if it aborts;
    /// the ones it dropped lose theirs if it commits.
    pub fn objects_changed(
        &mut self,
        hub: &StatsHub,
        commit: bool,
        base: &catalog::CatalogSnapshot,
        ours: &catalog::CatalogSnapshot,
    ) {
        let db = self.db;
        let mut s = hub.store();
        let mut dropped = hub.dropped.lock().unwrap();
        // shared rows: nothing created or dropped (pg_proc has ~3400)
        let procs = !ours.rows.proc.same(&base.rows.proc);
        for c in &ours.rows.class {
            if base.rel(c.oid).is_none() {
                s.tabs.remove(&(db, c.oid));
                if !commit {
                    self.tabs.remove(&c.oid);
                }
            }
        }
        for p in ours.rows.proc.iter().filter(|_| procs) {
            if base.proc(p.oid).is_none() {
                s.funcs.remove(&(db, p.oid));
                if !commit {
                    self.funcs.remove(&p.oid);
                }
            }
        }
        if !commit {
            return;
        }
        for c in &base.rows.class {
            if ours.rel(c.oid).is_none() {
                s.tabs.remove(&(db, c.oid));
                self.tabs.remove(&c.oid);
                dropped.insert((stat_db(db, c.oid), c.oid, false));
            }
        }
        for p in base.rows.proc.iter().filter(|_| procs) {
            if ours.proc(p.oid).is_none() {
                s.funcs.remove(&(db, p.oid));
                self.funcs.remove(&p.oid);
                dropped.insert((db, p.oid, true));
            }
        }
    }

    /// `pgstat_report_stat`: add the pending counts to the shared entries.
    fn flush(&mut self, hub: &StatsHub) {
        let db = self.db;
        let ts = now();
        let mut s = hub.store();
        let (h, r) = std::mem::take(&mut self.io_pend);
        s.fixed.hits += h;
        s.fixed.reads += r;
        for (a, b) in s
            .fixed
            .slru_zeroed
            .iter_mut()
            .zip(self.slru_zeroed.iter_mut())
        {
            *a += std::mem::take(b);
        }
        let mut d = DbEntry::default();
        let dropped = hub.dropped.lock().unwrap();
        for (rel, t) in self.tabs.drain() {
            let l = t.counts;
            if l == TabCounts::default() || dropped.contains(&(stat_db(db, rel), rel, false)) {
                continue;
            }
            // pgstat_relation_flush_cb
            let e = s.tabs.entry((stat_db(db, rel), rel)).or_default();
            e.numscans += l.numscans;
            if l.numscans > 0 && ts > e.lastscan {
                e.lastscan = ts;
            }
            e.tuples_returned += l.tuples_returned;
            e.tuples_fetched += l.tuples_fetched;
            e.tuples_inserted += l.tuples_inserted;
            e.tuples_updated += l.tuples_updated;
            e.tuples_deleted += l.tuples_deleted;
            e.tuples_hot_updated += l.tuples_hot_updated;
            e.tuples_newpage_updated += l.tuples_newpage_updated;
            if l.truncdropped {
                e.live_tuples = 0;
                e.dead_tuples = 0;
                e.ins_since_vacuum = 0;
            }
            e.live_tuples = (e.live_tuples + l.delta_live_tuples).max(0);
            e.dead_tuples = (e.dead_tuples + l.delta_dead_tuples).max(0);
            e.mod_since_analyze += l.changed_tuples;
            e.ins_since_vacuum += l.tuples_inserted;
            e.blocks_fetched += l.blocks_fetched;
            e.blocks_hit += l.blocks_hit;
            d.tuples_returned += l.tuples_returned;
            d.tuples_fetched += l.tuples_fetched;
            d.tuples_inserted += l.tuples_inserted;
            d.tuples_updated += l.tuples_updated;
            d.tuples_deleted += l.tuples_deleted;
            d.blocks_fetched += l.blocks_fetched;
            d.blocks_hit += l.blocks_hit;
        }
        for (f, l) in self.funcs.drain() {
            if dropped.contains(&(db, f, true)) {
                continue;
            }
            let e = s.funcs.entry((db, f)).or_default();
            e.calls += l.calls;
            e.total_time += l.total_time;
            e.self_time += l.self_time;
        }
        drop(dropped);
        self.holding = None;
        // pgstat_database_flush_cb
        let e = s.dbs.entry(db).or_default();
        e.xact_commit += std::mem::take(&mut self.xact_commit);
        e.xact_rollback += std::mem::take(&mut self.xact_rollback);
        let (to_launch, launched) = std::mem::take(&mut self.parallel);
        e.parallel_workers_to_launch += to_launch;
        e.parallel_workers_launched += launched;
        e.tuples_returned += d.tuples_returned;
        e.tuples_fetched += d.tuples_fetched;
        e.tuples_inserted += d.tuples_inserted;
        e.tuples_updated += d.tuples_updated;
        e.tuples_deleted += d.tuples_deleted;
        e.blocks_fetched += d.blocks_fetched;
        e.blocks_hit += d.blocks_hit;
    }

    /// `pg_stat_clear_snapshot`.
    pub fn clear_snapshot(&mut self) {
        self.snap = None;
    }

    /// `pgstat_get_stat_snapshot_timestamp`.
    pub fn snapshot_timestamp(&mut self, mode: Consistency) -> Option<i64> {
        if self.snap.as_ref().is_some_and(|s| s.mode != mode) {
            self.snap = None;
        }
        self.snap.as_ref()?.taken
    }

    /// `pgstat_fetch_entry`.
    fn fetch<T: Copy>(
        &mut self,
        hub: &StatsHub,
        mode: Consistency,
        key: Key,
        get: impl Fn(&Store) -> Option<T>,
        put: impl FnOnce(&mut Store, T),
    ) -> Option<T> {
        if mode == Consistency::None {
            self.snap = None;
            return get(&hub.store());
        }
        if self.snap.as_ref().is_some_and(|s| s.mode != mode) {
            self.snap = None;
        }
        let snap = self.snap.get_or_insert_with(|| Snap {
            mode,
            taken: None,
            store: Store::default(),
            seen: HashSet::new(),
            fixed: None,
        });
        if mode == Consistency::Snapshot {
            if snap.taken.is_none() {
                snap.store = hub.store().clone();
                snap.taken = Some(now());
            }
            return get(&snap.store);
        }
        if snap.seen.insert(key) {
            let v = get(&hub.store());
            if let Some(v) = v {
                put(&mut snap.store, v);
            }
            return v;
        }
        get(&snap.store)
    }

    /// `pgstat_snapshot_fixed`: the fixed-amount stats, copied at the first
    /// access unless `stats_fetch_consistency` is none (the other modes keep
    /// the copy until the snapshot is cleared).
    pub fn fetch_fixed(&mut self, hub: &StatsHub, mode: Consistency) -> Fixed {
        if mode == Consistency::None {
            self.snap = None;
            return hub.store().fixed.clone();
        }
        if self.snap.as_ref().is_some_and(|s| s.mode != mode) {
            self.snap = None;
        }
        let snap = self.snap.get_or_insert_with(|| Snap {
            mode,
            taken: None,
            store: Store::default(),
            seen: HashSet::new(),
            fixed: None,
        });
        if mode == Consistency::Snapshot {
            if snap.taken.is_none() {
                snap.store = hub.store().clone();
                snap.taken = Some(now());
            }
            return snap.store.fixed.clone();
        }
        snap.fixed
            .get_or_insert_with(|| hub.store().fixed.clone())
            .clone()
    }

    /// `pgstat_fetch_stat_tabentry`.
    /// `db` is 0 for a shared relation. Counts pending make an (empty)
    /// entry, as stock's shared entry is made at the first count.
    pub fn fetch_tab(
        &mut self,
        hub: &StatsHub,
        mode: Consistency,
        db: Oid,
        rel: Oid,
    ) -> Option<TabEntry> {
        let k = (db, rel);
        let e = self.fetch(
            hub,
            mode,
            Key::Tab(rel),
            |s| s.tabs.get(&k).copied(),
            |s, v| {
                s.tabs.insert(k, v);
            },
        );
        e.or_else(|| self.has_pending(rel, false).then(TabEntry::default))
    }

    /// `pgstat_fetch_stat_funcentry`.
    pub fn fetch_func(&mut self, hub: &StatsHub, mode: Consistency, f: Oid) -> Option<FuncEntry> {
        let k = (self.db, f);
        let e = self.fetch(
            hub,
            mode,
            Key::Func(f),
            |s| s.funcs.get(&k).copied(),
            |s, v| {
                s.funcs.insert(k, v);
            },
        );
        e.or_else(|| self.has_pending(f, true).then(FuncEntry::default))
    }

    /// `pgstat_fetch_stat_dbentry`.
    pub fn fetch_db(&mut self, hub: &StatsHub, mode: Consistency, db: Oid) -> Option<DbEntry> {
        self.fetch(
            hub,
            mode,
            Key::Db(db),
            |s| s.dbs.get(&db).copied(),
            |s, v| {
                s.dbs.insert(db, v);
            },
        )
    }

    /// `find_tabstat_entry`: the pending counts, with the live
    /// transaction levels' inserts, updates and deletes added in.
    pub fn pending_tab(&self, rel: Oid) -> Option<TabCounts> {
        let t = self.tabs.get(&rel)?;
        let mut c = t.counts;
        for l in &t.trans {
            c.tuples_inserted += l.ins;
            c.tuples_updated += l.upd;
            c.tuples_deleted += l.del;
        }
        Some(c)
    }

    /// Whether the session has counts pending for relation or function
    /// `oid` (they have a shared entry in stock from the first count).
    pub fn has_pending(&self, oid: Oid, func: bool) -> bool {
        if func {
            self.funcs.contains_key(&oid)
        } else {
            self.tabs.contains_key(&oid)
        }
    }

    /// `find_funcstat_entry`.
    pub fn pending_func(&self, f: Oid) -> Option<FuncEntry> {
        self.funcs.get(&f).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(hub: &StatsHub, rel: Oid) -> TabEntry {
        hub.store().tabs[&(1, rel)]
    }

    /// P1-375b: a dropped relation stays dropped for a session that counted
    /// it before the drop, however many drops follow (the FIFO before kept
    /// the newest 4096), so its flush doesn't bring the entry back; once
    /// nobody holds counts from before, the next drop prunes the rest.
    #[test]
    fn dropped_kept_while_counts_pending() {
        let hub = std::sync::Arc::new(StatsHub::default());
        let mut a = Local {
            db: 1,
            hub: Some(hub.clone()),
            ..Default::default()
        };
        a.count_insert(70_000, 1, 1);
        a.at_eoxact(true);
        hub.drop_rels(1, &[70_000]);
        for r in 0..5000 {
            hub.drop_rels(1, &[80_000 + r]);
        }
        assert_eq!(hub.dropped.lock().unwrap().keys.len(), 5001);
        a.report(&hub, true);
        assert!(!hub.store().tabs.contains_key(&(1, 70_000)));
        // nobody holds counts now: this drop prunes them all
        hub.drop_rels(1, &[90_000]);
        assert!(hub.dropped.lock().unwrap().keys.is_empty());
    }

    /// stats.sql's TRUNCATE cases: n_tup_ins and n_live_tup/n_dead_tup.
    #[test]
    fn truncate_and_savepoints() {
        let hub = StatsHub::default();
        let mut l = Local {
            db: 1,
            ..Default::default()
        };
        // trunc_stats_test1: 3 ins, 2 upd, 1 del; then in one xact
        // upd 2, truncate, ins 1
        for _ in 0..3 {
            l.count_insert(1, 1, 1);
            l.at_eoxact(true);
            l.report(&hub, true);
        }
        for _ in 0..2 {
            l.count_update(1, 1, false, false);
        }
        l.at_eoxact(true);
        l.report(&hub, true);
        l.count_delete(1, 1);
        l.at_eoxact(true);
        l.report(&hub, true);
        l.count_update(1, 1, false, false);
        l.count_update(1, 1, false, false);
        l.count_truncate(1, 1);
        l.count_insert(1, 1, 1);
        l.at_eoxact(true);
        l.report(&hub, true);
        let e = tab(&hub, 1);
        assert_eq!(
            (
                e.tuples_inserted,
                e.tuples_updated,
                e.tuples_deleted,
                e.live_tuples,
                e.dead_tuples
            ),
            (4, 2, 1, 1, 0)
        );
        // trunc_stats_test3: 2 ins, savepoint, 2 ins, truncate, 1 ins,
        // rollback to savepoint
        l.count_insert(3, 1, 1);
        l.count_insert(3, 1, 1);
        l.count_insert(3, 2, 1);
        l.count_insert(3, 2, 1);
        l.count_truncate(3, 2);
        l.count_insert(3, 2, 1);
        l.at_eosubxact(false, 2);
        l.at_eoxact(true);
        l.report(&hub, true);
        let e = tab(&hub, 3);
        assert_eq!((e.tuples_inserted, e.live_tuples, e.dead_tuples), (4, 2, 2));
        // trunc_stats_test2: release of a savepoint that truncated
        l.count_insert(2, 1, 2);
        l.count_insert(2, 2, 1);
        l.count_truncate(2, 2);
        l.count_insert(2, 2, 1);
        l.at_eosubxact(true, 2);
        l.at_eoxact(true);
        l.report(&hub, true);
        let e = tab(&hub, 2);
        assert_eq!((e.tuples_inserted, e.live_tuples, e.dead_tuples), (1, 1, 0));
        // trunc_stats_test4: rolled back truncate
        l.count_insert(4, 1, 2);
        l.count_truncate(4, 1);
        l.count_insert(4, 1, 1);
        l.at_eoxact(false);
        l.report(&hub, true);
        let e = tab(&hub, 4);
        assert_eq!((e.tuples_inserted, e.live_tuples, e.dead_tuples), (2, 0, 2));
    }
}
