//! Transactions without WAL: xid and OID assignment (varsup.c), the set of
//! running xids (procarray.c), snapshots (`GetSnapshotData`), command ids and
//! combo cids (xact.c, combocid.c), commit/abort into `pg_xact` (clog.c),
//! and files to delete at commit or abort (catalog/storage.c).
//!
//! ```no_run
//! # use std::sync::Arc;
//! let cluster = Arc::new(storage::Cluster::open("/data")?);
//! let xact = storage::Transaction::start(&cluster);   // StartTransaction
//! let snap = xact.snapshot();                          // per statement (READ COMMITTED)
//! // ... xact.scan(rel, &snap), heapam::insert(&xact, ...) ...
//! xact.command_counter_increment()?;                   // between statements
//! xact.commit()?;                                      // or .abort(); drop = abort
//! cluster.shutdown()?;                                 // clean pg_control for stock
//! # Ok::<(), errors::PgError>(())
//! ```
//!
//! Subtransactions (`begin_sub`, `commit_sub`, `abort_sub`): xids assigned
//! parent first, parents in `pg_subtrans`, up to
//! `PGPROC_MAX_CACHED_SUBXIDS` per transaction in the proc array (then it
//! overflows and readers look in `pg_subtrans`), snapshots with `subxip`.
//!
//! Not here yet: waiting for other transactions (row locks: conflicts come back as `TmFailure`),
//! xid wraparound limits (`xidStopLimit`), serializable snapshots.

use crate::clog::{FIRST_NORMAL_XID, XidStatus};
use crate::heap::{self, HeapScan, Vis};
use crate::{Cluster, Db, Oid, RelFileLocator, Result, TransactionId, xlog};
use errors::{error, sqlstate};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

pub type CommandId = u32;
/// `SubTransactionId`: numbers a transaction's subtransactions (1 = top).
pub type SubTransactionId = u32;
/// `PGPROC_MAX_CACHED_SUBXIDS`.
const MAX_CACHED_SUBXIDS: usize = 64;
pub const FIRST_COMMAND_ID: CommandId = 0;
const INVALID_COMMAND_ID: CommandId = u32::MAX;
/// `FirstNormalObjectId`: OIDs below are assigned by initdb.
pub const FIRST_NORMAL_OBJECT_ID: Oid = 16384;

/// `TransactionIdPrecedes` for normal xids (modulo-2^32 comparison).
pub fn xid_precedes(a: TransactionId, b: TransactionId) -> bool {
    if a < FIRST_NORMAL_XID || b < FIRST_NORMAL_XID {
        return a < b;
    }
    (a.wrapping_sub(b) as i32) < 0
}

/// Shared transaction state of a cluster (`TransamVariables` + ProcArray).
#[derive(Debug)]
pub(crate) struct Transam {
    inner: Mutex<TransamState>,
}

#[derive(Debug)]
pub(crate) struct TransamState {
    /// `nextXid` as a FullTransactionId (epoch << 32 | xid).
    pub next_xid: u64,
    pub next_oid: Oid,
    /// Running transactions (the proc array).
    running: Vec<Proc>,
    /// WAL position and `pg_control`, from our first write on.
    pub wal: Option<xlog::Wal>,
    /// `pg_control` says "in production" (we wrote since the last shutdown).
    writing: bool,
}

/// A running transaction's proc array entry: its top xid and cached subxids
/// (`PGPROC.subxids`, `XidCacheStatus`).
#[derive(Debug)]
struct Proc {
    xid: TransactionId,
    subxids: Vec<TransactionId>,
    overflowed: bool,
}

impl Transam {
    pub fn new(next_xid: u64, next_oid: Oid) -> Transam {
        Transam {
            inner: Mutex::new(TransamState {
                next_xid,
                next_oid,
                running: Vec::new(),
                wal: None,
                writing: false,
            }),
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, TransamState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Cluster {
    /// On the first write: check stock left the folder cleanly shut down,
    /// find the end of WAL, and mark `pg_control` "in production" so a crash
    /// is visible to stock (it then runs recovery; see `Cluster::shutdown`).
    pub(crate) fn begin_writing(&self, st: &mut TransamState) -> Result<()> {
        if st.writing {
            return Ok(());
        }
        if st.wal.is_none() {
            if self.control.state != crate::control::DbState::Shutdowned {
                return Err(error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "database system was not shut down cleanly; start stock postgres once to recover it"
                ));
            }
            st.wal = Some(xlog::Wal::open(&self.smgr, &self.control.raw)?);
        }
        st.wal
            .as_mut()
            .unwrap()
            .set_state(&self.smgr, xlog::DB_IN_PRODUCTION)?;
        st.writing = true;
        Ok(())
    }

    /// `GetNewObjectId`: the next OID, wrapping to `FirstNormalObjectId`.
    /// Uniqueness within a catalog is the caller's check
    /// (`GetNewOidWithIndex`).
    pub fn new_oid(&self) -> Result<Oid> {
        let mut st = self.transam.lock();
        self.begin_writing(&mut st)?;
        if st.next_oid < FIRST_NORMAL_OBJECT_ID {
            st.next_oid = FIRST_NORMAL_OBJECT_ID;
        }
        let oid = st.next_oid;
        st.next_oid = st.next_oid.wrapping_add(1);
        Ok(oid)
    }

    /// `GetXLogInsertRecPtr`, which upstream uses as the attribute version
    /// (`GetNextAttributeVersion`): the LSN our shutdown checkpoint will get.
    pub fn insert_lsn(&self) -> Result<u64> {
        let mut st = self.transam.lock();
        self.begin_writing(&mut st)?;
        Ok(st.wal.as_ref().unwrap().insert_lsn())
    }

    /// `TransactionIdIsInProgress` (callers check their own transaction
    /// first).
    pub fn xid_in_progress(&self, xid: TransactionId) -> bool {
        let mut overflowed = Vec::new();
        {
            let st = self.transam.lock();
            for p in &st.running {
                if p.xid == xid || (!xid_precedes(xid, p.xid) && p.subxids.contains(&xid)) {
                    return true;
                }
                if p.overflowed && !xid_precedes(xid, p.xid) {
                    overflowed.push(p.xid);
                }
            }
        }
        if overflowed.is_empty() {
            return false;
        }
        // Some subxids are only in pg_subtrans.
        if self.clog.status(&self.smgr, xid).ok() == Some(XidStatus::Aborted) {
            return false;
        }
        match self.subtrans.topmost(xid) {
            Ok(top) => top != xid && overflowed.contains(&top),
            Err(_) => false,
        }
    }

    /// `TransactionIdDidCommit` (bootstrap and frozen xids always did).
    pub fn xid_did_commit(&self, xid: TransactionId) -> Result<bool> {
        if xid < FIRST_NORMAL_XID {
            return Ok(xid != crate::clog::INVALID_XID);
        }
        Ok(self.clog.status(&self.smgr, xid)? == XidStatus::Committed)
    }

    /// Clean shutdown, as stock's shutdown checkpoint: write all modified
    /// pages and `pg_xact`, fsync, append a shutdown checkpoint record with
    /// our `nextXid`/`nextOid` and write `pg_control` (state "shut down").
    /// After this, stock `postgres` starts on the folder without recovery.
    /// Fails if a transaction is still running. Does nothing if we never
    /// wrote. The cluster stays usable (the next write starts over).
    pub fn shutdown(&self) -> Result<()> {
        let mut st = self.transam.lock();
        if !st.writing {
            return Ok(());
        }
        if !st.running.is_empty() {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot shut down with %d transactions in progress",
                st.running.len()
            ));
        }
        // Holding the xact lock while taking the page pool reverses the
        // heapam lock order; safe only because page writers hold an xid,
        // so with none running nobody holds the pool waiting for us.
        self.buffers.flush(&self.smgr, self.checksums())?;
        self.clog.flush(&self.smgr)?;
        self.subtrans.flush(&self.smgr)?;
        let (next_xid, next_oid) = (st.next_xid, st.next_oid);
        let wal = st.wal.as_mut().unwrap();
        wal.shutdown_checkpoint(&self.smgr, next_xid, next_oid)?;
        st.writing = false;
        Ok(())
    }

    /// The `pg_control` bytes we last wrote (`ControlFile.raw` layout), if
    /// we wrote one.
    pub fn written_control(&self) -> Option<Vec<u8>> {
        self.transam.lock().wal.as_ref().map(|w| w.control.clone())
    }
}

/// An MVCC snapshot (`SnapshotData` for `SNAPSHOT_MVCC`): xids `< xmin` are
/// finished, `>= xmax` not yet started, `xip` running at the time; the own
/// transaction is not in `xip` (see `Transaction::is_current`). `subxip`:
/// the running subxids, unless some transaction had too many
/// (`suboverflowed`: look up the top xid in `pg_subtrans`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub xmin: TransactionId,
    pub xmax: TransactionId,
    pub xip: Vec<TransactionId>,
    pub subxip: Vec<TransactionId>,
    pub suboverflowed: bool,
    /// Changes by our own commands `>= curcid` are not visible.
    pub curcid: CommandId,
}

impl Snapshot {
    /// `XidInMVCCSnapshot`: was `xid` still running for this snapshot?
    pub fn xid_in_snapshot(&self, c: &Cluster, xid: TransactionId) -> bool {
        self.in_snapshot(&c.subtrans, xid)
    }

    fn in_snapshot(&self, subtrans: &crate::subtrans::Subtrans, xid: TransactionId) -> bool {
        if xid_precedes(xid, self.xmin) {
            return false;
        }
        if !xid_precedes(xid, self.xmax) {
            return true;
        }
        if !self.suboverflowed {
            return self.subxip.contains(&xid) || self.xip.contains(&xid);
        }
        let Ok(top) = subtrans.topmost(xid) else {
            return true;
        };
        !xid_precedes(top, self.xmin) && self.xip.contains(&top)
    }
}

/// Combo cid → (cmin, cmax), and the reverse.
type Combos = (
    Vec<(CommandId, CommandId)>,
    HashMap<(CommandId, CommandId), CommandId>,
);

/// What a pending delete removes.
#[derive(Clone, Copy, Debug)]
enum Pending {
    Rel(RelFileLocator),
    /// A database directory (createdb's failure callback, dropdb's
    /// `remove_dbtablespaces`).
    Db(Db),
}

/// A top-level transaction (xact.c `TransactionState`, without the block
/// state machine, which is the server's). Methods take `&self` so a scan
/// (borrowing the transaction) can run while the same transaction updates
/// rows, as the executor does. Dropping it unfinished aborts it.
pub struct Transaction {
    cluster: Arc<Cluster>,
    /// The top transaction, then each open subtransaction.
    levels: RefCell<Vec<Level>>,
    /// The last `SubTransactionId` handed out.
    last_subid: Cell<SubTransactionId>,
    cid: Cell<CommandId>,
    cid_used: Cell<bool>,
    /// Combo cid → (cmin, cmax), and the reverse map (combocid.c).
    combos: RefCell<Combos>,
    /// Files to remove: (what, at commit?, nest level)
    /// (`PendingRelDelete`).
    pending_deletes: RefCell<Vec<(Pending, bool, usize)>>,
    done: Cell<bool>,
    /// `default_toast_compression`: `p` (pglz) or `l` (lz4, the default as in
    /// a stock build with lz4).
    toast_compression: Cell<u8>,
    /// `xactStartTimestamp`: microseconds since 2000-01-01 (a timestamptz).
    start_time: Cell<i64>,
}

/// One level of a transaction (`TransactionStateData`'s xid parts).
#[derive(Debug, Default)]
struct Level {
    xid: Option<TransactionId>,
    subid: SubTransactionId,
    /// `childXids`: xids of committed subtransactions (ascending, as
    /// children get theirs after their parents).
    children: Vec<TransactionId>,
    /// Ids of committed subtransactions (ascending).
    child_subids: Vec<SubTransactionId>,
}

impl std::fmt::Debug for Transaction {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Transaction")
            .field("levels", &self.levels.borrow())
            .field("cid", &self.cid.get())
            .finish()
    }
}

impl Transaction {
    /// `StartTransaction`: no xid until the first write.
    pub fn start(cluster: &Arc<Cluster>) -> Transaction {
        let d = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        // Unix epoch to 2000-01-01 is 946684800 s.
        let now = (d.as_secs() as i64 - 946_684_800) * 1_000_000 + d.subsec_micros() as i64;
        Self::start_at(cluster, now)
    }

    /// `StartTransaction` with `xactStartTimestamp` = `start_time`, a
    /// timestamptz (an implicit transaction starts when its statement did).
    pub fn start_at(cluster: &Arc<Cluster>, start_time: i64) -> Transaction {
        Transaction {
            cluster: cluster.clone(),
            levels: RefCell::new(vec![Level {
                subid: 1,
                ..Level::default()
            }]),
            last_subid: Cell::new(1),
            cid: Cell::new(FIRST_COMMAND_ID),
            cid_used: Cell::new(false),
            combos: RefCell::default(),
            pending_deletes: RefCell::default(),
            done: Cell::new(false),
            toast_compression: Cell::new(b'l'),
            start_time: Cell::new(start_time),
        }
    }

    /// Set `default_toast_compression` (`p` or `l`) for this transaction's
    /// writes; the session passes its GUC value in.
    pub fn set_default_toast_compression(&self, method: u8) {
        self.toast_compression.set(method);
    }

    pub fn default_toast_compression(&self) -> u8 {
        self.toast_compression.get()
    }

    /// `GetCurrentTransactionStartTimestamp`: a timestamptz.
    pub fn start_timestamp(&self) -> i64 {
        self.start_time.get()
    }

    pub fn cluster(&self) -> &Arc<Cluster> {
        &self.cluster
    }

    /// `GetCurrentTransactionIdIfAny`: the current (sub)transaction's xid.
    pub fn xid_if_any(&self) -> Option<TransactionId> {
        self.levels.borrow().last().unwrap().xid
    }

    /// `GetTopTransactionIdIfAny`.
    pub fn top_xid_if_any(&self) -> Option<TransactionId> {
        self.levels.borrow()[0].xid
    }

    /// `GetCurrentTransactionId`: the current (sub)transaction's xid,
    /// assigned on first use.
    pub fn xid(&self) -> Result<TransactionId> {
        let depth = self.levels.borrow().len() - 1;
        self.assign_xid(depth)
    }

    /// `AssignTransactionId`: parents first (`GetNewTransactionId`,
    /// `ExtendCLOG`, `ExtendSUBTRANS`, `SubTransSetParent`, the proc
    /// array's subxid cache).
    fn assign_xid(&self, depth: usize) -> Result<TransactionId> {
        if let Some(x) = self.levels.borrow()[depth].xid {
            return Ok(x);
        }
        let parent = match depth {
            0 => None,
            d => Some(self.assign_xid(d - 1)?),
        };
        let c = &self.cluster;
        let mut st = c.transam.lock();
        c.begin_writing(&mut st)?;
        let xid = st.next_xid as u32;
        c.clog.extend(xid);
        c.subtrans.extend(xid);
        // FullTransactionIdAdvance: skip the special xids after wraparound.
        st.next_xid += 1;
        while (st.next_xid as u32) < FIRST_NORMAL_XID {
            st.next_xid += 1;
        }
        match parent {
            None => st.running.push(Proc {
                xid,
                subxids: Vec::new(),
                overflowed: false,
            }),
            Some(p) => {
                c.subtrans.set_parent(xid, p);
                let top = self.levels.borrow()[0].xid;
                if let Some(proc) = st.running.iter_mut().find(|r| Some(r.xid) == top) {
                    if proc.subxids.len() < MAX_CACHED_SUBXIDS {
                        proc.subxids.push(xid);
                    } else {
                        proc.overflowed = true;
                    }
                }
            }
        }
        self.levels.borrow_mut()[depth].xid = Some(xid);
        Ok(xid)
    }

    /// `TransactionIdIsCurrentTransactionId`: ours, the top transaction's
    /// or an open or committed subtransaction's (not an aborted one's).
    pub fn is_current(&self, xid: TransactionId) -> bool {
        let l = self.levels.borrow();
        l.iter()
            .any(|l| l.xid == Some(xid) || l.children.binary_search(&xid).is_ok())
    }

    /// `GetCurrentTransactionNestLevel` - 1: 0 at top level.
    pub fn nest_level(&self) -> usize {
        self.levels.borrow().len() - 1
    }

    /// `GetCurrentSubTransactionId`.
    pub fn subid(&self) -> SubTransactionId {
        self.levels.borrow().last().unwrap().subid
    }

    /// Whether work done in subtransaction `id` still stands: it is open,
    /// or committed into one that is (not rolled back).
    pub fn subid_live(&self, id: SubTransactionId) -> bool {
        let l = self.levels.borrow();
        l.iter()
            .any(|l| l.subid == id || l.child_subids.binary_search(&id).is_ok())
    }

    /// `StartSubTransaction` (SAVEPOINT, `BeginInternalSubTransaction`):
    /// no xid until it writes.
    pub fn begin_sub(&self) {
        let subid = self.last_subid.get() + 1;
        self.last_subid.set(subid);
        self.levels.borrow_mut().push(Level {
            subid,
            ..Level::default()
        });
    }

    /// `CommitSubTransaction` (RELEASE): its xids and pending file
    /// deletions become the parent's (`AtSubCommit_childXids`,
    /// `AtSubCommit_smgr`). Nothing goes to `pg_xact` until the top
    /// transaction ends.
    pub fn commit_sub(&self) {
        let depth = self.nest_level();
        if depth == 0 {
            return;
        }
        let mut l = self.levels.borrow_mut();
        let sub = l.pop().unwrap();
        let parent = l.last_mut().unwrap();
        parent.children.extend(sub.xid);
        parent.children.extend(sub.children);
        parent.child_subids.push(sub.subid);
        parent.child_subids.extend(sub.child_subids);
        for p in self.pending_deletes.borrow_mut().iter_mut() {
            if p.2 == depth {
                p.2 = depth - 1;
            }
        }
    }

    /// `AbortSubTransaction` + `CleanupSubTransaction` (ROLLBACK TO, an
    /// error in an exception block): its xids are aborted in `pg_xact`
    /// right away (`RecordTransactionAbort(true)`) and leave the proc
    /// array (`XidCacheRemoveRunningXids`); its new files go.
    pub fn abort_sub(&self) -> Result<()> {
        let depth = self.nest_level();
        if depth == 0 {
            return Ok(());
        }
        let sub = self.levels.borrow_mut().pop().unwrap();
        let c = &self.cluster;
        let mut r = Ok(());
        if let Some(x) = sub.xid {
            let mut xids = vec![x];
            xids.extend(&sub.children);
            r = c.clog.set_tree(&c.smgr, &xids, XidStatus::Aborted);
            let top = self.top_xid_if_any();
            let mut st = c.transam.lock();
            if let Some(proc) = st.running.iter_mut().find(|p| Some(p.xid) == top) {
                proc.subxids.retain(|s| !xids.contains(s));
            }
        }
        let mut mine = Vec::new();
        self.pending_deletes.borrow_mut().retain(|p| {
            if p.2 == depth {
                mine.push(*p);
            }
            p.2 != depth
        });
        for (p, at_commit, _) in mine {
            if !at_commit {
                self.do_pending(p)?;
            }
        }
        r
    }

    /// `GetCurrentCommandId(used)`: `used` = this command writes.
    pub fn command_id(&self, used: bool) -> CommandId {
        if used {
            self.cid_used.set(true);
        }
        self.cid.get()
    }

    /// `CommandCounterIncrement`: make this command's changes visible to
    /// the next one (only if it changed anything).
    pub fn command_counter_increment(&self) -> Result<()> {
        if !self.cid_used.get() {
            return Ok(());
        }
        let next = self.cid.get() + 1;
        if next == INVALID_COMMAND_ID {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "cannot have more than 2^32-2 commands in a transaction"
            ));
        }
        self.cid.set(next);
        self.cid_used.set(false);
        Ok(())
    }

    /// `GetSnapshotData` (`GetTransactionSnapshot` / `GetLatestSnapshot`):
    /// the caller decides when to take a new one.
    pub fn snapshot(&self) -> Snapshot {
        let own = self.top_xid_if_any();
        let st = self.cluster.transam.lock();
        let xmax = st.next_xid as u32;
        let (mut xip, mut subxip, mut suboverflowed) = (Vec::new(), Vec::new(), false);
        for p in st.running.iter().filter(|p| Some(p.xid) != own) {
            xip.push(p.xid);
            subxip.extend(&p.subxids);
            suboverflowed |= p.overflowed;
        }
        if suboverflowed {
            subxip.clear();
        }
        // Our own xid counts for xmin (procarray.c does it outside the loop).
        let xmin = st
            .running
            .iter()
            .map(|p| p.xid)
            .fold(xmax, |m, x| if xid_precedes(x, m) { x } else { m });
        Snapshot {
            xmin,
            xmax,
            xip,
            subxip,
            suboverflowed,
            curcid: self.cid.get(),
        }
    }

    /// `GetComboCommandId`.
    pub(crate) fn combo_cid(&self, cmin: CommandId, cmax: CommandId) -> CommandId {
        let mut c = self.combos.borrow_mut();
        if let Some(&id) = c.1.get(&(cmin, cmax)) {
            return id;
        }
        let id = c.0.len() as CommandId;
        c.0.push((cmin, cmax));
        c.1.insert((cmin, cmax), id);
        id
    }

    /// `GetRealCmin` / `GetRealCmax` of a combo cid.
    pub(crate) fn combo_parts(&self, combo: CommandId) -> (CommandId, CommandId) {
        self.combos
            .borrow()
            .0
            .get(combo as usize)
            .copied()
            .unwrap_or((INVALID_COMMAND_ID, INVALID_COMMAND_ID))
    }

    /// Sequential scan with this snapshot (`table_beginscan`).
    pub fn scan(&self, rel: RelFileLocator, snapshot: &Snapshot) -> Result<HeapScan<'_>> {
        HeapScan::new(&self.cluster, rel, Vis::Mvcc(self, snapshot.clone()))
    }

    /// `heap_fetch`: the tuple at `tid` if visible to `snapshot`.
    pub fn fetch(
        &self,
        rel: RelFileLocator,
        tid: heap::Tid,
        snapshot: &Snapshot,
    ) -> Result<Option<heap::HeapTuple>> {
        let Some(t) = crate::heapam::read_tuple(&self.cluster, rel, tid)? else {
            return Ok(None);
        };
        Ok(heap::satisfies_mvcc(&t, snapshot, self)?.then_some(t))
    }

    /// Create a relation's main fork, removed again if we abort
    /// (`RelationCreateStorage`).
    pub fn create_storage(&self, rel: RelFileLocator) -> Result<()> {
        self.cluster.smgr.create(&rel, crate::Fork::Main)?;
        self.pending_deletes
            .borrow_mut()
            .push((Pending::Rel(rel), false, self.nest_level()));
        Ok(())
    }

    /// Whether this (sub)transaction, or a committed child of it, made the
    /// relation's current files (`rd_createSubid` or
    /// `rd_newRelfilelocatorSubid` equal to the current subtransaction):
    /// COPY FREEZE's test.
    pub fn storage_made_here(&self, rel: RelFileLocator) -> bool {
        let depth = self.nest_level();
        self.pending_deletes
            .borrow()
            .iter()
            .any(|(p, at_commit, d)| {
                !at_commit && *d == depth && matches!(p, Pending::Rel(r) if *r == rel)
            })
    }

    /// Copy every block of `src` to `dst`, whose main fork exists
    /// (`RelationCopyStorage`).
    pub fn copy_storage(&self, src: RelFileLocator, dst: RelFileLocator) -> Result<()> {
        let c = &self.cluster;
        c.buffers.lock().copy_rel(&c.smgr, c.checksums(), src, dst)
    }

    /// Create the init fork of an unlogged relation (`smgrcreate(...,
    /// INIT_FORKNUM)`); it goes with the relation's other files.
    pub fn create_init_fork(&self, rel: RelFileLocator) -> Result<()> {
        self.cluster.smgr.create(&rel, crate::Fork::Init)
    }

    /// Empty a relation right away, whatever happens to the transaction
    /// (`heap_truncate_one_rel`: only for relations this transaction
    /// created, or ON COMMIT DELETE ROWS).
    pub fn truncate_storage(&self, rel: RelFileLocator) -> Result<()> {
        let c = &self.cluster;
        c.buffers.lock().truncate(&c.smgr, rel)
    }

    /// Remove a relation's files when we commit (`RelationDropStorage`).
    pub fn drop_storage(&self, rel: RelFileLocator) {
        self.pending_deletes
            .borrow_mut()
            .push((Pending::Rel(rel), true, self.nest_level()));
    }

    /// CREATE DATABASE's copy (file-copy strategy): `dst`'s directory gets
    /// `src`'s files plus `src`'s modified pages (see `Pool::copy_db`);
    /// removed again if we abort. Only the default tablespace: a database
    /// with relations in other tablespaces isn't copied whole.
    // ponytail: no pg_tblspc walk (remove_dbtablespaces/CreateDatabaseUsingFileCopy
    // loop over pg_tablespace); add with CREATE TABLESPACE.
    pub fn create_database_dir(&self, src: Db, dst: Db) -> Result<()> {
        let c = &self.cluster;
        let from = crate::smgr::db_path(src.tablespace, src.oid);
        let to = crate::smgr::db_path(dst.tablespace, dst.oid);
        // Registered first: a half-done copy goes too.
        self.pending_deletes
            .borrow_mut()
            .push((Pending::Db(dst), false, self.nest_level()));
        // Hold the pool so nobody changes src's pages mid-copy.
        let mut pool = c.buffers.lock();
        c.smgr.copy_dir(&from, &to)?;
        pool.copy_db(src, dst);
        Ok(())
    }

    /// DROP DATABASE: remove the directory and forget its pages when we
    /// commit.
    pub fn drop_database_dir(&self, db: Db) {
        self.pending_deletes
            .borrow_mut()
            .push((Pending::Db(db), true, self.nest_level()));
    }

    /// `smgrDoPendingDeletes` for one entry.
    fn do_pending(&self, p: Pending) -> Result<()> {
        let c = &self.cluster;
        match p {
            Pending::Rel(rel) => {
                c.buffers.lock().forget(rel);
                c.smgr.unlink(&rel)?;
            }
            Pending::Db(db) => {
                c.buffers.lock().forget_db(db);
                let path = crate::smgr::db_path(db.tablespace, db.oid);
                if c.smgr.remove_dir(&path).is_err() {
                    // remove_dbtablespaces: a WARNING, the commit stands.
                    // ponytail: goes to the server log, not to the client.
                    let w = errors::report!(
                        Warning,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "some useless files may be left behind in old database directory \"%s\"",
                        path
                    );
                    eprintln!("{w}");
                }
            }
        }
        Ok(())
    }

    /// The end of the top transaction; subtransactions still open end
    /// with it.
    fn finish(&self, commit: bool) -> Result<()> {
        self.done.set(true);
        let c = &self.cluster;
        let levels = self.levels.take();
        if let Some(top) = levels[0].xid {
            let status = if commit {
                XidStatus::Committed
            } else {
                XidStatus::Aborted
            };
            let xids: Vec<TransactionId> = levels
                .iter()
                .flat_map(|l| l.xid.into_iter().chain(l.children.iter().copied()))
                .collect();
            // Record the outcome before leaving the running set, as
            // `RecordTransactionCommit` precedes `ProcArrayEndTransaction`.
            let r = c.clog.set_tree(&c.smgr, &xids, status);
            c.transam.lock().running.retain(|p| p.xid != top);
            r?;
        }
        for (p, at_commit, _) in self.pending_deletes.take() {
            if at_commit == commit {
                self.do_pending(p)?;
            }
        }
        Ok(())
    }

    /// A procedure's COMMIT or ROLLBACK (`SPI_commit`/`SPI_rollback`): end
    /// the transaction and start the next one in place, so borrowers of
    /// this object carry on in the new transaction.
    pub fn restart(&self, commit: bool, start_time: i64) -> Result<()> {
        let r = self.finish(commit);
        *self.levels.borrow_mut() = vec![Level {
            subid: 1,
            ..Level::default()
        }];
        self.last_subid.set(1);
        self.cid.set(FIRST_COMMAND_ID);
        self.cid_used.set(false);
        *self.combos.borrow_mut() = Combos::default();
        self.done.set(false);
        self.start_time.set(start_time);
        r
    }

    /// `CommitTransaction`. Not durable until `Cluster::shutdown` (no WAL).
    pub fn commit(self) -> Result<()> {
        self.finish(true)
    }

    /// `AbortTransaction`: our tuples become dead, our new files go.
    pub fn abort(self) -> Result<()> {
        self.finish(false)
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        if !self.done.get() {
            let _ = self.finish(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedes_wraps() {
        assert!(xid_precedes(3, 4));
        assert!(!xid_precedes(4, 4));
        assert!(xid_precedes(u32::MAX - 5, 10)); // across wraparound
        assert!(xid_precedes(2, 3)); // frozen precedes everything normal
    }

    #[test]
    fn snapshot_membership() {
        let st = crate::subtrans::Subtrans::default();
        let mut s = Snapshot {
            xmin: 100,
            xmax: 110,
            xip: vec![100, 105],
            subxip: vec![107],
            suboverflowed: false,
            curcid: 0,
        };
        assert!(!s.in_snapshot(&st, 99));
        assert!(s.in_snapshot(&st, 100));
        assert!(!s.in_snapshot(&st, 101));
        assert!(s.in_snapshot(&st, 105));
        assert!(s.in_snapshot(&st, 107));
        assert!(!s.in_snapshot(&st, 108));
        assert!(s.in_snapshot(&st, 110));
        // Overflowed: 108's top (via 106) is 105, still running.
        st.set_parent(106, 105);
        st.set_parent(108, 106);
        s.suboverflowed = true;
        assert!(s.in_snapshot(&st, 108));
        assert!(!s.in_snapshot(&st, 107));
    }
}
