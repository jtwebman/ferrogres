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
//! Past `logical_decoding_work_mem` the largest transaction's changes go
//! to `pg_replslot/<slot>/xid-<xid>-lsn-<X>-<X>.spill` files (one per WAL
//! segment, like `ReorderBufferSerializeTXN`), read back a block at a time
//! at its commit ([`Txn::changes`]) and removed when it is done.
//!
//! When the output plugin can stream (`ctx->streaming`), the largest
//! top-level transaction goes to it instead, in progress
//! (`ReorderBufferStreamTXN`: [`Event::Stream`] blocks, then
//! [`Event::StreamAbort`] or a streamed [`Event::Commit`]). Subtransactions
//! are tied to their top-level transaction by `XLOG_XACT_ASSIGNMENT`.
//!
//! With `twophase` (`ctx->twophase`), a prepared transaction goes to the
//! plugin at its PREPARE ([`Event::Prepare`]) and stays as a stub until
//! COMMIT/ROLLBACK PREPARED ([`Event::CommitPrepared`],
//! [`Event::RollbackPrepared`]); one prepared before `two_phase_at`, or
//! seen before `start_decoding_at`, keeps its changes until then.
//!
//! ponytail: no catalog rewrite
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
    r.origin = x.origin().0;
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
    /// The (sub)transaction that made it.
    pub xid: TransactionId,
    pub change: Change,
    pub seq: u64,
    pub cat_seq: u64,
    pub xmin: TransactionId,
}

/// A transaction (`ReorderBufferTXN`), once committed: its changes and its
/// subtransactions', in WAL order ([`Txn::changes`]).
#[derive(Debug, Default)]
pub struct Txn {
    pub xid: TransactionId,
    pub subxids: Vec<TransactionId>,
    pub first_lsn: Lsn,
    /// The commit record's start and end.
    pub commit_lsn: Lsn,
    pub end_lsn: Lsn,
    pub commit_time: i64,
    /// The commit's replication origin (0: local) and `origin_lsn`.
    pub origin_id: u16,
    pub origin_lsn: Lsn,
    /// The changes in memory (the others are in `spilled`).
    changes: Vec<Queued>,
    pub tuplecids: HashMap<TupleKey, (CommandId, CommandId)>,
    /// It wrote catalog rows (`XLOG_HEAP2_NEW_CID` seen).
    pub catalog_changes: bool,
    spec: Option<Queued>,
    /// `size`: bytes of the changes in memory; `total_size`: of all.
    size: usize,
    pub total_size: usize,
    /// The first change's `xmin` (the oldest any of them needs).
    first_xmin: TransactionId,
    /// Spill files, one run of them per (sub)transaction spilled.
    spilled: Vec<SpillFiles>,
    /// Found aborted while over the memory limit: changes dropped.
    aborted: bool,
    /// Sent to the plugin in progress (`RBTXN_IS_STREAMED`). In an
    /// [`Event::Stream`]: before this block.
    pub streamed: bool,
    /// A top-level transaction (with its subtransactions') with a change
    /// the plugin gets (`RBTXN_HAS_STREAMABLE_CHANGE`), or with TOAST
    /// chunks whose row hasn't come yet (`RBTXN_HAS_PARTIAL_CHANGE`).
    streamable: bool,
    partial: bool,
    /// It queued a change (`base_snapshot` set), even if they are gone.
    pub based: bool,
    /// PREPARE TRANSACTION's GID, record start and end, and time, once
    /// seen (`RBTXN_IS_PREPARED`; `prepare_lsn` 0: not prepared).
    pub gid: String,
    pub prepare_lsn: Lsn,
    pub prepare_end: Lsn,
    pub prepare_time: i64,
}

impl Txn {
    /// Whether it has any change.
    pub fn has_changes(&self) -> bool {
        !self.changes.is_empty() || !self.spilled.is_empty()
    }

    /// Its changes dropped (sent at PREPARE already).
    fn clear_changes(&mut self) {
        self.changes = Vec::new();
        self.spilled.clear();
        (self.size, self.total_size) = (0, 0);
    }

    /// `ReorderBufferCommitChild`: subtransaction `t`'s changes become
    /// part of this one.
    fn absorb(&mut self, mut t: Txn) {
        self.first_lsn = match self.first_lsn {
            0 => t.first_lsn,
            f => f.min(t.first_lsn),
        };
        self.changes.append(&mut t.changes);
        self.spilled.append(&mut t.spilled);
        self.tuplecids.extend(std::mem::take(&mut t.tuplecids));
        self.catalog_changes |= t.catalog_changes;
        self.based |= t.based;
        self.size += t.size;
        self.total_size += t.total_size;
    }

    /// Its changes in WAL order, the spilled ones read back as needed
    /// (`ReorderBufferIterTXNInit`: a merge of the spilled runs and the
    /// changes in memory).
    pub fn changes(&self) -> Changes<'_> {
        Changes {
            mem: self.changes.iter().peekable(),
            runs: (self.spilled.iter())
                .map(|f| (SpillReader::new(f), None))
                .collect(),
            started: false,
        }
    }

    fn push(&mut self, q: Queued) -> usize {
        let n = q.size();
        if self.first_xmin == 0 {
            self.first_xmin = q.xmin;
        }
        self.size += n;
        self.total_size += n;
        self.based = true;
        self.changes.push(q);
        n
    }
}

/// The changes of a [`Txn`] in WAL order.
pub struct Changes<'a> {
    mem: std::iter::Peekable<std::slice::Iter<'a, Queued>>,
    runs: Vec<(SpillReader<'a>, Option<Queued>)>,
    started: bool,
}

impl Changes<'_> {
    /// The next change (`ReorderBufferIterTXNNext`).
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<std::borrow::Cow<'_, Queued>>> {
        if !self.started {
            self.started = true;
            for (r, head) in &mut self.runs {
                *head = r.next()?;
            }
        }
        // spilled runs first on equal LSNs: they hold a transaction's
        // earlier changes
        let mut best: Option<(usize, Lsn)> = None;
        for (i, (_, head)) in self.runs.iter().enumerate() {
            if let Some(q) = head
                && best.is_none_or(|(_, l)| q.lsn < l)
            {
                best = Some((i, q.lsn));
            }
        }
        let mem = self.mem.peek().map(|q| q.lsn);
        match (best, mem) {
            (Some((i, l)), m) if m.is_none_or(|m| l <= m) => {
                let (r, head) = &mut self.runs[i];
                let q = std::mem::replace(head, r.next()?);
                Ok(q.map(std::borrow::Cow::Owned))
            }
            _ => Ok(self.mem.next().map(std::borrow::Cow::Borrowed)),
        }
    }
}

/// One (sub)transaction's spill files in LSN order, with their lengths;
/// removed when dropped (`ReorderBufferRestoreCleanup`).
#[derive(Debug)]
struct SpillFiles {
    smgr: crate::Smgr,
    files: Vec<(String, u64)>,
}

impl Drop for SpillFiles {
    fn drop(&mut self) {
        for (p, _) in &self.files {
            let _ = self.smgr.remove_file(p);
        }
    }
}

fn spill_read_error(got: usize, want: usize) -> errors::PgError {
    errors::error!(
        errors::sqlstate::INTERNAL_ERROR,
        "could not read from reorderbuffer spill file: read %d instead of %u bytes",
        got as i32,
        want as u32
    )
}

/// Reads [`SpillFiles`] back a block at a time
/// (`ReorderBufferRestoreChanges`).
struct SpillReader<'a> {
    f: &'a SpillFiles,
    file: usize,
    off: u64,
    buf: Vec<u8>,
    at: usize,
}

impl<'a> SpillReader<'a> {
    fn new(f: &'a SpillFiles) -> Self {
        SpillReader {
            f,
            file: 0,
            off: 0,
            buf: Vec::new(),
            at: 0,
        }
    }

    /// At least `n` unread bytes of the current file in the buffer;
    /// false if the file doesn't have them.
    fn fill(&mut self, n: usize) -> Result<bool> {
        let (path, len) = &self.f.files[self.file];
        self.buf.drain(..self.at);
        self.at = 0;
        let have = self.buf.len();
        let left = (len - self.off) as usize;
        if have + left < n {
            return Ok(false);
        }
        let want = (n - have).max(64 * 1024).min(left);
        self.buf.resize(have + want, 0);
        let got = (self.f.smgr.read_at(path, self.off, &mut self.buf[have..])).map_err(|e| {
            let (code, m) = crate::smgr::file_error(&e);
            errors::error!(code, "could not read from reorderbuffer spill file: %m", m)
        })?;
        if got != want {
            return Err(spill_read_error(got, want));
        }
        self.off += want as u64;
        Ok(true)
    }

    fn next(&mut self) -> Result<Option<Queued>> {
        while self.file < self.f.files.len() {
            if self.buf.len() - self.at < 4 && !self.fill(4)? {
                (self.file, self.off, self.at) = (self.file + 1, 0, 0);
                self.buf.clear();
                continue;
            }
            let len = u32_at(&self.buf, self.at) as usize;
            if self.buf.len() - self.at < 4 + len && !self.fill(4 + len)? {
                return Err(spill_read_error(self.buf.len() - self.at, 4 + len));
            }
            let rec = &self.buf[self.at + 4..self.at + 4 + len];
            let q = Queued::decode(rec).ok_or_else(|| spill_read_error(len, len))?;
            self.at += 4 + len;
            return Ok(Some(q));
        }
        Ok(None)
    }
}

/// `ReorderBufferSerializeTXN`: `t`'s changes in memory appended to its
/// spill files (by the WAL segment of each change). Returns the bytes
/// of changes moved out of memory.
fn serialize(
    smgr: &crate::Smgr,
    seg: u64,
    slot: &str,
    xid: TransactionId,
    t: &mut Txn,
) -> Result<usize> {
    if t.spilled.is_empty() {
        t.spilled.push(SpillFiles {
            smgr: smgr.clone(),
            files: Vec::new(),
        });
    }
    let files = &mut t.spilled.last_mut().expect("spill files").files;
    let mut buf = Vec::new();
    let flush = |files: &mut Vec<(String, u64)>, buf: &mut Vec<u8>| -> Result<()> {
        if let Some((p, len)) = files.last_mut()
            && !buf.is_empty()
        {
            smgr.write_at(p, *len, buf)?;
            *len += buf.len() as u64;
            buf.clear();
        }
        Ok(())
    };
    for q in std::mem::take(&mut t.changes) {
        let start = q.lsn - q.lsn % seg;
        let path = format!(
            "pg_replslot/{}/xid-{}-lsn-{:X}-{:X}.spill",
            slot,
            xid,
            start >> 32,
            start as u32
        );
        if files.last().is_none_or(|(p, _)| *p != path) {
            flush(files, &mut buf)?;
            files.push((path, 0));
        }
        let at = buf.len();
        buf.u32(0);
        q.encode(&mut buf);
        let n = (buf.len() - at - 4) as u32;
        buf[at..at + 4].copy_from_slice(&n.to_le_bytes());
        if buf.len() >= 64 * 1024 {
            flush(files, &mut buf)?;
        }
    }
    flush(files, &mut buf)?;
    Ok(std::mem::take(&mut t.size))
}

fn put_bytes(b: &mut Vec<u8>, d: &[u8]) {
    b.u32(d.len() as u32);
    b.extend_from_slice(d);
}

fn put_opt(b: &mut Vec<u8>, d: &Option<Vec<u8>>) {
    match d {
        Some(d) => {
            b.u8(1);
            put_bytes(b, d);
        }
        None => {
            b.u8(0);
        }
    }
}

/// A cursor over a spilled change.
struct Get<'a>(&'a [u8], usize);

impl Get<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.0.get(self.1..self.1 + n)?;
        self.1 += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32_at(b, 0))
    }
    fn u64(&mut self) -> Option<u64> {
        self.take(8).map(|b| u64_at(b, 0))
    }
    fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = self.u32()? as usize;
        self.take(n).map(<[u8]>::to_vec)
    }
    fn opt(&mut self) -> Option<Option<Vec<u8>>> {
        match self.u8()? {
            0 => Some(None),
            _ => self.bytes().map(Some),
        }
    }
    fn rel(&mut self) -> Option<RelFileLocator> {
        Some(RelFileLocator {
            spc: self.u32()?,
            db: self.u32()?,
            rel: self.u32()?,
            backend: None,
        })
    }
}

impl Queued {
    /// `ReorderBufferChangeSize`: what it counts against
    /// `logical_decoding_work_mem`.
    fn size(&self) -> usize {
        let len = |t: &Option<Vec<u8>>| t.as_ref().map_or(0, |t| t.len() + 24);
        80 + match &self.change {
            Change::Insert { new, .. } => new.len() + 24,
            Change::Update { old, new, .. } => len(old) + len(new),
            Change::Delete { old, .. } => len(old),
            Change::Truncate { relids, .. } => 4 * relids.len(),
            Change::Message { prefix, content } => prefix.len() + 1 + content.len() + 16,
            Change::CommandId(_) => 0,
        }
    }

    /// `ReorderBufferSerializeChange`.
    fn encode(&self, b: &mut Vec<u8>) {
        b.u64(self.lsn)
            .u32(self.xid)
            .u64(self.seq)
            .u64(self.cat_seq)
            .u32(self.xmin);
        let rel = |b: &mut Vec<u8>, r: &RelFileLocator| {
            b.u32(r.spc).u32(r.db).u32(r.rel);
        };
        match &self.change {
            Change::Insert { rel: r, new } => {
                b.u8(0);
                rel(b, r);
                put_bytes(b, new);
            }
            Change::Update { rel: r, old, new } => {
                b.u8(1);
                rel(b, r);
                put_opt(b, old);
                put_opt(b, new);
            }
            Change::Delete { rel: r, old } => {
                b.u8(2);
                rel(b, r);
                put_opt(b, old);
            }
            Change::Truncate {
                relids,
                cascade,
                restart_seqs,
            } => {
                b.u8(3).u8(*cascade as u8).u8(*restart_seqs as u8);
                b.u32(relids.len() as u32);
                for &o in relids {
                    b.u32(o);
                }
            }
            Change::Message { prefix, content } => {
                b.u8(4);
                put_bytes(b, prefix.as_bytes());
                put_bytes(b, content);
            }
            Change::CommandId(c) => {
                b.u8(5).u32(*c);
            }
        }
    }

    /// `ReorderBufferRestoreChange`.
    fn decode(b: &[u8]) -> Option<Queued> {
        let mut g = Get(b, 0);
        let (lsn, xid) = (g.u64()?, g.u32()?);
        let (seq, cat_seq, xmin) = (g.u64()?, g.u64()?, g.u32()?);
        let change = match g.u8()? {
            0 => Change::Insert {
                rel: g.rel()?,
                new: g.bytes()?,
            },
            1 => Change::Update {
                rel: g.rel()?,
                old: g.opt()?,
                new: g.opt()?,
            },
            2 => Change::Delete {
                rel: g.rel()?,
                old: g.opt()?,
            },
            3 => {
                let (cascade, restart_seqs) = (g.u8()? != 0, g.u8()? != 0);
                let n = g.u32()? as usize;
                let relids = (0..n).map(|_| g.u32()).collect::<Option<_>>()?;
                Change::Truncate {
                    relids,
                    cascade,
                    restart_seqs,
                }
            }
            4 => Change::Message {
                prefix: String::from_utf8(g.bytes()?).ok()?,
                content: g.bytes()?,
            },
            5 => Change::CommandId(g.u32()?),
            _ => return None,
        };
        Some(Queued {
            lsn,
            xid,
            change,
            seq,
            cat_seq,
            xmin,
        })
    }
}

/// Where a [`Decoder`] spills: the cluster (for `pg_xact`), the slot
/// whose folder gets the files, and `logical_decoding_work_mem` in bytes.
#[derive(Debug)]
pub struct Spill {
    pub cluster: Arc<crate::Cluster>,
    pub slot: String,
    pub limit: usize,
}

/// `ReorderBufferCleanupSerializedTXNs`: the spill files in slot `slot`'s
/// folder (left by a decoding that ended, or by a crash).
pub fn remove_spill_files(smgr: &crate::Smgr, slot: &str) {
    let dir = format!("pg_replslot/{slot}");
    for (name, _) in smgr.list_dir(&dir).unwrap_or_default() {
        if name.starts_with("xid") {
            let _ = smgr.remove_file(&format!("{dir}/{name}"));
        }
    }
}

/// The counts `pg_stat_replication_slots` shows (`ReorderBuffer`'s
/// `spillTxns` etc.), since the last [`Decoder::take_stats`].
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Stats {
    pub spill_txns: i64,
    pub spill_count: i64,
    pub spill_bytes: i64,
    pub mem_exceeded_count: i64,
    pub total_txns: i64,
    pub total_bytes: i64,
    pub stream_txns: i64,
    pub stream_count: i64,
    pub stream_bytes: i64,
    /// Slot synchronization skips (`pgstat_report_replslotsync`), and
    /// when the last was.
    pub slotsync_skip_count: i64,
    pub slotsync_last_skip: i64,
}

/// What [`Decoder::process`] found.
#[derive(Debug)]
pub enum Event {
    /// A transaction to hand to the output plugin.
    Commit(Box<Txn>),
    /// The changes so far of an in-progress transaction (and its
    /// subtransactions'), to stream (`ReorderBufferStreamTXN`); its
    /// `streamed` says whether blocks went before.
    Stream(Box<Txn>),
    /// A streamed (sub)transaction `xid` of top-level `top` aborted
    /// (`stream_abort_cb`) at `lsn` (the end of its abort record).
    StreamAbort {
        top: TransactionId,
        xid: TransactionId,
        lsn: Lsn,
        time: i64,
    },
    /// A non-transactional message.
    Message {
        lsn: Lsn,
        xid: TransactionId,
        /// The record's replication origin (0: local).
        origin: u16,
        prefix: String,
        content: Vec<u8>,
    },
    /// The snapshot became consistent at this LSN (decoding can start).
    Consistent(Lsn),
    /// A prepared transaction to hand over at its PREPARE
    /// (`ReorderBufferPrepare`; `streamed`: after streamed blocks).
    Prepare(Box<Txn>),
    /// COMMIT PREPARED of a transaction handed over at its PREPARE
    /// (`commit_*` the commit's). With changes: it wasn't (prepared before
    /// `two_phase_at`), they go first as at PREPARE.
    CommitPrepared(Box<Txn>),
    /// ROLLBACK PREPARED (`commit_*` the rollback's).
    RollbackPrepared(Box<Txn>),
}

/// `filter_prepare_cb`: whether prepared transaction (xid, GID) is
/// decoded at COMMIT PREPARED as an ordinary one.
pub type FilterPrepare<'a> = &'a mut dyn FnMut(TransactionId, &str) -> bool;

const SNAPBUILD_MAGIC: u32 = 0x51A1_E001;
const SNAPBUILD_VERSION: u32 = 6;
const SNAP_MAGIC: u32 = 0x4652_5342; // "FRSB"

/// The snapshot builder (snapbuild.c), its state at a WAL position.
#[derive(Debug, Clone, Default)]
struct Builder {
    /// 0: no `XLOG_RUNNING_XACTS` seen yet; 1 (`BUILDING_SNAPSHOT`):
    /// waiting for `remaining`, then for the next `XLOG_RUNNING_XACTS`;
    /// 3 (`FULL_SNAPSHOT`): waiting for the transactions that record
    /// listed (`remaining` again); 2: consistent.
    state: u8,
    remaining: Vec<TransactionId>,
    /// Transactions below it may have begun before we could see all
    /// their changes: they aren't decoded.
    horizon: TransactionId,
    xmin: TransactionId,
    /// Committed xids at or above `xmin`, with their commit's sequence.
    committed: Vec<(TransactionId, u64)>,
    /// The catalog-changing ones among `committed` (`committed.xip` of a
    /// serialized snapshot; pruned like it), and the next xid seen.
    cat_committed: Vec<TransactionId>,
    xmax: TransactionId,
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
    spill: Option<Spill>,
    /// Bytes of changes in memory (`rb->size`).
    mem: usize,
    pub stats: Stats,
    /// `fast_forward`: only the snapshot builder runs (no changes kept).
    pub fast_forward: bool,
    /// Fast forward: the start of the last record a plugin would have
    /// been called for (`ctx->processing_required`), 0 if none.
    pub pending: Lsn,
    /// Only these relation files' changes are kept (REPACK (CONCURRENTLY):
    /// the table and its TOAST table, `change_useless_for_repack`).
    pub only: Option<Vec<Oid>>,
    /// Subtransactions' top-level transactions (`ReorderBufferAssignChild`).
    top_of: HashMap<TransactionId, TransactionId>,
    /// The plugin streams in-progress transactions (`ctx->streaming`).
    pub streaming: bool,
    /// Nothing is streamed from records before this
    /// (`SnapBuildXactNeedsSkip`: `start_decoding_at`).
    pub stream_from: Lsn,
    /// `debug_logical_replication_streaming = immediate`.
    pub immediate: bool,
    /// Prepared transactions are decoded at PREPARE (`ctx->twophase`),
    /// those prepared from `two_phase_at` on.
    pub twophase: bool,
    pub two_phase_at: Lsn,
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

    /// Spill past `sp.limit` (`ReorderBufferAllocate`: what earlier
    /// decodings of the slot left is removed first).
    pub fn set_spill(&mut self, sp: Spill) {
        remove_spill_files(&sp.cluster.smgr, &sp.slot);
        self.spill = Some(sp);
    }

    /// The counts since the last call (`UpdateDecodingStats`).
    pub fn take_stats(&mut self) -> Stats {
        std::mem::take(&mut self.stats)
    }

    pub fn consistent(&self) -> bool {
        self.builder.state == 2
    }

    /// The transactions the snapshot still waits for to end
    /// (`SnapBuildWaitSnapshot`'s list).
    pub fn waiting_for(&self) -> &[TransactionId] {
        match self.builder.state {
            1 | 3 => &self.builder.remaining,
            _ => &[],
        }
    }

    /// `SnapBuildSerialize`: the consistent builder's state to
    /// `pg_logical/snapshots/<lsn>.snap` unless that exists (needs
    /// [`Decoder::set_spill`]'s cluster; errors are ignored: the file is
    /// only an aid for inspection and restarts).
    // ponytail: the catchange list is every (sub)transaction of a catalog-changing top one
    fn serialize_snapshot(&self, lsn: Lsn) {
        let Some(sp) = &self.spill else { return };
        let smgr = &sp.cluster.smgr;
        let name = format!("{:X}-{:X}.snap", lsn >> 32, lsn as u32);
        let path = format!("pg_logical/snapshots/{name}");
        if smgr.stat_len(&path).is_some() {
            return;
        }
        let b = &self.builder;
        let mut cat: Vec<TransactionId> = Vec::new();
        for (&x, _) in self.txns.iter().filter(|(_, t)| t.catalog_changes) {
            cat.push(x);
            cat.extend(
                self.top_of
                    .iter()
                    .filter(|&(_, &top)| top == x)
                    .map(|(&s, _)| s),
            );
        }
        cat.sort_unstable();
        cat.dedup();
        let mut body = Vec::new();
        body.u32(match b.state {
            0 => 0,
            1 => 1,
            3 => 2,
            _ => 3,
        })
        .u32(b.xmin)
        .u32(b.xmax)
        .u64(self.stream_from)
        .u64(self.two_phase_at)
        .u32(0)
        .u8(0)
        .u8(0)
        .u8(0)
        .u8(0)
        .u64(lsn)
        .u32(0)
        .u32(b.cat_committed.len() as u32)
        .u32(cat.len() as u32);
        for &x in b.cat_committed.iter().chain(&cat) {
            body.u32(x);
        }
        let mut f = Vec::new();
        f.u32(SNAPBUILD_MAGIC)
            .u32(crate::crc32c(&body))
            .u32(SNAPBUILD_VERSION)
            .u32(body.len() as u32);
        f.extend(body);
        let tmp = format!("{path}.tmp");
        let _ = smgr.remove_file(&tmp);
        if smgr.write_at(&tmp, 0, &f).is_ok() {
            let _ = smgr.rename_file(&tmp, &path);
        }
    }

    /// The builder's state now (for a [`RestartPoint`] at the next record).
    pub fn state(&self) -> Vec<u8> {
        self.builder.serialize()
    }

    /// `SnapBuildInitialSnapshot`: an MVCC snapshot that sees exactly the
    /// transactions that committed before the consistent point (later ones
    /// are decoded): `(xmin, xmax, xip)`.
    pub fn initial_snapshot(&self) -> (TransactionId, TransactionId, Vec<TransactionId>) {
        let b = &self.builder;
        let mut xmax = b.xmin;
        for &(x, _) in &b.committed {
            if !precedes(x, xmax) {
                xmax = x.wrapping_add(1).max(3);
            }
        }
        let committed: HashSet<TransactionId> = b.committed.iter().map(|c| c.0).collect();
        let mut xip = Vec::new();
        let mut x = b.xmin;
        while precedes(x, xmax) {
            if !committed.contains(&x) {
                xip.push(x);
            }
            x = x.wrapping_add(1).max(3);
        }
        (b.xmin, xmax, xip)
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

    /// `SnapBuildInitialSnapshot`: once consistent, what committed before
    /// the record just processed (REPACK (CONCURRENTLY) copies the table
    /// as of then; later commits are decoded).
    pub fn initial_historic_snapshot(&self) -> HistoricSnapshot {
        let b = &self.builder;
        HistoricSnapshot {
            xmin: b.xmin,
            committed: b.committed.iter().map(|&(x, _)| x).collect(),
            own: HashSet::new(),
            curcid: 0,
            tuplecids: Arc::default(),
        }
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

    /// The top-level transaction of `xid` (itself if it is one).
    fn top(&self, xid: TransactionId) -> TransactionId {
        self.top_of.get(&xid).copied().unwrap_or(xid)
    }

    /// Top-level `top` and its known subtransactions with an entry.
    fn family(&self, top: TransactionId) -> Vec<TransactionId> {
        let mut f: Vec<TransactionId> = (self.top_of.iter())
            .filter(|&(s, &t)| t == top && self.txns.contains_key(s))
            .map(|(&s, _)| s)
            .collect();
        f.sort_unstable();
        f.insert(0, top);
        f
    }

    /// `ReorderBufferQueueChange` (+ `ReorderBufferProcessPartialChange`
    /// and `ReorderBufferCheckMemoryLimit`). `toast`: 1 for a TOAST
    /// chunk, 2 for a row that isn't the last of a multi-insert (neither
    /// ends a run of chunks: `clear_toast_afterwards`).
    fn queue(
        &mut self,
        xid: TransactionId,
        lsn: Lsn,
        change: Change,
        toast: u8,
        ev: &mut Vec<Event>,
    ) -> Result<()> {
        if !self.wanted(xid) || self.fast_forward {
            return Ok(());
        }
        let b = &self.builder;
        let streamable = !matches!(change, Change::CommandId(_));
        let row = matches!(change, Change::Insert { .. } | Change::Update { .. });
        let q = Queued {
            lsn,
            xid,
            change,
            seq: b.seq,
            cat_seq: b.cat_seq,
            xmin: if b.state == 2 { b.xmin } else { b.horizon },
        };
        let t = self.txn(xid, lsn);
        if t.aborted {
            return Ok(());
        }
        self.mem += t.push(q);
        let top = self.top(xid);
        let can_stream = self.streaming;
        let tt = self.txn(top, lsn);
        tt.streamable |= streamable;
        if can_stream {
            if toast == 1 {
                tt.partial = true;
            } else if row && toast == 0 {
                tt.partial = false;
            }
            // a transaction held back by a partial change streams once the
            // change is whole
            let (partial, streamable) = (tt.partial, tt.streamable);
            if self.can_start_streaming(lsn)
                && !partial
                && streamable
                && self.txns.get(&xid).is_some_and(|t| !t.spilled.is_empty())
            {
                self.stream(top, ev);
            }
        }
        self.check_memory(lsn, ev)
    }

    /// `ReorderBufferCanStartStreaming` for the record at `lsn`.
    fn can_start_streaming(&self, lsn: Lsn) -> bool {
        self.streaming && self.consistent() && lsn >= self.stream_from
    }

    /// `rb->size` again after transactions went away.
    fn recount(&mut self) {
        self.mem = self.txns.values().map(|t| t.size).sum();
    }

    /// `ReorderBufferLargestStreamableTopTXN` (ties: the oldest).
    fn largest_streamable_top(&self) -> Option<TransactionId> {
        let mut best: Option<(usize, Lsn, TransactionId)> = None;
        for (&x, t) in &self.txns {
            if self.top_of.contains_key(&x)
                || t.partial
                || !t.streamable
                || t.aborted
                || t.prepare_lsn != 0
            {
                continue;
            }
            let total: usize = self.family(x).iter().map(|f| self.txns[f].total_size).sum();
            if total > 0
                && best.is_none_or(|(b, l, _)| total > b || (total == b && t.first_lsn < l))
            {
                best = Some((total, t.first_lsn, x));
            }
        }
        best.map(|b| b.2)
    }

    /// `ReorderBufferCheckAndTruncateAbortedTXN`: whether `xid` aborted
    /// (its changes, and a top-level one's subtransactions', dropped).
    fn check_aborted(&mut self, xid: TransactionId) -> bool {
        if self.immediate {
            return false;
        }
        let Some(sp) = &self.spill else { return false };
        let c = &sp.cluster;
        if c.clog.status(&c.smgr, xid).ok() != Some(crate::clog::XidStatus::Aborted) {
            return false;
        }
        let fam = match self.top_of.contains_key(&xid) {
            true => vec![xid],
            false => self.family(xid),
        };
        for f in fam {
            let t = self.txns.get_mut(&f).expect("txn");
            self.mem -= t.size;
            t.changes = Vec::new();
            t.spilled.clear();
            (t.size, t.total_size) = (0, 0);
        }
        self.txns.get_mut(&xid).expect("txn").aborted = true;
        true
    }

    /// Whether `xid` is known aborted (`TransactionIdDidAbort`, for
    /// `SetupCheckXidLive` while streaming).
    pub fn did_abort(&self, xid: TransactionId) -> bool {
        self.spill.as_ref().is_some_and(|sp| {
            let c = &sp.cluster;
            c.clog.status(&c.smgr, xid).ok() == Some(crate::clog::XidStatus::Aborted)
        })
    }

    /// A concurrent abort found while streaming (`ReorderBufferResetTXN`):
    /// `xid`'s later changes aren't kept.
    pub fn mark_aborted(&mut self, xid: TransactionId) {
        if let Some(t) = self.txns.get_mut(&xid) {
            self.mem -= t.size;
            t.changes = Vec::new();
            t.spilled.clear();
            (t.size, t.total_size, t.aborted) = (0, 0, true);
        }
    }

    /// `ReorderBufferStreamTXN`: top-level `top`'s changes so far (its
    /// subtransactions' merged in) leave as an [`Event::Stream`].
    fn stream(&mut self, top: TransactionId, ev: &mut Vec<Event>) {
        let fam = self.family(top);
        let mut out = Txn {
            xid: top,
            subxids: fam[1..].to_vec(),
            ..Default::default()
        };
        for &f in &fam {
            let t = self.txns.get_mut(&f).expect("txn");
            let had = !t.changes.is_empty() || !t.spilled.is_empty();
            if f == top {
                out.streamed = t.streamed;
                out.tuplecids = t.tuplecids.clone();
                out.first_lsn = t.first_lsn;
            }
            out.catalog_changes |= t.catalog_changes;
            out.changes.append(&mut t.changes);
            out.spilled.append(&mut t.spilled);
            out.size += t.size;
            out.total_size += t.total_size;
            (t.size, t.total_size) = (0, 0);
            // ReorderBufferMaybeMarkTXNStreamed
            t.streamed |= f == top || had;
        }
        out.changes.sort_by_key(|q| q.lsn);
        self.mem -= out.size;
        let st = &mut self.stats;
        st.stream_count += 1;
        st.stream_bytes += out.total_size as i64;
        st.stream_txns += !out.streamed as i64;
        st.total_txns += !out.streamed as i64;
        st.total_bytes += out.total_size as i64;
        ev.push(Event::Stream(Box::new(out)));
    }

    /// `ReorderBufferCheckMemoryLimit`: while over the limit, the largest
    /// top-level transaction is streamed if it can be, else the largest
    /// (sub)transaction's changes go to disk (or away, if it aborted).
    fn check_memory(&mut self, lsn: Lsn, ev: &mut Vec<Event>) -> Result<()> {
        let Some(sp) = &self.spill else { return Ok(()) };
        let limit = sp.limit;
        if self.mem >= limit {
            self.stats.mem_exceeded_count += 1;
        } else if !self.immediate {
            return Ok(());
        }
        while self.mem >= limit || (self.immediate && self.mem > 0) {
            if self.can_start_streaming(lsn)
                && let Some(top) = self.largest_streamable_top()
            {
                if !self.check_aborted(top) {
                    self.stream(top, ev);
                }
                continue;
            }
            // ReorderBufferLargestTXN
            let Some((&xid, _)) = (self.txns.iter())
                .filter(|(_, t)| t.size > 0)
                .max_by_key(|(_, t)| t.size)
            else {
                break;
            };
            if self.check_aborted(xid) {
                continue;
            }
            let sp = self.spill.as_ref().expect("spill");
            let c = &sp.cluster;
            let t = self.txns.get_mut(&xid).expect("txn");
            self.mem -= t.size;
            let first = t.spilled.is_empty();
            let seg = (u32_at(&c.control.raw, 240) as u64).max(1);
            let n = serialize(&c.smgr, seg, &sp.slot, xid, t)?;
            self.stats.spill_count += 1;
            self.stats.spill_bytes += n as i64;
            self.stats.spill_txns += first as i64;
        }
        Ok(())
    }

    /// `LogicalDecodingProcessRecord`.
    pub fn process(&mut self, r: &Rec) -> Result<Vec<Event>> {
        self.process_with(r, &mut |_, _| false)
    }

    /// [`Decoder::process`] with the plugin's `filter_prepare`.
    pub fn process_with(&mut self, r: &Rec, filter: FilterPrepare) -> Result<Vec<Event>> {
        let mut ev = Vec::new();
        if self.wanted(r.xid) {
            self.txn(r.xid, r.lsn);
        }
        let op = r.op();
        match r.rmid {
            xlog::RM_XACT_ID => self.xact(r, filter, &mut ev),
            xlog::RM_STANDBY_ID if op == 0x10 => self.running_xacts(r, &mut ev),
            xlog::RM_HEAP_ID if !self.fast_forward => self.heap(r, &mut ev)?,
            xlog::RM_HEAP2_ID if !self.fast_forward => self.heap2(r, &mut ev)?,
            RM_LOGICALMSG_ID if op == 0 => self.message(r, &mut ev)?,
            // xlog_decode: no slot's decoding can start before the record
            // that turned decoding on, nor run past one turning it off
            xlog::RM_XLOG_ID if op == xlog::XLOG_LOGICAL_DECODING_STATUS_CHANGE => {
                return Err(errors::error!(
                    errors::sqlstate::INTERNAL_ERROR,
                    "unexpected logical decoding status change %d",
                    r.main.first().copied().unwrap_or(0) as i32
                ));
            }
            _ => {}
        }
        Ok(ev)
    }

    fn xact(&mut self, r: &Rec, filter: FilterPrepare, ev: &mut Vec<Event>) {
        if r.op() & 0x70 == 0x50 && r.main.len() >= 8 {
            // XLOG_XACT_ASSIGNMENT: xtop, nsubxacts, xsub[]
            let (top, n) = (u32_at(&r.main, 0), u32_at(&r.main, 4) as usize);
            if self.wanted(top) {
                self.txn(top, r.lsn);
                for i in 0..n {
                    if let Some(b) = r.main.get(8 + 4 * i..12 + 4 * i) {
                        self.top_of.insert(u32_at(b, 0), top);
                    }
                }
            }
            return;
        }
        if r.op() & 0x70 == 0x10 {
            return self.prepare(r, filter, ev);
        }
        let Some(e) = crate::xlogrecovery::xact_end(r) else {
            return;
        };
        let top = e.xids[0];
        let b = &mut self.builder;
        if b.state == 1 || b.state == 3 {
            b.remaining.retain(|x| !e.xids.contains(x));
        }
        // DecodeTXNNeedSkip (the origin is the caller's to filter)
        let other_db = e.db.is_some_and(|d| d != self.db);
        let decoded = self.consistent() && !precedes(top, self.builder.horizon) && !other_db;
        // FilterPrepare: COMMIT/ROLLBACK PREPARED of what went to the
        // plugin as prepared
        let two_phase = e.prepared && self.twophase && {
            let gid = (e.gid.clone())
                .or_else(|| self.txns.get(&top).map(|t| t.gid.clone()))
                .unwrap_or_default();
            !filter(top, &gid)
        };
        // DecodeTXNNeedSkip: in fast forward, note what wasn't skipped
        if self.fast_forward && decoded && r.lsn >= self.stream_from {
            self.pending = r.lsn;
        }
        if !e.commit {
            if two_phase && decoded && r.lsn >= self.stream_from {
                // ReorderBufferFinishPrepared (rollback)
                let mut txn = self.take_family(top, &e.xids[1..]);
                if txn.based {
                    txn.clear_changes();
                    (txn.commit_lsn, txn.end_lsn, txn.commit_time) = (r.lsn, r.end, e.ts);
                    (txn.origin_id, txn.origin_lsn) = (e.origin.0, e.origin.1);
                    ev.push(Event::RollbackPrepared(Box::new(txn)));
                }
            } else {
                // ReorderBufferAbort, subtransactions first: the plugin
                // hears of the streamed ones
                for &x in e.xids[1..].iter().chain([&top]) {
                    if let Some(t) = self.txns.remove(&x) {
                        self.mem -= t.size;
                        if t.streamed {
                            ev.push(Event::StreamAbort {
                                top: self.top(x),
                                xid: x,
                                lsn: r.end,
                                time: e.ts,
                            });
                        }
                    }
                    self.top_of.remove(&x);
                }
            }
            if self.builder.state == 3 && self.builder.remaining.is_empty() {
                self.become_consistent(r.end, ev);
            }
            return;
        }
        let mut txn = self.take_family(top, &e.xids[1..]);
        let b = &mut self.builder;
        if b.state != 0 {
            b.seq += 1;
            for &x in &e.xids {
                if !precedes(x, b.xmin) {
                    b.committed.push((x, b.seq));
                    if txn.catalog_changes {
                        b.cat_committed.push(x);
                    }
                }
            }
            if txn.catalog_changes || txn.first_lsn == 0 || precedes(top, b.horizon) {
                b.cat_seq += 1;
            }
        }
        if self.builder.state == 3 && self.builder.remaining.is_empty() {
            self.become_consistent(r.end, ev);
        }
        if !decoded {
            return;
        }
        txn.xid = top;
        txn.subxids = e.xids[1..].to_vec();
        txn.commit_lsn = r.lsn;
        txn.end_lsn = r.end;
        txn.commit_time = e.ts;
        (txn.origin_id, txn.origin_lsn) = (e.origin.0, e.origin.1);
        if txn.first_lsn == 0 {
            txn.first_lsn = r.lsn;
        }
        txn.changes.sort_by_key(|q| q.lsn);
        if two_phase {
            // ReorderBufferFinishPrepared: what was prepared before
            // two_phase_at goes now, as at PREPARE
            if r.lsn < self.stream_from || !txn.based {
                return;
            }
            if txn.prepare_lsn == 0 || txn.prepare_lsn >= self.two_phase_at {
                txn.clear_changes();
            }
            ev.push(Event::CommitPrepared(Box::new(txn)));
            return;
        }
        if txn.streamed {
            // ReorderBufferStreamCommit: the last block's counts
            let st = &mut self.stats;
            st.stream_count += 1;
            st.stream_bytes += txn.total_size as i64;
            st.total_bytes += txn.total_size as i64;
        }
        ev.push(Event::Commit(Box::new(txn)));
    }

    /// Top-level `top` with subtransactions `subs` merged in, out of the
    /// buffer (`ReorderBufferCommitChild`).
    fn take_family(&mut self, top: TransactionId, subs: &[TransactionId]) -> Txn {
        let mut txn = self.txns.remove(&top).unwrap_or_default();
        for s in subs {
            self.top_of.remove(s);
            if let Some(t) = self.txns.remove(s) {
                txn.absorb(t);
            }
        }
        self.mem -= txn.size;
        txn
    }

    /// `DecodePrepare`: with two-phase decoding, prepared `xid` goes to
    /// the plugin now ([`Event::Prepare`]) and a stub stays till it is
    /// finished; one not decoded now (`ReorderBufferSkipPrepare`) keeps
    /// its changes for COMMIT PREPARED.
    fn prepare(&mut self, r: &Rec, filter: FilterPrepare, ev: &mut Vec<Event>) {
        let Some(s) = crate::twophase::State::parse(&r.main) else {
            return;
        };
        let xid = s.xid;
        if !self.twophase || !self.txns.contains_key(&xid) || filter(xid, &s.gid) {
            return;
        }
        let mut txn = self.take_family(xid, &s.subxids);
        txn.xid = xid;
        txn.subxids = s.subxids;
        txn.gid = s.gid;
        (txn.prepare_lsn, txn.prepare_end, txn.prepare_time) = (r.lsn, r.end, s.prepared_at);
        (txn.commit_lsn, txn.end_lsn, txn.commit_time) = (r.lsn, r.end, s.prepared_at);
        txn.origin_id = r.origin;
        if txn.first_lsn == 0 {
            txn.first_lsn = r.lsn;
        }
        let skip = !self.consistent()
            || precedes(xid, self.builder.horizon)
            || s.db != self.db
            || r.lsn < self.stream_from;
        if skip || !txn.based {
            self.mem += txn.size;
            self.txns.insert(xid, txn);
            return;
        }
        let stub = Txn {
            xid,
            subxids: txn.subxids.clone(),
            first_lsn: txn.first_lsn,
            catalog_changes: txn.catalog_changes,
            based: true,
            streamed: txn.streamed,
            gid: txn.gid.clone(),
            prepare_lsn: r.lsn,
            prepare_end: r.end,
            prepare_time: s.prepared_at,
            ..Default::default()
        };
        txn.changes.sort_by_key(|q| q.lsn);
        if txn.streamed {
            let st = &mut self.stats;
            st.stream_count += 1;
            st.stream_bytes += txn.total_size as i64;
            st.total_bytes += txn.total_size as i64;
        }
        ev.push(Event::Prepare(Box::new(txn)));
        self.txns.insert(xid, stub);
    }

    fn become_consistent(&mut self, lsn: Lsn, ev: &mut Vec<Event>) {
        let b = &mut self.builder;
        b.state = 2;
        if precedes(b.xmin, b.horizon) {
            b.xmin = b.horizon;
        }
        let h = b.horizon;
        b.committed.retain(|&(x, _)| !precedes(x, h));
        b.cat_committed.retain(|&x| !precedes(x, h));
        self.txns.retain(|&x, _| !precedes(x, h));
        self.top_of.retain(|&x, _| !precedes(x, h));
        self.recount();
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
            1 | 3 => {
                b.remaining.retain(|&x| !precedes(x, oldest));
                if b.remaining.is_empty() && b.state == 1 {
                    // BUILDING_SNAPSHOT -> FULL_SNAPSHOT: the transactions
                    // running now began while it was being built
                    b.state = 3;
                    b.remaining = xids;
                }
                if self.builder.remaining.is_empty() {
                    self.become_consistent(r.end, ev);
                }
            }
            _ => {
                // ReorderBufferAbortOld: what didn't end before the
                // oldest running xid crashed
                self.txns.retain(|&x, _| !precedes(x, oldest));
                self.top_of.retain(|&x, _| !precedes(x, oldest));
                self.recount();
                let mut keep = oldest;
                for t in self.txns.values() {
                    if t.first_xmin != 0 && precedes(t.first_xmin, keep) {
                        keep = t.first_xmin;
                    }
                }
                let b = &mut self.builder;
                if precedes(b.xmin, oldest) {
                    b.xmin = oldest;
                }
                b.committed.retain(|&(x, _)| !precedes(x, keep));
                b.cat_committed.retain(|&x| !precedes(x, keep));
                b.xmax = next;
                self.serialize_snapshot(r.lsn);
            }
        }
    }

    fn mine(&self, rel: &RelFileLocator) -> bool {
        rel.db == self.db
            && rel.rel >= crate::xact::FIRST_NORMAL_OBJECT_ID
            && self.only.as_ref().is_none_or(|o| o.contains(&rel.rel))
    }

    fn heap(&mut self, r: &Rec, ev: &mut Vec<Event>) -> Result<()> {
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
                self.queue(r.xid, r.lsn, change, 0, ev)?;
            }
            return Ok(());
        };
        let rel = b0.rel;
        if !self.mine(&rel) || !self.wanted(r.xid) {
            return Ok(());
        }
        match r.op() & 0x70 {
            XLOG_HEAP_INSERT if m.len() >= 3 => {
                if m[2] & (1 << 3) == 0 {
                    return Ok(()); // no XLH_INSERT_CONTAINS_NEW_TUPLE
                }
                let Some(new) = tuple(&b0.data) else {
                    return Ok(());
                };
                let q = Change::Insert { rel, new };
                if m[2] & (1 << 2) != 0 {
                    // XLH_INSERT_IS_SPECULATIVE: held until confirmed
                    let (seq, cat_seq) = (self.builder.seq, self.builder.cat_seq);
                    let xmin = self.builder.xmin;
                    self.txn(r.xid, r.lsn).spec = Some(Queued {
                        lsn: r.lsn,
                        xid: r.xid,
                        change: q,
                        seq,
                        cat_seq,
                        xmin,
                    });
                } else {
                    // XLH_INSERT_ON_TOAST_RELATION
                    let toast = if m[2] & (1 << 4) != 0 { 1 } else { 0 };
                    self.queue(r.xid, r.lsn, q, toast, ev)?;
                }
            }
            XLOG_HEAP_CONFIRM => {
                if let Some(t) = self.txns.get_mut(&r.xid)
                    && let Some(q) = t.spec.take()
                    && !t.aborted
                {
                    self.mem += t.push(q);
                    self.check_memory(r.lsn, ev)?;
                }
            }
            XLOG_HEAP_DELETE if m.len() >= 8 => {
                let flags = m[7];
                if flags & (1 << 3) != 0 {
                    // XLH_DELETE_IS_SUPER: the speculative insert is undone
                    if let Some(t) = self.txns.get_mut(&r.xid) {
                        t.spec = None;
                    }
                    return Ok(());
                }
                if flags & (1 << 5) != 0 {
                    return Ok(()); // XLH_DELETE_NO_LOGICAL
                }
                let old = (flags & 0b110 != 0).then(|| tuple(&m[8..])).flatten();
                self.queue(r.xid, r.lsn, Change::Delete { rel, old }, 0, ev)?;
            }
            XLOG_HEAP_UPDATE | XLOG_HEAP_HOT_UPDATE if m.len() >= 14 => {
                let flags = m[7];
                if flags & (1 << 4) == 0 {
                    return Ok(()); // no XLH_UPDATE_CONTAINS_NEW_TUPLE
                }
                // the block data: prefix/suffix lengths don't occur (never
                // compressed when logically logged)
                let new = tuple(&b0.data);
                let old = (flags & 0b1100 != 0).then(|| tuple(&m[14..])).flatten();
                self.queue(r.xid, r.lsn, Change::Update { rel, old, new }, 0, ev)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn heap2(&mut self, r: &Rec, ev: &mut Vec<Event>) -> Result<()> {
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
                    return Ok(());
                }
                if top != r.xid {
                    self.top_of.insert(r.xid, top);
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
                    (INVALID_CID, INVALID_CID) => return Ok(()),
                    (INVALID_CID, c) | (c, INVALID_CID) => c,
                    (a, b) => a.max(b),
                };
                self.queue(r.xid, r.lsn, Change::CommandId(cid + 1), 0, ev)?;
            }
            XLOG_HEAP2_MULTI_INSERT if m.len() >= 4 => {
                let Some(b0) = r.block(0) else {
                    return Ok(());
                };
                let rel = b0.rel;
                if m[0] & (1 << 3) == 0 || !self.mine(&rel) || !self.wanted(r.xid) {
                    return Ok(());
                }
                let n = u16_at(m, 2) as usize;
                let d = &b0.data;
                let mut at = 0usize;
                for i in 0..n {
                    at = at.next_multiple_of(2);
                    let Some(len) = d.get(at..at + 2).map(|b| u16_at(b, 0) as usize) else {
                        return Ok(());
                    };
                    let Some(t) = d.get(at + 2..at + 7 + len).and_then(tuple) else {
                        return Ok(());
                    };
                    at += 7 + len;
                    // clear_toast_afterwards: the call's last row
                    // (XLH_INSERT_LAST_IN_MULTI)
                    let toast = if i + 1 == n && m[0] & (1 << 1) != 0 {
                        0
                    } else {
                        2
                    };
                    self.queue(r.xid, r.lsn, Change::Insert { rel, new: t }, toast, ev)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// `logicalmsg_decode`.
    fn message(&mut self, r: &Rec, ev: &mut Vec<Event>) -> Result<()> {
        let m = &r.main;
        if m.len() < 24 || u32_at(m, 0) != self.db || !self.consistent() {
            return Ok(());
        }
        let transactional = m[4] != 0;
        let (plen, mlen) = (u64_at(m, 8) as usize, u64_at(m, 16) as usize);
        let Some(p) = m.get(24..24 + plen) else {
            return Ok(());
        };
        let Some(content) = m.get(24 + plen..24 + plen + mlen) else {
            return Ok(());
        };
        let prefix = String::from_utf8_lossy(p.strip_suffix(&[0]).unwrap_or(p)).into_owned();
        let content = content.to_vec();
        // the message's position is its record's end (decode.c buf->endptr)
        if transactional {
            self.queue(r.xid, r.end, Change::Message { prefix, content }, 0, ev)?;
        } else if self.fast_forward {
            // logicalmsg_decode: processing_required
            if r.lsn >= self.stream_from {
                self.pending = r.lsn;
            }
        } else {
            ev.push(Event::Message {
                lsn: r.end,
                xid: r.xid,
                origin: r.origin,
                prefix,
                content,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spilled_changes_come_back_in_order() {
        let dir = std::env::temp_dir().join(format!("spill-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("pg_replslot/s")).unwrap();
        let smgr = crate::Smgr::new(&dir);
        let rel = RelFileLocator {
            spc: 1663,
            db: 5,
            rel: 16384,
            backend: None,
        };
        let q = |lsn: Lsn, i: u8| Queued {
            lsn,
            xid: 10,
            change: match i % 3 {
                0 => Change::Insert {
                    rel,
                    new: vec![i; 100 + i as usize],
                },
                1 => Change::Update {
                    rel,
                    old: None,
                    new: Some(vec![i; 3]),
                },
                _ => Change::Message {
                    prefix: "p".into(),
                    content: vec![i],
                },
            },
            seq: i as u64,
            cat_seq: 0,
            xmin: 3,
        };
        let (mut top, mut sub) = (Txn::default(), Txn::default());
        // a 64-byte "segment": the runs span several files
        for i in 0..200u8 {
            let t = if i % 2 == 0 { &mut top } else { &mut sub };
            t.push(q(i as Lsn * 40, i));
            if i % 50 == 49 {
                serialize(&smgr, 64, "s", 10, &mut top).unwrap();
                serialize(&smgr, 64, "s", 11, &mut sub).unwrap();
            }
        }
        sub.push(q(200 * 40, 200));
        assert_eq!(top.size, 0);
        top.spilled.append(&mut sub.spilled);
        top.changes.append(&mut sub.changes);
        let mut it = top.changes();
        let mut n = 0;
        while let Some(c) = it.next().unwrap() {
            assert_eq!(c.lsn, n as Lsn * 40);
            assert_eq!(c.seq, n);
            n += 1;
        }
        assert_eq!(n, 201);
        drop(it);
        drop(top);
        let left = std::fs::read_dir(dir.join("pg_replslot/s"))
            .unwrap()
            .count();
        assert_eq!(left, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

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

/// A serialized snapshot (`SnapBuildOnDisk`) as [`read_snapshot`] returns it.
#[derive(Debug, Default)]
pub struct SnapFile {
    pub magic: u32,
    pub checksum: u32,
    pub version: u32,
    /// `SnapBuildState` (0 start .. 3 consistent).
    pub state: u32,
    pub xmin: TransactionId,
    pub xmax: TransactionId,
    pub start_decoding_at: Lsn,
    pub two_phase_at: Lsn,
    pub initial_xmin_horizon: TransactionId,
    pub building_full_snapshot: bool,
    pub in_slot_creation: bool,
    pub last_serialized_snapshot: Lsn,
    pub next_phase_at: TransactionId,
    pub committed: Vec<TransactionId>,
    pub catchange: Vec<TransactionId>,
}

/// `SnapBuildRestoreSnapshot` (`missing_ok` false): the snapshot file of
/// `lsn`, validated.
pub fn read_snapshot(smgr: &crate::Smgr, lsn: Lsn) -> Result<SnapFile> {
    use errors::{error, sqlstate};
    let path = format!("pg_logical/snapshots/{:X}-{:X}.snap", lsn >> 32, lsn as u32);
    let b = smgr.read_file_all(&path).map_err(|e| {
        let (code, m) = crate::smgr::file_error(&e);
        error!(code, "could not open file \"%s\": %m", path.as_str(), m)
    })?;
    let short = |got: usize, want: usize| {
        error!(
            sqlstate::DATA_CORRUPTED,
            "could not read file \"%s\": read %d of %zu",
            path.as_str(),
            got as i32,
            want
        )
    };
    if b.len() < 16 {
        return Err(short(b.len(), 16));
    }
    let mut f = SnapFile {
        magic: u32_at(&b, 0),
        checksum: u32_at(&b, 4),
        version: u32_at(&b, 8),
        ..Default::default()
    };
    if f.magic != SNAPBUILD_MAGIC {
        return Err(error!(
            sqlstate::DATA_CORRUPTED,
            "snapbuild state file \"%s\" has wrong magic number: %u instead of %u",
            path.as_str(),
            f.magic,
            SNAPBUILD_MAGIC
        ));
    }
    if f.version != SNAPBUILD_VERSION {
        return Err(error!(
            sqlstate::DATA_CORRUPTED,
            "snapbuild state file \"%s\" has unsupported version: %u instead of %u",
            path.as_str(),
            f.version,
            SNAPBUILD_VERSION
        ));
    }
    let body = &b[16..];
    const FIXED: usize = 56;
    if body.len() < FIXED {
        return Err(short(body.len(), FIXED));
    }
    let (nc, nx) = (u32_at(body, 48) as usize, u32_at(body, 52) as usize);
    let want = FIXED + 4 * (nc + nx);
    if body.len() < want {
        return Err(short(body.len(), want));
    }
    let sum = crate::crc32c(&body[..want]);
    if sum != f.checksum {
        return Err(error!(
            sqlstate::DATA_CORRUPTED,
            "checksum mismatch for snapbuild state file \"%s\": is %u, should be %u",
            path.as_str(),
            sum,
            f.checksum
        ));
    }
    f.state = u32_at(body, 0);
    f.xmin = u32_at(body, 4);
    f.xmax = u32_at(body, 8);
    f.start_decoding_at = u64_at(body, 12);
    f.two_phase_at = u64_at(body, 20);
    f.initial_xmin_horizon = u32_at(body, 28);
    f.building_full_snapshot = body[32] != 0;
    f.in_slot_creation = body[33] != 0;
    f.last_serialized_snapshot = u64_at(body, 36);
    f.next_phase_at = u32_at(body, 44);
    let xs: Vec<u32> = (0..nc + nx).map(|i| u32_at(body, FIXED + 4 * i)).collect();
    f.committed = xs[..nc].to_vec();
    f.catchange = xs[nc..].to_vec();
    Ok(f)
}

/// `CheckPointSnapBuild`: remove the snapshot files (and leftover temporary
/// ones) older than `cutoff`, the oldest logical `restart_lsn` but not past
/// the redo pointer; with no `cutoff` (0), all of them. Errors are ignored.
pub fn check_point_snap_build(smgr: &crate::Smgr, cutoff: Lsn) {
    const DIR: &str = "pg_logical/snapshots";
    for (name, regular) in smgr.list_dir(DIR).unwrap_or_default() {
        if !regular {
            continue;
        }
        let Some((hi, rest)) = name.split_once('-') else {
            continue;
        };
        let lo = rest.split('.').next().unwrap_or("");
        let (Ok(hi), Ok(lo)) = (u32::from_str_radix(hi, 16), u32::from_str_radix(lo, 16)) else {
            continue;
        };
        if (u64::from(hi) << 32 | u64::from(lo)) < cutoff || cutoff == 0 {
            let _ = smgr.remove_file(&format!("{DIR}/{name}"));
        }
    }
}
