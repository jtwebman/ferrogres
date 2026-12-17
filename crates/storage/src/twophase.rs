//! Two-phase commit (src/backend/access/transam/twophase.c). PREPARE
//! TRANSACTION writes the transaction's state (`TwoPhaseFileHeader`, its
//! subxids, the files to drop at commit and at abort, its locks) as an
//! `XLOG_XACT_PREPARE` record, and hands its xid and locks to a dummy lock
//! owner: the xid stays running (a dummy `PGPROC`) until COMMIT PREPARED
//! or ROLLBACK PREPARED, from any session. A checkpoint copies the state
//! of each transaction prepared before its redo point to
//! `pg_twophase/<epoch><xid>` (`CheckPointTwoPhase`), and startup restores
//! every file found there (`restoreTwoPhaseData` +
//! `RecoverPreparedTransactions`): crash recovery writes the files of what
//! it replayed as prepared first. Files and records are stock's, so either
//! server finishes what the other prepared.
//!
//! ponytail: no pgstat 2PC records (stock reads files without them);
//! tuple locks and speculative tokens are not
//! carried over (stock drops tuple locks once the row is locked).

use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};

use crate::lmgr::{OBJECT, RelTag};
use crate::xlog::{Lsn, Put};
use crate::{Cluster, Oid, RelFileLocator, Smgr, TransactionId, u16_at, u32_at, u64_at};
use errors::{PgError, Result, error, report, sqlstate};

/// `TWOPHASE_MAGIC`.
const MAGIC: u32 = 0x57F9_4534;
const DIR: &str = "pg_twophase";
/// `GIDSIZE`.
const GIDSIZE: usize = 200;
/// `MAXALIGN(sizeof(TwoPhaseFileHeader))`.
const HDR: usize = 72;
const RM_END: u8 = 0;
const RM_LOCK: u8 = 1;
const RM_PGSTAT: u8 = 2;
const RM_MULTIXACT: u8 = 3;
const RM_PREDICATELOCK: u8 = 4;
// lock.h LockTagType values and lock methods.
const TAG_RELATION: u8 = 0;
const TAG_TRANSACTION: u8 = 5;
const TAG_OBJECT: u8 = 8;
const TAG_ADVISORY: u8 = 10;
const EXCLUSIVE_LOCK: i32 = 7;

fn maxalign(n: usize) -> usize {
    n.next_multiple_of(8)
}

/// `TwoPhasePgStatRecord`: a prepared transaction's pending counts of
/// one table (pgstat_relation.c `AtPrepare_PgStat_Relations`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TabStat2pc {
    pub ins: i64,
    pub upd: i64,
    pub del: i64,
    pub ins_pre: i64,
    pub upd_pre: i64,
    pub del_pre: i64,
    pub id: Oid,
    pub shared: bool,
    pub truncdropped: bool,
}

/// `xl_xact_stats_item`: the stats entry (kind, database, object) to drop.
pub type StatsItem = (i32, Oid, u64);

/// What COMMIT/ROLLBACK PREPARED leaves for the finishing session's
/// pgstat (`pgstat_twophase_postcommit`/`_postabort`,
/// `pgstat_execute_transactional_drops`).
#[derive(Debug, Default)]
pub struct Finished {
    /// It changed catalogs (others must reread theirs after a commit).
    pub catalog_changes: bool,
    pub tabstats: Vec<TabStat2pc>,
    pub drops: Vec<StatsItem>,
}

/// [`crate::Transaction::prepare`]'s inputs: the `gid`, the preparing
/// user (`owner`) and database; whether it changed catalogs; `rel_oid`,
/// the relation (OID) of a relfilenode of `db`, as stock's records name
/// them; the session's pending table counts and stats drops.
pub struct PrepareArgs<'a> {
    pub gid: &'a str,
    pub owner: Oid,
    pub db: Oid,
    pub catalog_changes: bool,
    pub rel_oid: &'a dyn Fn(Oid) -> Option<Oid>,
    pub tabstats: Vec<TabStat2pc>,
    pub commit_stats: Vec<StatsItem>,
    pub abort_stats: Vec<StatsItem>,
}

/// One prepared transaction, as `pg_prepared_xacts` shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedXact {
    pub xid: TransactionId,
    pub gid: String,
    /// A timestamptz.
    pub prepared_at: i64,
    pub owner: Oid,
    pub db: Oid,
}

/// A `GlobalTransactionData`: the state is kept in memory (stock rereads
/// it from WAL), `ondisk` once a checkpoint wrote its file.
#[derive(Debug)]
struct GlobalXact {
    fxid: u64,
    info: PreparedXact,
    lock_owner: u64,
    state: Vec<u8>,
    ondisk: bool,
    prepare_end: Lsn,
    /// It changed catalogs (stock: `ninvalmsgs`); assumed when restored.
    catalog_changes: bool,
}

/// `TwoPhaseState`.
#[derive(Debug, Default)]
pub(crate) struct TwoPhase {
    list: Mutex<Vec<GlobalXact>>,
    /// `max_prepared_transactions`.
    max: AtomicI32,
}

/// A state file's contents, taken apart.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct State {
    pub xid: TransactionId,
    pub db: Oid,
    pub prepared_at: i64,
    pub owner: Oid,
    pub gid: String,
    pub subxids: Vec<TransactionId>,
    pub commit_rels: Vec<RelFileLocator>,
    pub abort_rels: Vec<RelFileLocator>,
    /// The relation, object and advisory locks (`TWOPHASE_RM_LOCK_ID`).
    pub locks: Vec<(RelTag, i32)>,
    /// `OldestMemberMXactId` (`TWOPHASE_RM_MULTIXACT_ID`): no multixact
    /// before it has the transaction as a member. Stock skips reading a
    /// lock-only multixact older than every such value.
    pub oldest_member: Option<u32>,
    /// `TWOPHASE_RM_PREDICATELOCK_ID`: the serializable transaction's
    /// xmin and `SXACT_FLAG_*` flags (`TwoPhasePredicateXactRecord`), and
    /// its SIREAD lock targets (`PREDICATELOCKTARGETTAG`).
    pub pred_xact: Option<(TransactionId, u32)>,
    pub pred_locks: Vec<[u32; 4]>,
    /// Stats to drop at commit and at abort, and the tables' pending
    /// counts (`TWOPHASE_RM_PGSTAT_ID`).
    pub commit_stats: Vec<StatsItem>,
    pub abort_stats: Vec<StatsItem>,
    pub tabstats: Vec<TabStat2pc>,
}

fn locator_at(b: &[u8], at: usize) -> RelFileLocator {
    RelFileLocator {
        spc: u32_at(b, at),
        db: u32_at(b, at + 4),
        rel: u32_at(b, at + 8),
        backend: None,
    }
}

impl State {
    /// `StartPrepare` + the lock records (`AtPrepare_Locks`) +
    /// `EndPrepare`'s sentinel: the record data, without the file's CRC.
    pub(crate) fn build(&self) -> Vec<u8> {
        let mut b = Vec::new();
        let pad = |b: &mut Vec<u8>| b.resize(maxalign(b.len()), 0);
        let gid = self.gid.as_bytes();
        b.u32(MAGIC).u32(0).u32(self.xid).u32(self.db);
        b.u64(self.prepared_at as u64).u32(self.owner);
        b.u32(self.subxids.len() as u32);
        b.u32(self.commit_rels.len() as u32);
        b.u32(self.abort_rels.len() as u32);
        b.u32(self.commit_stats.len() as u32);
        b.u32(self.abort_stats.len() as u32);
        b.u32(0); // invalidation messages
        b.u8(0).u8(0).u16(gid.len() as u16 + 1); // initfileinval, pad, gidlen
        b.u64(0).u64(0); // origin_lsn, origin_timestamp
        b.extend_from_slice(gid);
        b.push(0);
        pad(&mut b);
        for &x in &self.subxids {
            b.u32(x);
        }
        pad(&mut b);
        for rels in [&self.commit_rels, &self.abort_rels] {
            for r in rels {
                b.locator(r);
            }
            pad(&mut b);
        }
        for items in [&self.commit_stats, &self.abort_stats] {
            for &(kind, db, objid) in items {
                b.u32(kind as u32)
                    .u32(db)
                    .u32(objid as u32)
                    .u32((objid >> 32) as u32);
            }
            pad(&mut b);
        }
        let lock = |b: &mut Vec<u8>, f: [u32; 3], f4: u16, ty: u8, method: u8, mode: i32| {
            b.u32(20).u8(RM_LOCK).u8(0).u16(0);
            b.u32(f[0]).u32(f[1]).u32(f[2]).u16(f4).u8(ty).u8(method);
            b.u32(mode as u32);
            pad(b);
        };
        // subtransactions' xid locks went at their commit (xact.c
        // CommitSubTransaction): only the top xid's is held
        lock(
            &mut b,
            [self.xid, 0, 0],
            0,
            TAG_TRANSACTION,
            1,
            EXCLUSIVE_LOCK,
        );
        for &((a, k1, k2, k4), mode) in &self.locks {
            match k4 {
                0 => lock(&mut b, [a, k1, 0], 0, TAG_RELATION, 1, mode),
                OBJECT => lock(&mut b, [a, k1, k2], 0, TAG_OBJECT, 1, mode),
                1 | 2 => lock(&mut b, [a, k1, k2], k4, TAG_ADVISORY, 2, mode),
                _ => {}
            }
        }
        // TwoPhasePredicateRecord: a type, then a union of 20 bytes
        if let Some((xmin, flags)) = self.pred_xact {
            b.u32(24).u8(RM_PREDICATELOCK).u8(0).u16(0);
            b.u32(0).u32(xmin).u32(flags).u32(0).u32(0).u32(0);
            for t in &self.pred_locks {
                b.u32(24).u8(RM_PREDICATELOCK).u8(0).u16(0);
                b.u32(1).u32(t[0]).u32(t[1]).u32(t[2]).u32(t[3]).u32(0);
            }
        }
        for t in &self.tabstats {
            b.u32(56).u8(RM_PGSTAT).u8(0).u16(0);
            for v in [t.ins, t.upd, t.del, t.ins_pre, t.upd_pre, t.del_pre] {
                b.u64(v as u64);
            }
            b.u32(t.id)
                .u8(t.shared as u8)
                .u8(t.truncdropped as u8)
                .u16(0);
        }
        if let Some(m) = self.oldest_member {
            b.u32(4).u8(RM_MULTIXACT).u8(0).u16(0).u32(m);
            pad(&mut b);
        }
        b.u32(0).u8(RM_END).u8(0).u16(0);
        let total = b.len() as u32 + 4;
        b[4..8].copy_from_slice(&total.to_le_bytes());
        b
    }

    /// The parts of a state (`ParsePrepareRecord` and the records after
    /// it); `None` if it doesn't hold together.
    pub(crate) fn parse(b: &[u8]) -> Option<State> {
        if b.len() < HDR || u32_at(b, 0) != MAGIC {
            return None;
        }
        let n = |at| u32_at(b, at) as usize;
        let (nsub, ncommit, nabort) = (n(28), n(32), n(36));
        let (nstats, nastats, ninval) = (n(40), n(44), n(48));
        let gidlen = u16_at(b, 54) as usize;
        let mut at = HDR;
        let gid = b.get(at..at + gidlen)?;
        let gid = String::from_utf8_lossy(gid.split(|&c| c == 0).next()?).into_owned();
        at += maxalign(gidlen);
        let sub = b.get(at..at + 4 * nsub)?;
        let subxids = (0..nsub).map(|i| u32_at(sub, 4 * i)).collect();
        at += maxalign(4 * nsub);
        b.get(at..at + 12 * (ncommit + nabort))?;
        let commit_rels = (0..ncommit).map(|i| locator_at(b, at + 12 * i)).collect();
        at += maxalign(12 * ncommit);
        let abort_rels = (0..nabort).map(|i| locator_at(b, at + 12 * i)).collect();
        at += maxalign(12 * nabort);
        let mut items = |n: usize| -> Option<Vec<StatsItem>> {
            let d = b.get(at..at + 16 * n)?;
            at += maxalign(16 * n);
            Some(
                (0..n)
                    .map(|i| {
                        let o = 16 * i;
                        let objid = u32_at(d, o + 8) as u64 | (u32_at(d, o + 12) as u64) << 32;
                        (u32_at(d, o) as i32, u32_at(d, o + 4), objid)
                    })
                    .collect(),
            )
        };
        let commit_stats = items(nstats)?;
        let abort_stats = items(nastats)?;
        at += maxalign(16 * ninval);
        let mut tabstats = Vec::new();
        let (mut locks, mut oldest_member) = (Vec::new(), None);
        let (mut pred_xact, mut pred_locks) = (None, Vec::new());
        loop {
            let h = b.get(at..at + 8)?;
            let (len, rmid) = (u32_at(h, 0) as usize, h[4]);
            if rmid == RM_END {
                break;
            }
            at += 8;
            let d = b.get(at..at + len)?;
            if rmid == RM_LOCK && len >= 20 {
                let (f1, f2, f3, f4) = (u32_at(d, 0), u32_at(d, 4), u32_at(d, 8), u16_at(d, 12));
                let mode = u32_at(d, 16) as i32;
                let tag = match d[14] {
                    TAG_RELATION => Some((f1, f2, 0, 0)),
                    TAG_OBJECT => Some((f1, f2, f3, OBJECT)),
                    TAG_ADVISORY if matches!(f4, 1 | 2) => Some((f1, f2, f3, f4)),
                    // transaction locks: the running xid stands for them
                    _ => None,
                };
                locks.extend(tag.map(|t| (t, mode)));
            }
            if rmid == RM_PGSTAT && len >= 54 {
                let v = |i: usize| u64_at(d, 8 * i) as i64;
                tabstats.push(TabStat2pc {
                    ins: v(0),
                    upd: v(1),
                    del: v(2),
                    ins_pre: v(3),
                    upd_pre: v(4),
                    del_pre: v(5),
                    id: u32_at(d, 48),
                    shared: d[52] != 0,
                    truncdropped: d[53] != 0,
                });
            }
            if rmid == RM_MULTIXACT && len >= 4 {
                oldest_member = Some(u32_at(d, 0));
            }
            if rmid == RM_PREDICATELOCK && len >= 24 {
                match u32_at(d, 0) {
                    0 => pred_xact = Some((u32_at(d, 4), u32_at(d, 8))),
                    _ => pred_locks.push([4, 8, 12, 16].map(|o| u32_at(d, o))),
                }
            }
            at += maxalign(len);
        }
        Some(State {
            xid: u32_at(b, 8),
            db: u32_at(b, 12),
            prepared_at: u64_at(b, 16) as i64,
            owner: u32_at(b, 24),
            gid,
            subxids,
            commit_rels,
            abort_rels,
            locks,
            oldest_member,
            pred_xact,
            pred_locks,
            commit_stats,
            abort_stats,
            tabstats,
        })
    }
}

/// `TwoPhaseFilePath`.
pub(crate) fn path(fxid: u64) -> String {
    format!("{DIR}/{:08X}{:08X}", fxid >> 32, fxid as u32)
}

/// `FullTransactionIdFromAllowableAt(next, xid)`.
pub(crate) fn full_xid(next: u64, xid: TransactionId) -> u64 {
    let diff = (next as u32).wrapping_sub(xid) as u64;
    next.wrapping_sub(diff)
}

/// `RecreateTwoPhaseFile`: the state and its CRC, fsynced, renamed into
/// place.
pub(crate) fn write_file(smgr: &Smgr, fxid: u64, state: &[u8]) -> Result<()> {
    let p = path(fxid);
    let mut buf = state.to_vec();
    buf.u32(crate::crc32c(state));
    if !smgr.dir_exists(DIR) {
        std::fs::create_dir_all(smgr.root().join(DIR)).map_err(|e| {
            let (code, m) = crate::smgr::file_error(&e);
            error!(code, "could not create directory \"%s\": %m", DIR, m)
        })?;
    }
    smgr.replace_file(&format!("{p}.tmp"), &p, &buf)
}

/// `RemoveTwoPhaseFile(fxid, giveWarning)`.
fn remove_file(smgr: &Smgr, fxid: u64, warn: bool, log: &mut dyn FnMut(PgError)) {
    let p = path(fxid);
    if let Err(e) = smgr.remove_file(&p)
        && (warn || e.kind() != std::io::ErrorKind::NotFound)
    {
        let (code, m) = crate::smgr::file_error(&e);
        log(report!(
            Warning,
            code,
            "could not remove file \"%s\": %m",
            p,
            m
        ));
    }
}

/// `ReadTwoPhaseFile`: the state, without its CRC.
fn read_file(smgr: &Smgr, fxid: u64) -> Result<Vec<u8>> {
    let p = path(fxid);
    let len = std::fs::metadata(smgr.root().join(&p))
        .map_err(|e| {
            let (code, m) = crate::smgr::file_error(&e);
            error!(code, "could not stat file \"%s\": %m", p.as_str(), m)
        })?
        .len() as usize;
    if !(HDR + 8 + 4..=0x3fff_ffff).contains(&len) {
        return Err(error!(
            sqlstate::DATA_CORRUPTED,
            "incorrect size of file \"%s\": %lld bytes", p, len as i64
        ));
    }
    let crc_at = len - 4;
    if crc_at != maxalign(crc_at) {
        return Err(error!(
            sqlstate::DATA_CORRUPTED,
            "incorrect alignment of CRC offset for file \"%s\"", p
        ));
    }
    let mut buf = smgr.read_file(&p, len)?;
    if u32_at(&buf, 0) != MAGIC {
        return Err(error!(
            sqlstate::DATA_CORRUPTED,
            "invalid magic number stored in file \"%s\"", p
        ));
    }
    if u32_at(&buf, 4) as usize != len {
        return Err(error!(
            sqlstate::DATA_CORRUPTED,
            "invalid size stored in file \"%s\"", p
        ));
    }
    if crate::crc32c(&buf[..crc_at]) != u32_at(&buf, crc_at) {
        return Err(error!(
            sqlstate::DATA_CORRUPTED,
            "calculated CRC checksum does not match value stored in file \"%s\"", p
        ));
    }
    buf.truncate(crc_at);
    Ok(buf)
}

/// `restoreTwoPhaseData` with `ProcessTwoPhaseBuffer`: the states of
/// `pg_twophase` as `(fxid, state)`, leftover temp files removed, and
/// files of transactions already finished (`done`) or not yet started
/// (at or after `next_xid`) removed with a warning.
pub(crate) fn read_dir(
    smgr: &Smgr,
    next_xid: u64,
    done: &mut dyn FnMut(TransactionId) -> Result<bool>,
    log: &mut dyn FnMut(PgError),
) -> Result<Vec<(u64, Vec<u8>)>> {
    let Ok(names) = smgr.list_dir(DIR) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (name, _) in names {
        if name.ends_with(".tmp") {
            let p = format!("{DIR}/{name}");
            if let Err(e) = smgr.remove_file(&p) {
                let (code, m) = crate::smgr::file_error(&e);
                log(report!(
                    Warning,
                    code,
                    "could not remove file \"%s\": %m",
                    p,
                    m
                ));
            }
            continue;
        }
        if name.len() != 16 || !name.bytes().all(|c| matches!(c, b'0'..=b'9' | b'A'..=b'F')) {
            continue;
        }
        let fxid = u64::from_str_radix(&name, 16).unwrap_or(0);
        let (xid, epoch) = (fxid as u32, (fxid >> 32) as u32);
        if done(xid)? {
            log(report!(
                Warning,
                sqlstate::SUCCESSFUL_COMPLETION,
                "removing stale two-phase state file for transaction %u of epoch %u",
                xid,
                epoch
            ));
            remove_file(smgr, fxid, true, log);
            continue;
        }
        if fxid >= next_xid {
            log(report!(
                Warning,
                sqlstate::SUCCESSFUL_COMPLETION,
                "removing future two-phase state file for transaction %u of epoch %u",
                xid,
                epoch
            ));
            remove_file(smgr, fxid, true, log);
            continue;
        }
        let state = read_file(smgr, fxid)?;
        if u32_at(&state, 8) != xid || State::parse(&state).is_none() {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "corrupted two-phase state file for transaction %u of epoch %u", xid, epoch
            ));
        }
        out.push((fxid, state));
    }
    out.sort_by_key(|e| e.0);
    Ok(out)
}

fn too_many(max: i32) -> PgError {
    error!(
        sqlstate::OUT_OF_MEMORY,
        "maximum number of prepared transactions reached"
    )
    .hint(
        "Increase \"max_prepared_transactions\" (currently %d).",
        errors::args![max],
    )
}

impl TwoPhase {
    fn list(&self) -> std::sync::MutexGuard<'_, Vec<GlobalXact>> {
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Cluster {
    /// `max_prepared_transactions`; at startup, an error if more
    /// transactions were restored (`PrepareRedoAdd` finding no free slot).
    pub fn set_max_prepared_xacts(&self, n: i32) -> Result<()> {
        self.twophase.max.store(n, Ordering::Relaxed);
        if self.twophase.list().len() > n.max(0) as usize {
            return Err(too_many(n));
        }
        Ok(())
    }

    /// The prepared transactions' lock owners, with their xids.
    pub(crate) fn prepared_lock_owners(&self) -> std::collections::HashMap<u64, TransactionId> {
        (self.twophase.list().iter())
            .map(|g| (g.lock_owner, g.info.xid))
            .collect()
    }

    /// `pg_prepared_xact()`.
    pub fn prepared_xacts(&self) -> Vec<PreparedXact> {
        (self.twophase.list().iter())
            .map(|g| g.info.clone())
            .collect()
    }

    /// `MarkAsPreparing`'s checks, then (under the 2PC lock) `f`, which
    /// writes the PREPARE record and returns the gxact to register with
    /// the record's end.
    pub(crate) fn prepare_with(
        &self,
        gid: &str,
        catalog_changes: bool,
        f: impl FnOnce() -> Result<(u64, PreparedXact, u64, Vec<u8>, Lsn)>,
    ) -> Result<()> {
        if gid.len() >= GIDSIZE {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "transaction identifier \"%s\" is too long", gid
            ));
        }
        let max = self.twophase.max.load(Ordering::Relaxed);
        if max == 0 {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "prepared transactions are disabled"
            )
            .hint(
                "Set \"max_prepared_transactions\" to a nonzero value.",
                vec![],
            ));
        }
        let mut list = self.twophase.list();
        if list.iter().any(|g| g.info.gid == gid) {
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "transaction identifier \"%s\" is already in use", gid
            ));
        }
        if list.len() >= max as usize {
            return Err(too_many(max));
        }
        let (fxid, info, lock_owner, state, prepare_end) = f()?;
        list.push(GlobalXact {
            fxid,
            info,
            lock_owner,
            state,
            ondisk: false,
            prepare_end,
            catalog_changes,
        });
        Ok(())
    }

    /// `FinishPreparedTransaction`: COMMIT PREPARED (`commit`) or
    /// ROLLBACK PREPARED of `gid`, by `user` in database `db`; `xid`: the
    /// caller's own xid if any (the record's `xl_xid`), `origin` its
    /// replication origin state (`replorigin_xact_state`); `tx` the
    /// caller's transaction (its backend's injection points).
    pub fn finish_prepared(
        &self,
        gid: &str,
        commit: bool,
        (user, superuser): (Oid, bool),
        db: Oid,
        (xid, origin): (TransactionId, (u16, u64, i64)),
        (sync_rep_wait, tx): (&dyn Fn(Lsn), Option<&crate::Transaction>),
    ) -> Result<Finished> {
        let mut list = self.twophase.list();
        // matches src/backend/access/transam/twophase.c LockGXact
        let Some(i) = list.iter().position(|g| g.info.gid == gid) else {
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "prepared transaction with identifier \"%s\" does not exist", gid
            ));
        };
        let g = &list[i];
        if user != g.info.owner && !superuser {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to finish prepared transaction"
            )
            .hint(
                "Must be superuser or the user that prepared the transaction.",
                vec![],
            ));
        }
        if db != g.info.db {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "prepared transaction belongs to another database"
            )
            .hint(
                "Connect to the database where the transaction was prepared to finish it.",
                vec![],
            ));
        }
        let s = State::parse(&g.state).ok_or_else(|| {
            error!(
                sqlstate::DATA_CORRUPTED,
                "corrupted two-phase state in memory for transaction %u of epoch %u",
                g.fxid as u32,
                (g.fxid >> 32) as u32
            )
        })?;
        let rels = if commit {
            &s.commit_rels
        } else {
            &s.abort_rels
        };
        let mut xids = vec![s.xid];
        xids.extend(&s.subxids);
        // RecordTransactionCommitPrepared / RecordTransactionAbortPrepared:
        // both flushed, the outcome in pg_xact before the xid stops running.
        // XactLogCommitRecord / XactLogAbortRecord: database and GID for
        // logical decoding
        let logical = self.slots.logical_info_active();
        let gid = logical.then_some(s.gid.as_str());
        // DELAY_CHKPT_IN_COMMIT before the commit timestamp is taken (the
        // record's), until it is in WAL and pg_commit_ts
        if commit {
            self.set_in_commit(s.xid, true);
            if let Some(tx) = tx
                && let Err(e) = crate::injection_point!(tx, "commit-after-delay-checkpoint")
            {
                self.set_in_commit(s.xid, false);
                return Err(e);
            }
        }
        // twophase.c RecordTransactionCommitPrepared: always
        // XACT_FLAGS_ACQUIREDACCESSEXCLUSIVELOCK
        let mut rec =
            crate::xact::end_record(commit, s.xid, &s.subxids, rels, Some((xid, gid)), true);
        if logical {
            crate::xact::add_dbinfo(&mut rec, db);
        }
        if origin.0 != 0 {
            crate::xact::add_origin(&mut rec, origin);
        }
        let delay = self
            .delay_checkpoint
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let r = self.log(&rec, true).and_then(|end| {
            if commit {
                let ts = match origin {
                    (o, _, ts) if o != 0 && ts != 0 => ts,
                    _ => crate::xact::xact_time(&rec),
                };
                (self.commit_ts).set_tree(&self.smgr, &xids, ts, origin.0);
            }
            if origin.0 != 0 {
                // replorigin_session_advance
                self.origins.advance(origin.0, origin.1, end, false);
            }
            let status = if commit {
                crate::clog::XidStatus::Committed
            } else {
                crate::clog::XidStatus::Aborted
            };
            self.clog.set_tree(&self.smgr, &xids, status)?;
            Ok(end)
        });
        if commit {
            self.set_in_commit(s.xid, false);
        }
        drop(delay);
        let end = r?;
        // RecordTransactionCommitPrepared's SyncRepWaitForLSN
        sync_rep_wait(end);
        self.proc_array_end(s.xid, &xids);
        let g = list.remove(i);
        for rel in rels {
            self.drop_rel_files(*rel, true)?;
        }
        // lock_twophase_postcommit, PredicateLockTwoPhaseFinish
        self.locks.release_all(g.lock_owner);
        crate::predicate::twophase_finish(self, s.xid, commit);
        if g.ondisk {
            remove_file(&self.smgr, g.fxid, true, &mut |e| eprintln!("{e}"));
        }
        Ok(Finished {
            catalog_changes: g.catalog_changes,
            drops: if commit {
                s.commit_stats
            } else {
                s.abort_stats
            },
            tabstats: s.tabstats,
        })
    }

    /// `CheckPointTwoPhase(redo_horizon)`: write the state file of each
    /// transaction prepared before `redo` (all with `None`), then fsync
    /// the directory.
    pub(crate) fn checkpoint_twophase(&self, redo: Option<Lsn>) -> Result<()> {
        let mut list = self.twophase.list();
        for g in list.iter_mut() {
            if !g.ondisk && redo.is_none_or(|r| g.prepare_end <= r) {
                write_file(&self.smgr, g.fxid, &g.state)?;
                g.ondisk = true;
            }
        }
        if self.smgr.dir_exists(DIR) {
            self.smgr.sync(DIR)?;
        }
        Ok(())
    }

    /// `restoreTwoPhaseData` + `RecoverPreparedTransactions` at startup:
    /// each prepared transaction of `pg_twophase` runs again under a dummy
    /// owner holding its locks.
    pub(crate) fn restore_twophase(&self, log: &mut dyn FnMut(PgError)) -> Result<()> {
        let next = self.next_full_xid();
        let (smgr, clog) = (&self.smgr, &self.clog);
        let states = read_dir(
            smgr,
            next,
            &mut |x| Ok(clog.status(smgr, x)? != crate::clog::XidStatus::InProgress),
            log,
        )?;
        let mut list = self.twophase.list();
        for (fxid, state) in states {
            let s = State::parse(&state).unwrap();
            log(report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "recovering prepared transaction %u of epoch %u from shared memory",
                fxid as u32,
                (fxid >> 32) as u32
            ));
            let owner = self.locks.new_owner();
            self.proc_array_add_prepared(s.xid, owner, &s.subxids, s.oldest_member, s.db);
            for &(tag, mode) in &s.locks {
                self.locks.grant_now(owner, tag, mode);
            }
            if let Some(px) = s.pred_xact {
                crate::predicate::twophase_recover(self, s.xid, px, &s.pred_locks);
            }
            list.push(GlobalXact {
                fxid,
                info: PreparedXact {
                    xid: s.xid,
                    gid: s.gid,
                    prepared_at: s.prepared_at,
                    owner: s.owner,
                    db: s.db,
                },
                lock_owner: owner,
                state,
                ondisk: true,
                prepare_end: 0,
                catalog_changes: true,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_round_trips() {
        let rel = |n| RelFileLocator {
            spc: 1663,
            db: 5,
            rel: n,
            backend: None,
        };
        let s = State {
            xid: 1000,
            db: 5,
            prepared_at: 123_456,
            owner: 10,
            gid: "g1".into(),
            subxids: vec![1001, 1002, 1003],
            commit_rels: vec![rel(16384)],
            abort_rels: vec![rel(16390), rel(16391)],
            locks: vec![
                ((5, 16384, 0, 0), 3),
                ((5, 1, 2, 1), 7),
                ((5, 1259, 99, OBJECT), 8),
            ],
            oldest_member: Some(7),
            pred_xact: Some((990, 0x22)),
            pred_locks: vec![[5, 16384, u32::MAX, 0], [5, 16384, 3, 7]],
            commit_stats: vec![(3, 5, 16500), (2, 5, 1 << 33 | 7)],
            abort_stats: vec![(2, 5, 16384)],
            tabstats: vec![TabStat2pc {
                ins: 1,
                upd: 2,
                del: 3,
                ins_pre: 4,
                upd_pre: 5,
                del_pre: 6,
                id: 16384,
                shared: false,
                truncdropped: true,
            }],
        };
        let b = s.build();
        assert_eq!(b.len() % 8, 0);
        assert_eq!(u32_at(&b, 4) as usize, b.len() + 4);
        assert_eq!(State::parse(&b).unwrap(), s);
        assert_eq!(full_xid(5 << 32 | 100, 90), 5 << 32 | 90);
        assert_eq!(full_xid(5 << 32 | 10, 0xFFFF_FFF0), 4 << 32 | 0xFFFF_FFF0);
    }
}
