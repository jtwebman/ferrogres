//! The two GIN btrees: the entry tree (src/backend/access/gin/
//! ginentrypage.c) and posting trees (gindatapage.c), with the descent,
//! insertion and split logic they share (ginbtree.c).

use super::postinglist::{self, compress, decode_all, merge, seg_first, seg_size};
use super::*;
use crate::nbtree::{add_item, free_space, item};

/// `GinPostingListSegmentMaxSize`, `...TargetSize`, `...MinSize`.
const SEG_MAX: usize = 384;
const SEG_TARGET: usize = 256;
const SEG_MIN: usize = 128;
/// `MinTuplesPerSegment`.
const MIN_TUPLES_PER_SEGMENT: usize = (SEG_MAX - 2) / 6;

/// Which tree, and what we look for in it (`GinBtreeData`).
#[derive(Clone, Copy)]
pub(crate) enum Tree<'k> {
    Entry(&'k Key),
    /// A posting tree: its root, and the TID to place.
    Data(u32, Tid),
}

/// What to put on a page (`GinBtreeEntryInsertData`,
/// `GinBtreeDataLeafInsertData`, a `PostingItem`).
pub(crate) enum Payload<'a> {
    Entry { tuple: Vec<u8>, delete: bool },
    Leaf { items: &'a [Tid], cur: usize },
    Internal { child: u32, key: Tid },
}

/// One level of a descent (`GinBtreeStack`): block, offset, page copy.
pub(crate) struct Level {
    pub blk: u32,
    pub off: u16,
    pub page: Page,
}

enum Rc {
    NoWork,
    Insert(Page),
    Split(Page, Page),
}

impl Tree<'_> {
    fn root(&self) -> u32 {
        match self {
            Tree::Entry(_) => GIN_ROOT_BLKNO,
            Tree::Data(r, _) => *r,
        }
    }
    fn is_data(&self) -> bool {
        matches!(self, Tree::Data(..))
    }
}

// --- data page items ---

/// `GinPageDeletePostingItem`.
pub(crate) fn delete_posting_item(p: &mut [u8], off: u16) {
    let maxoff = opaque_maxoff(p);
    if off == 0 || off > maxoff {
        return;
    }
    let at = DATA_START + (off as usize - 1) * POSTING_ITEM;
    let end = DATA_START + maxoff as usize * POSTING_ITEM;
    p.copy_within(at + POSTING_ITEM..end, at);
    set_opaque_maxoff(p, maxoff - 1);
    set_data_size(p, (maxoff as usize - 1) * POSTING_ITEM);
}

/// `GinDataPageGetRightBound`.
pub fn right_bound(p: &[u8]) -> Tid {
    read_tid(p, page::HEADER_SIZE)
}
fn set_right_bound(p: &mut [u8], t: Tid) {
    write_tid(p, page::HEADER_SIZE, t);
}
/// `GinDataPageGetPostingItem(page, i)`: (child block, key).
pub fn posting_item(p: &[u8], i: u16) -> (u32, Tid) {
    let at = DATA_START + (i as usize - 1) * POSTING_ITEM;
    (read_tid(p, at).0, read_tid(p, at + 4))
}
pub(crate) fn set_posting_item_block(p: &mut [u8], i: u16, blk: u32) {
    let at = DATA_START + (i as usize - 1) * POSTING_ITEM;
    p[at..at + 2].copy_from_slice(&((blk >> 16) as u16).to_le_bytes());
    p[at + 2..at + 4].copy_from_slice(&(blk as u16).to_le_bytes());
}
fn write_posting_item(p: &mut [u8], at: usize, (child, key): (u32, Tid)) {
    p[at..at + 2].copy_from_slice(&((child >> 16) as u16).to_le_bytes());
    p[at + 2..at + 4].copy_from_slice(&(child as u16).to_le_bytes());
    write_tid(p, at + 4, key);
}
/// `GinDataPageSetDataSize`.
pub(crate) fn set_data_size(p: &mut [u8], size: usize) {
    page::set_lower(p, (DATA_START + size) as u16);
}
/// `GinDataPageAddPostingItem` (`off` 0 = at the end).
pub(crate) fn add_posting_item(p: &mut [u8], it: (u32, Tid), off: u16) {
    let maxoff = opaque_maxoff(p);
    let off = if off == 0 { maxoff + 1 } else { off };
    let at = DATA_START + (off as usize - 1) * POSTING_ITEM;
    if off != maxoff + 1 {
        let end = DATA_START + maxoff as usize * POSTING_ITEM;
        p.copy_within(at..end, at + POSTING_ITEM);
    }
    write_posting_item(p, at, it);
    set_opaque_maxoff(p, maxoff + 1);
    set_data_size(p, (maxoff as usize + 1) * POSTING_ITEM);
}
/// The compressed segments of a leaf data page.
pub(crate) fn leaf_segments(p: &[u8]) -> &[u8] {
    let lower = (u16_at(p, 12) as usize).clamp(DATA_START, BLCKSZ);
    &p[DATA_START..lower]
}
/// `GinDataLeafPageGetItems`: all TIDs of a leaf data page.
pub fn leaf_items(p: &[u8]) -> Vec<Tid> {
    if flags(p) & GIN_COMPRESSED != 0 {
        decode_all(leaf_segments(p))
    } else {
        (0..opaque_maxoff(p) as usize)
            .map(|i| read_tid(p, DATA_START + 6 * i))
            .collect()
    }
}

// --- descending ---

fn rightmost_tuple(p: &[u8]) -> &[u8] {
    item(p, page::max_offset(p))
}

impl Rel<'_> {
    /// `isMoveRight`.
    pub(crate) fn is_move_right(&self, t: &Tree, p: &[u8]) -> Result<bool> {
        if is_rightmost(p) {
            return Ok(false);
        }
        match t {
            Tree::Entry(key) => {
                let k = tuple_key(self.ix, rightmost_tuple(p))?;
                Ok(compare_att_entries(self.ix, key, &k)? > 0)
            }
            Tree::Data(_, item) => Ok(flags(p) & GIN_DELETED != 0 || *item > right_bound(p)),
        }
    }

    /// `findChildPage`: the child to descend to, and its offset.
    fn find_child_page(&self, t: &Tree, p: &[u8]) -> Result<(u32, u16)> {
        let mut low = 1u16;
        let (maxoff, item_at) = match t {
            Tree::Entry(_) => (page::max_offset(p), None),
            Tree::Data(..) => (opaque_maxoff(p), Some(())),
        };
        let mut high = maxoff + 1;
        while high > low {
            let mid = low + (high - low) / 2;
            let result = match t {
                Tree::Entry(key) => {
                    if mid == maxoff && is_rightmost(p) {
                        -1
                    } else {
                        let k = tuple_key(self.ix, item(p, mid))?;
                        compare_att_entries(self.ix, key, &k)?
                    }
                }
                Tree::Data(_, it) => {
                    if mid == maxoff {
                        -1
                    } else {
                        cmp_tid(*it, posting_item(p, mid).1)
                    }
                }
            };
            if result == 0 {
                return Ok((self.child_at(p, mid, item_at.is_some()), mid));
            } else if result > 0 {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        Ok((self.child_at(p, high, item_at.is_some()), high))
    }

    fn child_at(&self, p: &[u8], off: u16, data: bool) -> u32 {
        if data {
            posting_item(p, off).0
        } else {
            tuple_block(item(p, off))
        }
    }

    /// `findChildPtr`: where page `p` links to `blk`, 0 if nowhere.
    fn find_child_ptr(&self, t: &Tree, p: &[u8], blk: u32, stored: u16) -> u16 {
        let data = t.is_data();
        let mut maxoff = if data {
            opaque_maxoff(p)
        } else {
            page::max_offset(p)
        };
        if stored >= 1 && stored <= maxoff {
            if self.child_at(p, stored, data) == blk {
                return stored;
            }
            for i in stored + 1..=maxoff {
                if self.child_at(p, i, data) == blk {
                    return i;
                }
            }
            maxoff = stored - 1;
        }
        (1..=maxoff)
            .find(|&i| self.child_at(p, i, data) == blk)
            .unwrap_or(0)
    }

    /// `ginFindLeafPage` in search mode: the path from the root to the
    /// leaf for `t`.
    pub(crate) fn find_leaf(&self, t: &Tree) -> Result<Vec<Level>> {
        Ok(self.descend(t, false)?.0)
    }

    /// `ginFindLeafPage` for an insert: the path from the root to the
    /// leaf for `t` (the levels above as copies), the leaf locked
    /// (`ginTraverseLock`) and moved right over concurrent splits with
    /// lock coupling (`ginStepRight`). Each incomplete split it meets is
    /// finished (`ginFinishOldSplit`), then it descends again.
    pub(crate) fn find_leaf_insert(&mut self, t: &Tree) -> Result<Vec<Level>> {
        'descend: loop {
            let (mut stack, _) = self.descend(t, true)?;
            let lv = stack.len() - 1;
            stack[lv].page = self.lock(stack[lv].blk)?;
            loop {
                let blk = stack[lv].blk;
                if blk != t.root() && flags(&stack[lv].page[..]) & GIN_INCOMPLETE_SPLIT != 0 {
                    let l = self.finish_split(t, &mut stack, lv)?;
                    self.unlock(stack[l].blk)?;
                    continue 'descend;
                }
                if blk == t.root() || !self.is_move_right(t, &stack[lv].page[..])? {
                    break;
                }
                let next = rightlink(&stack[lv].page[..]);
                let np = self.step_right(&stack[lv].page[..], next)?;
                self.unlock(blk)?;
                stack[lv] = Level {
                    blk: next,
                    off: 0,
                    page: np,
                };
            }
            if !is_leaf(&stack[lv].page[..]) {
                // stopped at an incomplete split someone else finished
                // meanwhile, or the root grew
                self.unlock(stack[lv].blk)?;
                continue;
            }
            return Ok(stack);
        }
    }

    /// `ginStepRight`: lock `next`, the right sibling of locked page `p`
    /// (the caller lets `p` go after).
    fn step_right(&mut self, p: &[u8], next: u32) -> Result<Page> {
        let np = self.lock(next)?;
        if is_leaf(&np[..]) != is_leaf(p) || is_data(&np[..]) != is_data(p) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "right sibling of GIN page is of different type"
            ));
        }
        Ok(np)
    }

    /// The descent of `ginFindLeafPage`. With `stop`, it ends early at a
    /// non-root page with an incomplete split (the last level; `true`).
    fn descend(&self, t: &Tree, stop: bool) -> Result<(Vec<Level>, bool)> {
        let mut blk = t.root();
        let mut stack: Vec<Level> = Vec::new();
        let incomplete =
            |blk: u32, p: &[u8]| stop && blk != t.root() && flags(p) & GIN_INCOMPLETE_SPLIT != 0;
        loop {
            let mut p = self.read(blk)?;
            if incomplete(blk, &p[..]) {
                stack.push(Level {
                    blk,
                    off: 0,
                    page: p,
                });
                return Ok((stack, true));
            }
            while blk != t.root() && self.is_move_right(t, &p[..])? {
                let next = rightlink(&p[..]);
                if next == INVALID_BLOCK {
                    break;
                }
                let np = self.read(next)?;
                if is_leaf(&np[..]) != is_leaf(&p[..]) || is_data(&np[..]) != is_data(&p[..]) {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "right sibling of GIN page is of different type"
                    ));
                }
                (blk, p) = (next, np);
                if incomplete(blk, &p[..]) {
                    stack.push(Level {
                        blk,
                        off: 0,
                        page: p,
                    });
                    return Ok((stack, true));
                }
            }
            if is_leaf(&p[..]) {
                stack.push(Level {
                    blk,
                    off: 0,
                    page: p,
                });
                return Ok((stack, false));
            }
            let (child, off) = self.find_child_page(t, &p[..])?;
            stack.push(Level { blk, off, page: p });
            blk = child;
        }
    }

    /// `entryLocateLeafEntry`: the offset of `key` on leaf `p`, or where
    /// it would go.
    pub(crate) fn locate_leaf_entry(&self, key: &Key, p: &[u8]) -> Result<(bool, u16)> {
        let mut low = 1u16;
        let high0 = page::max_offset(p);
        if high0 < low {
            return Ok((false, 1));
        }
        let mut high = high0 + 1;
        while high > low {
            let mid = low + (high - low) / 2;
            let k = tuple_key(self.ix, item(p, mid))?;
            let r = compare_att_entries(self.ix, key, &k)?;
            if r == 0 {
                return Ok((true, mid));
            } else if r > 0 {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        Ok((false, high))
    }

    // --- placing ---

    fn begin_place(
        &self,
        t: &Tree,
        lv: &Level,
        payload: &mut Payload,
        updateblk: u32,
    ) -> Result<Rc> {
        let p = &lv.page[..];
        match payload {
            Payload::Entry { tuple, delete } => {
                let released = if *delete {
                    maxalign(tuple_size(item(p, lv.off))) + 4
                } else {
                    0
                };
                let added = maxalign(tuple.len()) + 4;
                if free_space(p) + released >= added {
                    let mut np = lv.page.clone();
                    entry_prepare(&mut np[..], lv.off, *delete, updateblk);
                    if !add_item(&mut np[..], tuple, tuple.len(), lv.off) {
                        return Err(self.add_failed());
                    }
                    return Ok(Rc::Insert(np));
                }
                self.entry_split(lv, tuple, *delete, updateblk)
            }
            Payload::Internal { child, key } => {
                let free = DATA_MAX - opaque_maxoff(p) as usize * POSTING_ITEM;
                if free < POSTING_ITEM {
                    return Ok(self.data_split_internal(lv, (*child, *key), updateblk));
                }
                let mut np = lv.page.clone();
                set_posting_item_block(&mut np[..], lv.off, updateblk);
                add_posting_item(&mut np[..], (*child, *key), lv.off);
                Ok(Rc::Insert(np))
            }
            Payload::Leaf { items, cur } => {
                let _ = t;
                self.data_leaf_place(p, items, cur)
            }
        }
    }

    fn add_failed(&self) -> errors::PgError {
        error!(
            sqlstate::INTERNAL_ERROR,
            "failed to add item to index page in \"%s\"", &self.ix.name
        )
    }

    /// `entrySplitPage`.
    fn entry_split(&self, lv: &Level, tuple: &[u8], delete: bool, updateblk: u32) -> Result<Rc> {
        let off = lv.off;
        let mut lpage = lv.page.clone();
        entry_prepare(&mut lpage[..], off, delete, updateblk);
        let maxoff = page::max_offset(&lpage[..]);
        let mut tups: Vec<Vec<u8>> = Vec::with_capacity(maxoff as usize + 1);
        let mut totalsize = 0usize;
        for i in 1..=maxoff {
            if i == off {
                totalsize += maxalign(tuple.len()) + 4;
                tups.push(tuple.to_vec());
            }
            let it = item(&lpage[..], i);
            totalsize += maxalign(tuple_size(it)) + 4;
            tups.push(it[..tuple_size(it)].to_vec());
        }
        if off == maxoff + 1 {
            totalsize += maxalign(tuple.len()) + 4;
            tups.push(tuple.to_vec());
        }
        let f = flags(&lpage[..]);
        let mut rpage = new_page();
        init_page(&mut rpage[..], f);
        init_page(&mut lpage[..], f);
        let mut lsize = 0;
        let mut right = false;
        for it in &tups {
            if lsize > totalsize / 2 {
                right = true;
            } else {
                lsize += maxalign(it.len()) + 4;
            }
            let pg = if right { &mut rpage } else { &mut lpage };
            let n = page::max_offset(&pg[..]) + 1;
            if !add_item(&mut pg[..], it, it.len(), n) {
                return Err(self.add_failed());
            }
        }
        Ok(Rc::Split(lpage, rpage))
    }

    /// `dataSplitPageInternal`.
    fn data_split_internal(&self, lv: &Level, new: (u32, Tid), updateblk: u32) -> Rc {
        let old = &lv.page[..];
        let off = lv.off as usize;
        let nitems = opaque_maxoff(old) as usize;
        let oldbound = right_bound(old);
        let f = flags(old);
        let mut all: Vec<(u32, Tid)> = (1..=nitems as u16).map(|i| posting_item(old, i)).collect();
        all.insert(off - 1, new);
        all[off].0 = updateblk;
        let nitems = all.len();
        let mut lpage = new_page();
        let mut rpage = new_page();
        init_page(&mut lpage[..], f);
        init_page(&mut rpage[..], f);
        let separator = if self.stats.is_some() && is_rightmost(old) {
            DATA_MAX / POSTING_ITEM
        } else {
            nitems / 2
        };
        for (pg, items) in [
            (&mut lpage, &all[..separator]),
            (&mut rpage, &all[separator..]),
        ] {
            for (i, it) in items.iter().enumerate() {
                write_posting_item(&mut pg[..], DATA_START + i * POSTING_ITEM, *it);
            }
            set_opaque_maxoff(&mut pg[..], items.len() as u16);
            set_data_size(&mut pg[..], items.len() * POSTING_ITEM);
        }
        set_right_bound(&mut lpage[..], all[separator - 1].1);
        set_right_bound(&mut rpage[..], oldbound);
        Rc::Split(lpage, rpage)
    }

    /// `ginPlaceToPage`: put `payload` on locked page `stack[level]` (an
    /// internal level also gets the downlink at its offset moved to
    /// `updateblk`, and locked child `stack[c]`'s INCOMPLETE_SPLIT flag
    /// cleared in the same record). `true` when done, `false` when a
    /// non-root page split and its parent needs a downlink. The page
    /// stays locked; new pages are logged with it and let go.
    fn place_to_page(
        &mut self,
        t: &Tree,
        stack: &mut [Level],
        level: usize,
        payload: &mut Payload,
        updateblk: u32,
        child: Option<usize>,
    ) -> Result<bool> {
        let rc = self.begin_place(t, &stack[level], payload, updateblk)?;
        let blk = stack[level].blk;
        let mut logged = vec![blk];
        logged.extend(child.map(|c| stack[c].blk));
        match rc {
            Rc::NoWork => Ok(true),
            Rc::Insert(np) => {
                self.write(blk, &np[..])?;
                stack[level].page = np;
                if let Some(c) = child {
                    self.clear_incomplete(stack, c)?;
                }
                self.log_pages(&logged)?;
                Ok(true)
            }
            Rc::Split(mut lpage, mut rpage) => {
                let rblk = self.alloc()?;
                self.count_page(t);
                let saved_right = rightlink(&stack[level].page[..]);
                let root = level == 0;
                // matches ginbtree.c ginPlaceToPage: a leaf's locks go to
                // the pages its keys move to
                let leaf = is_leaf(&stack[level].page[..]);
                if leaf && !root {
                    crate::predicate::page_split(self.c, &self.ix.loc, blk, rblk);
                }
                let mut new = vec![rblk];
                if root {
                    let lblk = self.alloc()?;
                    new.push(lblk);
                    if leaf {
                        crate::predicate::page_split(self.c, &self.ix.loc, blk, lblk);
                        crate::predicate::page_split(self.c, &self.ix.loc, blk, rblk);
                    }
                    self.count_page(t);
                    set_rightlink(&mut rpage[..], INVALID_BLOCK);
                    set_rightlink(&mut lpage[..], rblk);
                    let mut newroot = new_page();
                    init_page(
                        &mut newroot[..],
                        flags(&lpage[..]) & !(GIN_LEAF | GIN_COMPRESSED),
                    );
                    self.fill_root(t, &mut newroot[..], lblk, &lpage[..], rblk, &rpage[..])?;
                    self.write(blk, &newroot[..])?;
                    self.write(lblk, &lpage[..])?;
                    self.write(rblk, &rpage[..])?;
                    stack[level].page = newroot;
                } else {
                    set_rightlink(&mut rpage[..], saved_right);
                    let f = flags(&lpage[..]) | GIN_INCOMPLETE_SPLIT;
                    set_flags(&mut lpage[..], f);
                    set_rightlink(&mut lpage[..], rblk);
                    self.write(blk, &lpage[..])?;
                    self.write(rblk, &rpage[..])?;
                    stack[level].page = lpage;
                }
                if let Some(c) = child {
                    self.clear_incomplete(stack, c)?;
                }
                logged.extend(&new);
                self.log_pages(&logged)?;
                for b in new {
                    self.unlock(b)?;
                }
                Ok(root)
            }
        }
    }

    fn count_page(&mut self, t: &Tree) {
        if let Some(s) = self.stats.as_mut() {
            if t.is_data() {
                s.n_data_pages += 1;
            } else {
                s.n_entry_pages += 1;
            }
        }
    }

    fn clear_incomplete(&mut self, stack: &mut [Level], c: usize) -> Result<()> {
        let f = flags(&stack[c].page[..]) & !GIN_INCOMPLETE_SPLIT;
        set_flags(&mut stack[c].page[..], f);
        let blk = stack[c].blk;
        let p = stack[c].page.clone();
        self.write(blk, &p[..])
    }

    /// `fillRoot`.
    fn fill_root(
        &self,
        t: &Tree,
        root: &mut [u8],
        lblk: u32,
        lpage: &[u8],
        rblk: u32,
        rpage: &[u8],
    ) -> Result<()> {
        if t.is_data() {
            add_posting_item(root, (lblk, right_bound(lpage)), 0);
            add_posting_item(root, (rblk, right_bound(rpage)), 0);
            return Ok(());
        }
        for (blk, pg) in [(lblk, lpage), (rblk, rpage)] {
            let it = interior_tuple(rightmost_tuple(pg), pg, blk);
            let n = page::max_offset(root) + 1;
            if !add_item(root, &it, it.len(), n) {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "failed to add item to index root page"
                ));
            }
        }
        Ok(())
    }

    /// `ginFinishSplit`: locked page `stack[level]` split; insert its
    /// downlink, locking each parent while holding the child and moving
    /// right with lock coupling (or searching from the root,
    /// `ginFindParents`, when the parent is to no one's right: the root
    /// split), up the stack until a level takes one without splitting.
    /// Returns where `stack[level]` is now (the levels above it may have
    /// been replaced), still locked; the pages above are let go.
    fn finish_split(&mut self, t: &Tree, stack: &mut Vec<Level>, level: usize) -> Result<usize> {
        let mut orig = level;
        let mut child = level;
        loop {
            let child_blk = stack[child].blk;
            let mut parent = child - 1;
            stack[parent].page = self.lock(stack[parent].blk)?;
            loop {
                // an incomplete split of the parent goes first
                if parent > 0 && flags(&stack[parent].page[..]) & GIN_INCOMPLETE_SPLIT != 0 {
                    let np = self.finish_split(t, stack, parent)?;
                    orig = orig + np - parent;
                    (parent, child) = (np, np + 1);
                }
                let p = &stack[parent].page[..];
                let off = self.find_child_ptr(t, p, child_blk, stack[parent].off);
                if off != 0 {
                    stack[parent].off = off;
                    break;
                }
                if is_rightmost(p) {
                    self.unlock(stack[parent].blk)?;
                    let path = self.find_parents(t, child_blk)?;
                    let n = path.len();
                    stack.splice(0..child, path);
                    orig = orig + n - child;
                    (parent, child) = (n - 1, n);
                    break;
                }
                let next = rightlink(p);
                let np = self.step_right(p, next)?;
                self.unlock(stack[parent].blk)?;
                stack[parent] = Level {
                    blk: next,
                    off: 0,
                    page: np,
                };
            }
            let cp = &stack[child].page[..];
            let mut payload = if t.is_data() {
                Payload::Internal {
                    child: child_blk,
                    key: right_bound(cp),
                }
            } else {
                Payload::Entry {
                    tuple: interior_tuple(rightmost_tuple(cp), cp, child_blk),
                    delete: false,
                }
            };
            let updateblk = rightlink(cp);
            let done =
                self.place_to_page(t, stack, parent, &mut payload, updateblk, Some(child))?;
            if child != orig {
                self.unlock(child_blk)?;
            }
            child = parent;
            if done {
                if child != orig {
                    self.unlock(stack[child].blk)?;
                }
                return Ok(orig);
            }
        }
    }

    /// `ginFindParents`: the parent of `child`, searched level by level
    /// from the root, each level from its leftmost page rightwards
    /// (finishing the incomplete splits met); the path to it, the root
    /// (a copy) and the parent (locked), or just the root if it is the
    /// parent.
    fn find_parents(&mut self, t: &Tree, child: u32) -> Result<Vec<Level>> {
        let root = t.root();
        let root_page = self.read(root)?;
        let root_level = || Level {
            blk: root,
            off: 0,
            page: root_page.clone(),
        };
        let mut blk = root;
        loop {
            let mut p = self.lock(blk)?;
            if is_leaf(&p[..]) {
                self.unlock(blk)?;
                return Err(error!(sqlstate::INTERNAL_ERROR, "Lost path"));
            }
            if blk != root && flags(&p[..]) & GIN_INCOMPLETE_SPLIT != 0 {
                p = self.finish_old_split(t, root_level(), blk, p)?;
            }
            let leftmost = self.child_at(&p[..], 1, t.is_data());
            loop {
                let off = self.find_child_ptr(t, &p[..], child, 0);
                if off != 0 {
                    let found = Level { blk, off, page: p };
                    return Ok(if blk == root {
                        vec![found]
                    } else {
                        vec![root_level(), found]
                    });
                }
                let next = rightlink(&p[..]);
                if next == INVALID_BLOCK {
                    self.unlock(blk)?;
                    break;
                }
                let np = self.step_right(&p[..], next)?;
                self.unlock(blk)?;
                (blk, p) = (next, np);
                if flags(&p[..]) & GIN_INCOMPLETE_SPLIT != 0 {
                    p = self.finish_old_split(t, root_level(), blk, p)?;
                }
            }
            blk = leftmost;
        }
    }

    /// `ginFinishOldSplit` of locked page `blk` (`p`) that
    /// [`Self::find_parents`] met, its parent taken to be the root (a
    /// wrong guess searches again); its page after, still locked.
    fn finish_old_split(&mut self, t: &Tree, root: Level, blk: u32, p: Page) -> Result<Page> {
        let mut s = vec![
            root,
            Level {
                blk,
                off: 0,
                page: p,
            },
        ];
        let l = self.finish_split(t, &mut s, 1)?;
        Ok(s.swap_remove(l).page)
    }

    /// `ginInsertValue`: put `payload` on the locked leaf at the end of
    /// `stack`, finishing a split it causes; lets the leaf go.
    pub(crate) fn insert_value(
        &mut self,
        t: &Tree,
        stack: &mut Vec<Level>,
        payload: &mut Payload,
    ) -> Result<()> {
        let mut leaf = stack.len() - 1;
        if !self.place_to_page(t, stack, leaf, payload, INVALID_BLOCK, None)? {
            leaf = self.finish_split(t, stack, leaf)?;
        }
        self.unlock(stack[leaf].blk)
    }

    // --- posting trees ---

    /// `createPostingTree`: a new posting tree holding `items` for a
    /// key on entry leaf `entryblk`; its root.
    pub(crate) fn create_posting_tree(&mut self, items: &[Tid], entryblk: u32) -> Result<u32> {
        let mut tmp = new_page();
        init_page(&mut tmp[..], GIN_DATA | GIN_LEAF | GIN_COMPRESSED);
        let mut n = 0;
        let mut size = 0;
        while n < items.len() {
            let (seg, packed) = compress(&items[n..], SEG_MAX);
            if size + seg.len() > DATA_MAX {
                break;
            }
            tmp[DATA_START + size..DATA_START + size + seg.len()].copy_from_slice(&seg);
            size += seg.len();
            n += packed;
        }
        set_data_size(&mut tmp[..], size);
        let blk = self.alloc()?;
        // the entry leaf's SIREAD locks now cover the key's posting tree too
        crate::predicate::page_split(self.c, &self.ix.loc, entryblk, blk);
        self.write(blk, &tmp[..])?;
        // logged before the entry leaf that will point to it
        self.unlock(blk)?;
        if let Some(s) = self.stats.as_mut() {
            s.n_data_pages += 1;
        }
        if n < items.len() {
            self.insert_item_pointers(blk, &items[n..])?;
        }
        Ok(blk)
    }

    /// `ginInsertItemPointers`: add sorted, distinct `items` to the
    /// posting tree at `root`.
    pub(crate) fn insert_item_pointers(&mut self, root: u32, items: &[Tid]) -> Result<()> {
        // ginFindLeafPage(rootConflictCheck): scans lock a key by its
        // posting tree's root
        self.conflict_in(root)?;
        // the root stays pinned (stock's insert stack keeps its pin): a
        // VACUUM deleting pages of this tree waits for its cleanup lock
        let c = self.c;
        let _pin = c
            .buffers
            .pin_block(&c.io, &c.smgr, self.ix.loc, Fork::Main, root)?;
        let mut payload = Payload::Leaf { items, cur: 0 };
        loop {
            let Payload::Leaf { cur, .. } = payload else {
                unreachable!()
            };
            if cur >= items.len() {
                return Ok(());
            }
            let t = Tree::Data(root, items[cur]);
            let mut stack = self.find_leaf_insert(&t)?;
            self.insert_value(&t, &mut stack, &mut payload)?;
        }
    }

    /// `dataBeginPlaceToPageLeaf` (+ `dataExecPlaceToPageLeaf`).
    fn data_leaf_place(&self, p: &[u8], items: &[Tid], cur: &mut usize) -> Result<Rc> {
        let new = &items[*cur..];
        let mut maxitems = new.len();
        let rbound = right_bound(p);
        if !is_rightmost(p) {
            maxitems = new.iter().take_while(|&&t| t <= rbound).count();
        }
        let mut leaf = disassemble(p);
        let (append, max_old) = match leaf.last_mut() {
            Some(last) => {
                let m = *last.items().last().unwrap_or(&(0, 0));
                (new[0] >= m, m)
            }
            None => (true, (0, 0)),
        };
        let freespace = if flags(p) & GIN_COMPRESSED != 0 {
            (u16_at(p, 14) as usize).saturating_sub(u16_at(p, 12) as usize)
        } else {
            0
        };
        if append {
            maxitems = maxitems.min(freespace + DATA_MAX);
        } else {
            let nseg = freespace / SEG_MAX + DATA_MAX / SEG_MAX;
            maxitems = maxitems.min(nseg * MIN_TUPLES_PER_SEGMENT);
        }
        if !add_items_to_leaf(&mut leaf, &new[..maxitems]) {
            *cur += maxitems;
            return Ok(Rc::NoWork);
        }
        let pack = repack(&mut leaf);
        if let Some(rem) = pack.remaining {
            if !append || max_old >= rem {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "could not split GIN page; all old items didn't fit"
                ));
            }
            let i = new[..maxitems].iter().take_while(|&&t| t < rem).count();
            if i == 0 {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "could not split GIN page; no new items fit"
                ));
            }
            maxitems = i;
        }
        *cur += maxitems;
        if !pack.needsplit {
            // dataPlaceToPageLeafRecompress: over the old page, bytes past
            // the new end stay as they were
            let mut np: Page = new_page();
            np.copy_from_slice(p);
            if flags(p) & GIN_COMPRESSED == 0 {
                set_flags(&mut np[..], flags(p) | GIN_COMPRESSED);
                set_opaque_maxoff(&mut np[..], 0);
            }
            let mut at = DATA_START;
            for s in leaf.iter().filter(|s| s.action != Action::Delete) {
                let b = s.seg.as_ref().unwrap();
                np[at..at + b.len()].copy_from_slice(b);
                at += b.len();
            }
            set_data_size(&mut np[..], at - DATA_START);
            return Ok(Rc::Insert(np));
        }
        let (mut lastleft, mut lsize, mut rsize) =
            (pack.lastleft, pack.lsize as i64, pack.rsize as i64);
        if self.stats.is_none() {
            while lastleft > 0 {
                let s = &leaf[lastleft];
                if s.action != Action::Delete {
                    let segsize = s.seg.as_ref().map_or(0, |b| b.len()) as i64;
                    if (lsize - segsize) - (rsize + segsize) < 0 {
                        break;
                    }
                    if append && (lsize - segsize) < (BLCKSZ as i64 * 3) / 4 {
                        break;
                    }
                    lsize -= segsize;
                    rsize += segsize;
                }
                lastleft -= 1;
            }
        }
        // ponytail: stock would read a deleted segment here; take the one before
        let lb_seg = (0..=lastleft)
            .rev()
            .find(|&i| leaf[i].action != Action::Delete)
            .unwrap_or(0);
        let lbound = *decode_all(leaf[lb_seg].seg.as_deref().unwrap_or(&[]))
            .last()
            .unwrap_or(&(0, 0));
        let mut lpage = new_page();
        let mut rpage = new_page();
        for (pg, range, bound) in [
            (&mut lpage, 0..lastleft + 1, lbound),
            (&mut rpage, lastleft + 1..leaf.len(), rbound),
        ] {
            init_page(&mut pg[..], GIN_DATA | GIN_LEAF | GIN_COMPRESSED);
            let mut at = DATA_START;
            for s in leaf[range].iter().filter(|s| s.action != Action::Delete) {
                let b = s.seg.as_ref().unwrap();
                pg[at..at + b.len()].copy_from_slice(b);
                at += b.len();
            }
            set_data_size(&mut pg[..], at - DATA_START);
            set_right_bound(&mut pg[..], bound);
        }
        Ok(Rc::Split(lpage, rpage))
    }
}

fn cmp_tid(a: Tid, b: Tid) -> i32 {
    match a.cmp(&b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// `entryPreparePage`.
fn entry_prepare(p: &mut [u8], off: u16, delete: bool, updateblk: u32) {
    if delete {
        delete_item(p, off);
    }
    if !is_leaf(p) && updateblk != INVALID_BLOCK {
        let id = page::item_id(p, off);
        let at = id.off as usize;
        set_downlink(&mut p[at..], updateblk);
    }
}

/// `GinFormInteriorTuple`: `t`'s key with downlink `child`.
fn interior_tuple(t: &[u8], p: &[u8], child: u32) -> Vec<u8> {
    let size = tuple_size(t);
    let mut out = if is_leaf(p) && !is_posting_tree(t) {
        let orig = maxalign((tuple_block(t) & !GIN_ITUP_COMPRESSED) as usize).min(size);
        let mut v = t[..orig].to_vec();
        set_tuple_size(&mut v, orig);
        v
    } else {
        t[..size].to_vec()
    };
    set_downlink(&mut out, child);
    out
}

// --- disassembled leaf pages ---

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Unmodified,
    Delete,
    Insert,
    Replace,
    AddItems,
}

/// `leafSegmentInfo`.
struct Seg {
    action: Action,
    seg: Option<Vec<u8>>,
    items: Option<Vec<Tid>>,
}

impl Seg {
    fn items(&mut self) -> &[Tid] {
        if self.items.is_none() {
            self.items = Some(decode_all(self.seg.as_deref().unwrap_or(&[])));
        }
        self.items.as_deref().unwrap()
    }
    fn first(&self) -> Tid {
        match &self.items {
            Some(i) => i[0],
            None => seg_first(self.seg.as_deref().unwrap()),
        }
    }
}

/// `disassembleLeaf`.
fn disassemble(p: &[u8]) -> Vec<Seg> {
    let mut out = Vec::new();
    if flags(p) & GIN_COMPRESSED != 0 {
        let mut b = leaf_segments(p);
        while b.len() >= postinglist::HEADER {
            let n = seg_size(b).min(b.len());
            out.push(Seg {
                action: Action::Unmodified,
                seg: Some(b[..n].to_vec()),
                items: None,
            });
            b = &b[n..];
        }
    } else {
        let items = leaf_items(p);
        if !items.is_empty() {
            out.push(Seg {
                action: Action::Replace,
                seg: None,
                items: Some(items),
            });
        }
    }
    out
}

/// `addItemsToLeaf`: false if every new item was already there.
fn add_items_to_leaf(leaf: &mut Vec<Seg>, new: &[Tid]) -> bool {
    if leaf.is_empty() {
        leaf.push(Seg {
            action: Action::Insert,
            seg: None,
            items: Some(new.to_vec()),
        });
        return true;
    }
    let mut next = 0;
    let mut modified = false;
    let mut i = 0;
    while i < leaf.len() {
        let last = i + 1 == leaf.len();
        let left = &new[next..];
        let nthis = if last {
            left.len()
        } else {
            let nf = leaf[i + 1].first();
            left.iter().take_while(|&&t| t < nf).count()
        };
        if nthis == 0 {
            i += 1;
            continue;
        }
        let cur = &mut leaf[i];
        let curlast = *cur.items().last().unwrap();
        if last && curlast < left[0] && cur.seg.as_ref().is_some_and(|s| s.len() >= SEG_TARGET) {
            leaf.push(Seg {
                action: Action::Insert,
                seg: None,
                items: Some(left[..nthis].to_vec()),
            });
            return true;
        }
        let old = cur.items.take().unwrap();
        let merged = merge(&old, &left[..nthis]);
        if merged.len() != old.len() {
            cur.action = if merged.len() == nthis + old.len() && cur.action == Action::Unmodified {
                Action::AddItems
            } else {
                Action::Replace
            };
            cur.seg = None;
            modified = true;
            cur.items = Some(merged);
        } else {
            cur.items = Some(old);
        }
        next += nthis;
        if next == new.len() {
            break;
        }
        i += 1;
    }
    modified
}

struct Packed {
    needsplit: bool,
    remaining: Option<Tid>,
    lastleft: usize,
    lsize: usize,
    rsize: usize,
}

/// `leafRepackItems`.
fn repack(leaf: &mut Vec<Seg>) -> Packed {
    let mut pgused = 0;
    let mut out = Packed {
        needsplit: false,
        remaining: None,
        lastleft: 0,
        lsize: 0,
        rsize: 0,
    };
    let mut i = 0;
    while i < leaf.len() {
        if leaf[i].action != Action::Delete {
            if leaf[i].seg.is_none() {
                let items = leaf[i].items.clone().unwrap_or_default();
                let mut npacked = 0;
                if items.len() <= SEG_MAX {
                    let (s, n) = compress(&items, SEG_MAX);
                    leaf[i].seg = Some(s);
                    npacked = n;
                }
                if npacked != items.len() {
                    let (s, n) = compress(&items, SEG_TARGET);
                    leaf[i].seg = Some(s);
                    if leaf[i].action != Action::Insert {
                        leaf[i].action = Action::Replace;
                    }
                    leaf.insert(
                        i + 1,
                        Seg {
                            action: Action::Insert,
                            seg: None,
                            items: Some(items[n..].to_vec()),
                        },
                    );
                }
            }
            let small = leaf[i].seg.as_ref().unwrap().len() < SEG_MIN;
            if small && i + 1 < leaf.len() {
                let a = leaf[i].items().to_vec();
                let b = leaf[i + 1].items().to_vec();
                let next = &mut leaf[i + 1];
                next.items = Some(merge(&a, &b));
                next.seg = None;
                next.action = Action::Replace;
                if leaf[i].action == Action::Insert {
                    leaf.remove(i);
                    continue;
                }
                leaf[i].action = Action::Delete;
                leaf[i].seg = None;
            }
            leaf[i].items = None;
        }
        if leaf[i].action == Action::Delete {
            i += 1;
            continue;
        }
        let segsize = leaf[i].seg.as_ref().unwrap().len();
        if pgused + segsize > DATA_MAX {
            if !out.needsplit {
                out.lastleft = i - 1;
                out.needsplit = true;
                out.lsize = pgused;
                pgused = 0;
            } else {
                out.remaining = Some(seg_first(leaf[i].seg.as_ref().unwrap()));
                leaf.truncate(i);
                break;
            }
        }
        pgused += segsize;
        i += 1;
    }
    if out.needsplit {
        out.rsize = pgused;
    } else {
        out.lsize = pgused;
    }
    out
}

/// `ginVacuumPostingTreeLeaf`: data leaf page `p` without the TIDs `gone`
/// says are gone (`dataPlaceToPageLeafRecompress`), `None` if none were
/// there; and how many stayed.
pub(crate) fn vacuum_data_leaf(p: &[u8], gone: &dyn Fn(Tid) -> bool) -> (Option<Page>, usize) {
    let mut leaf = disassemble(p);
    let mut removed = false;
    let mut live = 0;
    for s in &mut leaf {
        let oldsize = s.seg.as_ref().map_or(DATA_MAX, |b| b.len());
        let items = s.items().to_vec();
        let kept: Vec<Tid> = items.iter().copied().filter(|&t| !gone(t)).collect();
        live += kept.len();
        s.items = None;
        if kept.len() != items.len() {
            removed = true;
            if kept.is_empty() {
                s.seg = None;
                s.action = Action::Delete;
            } else {
                s.seg = Some(compress(&kept, oldsize).0);
                s.action = Action::Replace;
            }
        }
    }
    if !removed {
        return (None, live);
    }
    let mut np: Page = new_page();
    np.copy_from_slice(p);
    if flags(p) & GIN_COMPRESSED == 0 {
        set_flags(&mut np[..], flags(p) | GIN_COMPRESSED);
        set_opaque_maxoff(&mut np[..], 0);
    }
    let mut at = DATA_START;
    for s in leaf.iter().filter(|s| s.action != Action::Delete) {
        let b = s.seg.as_ref().unwrap();
        np[at..at + b.len()].copy_from_slice(b);
        at += b.len();
    }
    set_data_size(&mut np[..], at - DATA_START);
    (Some(np), live)
}
