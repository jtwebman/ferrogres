//! Lazy VACUUM of a heap (src/backend/access/heap/vacuumlazy.c
//! `heap_vacuum_rel`, `lazy_scan_heap`, `lazy_scan_prune`,
//! `lazy_vacuum_heap_page`, `lazy_truncate_heap`; pruneheap.c
//! `heap_page_prune_and_freeze`, `heap_prune_chain`,
//! `log_heap_prune_and_freeze`): the first pass prunes each page (dead
//! tuples become `LP_DEAD`, or `LP_UNUSED` without indexes; HOT chains
//! are shortened to a redirect), sets the visibility map and records the
//! free space; the caller's bulk delete removes index entries of the dead
//! TIDs; the second pass makes them `LP_UNUSED`. Empty pages at the end
//! can then go ([`truncate`]). Records: `PRUNE_VACUUM_SCAN` /
//! `PRUNE_VACUUM_CLEANUP` as stock.
//!
//! Freezing (heapam.c `heap_prepare_freeze_tuple`, `FreezeMultiXactId`,
//! `heap_tuple_should_freeze`) by the cutoffs of vacuum.c
//! `vacuum_get_cutoffs`; an aggressive VACUUM (by table age, FREEZE or
//! DISABLE_PAGE_SKIPPING) scans all-visible pages too, and the oldest xid
//! and multixact left behind become the new `relfrozenxid` /
//! `relminmxid` ([`Outcome::new_frozen_xid`]).
//!
//! Not done (ponytail): the eager scan of all-visible pages (stock's only
//! starts at 8192 pages), `lazy_scan_noprune` (we always get the cleanup
//! lock), `heap_pre_freeze_checks`' sanity checks. The failsafe is
//! checked once, at the start (stock checks again every 4 GB and between
//! index passes).

use crate::heap::{
    self, HEAP_HOT_UPDATED, HEAP_KEYS_UPDATED, HEAP_ONLY_TUPLE, HEAP_XMAX_BITS,
    HEAP_XMAX_COMMITTED, HEAP_XMAX_EXCL_LOCK, HEAP_XMAX_INVALID, HEAP_XMAX_IS_MULTI,
    HEAP_XMAX_KEYSHR_LOCK, HEAP_XMAX_LOCK_ONLY, HEAP_XMIN_FROZEN, HeapTuple, VacStatus,
};
use crate::multixact::precedes as mxid_precedes;
use crate::page::{self, LP_DEAD, LP_NORMAL, LP_REDIRECT, LP_UNUSED, PD_ALL_VISIBLE, PD_PAGE_FULL};
use crate::xact::xid_precedes;
use crate::xlog::{self, Put, Record};
use crate::{BLCKSZ, Cluster, Fork, RelFileLocator, Result, Tid, Transaction, TransactionId};
use errors::{args, error, sqlstate};
use std::collections::BTreeMap;

const XLOG_HEAP2_PRUNE_VACUUM_SCAN: u8 = 0x20;
const XLOG_HEAP2_PRUNE_VACUUM_CLEANUP: u8 = 0x30;
// xl_heap_prune flags
const XLHP_CLEANUP_LOCK: u16 = 1 << 2;
const XLHP_HAS_CONFLICT_HORIZON: u16 = 1 << 3;
const XLHP_HAS_FREEZE_PLANS: u16 = 1 << 4;
const XLHP_HAS_REDIRECTIONS: u16 = 1 << 5;
const XLHP_HAS_DEAD_ITEMS: u16 = 1 << 6;
const XLHP_HAS_NOW_UNUSED_ITEMS: u16 = 1 << 7;
const XLHP_VM_ALL_VISIBLE: u16 = 1 << 8;
const XLHP_VM_ALL_FROZEN: u16 = 1 << 9;

/// `VISIBILITYMAP_ALL_VISIBLE`, `VISIBILITYMAP_ALL_FROZEN`.
pub const VM_ALL_VISIBLE: u8 = 1;
pub const VM_ALL_FROZEN: u8 = 2;
pub(crate) const VM_PER_PAGE: u32 = (BLCKSZ as u32 - page::HEADER_SIZE as u32) * 4;

/// `SKIP_PAGES_THRESHOLD`, `BYPASS_THRESHOLD_PAGES`,
/// `REL_TRUNCATE_MINIMUM`, `REL_TRUNCATE_FRACTION`.
const SKIP_PAGES_THRESHOLD: u32 = 32;
const BYPASS_THRESHOLD_PAGES: f64 = 0.02;
const REL_TRUNCATE_MINIMUM: u32 = 1000;
const REL_TRUNCATE_FRACTION: u32 = 16;

/// What VACUUM was asked to do (`VacuumParams`).
#[derive(Clone, Copy, Debug)]
pub struct Params {
    /// INDEX_CLEANUP: `None` is AUTO (the bypass optimization applies).
    pub index_cleanup: Option<bool>,
    /// DISABLE_PAGE_SKIPPING: aggressive, and not even all-frozen pages
    /// are skipped.
    pub disable_page_skipping: bool,
    /// `freeze_min_age`, `freeze_table_age`, `multixact_freeze_min_age`,
    /// `multixact_freeze_table_age` (0 for FREEZE, else the GUCs).
    pub freeze_ages: [u32; 4],
    /// `autovacuum_freeze_max_age`, `autovacuum_multixact_freeze_max_age`.
    pub freeze_max_ages: [u32; 2],
    /// `vacuum_failsafe_age`, `vacuum_multixact_failsafe_age`.
    pub failsafe_ages: [u32; 2],
    /// `pg_class.relfrozenxid`, `relminmxid` before.
    pub relfrozenxid: TransactionId,
    pub relminmxid: u32,
    pub nindexes: usize,
    /// `pg_class.relpages`/`reltuples` before (`vac_estimate_reltuples`).
    pub old_rel_pages: u32,
    pub old_rel_tuples: f64,
}

impl Default for Params {
    /// The GUCs' defaults, no options, a table never vacuumed.
    fn default() -> Params {
        Params {
            index_cleanup: None,
            disable_page_skipping: false,
            freeze_ages: [50_000_000, 150_000_000, 5_000_000, 150_000_000],
            freeze_max_ages: [200_000_000, 400_000_000],
            failsafe_ages: [1_600_000_000, 1_600_000_000],
            relfrozenxid: 0,
            relminmxid: 0,
            nindexes: 0,
            old_rel_pages: 0,
            old_rel_tuples: -1.0,
        }
    }
}

/// `struct VacuumCutoffs`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cutoffs {
    pub relfrozenxid: TransactionId,
    pub relminmxid: u32,
    pub oldest_xmin: TransactionId,
    pub oldest_mxact: u32,
    pub freeze_limit: TransactionId,
    pub multixact_cutoff: u32,
}

/// vacuum.c `vacuum_get_cutoffs` with `OldestXmin` = `oldest_xmin`
/// already found: the cutoffs, whether the VACUUM must be aggressive,
/// and the WARNINGs for horizons held back too far.
pub fn get_cutoffs(
    c: &Cluster,
    p: &Params,
    oldest_xmin: TransactionId,
) -> (Cutoffs, bool, Vec<errors::PgError>) {
    let [mut min_age, mut table_age, mut mmin_age, mut mtable_age] = p.freeze_ages;
    let [max_age, mmax_age] = p.freeze_max_ages;
    let oldest_mxact = c.oldest_multixact();
    let next_xid = c.next_full_xid() as TransactionId;
    let next_mxid = c.next_multixact();
    let eff_mmax = c.multixact_member_freeze_threshold(mmax_age);
    let normal = |x: TransactionId| {
        if is_normal(x) {
            x
        } else {
            crate::clog::FIRST_NORMAL_XID
        }
    };
    let valid = |m: u32| m.max(1);
    let mut warnings = Vec::new();
    if xid_precedes(oldest_xmin, normal(next_xid.wrapping_sub(max_age))) {
        warnings.push(errors::report!(Warning, sqlstate::WARNING, "cutoff for removing and freezing tuples is far in the past")
            .hint("Close open transactions soon to avoid wraparound problems.\nYou might also need to commit or roll back old prepared transactions, or drop stale replication slots.", args![]));
    }
    if mxid_precedes(oldest_mxact, valid(next_mxid.wrapping_sub(eff_mmax))) {
        warnings.push(errors::report!(Warning, sqlstate::WARNING, "cutoff for freezing multixacts is far in the past")
            .hint("Close open transactions soon to avoid wraparound problems.\nYou might also need to commit or roll back old prepared transactions.", args![]));
    }
    min_age = min_age.min(max_age / 2);
    let mut freeze_limit = normal(next_xid.wrapping_sub(min_age));
    if xid_precedes(oldest_xmin, freeze_limit) {
        freeze_limit = oldest_xmin;
    }
    mmin_age = mmin_age.min(eff_mmax / 2);
    let mut multixact_cutoff = valid(next_mxid.wrapping_sub(mmin_age));
    if mxid_precedes(oldest_mxact, multixact_cutoff) {
        multixact_cutoff = oldest_mxact;
    }
    let cutoffs = Cutoffs {
        relfrozenxid: p.relfrozenxid,
        relminmxid: p.relminmxid,
        oldest_xmin,
        oldest_mxact,
        freeze_limit,
        multixact_cutoff,
    };
    table_age = table_age.min((max_age as f64 * 0.95) as u32);
    let aggressive_xid = normal(next_xid.wrapping_sub(table_age));
    if !xid_precedes(aggressive_xid, p.relfrozenxid) {
        return (cutoffs, true, warnings);
    }
    mtable_age = mtable_age.min((eff_mmax as f64 * 0.95) as u32);
    let aggressive_mxid = valid(next_mxid.wrapping_sub(mtable_age));
    let aggressive = !mxid_precedes(aggressive_mxid, p.relminmxid);
    (cutoffs, aggressive, warnings)
}

/// `LVRelState`'s results.
#[derive(Clone, Copy, Debug, Default)]
pub struct Outcome {
    pub rel_pages: u32,
    pub scanned_pages: u32,
    pub nonempty_pages: u32,
    /// `new_live_tuples` (-1: unknown), `new_rel_tuples`.
    pub new_live_tuples: f64,
    pub new_rel_tuples: f64,
    pub tuples_deleted: u64,
    pub lpdead_items: u64,
    /// Whether the indexes were bulk-deleted (`num_index_scans > 0`).
    pub index_scans: u32,
    /// INDEX_CLEANUP not off: the caller runs the cleanup pass.
    pub do_index_cleanup: bool,
    /// The new `relfrozenxid` / `relminmxid` (0: keep the old ones: a
    /// range of all-visible pages was skipped).
    pub new_frozen_xid: TransactionId,
    pub new_min_mxid: u32,
    /// The wraparound failsafe kicked in (`VacuumFailsafeActive`): no
    /// index vacuuming or cleanup, no truncation; the caller warns.
    pub failsafe: bool,
    /// For the log report: `recently_dead_tuples`, `cutoffs.OldestXmin`,
    /// `aggressive`, `new_frozen_tuple_pages`, `tuples_frozen`,
    /// `new_all_visible_pages`, `new_all_visible_all_frozen_pages`,
    /// `new_all_frozen_pages`, `lpdead_item_pages`, `do_index_vacuuming`.
    pub recently_dead_tuples: u64,
    pub oldest_xmin: TransactionId,
    pub aggressive: bool,
    pub frozen_pages: u32,
    pub tuples_frozen: u64,
    pub vm_new_visible: u32,
    pub vm_new_visible_frozen: u32,
    pub vm_new_frozen: u32,
    pub lpdead_item_pages: u32,
    pub do_index_vacuuming: bool,
}

/// vacuum.c `vacuum_xid_failsafe_check`: `relfrozenxid` or `relminmxid`
/// is dangerously old.
fn failsafe_check(c: &Cluster, k: &Cutoffs, p: &Params) -> bool {
    // (stock asserts valid values; storage tests pass none)
    if !is_normal(k.relfrozenxid) {
        return false;
    }
    let age = p.failsafe_ages[0].max((p.freeze_max_ages[0] as f64 * 1.05) as u32);
    let mut limit = (c.next_full_xid() as TransactionId).wrapping_sub(age);
    if !is_normal(limit) {
        limit = crate::clog::FIRST_NORMAL_XID;
    }
    if xid_precedes(k.relfrozenxid, limit) {
        return true;
    }
    let age = p.failsafe_ages[1].max((p.freeze_max_ages[1] as f64 * 1.05) as u32);
    let limit = c.next_multixact().wrapping_sub(age).max(1);
    mxid_precedes(k.relminmxid, limit)
}

/// `visibilitymap_get_status`.
pub fn vm_status(pool: &crate::bufmgr::Pool, c: &Cluster, rel: RelFileLocator, blk: u32) -> u8 {
    let (map_blk, rest) = (blk / VM_PER_PAGE, blk % VM_PER_PAGE);
    let mut p = Box::new([0u8; BLCKSZ]);
    if pool
        .get(&c.smgr, c.checksums(), rel, Fork::Vm, map_blk, &mut p)
        .is_err()
    {
        return 0;
    }
    (p[page::HEADER_SIZE + rest as usize / 4] >> ((rest % 4) * 2)) & 3
}

/// `VM_ALL_VISIBLE(rel, blk)`.
pub fn vm_all_visible(c: &Cluster, rel: RelFileLocator, blk: u32) -> bool {
    vm_status(&c.buffers.share(&c.io), c, rel, blk) & VM_ALL_VISIBLE != 0
}

/// An index-only scan's map buffer (`ioss_VMBuffer`): the map block last
/// read stays pinned, so each [`Self::all_visible`] reads one byte of
/// its frame in place, without a lookup (see `IndexOnlyNext` on why a
/// stale bit is fine).
///
/// Stock pins one map block and re-reads it (a buffer hit) whenever the
/// heap block maps elsewhere, which an index out of heap order does on
/// nearly every entry. Ours keeps the last few pinned and reports that
/// switch as the same hit, without the lookup.
pub struct VmBuffer {
    c: std::sync::Arc<Cluster>,
    rel: RelFileLocator,
    /// Map blocks pinned, their frames, and for one pinned by
    /// [`Self::all_visible_many`] whether that was a hit (reported when
    /// first switched to); `cur` indexes the one in use, `victim` the
    /// next to let go when all [`VM_PINS`] are taken.
    pins: Vec<(u32, usize, Option<bool>)>,
    cur: usize,
    victim: usize,
    /// The map's size in blocks last seen (it doesn't shrink under the
    /// scan's lock).
    nblocks: u32,
    /// [`Self::all_visible_many`]'s copies of map blocks' bits, reused.
    copy: Vec<u8>,
}

/// How many map blocks a [`VmBuffer`] keeps pinned (each covers 32672
/// heap blocks, 255 MB of heap).
const VM_PINS: usize = 8;

/// One entry of [`VmBuffer::all_visible_many`]: the block's all-visible
/// bit, whether stock would have pinned a map block for it (a hit or
/// not), and that pin.
#[derive(Clone, Copy, Debug)]
pub struct VmBit {
    pub vis: bool,
    pub pinned: Option<bool>,
    k: u16,
    pending: bool,
}

const NO_PIN: u16 = u16::MAX;

impl VmBuffer {
    pub fn new(c: std::sync::Arc<Cluster>, rel: RelFileLocator) -> VmBuffer {
        VmBuffer {
            c,
            rel,
            pins: Vec::new(),
            cur: 0,
            victim: 0,
            nblocks: 0,
            copy: Vec::new(),
        }
    }

    /// `VM_ALL_VISIBLE(rel, blk, &vmbuffer)`, and whether stock would
    /// have pinned a map block for it, a buffer hit or not
    /// (`visibilitymap_pin`).
    #[inline]
    pub fn all_visible(&mut self, blk: u32) -> (bool, Option<bool>) {
        if self.rel.backend.is_some() {
            return (vm_all_visible(&self.c, self.rel, blk), None);
        }
        let pinned = self.pin_for(blk);
        let (map_blk, rest) = (blk / VM_PER_PAGE, blk % VM_PER_PAGE);
        let Some(&(b, i, _)) = self.pins.get(self.cur).filter(|p| p.0 == map_blk) else {
            return (false, pinned);
        };
        let bits = (self.c.buffers).read_frame(i, self.rel, Fork::Vm, b, |p| {
            p[page::HEADER_SIZE + rest as usize / 4] >> ((rest % 4) * 2)
        });
        (bits.is_some_and(|v| v & VM_ALL_VISIBLE != 0), pinned)
    }

    /// [`Self::all_visible`]'s pin alone: make heap block `blk`'s map block
    /// the one in use; whether stock would have pinned it, a hit or not.
    #[inline]
    fn pin_for(&mut self, blk: u32) -> Option<bool> {
        let map_blk = blk / VM_PER_PAGE;
        if self.rel.backend.is_some() || self.pins.get(self.cur).is_some_and(|p| p.0 == map_blk) {
            return None;
        }
        self.switch(map_blk)
    }

    /// [`Self::all_visible`] of each of heap blocks `blks` in turn (a
    /// leaf's entries, just read), into `out`: each map block's frame is
    /// read once, under one lock, not once per entry. The pins are
    /// worked out as if per entry; each takes effect as its entry is
    /// [`used`](Self::used), so entries left unused (a rescan) change
    /// nothing.
    pub fn all_visible_many(&mut self, blks: &[u32], out: &mut Vec<VmBit>) {
        out.clear();
        if self.rel.backend.is_some() {
            out.extend(blks.iter().map(|&b| VmBit {
                vis: vm_all_visible(&self.c, self.rel, b),
                pinned: None,
                k: NO_PIN,
                pending: false,
            }));
            return;
        }
        if self.pins.len() > VM_PINS {
            // (the last call's extra pins) back to VM_PINS, the one in use kept
            self.pins.swap(0, self.cur);
            for (_, i, _) in self.pins.drain(VM_PINS..) {
                self.c.buffers.unpin_frame(i);
            }
            self.cur = 0;
            self.victim = 1;
        }
        // The pin in use as of each entry, and the pins whose pending hit
        // status an earlier entry already took.
        let mut cur = self.pins.get(self.cur).map(|p| (p.0, self.cur as u16));
        let mut taken: u64 = 0;
        for &blk in blks {
            let map_blk = blk / VM_PER_PAGE;
            let mut e = VmBit {
                vis: false,
                pinned: None,
                k: NO_PIN,
                pending: false,
            };
            match cur {
                Some((m, k)) if m == map_blk => e.k = k,
                // (no pin let go before its entries are used)
                _ => {
                    if let Some((k, new)) = self.find_or_pin(map_blk, true) {
                        let bit = 1u64 << (k % 64);
                        e.k = k as u16;
                        e.pinned = Some(match new {
                            Some(hit) => {
                                self.pins[k].2 = Some(hit);
                                taken |= bit;
                                e.pending = true;
                                hit
                            }
                            None => match self.pins[k].2 {
                                Some(hit) if taken & bit == 0 => {
                                    taken |= bit;
                                    e.pending = true;
                                    hit
                                }
                                _ => true,
                            },
                        });
                        cur = Some((map_blk, e.k));
                    }
                }
            }
            out.push(e);
        }
        let bit = |p: &[u8], blk: u32| {
            let rest = blk % VM_PER_PAGE;
            p[rest as usize / 4] >> ((rest % 4) * 2) & VM_ALL_VISIBLE != 0
        };
        let (pins, c, rel) = (&self.pins, &self.c, self.rel);
        if out.len() < 64 {
            // (few entries: a lock each)
            for (e, &blk) in out.iter_mut().zip(blks).filter(|(e, _)| e.k != NO_PIN) {
                let (b, i, _) = pins[e.k as usize];
                let v = (c.buffers).read_frame(i, rel, Fork::Vm, b, |p| bit(&p[page::HEADER_SIZE..], blk));
                e.vis = v.unwrap_or(false);
            }
            return;
        }
        // Else each map block's bits copied under one lock, then read.
        const MAP: usize = VM_PER_PAGE as usize / 4;
        let mut copy = std::mem::take(&mut self.copy);
        copy.resize(pins.len() * MAP, 0);
        let mut ok = vec![false; pins.len()];
        for e in out.iter() {
            if e.k != NO_PIN && !ok[e.k as usize] {
                let (b, i, _) = pins[e.k as usize];
                let dst = &mut copy[e.k as usize * MAP..][..MAP];
                ok[e.k as usize] = (c.buffers)
                    .read_frame(i, rel, Fork::Vm, b, |p| dst.copy_from_slice(&p[page::HEADER_SIZE..]))
                    .is_some();
            }
        }
        for (e, &blk) in out.iter_mut().zip(blks) {
            if e.k != NO_PIN && ok[e.k as usize] {
                e.vis = bit(&copy[e.k as usize * MAP..][..MAP], blk);
            }
        }
        self.copy = copy;
    }

    /// Entry `e` of [`Self::all_visible_many`] is used: its pin takes
    /// effect.
    #[inline]
    pub fn used(&mut self, e: &VmBit) {
        if e.pinned.is_some() {
            self.cur = e.k as usize;
            if e.pending {
                self.pins[self.cur].2 = None;
            }
        }
    }

    /// Make map block `map_blk` the one in use: whether it was in the
    /// pool; `None` (no bits) past the map's end.
    #[inline(never)]
    fn switch(&mut self, map_blk: u32) -> Option<bool> {
        let (k, new) = self.find_or_pin(map_blk, false)?;
        self.cur = k;
        Some(new.or_else(|| self.pins[k].2.take()).unwrap_or(true))
    }

    /// Where map block `map_blk` is in `pins`, pinned now if it wasn't
    /// (and whether that was a hit); `None` past the map's end. `keep`:
    /// let go of no pin to make room.
    fn find_or_pin(&mut self, map_blk: u32, keep: bool) -> Option<(usize, Option<bool>)> {
        if let Some(k) = self.pins.iter().position(|p| p.0 == map_blk) {
            return Some((k, None));
        }
        let (c, rel) = (&*self.c, self.rel);
        if map_blk >= self.nblocks {
            self.nblocks = c.buffers.nblocks(&c.smgr, rel, Fork::Vm).unwrap_or(0);
            if map_blk >= self.nblocks {
                return None;
            }
        }
        let (i, hit) = (c.buffers).pin_frame_hit(&c.io, &c.smgr, rel, Fork::Vm, map_blk)?;
        if self.pins.len() < VM_PINS || keep {
            self.pins.push((map_blk, i, None));
            return Some((self.pins.len() - 1, Some(hit)));
        }
        let k = self.victim;
        self.victim = (self.victim + 1) % VM_PINS;
        let (_, j, _) = std::mem::replace(&mut self.pins[k], (map_blk, i, None));
        c.buffers.unpin_frame(j);
        Some((k, Some(hit)))
    }
}

impl Drop for VmBuffer {
    fn drop(&mut self) {
        for (_, i, _) in self.pins.drain(..) {
            self.c.buffers.unpin_frame(i);
        }
    }
}

/// `visibilitymap_pin` + `visibilitymap_set`: the map block, extended
/// (zero pages, initialized when used) as needed.
pub(crate) fn vm_set(
    pool: &mut crate::bufmgr::Pool,
    c: &Cluster,
    rel: RelFileLocator,
    blk: u32,
    bits: u8,
) -> Result<u32> {
    let (map_blk, rest) = (blk / VM_PER_PAGE, blk % VM_PER_PAGE);
    let n = pool.nblocks(&c.smgr, rel, Fork::Vm)?;
    for _ in n..=map_blk {
        let (b, _) = pool.extend(&c.smgr, rel, Fork::Vm, |_| {})?;
        if b != map_blk {
            pool.unlock_unlogged(rel, Fork::Vm, b);
        }
    }
    let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Vm, map_blk)?;
    if page::is_new(&p[..]) {
        page::init(&mut p[..], 0);
    }
    p[page::HEADER_SIZE + rest as usize / 4] |= bits << ((rest % 4) * 2);
    Ok(map_blk)
}

fn pool_vm_status(
    pool: &mut crate::bufmgr::Pool,
    c: &Cluster,
    rel: RelFileLocator,
    blk: u32,
) -> Result<u8> {
    let map_blk = blk / VM_PER_PAGE;
    if map_blk >= pool.nblocks(&c.smgr, rel, Fork::Vm)? {
        return Ok(0);
    }
    Ok(vm_status(pool, c, rel, blk))
}

/// `PageIsEmpty`.
fn page_is_empty(p: &[u8]) -> bool {
    page::header(p).lower as usize <= page::HEADER_SIZE
}

/// `HeapTupleHeaderGetXmin` (frozen reads as `FrozenTransactionId`).
fn xmin_of(t: &HeapTuple<impl Sized>) -> TransactionId {
    if t.infomask & HEAP_XMIN_FROZEN == HEAP_XMIN_FROZEN {
        crate::clog::FROZEN_XID
    } else {
        t.xmin
    }
}

fn is_normal(x: TransactionId) -> bool {
    x >= crate::clog::FIRST_NORMAL_XID
}

/// `TransactionIdFollows` (special xids compare as numbers).
fn follows(a: TransactionId, b: TransactionId) -> bool {
    if !is_normal(a) || !is_normal(b) {
        a > b
    } else {
        xid_precedes(b, a)
    }
}

/// The page-level outcome of `prune_freeze_plan` (`PruneState`).
#[derive(Default)]
struct Plan {
    redirected: Vec<(u16, u16)>,
    nowdead: Vec<u16>,
    nowunused: Vec<u16>,
    /// `deadoffsets`: LP_DEAD after pruning (new and old).
    deadoffsets: Vec<u16>,
    ndeleted: u64,
    live_tuples: u64,
    recently_dead: u64,
    hastup: bool,
    set_all_visible: bool,
    set_all_frozen: bool,
    newest_live_xid: TransactionId,
    new_prune_xid: TransactionId,
    latest_xid_removed: TransactionId,
    /// `attempt_freeze` and the cutoffs (`HEAP_PAGE_PRUNE_FREEZE`).
    attempt_freeze: bool,
    cutoffs: Cutoffs,
    /// `frozen`: the freeze plans of tuples that stay.
    frozen: Vec<Freeze>,
    /// `pagefrz.freeze_required`, `pagefrz.FreezePageConflictXid`.
    freeze_required: bool,
    freeze_conflict: TransactionId,
    /// `pagefrz`'s `FreezePageRelfrozenXid`/`FreezePageRelminMxid` (if the
    /// page gets frozen) and `NoFreezePage...` (if not).
    freeze_rel: (TransactionId, u32),
    nofreeze_rel: (TransactionId, u32),
}

/// `HEAP_LOCKED_UPGRADED`: a pg_upgrade'd lock-only multixact.
fn locked_upgraded(im: u16) -> bool {
    im & HEAP_XMAX_IS_MULTI != 0
        && im & HEAP_XMAX_LOCK_ONLY != 0
        && im & (HEAP_XMAX_EXCL_LOCK | HEAP_XMAX_KEYSHR_LOCK) == 0
}

/// What `FreezeMultiXactId` decided for a multixact xmax (its `FRM_*`).
enum Frm {
    Noop,
    Invalidate,
    /// The updater as a plain xmax (committed: `FRM_MARK_COMMITTED`).
    Xid(TransactionId, bool),
    Multi(u32),
}

/// heapam.c `FreezeMultiXactId`.
fn freeze_multi(c: &Cluster, multi: u32, infomask: u16, st: &mut Plan) -> Result<Frm> {
    let k = st.cutoffs;
    let locked_only = heap::xmax_locked_only(infomask);
    if multi == 0 || locked_upgraded(infomask) {
        st.freeze_required = true;
        return Ok(Frm::Invalidate);
    }
    if mxid_precedes(multi, k.relminmxid) {
        return Err(error!(
            sqlstate::DATA_CORRUPTED,
            "found multixact %u from before relminmxid %u", multi, k.relminmxid
        ));
    }
    if mxid_precedes(multi, k.oldest_mxact) {
        if c.multi_is_running(multi)? {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "multixact %u from before multi freeze cutoff %u found to be still running",
                multi,
                k.oldest_mxact
            ));
        }
        st.freeze_required = true;
        if locked_only {
            return Ok(Frm::Invalidate);
        }
        let upd = heap::multi_update_xid(c, multi)?;
        if xid_precedes(upd, k.relfrozenxid) {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "multixact %u contains update XID %u from before relfrozenxid %u",
                multi,
                upd,
                k.relfrozenxid
            ));
        }
        if xid_precedes(upd, k.oldest_xmin) {
            if c.xid_did_commit(upd)? {
                return Err(error!(
                    sqlstate::DATA_CORRUPTED,
                    "multixact %u contains committed update XID %u from before removable cutoff %u",
                    multi,
                    upd,
                    k.oldest_xmin
                ));
            }
            return Ok(Frm::Invalidate);
        }
        return Ok(Frm::Xid(upd, false));
    }
    let members = c.multi_members(multi)?;
    if members.is_empty() {
        st.freeze_required = true;
        return Ok(Frm::Invalidate);
    }
    let mut need_replace = false;
    let mut fpr = st.freeze_rel.0;
    for &(x, _) in &members {
        if xid_precedes(x, k.freeze_limit) {
            need_replace = true;
            break;
        }
        if xid_precedes(x, fpr) {
            fpr = x;
        }
    }
    need_replace |= mxid_precedes(multi, k.multixact_cutoff);
    if !need_replace {
        st.freeze_rel.0 = fpr;
        if mxid_precedes(multi, st.freeze_rel.1) {
            st.freeze_rel.1 = multi;
        }
        return Ok(Frm::Noop);
    }
    // the second pass: which members stay
    let (mut keep, mut has_lockers, mut update_xid, mut committed) = (Vec::new(), false, 0, false);
    for (x, s) in members {
        if !s.is_update() {
            if c.xid_in_progress(x) {
                if xid_precedes(x, k.oldest_xmin) {
                    return Err(error!(
                        sqlstate::DATA_CORRUPTED,
                        "multixact %u contains running locker XID %u from before removable cutoff %u",
                        multi,
                        x,
                        k.oldest_xmin
                    ));
                }
                keep.push((x, s));
                has_lockers = true;
            }
            continue;
        }
        if update_xid != 0 {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "multixact %u has two or more updating members", multi
            )
            .detail(
                "First updater XID=%u second updater XID=%u.",
                args![update_xid, x],
            ));
        }
        if c.xid_in_progress(x) {
            update_xid = x;
        } else if c.xid_did_commit(x)? {
            (update_xid, committed) = (x, true);
        } else {
            continue;
        }
        if xid_precedes(x, k.oldest_xmin) {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "multixact %u contains committed update XID %u from before removable cutoff %u",
                multi,
                x,
                k.oldest_xmin
            ));
        }
        keep.push((x, s));
    }
    st.freeze_required = true;
    Ok(if keep.is_empty() {
        Frm::Invalidate
    } else if update_xid != 0 && !has_lockers {
        Frm::Xid(update_xid, committed)
    } else {
        Frm::Multi(c.multi_create(0, keep, None)?)
    })
}

/// heapam.c `heap_tuple_should_freeze`: whether an xid or multixact of
/// `t` is before `FreezeLimit` / `MultiXactCutoff`; ratchets the "no
/// freeze" trackers `nf` back to its oldest.
fn should_freeze(
    c: &Cluster,
    t: &HeapTuple<impl Sized>,
    k: &Cutoffs,
    nf: &mut (TransactionId, u32),
) -> Result<bool> {
    let xid = |x: TransactionId, nf: &mut (TransactionId, u32)| {
        if is_normal(x) && xid_precedes(x, nf.0) {
            nf.0 = x;
        }
        is_normal(x) && xid_precedes(x, k.freeze_limit)
    };
    let mut freeze = xid(xmin_of(t), nf);
    let multi = t.infomask & HEAP_XMAX_IS_MULTI != 0;
    if !multi {
        freeze |= xid(t.xmax, nf);
    } else if t.xmax != 0 {
        let m = t.xmax;
        if mxid_precedes(m, nf.1) {
            nf.1 = m;
        }
        if locked_upgraded(t.infomask) || mxid_precedes(m, k.multixact_cutoff) {
            freeze = true;
        }
        if !locked_upgraded(t.infomask) {
            for (x, _) in c.multi_members(m)? {
                freeze |= xid(x, nf);
            }
        }
    }
    Ok(freeze)
}

/// One tuple's `HeapTupleFreeze`: offset, xmax, `t_infomask2`,
/// `t_infomask` (no `frzflags`: there are no xvac tuples).
type Freeze = (u16, TransactionId, u16, u16);

/// heapam.c `heap_prepare_freeze_tuple`: adds `t`'s freeze plan to `st`
/// if an xid or multixact of it is before `OldestXmin` / `OldestMxact`;
/// whether it's then totally frozen.
fn prepare_freeze(c: &Cluster, t: &HeapTuple<impl Sized>, st: &mut Plan) -> Result<bool> {
    let k = st.cutoffs;
    let (mut xmax, mut im2, mut im) = (t.xmax, t.infomask2, t.infomask);
    let xmin = xmin_of(t);
    let xmin_done = !is_normal(xmin);
    let mut freeze_xmin = false;
    if !xmin_done {
        if xid_precedes(xmin, k.relfrozenxid) {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "found xmin %u from before relfrozenxid %u", xmin, k.relfrozenxid
            ));
        }
        freeze_xmin = xid_precedes(xmin, k.oldest_xmin);
        if freeze_xmin && follows(xmin, st.freeze_conflict) {
            st.freeze_conflict = xmin;
        }
    }
    let (mut freeze_xmax, mut replace_xmax, mut xmax_done) = (false, false, false);
    if t.infomask & HEAP_XMAX_IS_MULTI != 0 {
        match freeze_multi(c, t.xmax, t.infomask, st)? {
            Frm::Noop => {}
            Frm::Xid(x, committed) => {
                im &= !HEAP_XMAX_BITS;
                xmax = x;
                if committed {
                    im |= HEAP_XMAX_COMMITTED;
                }
                replace_xmax = true;
            }
            Frm::Multi(m) => {
                im &= !HEAP_XMAX_BITS;
                im2 &= !HEAP_KEYS_UPDATED;
                let (b, b2) = crate::heapam::multi_hint_bits(c, m)?;
                im |= b;
                im2 |= b2;
                xmax = m;
                replace_xmax = true;
            }
            Frm::Invalidate => freeze_xmax = true,
        }
    } else if is_normal(t.xmax) {
        if xid_precedes(t.xmax, k.relfrozenxid) {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "found xmax %u from before relfrozenxid %u", t.xmax, k.relfrozenxid
            ));
        }
        freeze_xmax = xid_precedes(t.xmax, k.oldest_xmin);
    } else if t.xmax == 0 {
        xmax_done = true;
    } else {
        return Err(error!(
            sqlstate::DATA_CORRUPTED,
            "found raw xmax %u (infomask 0x%04x) not invalid and not multi",
            t.xmax,
            t.infomask as u32
        ));
    }
    if freeze_xmin {
        im |= HEAP_XMIN_FROZEN;
    }
    if freeze_xmax {
        xmax = 0;
        im = im & !HEAP_XMAX_BITS | HEAP_XMAX_INVALID;
        im2 &= !(HEAP_HOT_UPDATED | HEAP_KEYS_UPDATED);
    }
    if !st.freeze_required && !(xmin_done && xmax_done) {
        let mut nf = st.nofreeze_rel;
        st.freeze_required = should_freeze(c, t, &k, &mut nf)?;
        st.nofreeze_rel = nf;
    }
    if freeze_xmin || replace_xmax || freeze_xmax {
        st.frozen.push((t.tid.1, xmax, im2, im));
    }
    Ok((freeze_xmin || xmin_done) && (freeze_xmax || xmax_done))
}

/// heapam.c `heap_freeze_tuple` (a rewrite's: `OldestXmin` and
/// `OldestMxact` are the freeze cutoffs of `k`): `t`'s new xmax,
/// `t_infomask2` and `t_infomask` if it changes.
pub(crate) fn freeze_tuple(
    c: &Cluster,
    t: &HeapTuple<impl Sized>,
    k: &Cutoffs,
) -> Result<Option<(TransactionId, u16, u16)>> {
    let lim = (k.freeze_limit, k.multixact_cutoff);
    let mut st = Plan {
        cutoffs: Cutoffs {
            oldest_xmin: k.freeze_limit,
            oldest_mxact: k.multixact_cutoff,
            ..*k
        },
        freeze_required: true,
        freeze_rel: lim,
        nofreeze_rel: lim,
        ..Plan::default()
    };
    prepare_freeze(c, t, &mut st)?;
    Ok(st.frozen.pop().map(|(_, xmax, im2, im)| (xmax, im2, im)))
}

/// `heap_page_prune_and_freeze`'s planning: what to do with each line
/// pointer of page `p` (block `blk`) given the horizon `oldest`.
fn plan(
    c: &Cluster,
    p: &[u8],
    blk: u32,
    oldest: TransactionId,
    freeze: Option<(Cutoffs, (TransactionId, u32))>,
    mark_unused_now: bool,
) -> Result<Plan> {
    let maxoff = page::max_offset(p);
    let mut st = Plan {
        set_all_visible: true,
        set_all_frozen: freeze.is_some(),
        attempt_freeze: freeze.is_some(),
        ..Plan::default()
    };
    if let Some((k, rel)) = freeze {
        st.cutoffs = k;
        (st.freeze_rel, st.nofreeze_rel) = (rel, rel);
    }
    let n = maxoff as usize + 1;
    let mut processed = vec![false; n];
    let mut htsv: Vec<Option<VacStatus>> = vec![None; n];
    let mut tuples: Vec<Option<HeapTuple<&[u8]>>> = vec![None; n];
    let mut roots = Vec::with_capacity(n);
    let mut heaponly = Vec::with_capacity(n);
    for off in (1..=maxoff).rev() {
        let lp = page::item_id(p, off);
        match lp.flags {
            LP_UNUSED => processed[off as usize] = true,
            LP_DEAD => {
                processed[off as usize] = true;
                if mark_unused_now {
                    st.nowunused.push(off);
                } else {
                    st.deadoffsets.push(off);
                }
            }
            LP_REDIRECT => roots.push(off),
            _ => {
                let (s, l) = (lp.off as usize, lp.len as usize);
                if s + l > BLCKSZ || l < heap::HEADER_LEN {
                    processed[off as usize] = true;
                    st.hastup = true;
                    continue;
                }
                let t = HeapTuple::parse_ref(&p[s..s + l], (blk, off), lp.off)?;
                // heap_prune_satisfies_vacuum: RECENTLY_DEAD before the
                // horizon is DEAD (satisfies_vacuum checks it already).
                htsv[off as usize] = Some(heap::satisfies_vacuum(&t, c, oldest)?);
                if t.infomask2 & HEAP_ONLY_TUPLE == 0 {
                    roots.push(off);
                } else {
                    heaponly.push(off);
                }
                tuples[off as usize] = Some(t);
            }
        }
    }
    // Stock collects in reverse and processes root items in reverse of
    // that: ascending offsets.
    for &root in roots.iter().rev() {
        if processed[root as usize] {
            continue;
        }
        prune_chain(
            c,
            p,
            maxoff,
            root,
            &mut st,
            &mut processed,
            &htsv,
            &tuples,
            mark_unused_now,
        )?;
    }
    for &off in heaponly.iter().rev() {
        if processed[off as usize] {
            continue;
        }
        let t = tuples[off as usize].as_ref().unwrap();
        if htsv[off as usize] == Some(VacStatus::Dead) && !hot_updated(c, t)? {
            advance_horizon(c, t, &mut st.latest_xid_removed)?;
            processed[off as usize] = true;
            st.nowunused.push(off);
            st.ndeleted += 1;
        } else {
            unchanged_normal(c, &mut st, t, htsv[off as usize].unwrap(), oldest)?;
            processed[off as usize] = true;
        }
    }
    Ok(st)
}

/// `HeapTupleHeaderIsHotUpdated` for a DEAD or RECENTLY_DEAD tuple: an
/// aborted HOT update's heap-only tuple (xmin aborted; stock's HTSV has set
/// XMIN_INVALID by now, our copy may lack the hint) doesn't chain on.
fn hot_updated(c: &Cluster, t: &HeapTuple<&[u8]>) -> Result<bool> {
    if t.infomask2 & HEAP_HOT_UPDATED == 0 || t.infomask & HEAP_XMAX_INVALID != 0 {
        return Ok(false);
    }
    Ok(match t.infomask & HEAP_XMIN_FROZEN {
        crate::heap::HEAP_XMIN_INVALID => false,
        0 => c.xid_did_commit(xmin_of(t))?,
        _ => true,
    })
}

/// `HeapTupleHeaderAdvanceConflictHorizon`.
pub(crate) fn advance_horizon(
    c: &Cluster,
    t: &HeapTuple<impl Sized>,
    h: &mut TransactionId,
) -> Result<()> {
    let xmin = xmin_of(t);
    let xmax = heap::update_xid(t, c)?;
    let committed = t.infomask & crate::heap::HEAP_XMIN_COMMITTED != 0
        || (t.infomask & HEAP_XMIN_FROZEN != crate::heap::HEAP_XMIN_INVALID
            && c.xid_did_commit(xmin)?);
    if committed && xmax != xmin && follows(xmax, *h) {
        *h = xmax;
    }
    Ok(())
}

/// `heap_prune_record_unchanged_lp_normal` (without freezing: a tuple
/// that isn't frozen already keeps the page from being all-frozen).
fn unchanged_normal(
    c: &Cluster,
    st: &mut Plan,
    t: &HeapTuple<&[u8]>,
    status: VacStatus,
    _oldest: TransactionId,
) -> Result<()> {
    st.hastup = true;
    let prunable = |st: &mut Plan, xid: TransactionId| {
        if is_normal(xid) && (st.new_prune_xid == 0 || xid_precedes(xid, st.new_prune_xid)) {
            st.new_prune_xid = xid;
        }
    };
    match status {
        VacStatus::Live => {
            st.live_tuples += 1;
            let xmin = xmin_of(t);
            if is_normal(xmin) && follows(xmin, st.newest_live_xid) {
                st.newest_live_xid = xmin;
            }
        }
        VacStatus::RecentlyDead => {
            st.recently_dead += 1;
            st.set_all_visible = false;
            st.set_all_frozen = false;
            prunable(st, heap::update_xid(t, c)?);
        }
        VacStatus::InsertInProgress => {
            st.set_all_visible = false;
            st.set_all_frozen = false;
            prunable(st, xmin_of(t));
        }
        VacStatus::DeleteInProgress => {
            st.live_tuples += 1;
            st.set_all_visible = false;
            st.set_all_frozen = false;
            prunable(st, heap::update_xid(t, c)?);
        }
        VacStatus::Dead => unreachable!("dead tuples are pruned"),
    }
    if st.attempt_freeze && !prepare_freeze(c, t, st)? {
        st.set_all_frozen = false;
    }
    Ok(())
}

/// `heap_prune_chain`.
#[allow(clippy::too_many_arguments)]
fn prune_chain(
    c: &Cluster,
    p: &[u8],
    maxoff: u16,
    root: u16,
    st: &mut Plan,
    processed: &mut [bool],
    htsv: &[Option<VacStatus>],
    tuples: &[Option<HeapTuple<&[u8]>>],
    mark_unused_now: bool,
) -> Result<()> {
    let rootlp = page::item_id(p, root);
    let mut off = root;
    let mut prior_xmax: TransactionId = 0;
    let mut chain: Vec<u16> = Vec::new();
    let mut ndeadchain = 0;
    let mut complete = true; // fell out of the loop, not `goto process_chain`
    loop {
        if off < 1 || off > maxoff || processed[off as usize] {
            break;
        }
        let lp = page::item_id(p, off);
        if lp.flags == LP_REDIRECT {
            if !chain.is_empty() {
                break;
            }
            chain.push(off);
            off = rootlp.off;
            continue;
        }
        if lp.flags != LP_NORMAL {
            break;
        }
        let Some(t) = tuples[off as usize].as_ref() else {
            break;
        };
        if prior_xmax != 0 && xmin_of(t) != prior_xmax {
            break;
        }
        chain.push(off);
        match htsv[off as usize].unwrap() {
            VacStatus::Dead => {
                ndeadchain = chain.len();
                advance_horizon(c, t, &mut st.latest_xid_removed)?;
            }
            VacStatus::RecentlyDead => {}
            _ => {
                complete = false;
                break;
            }
        }
        if !hot_updated(c, t)? {
            complete = false;
            break;
        }
        off = t.ctid.1;
        prior_xmax = heap::update_xid(t, c)?;
    }
    let record_dead_or_unused =
        |st: &mut Plan, processed: &mut [bool], o: u16, was_normal: bool| {
            processed[o as usize] = true;
            if mark_unused_now {
                st.nowunused.push(o);
            } else {
                st.nowdead.push(o);
                st.deadoffsets.push(o);
            }
            if was_normal {
                st.ndeleted += 1;
            }
        };
    if complete && rootlp.flags == LP_REDIRECT && chain.len() < 2 {
        record_dead_or_unused(st, processed, root, false);
        return Ok(());
    }
    let unused = |st: &mut Plan, processed: &mut [bool], o: u16| {
        processed[o as usize] = true;
        st.nowunused.push(o);
        st.ndeleted += 1;
    };
    if ndeadchain == 0 {
        let mut i = 0;
        if rootlp.flags == LP_REDIRECT {
            processed[root as usize] = true;
            i = 1;
        }
        for &o in &chain[i..] {
            processed[o as usize] = true;
            let t = tuples[o as usize].as_ref().unwrap();
            unchanged_normal(c, st, t, htsv[o as usize].unwrap(), 0)?;
        }
    } else if ndeadchain == chain.len() {
        record_dead_or_unused(st, processed, root, rootlp.flags == LP_NORMAL);
        for &o in &chain[1..] {
            unused(st, processed, o);
        }
    } else {
        processed[root as usize] = true;
        st.redirected.push((root, chain[ndeadchain]));
        if rootlp.flags == LP_NORMAL {
            st.ndeleted += 1;
        }
        st.hastup = true;
        for &o in &chain[1..ndeadchain] {
            unused(st, processed, o);
        }
        for &o in &chain[ndeadchain..] {
            processed[o as usize] = true;
            let t = tuples[o as usize].as_ref().unwrap();
            unchanged_normal(c, st, t, htsv[o as usize].unwrap(), 0)?;
        }
    }
    Ok(())
}

/// `heap_page_prune_execute` on the primary.
fn execute(p: &mut [u8], st: &Plan, lp_truncate_only: bool) {
    for &(from, to) in &st.redirected {
        page::set_line_pointer(p, from, LP_REDIRECT, to);
    }
    for &o in &st.nowdead {
        page::set_line_pointer(p, o, LP_DEAD, 0);
    }
    for &o in &st.nowunused {
        page::set_line_pointer(p, o, LP_UNUSED, 0);
    }
    if lp_truncate_only {
        page::truncate_line_pointers(p);
    } else {
        page::repair_fragmentation(p);
    }
}

/// The hint bits checking each tuple sets (`HeapTupleSatisfiesVacuum`'s
/// `SetHintBits`), through [`crate::bufmgr::Buffers::hint_held`]: whether
/// it logged the page (`FPI_FOR_HINT`). The page is left locked.
pub(crate) fn set_hints(
    pool: &mut crate::bufmgr::Pool,
    c: &Cluster,
    rel: RelFileLocator,
    blk: u32,
) -> Result<bool> {
    let p = pool.lock_page(&c.smgr, rel, Fork::Main, blk)?;
    let mut sets = Vec::new();
    for off in 1..=page::max_offset(&p[..]) {
        let lp = page::item_id(&p[..], off);
        let (s, l) = (lp.off as usize, lp.len as usize);
        if lp.flags != LP_NORMAL || s + l > BLCKSZ || l < heap::HEADER_LEN {
            continue;
        }
        let t = HeapTuple::parse_ref(&p[s..s + l], (blk, off), lp.off)?;
        let bits = heap::durable_hints(c, &t, heap::vacuum_hints(&t, c)?);
        if bits & !t.infomask != 0 {
            sets.push((s, bits));
        }
    }
    if sets.is_empty() {
        return Ok(false);
    }
    c.buffers.hint_held(pool, rel, Fork::Main, blk, true, |p| {
        for &(s, bits) in &sets {
            let m = u16::from_le_bytes([p[s + 20], p[s + 21]]);
            p[s + 20..s + 22].copy_from_slice(&(m | bits).to_le_bytes());
        }
        true
    })
}

/// `log_heap_prune_and_freeze` (no freeze plans).
#[allow(clippy::too_many_arguments)]
fn log_prune(
    pool: &mut crate::bufmgr::Pool,
    c: &Cluster,
    rel: RelFileLocator,
    blk: u32,
    vm_blk: Option<u32>,
    vmflags: u8,
    conflict_xid: TransactionId,
    cleanup_lock: bool,
    info: u8,
    frozen: &[Freeze],
    redirected: &[(u16, u16)],
    dead: &[u16],
    unused: &[u16],
    xid: TransactionId,
) -> Result<()> {
    let do_prune = !redirected.is_empty() || !dead.is_empty() || !unused.is_empty();
    let do_set_vm = vmflags != 0;
    let lsn = page::header(pool.lock_page(&c.smgr, rel, Fork::Main, blk)?).lsn;
    let mut regflags = xlog::REGBUF_STANDARD;
    if lsn == 0 {
        regflags |= xlog::REGBUF_FORCE_IMAGE;
    } else if !do_prune && frozen.is_empty() && (!do_set_vm || !c.checksums()) {
        regflags |= xlog::REGBUF_NO_IMAGE;
    }
    let mut r = Record::new(xlog::RM_HEAP2_ID, info, xid);
    let mut flags = 0u16;
    {
        let d = r.block(0, rel, Fork::Main, blk, regflags);
        // heap_log_freeze_plan: tuples with the same changes share a plan
        let mut frz = frozen.to_vec();
        frz.sort_unstable_by_key(|&(off, xmax, im2, im)| (xmax, im2, im, off));
        let plans: Vec<&[Freeze]> = frz
            .chunk_by(|a, b| (a.1, a.2, a.3) == (b.1, b.2, b.3))
            .collect();
        if !plans.is_empty() {
            flags |= XLHP_HAS_FREEZE_PLANS;
            d.u16(plans.len() as u16).u16(0);
            for pl in &plans {
                let (_, xmax, im2, im) = pl[0];
                d.u32(xmax)
                    .u16(im2)
                    .u16(im)
                    .u8(0)
                    .u8(0)
                    .u16(pl.len() as u16);
            }
        }
        if !redirected.is_empty() {
            flags |= XLHP_HAS_REDIRECTIONS;
            d.u16(redirected.len() as u16);
            for &(a, b) in redirected {
                d.u16(a).u16(b);
            }
        }
        if !dead.is_empty() {
            flags |= XLHP_HAS_DEAD_ITEMS;
            d.u16(dead.len() as u16);
            for &o in dead {
                d.u16(o);
            }
        }
        if !unused.is_empty() {
            flags |= XLHP_HAS_NOW_UNUSED_ITEMS;
            d.u16(unused.len() as u16);
            for &o in unused {
                d.u16(o);
            }
        }
        for &(off, ..) in &frz {
            d.u16(off);
        }
    }
    if let Some(v) = vm_blk {
        r.block(1, rel, Fork::Vm, v, 0);
    }
    if vmflags & VM_ALL_VISIBLE != 0 {
        flags |= XLHP_VM_ALL_VISIBLE;
        if vmflags & VM_ALL_FROZEN != 0 {
            flags |= XLHP_VM_ALL_FROZEN;
        }
    }
    if conflict_xid != 0 {
        flags |= XLHP_HAS_CONFLICT_HORIZON;
    }
    if cleanup_lock {
        flags |= XLHP_CLEANUP_LOCK;
    }
    r.main.u16(flags);
    if conflict_xid != 0 {
        r.main.u32(conflict_xid);
    }
    c.buffers.log(pool, &r).map(drop)
}

/// `PruneFreezeParams`: the removal horizon (`vistest` / `OldestXmin`),
/// the cutoffs and `NewRelfrozenXid`/`NewRelminMxid` if freezing
/// (`HEAP_PAGE_PRUNE_FREEZE`), the other options, the record
/// (`PruneReason`) and our xid for it.
struct PruneParams {
    horizon: TransactionId,
    freeze: Option<(Cutoffs, (TransactionId, u32))>,
    mark_unused_now: bool,
    set_vm: bool,
    reason: u8,
    xid: TransactionId,
}

/// `heap_page_prune_and_freeze` past the fast path, on block `blk` whose
/// map bits are `old_vmbits`: sets the hints, prunes, freezes, sets the
/// map and logs it all; the plan it went by (`set_all_visible`: the page
/// was newly set all-visible).
fn prune_and_freeze(
    pool: &mut crate::bufmgr::Pool,
    c: &Cluster,
    rel: RelFileLocator,
    blk: u32,
    pp: &PruneParams,
    old_vmbits: u8,
) -> Result<Plan> {
    let hint_fpi = set_hints(pool, c, rel, blk)?;
    let p = pool.lock_page(&c.smgr, rel, Fork::Main, blk)?;
    let mut st = plan(c, &p[..], blk, pp.horizon, pp.freeze, pp.mark_unused_now)?;
    st.set_all_visible &= pp.set_vm;
    st.set_all_frozen &= st.set_all_visible;
    if st.set_all_visible
        && is_normal(st.newest_live_xid)
        && !xid_precedes(st.newest_live_xid, pp.horizon)
    {
        st.set_all_visible = false;
        st.set_all_frozen = false;
    }
    let do_prune = !st.redirected.is_empty() || !st.nowdead.is_empty() || !st.nowunused.is_empty();
    let h = page::header(&p[..]);
    let do_hint_prune = h.prune_xid != st.new_prune_xid || h.flags & PD_PAGE_FULL != 0;
    // heap_page_will_freeze: required, or opportunistic if the page
    // would be all-frozen and gets an image anyway
    let mut do_freeze = st.freeze_required;
    if !do_freeze
        && st.set_all_frozen
        && !st.frozen.is_empty()
        && pool.needs_wal(&c.smgr, rel, Fork::Main)
    {
        let backup = h.lsn <= c.buffers.with_wal(true, |w, _| Ok(w.redo))?;
        do_freeze =
            hint_fpi || do_prune && backup || !do_prune && do_hint_prune && c.checksums() && backup;
    }
    if !do_freeze {
        if !st.frozen.is_empty() {
            st.set_all_frozen = false;
        }
        st.frozen.clear();
    }
    if !st.deadoffsets.is_empty() {
        st.set_all_visible = false;
        st.set_all_frozen = false;
    }
    // heap_page_will_set_vm. ponytail: an on-access prune that only sets
    // the map doesn't check for a dirty page needing an image
    // (BufferIsDirty && XLogCheckBufferNeedsBackup): we don't track dirty.
    let mut new_vmbits = 0;
    if st.set_all_visible {
        new_vmbits = VM_ALL_VISIBLE | if st.set_all_frozen { VM_ALL_FROZEN } else { 0 };
        if new_vmbits == old_vmbits {
            new_vmbits = 0;
        }
    }
    let do_set_vm = new_vmbits != 0;
    let mut conflict_xid = if do_set_vm { st.newest_live_xid } else { 0 };
    if do_freeze && follows(st.freeze_conflict, conflict_xid) {
        conflict_xid = st.freeze_conflict;
    }
    if do_prune && follows(st.latest_xid_removed, conflict_xid) {
        conflict_xid = st.latest_xid_removed;
    }
    let hint_prune = |p: &mut [u8; BLCKSZ]| {
        p[20..24].copy_from_slice(&st.new_prune_xid.to_le_bytes());
        let f = page::header(&p[..]).flags;
        page::set_flags(&mut p[..], f & !PD_PAGE_FULL);
        true
    };
    if do_hint_prune && !(do_prune || do_freeze || do_set_vm) {
        // only a hint: MarkBufferDirtyHint
        (c.buffers).hint_held(pool, rel, Fork::Main, blk, true, hint_prune)?;
    }
    if do_prune || do_freeze || do_set_vm {
        // in place: log_prune's record covers it
        let p = pool.held_mut(&c.smgr, rel, Fork::Main, blk)?;
        if do_hint_prune {
            hint_prune(p);
        }
        if do_prune {
            execute(&mut p[..], &st, false);
        }
        // heap_freeze_prepared_tuples
        for &(off, xmax, im2, im) in &st.frozen {
            let s = page::item_id(&p[..], off).off as usize;
            p[s + 4..s + 8].copy_from_slice(&xmax.to_le_bytes());
            p[s + 18..s + 20].copy_from_slice(&im2.to_le_bytes());
            p[s + 20..s + 22].copy_from_slice(&im.to_le_bytes());
        }
        let mut vm = None;
        if do_set_vm {
            let f = page::header(&p[..]).flags;
            page::set_flags(&mut p[..], f | PD_ALL_VISIBLE);
            p[20..24].fill(0);
            vm = Some(vm_set(pool, c, rel, blk, new_vmbits)?);
        }
        log_prune(
            pool,
            c,
            rel,
            blk,
            vm,
            new_vmbits,
            conflict_xid,
            do_prune,
            pp.reason,
            &st.frozen,
            &st.redirected,
            &st.nowdead,
            &st.nowunused,
            pp.xid,
        )?;
    } else {
        // (VACUUM's page, taken with a copy: nothing to log)
        pool.skip_wal(rel, Fork::Main, blk);
    }
    st.set_all_visible = do_set_vm && old_vmbits & VM_ALL_VISIBLE == 0;
    Ok(st)
}

/// `prune_freeze_fast_path`'s "clear any stale prune hint" (a hint:
/// `MarkBufferDirtyHint`).
fn clear_prune_hint(
    pool: &mut crate::bufmgr::Pool,
    c: &Cluster,
    rel: RelFileLocator,
    blk: u32,
) -> Result<bool> {
    (c.buffers).hint_held(pool, rel, Fork::Main, blk, true, |p| {
        let had = page::header(&p[..]).prune_xid != 0;
        p[20..24].fill(0);
        had
    })
}

/// How a scan prunes the pages it reads (`heap_page_prune_opt`'s
/// arguments): the free space under which a page is worth it
/// (`RelationGetTargetPageFreeSpace`), whether the query leaves the
/// relation alone (`SO_HINT_REL_READ_ONLY`: the page may be set
/// all-visible), and the scanning transaction's xid (0: none) for the
/// record and its top xid for a temporary relation's horizon.
#[derive(Clone, Copy, Debug)]
pub struct PruneOpt {
    pub target_free: usize,
    pub read_only: bool,
    pub xid: TransactionId,
    pub top_xid: TransactionId,
}

/// `heap_page_prune_opt`'s quick test on a copy of the page: it has a
/// prune hint older than the horizon and is full or short of free space.
pub fn prune_wanted(c: &Cluster, rel: RelFileLocator, p: &[u8], o: &PruneOpt) -> bool {
    // (the horizon, which takes a lock, last)
    prune_wanted_page(p, o).is_some_and(|x| xid_precedes(x, c.removable_horizon(rel, o.top_xid)))
}

/// [`prune_wanted`]'s test of the page alone: its `pd_prune_xid` if the
/// page is worth pruning once that is older than the horizon.
pub(crate) fn prune_wanted_page(p: &[u8], o: &PruneOpt) -> Option<TransactionId> {
    if page::is_new(p) {
        return None;
    }
    let h = page::header(p);
    let minfree = o.target_free.max(BLCKSZ / 10);
    (h.prune_xid != 0 && (h.flags & PD_PAGE_FULL != 0 || page::heap_free_space(p) < minfree))
        .then_some(h.prune_xid)
}

/// `heap_page_prune_opt` (pruneheap.c) of block `blk`, as a scan calls it
/// on reaching a page: prune and repair fragmentation if
/// [`prune_wanted`]; a read-only scan may set the page all-visible (no
/// freezing, `PRUNE_ON_ACCESS` record), and then records its free space.
/// (No cleanup lock to wait for: the pool lock is it, and scans read
/// copies.) `None` if the page wasn't [`prune_wanted`], else the number
/// of dead tuples removed for good (for `n_dead_tup`).
pub fn prune_opt(c: &Cluster, rel: RelFileLocator, blk: u32, o: &PruneOpt) -> Result<Option<u64>> {
    prune_opt_ours(c, rel, blk, o, 0)
}

/// [`prune_opt`]; `ours`: the pins of ours on the block, which don't
/// count against the cleanup lock.
pub(crate) fn prune_opt_ours(
    c: &Cluster,
    rel: RelFileLocator,
    blk: u32,
    o: &PruneOpt,
    ours: u32,
) -> Result<Option<u64>> {
    // a hot standby doesn't prune (RecoveryInProgress)
    if c.in_recovery() || blk >= c.buffers.nblocks(&c.smgr, rel, Fork::Main)? {
        return Ok(None);
    }
    // The quick test without the writer lock or a page copy (the horizon,
    // which takes a lock, outside the frame's), again under the lock.
    let prune_xid = c
        .buffers
        .read_with(&c.io, &c.smgr, rel, Fork::Main, blk, |p| {
            prune_wanted_page(p, o)
        })?;
    prune_opt_then(c, rel, blk, o, prune_xid, ours)
}

/// [`prune_opt`] of the block `pin` holds, as an index scan calls it
/// (`heapam_index_fetch_tuple`, with the block pinned): the quick test
/// reads the pinned frame in place.
pub(crate) fn prune_opt_pinned(
    c: &Cluster,
    pin: &crate::BufPin,
    o: &PruneOpt,
) -> Result<Option<u64>> {
    let (rel, blk) = (pin.rel, pin.blk);
    let quick = |i| (c.buffers).read_frame(i, rel, Fork::Main, blk, |p| prune_wanted_page(p, o));
    if c.in_recovery() {
        return Ok(None);
    }
    match pin.frame.and_then(quick) {
        Some(prune_xid) => prune_opt_then(c, rel, blk, o, prune_xid, 1),
        None => prune_opt_ours(c, rel, blk, o, 1),
    }
}

/// [`prune_opt`] once the quick test on the page gave `prune_xid`; `ours`:
/// the pins of ours on the block.
fn prune_opt_then(
    c: &Cluster,
    rel: RelFileLocator,
    blk: u32,
    o: &PruneOpt,
    prune_xid: Option<TransactionId>,
    ours: u32,
) -> Result<Option<u64>> {
    const XLOG_HEAP2_PRUNE_ON_ACCESS: u8 = 0x10;
    if !prune_xid.is_some_and(|x| xid_precedes(x, c.removable_horizon(rel, o.top_xid))) {
        return Ok(None);
    }
    let mut copy = Box::new([0u8; BLCKSZ]);
    let mut pool = c.buffers.write(&c.io);
    pool.get(&c.smgr, c.checksums(), rel, Fork::Main, blk, &mut copy)?;
    if !prune_wanted(c, rel, &copy[..], o) {
        return Ok(None);
    }
    // visibilitymap_pin: extends the map (vm_extend's smgr invalidation
    // makes the next insert ask the FSM)
    vm_pin(&mut pool, c, rel, blk)?;
    // ConditionalLockBufferForCleanup: someone else has it pinned
    if c.pinned(rel, blk, ours) {
        return Ok(Some(0));
    }
    let horizon = c.removable_horizon(rel, o.top_xid);
    let old_vmbits = pool_vm_status(&mut pool, c, rel, blk)?;
    if old_vmbits & VM_ALL_VISIBLE != 0 {
        // prune_freeze_fast_path: clear the stale hint
        clear_prune_hint(&mut pool, c, rel, blk)?;
        return Ok(Some(0));
    }
    let pp = PruneParams {
        horizon,
        freeze: None,
        mark_unused_now: false,
        set_vm: o.read_only,
        reason: XLOG_HEAP2_PRUNE_ON_ACCESS,
        xid: o.xid,
    };
    let st = prune_and_freeze(&mut pool, c, rel, blk, &pp, old_vmbits)?;
    if st.set_all_visible {
        let free = page::heap_free_space(pool.lock_page(&c.smgr, rel, Fork::Main, blk)?);
        crate::freespace::record(&mut pool, c, rel, blk, free)?;
    }
    // (pgstat_update_heap_dead_tuples: the items gone for good)
    Ok(Some(st.ndeleted.saturating_sub(st.nowdead.len() as u64)))
}

/// `visibilitymap_pin`'s `vm_readbuf(extend)`: the map covers `blk`.
fn vm_pin(
    pool: &mut crate::bufmgr::Pool,
    c: &Cluster,
    rel: RelFileLocator,
    blk: u32,
) -> Result<()> {
    let map_blk = blk / VM_PER_PAGE;
    let n = pool.nblocks(&c.smgr, rel, Fork::Vm)?;
    if map_blk >= n {
        for _ in n..=map_blk {
            let (b, _) = pool.extend(&c.smgr, rel, Fork::Vm, |_| {})?;
            pool.unlock_unlogged(rel, Fork::Vm, b);
        }
        c.forget_target_block(rel);
    }
    Ok(())
}

/// `heap_vacuum_rel` up to the index cleanup: both heap passes, with
/// `bulk_delete` called on the dead TIDs (if any, and not bypassed)
/// before the second. Runs in `x`, whose own snapshot doesn't hold back
/// the horizon.
pub fn vacuum_heap(
    x: &Transaction,
    rel: RelFileLocator,
    params: &Params,
    bulk_delete: &mut dyn FnMut(&std::collections::HashSet<Tid>) -> Result<()>,
) -> Result<Outcome> {
    let c = x.cluster();
    // vacuum_get_cutoffs: GetOldestNonRemovableTransactionId(rel)
    let oldest = c.oldest_nonremovable(Some(rel), Some(x));
    let (cutoffs, aggressive, warnings) = get_cutoffs(c, params, oldest);
    warnings.into_iter().for_each(|w| x.notice(w));
    let aggressive = aggressive || params.disable_page_skipping;
    // NewRelfrozenXid / NewRelminMxid
    let mut new_rel = (cutoffs.oldest_xmin, cutoffs.oldest_mxact);
    let mut skippedallvis = false;
    let xid = x.xid_if_any().unwrap_or(0);
    let rel_pages = c.buffers.nblocks(&c.smgr, rel, Fork::Main)?;
    let mut out = Outcome {
        rel_pages,
        ..Outcome::default()
    };
    let (mut do_index_vacuuming, mut do_index_cleanup) = (true, true);
    let consider_bypass = params.index_cleanup.is_none();
    if params.index_cleanup == Some(false) {
        do_index_vacuuming = false;
        do_index_cleanup = false;
    }
    // lazy_check_wraparound_failsafe
    out.failsafe = failsafe_check(c, &cutoffs, params);
    if out.failsafe {
        do_index_vacuuming = false;
        do_index_cleanup = false;
    }
    let skipwithvm = !params.disable_page_skipping;
    let mark_unused_now = params.nindexes == 0;
    let mut dead: BTreeMap<u32, Vec<u16>> = BTreeMap::new();
    let (mut scanned_new, mut live, mut recently_dead) = (0u32, 0f64, 0f64);
    let mut lpdead_item_pages = 0u32;
    let mut next_unskippable: Option<u32> = None;
    let mut blk = 0u32;
    while blk < rel_pages {
        x.vacuum_delay_point(true)?;
        // heap_vac_scan_next_block / find_next_unskippable_block
        if next_unskippable.is_none_or(|n| blk > n) {
            let mut n = next_unskippable.map_or(0, |n| n + 1).max(blk);
            let mut skipsallvis = false;
            {
                let pool = c.buffers.share(&c.io);
                loop {
                    let bits = vm_status(&pool, c, rel, n);
                    if bits & VM_ALL_VISIBLE == 0 || n == rel_pages - 1 || !skipwithvm {
                        break;
                    }
                    if bits & VM_ALL_FROZEN != 0 {
                        n += 1;
                        continue;
                    }
                    if aggressive {
                        break;
                    }
                    skipsallvis = true;
                    n += 1;
                }
            }
            if n - blk >= SKIP_PAGES_THRESHOLD {
                blk = n;
                skippedallvis |= skipsallvis;
            }
            next_unskippable = Some(n);
        }
        out.scanned_pages += 1;
        // one heap page (then its map page, one FSM page at a time) per
        // pool, as lazy_scan_heap holds one buffer
        let mut pool = c.buffers.write(&c.io);
        let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, blk)?;
        // lazy_scan_new_or_empty
        if page::is_new(&p[..]) {
            pool.skip_wal(rel, Fork::Main, blk);
            scanned_new += 1;
            if crate::freespace::recorded(&mut pool, c, rel, blk)? == 0 {
                crate::freespace::record(&mut pool, c, rel, blk, BLCKSZ - page::HEADER_SIZE)?;
            }
            blk += 1;
            continue;
        }
        if page_is_empty(&p[..]) {
            if page::header(&p[..]).flags & PD_ALL_VISIBLE == 0 {
                let f = page::header(&p[..]).flags;
                page::set_flags(&mut p[..], f | PD_ALL_VISIBLE);
                p[20..24].fill(0);
                let bits = VM_ALL_VISIBLE | VM_ALL_FROZEN;
                let vm = vm_set(&mut pool, c, rel, blk, bits)?;
                log_prune(
                    &mut pool,
                    c,
                    rel,
                    blk,
                    Some(vm),
                    bits,
                    0,
                    false,
                    XLOG_HEAP2_PRUNE_VACUUM_SCAN,
                    &[],
                    &[],
                    &[],
                    &[],
                    xid,
                )?;
                out.vm_new_visible += 1;
                out.vm_new_visible_frozen += 1;
            }
            let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, blk)?;
            let free = page::heap_free_space(&p[..]);
            crate::freespace::record(&mut pool, c, rel, blk, free)?;
            blk += 1;
            continue;
        }
        // lazy_scan_prune
        let old_vmbits = pool_vm_status(&mut pool, c, rel, blk)?;
        let mut has_lpdead = false;
        if skipwithvm && old_vmbits & VM_ALL_FROZEN != 0 {
            // prune_freeze_fast_path
            pool.skip_wal(rel, Fork::Main, blk);
            clear_prune_hint(&mut pool, c, rel, blk)?;
            let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, blk)?;
            for off in 1..=page::max_offset(&p[..]) {
                let lp = page::item_id(&p[..], off);
                if lp.flags != LP_UNUSED {
                    out.nonempty_pages = blk + 1;
                }
                if lp.flags == LP_NORMAL {
                    live += 1.0;
                }
            }
            pool.skip_wal(rel, Fork::Main, blk);
        } else {
            let st = prune_and_freeze(
                &mut pool,
                c,
                rel,
                blk,
                &PruneParams {
                    horizon: oldest,
                    freeze: Some((cutoffs, new_rel)),
                    mark_unused_now,
                    set_vm: true,
                    reason: XLOG_HEAP2_PRUNE_VACUUM_SCAN,
                    xid,
                },
                old_vmbits,
            )?;
            // (prune_freeze's trackers: frozen or not)
            new_rel = if st.frozen.is_empty() {
                st.nofreeze_rel
            } else {
                st.freeze_rel
            };
            out.tuples_deleted += st.ndeleted;
            out.lpdead_items += st.deadoffsets.len() as u64;
            if !st.frozen.is_empty() {
                out.frozen_pages += 1;
                out.tuples_frozen += st.frozen.len() as u64;
            }
            if st.set_all_visible {
                out.vm_new_visible += 1;
                out.vm_new_visible_frozen += u32::from(st.set_all_frozen);
            } else if st.set_all_frozen
                && old_vmbits & VM_ALL_VISIBLE != 0
                && old_vmbits & VM_ALL_FROZEN == 0
            {
                out.vm_new_frozen += 1;
            }
            live += st.live_tuples as f64;
            recently_dead += st.recently_dead as f64;
            if st.hastup {
                out.nonempty_pages = blk + 1;
            }
            if !st.deadoffsets.is_empty() {
                lpdead_item_pages += 1;
                has_lpdead = true;
                let mut d = st.deadoffsets.clone();
                d.sort_unstable();
                dead.insert(blk, d);
            }
        }
        if params.nindexes == 0 || !do_index_vacuuming || !has_lpdead {
            let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, blk)?;
            let free = page::heap_free_space(&p[..]);
            crate::freespace::record(&mut pool, c, rel, blk, free)?;
        }
        blk += 1;
    }
    // vac_estimate_reltuples
    out.new_live_tuples =
        estimate_reltuples(params, rel_pages, out.scanned_pages, scanned_new, live);
    out.new_rel_tuples = out.new_live_tuples.max(0.0) + recently_dead;
    // lazy_vacuum
    if !dead.is_empty() && params.nindexes > 0 {
        let bypass = consider_bypass
            && rel_pages > 0
            && (lpdead_item_pages as f64) < rel_pages as f64 * BYPASS_THRESHOLD_PAGES;
        // (bypassed: the LP_DEAD items stay for the next VACUUM)
        if !bypass && do_index_vacuuming {
            let tids: std::collections::HashSet<Tid> = (dead.iter())
                .flat_map(|(&b, offs)| offs.iter().map(move |&o| (b, o)))
                .collect();
            bulk_delete(&tids)?;
            out.index_scans += 1;
            let (v, f) = vacuum_heap_pass2(c, rel, &dead, oldest, xid)?;
            out.vm_new_visible += v;
            out.vm_new_visible_frozen += f;
        }
    }
    {
        let mut pool = c.buffers.write(&c.io);
        crate::freespace::vacuum_range(&mut pool, c, rel, 0, rel_pages)?;
    }
    out.do_index_cleanup = params.nindexes > 0 && do_index_cleanup;
    out.recently_dead_tuples = recently_dead as u64;
    out.oldest_xmin = cutoffs.oldest_xmin;
    out.aggressive = aggressive;
    out.lpdead_item_pages = lpdead_item_pages;
    out.do_index_vacuuming = do_index_vacuuming;
    // (heap_vacuum_rel: a skipped all-visible range may hide older xids)
    if !skippedallvis {
        (out.new_frozen_xid, out.new_min_mxid) = new_rel;
    }
    c.forget_target_block(rel);
    Ok(out)
}

/// `vac_estimate_reltuples`.
fn estimate_reltuples(p: &Params, total: u32, scanned: u32, scanned_new: u32, tuples: f64) -> f64 {
    if scanned >= total {
        return tuples;
    }
    let sampled = (scanned - scanned_new) as f64;
    let sampleable = (total - scanned_new) as f64;
    if p.old_rel_tuples < 0.0 || p.old_rel_pages == 0 {
        if sampled <= 1.0 || sampled < sampleable * 0.02 {
            return -1.0;
        }
        return ((tuples / sampled) * sampleable + 0.5).floor();
    }
    if p.old_rel_pages == total && (sampled <= 1.0 || sampled < sampleable * 0.02) {
        return p.old_rel_tuples;
    }
    let density = p.old_rel_tuples / p.old_rel_pages as f64;
    (density * (sampleable - sampled) + tuples + 0.5).floor()
}

/// `lazy_vacuum_heap_rel` / `lazy_vacuum_heap_page`: the dead items
/// become unused, the page maybe all-visible, its free space recorded.
/// Returns how many pages became all-visible (and all-frozen).
fn vacuum_heap_pass2(
    c: &Cluster,
    rel: RelFileLocator,
    dead: &BTreeMap<u32, Vec<u16>>,
    oldest: TransactionId,
    xid: TransactionId,
) -> Result<(u32, u32)> {
    let mut set = (0, 0);
    for (&blk, offs) in dead {
        let mut pool = c.buffers.write(&c.io);
        pool.note_tids_recycled();
        let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, blk)?;
        let (all_visible, all_frozen, newest) = would_be_all_visible(c, &p[..], blk, offs, oldest)?;
        for &o in offs {
            page::set_line_pointer(&mut p[..], o, LP_UNUSED, 0);
        }
        page::truncate_line_pointers(&mut p[..]);
        let mut vmflags = 0;
        let mut vm = None;
        let mut conflict = 0;
        if all_visible {
            vmflags = VM_ALL_VISIBLE | if all_frozen { VM_ALL_FROZEN } else { 0 };
            let f = page::header(&p[..]).flags;
            page::set_flags(&mut p[..], f | PD_ALL_VISIBLE);
            p[20..24].fill(0);
            vm = Some(vm_set(&mut pool, c, rel, blk, vmflags)?);
            conflict = newest;
            set.0 += 1;
            set.1 += u32::from(all_frozen);
        }
        log_prune(
            &mut pool,
            c,
            rel,
            blk,
            vm,
            vmflags,
            conflict,
            false,
            XLOG_HEAP2_PRUNE_VACUUM_CLEANUP,
            &[],
            &[],
            &[],
            offs,
            xid,
        )?;
        let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, blk)?;
        let free = page::heap_free_space(&p[..]);
        crate::freespace::record(&mut pool, c, rel, blk, free)?;
    }
    Ok(set)
}

/// `heap_page_would_be_all_visible`: all-visible (and all-frozen) once
/// `deadoffsets` are gone, and the newest live xmin.
fn would_be_all_visible(
    c: &Cluster,
    p: &[u8],
    blk: u32,
    deadoffsets: &[u16],
    oldest: TransactionId,
) -> Result<(bool, bool, TransactionId)> {
    let (mut all_frozen, mut newest) = (true, 0);
    for off in 1..=page::max_offset(p) {
        let lp = page::item_id(p, off);
        if lp.flags == LP_UNUSED || lp.flags == LP_REDIRECT || deadoffsets.contains(&off) {
            continue;
        }
        if lp.flags == LP_DEAD {
            return Ok((false, false, 0));
        }
        let (s, l) = (lp.off as usize, lp.len as usize);
        let t = HeapTuple::parse_ref(&p[s..s + l], (blk, off), lp.off)?;
        if heap::satisfies_vacuum(&t, c, oldest)? != VacStatus::Live {
            return Ok((false, false, 0));
        }
        let xmin = xmin_of(&t);
        if is_normal(xmin) && !xid_precedes(xmin, oldest) {
            return Ok((false, false, 0));
        }
        if is_normal(xmin) && follows(xmin, newest) {
            newest = xmin;
        }
        // heap_tuple_needs_eventual_freeze
        let needs = is_normal(xmin)
            || if t.infomask & HEAP_XMAX_IS_MULTI != 0 {
                t.xmax != 0
            } else {
                is_normal(t.xmax)
            };
        if needs {
            all_frozen = false;
        }
    }
    Ok((true, all_frozen, newest))
}

/// `should_attempt_truncation`.
pub fn should_truncate(out: &Outcome) -> bool {
    let freeable = out.rel_pages - out.nonempty_pages.min(out.rel_pages);
    freeable > 0
        && (freeable >= REL_TRUNCATE_MINIMUM || freeable >= out.rel_pages / REL_TRUNCATE_FRACTION)
}

/// `lazy_truncate_heap` (the caller holds AccessExclusiveLock):
/// `count_nondeletable_pages`, then `RelationTruncate`. The new length.
pub fn truncate(x: &Transaction, rel: RelFileLocator, out: &Outcome) -> Result<u32> {
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    let orig = out.rel_pages;
    if pool.nblocks(&c.smgr, rel, Fork::Main)? != orig {
        return Ok(orig);
    }
    // count_nondeletable_pages
    let mut new = out.nonempty_pages;
    let mut buf = Box::new([0u8; BLCKSZ]);
    for blk in (out.nonempty_pages..orig).rev() {
        pool.get(&c.smgr, c.checksums(), rel, Fork::Main, blk, &mut buf)?;
        if page::is_new(&buf[..]) || page_is_empty(&buf[..]) {
            continue;
        }
        if (1..=page::max_offset(&buf[..])).any(|o| page::item_id(&buf[..], o).flags != LP_UNUSED) {
            new = blk + 1;
            break;
        }
    }
    if new >= orig {
        return Ok(orig);
    }
    relation_truncate(x, &mut pool, rel, new)?;
    c.forget_target_block(rel);
    Ok(new)
}

/// `RelationTruncate` to `nblocks`: FSM and VM tails cleared (their last
/// kept pages logged as images with checksums on), `XLOG_SMGR_TRUNCATE`
/// flushed, the forks cut, the FSM's upper levels fixed.
fn relation_truncate(
    x: &Transaction,
    pool: &mut crate::bufmgr::PoolGuard,
    rel: RelFileLocator,
    nblocks: u32,
) -> Result<()> {
    let c = x.cluster();
    let fsm_blocks = crate::freespace::prepare_truncate(pool, c, rel, nblocks)?;
    let vm_blocks = vm_prepare_truncate(pool, c, rel, nblocks)?;
    // The images go first, as stock's critical sections log them before
    // the truncation record.
    pool.log_touched()?;
    if pool.needs_wal(&c.smgr, rel, Fork::Main) {
        let mut r = Record::new(
            xlog::RM_SMGR_ID,
            0x20 | xlog::XLR_SPECIAL_REL_UPDATE,
            x.xid_if_any().unwrap_or(0),
        );
        r.main.u32(nblocks).locator(&rel).u32(7); // SMGR_TRUNCATE_ALL
        c.log(&r, true)?;
    }
    pool.truncate_to(&c.smgr, rel, Fork::Main, nblocks)?;
    if let Some(n) = fsm_blocks {
        pool.truncate_to(&c.smgr, rel, Fork::Fsm, n)?;
    }
    if let Some(n) = vm_blocks {
        pool.truncate_to(&c.smgr, rel, Fork::Vm, n)?;
    }
    if fsm_blocks.is_some() {
        crate::freespace::vacuum_range(pool, c, rel, nblocks, u32::MAX)?;
    }
    Ok(())
}

/// `visibilitymap_prepare_truncate`.
fn vm_prepare_truncate(
    pool: &mut crate::bufmgr::Pool,
    c: &Cluster,
    rel: RelFileLocator,
    nheap: u32,
) -> Result<Option<u32>> {
    let n = pool.nblocks(&c.smgr, rel, Fork::Vm)?;
    if n == 0 {
        return Ok(None);
    }
    let (blk, rest) = (nheap / VM_PER_PAGE, nheap % VM_PER_PAGE);
    if rest != 0 {
        if blk >= n {
            return Ok(None);
        }
        let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Vm, blk)?;
        let byte = page::HEADER_SIZE + rest as usize / 4;
        p[byte + 1..].fill(0);
        p[byte] &= ((1u16 << ((rest % 4) * 2)) - 1) as u8;
        if !c.checksums() {
            pool.skip_wal(rel, Fork::Vm, blk);
        }
        Ok(Some(blk + 1))
    } else if n <= blk {
        Ok(None)
    } else {
        Ok(Some(blk))
    }
}

/// contrib/pg_visibility `pg_truncate_visibility_map`: empty the VM fork
/// (logged as `XLOG_SMGR_TRUNCATE` with `SMGR_TRUNCATE_VM` when the
/// relation is WAL-logged).
// matches contrib/pg_visibility/pg_visibility.c pg_truncate_visibility_map
pub fn truncate_visibility_map(x: &Transaction, rel: RelFileLocator) -> Result<()> {
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    let blocks = vm_prepare_truncate(&mut pool, c, rel, 0)?;
    pool.log_touched()?;
    if pool.needs_wal(&c.smgr, rel, Fork::Main) {
        let mut r = Record::new(xlog::RM_SMGR_ID, 0x20 | xlog::XLR_SPECIAL_REL_UPDATE, 0);
        r.main.u32(0).locator(&rel).u32(2); // SMGR_TRUNCATE_VM
        c.log(&r, true)?;
    }
    if let Some(n) = blocks {
        pool.truncate_to(&c.smgr, rel, Fork::Vm, n)?;
    }
    Ok(())
}
