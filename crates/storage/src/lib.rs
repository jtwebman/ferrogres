//! Read a data folder written by stock Postgres 19: `pg_control`, the
//! relation mapper, relation files, heap pages and tuples, and `pg_xact`.
//!
//! Writes (P1-9): heap insert/update/delete ([`heapam`]), transactions and
//! snapshots ([`xact`]), `pg_xact` writes ([`clog`]), a stand-in page cache
//! ([`bufmgr`]), WAL ([`xlog`]) and checkpoints ([`Cluster::checkpoint`],
//! [`Cluster::shutdown`]): see "Crash safety" below.
//!
//! # Reading a relation
//!
//! ```no_run
//! use storage::{Cluster, Db, bootstrap};
//! let c = Cluster::open("/path/to/data")?;
//! // Shared catalogs: db = None. pg_database is mapped, so relfilenode 0.
//! let loc = c.locator(None, bootstrap::PG_DATABASE, "pg_database", 0, 0)?;
//! let desc = bootstrap::desc(bootstrap::PG_DATABASE).unwrap();
//! let mut scan = c.scan(loc)?;
//! for tup in &mut scan {
//!     // detoasted; the shared catalogs' TOAST tables are mapped
//!     let values = tup?.deform(&c, &storage::toast::SharedCatalogs, &desc)?;
//! }
//! # Ok::<(), errors::PgError>(())
//! ```
//!
//! # Simplifications
//!
//! `Cluster::scan` is "committed when the scan started" (`heap::visible`);
//! `Transaction::scan` is MVCC (`heap::satisfies_mvcc`). Neither has
//! subtransactions (`SUB_COMMITTED` counts as not committed) or pre-9.0
//! `HEAP_MOVED`.
//! Missing trailing attributes deform as NULL (`atthasmissing` defaults are
//! the catalog's job). `HeapTuple::deform` returns plain values: compressed
//! (pglz/lz4) ones are decompressed and external ones read from the TOAST
//! table ([`toast`], a heap scan per value, no index yet). Writers store
//! every value inline (no TOAST, P2-6), up to `MaxHeapTupleSize`. Writers
//! don't maintain indexes, the FSM, or hint bits.
//!
//! # Crash safety: WAL
//!
//! Every change is WAL-logged in stock's format ([`xlog`]) before the page
//! pool lock goes ([`bufmgr`]): heap insert/update/delete, btree inserts,
//! splits and new roots with their own records, everything else (GIN,
//! GiST, index builds, table copies) as `XLOG_FPI` images; sequences as
//! `XLOG_SEQ_LOG` ([`sequence`]); plus
//! commit/abort, smgr create/truncate, database create/drop, relation map
//! updates ([`relmap`]), `CLOG_ZEROPAGE`
//! and `XLOG_NEXTOID` records. Commits flush the WAL. Modified pages and
//! `pg_xact` stay in memory until a checkpoint ([`Cluster::checkpoint`],
//! [`Cluster::shutdown`]) writes them. If the process dies, crash recovery
//! replays the WAL from the last checkpoint's redo point: ours
//! ([`Cluster::startup`], [`xlogrecovery`]) or stock's, on our WAL or
//! stock's. [`Cluster::open`] alone never recovers, and refuses to write to
//! a folder that wasn't shut down cleanly.

mod aio;
pub mod backup;
pub mod bootstrap;
pub mod brin;
pub mod buffile;
pub mod bufmgr;
pub mod clog;
pub mod commit_ts;
pub mod control;
pub mod crc32c;
pub mod dbenc;
pub mod dropped;
pub mod freespace;
mod fsync;
pub mod generic_xlog;
pub mod gin;
pub mod gist;
pub mod hash;
pub mod heap;
pub mod heapam;
mod heapam_xlog;
pub mod injection;
pub mod lmgr;
pub mod localbuf;
pub mod logical;
mod logicalctl;
pub mod multixact;
pub mod nbtree;
pub mod origin;
pub mod page;
pub mod predicate;
pub mod relmap;
pub mod rewriteheap;
pub mod rmgrdesc;
pub mod sequence;
pub mod slot;
pub mod smgr;
pub mod spgist;
pub mod standby;
pub mod subtrans;
pub mod syncrep;
pub mod toast;
pub mod twophase;
pub mod vacuumlazy;
pub mod wait_event;
pub mod xact;
pub mod xlog;
pub mod xlogarchive;
pub mod xlogreader;
pub mod xlogrecovery;

pub use bufmgr::CheckpointStats;
pub use control::ControlFile;
pub use dropped::CatalogPin;
pub use errors::{PgError, Result};
pub use heap::{Attr, HeapScan, HeapTuple, ParallelBlocks, Tid, TmFailure};
pub use smgr::{Fork, RelFileLocator, Smgr};
pub use xact::{BinaryUpgrade, CommandId, CommitWait, Snapshot, SubTransactionId, Transaction};

use errors::{error, sqlstate};
use std::path::PathBuf;

/// An FxHash-style hasher for tables keyed by our own tags, oids and
/// numbers (the buffer tables, a session's held pages): SipHash's flood
/// resistance buys nothing there, and it cost ~13% of an index scan's
/// heap fetches.
#[derive(Default, Clone, Copy)]
pub struct TagHasher(u64);

impl TagHasher {
    fn add(&mut self, x: u64) {
        self.0 = (self.0.rotate_left(5) ^ x).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl std::hash::Hasher for TagHasher {
    fn write(&mut self, b: &[u8]) {
        for c in b.chunks(8) {
            let mut w = [0u8; 8];
            w[..c.len()].copy_from_slice(c);
            self.add(u64::from_le_bytes(w));
        }
    }
    fn write_u8(&mut self, x: u8) {
        self.add(x.into())
    }
    fn write_u16(&mut self, x: u16) {
        self.add(x.into())
    }
    fn write_u32(&mut self, x: u32) {
        self.add(x.into())
    }
    fn write_u64(&mut self, x: u64) {
        self.add(x)
    }
    fn write_usize(&mut self, x: usize) {
        self.add(x as u64)
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

pub type FastMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<TagHasher>>;
/// [`FastMap`]'s set.
pub type FastSet<K> = std::collections::HashSet<K, std::hash::BuildHasherDefault<TagHasher>>;

pub type Oid = u32;
pub type TransactionId = u32;

/// Page size (`BLCKSZ`).
pub const BLCKSZ: usize = 8192;
/// Blocks per 1 GB segment file (`RELSEG_SIZE`).
pub const RELSEG_SIZE: u32 = 131072;

/// A database, as far as file locations care.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Db {
    pub oid: Oid,
    /// `pg_database.dattablespace`.
    pub tablespace: Oid,
}

/// A pin on a heap page, from [`Cluster::pin`].
#[derive(Debug)]
pub struct BufPin {
    pub(crate) rel: RelFileLocator,
    pub(crate) blk: u32,
    /// The shared buffer pinned (`None` for a temporary relation's page,
    /// or one that couldn't be read).
    pub(crate) frame: Option<usize>,
}

/// An opened data folder and the state shared by everyone using it
/// (upstream's shared memory): page cache, `pg_xact` buffers, xid/OID
/// counters and running transactions. Share it as `Arc<Cluster>`. It
/// assumes it is the only process using the folder (like a postmaster);
/// opening never writes, the first write (xid or OID assignment) marks
/// `pg_control` in production, [`Cluster::shutdown`] hands it back.
#[derive(Debug)]
pub struct ClusterState {
    pub smgr: Smgr,
    /// `pg_control` as read at open.
    pub control: ControlFile,
    pub(crate) buffers: bufmgr::Buffers,
    pub(crate) clog: clog::Clog,
    /// `pg_commit_ts` ([`commit_ts`]).
    pub commit_ts: commit_ts::CommitTs,
    pub(crate) subtrans: subtrans::Subtrans,
    pub(crate) transam: xact::Transam,
    /// `pg_multixact` ([`multixact`]).
    pub(crate) multixact: multixact::MultiXact,
    /// One checkpoint at a time (the checkpointer's and SQL CHECKPOINT's).
    pub(crate) checkpointing: std::sync::Mutex<()>,
    /// Callers waiting for [`Self::checkpointing`] that a spread
    /// checkpoint stops pacing for (`FastCheckpointRequested`).
    pub(crate) checkpoint_fast: std::sync::atomic::AtomicUsize,
    /// Held shared by a commit from its commit record until `pg_xact`
    /// says committed (`DELAY_CHKPT_START`); a checkpoint takes it
    /// exclusively once its redo point is set, so a commit whose record
    /// precedes the redo point is in the `pg_xact` it writes.
    pub(crate) delay_checkpoint: std::sync::RwLock<()>,
    /// Relation map changes of running transactions ([`relmap`]).
    pub(crate) relmap_pending: std::sync::Mutex<Vec<relmap::Pending>>,
    /// One map file writer at a time (`RelationMappingLock`).
    pub(crate) relmap_write: std::sync::Mutex<()>,
    /// Attached injection points ([`injection`]).
    pub(crate) injection: injection::Points,
    /// The relation lock table ([`lmgr`]).
    pub(crate) locks: lmgr::LockTable,
    /// Serializable transactions' SIREAD locks and rw-conflicts
    /// ([`predicate`]).
    pub(crate) predicate: predicate::PredicateLocks,
    /// Prepared transactions ([`twophase`]).
    pub(crate) twophase: twophase::TwoPhase,
    /// Replication slots ([`slot`]), loaded by [`Cluster::startup`].
    pub slots: slot::Slots,
    /// Replication origins' progress ([`origin`]), loaded by [`Cluster::startup`].
    pub origins: origin::Origins,
    pub repworkers: origin::RepWorkers,
    /// The walsenders ([`slot::WalSnds`]).
    pub walsnds: slot::WalSnds,
    pub syncrep: syncrep::SyncRep,
    /// Standby / archive recovery state ([`standby`]).
    pub recovery: standby::Recovery,
    /// The blessed anonymous row types ([`heap::RecordTypes`]).
    pub record_types: std::sync::Arc<heap::RecordTypes>,
    /// BRIN's `smgr_targblock` by index: where the last insert went
    /// (`RelationGetTargetBlock`). ponytail: one per cluster, not per
    /// backend like the heap's ([`TargetBlocks`]): BRIN ops have no
    /// session at hand; forgotten where stock's relcache invalidation would.
    pub(crate) target_blocks: std::sync::Mutex<std::collections::HashMap<RelFileLocator, u32>>,
    /// How many times each relation's target block was forgotten (the
    /// smgr / relcache invalidation every backend gets): a session's
    /// [`TargetBlocks`] entry from an earlier count is stale.
    pub(crate) target_gens: std::sync::Mutex<FastMap<RelFileLocator, u64>>,
    /// Bumped with any relation's forget count: an entry checked at the
    /// current value is good without a look at `target_gens`.
    pub(crate) target_epoch: std::sync::atomic::AtomicU64,
    /// Relation files removed by an ended transaction: a catalog snapshot
    /// that still names one is stale ([`Cluster::locator`], [`dropped`]).
    pub(crate) dropped_files: dropped::Registry,
    /// System catalog files numbered like user relations (a catalog that
    /// VACUUM FULL / CLUSTER rewrote), seen by [`Cluster::locator`]: logical
    /// decoding logs their changes as a catalog's ([`Cluster::is_catalog_file`]).
    pub(crate) catalog_files: std::sync::Mutex<std::collections::HashSet<RelFileLocator>>,
    /// Temporary relations' heap pages someone holds on to (pins: a scan's current
    /// page, a row an AFTER trigger is running for), by pin count: such a
    /// page can't be pruned (`ConditionalLockBufferForCleanup` fails).
    pins: std::sync::Mutex<std::collections::HashMap<(RelFileLocator, u32), u32>>,
    /// Running btree VACUUMs' cycle ids ([`nbtree::VacuumCycles`]).
    pub(crate) btree_vacuum: nbtree::VacuumCycles,
    /// Parallel workers running (bgworker.c `parallel_register_count -
    /// parallel_terminate_count`), against `max_parallel_workers`.
    pub parallel_workers: std::sync::atomic::AtomicU32,
    /// Parallel workers started so far: each gets its own (negative)
    /// process number, which names its temporary files.
    pub worker_ids: std::sync::atomic::AtomicI32,
    /// `WrapLimitsVacuumLock`: one [`Cluster::vac_truncate`] at a time.
    wrap_limits_vacuum: std::sync::Mutex<()>,
    /// `pg_database.encoding` by database OID ([`Cluster::db_encoding`]).
    db_encodings: std::sync::RwLock<std::collections::HashMap<Oid, &'static str>>,
    /// What text a type holds, by (database, type) ([`dbenc::types`]).
    type_shapes:
        std::sync::RwLock<std::collections::HashMap<(Oid, Oid), std::sync::Arc<dbenc::Shape>>>,
    /// Btree heights for the planner ([`nbtree::scan::tree_height`], stock's
    /// `rd_amcache`): (metapage generation, index blocks, height).
    pub(crate) bt_heights: std::sync::RwLock<FastMap<RelFileLocator, (u64, u32, u32)>>,
    /// Bumped by every btree metapage write: older `bt_heights` are stale.
    pub(crate) bt_meta_gen: std::sync::atomic::AtomicU64,
}

/// A session's handle on the [`ClusterState`] everyone shares, plus its own
/// buffer and WAL accounting ([`bufmgr::SessionIo`]). Every server session
/// (and the opener) makes one with [`Cluster::session`]; threads working
/// for a session share its handle.
#[derive(Debug)]
pub struct Cluster {
    st: std::sync::Arc<ClusterState>,
    pub io: std::sync::Arc<bufmgr::SessionIo>,
}

impl std::ops::Deref for Cluster {
    type Target = ClusterState;
    fn deref(&self) -> &ClusterState {
        &self.st
    }
}

impl Cluster {
    /// Another session's handle: the same cluster, its own accounting.
    pub fn session(&self) -> Cluster {
        Cluster {
            st: self.st.clone(),
            io: Default::default(),
        }
    }

    /// A parallel worker's handle: the same cluster, its own accounting
    /// ([`bufmgr::SessionIo::worker`]).
    pub fn worker(&self) -> Cluster {
        Cluster {
            st: self.st.clone(),
            io: self.io.worker(),
        }
    }

    /// Read and check `global/pg_control`.
    pub fn open(datadir: impl Into<PathBuf>) -> Result<Cluster> {
        let smgr = Smgr::new(datadir);
        let control = ControlFile::read(&smgr)?;
        let limits = xact::XidLimits::new(control.oldest_xid, control.oldest_xid_db, None);
        let transam = xact::Transam::new(control.next_xid, control.next_oid, limits);
        let buffers = bufmgr::Buffers::new(smgr.clone(), &control);
        let multixact = multixact::MultiXact::new(&control);
        // SetCommitTsLimit(checkPoint.oldestCommitTsXid, newestCommitTsXid)
        let cp = xlog::CONTROL_CHECKPOINT_COPY;
        let commit_ts =
            commit_ts::CommitTs::new(u32_at(&control.raw, cp + 80), u32_at(&control.raw, cp + 84));
        Ok(Cluster {
            io: Default::default(),
            st: std::sync::Arc::new(ClusterState {
                smgr,
                control,
                buffers,
                clog: Default::default(),
                commit_ts,
                subtrans: Default::default(),
                transam,
                multixact,
                checkpointing: Default::default(),
                checkpoint_fast: Default::default(),
                delay_checkpoint: Default::default(),
                relmap_pending: Default::default(),
                relmap_write: Default::default(),
                injection: Default::default(),
                locks: Default::default(),
                predicate: Default::default(),
                twophase: Default::default(),
                slots: Default::default(),
                origins: Default::default(),
                repworkers: Default::default(),
                walsnds: Default::default(),
                syncrep: Default::default(),
                recovery: Default::default(),
                record_types: Default::default(),
                target_blocks: Default::default(),
                target_gens: Default::default(),
                target_epoch: Default::default(),
                bt_heights: Default::default(),
                bt_meta_gen: Default::default(),
                dropped_files: Default::default(),
                catalog_files: Default::default(),
                pins: Default::default(),
                btree_vacuum: Default::default(),
                parallel_workers: Default::default(),
                worker_ids: Default::default(),
                wrap_limits_vacuum: Default::default(),
                db_encodings: Default::default(),
                type_shapes: Default::default(),
            }),
        })
    }

    /// `get_database_name` straight from `pg_database` (no locks held:
    /// it reads pages).
    pub fn database_name(&self, oid: Oid) -> Option<String> {
        let loc = (self.locator(None, bootstrap::PG_DATABASE, "pg_database", 0, 0)).ok()?;
        let desc = bootstrap::desc(bootstrap::PG_DATABASE)?;
        for t in self.scan(loc).ok()? {
            let v = t.ok()?.deform(self, &toast::SharedCatalogs, &desc).ok()?;
            if v[0].as_ref().map(|d| d.as_oid()) == Some(oid) {
                let n = v[1].as_ref()?.as_bytes();
                let n = &n[..n.iter().position(|&b| b == 0).unwrap_or(n.len())];
                return Some(String::from_utf8_lossy(n).into_owned());
            }
        }
        None
    }

    /// The server encoding of database `db` (`pg_database.encoding`, which
    /// never changes): the encoding its relations store text in
    /// ([`dbenc`]). Read from `pg_database` once; "UTF8" if not found.
    ///
    /// `db` 0 (shared catalogs, P9-45): the encoding of the lowest-OID
    /// database, template1 or else template0, i.e. initdb's. Stock stores
    /// the bytes of whichever database's session wrote a row: in a cluster
    /// of one encoding, this one (DEVIATIONS.md for mixed clusters).
    pub fn db_encoding(&self, db: Oid) -> &'static str {
        if let Some(e) = self.db_encodings.read().unwrap().get(&db) {
            return e;
        }
        let found = (|| {
            let loc = (self.locator(None, bootstrap::PG_DATABASE, "pg_database", 0, 0)).ok()?;
            let desc = bootstrap::desc(bootstrap::PG_DATABASE)?;
            let col = desc.iter().position(|a| a.name == "encoding")?;
            let mut best: Option<(Oid, i32)> = None;
            for t in self.scan(loc).ok()? {
                // raw: oid and encoding need no conversion (converting datname
                // would ask this for database 0)
                let v = (t.ok()?)
                    .deform_with(&desc[..=col], &mut |_| Ok(Vec::new()))
                    .ok()?;
                let oid = v[0].as_ref()?.as_oid();
                if oid == db || (db == 0 && best.is_none_or(|(b, _)| oid < b)) {
                    best = Some((oid, v[col].as_ref()?.as_i32()));
                }
            }
            best.map(|(_, e)| types::mb::encoding_name(e))
        })();
        match found {
            Some(e) => {
                self.set_db_encoding(db, e);
                e
            }
            None => "UTF8",
        }
    }

    /// Remember database `db`'s encoding (CREATE DATABASE: an OID may be reused).
    pub fn set_db_encoding(&self, db: Oid, enc: &'static str) {
        self.db_encodings.write().unwrap().insert(db, enc);
    }

    /// The end of vacuum.c `vac_truncate_clog`, given the oldest
    /// `datfrozenxid` and `datminmxid` with their databases' OIDs and
    /// names: `pg_xact` and the multixacts before them go
    /// (`TruncateCLOG`, `TruncateMultiXact`) and the wraparound limits
    /// move on (`SetTransactionIdLimit`, `SetMultiXactIdLimit`). The
    /// WARNINGs of limits passed already.
    pub fn vac_truncate(
        &self,
        frozen: (TransactionId, Oid, Option<String>),
        min_multi: (u32, Oid, Option<String>),
    ) -> Result<Vec<PgError>> {
        let _one = self
            .wrap_limits_vacuum
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.truncate_clog(frozen.0, frozen.1)?;
        self.truncate_commit_ts(frozen.0)?;
        self.truncate_multixact(min_multi.0, min_multi.1)?;
        let w1 = self.set_xid_limit(frozen.0, frozen.1, frozen.2);
        let w2 = self.set_multixact_limit(min_multi.0, min_multi.1, min_multi.2);
        Ok(w1.into_iter().chain(w2).collect())
    }

    /// Open a folder to run a server on (`StartupXLOG`): crash recovery
    /// first if it wasn't shut down cleanly, its LOG messages to `log`.
    /// `wal`: the settings checkpoints recycle segments and are requested by.
    /// `shared_buffers`: the pool's size in blocks, recovery's too.
    pub fn startup(
        datadir: impl Into<PathBuf>,
        wal: xlog::WalSettings,
        shared_buffers: usize,
        log: &mut dyn FnMut(PgError),
    ) -> Result<Cluster> {
        let datadir = datadir.into();
        let redo = xlogrecovery::recover(&Smgr::new(&datadir), wal, shared_buffers, log)?;
        let mut c = Cluster::open(datadir)?;
        let st = std::sync::Arc::get_mut(&mut c.st).expect("not shared yet");
        st.buffers.wal_settings = wal;
        st.slots = slot::Slots::load(&st.smgr)?;
        st.origins = origin::Origins::load(&st.smgr)?;
        match redo {
            Some((pool, last)) => {
                c.buffers.adopt(pool);
                c.commit_ts.set_last(last);
            }
            None => c.set_shared_buffers(shared_buffers),
        }
        c.restore_twophase(log)?;
        // StartupXLOG's SetTransactionIdLimit / SetMultiXactIdLimit (their
        // WARNINGs name OIDs: no catalog access yet), then the databases'
        // names for the checks' messages
        let (x, m) = (c.control.oldest_xid, c.control.oldest_multi);
        let (xdb, mdb) = (c.control.oldest_xid_db, c.control.oldest_multi_db);
        let w1 = c.set_xid_limit(x, xdb, None);
        let w2 = c.set_multixact_limit(m, mdb, None);
        w1.into_iter().chain(w2).for_each(log);
        c.set_xid_limit(x, xdb, c.database_name(xdb));
        c.set_multixact_limit(m, mdb, c.database_name(mdb));
        Ok(c)
    }

    /// The reloadable WAL settings changed (a reload): `wal_sync_method`,
    /// `max_wal_size`, `min_wal_size`, `wal_keep_size`, `wal_recycle`,
    /// `checkpoint_completion_target`, `max_slot_wal_keep_size`,
    /// `idle_replication_slot_timeout`. (`archive_mode` is postmaster-only.)
    pub fn reload_wal_settings(&self, new: xlog::WalSettings) {
        if !self.buffers.wal_open() {
            let mut s = self.buffers.wal_settings;
            s.max_wal_size_mb = new.max_wal_size_mb;
            s.min_wal_size_mb = new.min_wal_size_mb;
            s.wal_keep_size_mb = new.wal_keep_size_mb;
            s.max_slot_wal_keep_size_mb = new.max_slot_wal_keep_size_mb;
            s.idle_slot_timeout_secs = new.idle_slot_timeout_secs;
            s.completion_target = new.completion_target;
            s.recycle = new.recycle;
            s.sync_method = new.sync_method;
            *self.recovery.reloaded.lock().unwrap() = Some(s);
        }
        if self.buffers.wal_open() {
            let _ = (self.buffers).with_wal(false, |w, _| {
                let s = &mut w.settings;
                s.max_wal_size_mb = new.max_wal_size_mb;
                s.min_wal_size_mb = new.min_wal_size_mb;
                s.wal_keep_size_mb = new.wal_keep_size_mb;
                s.max_slot_wal_keep_size_mb = new.max_slot_wal_keep_size_mb;
                s.idle_slot_timeout_secs = new.idle_slot_timeout_secs;
                s.completion_target = new.completion_target;
                s.recycle = new.recycle;
                s.sync_method = new.sync_method;
                Ok(())
            });
        }
    }

    /// The WAL writer's `XLogBackgroundFlush`: make everything inserted
    /// durable (asynchronous commits included). Nothing while in recovery
    /// or before WAL is opened.
    // ponytail: flushes all of it each round where stock writes whole
    // pages and flushes at most every wal_writer_delay; same bound on
    // what a crash loses.
    pub fn wal_background_flush(&self) -> Result<()> {
        if !self.buffers.wal_open() || self.in_recovery() {
            return Ok(());
        }
        if (self.buffers).with_wal(false, |w, _| Ok(w.failed()))? {
            return Ok(());
        }
        self.buffers.flush_wal_to(false, xlog::Lsn::MAX)
    }

    /// Whether WAL volume calls for a checkpoint (`CHECKPOINT_CAUSE_XLOG`):
    /// answers yes once per request.
    pub fn take_checkpoint_request(&self) -> bool {
        self.buffers.take_checkpoint_request()
    }

    /// Whether pages carry checksums to verify.
    /// Forget `rel`'s insert target block (`RelationCloseSmgr` on a
    /// relcache invalidation): the next insert asks the FSM.
    pub fn forget_target_block(&self, rel: RelFileLocator) {
        self.target_blocks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&rel);
        let mut g = self.target_gens.lock().unwrap_or_else(|e| e.into_inner());
        (self.target_epoch).fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        *g.entry(rel).or_default() += 1;
    }

    /// `rel`'s forget count and the epoch it was read at.
    fn target_gen(&self, rel: RelFileLocator) -> (u64, u64) {
        let g = self.target_gens.lock().unwrap_or_else(|e| e.into_inner());
        let epoch = (self.target_epoch).load(std::sync::atomic::Ordering::Acquire);
        (g.get(&rel).copied().unwrap_or(0), epoch)
    }

    pub(crate) fn target_block(&self, rel: RelFileLocator) -> Option<u32> {
        let m = self.target_blocks.lock().unwrap_or_else(|e| e.into_inner());
        m.get(&rel).copied()
    }

    pub(crate) fn set_target_block(&self, rel: RelFileLocator, blk: u32) {
        let mut m = self.target_blocks.lock().unwrap_or_else(|e| e.into_inner());
        m.insert(rel, blk);
    }

    /// Size the shared buffer pool to `n` blocks (`shared_buffers`); only
    /// before the first page is read ([`bufmgr::Buffers::set_size`]).
    pub fn set_shared_buffers(&self, n: usize) {
        self.buffers.set_size(n)
    }

    /// `io_method` / `io_max_workers` ([`bufmgr::Buffers::set_io_workers`]).
    pub fn set_io_workers(&self, n: usize) {
        self.buffers.set_io_workers(n)
    }

    /// Stress tests: [`bufmgr::Buffers::set_jitter`].
    pub fn set_stress_jitter(&self, max_us: u32) {
        self.buffers.set_jitter(max_us)
    }

    /// `InitializeFastPathLocks`: `FastPathLockGroupsPerBackend` for this
    /// `max_locks_per_transaction`.
    pub fn set_max_locks_per_transaction(&self, n: i32) {
        let mut groups = 1u32;
        while groups < 1024 && n as u32 > groups * 16 {
            groups *= 2;
        }
        (self.locks.fp_groups).store(groups, std::sync::atomic::Ordering::Relaxed);
    }

    /// `pg_stat_lock.fastpath_exceeded` of relation locks since startup.
    pub fn fastpath_exceeded(&self) -> u64 {
        (self.locks.fastpath_exceeded).load(std::sync::atomic::Ordering::Relaxed)
    }

    /// [`bufmgr::Pool::local_buffers`].
    pub fn local_buffers(&self, backend: u32, temp_buffers: i32) -> i32 {
        self.buffers
            .share(&self.io)
            .local_buffers(backend, temp_buffers)
    }

    /// [`bufmgr::Pool::drop_local`].
    pub fn drop_local_buffers(&self, backend: u32) {
        self.buffers.share(&self.io).drop_local(backend)
    }

    /// Pin heap block `blk` of `rel` (`IncrBufferRefCount`): until
    /// [`Self::unpin`], on-access pruning leaves it alone. A shared block
    /// is pinned in its buffer descriptor; a temporary one in a table.
    pub fn pin(&self, rel: RelFileLocator, blk: u32) -> BufPin {
        self.pin_hit(rel, blk).0
    }

    /// [`Self::pin`], and whether a shared block was in the pool (a
    /// buffer hit; a temporary relation's block counts as read).
    pub(crate) fn pin_hit(&self, rel: RelFileLocator, blk: u32) -> (BufPin, bool) {
        if rel.backend.is_none() {
            let frame = self
                .buffers
                .pin_frame_hit(&self.io, &self.smgr, rel, Fork::Main, blk);
            if frame.is_some() {
                self.io.note_pin((rel, Fork::Main, blk), true);
            }
            let hit = frame.is_some_and(|f| f.1);
            let frame = frame.map(|f| f.0);
            return (BufPin { rel, blk, frame }, hit);
        }
        let mut m = self.pins.lock().unwrap_or_else(|e| e.into_inner());
        *m.entry((rel, blk)).or_default() += 1;
        let pin = BufPin {
            rel,
            blk,
            frame: None,
        };
        (pin, false)
    }

    /// [`Self::pin`]s of `blk` and the blocks after it that a scan reads
    /// next ([`bufmgr::Buffers::pin_run`]), into `pins` in block order
    /// (none if every frame is pinned); whether `blk` was in the pool.
    pub(crate) fn pin_run(
        &self,
        rel: RelFileLocator,
        blk: u32,
        ahead: u32,
        st: Option<&bufmgr::Strategy>,
        pins: &mut std::collections::VecDeque<(BufPin, bool)>,
    ) -> Result<bool> {
        let mut frames = Vec::new();
        let (io, smgr) = (&self.io, &self.smgr);
        let hit = (self.buffers).pin_run(io, smgr, rel, Fork::Main, blk, ahead, st, &mut frames)?;
        let hits = std::iter::once(hit).chain(std::iter::repeat(false));
        self.push_pins(rel, blk, frames.into_iter().zip(hits), pins);
        Ok(hit)
    }

    /// [`Self::pin_run`] reading asynchronously
    /// ([`bufmgr::Buffers::start_reads`]): pins of blocks `blk..blk + n`
    /// with whether each was in the pool; how many weren't.
    pub(crate) fn start_reads(
        &self,
        rel: RelFileLocator,
        blk: u32,
        n: u32,
        st: Option<&bufmgr::Strategy>,
        pins: &mut std::collections::VecDeque<(BufPin, bool)>,
    ) -> Result<u32> {
        let mut frames = Vec::new();
        let (io, smgr) = (&self.io, &self.smgr);
        let r = (self.buffers).start_reads(io, smgr, rel, Fork::Main, blk, n, st, &mut frames);
        self.push_pins(rel, blk, frames, pins);
        r
    }

    fn push_pins(
        &self,
        rel: RelFileLocator,
        blk: u32,
        frames: impl IntoIterator<Item = (usize, bool)>,
        pins: &mut std::collections::VecDeque<(BufPin, bool)>,
    ) {
        for (b, (i, hit)) in (blk..).zip(frames) {
            self.io.note_pin((rel, Fork::Main, b), true);
            let frame = Some(i);
            pins.push_back((BufPin { rel, blk: b, frame }, hit));
        }
    }

    pub fn unpin(&self, pin: BufPin) {
        if pin.rel.backend.is_none() {
            if let Some(i) = pin.frame {
                self.io.note_pin((pin.rel, Fork::Main, pin.blk), false);
                self.buffers.unpin_frame(i);
            }
            return;
        }
        let mut m = self.pins.lock().unwrap_or_else(|e| e.into_inner());
        if let std::collections::hash_map::Entry::Occupied(mut e) = m.entry((pin.rel, pin.blk)) {
            *e.get_mut() -= 1;
            if *e.get() == 0 {
                e.remove();
            }
        }
    }

    /// Whether anyone but our `ours` pins holds heap block `blk` pinned
    /// (`ConditionalLockBufferForCleanup` failing).
    pub(crate) fn pinned(&self, rel: RelFileLocator, blk: u32, ours: u32) -> bool {
        if rel.backend.is_none() {
            return self.buffers.pins(rel, Fork::Main, blk) > ours;
        }
        let m = self.pins.lock().unwrap_or_else(|e| e.into_inner());
        m.get(&(rel, blk)).is_some_and(|&n| n > ours)
    }

    pub fn checksums(&self) -> bool {
        self.control.data_checksum_version > 0
    }

    /// `XLogHintBitIsNeeded()`: checksums or `wal_log_hints`.
    pub fn log_hints(&self) -> bool {
        self.buffers.log_hints()
    }

    /// `wal_log_hints` ([`bufmgr::Buffers::set_wal_log_hints`]).
    pub fn set_wal_log_hints(&self, on: bool) {
        self.buffers.set_wal_log_hints(on)
    }

    /// The relation map of a database, or the shared one for `None`.
    pub fn relmap(&self, db: Option<Db>) -> Result<std::sync::Arc<relmap::RelMap>> {
        relmap::RelMap::cached(&self.smgr, &relmap::dir(db))
    }

    /// Where a relation's files are, from its `pg_class` row: `db = None`
    /// for shared relations (`relisshared`); `relfilenode = 0` means a mapped
    /// catalog, looked up in the relation map; `reltablespace = 0` means the
    /// database's default tablespace. Matches relcache.c
    /// `RelationInitPhysicalAddr`.
    pub fn locator(
        &self,
        db: Option<Db>,
        relid: Oid,
        relname: &str,
        relfilenode: Oid,
        reltablespace: Oid,
    ) -> Result<RelFileLocator> {
        let rel = if relfilenode != 0 {
            relfilenode
        } else {
            self.relmap(db)?.get(relid).ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "could not find relation mapping for relation \"%s\", OID %u", relname, relid
                )
            })?
        };
        let loc = match db {
            None => RelFileLocator {
                spc: smgr::GLOBAL_TABLESPACE,
                db: 0,
                rel,
                backend: None,
            },
            Some(d) => RelFileLocator {
                spc: if reltablespace == 0 {
                    d.tablespace
                } else {
                    reltablespace
                },
                db: d.oid,
                rel,
                backend: None,
            },
        };
        // The caller's pg_class row is older than a committed rewrite
        // (VACUUM FULL, CLUSTER, TRUNCATE, ALTER TABLE) that removed its
        // file: use the committed row instead, as stock's relcache entry is
        // rebuilt by AcceptInvalidationMessages after the relation lock
        // (lmgr.c LockRelationOid, relcache.c RelationInitPhysicalAddr).
        if let Some(d) = db
            && relfilenode != 0
            && self.file_dropped(loc)
            && let Some((node, spc)) = self.committed_file(d, relid)?
            && node != relfilenode
        {
            return self.locator(db, relid, relname, node, spc);
        }
        if relid < xact::FIRST_NORMAL_OBJECT_ID && rel >= xact::FIRST_NORMAL_OBJECT_ID {
            self.catalog_files
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(loc);
        }
        Ok(loc)
    }

    /// `RelationIsAccessibleInLogicalDecoding` by file: a system catalog's
    /// (numbered below `FirstNormalObjectId`, or rewritten).
    // ponytail: user_catalog_table relations count as user tables.
    pub fn is_catalog_file(&self, rel: RelFileLocator) -> bool {
        rel.rel < xact::FIRST_NORMAL_OBJECT_ID
            || self
                .catalog_files
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&rel)
    }

    /// The file (`relfilenode`, `reltablespace`) of relation `relid` in
    /// database `db` by its latest committed `pg_class` row, if it has one.
    // ponytail: a pg_class scan per stale locator (only after a rewrite
    // committed under a reader); stock gets it from relcache invalidation.
    fn committed_file(&self, db: Db, relid: Oid) -> Result<Option<(Oid, Oid)>> {
        let class = self.locator(Some(db), bootstrap::PG_CLASS, "pg_class", 0, 0)?;
        let desc = bootstrap::desc(bootstrap::PG_CLASS).expect("pg_class descriptor");
        let col = |name: &str| desc.iter().position(|a| a.name == name).unwrap();
        let (node, spc) = (col("relfilenode"), col("reltablespace"));
        for t in self.scan(class)? {
            // pg_class has no TOAST table: nothing out of line to fetch
            let v = t?.deform_with(&desc[..=node.max(spc)], &mut |_| Ok(Vec::new()))?;
            let get = |i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
            if get(0) == relid && get(node) != 0 {
                return Ok(Some((get(node), get(spc))));
            }
        }
        Ok(None)
    }

    /// Whether a main-fork block is in the pool (a buffer hit).
    pub fn block_cached(&self, rel: RelFileLocator, blk: u32) -> bool {
        self.buffers.is_cached(rel, Fork::Main, blk)
    }

    /// Sequential scan of a heap's tuples committed when it starts (a
    /// snapshot of its own, no transaction; see `heap::visible`). For a
    /// transaction's MVCC use `Transaction::scan`.
    pub fn scan(&self, rel: RelFileLocator) -> Result<HeapScan<'_>> {
        HeapScan::new(self, rel, heap::Vis::Latest)
    }

    /// The tuples [`Self::scan`] would see among the HOT chains at `tids`
    /// (an index's hits for a key).
    pub fn fetch_latest(
        &self,
        rel: RelFileLocator,
        tids: &[heap::Tid],
    ) -> Result<Vec<heap::HeapTuple>> {
        let (snap, owner) = self.scan_snapshot(rel.db);
        let r = (tids.iter())
            .filter_map(|&tid| {
                heapam::hot_search(self, rel, tid, |t| heap::visible(t, &snap, self)).transpose()
            })
            .collect();
        self.forget_scan_snapshot(owner);
        r
    }

    /// A scan of catalog rows as a change being decoded saw them.
    pub fn scan_historic(
        &self,
        rel: RelFileLocator,
        snap: std::sync::Arc<logical::HistoricSnapshot>,
    ) -> Result<HeapScan<'_>> {
        HeapScan::new(self, rel, heap::Vis::Historic(snap))
    }

    /// `XLogFlush(lsn)`.
    pub fn flush_wal(&self, lsn: xlog::Lsn) -> Result<()> {
        self.buffers.flush_wal_to(true, lsn)
    }

    /// `RelationGetNumberOfBlocks`: the main fork's length in blocks.
    pub fn nblocks(&self, rel: RelFileLocator) -> Result<u32> {
        self.fork_nblocks(rel, Fork::Main)
    }

    /// Write out a relation just rebuilt through the pool and drop its
    /// blocks ([`bufmgr::PoolGuard::bulk_flush`]).
    pub fn bulk_flush(&self, rel: RelFileLocator) -> Result<()> {
        self.buffers
            .write(&self.io)
            .bulk_flush(&self.smgr, rel, None)
    }

    /// A copy of block `blk` of `fork` as the pool sees it (contrib
    /// pageinspect, pgstattuple, pg_visibility, amcheck read pages raw).
    pub fn read_page(
        &self,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
    ) -> Result<Box<[u8; BLCKSZ]>> {
        let mut buf = Box::new([0u8; BLCKSZ]);
        self.buffers
            .read(&self.io, &self.smgr, rel, fork, blk, &mut buf)?;
        Ok(buf)
    }

    /// The shared buffer pool (pg_buffercache reads its descriptors).
    pub fn buffers(&self) -> &bufmgr::Buffers {
        &self.buffers
    }

    /// `smgrnblocks` of any fork (0 if it doesn't exist).
    pub fn fork_nblocks(&self, rel: RelFileLocator, fork: Fork) -> Result<u32> {
        self.buffers.nblocks_in(&self.io, &self.smgr, rel, fork)
    }
}

/// CRC-32C (Castagnoli), as `INIT_CRC32C`/`COMP_CRC32C`/`FIN_CRC32C` in
/// src/include/port/pg_crc32c.h.
pub(crate) fn crc32c(data: &[u8]) -> u32 {
    crc32c_parts(&[data])
}

/// CRC-32C of the concatenation of `parts`.
pub(crate) fn crc32c_parts(parts: &[&[u8]]) -> u32 {
    !parts.iter().fold(!0u32, |c, d| crc32c_update(c, d))
}

/// `COMP_CRC32C`: `crc` (starting at `!0`, finished with `!`) over `data`.
pub fn crc32c_update(crc: u32, data: &[u8]) -> u32 {
    crc32c::update(crc, data)
}

/// Little-endian field readers; callers check lengths first.
pub(crate) fn u16_at(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}
pub(crate) fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}
pub(crate) fn u64_at(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

/// The cluster a scan reads: borrowed, or shared so the scan can outlive
/// the borrow (a portal's executor kept between Executes and FETCHes).
pub enum ClusterRef<'a> {
    Borrowed(&'a Cluster),
    Shared(std::sync::Arc<Cluster>),
}

impl std::ops::Deref for ClusterRef<'_> {
    type Target = Cluster;

    fn deref(&self) -> &Cluster {
        match self {
            ClusterRef::Borrowed(c) => c,
            ClusterRef::Shared(c) => c,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn crc32c_check_value() {
        assert_eq!(super::crc32c(b"123456789"), 0xE306_9283);
    }
}

/// A backend's heap insert target blocks (`smgr_targblock` of its
/// `SMgrRelation`s, `RelationGetTargetBlock` / `RelationSetTargetBlock`):
/// the session keeps one across its transactions; each entry holds the
/// relation's forget count when set ([`Cluster::forget_target_block`]),
/// and a flag kept with it (a btree's `allequalimage`).
#[derive(Default, Debug)]
pub struct TargetBlocks(std::cell::RefCell<FastMap<RelFileLocator, TargetEntry>>);

/// A [`TargetBlocks`] entry: block, forget count, flag, and the
/// [`Cluster::target_epoch`] it was last checked at.
type TargetEntry = (u32, u64, bool, u64);

impl TargetBlocks {
    pub(crate) fn get(&self, c: &Cluster, rel: RelFileLocator) -> Option<u32> {
        self.get_with(c, rel).map(|(blk, _)| blk)
    }

    /// [`Self::get`] and the flag set with it; a stale entry goes.
    pub(crate) fn get_with(&self, c: &Cluster, rel: RelFileLocator) -> Option<(u32, bool)> {
        let mut m = self.0.borrow_mut();
        let e = m.get_mut(&rel)?;
        // (no relation's target forgotten since the last check: no lock)
        if e.3 != c.target_epoch.load(std::sync::atomic::Ordering::Acquire) {
            let (n, epoch) = c.target_gen(rel);
            if n != e.1 {
                m.remove(&rel);
                return None;
            }
            e.3 = epoch;
        }
        Some((e.0, e.2))
    }

    pub(crate) fn set(&self, c: &Cluster, rel: RelFileLocator, blk: u32) {
        self.set_with(c, rel, blk, false)
    }

    /// [`Self::set`] with a flag. An entry already there for the same
    /// block stays: the get that found it checked its forget count, or the
    /// next one drops it.
    pub(crate) fn set_with(&self, c: &Cluster, rel: RelFileLocator, blk: u32, flag: bool) {
        let mut m = self.0.borrow_mut();
        if m.get(&rel).is_some_and(|e| e.0 == blk && e.2 == flag) {
            return;
        }
        let (n, epoch) = c.target_gen(rel);
        m.insert(rel, (blk, n, flag, epoch));
    }

    pub(crate) fn forget(&self, rel: RelFileLocator) {
        self.0.borrow_mut().remove(&rel);
    }
}
