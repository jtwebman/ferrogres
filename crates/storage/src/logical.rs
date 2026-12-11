//! Logical decoding's WAL side (src/backend/replication/logical
//! decode.c, reorderbuffer.c, snapbuild.c, message.c): the records only it
//! needs (`XLOG_LOGICAL_MESSAGE`, `XLOG_HEAP_TRUNCATE`), and the
//! [`Decoder`] that turns WAL into committed transactions' changes with
//! what is needed to read the catalogs as they were for each change
//! ([`HistoricSnapshot`], used by [`crate::heap::Vis::Historic`]).
//!
//! The decoder keeps each transaction's changes in memory until its commit
//! (the reorder buffer), then hands them over in WAL order with its
//! subtransactions'. The snapshot builder tracks which transactions
//! committed: every one, not only those that changed catalogs, so a
//! historic snapshot is "committed before this change" with no need for
//! invalidation messages. Output plugins and catalog lookups are the
//! caller's (query's logicalfuncs).
//!
//! ponytail: no spill to disk past `logical_decoding_work_mem`, no
//! streaming of in-progress transactions, no two-phase decoding (a
//! prepared transaction is decoded at COMMIT PREPARED), no catalog rewrite
//! mappings (VACUUM FULL of a catalog while decoding); a change's catalog
//! snapshot is right about other transactions' commits but its `xmin` is
//! the builder's at the time.

use crate::xact::{CommandId, Transaction};
use crate::xlog::{self, Lsn, Put, Record};
use crate::xlogreader::Rec;
use crate::{Oid, RelFileLocator, Result, TransactionId, u16_at, u32_at, u64_at};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub const RM_LOGICALMSG_ID: u8 = 21;
const XLOG_HEAP_TRUNCATE: u8 = 0x30;
const XLOG_HEAP_INSERT: u8 = 0x00;
const XLOG_HEAP_DELETE: u8 = 0x10;
const XLOG_HEAP_UPDATE: u8 = 0x20;
const XLOG_HEAP_HOT_UPDATE: u8 = 0x40;
const XLOG_HEAP_CONFIRM: u8 = 0x50;
const XLOG_HEAP2_MULTI_INSERT: u8 = 0x50;
const XLOG_HEAP2_NEW_CID: u8 = 0x70;
const XLH_TRUNCATE_CASCADE: u8 = 1;
const XLH_TRUNCATE_RESTART_SEQS: u8 = 2;
const INVALID_CID: CommandId = u32::MAX;

fn precedes(a: TransactionId, b: TransactionId) -> bool {
    crate::xact::xid_precedes(a, b)
}

/// message.c `LogLogicalMessage`: `XLOG_LOGICAL_MESSAGE` of database `db`
/// (a transactional one gets the transaction an xid). Returns its end.
pub fn log_message(
    x: &Transaction,
    db: Oid,
    prefix: &str,
    message: &[u8],
    transactional: bool,
    flush: bool,
) -> Result<Lsn> {
    let xid = if transactional {
        x.xid()?
    } else {
        x.top_xid_if_any().unwrap_or(0)
    };
    let mut r = Record::new(RM_LOGICALMSG_ID, 0, xid);
    // xl_logical_message: dbId, transactional (+ padding), prefix_size,
    // message_size, then the prefix with its NUL and the message
    (r.main)
        .u32(db)
        .u8(transactional as u8)
        .u8(0)
        .u16(0)
        .u64(prefix.len() as u64 + 1)
        .u64(message.len() as u64);
    r.main.extend_from_slice(prefix.as_bytes());
    r.main.push(0);
    r.main.extend_from_slice(message);
    x.cluster().log(&r, !transactional && flush)
}

/// tablecmds.c `ExecuteTruncateGuts`' `XLOG_HEAP_TRUNCATE` for the
/// logically logged relations among a TRUNCATE's.
pub fn log_truncate(
    x: &Transaction,
    relids: &[Oid],
    cascade: bool,
    restart_seqs: bool,
) -> Result<()> {
    if relids.is_empty() || !x.cluster().slots.logical_info_active() {
        return Ok(());
    }
    let mut r = Record::new(xlog::RM_HEAP_ID, XLOG_HEAP_TRUNCATE, x.xid()?);
    let flags = if cascade { XLH_TRUNCATE_CASCADE } else { 0 }
        | if restart_seqs {
            XLH_TRUNCATE_RESTART_SEQS
        } else {
            0
        };
    // xl_heap_truncate: dbId, nrelids, flags (+ padding), relids
    (r.main)
        .u32(x.db.get())
        .u32(relids.len() as u32)
        .u8(flags)
        .u8(0)
        .u16(0);
    for &o in relids {
        r.main.u32(o);
    }
    x.cluster().log(&r, false).map(drop)
}

/// A catalog tuple's place: (spc, db, relfilenode, block, offset).
pub type TupleKey = (Oid, Oid, Oid, u32, u16);

/// A catalog snapshot for decoding (`SNAPSHOT_HISTORIC_MVCC`): xids below
/// `xmin` by `pg_xact`, others visible if in `committed`; the decoded
/// transaction's own (`own`, subtransactions included) by their command ids
/// from its `XLOG_HEAP2_NEW_CID` records against `curcid`.
#[derive(Debug, Clone)]
pub struct HistoricSnapshot {
    pub xmin: TransactionId,
    pub committed: HashSet<TransactionId>,
    pub own: HashSet<TransactionId>,
    pub curcid: CommandId,
    pub tuplecids: Arc<HashMap<TupleKey, (CommandId, CommandId)>>,
}

/// A decoded change (`ReorderBufferChange`). Tuples are whole heap tuples
/// (a zeroed header with the logged infomask bits, then the data), for
/// `HeapTuple::parse`.
#[derive(Debug, Clone)]
pub enum Change {
    Insert {
        rel: RelFileLocator,
        new: Vec<u8>,
    },
    Update {
        rel: RelFileLocator,
        old: Option<Vec<u8>>,
        new: Option<Vec<u8>>,
    },
    Delete {
        rel: RelFileLocator,
        old: Option<Vec<u8>>,
    },
    Truncate {
        relids: Vec<Oid>,
        cascade: bool,
        restart_seqs: bool,
    },
    Message {
        prefix: String,
        content: Vec<u8>,
    },
    /// `REORDER_BUFFER_CHANGE_INTERNAL_COMMAND_ID`: the transaction's own
    /// catalog rows from commands before this one are visible from here.
    CommandId(CommandId),
}

/// A change in its transaction's queue, with what its catalog snapshot
/// needs: the commits (`seq`) and catalog-changing commits (`cat_seq`)
/// the builder had seen, and its `xmin`.
#[derive(Debug, Clone)]
pub struct Queued {
    pub lsn: Lsn,
    pub change: Change,
    pub seq: u64,
    pub cat_seq: u64,
    pub xmin: TransactionId,
}

/// A transaction (`ReorderBufferTXN`), once committed: its changes and its
/// subtransactions', in WAL order.
#[derive(Debug, Clone, Default)]
pub struct Txn {
    pub xid: TransactionId,
    pub subxids: Vec<TransactionId>,
    pub first_lsn: Lsn,
    /// The commit record's start and end.
    pub commit_lsn: Lsn,
    pub end_lsn: Lsn,
    pub commit_time: i64,
    pub changes: Vec<Queued>,
    pub tuplecids: HashMap<TupleKey, (CommandId, CommandId)>,
    /// It wrote catalog rows (`XLOG_HEAP2_NEW_CID` seen).
    pub catalog_changes: bool,
    spec: Option<Queued>,
}

/// What [`Decoder::process`] found.
#[derive(Debug)]
pub enum Event {
    /// A transaction to hand to the output plugin.
    Commit(Box<Txn>),
    /// A non-transactional message.
    Message {
        lsn: Lsn,
        xid: TransactionId,
        prefix: String,
        content: Vec<u8>,
    },
    /// The snapshot became consistent at this LSN (decoding can start).
    Consistent(Lsn),
}

const SNAP_MAGIC: u32 = 0x4652_5342; // "FRSB"

/// The snapshot builder (snapbuild.c), its state at a WAL position.
#[derive(Debug, Clone, Default)]
struct Builder {
    /// 0: no `XLOG_RUNNING_XACTS` seen yet; 1: waiting for `remaining`;
    /// 2: consistent.
    state: u8,
    remaining: Vec<TransactionId>,
    /// Transactions below it may have begun before we could see all
    /// their changes: they aren't decoded.
    horizon: TransactionId,
    xmin: TransactionId,
    /// Committed xids at or above `xmin`, with their commit's sequence.
    committed: Vec<(TransactionId, u64)>,
    seq: u64,
    cat_seq: u64,
}

impl Builder {
    fn serialize(&self) -> Vec<u8> {
        let mut b = Vec::new();
        b.u32(SNAP_MAGIC)
            .u32(self.state as u32)
            .u32(self.horizon)
            .u32(self.xmin);
        b.u32(self.committed.len() as u32);
        for &(x, _) in &self.committed {
            b.u32(x);
        }
        b.u32(self.remaining.len() as u32);
        for &x in &self.remaining {
            b.u32(x);
        }
        b
    }

    fn deserialize(b: &[u8]) -> Option<Builder> {
        if b.len() < 20 || u32_at(b, 0) != SNAP_MAGIC {
            return None;
        }
        let mut s = Builder {
            state: u32_at(b, 4) as u8,
            horizon: u32_at(b, 8),
            xmin: u32_at(b, 12),
            ..Default::default()
        };
        let n = u32_at(b, 16) as usize;
        let mut at = 20;
        for _ in 0..n {
            b.get(at..at + 4)?;
            s.committed.push((u32_at(b, at), 0));
            at += 4;
        }
        let n = u32_at(b.get(at..at + 4)?, 0) as usize;
        at += 4;
        for _ in 0..n {
            b.get(at..at + 4)?;
            s.remaining.push(u32_at(b, at));
            at += 4;
        }
        Some(s)
    }
}

/// A place decoding can restart from: a record start, the builder state
/// just before it, and the catalog horizon it needs.
#[derive(Debug, Clone)]
pub struct RestartPoint {
    pub lsn: Lsn,
    pub state: Vec<u8>,
    pub catalog_xmin: TransactionId,
}

/// Decodes WAL records of one database into committed transactions.
#[derive(Debug, Default)]
pub struct Decoder {
    db: Oid,
    builder: Builder,
    txns: HashMap<TransactionId, Txn>,
    restarts: Vec<RestartPoint>,
}

/// `DecodeXLogTuple`: `xl_heap_header` + data to a whole heap tuple.
fn tuple(d: &[u8]) -> Option<Vec<u8>> {
    if d.len() < 5 {
        return None;
    }
    let mut t = vec![0u8; 23];
    t[18..23].copy_from_slice(&d[..5]);
    t.extend_from_slice(&d[5..]);
    Some(t)
}

impl Decoder {
    /// A decoder for database `db` that starts with the builder state
    /// `state` (from a [`RestartPoint`]; empty: none yet).
    pub fn new(db: Oid, state: &[u8]) -> Decoder {
        Decoder {
            db,
            builder: Builder::deserialize(state).unwrap_or_default(),
            ..Default::default()
        }
    }

    pub fn consistent(&self) -> bool {
        self.builder.state == 2
    }

    /// The builder's state now (for a [`RestartPoint`] at the next record).
    pub fn state(&self) -> Vec<u8> {
        self.builder.serialize()
    }

    /// The catalog horizon decoding from here needs.
    pub fn catalog_xmin(&self) -> TransactionId {
        self.builder.xmin
    }

    /// Where decoding can restart so that everything after `confirmed`
    /// is decoded again: the latest restart point at or before it and
    /// before every transaction still open (`LogicalIncreaseRestartDecodingForSlot`).
    pub fn restart_point(&mut self, confirmed: Lsn) -> Option<RestartPoint> {
        let open = (self.txns.values())
            .map(|t| t.first_lsn)
            .min()
            .unwrap_or(Lsn::MAX);
        let limit = open.min(confirmed);
        let i = self.restarts.iter().rposition(|r| r.lsn <= limit)?;
        self.restarts.drain(..i);
        Some(self.restarts[0].clone())
    }

    /// A restart point before record `lsn`, with the state as it is now.
    pub fn mark_restart(&mut self, lsn: Lsn) {
        if self.restarts.last().is_some_and(|r| r.lsn == lsn) {
            return;
        }
        self.restarts.push(RestartPoint {
            lsn,
            state: self.builder.serialize(),
            catalog_xmin: self.builder.xmin,
        });
    }

    /// The catalog snapshot for change `q` of committed `txn` at command
    /// id `curcid`.
    pub fn snapshot(&self, txn: &Txn, q: &Queued, curcid: CommandId) -> HistoricSnapshot {
        let own: HashSet<TransactionId> = std::iter::once(txn.xid)
            .chain(txn.subxids.iter().copied())
            .collect();
        let xmin = q.xmin;
        let committed = (self.builder.committed.iter())
            .filter(|&&(x, s)| s <= q.seq && !own.contains(&x) && !precedes(x, xmin))
            .map(|&(x, _)| x)
            .collect();
        HistoricSnapshot {
            xmin,
            committed,
            own,
            curcid,
            tuplecids: Arc::new(txn.tuplecids.clone()),
        }
    }

    fn txn(&mut self, xid: TransactionId, lsn: Lsn) -> &mut Txn {
        self.txns.entry(xid).or_insert_with(|| Txn {
            xid,
            first_lsn: lsn,
            ..Default::default()
        })
    }

    /// Whether changes of `xid` are wanted at all.
    fn wanted(&self, xid: TransactionId) -> bool {
        self.builder.state != 0 && xid != 0 && !precedes(xid, self.builder.horizon)
    }

    fn queue(&mut self, xid: TransactionId, lsn: Lsn, change: Change) {
        if !self.wanted(xid) {
            return;
        }
        let b = &self.builder;
        let q = Queued {
            lsn,
            change,
            seq: b.seq,
            cat_seq: b.cat_seq,
            xmin: if b.state == 2 { b.xmin } else { b.horizon },
        };
        self.txn(xid, lsn).changes.push(q);
    }

    /// `LogicalDecodingProcessRecord`.
    pub fn process(&mut self, r: &Rec) -> Result<Vec<Event>> {
        let mut ev = Vec::new();
        if self.wanted(r.xid) {
            self.txn(r.xid, r.lsn);
        }
        let op = r.op();
        match r.rmid {
            xlog::RM_XACT_ID => self.xact(r, &mut ev),
            xlog::RM_STANDBY_ID if op == 0x10 => self.running_xacts(r, &mut ev),
            xlog::RM_HEAP_ID => self.heap(r),
            xlog::RM_HEAP2_ID => self.heap2(r),
            RM_LOGICALMSG_ID if op == 0 => self.message(r, &mut ev),
            _ => {}
        }
        Ok(ev)
    }

    fn xact(&mut self, r: &Rec, ev: &mut Vec<Event>) {
        let Some(e) = crate::xlogrecovery::xact_end(r) else {
            return;
        };
        let top = e.xids[0];
        let b = &mut self.builder;
        if b.state == 1 {
            b.remaining.retain(|x| !e.xids.contains(x));
        }
        let mut txn = self.txns.remove(&top).unwrap_or_default();
        for s in &e.xids[1..] {
            if let Some(t) = self.txns.remove(s) {
                txn.first_lsn = if txn.first_lsn == 0 {
                    t.first_lsn
                } else {
                    txn.first_lsn.min(t.first_lsn)
                };
                txn.changes.extend(t.changes);
                txn.tuplecids.extend(t.tuplecids);
                txn.catalog_changes |= t.catalog_changes;
            }
        }
        if e.commit {
            let b = &mut self.builder;
            if b.state != 0 {
                b.seq += 1;
                for &x in &e.xids {
                    if !precedes(x, b.xmin) {
                        b.committed.push((x, b.seq));
                    }
                }
                if txn.catalog_changes || txn.first_lsn == 0 || precedes(top, b.horizon) {
                    b.cat_seq += 1;
                }
            }
        }
        if self.builder.state == 1 && self.builder.remaining.is_empty() {
            self.become_consistent(r.end, ev);
        }
        let other_db = e.db.is_some_and(|d| d != self.db);
        if e.commit && self.consistent() && !precedes(top, self.builder.horizon) && !other_db {
            txn.xid = top;
            txn.subxids = e.xids[1..].to_vec();
            txn.commit_lsn = r.lsn;
            txn.end_lsn = r.end;
            txn.commit_time = e.ts;
            if txn.first_lsn == 0 {
                txn.first_lsn = r.lsn;
            }
            txn.changes.sort_by_key(|q| q.lsn);
            ev.push(Event::Commit(Box::new(txn)));
        }
    }

    fn become_consistent(&mut self, lsn: Lsn, ev: &mut Vec<Event>) {
        let b = &mut self.builder;
        b.state = 2;
        if precedes(b.xmin, b.horizon) {
            b.xmin = b.horizon;
        }
        let h = b.horizon;
        b.committed.retain(|&(x, _)| !precedes(x, h));
        self.txns.retain(|&x, _| !precedes(x, h));
        ev.push(Event::Consistent(lsn));
    }

    /// `SnapBuildProcessRunningXacts`.
    fn running_xacts(&mut self, r: &Rec, ev: &mut Vec<Event>) {
        let m = &r.main;
        if m.len() < 24 {
            return;
        }
        let (xcnt, subxcnt) = (u32_at(m, 0) as usize, u32_at(m, 4) as usize);
        let (next, oldest) = (u32_at(m, 12), u32_at(m, 16));
        let xids: Vec<TransactionId> = (0..xcnt + subxcnt)
            .filter_map(|i| m.get(24 + 4 * i..28 + 4 * i).map(|b| u32_at(b, 0)))
            .collect();
        self.mark_restart(r.lsn);
        let b = &mut self.builder;
        match b.state {
            0 => {
                b.horizon = next;
                if xids.is_empty() {
                    b.xmin = next;
                    b.state = 2;
                    ev.push(Event::Consistent(r.end));
                } else {
                    b.xmin = oldest;
                    b.remaining = xids;
                    b.state = 1;
                }
            }
            1 => {
                b.remaining.retain(|&x| !precedes(x, oldest));
                if b.remaining.is_empty() {
                    self.become_consistent(r.end, ev);
                }
            }
            _ => {
                // ReorderBufferAbortOld: what didn't end before the
                // oldest running xid crashed
                self.txns.retain(|&x, _| !precedes(x, oldest));
                let mut keep = oldest;
                for t in self.txns.values() {
                    for q in &t.changes {
                        if precedes(q.xmin, keep) {
                            keep = q.xmin;
                        }
                    }
                }
                let b = &mut self.builder;
                if precedes(b.xmin, oldest) {
                    b.xmin = oldest;
                }
                b.committed.retain(|&(x, _)| !precedes(x, keep));
            }
        }
    }

    fn mine(&self, rel: &RelFileLocator) -> bool {
        rel.db == self.db && rel.rel >= crate::xact::FIRST_NORMAL_OBJECT_ID
    }

    fn heap(&mut self, r: &Rec) {
        let m = &r.main;
        let Some(b0) = r.block(0) else {
            if r.op() & 0x70 == XLOG_HEAP_TRUNCATE && m.len() >= 12 && u32_at(m, 0) == self.db {
                let n = u32_at(m, 4) as usize;
                let relids = (0..n)
                    .filter_map(|i| m.get(12 + 4 * i..16 + 4 * i).map(|b| u32_at(b, 0)))
                    .collect();
                let change = Change::Truncate {
                    relids,
                    cascade: m[8] & XLH_TRUNCATE_CASCADE != 0,
                    restart_seqs: m[8] & XLH_TRUNCATE_RESTART_SEQS != 0,
                };
                self.queue(r.xid, r.lsn, change);
            }
            return;
        };
        let rel = b0.rel;
        if !self.mine(&rel) || !self.wanted(r.xid) {
            return;
        }
        match r.op() & 0x70 {
            XLOG_HEAP_INSERT if m.len() >= 3 => {
                if m[2] & (1 << 3) == 0 {
                    return; // no XLH_INSERT_CONTAINS_NEW_TUPLE
                }
                let Some(new) = tuple(&b0.data) else { return };
                let q = Change::Insert { rel, new };
                if m[2] & (1 << 2) != 0 {
                    // XLH_INSERT_IS_SPECULATIVE: held until confirmed
                    let (seq, cat_seq) = (self.builder.seq, self.builder.cat_seq);
                    let xmin = self.builder.xmin;
                    self.txn(r.xid, r.lsn).spec = Some(Queued {
                        lsn: r.lsn,
                        change: q,
                        seq,
                        cat_seq,
                        xmin,
                    });
                } else {
                    self.queue(r.xid, r.lsn, q);
                }
            }
            XLOG_HEAP_CONFIRM => {
                if let Some(t) = self.txns.get_mut(&r.xid)
                    && let Some(q) = t.spec.take()
                {
                    t.changes.push(q);
                }
            }
            XLOG_HEAP_DELETE if m.len() >= 8 => {
                let flags = m[7];
                if flags & (1 << 3) != 0 {
                    // XLH_DELETE_IS_SUPER: the speculative insert is undone
                    if let Some(t) = self.txns.get_mut(&r.xid) {
                        t.spec = None;
                    }
                    return;
                }
                let old = (flags & 0b110 != 0).then(|| tuple(&m[8..])).flatten();
                self.queue(r.xid, r.lsn, Change::Delete { rel, old });
            }
            XLOG_HEAP_UPDATE | XLOG_HEAP_HOT_UPDATE if m.len() >= 14 => {
                let flags = m[7];
                if flags & (1 << 4) == 0 {
                    return; // no XLH_UPDATE_CONTAINS_NEW_TUPLE
                }
                // the block data: prefix/suffix lengths don't occur (never
                // compressed when logically logged)
                let new = tuple(&b0.data);
                let old = (flags & 0b1100 != 0).then(|| tuple(&m[14..])).flatten();
                self.queue(r.xid, r.lsn, Change::Update { rel, old, new });
            }
            _ => {}
        }
    }

    fn heap2(&mut self, r: &Rec) {
        let m = &r.main;
        match r.op() & 0x70 {
            XLOG_HEAP2_NEW_CID if m.len() >= 34 => {
                let (top, cmin, cmax) = (u32_at(m, 0), u32_at(m, 4), u32_at(m, 8));
                let key = (
                    u32_at(m, 16),
                    u32_at(m, 20),
                    u32_at(m, 24),
                    (u16_at(m, 28) as u32) << 16 | u16_at(m, 30) as u32,
                    u16_at(m, 32),
                );
                if !self.wanted(top) {
                    return;
                }
                let t = self.txn(top, r.lsn);
                t.catalog_changes = true;
                let e = t.tuplecids.entry(key).or_insert((cmin, cmax));
                if cmin != INVALID_CID {
                    e.0 = cmin;
                }
                if cmax != INVALID_CID {
                    e.1 = cmax;
                }
                let cid = match (cmin, cmax) {
                    (INVALID_CID, INVALID_CID) => return,
                    (INVALID_CID, c) | (c, INVALID_CID) => c,
                    (a, b) => a.max(b),
                };
                self.queue(r.xid, r.lsn, Change::CommandId(cid + 1));
            }
            XLOG_HEAP2_MULTI_INSERT if m.len() >= 4 => {
                let Some(b0) = r.block(0) else { return };
                let rel = b0.rel;
                if m[0] & (1 << 3) == 0 || !self.mine(&rel) || !self.wanted(r.xid) {
                    return;
                }
                let n = u16_at(m, 2) as usize;
                let d = &b0.data;
                let mut at = 0usize;
                for _ in 0..n {
                    at = at.next_multiple_of(2);
                    let Some(len) = d.get(at..at + 2).map(|b| u16_at(b, 0) as usize) else {
                        return;
                    };
                    let Some(t) = d.get(at + 2..at + 7 + len).and_then(tuple) else {
                        return;
                    };
                    at += 7 + len;
                    self.queue(r.xid, r.lsn, Change::Insert { rel, new: t });
                }
            }
            _ => {}
        }
    }

    /// `logicalmsg_decode`.
    fn message(&mut self, r: &Rec, ev: &mut Vec<Event>) {
        let m = &r.main;
        if m.len() < 24 || u32_at(m, 0) != self.db || !self.consistent() {
            return;
        }
        let transactional = m[4] != 0;
        let (plen, mlen) = (u64_at(m, 8) as usize, u64_at(m, 16) as usize);
        let Some(p) = m.get(24..24 + plen) else {
            return;
        };
        let Some(content) = m.get(24 + plen..24 + plen + mlen) else {
            return;
        };
        let prefix = String::from_utf8_lossy(p.strip_suffix(&[0]).unwrap_or(p)).into_owned();
        let content = content.to_vec();
        if transactional {
            self.queue(r.xid, r.lsn, Change::Message { prefix, content });
        } else {
            ev.push(Event::Message {
                lsn: r.lsn,
                xid: r.xid,
                prefix,
                content,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_state_round_trips() {
        let b = Builder {
            state: 2,
            horizon: 10,
            xmin: 9,
            committed: vec![(11, 0), (12, 0)],
            remaining: vec![7],
            ..Default::default()
        };
        let c = Builder::deserialize(&b.serialize()).unwrap();
        assert_eq!((c.state, c.horizon, c.xmin), (2, 10, 9));
        assert_eq!(c.committed, vec![(11, 0), (12, 0)]);
        assert_eq!(c.remaining, vec![7]);
        assert!(Builder::deserialize(b"junk").is_none());
    }
}
