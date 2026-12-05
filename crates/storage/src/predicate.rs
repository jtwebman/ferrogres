//! Serializable snapshot isolation: predicate (SIREAD) locks and the
//! rw-conflict graph between serializable transactions
//! (src/backend/storage/lmgr/predicate.c, predicate_internals.h).
//!
//! A SERIALIZABLE transaction registers with its first snapshot
//! ([`Transaction::serializable_snapshot`]). Its reads take SIREAD locks on
//! relations (seq scans), btree leaf pages and heap tuples; past a few
//! tuple locks on a page, or a few dozen page/tuple locks on a relation,
//! they are promoted to the coarser lock. Reading a tuple version a
//! concurrent serializable transaction wrote (or deleted) is a conflict
//! out ([`check_conflict_out`]); writing where another holds a SIREAD lock
//! is a conflict in ([`check_conflict_in`]). Each is an rw-edge reader →
//! writer. A pivot with an edge in and an edge out, whose out side commits
//! first, is a dangerous structure: one of them fails with
//! `could not serialize access due to read/write dependencies among
//! transactions` (40001), when the edge appears or at commit
//! ([`pre_commit`]). A committed transaction's locks stay until no
//! serializable transaction overlapping it is left.
//!
//! Relations are named by relfilenode (temporary relations and those of
//! initdb, below `FirstNormalObjectId`, don't take part): a relation
//! getting a new file has its locks carried over ([`transfer_to_heap`]).
//!
//! ponytail: one mutex for everything (upstream partitions its tables); no
//! summarizing of old committed transactions into `pg_serial`, so memory
//! grows with the serializable transactions overlapping the oldest running
//! one; no RO-safe snapshots or DEFERRABLE waits (P2-21 slice c); locks
//! of a dropped or truncated table stay until their holders go (as
//! upstream); no 2PC; the thresholds are the default
//! `max_pred_locks_per_*` settings.

use crate::heap::{self, HeapTuple, Tid, VacStatus};
use crate::xact::{FIRST_NORMAL_OBJECT_ID, xid_precedes};
use crate::{Cluster, Oid, RelFileLocator, Result, Snapshot, Transaction, TransactionId};
use errors::{PgError, error, sqlstate};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

const INVALID_BLOCK: u32 = u32::MAX;
/// `max_pred_locks_per_page` (default).
const MAX_PER_PAGE: i32 = 2;
/// `max_pred_locks_per_transaction / -max_pred_locks_per_relation - 1`
/// with the defaults (64, -2).
const MAX_PER_RELATION: i32 = 64 / 2 - 1;

/// `PREDICATELOCKTARGETTAG`: a relation, a page of it, or a tuple.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Target {
    pub db: Oid,
    /// The relfilenode.
    pub rel: Oid,
    /// `InvalidBlockNumber` (`u32::MAX`) for a relation.
    pub page: u32,
    /// 0 unless a tuple.
    pub off: u16,
}

impl Target {
    fn relation(r: &RelFileLocator) -> Target {
        Target {
            db: r.db,
            rel: r.rel,
            page: INVALID_BLOCK,
            off: 0,
        }
    }

    fn relation_of(t: &Target) -> Target {
        Target {
            page: INVALID_BLOCK,
            off: 0,
            ..*t
        }
    }

    fn page_of(r: &RelFileLocator, blk: u32) -> Target {
        Target {
            page: blk,
            ..Target::relation(r)
        }
    }

    fn tuple(r: &RelFileLocator, tid: Tid) -> Target {
        Target {
            page: tid.0,
            off: tid.1,
            ..Target::relation(r)
        }
    }

    /// `pg_locks.locktype`.
    pub fn kind(&self) -> &'static str {
        if self.off != 0 {
            "tuple"
        } else if self.page != INVALID_BLOCK {
            "page"
        } else {
            "relation"
        }
    }

    /// `GetParentPredicateLockTag`.
    fn parent(&self) -> Option<Target> {
        if self.off != 0 {
            Some(Target { off: 0, ..*self })
        } else if self.page != INVALID_BLOCK {
            Some(Target {
                page: INVALID_BLOCK,
                ..*self
            })
        } else {
            None
        }
    }

    /// `TargetTagIsCoveredBy`.
    fn covered_by(&self, by: &Target) -> bool {
        self.db == by.db
            && self.rel == by.rel
            && by.off == 0
            && ((self.off != 0 && by.page == self.page)
                || (by.page == INVALID_BLOCK && self.page != INVALID_BLOCK))
    }

    /// `MaxPredicateChildLocks`.
    fn max_children(&self) -> i32 {
        if self.page == INVALID_BLOCK {
            MAX_PER_RELATION
        } else {
            MAX_PER_PAGE
        }
    }
}

/// `LOCALPREDICATELOCK`.
#[derive(Debug, Default)]
struct Local {
    held: bool,
    children: i32,
}

/// `SERIALIZABLEXACT`.
#[derive(Debug)]
struct Sxact {
    pid: i32,
    top_xid: Option<TransactionId>,
    /// The transaction snapshot (`GetTransactionSnapshot`): `xmin` is also
    /// `TransactionXmin`.
    xmin: TransactionId,
    xmax: TransactionId,
    xip: Vec<TransactionId>,
    finished_before: TransactionId,
    committed: bool,
    prepared: bool,
    doomed: bool,
    read_only: bool,
    /// `MyXactDidWrite`.
    did_write: bool,
    /// `SXACT_FLAG_CONFLICT_OUT`: committed with an rw-edge out to a
    /// transaction that committed first.
    conflict_out: bool,
    commit_seq: u64,
    prepare_seq: u64,
    last_commit_before_snapshot: u64,
    earliest_out_conflict_commit: u64,
    /// rw-edges: the writers whose writes we read, the readers of ours.
    out_conflicts: Vec<u64>,
    in_conflicts: Vec<u64>,
    locks: HashSet<Target>,
    /// The backend-local lock table (`LocalPredicateLockHash`).
    local: HashMap<Target, Local>,
}

#[derive(Debug)]
struct State {
    sxacts: HashMap<u64, Sxact>,
    next_id: u64,
    /// `SerializableXidHash`: top xid → sxact.
    by_xid: HashMap<TransactionId, u64>,
    /// `PredicateLockTargetHash` with each target's holders.
    targets: HashMap<Target, Vec<u64>>,
    /// `FinishedSerializableTransactions`, in commit order.
    finished: VecDeque<u64>,
    last_commit_seq: u64,
    /// `WritableSxactCount`.
    writable: usize,
    /// `SxactGlobalXmin`: the oldest xmin of a running serializable
    /// transaction.
    global_xmin: Option<TransactionId>,
    can_partial_clear_through: u64,
    have_partial_cleared_through: u64,
    /// Relations that got a new file ([`transfer_to_heap`]), old → new, so
    /// locks moved to the old file later (an index rebuilt after its
    /// heap, TRUNCATE) reach the new one too. Cleared when no
    /// serializable transaction is left.
    moved: HashMap<Target, Target>,
}

impl Default for State {
    fn default() -> Self {
        State {
            sxacts: HashMap::new(),
            next_id: 1,
            by_xid: HashMap::new(),
            targets: HashMap::new(),
            finished: VecDeque::new(),
            // FirstNormalSerCommitSeqNo - 1
            last_commit_seq: 1,
            writable: 0,
            global_xmin: None,
            can_partial_clear_through: 0,
            have_partial_cleared_through: 0,
            moved: HashMap::new(),
        }
    }
}

/// The cluster's predicate lock manager (`PredXact` and its tables).
#[derive(Debug, Default)]
pub(crate) struct PredicateLocks(Mutex<State>);

impl PredicateLocks {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn failure(detail: &'static str, args: Vec<errors::Arg>) -> PgError {
    error!(
        sqlstate::T_R_SERIALIZATION_FAILURE,
        "could not serialize access due to read/write dependencies among transactions"
    )
    .detail(detail, args)
    .hint("The transaction might succeed if retried.", vec![])
}

/// `PredicateLockingNeededForRelation`.
fn needed(rel: &RelFileLocator) -> bool {
    rel.backend.is_none() && rel.db != 0 && rel.rel >= FIRST_NORMAL_OBJECT_ID
}

impl State {
    fn sx(&self, id: u64) -> Option<&Sxact> {
        self.sxacts.get(&id)
    }

    fn sx_mut(&mut self, id: u64) -> Option<&mut Sxact> {
        self.sxacts.get_mut(&id)
    }

    /// `RWConflictExists`.
    fn conflict_exists(&self, reader: u64, writer: u64) -> bool {
        match (self.sx(reader), self.sx(writer)) {
            (Some(r), Some(w)) => !r.doomed && !w.doomed && r.out_conflicts.contains(&writer),
            _ => false,
        }
    }

    /// `SetRWConflict`.
    fn set_conflict(&mut self, reader: u64, writer: u64) {
        if let Some(r) = self.sx_mut(reader)
            && !r.out_conflicts.contains(&writer)
        {
            r.out_conflicts.push(writer);
        }
        if let Some(w) = self.sx_mut(writer)
            && !w.in_conflicts.contains(&reader)
        {
            w.in_conflicts.push(reader);
        }
    }

    /// `ReleaseRWConflict`.
    fn release_conflict(&mut self, reader: u64, writer: u64) {
        if let Some(r) = self.sx_mut(reader) {
            r.out_conflicts.retain(|&w| w != writer);
        }
        if let Some(w) = self.sx_mut(writer) {
            w.in_conflicts.retain(|&r| r != reader);
        }
    }

    /// `FlagRWConflict`: `me` is the transaction checking.
    fn flag_conflict(&mut self, me: u64, reader: u64, writer: u64) -> Result<()> {
        self.check_failure(me, reader, writer)?;
        self.set_conflict(reader, writer);
        Ok(())
    }

    /// `OnConflict_CheckForSerializationFailure`: would the edge reader →
    /// writer complete a dangerous structure? Then fail if we're the
    /// writer, or the writer is past its commit check; else doom it.
    fn check_failure(&mut self, me: u64, reader: u64, writer: u64) -> Result<()> {
        let (Some(r), Some(w)) = (self.sx(reader), self.sx(writer)) else {
            return Ok(());
        };
        // R --rw--> W --rw--> T2, W committed after T2.
        let mut fail = w.committed && w.conflict_out;
        if !fail {
            fail = (w.out_conflicts.iter())
                .filter_map(|&t| self.sx(t))
                .any(|t2| {
                    t2.prepared
                        && (!r.committed || t2.prepare_seq <= r.commit_seq)
                        && (!w.committed || t2.prepare_seq <= w.commit_seq)
                        && (!r.read_only || t2.prepare_seq <= r.last_commit_before_snapshot)
                });
        }
        // T0 --rw--> R --rw--> W, W committed (or about to).
        if !fail && w.prepared && !r.read_only {
            fail = (r.in_conflicts.iter())
                .filter_map(|&t| self.sx(t))
                .any(|t0| {
                    !t0.doomed
                        && (!t0.committed || t0.commit_seq >= w.prepare_seq)
                        && (!t0.read_only || t0.last_commit_before_snapshot >= w.prepare_seq)
                });
        }
        if !fail {
            return Ok(());
        }
        if me == writer {
            return Err(failure(
                "Reason code: Canceled on identification as a pivot, during write.",
                vec![],
            ));
        }
        if w.prepared {
            return Err(failure(
                "Reason code: Canceled on conflict out to pivot %u, during read.",
                errors::args![w.top_xid.unwrap_or(0)],
            ));
        }
        if let Some(w) = self.sx_mut(writer) {
            w.doomed = true;
        }
        Ok(())
    }

    /// `CreatePredicateLock`.
    fn create_lock(&mut self, tag: Target, id: u64) {
        if let Some(s) = self.sx_mut(id)
            && s.locks.insert(tag)
        {
            self.targets.entry(tag).or_default().push(id);
        }
    }

    /// Drop `id`'s lock on `tag` from the shared tables.
    fn remove_lock(&mut self, tag: Target, id: u64) {
        if let Some(s) = self.sx_mut(id) {
            s.locks.remove(&tag);
        }
        if let Some(h) = self.targets.get_mut(&tag) {
            h.retain(|&x| x != id);
            if h.is_empty() {
                self.targets.remove(&tag);
            }
        }
    }

    /// `PredicateLockAcquire`.
    fn acquire(&mut self, id: u64, tag: Target) {
        let Some(s) = self.sx_mut(id) else { return };
        let held = |s: &Sxact, t: &Target| s.local.get(t).is_some_and(|l| l.held);
        // PredicateLockExists, CoarserLockCovers
        if held(s, &tag) {
            return;
        }
        let mut p = tag.parent();
        while let Some(t) = p {
            if held(s, &t) {
                return;
            }
            p = t.parent();
        }
        s.local.entry(tag).or_default().held = true;
        // CheckAndPromotePredicateLockRequest: count it in each parent
        let mut promote = None;
        let mut p = tag.parent();
        while let Some(t) = p {
            let l = s.local.entry(t).or_default();
            l.children += 1;
            if l.children > t.max_children() {
                promote = Some(t);
            }
            p = t.parent();
        }
        self.create_lock(tag, id);
        match promote {
            Some(t) => self.acquire(id, t),
            None if tag.off == 0 => self.delete_child_locks(id, tag),
            None => {}
        }
    }

    /// `DeleteChildTargetLocks`: our finer locks `tag` covers go.
    fn delete_child_locks(&mut self, id: u64, tag: Target) {
        let Some(s) = self.sx(id) else { return };
        let covered: Vec<Target> = s
            .locks
            .iter()
            .filter(|t| t.covered_by(&tag))
            .copied()
            .collect();
        for t in covered {
            self.remove_lock(t, id);
            self.decrement_parents(id, t);
        }
    }

    /// `DecrementParentLocks`.
    fn decrement_parents(&mut self, id: u64, tag: Target) {
        let Some(s) = self.sx_mut(id) else { return };
        let mut p = tag.parent();
        while let Some(t) = p {
            p = t.parent();
            let Some(l) = s.local.get_mut(&t) else {
                continue;
            };
            l.children = (l.children - 1).max(0);
            if l.children == 0 && !l.held {
                s.local.remove(&t);
            }
        }
    }

    /// `CheckTargetForConflictsIn`: every other transaction holding a
    /// SIREAD lock on `tag` that overlaps us has an rw-edge to us.
    fn conflicts_in(&mut self, id: u64, tag: Target, top_level: bool) -> Result<()> {
        let Some(holders) = self.targets.get(&tag).cloned() else {
            return Ok(());
        };
        let Some(my_xmin) = self.sx(id).map(|s| s.xmin) else {
            return Ok(());
        };
        let mut mine = false;
        for h in holders {
            if h == id {
                // Our own SIREAD lock on a tuple we now write isn't needed
                // (unless a subtransaction rolling back would lose it).
                mine = top_level && tag.off != 0;
                continue;
            }
            let Some(s) = self.sx(h) else { continue };
            if !s.doomed
                && (!s.committed || xid_precedes(my_xmin, s.finished_before))
                && !self.conflict_exists(h, id)
            {
                self.flag_conflict(id, h, id)?;
            }
        }
        if mine {
            self.remove_lock(tag, id);
            if let Some(s) = self.sx_mut(id) {
                s.local.remove(&tag);
            }
            self.decrement_parents(id, tag);
        }
        Ok(())
    }

    /// `ReleaseOneSerializableXact`: drop its locks and edges in; unless
    /// `partial`, its edges out and the transaction too.
    fn release_one(&mut self, id: u64, partial: bool) {
        let Some(s) = self.sx_mut(id) else { return };
        let locks = std::mem::take(&mut s.locks);
        s.local.clear();
        let outs = if partial {
            Vec::new()
        } else {
            s.out_conflicts.clone()
        };
        let ins = s.in_conflicts.clone();
        for t in locks {
            if let Some(h) = self.targets.get_mut(&t) {
                h.retain(|&x| x != id);
                if h.is_empty() {
                    self.targets.remove(&t);
                }
            }
        }
        for w in outs {
            self.release_conflict(id, w);
        }
        for r in ins {
            self.release_conflict(r, id);
        }
        if !partial
            && let Some(s) = self.sxacts.remove(&id)
            && let Some(x) = s.top_xid
        {
            self.by_xid.remove(&x);
        }
    }

    /// `SetNewSxactGlobalXmin`.
    fn set_global_xmin(&mut self) {
        self.global_xmin = (self.sxacts.values())
            .filter(|s| !s.committed)
            .map(|s| s.xmin)
            .reduce(|a, b| if xid_precedes(b, a) { b } else { a });
    }

    /// `ClearOldPredicateLocks`: committed transactions no running
    /// serializable one overlaps go; those only read-only ones overlap
    /// lose their locks.
    fn clear_old(&mut self) {
        let mut i = 0;
        while let Some(&id) = self.finished.get(i) {
            let Some(s) = self.sx(id) else {
                self.finished.remove(i);
                continue;
            };
            let (seq, ro) = (s.commit_seq, s.read_only);
            if self
                .global_xmin
                .is_none_or(|g| !xid_precedes(g, s.finished_before))
            {
                self.finished.remove(i);
                self.release_one(id, false);
            } else if seq > self.have_partial_cleared_through
                && seq <= self.can_partial_clear_through
            {
                if ro {
                    self.finished.remove(i);
                    self.release_one(id, false);
                } else {
                    self.release_one(id, true);
                    i += 1;
                }
                self.have_partial_cleared_through = seq;
            } else {
                break;
            }
        }
        if self.sxacts.is_empty() {
            self.moved.clear();
        }
    }
}

impl Transaction {
    /// `GetSerializableTransactionSnapshot`: the first snapshot of a
    /// SERIALIZABLE transaction, which from now on takes part in SSI. A
    /// read-only one with no read-write serializable transaction running
    /// can't be part of an anomaly and opts out.
    pub fn serializable_snapshot(&self, read_only: bool) -> Snapshot {
        let c = self.cluster();
        let mut st = c.predicate.lock();
        let snap = self.snapshot();
        if self.sxact.get().is_some()
            || read_only && !(st.sxacts.values()).any(|s| !s.committed && !s.doomed && !s.read_only)
        {
            return snap;
        }
        let id = st.next_id;
        st.next_id += 1;
        let top_xid = self.top_xid_if_any();
        let s = Sxact {
            pid: c.locks.pid_of(self.lock_owner),
            top_xid,
            xmin: snap.xmin,
            xmax: snap.xmax,
            xip: snap.xip.clone(),
            finished_before: 0,
            committed: false,
            prepared: false,
            doomed: false,
            read_only,
            did_write: false,
            conflict_out: false,
            commit_seq: u64::MAX,
            prepare_seq: u64::MAX,
            last_commit_before_snapshot: st.last_commit_seq,
            earliest_out_conflict_commit: 0,
            out_conflicts: Vec::new(),
            in_conflicts: Vec::new(),
            locks: HashSet::new(),
            local: HashMap::new(),
        };
        if !read_only {
            st.writable += 1;
        }
        if st.global_xmin.is_none_or(|g| xid_precedes(snap.xmin, g)) {
            st.global_xmin = Some(snap.xmin);
        }
        if let Some(x) = top_xid {
            st.by_xid.insert(x, id);
        }
        st.sxacts.insert(id, s);
        self.sxact.set(Some(id));
        snap
    }

    /// `IsolationIsSerializable` with SSI on: a serializable snapshot was
    /// taken.
    pub fn is_serializable(&self) -> bool {
        self.sxact.get().is_some()
    }
}

/// `RegisterPredicateLockingXid`: our top xid was just assigned.
pub(crate) fn register_xid(x: &Transaction, xid: TransactionId) {
    let Some(id) = x.sxact.get() else { return };
    let mut st = x.cluster().predicate.lock();
    if let Some(s) = st.sx_mut(id) {
        s.top_xid = Some(xid);
        st.by_xid.insert(xid, id);
    }
}

/// `PredicateLockRelation`: a scan that reads all of `rel` (seq scans,
/// and the conservative choice for index types without page locks).
pub fn lock_relation(x: &Transaction, rel: &RelFileLocator) {
    if let Some(id) = x.sxact.get()
        && needed(rel)
    {
        x.cluster()
            .predicate
            .lock()
            .acquire(id, Target::relation(rel));
    }
}

/// `PredicateLockPage`: a btree scan read leaf page `blk` of index `rel`
/// (`None`: the index is empty, lock all of it).
pub fn lock_page(c: &Cluster, sxact: Option<u64>, rel: &RelFileLocator, blk: Option<u32>) {
    if let Some(id) = sxact
        && needed(rel)
    {
        let t = blk.map_or(Target::relation(rel), |b| Target::page_of(rel, b));
        c.predicate.lock().acquire(id, t);
    }
}

/// `PredicateLockTID`: we read heap tuple `t`, visible to us.
pub fn lock_tuple(x: &Transaction, t: &HeapTuple) {
    let (Some(id), Some(rel)) = (x.sxact.get(), t.rel) else {
        return;
    };
    if !needed(&rel) || x.is_current(t.xmin) {
        return;
    }
    let mut st = x.cluster().predicate.lock();
    let relation = Target::relation(&rel);
    if st
        .sx(id)
        .is_some_and(|s| s.local.get(&relation).is_some_and(|l| l.held))
    {
        return;
    }
    st.acquire(id, Target::tuple(&rel, t.tid));
}

/// [`Transaction::serializable_snapshot`]'s id for a btree scan to lock
/// pages with ([`lock_page`]).
pub fn sxact(x: &Transaction) -> Option<u64> {
    x.sxact.get()
}

fn doomed_error(st: &State, id: u64, during: &'static str) -> Result<()> {
    if st.sx(id).is_some_and(|s| s.doomed) {
        return Err(failure(during, vec![]));
    }
    Ok(())
}

/// `HeapCheckForSerializableConflictOut`: we read tuple `t` (`visible` to
/// our snapshot or not). If a concurrent transaction inserted it (and we
/// can't see it) or deleted it (and we still see it), that is an rw-edge
/// from us to that transaction.
pub fn check_conflict_out(x: &Transaction, visible: bool, t: &HeapTuple) -> Result<()> {
    let (Some(id), Some(rel)) = (x.sxact.get(), t.rel) else {
        return Ok(());
    };
    if !needed(&rel) {
        return Ok(());
    }
    let c = x.cluster();
    let txmin = {
        let st = c.predicate.lock();
        doomed_error(
            &st,
            id,
            "Reason code: Canceled on identification as a pivot, during conflict out checking.",
        )?;
        match st.sx(id) {
            Some(s) => s.xmin,
            None => return Ok(()),
        }
    };
    let xid = match heap::satisfies_vacuum(t, c, txmin)? {
        VacStatus::Live if visible => return Ok(()),
        VacStatus::Live | VacStatus::InsertInProgress => t.xmin,
        VacStatus::RecentlyDead | VacStatus::DeleteInProgress => {
            let xid = if visible {
                heap::update_xid(t, c)?
            } else {
                t.xmin
            };
            if xid_precedes(xid, txmin) {
                return Ok(());
            }
            xid
        }
        VacStatus::Dead => return Ok(()),
    };
    if Some(xid) == x.top_xid_if_any() {
        return Ok(());
    }
    let xid = c.subtrans.topmost(xid)?;
    if xid_precedes(xid, txmin) {
        return Ok(());
    }
    conflict_out(c, id, xid)
}

/// `CheckForSerializableConflictOut` for writer `xid` (a top xid).
fn conflict_out(c: &Cluster, id: u64, xid: TransactionId) -> Result<()> {
    let mut st = c.predicate.lock();
    doomed_error(
        &st,
        id,
        "Reason code: Canceled on identification as a pivot, during conflict out checking.",
    )?;
    let Some(&w) = st.by_xid.get(&xid) else {
        return Ok(()); // not serializable, or long gone
    };
    let (Some(me), Some(ws)) = (st.sx(id), st.sx(w)) else {
        return Ok(());
    };
    if w == id || ws.doomed {
        return Ok(());
    }
    // A read-only transaction appears to run before a writer that
    // committed with no edge out to an earlier commit.
    if me.read_only
        && ws.committed
        && (!ws.conflict_out || me.last_commit_before_snapshot < ws.earliest_out_conflict_commit)
    {
        return Ok(());
    }
    // XidIsConcurrent: the write is in our snapshot, no conflict.
    let concurrent =
        !xid_precedes(xid, me.xmin) && (!xid_precedes(xid, me.xmax) || me.xip.contains(&xid));
    if !concurrent || st.conflict_exists(id, w) {
        return Ok(());
    }
    st.flag_conflict(id, id, w)
}

/// `CheckForSerializableConflictIn`: we are writing to `rel` (tuple `tid`
/// on page `blk`, either may be unknown): every SIREAD lock on the tuple,
/// the page or the relation is an rw-edge into us.
pub fn check_conflict_in(
    x: &Transaction,
    rel: &RelFileLocator,
    tid: Option<Tid>,
    blk: Option<u32>,
) -> Result<()> {
    let Some(id) = x.sxact.get() else {
        return Ok(());
    };
    if !needed(rel) {
        return Ok(());
    }
    let mut st = x.cluster().predicate.lock();
    doomed_error(
        &st,
        id,
        "Reason code: Canceled on identification as a pivot, during conflict in checking.",
    )?;
    if let Some(s) = st.sx_mut(id) {
        s.did_write = true;
    }
    let top = x.nest_level() == 0;
    if let Some(tid) = tid {
        st.conflicts_in(id, Target::tuple(rel, tid), top)?;
    }
    if let Some(blk) = blk {
        st.conflicts_in(id, Target::page_of(rel, blk), top)?;
    }
    st.conflicts_in(id, Target::relation(rel), top)
}

/// `PreCommit_CheckForSerializationFailure`: if we are the out side of a
/// pivot whose in side hasn't committed, the pivot is doomed (we commit,
/// so a retry makes progress). Then we count as prepared.
pub(crate) fn pre_commit(x: &Transaction) -> Result<()> {
    let Some(id) = x.sxact.get() else {
        return Ok(());
    };
    let mut st = x.cluster().predicate.lock();
    doomed_error(
        &st,
        id,
        "Reason code: Canceled on identification as a pivot, during commit attempt.",
    )?;
    let near: Vec<u64> = st.sx(id).map_or(Vec::new(), |s| s.in_conflicts.clone());
    for n in near {
        let Some(ns) = st.sx(n) else { continue };
        if ns.committed || ns.doomed {
            continue;
        }
        let dangerous = (ns.in_conflicts.iter()).any(|&f| {
            f == id
                || st
                    .sx(f)
                    .is_some_and(|fs| !fs.committed && !fs.read_only && !fs.doomed)
        });
        if !dangerous {
            continue;
        }
        if ns.prepared {
            return Err(failure(
                "Reason code: Canceled on commit attempt with conflict in from prepared pivot.",
                vec![],
            ));
        }
        if let Some(ns) = st.sx_mut(n) {
            ns.doomed = true;
        }
    }
    st.last_commit_seq += 1;
    let seq = st.last_commit_seq;
    if let Some(s) = st.sx_mut(id) {
        s.prepare_seq = seq;
        s.prepared = true;
    }
    Ok(())
}

/// `ReleasePredicateLocks` at the end of the transaction (after it left
/// the running set): a rollback's locks and edges go now, a commit's when
/// no overlapping serializable transaction is left (`ClearOldPredicateLocks`).
pub(crate) fn release(x: &Transaction, commit: bool) {
    let Some(id) = x.sxact.take() else { return };
    let c = x.cluster();
    let next_xid = c.next_full_xid() as TransactionId;
    let mut st = c.predicate.lock();
    st.last_commit_seq += commit as u64;
    let last = st.last_commit_seq;
    let Some(s) = st.sx_mut(id) else { return };
    let declared_ro = s.read_only;
    s.finished_before = next_xid;
    if commit {
        s.committed = true;
        s.commit_seq = last;
        // an implicit read-only transaction (committed without writing)
        s.read_only |= !s.did_write;
    } else {
        s.doomed = true;
        s.prepared = false;
    }
    let ro = s.read_only;
    let (outs, ins) = (s.out_conflicts.clone(), s.in_conflicts.clone());
    if !declared_ro {
        st.writable = st.writable.saturating_sub(1);
        if st.writable == 0 {
            st.can_partial_clear_through = last;
        }
    }
    for w in outs {
        let Some(ws) = st.sx(w) else { continue };
        let (w_committed, w_prep, w_lcbs) =
            (ws.committed, ws.prepare_seq, ws.last_commit_before_snapshot);
        if commit && !ro && w_committed {
            let s = st.sx_mut(id).unwrap();
            if !s.conflict_out || w_prep < s.earliest_out_conflict_commit {
                s.earliest_out_conflict_commit = w_prep;
            }
            s.conflict_out = true;
        }
        if !commit || w_committed || w_lcbs >= last {
            st.release_conflict(id, w);
        }
    }
    for r in ins {
        if !commit || st.sx(r).is_none_or(|rs| rs.committed || rs.read_only) {
            st.release_conflict(r, id);
        }
    }
    if commit {
        st.finished.push_back(id);
    } else {
        st.release_one(id, false);
    }
    st.set_global_xmin();
    st.clear_old();
}

/// `PredicateLockPageSplit`: btree page `old` of `rel` split, its upper
/// keys now on `new`; the new page gets a copy of each lock on the old.
pub(crate) fn page_split(c: &Cluster, rel: &RelFileLocator, old: u32, new: u32) {
    transfer(c, rel, old, new, false);
}

/// `PredicateLockPageCombine`: page `old` is going, its key space moves to
/// `new`, and so do its locks.
pub(crate) fn page_combine(c: &Cluster, rel: &RelFileLocator, old: u32, new: u32) {
    transfer(c, rel, old, new, true);
}

/// `TransferPredicateLocksToNewTarget` for pages.
fn transfer(c: &Cluster, rel: &RelFileLocator, old: u32, new: u32, remove_old: bool) {
    if !needed(rel) {
        return;
    }
    let mut st = c.predicate.lock();
    if st.global_xmin.is_none() {
        return;
    }
    let (from, to) = (Target::page_of(rel, old), Target::page_of(rel, new));
    let Some(holders) = st.targets.get(&from).cloned() else {
        return;
    };
    for h in holders {
        st.create_lock(to, h);
        if remove_old {
            st.remove_lock(from, h);
        }
    }
}

/// `TransferPredicateLocksToHeapRelation`: relation `from` loses its page
/// and tuple ids (an index dropped or rebuilt, a heap rewritten or
/// truncated into a new file), so whoever holds a SIREAD lock on it gets
/// a relation lock on heap `to` (the index's heap, or the heap's new
/// file). Locks are named by file, so the old file's stay, in case we
/// roll back; upstream names them by OID and drops them.
pub fn transfer_to_heap(c: &Cluster, from: &RelFileLocator, to: &RelFileLocator) {
    if !needed(from) {
        return;
    }
    let mut st = c.predicate.lock();
    if st.sxacts.is_empty() {
        return;
    }
    let (from, mut to) = (Target::relation(from), Target::relation(to));
    if from != to {
        st.moved.insert(from, to);
    }
    let mut holders: Vec<u64> = (st.targets.iter())
        .filter(|(t, _)| Target::relation_of(t) == from)
        .flat_map(|(_, h)| h.iter().copied())
        .collect();
    holders.sort_unstable();
    holders.dedup();
    if holders.is_empty() {
        return;
    }
    let mut seen = HashSet::new();
    while seen.insert(to) {
        for &h in &holders {
            st.acquire(h, to);
        }
        match st.moved.get(&to) {
            Some(&next) => to = next,
            None => break,
        }
    }
}

/// `CheckTableForSerializableConflictIn`: TRUNCATE or DROP TABLE of heap
/// `rel` deletes every row, so each SIREAD lock on it, of any granularity,
/// is an rw-edge into us.
pub fn check_table_conflict_in(x: &Transaction, rel: &RelFileLocator) -> Result<()> {
    let Some(id) = x.sxact.get() else {
        return Ok(());
    };
    if !needed(rel) {
        return Ok(());
    }
    let mut st = x.cluster().predicate.lock();
    if let Some(s) = st.sx_mut(id) {
        s.did_write = true;
    }
    let heap = Target::relation(rel);
    let mut tags: Vec<Target> = (st.targets.keys())
        .filter(|t| Target::relation_of(t) == heap)
        .copied()
        .collect();
    tags.sort_unstable();
    for t in tags {
        st.conflicts_in(id, t, false)?;
    }
    Ok(())
}

impl Cluster {
    /// `GetPredicateLockStatusData`: every SIREAD lock, with its holder's
    /// pid; not those left on a relation's old file ([`transfer_to_heap`]).
    pub fn predicate_lock_status(&self) -> Vec<(i32, Target)> {
        let st = self.predicate.lock();
        let mut v: Vec<(i32, Target)> = (st.targets.iter())
            .filter(|(t, _)| !st.moved.contains_key(&Target::relation_of(t)))
            .flat_map(|(t, hs)| hs.iter().filter_map(|h| st.sx(*h).map(|s| (s.pid, *t))))
            .collect();
        v.sort_unstable();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel() -> RelFileLocator {
        RelFileLocator {
            spc: 1663,
            db: 5,
            rel: 16400,
            backend: None,
        }
    }

    fn sxact(st: &mut State) -> u64 {
        let id = st.next_id;
        st.next_id += 1;
        st.sxacts.insert(
            id,
            Sxact {
                pid: 1,
                top_xid: None,
                xmin: 100,
                xmax: 100,
                xip: Vec::new(),
                finished_before: 0,
                committed: false,
                prepared: false,
                doomed: false,
                read_only: false,
                did_write: false,
                conflict_out: false,
                commit_seq: u64::MAX,
                prepare_seq: u64::MAX,
                last_commit_before_snapshot: 1,
                earliest_out_conflict_commit: 0,
                out_conflicts: Vec::new(),
                in_conflicts: Vec::new(),
                locks: HashSet::new(),
                local: HashMap::new(),
            },
        );
        id
    }

    /// Three tuple locks on a page become a page lock; 32 page/tuple
    /// locks on a relation become a relation lock.
    #[test]
    fn promotion() {
        let mut st = State::default();
        let id = sxact(&mut st);
        let r = rel();
        st.acquire(id, Target::tuple(&r, (0, 1)));
        st.acquire(id, Target::tuple(&r, (0, 2)));
        assert_eq!(st.sxacts[&id].locks.len(), 2);
        st.acquire(id, Target::tuple(&r, (0, 3)));
        let locks: Vec<_> = st.sxacts[&id].locks.iter().copied().collect();
        assert_eq!(locks, vec![Target::page_of(&r, 0)]);
        for blk in 1..40 {
            st.acquire(id, Target::page_of(&r, blk));
        }
        let locks: Vec<_> = st.sxacts[&id].locks.iter().copied().collect();
        assert_eq!(locks, vec![Target::relation(&r)]);
        assert_eq!(st.targets.len(), 1);
    }
}
