//! VACUUM of an SP-GiST index (src/backend/access/spgist/spgvacuum.c
//! `spgbulkdelete` / `spgvacuumcleanup`): every page in block order,
//! dead leaf tuples become DEAD/PLACEHOLDER tuples with chains relinked,
//! old redirects become placeholders and trailing placeholders go.
//!
//! A redirect is old once its XID precedes every running transaction and
//! snapshot (`GlobalVisTestIsRemovableXid`): no scan can still be on its
//! way there. ponytail: empty pages aren't put in a free space map.

use super::xlog::*;
use super::*;
use crate::xact::{Transaction, xid_precedes};
use crate::xlog::REGBUF_STANDARD;
use std::collections::HashSet;

fn p16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}

struct Bulk<'a, 'b> {
    r: Rel<'a>,
    dead: &'b dyn Fn(Tid) -> bool,
    pending: Vec<(Tid, bool)>,
    removed: f64,
    kept: f64,
    /// The oldest XID still running for someone (`GetOldestNonRemovableTransactionId`):
    /// redirects as old are removable, newer ones may be moves VACUUM has
    /// to follow (`myXmin`).
    horizon: u32,
}

impl Bulk<'_, '_> {
    /// `spgAddPendingTID`.
    fn add_pending(&mut self, tid: Tid) {
        if !self.pending.iter().any(|(t, _)| *t == tid) {
            self.pending.push((tid, false));
        }
    }

    fn log(&mut self, info: u8, main: Vec<u8>, blk: u32) -> Result<()> {
        let mut rec = self.r.record(info, main);
        Rel::block(&mut rec, self.r.ix, self.r.fork, 0, blk, REGBUF_STANDARD);
        self.r.commit(Some(rec))
    }

    /// `vacuumLeafPage`.
    #[allow(clippy::needless_range_loop)]
    fn leaf_page(&mut self, blk: u32, for_pending: bool) -> Result<()> {
        let p = *self.r.read(blk)?;
        let max = page::max_offset(&p[..]) as usize;
        let mut predecessor = vec![0u16; max + 2];
        let mut deletable = vec![false; max + 2];
        let mut n_deletable = 0;
        for i in 1..=max {
            let lt = item(&p[..], i as u16);
            match tupstate(lt) {
                LIVE => {
                    if (self.dead)(leaf_heap_tid(lt)) {
                        self.removed += 1.0;
                        deletable[i] = true;
                        n_deletable += 1;
                    } else if !for_pending {
                        self.kept += 1.0;
                    }
                    let next = leaf_next(lt) as usize;
                    if next != 0 {
                        if next > max || predecessor[next] != 0 {
                            return Err(error!(
                                sqlstate::INTERNAL_ERROR,
                                "inconsistent tuple chain links in page %u of index \"%s\"",
                                blk,
                                &self.r.ix.name
                            ));
                        }
                        predecessor[next] = i as u16;
                    }
                }
                // made by a transaction our snapshot may not see
                REDIRECT if !xid_precedes(dead_xid(lt), self.horizon) => {
                    self.add_pending(dead_pointer(lt));
                }
                _ => {}
            }
        }
        if n_deletable == 0 {
            return Ok(());
        }
        let (mut to_dead, mut to_ph, mut ms, mut md, mut cs, mut cd) =
            (vec![], vec![], vec![], vec![], vec![], vec![]);
        for i in 1..=max {
            let head = item(&p[..], i as u16);
            if tupstate(head) != LIVE || predecessor[i] != 0 {
                continue;
            }
            let mut intervening = false;
            let mut prev_live = if deletable[i] { 0 } else { i as u16 };
            let mut j = leaf_next(head);
            while j != 0 {
                let lt = item(&p[..], j);
                if tupstate(lt) != LIVE {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "unexpected SPGiST tuple state: %d",
                        tupstate(lt) as i32
                    ));
                }
                if deletable[j as usize] {
                    to_ph.push(j);
                    intervening = true;
                } else if prev_live == 0 {
                    ms.push(j);
                    md.push(i as u16);
                    prev_live = i as u16;
                    intervening = false;
                } else {
                    if intervening {
                        cs.push(prev_live);
                        cd.push(j);
                    }
                    prev_live = j;
                    intervening = false;
                }
                j = leaf_next(lt);
            }
            if prev_live == 0 {
                to_dead.push(i as u16);
            } else if intervening {
                cs.push(prev_live);
                cd.push(0);
            }
        }
        if n_deletable != to_dead.len() + to_ph.len() + ms.len() {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "inconsistent counts of deletable tuples"
            ));
        }
        let pg = self.r.page(blk)?;
        super::xlog::apply_vacuum_leaf(&mut pg[..], &to_dead, &to_ph, &ms, &md, &cs, &cd)?;
        let mut main = Vec::new();
        for n in [to_dead.len(), to_ph.len(), ms.len(), cs.len()] {
            p16(&mut main, n as u16);
        }
        main.extend_from_slice(&self.r.xid.to_le_bytes());
        main.extend_from_slice(&[0; 4]);
        for v in [&to_dead, &to_ph, &ms, &md, &cs, &cd] {
            for &o in v.iter() {
                p16(&mut main, o);
            }
        }
        self.log(XLOG_SPGIST_VACUUM_LEAF, main, blk)
    }

    /// `vacuumLeafRoot`.
    fn leaf_root(&mut self, blk: u32) -> Result<()> {
        let p = *self.r.read(blk)?;
        let mut to_delete = Vec::new();
        for i in 1..=page::max_offset(&p[..]) {
            let lt = item(&p[..], i);
            if tupstate(lt) != LIVE {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unexpected SPGiST tuple state: %d",
                    tupstate(lt) as i32
                ));
            }
            if (self.dead)(leaf_heap_tid(lt)) {
                self.removed += 1.0;
                to_delete.push(i);
            } else {
                self.kept += 1.0;
            }
        }
        if to_delete.is_empty() {
            return Ok(());
        }
        crate::hash::multi_delete(&mut self.r.page(blk)?[..], &to_delete);
        let mut main = Vec::new();
        p16(&mut main, to_delete.len() as u16);
        main.extend_from_slice(&[0; 2]);
        main.extend_from_slice(&self.r.xid.to_le_bytes());
        main.extend_from_slice(&[0; 4]);
        for &o in &to_delete {
            p16(&mut main, o);
        }
        self.log(XLOG_SPGIST_VACUUM_ROOT, main, blk)
    }

    /// `vacuumRedirectAndPlaceholder`.
    fn redirects(&mut self, blk: u32) -> Result<()> {
        let p = *self.r.read(blk)?;
        let max = page::max_offset(&p[..]);
        let mut nredir = n_redirection(&p[..]);
        let (mut first, mut has_non) = (0u16, false);
        let mut to_ph = Vec::new();
        let mut horizon = 0u32;
        let mut i = max;
        while i >= 1 && (nredir > 0 || !has_non) {
            let t = item(&p[..], i);
            let mut st = tupstate(t);
            if st == REDIRECT && (dead_xid(t) == 0 || xid_precedes(dead_xid(t), self.horizon)) {
                st = PLACEHOLDER;
                nredir -= 1;
                if horizon == 0 || horizon < dead_xid(t) {
                    horizon = dead_xid(t);
                }
                to_ph.push(i);
            }
            if st == PLACEHOLDER {
                if !has_non {
                    first = i;
                }
            } else {
                has_non = true;
            }
            i -= 1;
        }
        if to_ph.is_empty() && first == 0 {
            return Ok(());
        }
        super::xlog::apply_vacuum_redirect(&mut self.r.page(blk)?[..], &to_ph, first);
        let mut main = Vec::new();
        p16(&mut main, to_ph.len() as u16);
        p16(&mut main, first);
        main.extend_from_slice(&horizon.to_le_bytes());
        main.extend_from_slice(&[0; 2]);
        for &o in &to_ph {
            p16(&mut main, o);
        }
        self.log(XLOG_SPGIST_VACUUM_REDIRECT, main, blk)
    }

    /// `spgvacuumpage`.
    fn vacuum_page(&mut self, blk: u32) -> Result<()> {
        self.r.lock(blk)?;
        let p = self.r.read(blk)?;
        if page::is_new(&p[..]) || is_empty(&p[..]) {
        } else if is_leaf(&p[..]) {
            if block_is_root(blk) {
                self.leaf_root(blk)?;
            } else {
                self.leaf_page(blk, false)?;
                self.redirects(blk)?;
            }
        } else {
            self.redirects(blk)?;
        }
        if !block_is_root(blk) {
            let p = self.r.read(blk)?;
            if !(page::is_new(&p[..]) || is_empty(&p[..])) {
                self.r.set_last_used(blk)?;
            }
        }
        self.r.release_except(None)
    }

    /// `spgprocesspending`.
    fn process_pending(&mut self) -> Result<()> {
        let mut k = 0;
        while k < self.pending.len() {
            if self.pending[k].1 {
                k += 1;
                continue;
            }
            let blk = self.pending[k].0.0;
            self.r.lock(blk)?;
            let p = *self.r.read(blk)?;
            if page::is_new(&p[..]) || is_deleted(&p[..]) {
            } else if is_leaf(&p[..]) {
                if block_is_root(blk) {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "redirection leads to root page of index \"%s\"", &self.r.ix.name
                    ));
                }
                self.leaf_page(blk, true)?;
                self.redirects(blk)?;
                self.r.set_last_used(blk)?;
                for it in self.pending[k..].iter_mut() {
                    if it.0.0 == blk {
                        it.1 = true;
                    }
                }
            } else {
                let mut n = k;
                while n < self.pending.len() {
                    let (tid, done) = self.pending[n];
                    if !done && tid.0 == blk {
                        let t = item(&p[..], tid.1);
                        match tupstate(t) {
                            LIVE => {
                                for (at, _) in inner_nodes(t) {
                                    if let Some(l) = node_link(&t[at..]) {
                                        self.add_pending(l);
                                    }
                                }
                            }
                            REDIRECT => self.add_pending(dead_pointer(t)),
                            s => {
                                return Err(error!(
                                    sqlstate::INTERNAL_ERROR,
                                    "unexpected SPGiST tuple state: %d", s as i32
                                ));
                            }
                        }
                        self.pending[n].1 = true;
                    }
                    n += 1;
                }
            }
            self.r.release_except(None)?;
            k += 1;
        }
        self.pending.clear();
        Ok(())
    }
}

/// `spgbulkdelete` + `spgvacuumcleanup`: drop the entries pointing at
/// `dead` heap rows; returns the index tuples left.
pub fn bulk_delete(x: &Transaction, ix: &SpgIndex, dead: &HashSet<Tid>) -> Result<f64> {
    bulk_delete_by(x, ix, &|t| dead.contains(&t))
}

/// [`bulk_delete`] of the entries whose heap TID `dead` picks (index.c
/// `validate_index` passes one that picks none and keeps them all).
pub fn bulk_delete_by(x: &Transaction, ix: &SpgIndex, dead: &dyn Fn(Tid) -> bool) -> Result<f64> {
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    let mut r = Rel::new(&mut pool, c, ix, Fork::Main);
    r.xid = x.xid_if_any().unwrap_or(0);
    r.load_cache()?;
    let mut b = Bulk {
        r,
        dead,
        pending: Vec::new(),
        removed: 0.0,
        kept: 0.0,
        horizon: c.oldest_nonremovable(Some(ix.loc), Some(x)),
    };
    let mut blk = METAPAGE_BLKNO + 1;
    while blk < b.r.pool.nblocks(&c.smgr, ix.loc, Fork::Main)? {
        b.vacuum_page(blk)?;
        if !b.pending.is_empty() {
            b.process_pending()?;
        }
        blk += 1;
    }
    b.r.update_meta()?;
    let _ = b.removed;
    Ok(b.kept)
}
