//! Inserting into a GiST index (src/backend/access/gist/gist.c
//! `gistdoinsert`, `gistplacetopage`, `gistfinishsplit`, gistutil.c
//! `gistchoose`). The descent widens downlinks on the way down; a full
//! page is split and the new downlinks go into its parent, splitting it
//! in turn if need be.
//!
//! With the pool lock held for the whole insert there are no concurrent
//! splits, so stock's LSN/NSN retry checks never fire and are left out.
//! A split a stock crash left without its downlinks (`F_FOLLOW_RIGHT`) is
//! finished when the descent meets it (`gistfixsplit`).

use super::split::SplitPage;
use super::*;

const INVALID_OFF: u16 = 0;

/// The pages of a split: block and downlink, left to right.
type SplitInfo = Vec<(u32, Vec<u8>)>;

/// `GISTInsertStack`, in an arena (`parent` is an index into it).
#[derive(Clone, Debug)]
struct Stk {
    blkno: u32,
    downlinkoffnum: u16,
    retry_from_parent: bool,
    parent: Option<usize>,
}

/// `gistinsert`: index heap row `tid` with column values `values`.
pub fn insert(x: &Transaction, ix: &GistIndex, values: &[Key], tid: Tid) -> Result<()> {
    let mut t = ix.form_tuple(values, true)?;
    write_tid(&mut t, 0, tid);
    let c = x.cluster();
    let mut pool = c.buffers.lock();
    let mut rel = Rel::new(&mut pool, c, ix);
    rel.x = Some(x);
    rel.prng ^= ((tid.0 as u64) << 16 | tid.1 as u64).wrapping_mul(0x9E37_79B9);
    rel.doinsert(t, 0, false)
}

impl Rel<'_> {
    /// `gistdoinsert`.
    pub(crate) fn doinsert(
        &mut self,
        itup: Vec<u8>,
        freespace: usize,
        is_build: bool,
    ) -> Result<()> {
        let mut st = vec![Stk {
            blkno: GIST_ROOT_BLKNO,
            downlinkoffnum: INVALID_OFF,
            retry_from_parent: false,
            parent: None,
        }];
        let mut cur = 0;
        loop {
            while st[cur].retry_from_parent {
                cur = st[cur].parent.expect("retry from the root");
            }
            let page = self.read(st[cur].blkno)?;
            if follow_right(&page[..]) {
                // a crash left the split of this page without its
                // downlinks: insert them, then go on from the parent
                let Some(parent) = st[cur].parent else {
                    return Err(incomplete_split());
                };
                self.fixsplit(&mut st, cur, freespace, is_build)?;
                cur = parent;
                continue;
            }
            if is_deleted(&page[..]) && st[cur].parent.is_some() {
                cur = st[cur].parent.unwrap();
                continue;
            }
            if !is_leaf(&page[..]) {
                let off = self.choose(&page[..], &itup)?;
                let idx = nbtree::item(&page[..], off).to_vec();
                if tuple_is_invalid(&idx) {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "index \"%s\" contains an inner tuple marked as invalid", &self.ix.name
                    )
                    .detail(
                        "This is caused by an incomplete page split at crash recovery before upgrading to PostgreSQL 9.1.",
                        vec![],
                    )
                    .hint("Please REINDEX it.", vec![]));
                }
                let child = downlink(&idx);
                if let Some(newtup) = self.ix.get_adjusted(&idx, &itup)?
                    && self.inserttuples(
                        &mut st,
                        cur,
                        vec![newtup],
                        off,
                        None,
                        freespace,
                        is_build,
                    )?
                {
                    if st[cur].blkno != GIST_ROOT_BLKNO {
                        cur = st[cur].parent.unwrap();
                    }
                    continue;
                }
                st.push(Stk {
                    blkno: child,
                    downlinkoffnum: off,
                    retry_from_parent: false,
                    parent: Some(cur),
                });
                cur = st.len() - 1;
            } else {
                self.inserttuples(
                    &mut st,
                    cur,
                    vec![itup],
                    INVALID_OFF,
                    None,
                    freespace,
                    is_build,
                )?;
                return Ok(());
            }
        }
    }

    /// `gistchoose`: the downlink of internal page `p` to insert `it`
    /// under (lowest penalty, column by column; ties broken at random).
    fn choose(&mut self, p: &[u8], it: &[u8]) -> Result<u16> {
        let ix = self.ix;
        let identry = ix.keys(it)?;
        let nkey = ix.nkey;
        let mut result = 1u16;
        let mut best = vec![-1.0f32; nkey];
        let mut keep_current_best: i32 = -1;
        let maxoff = page::max_offset(p);
        for i in 1..=maxoff {
            let keys = ix.keys(nbtree::item(p, i))?;
            let mut zero_penalty = true;
            let mut j = 0;
            while j < nkey {
                let usize_ = ix.penalty(j, &keys[j], &identry[j])?;
                if usize_ > 0.0 {
                    zero_penalty = false;
                }
                if best[j] < 0.0 || usize_ < best[j] {
                    result = i;
                    best[j] = usize_;
                    if j < nkey - 1 {
                        best[j + 1] = -1.0;
                    }
                    keep_current_best = -1;
                } else if best[j] == usize_ {
                    // equally good for this column: look at the next
                } else {
                    zero_penalty = false;
                    break;
                }
                j += 1;
            }
            if j == nkey && result != i {
                if keep_current_best == -1 {
                    keep_current_best = self.coin() as i32;
                }
                if keep_current_best == 0 {
                    result = i;
                    keep_current_best = -1;
                }
            }
            if zero_penalty {
                if keep_current_best == -1 {
                    keep_current_best = self.coin() as i32;
                }
                if keep_current_best == 1 {
                    break;
                }
            }
        }
        Ok(result)
    }

    /// `gistinserttuples`: true if the page split.
    #[allow(clippy::too_many_arguments)]
    fn inserttuples(
        &mut self,
        st: &mut Vec<Stk>,
        at: usize,
        tuples: Vec<Vec<u8>>,
        oldoffnum: u16,
        leftchild: Option<u32>,
        freespace: usize,
        is_build: bool,
    ) -> Result<bool> {
        if let Some(x) = self.x {
            crate::predicate::check_conflict_in(x, &self.ix.loc, None, Some(st[at].blkno))?;
        }
        let (is_split, splitinfo) = self.placetopage(
            st[at].blkno,
            freespace,
            tuples,
            oldoffnum,
            leftchild,
            true,
            is_build,
        )?;
        if !splitinfo.is_empty() {
            self.finishsplit(st, at, splitinfo, freespace, is_build)?;
        }
        Ok(is_split)
    }

    /// `gistplacetopage`: put `itup` on page `blkno` (replacing the tuple
    /// at `oldoffnum`, if valid), splitting it if they don't fit. Returns
    /// whether it split and, for a non-root split, each page's block and
    /// downlink.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn placetopage(
        &mut self,
        blkno: u32,
        freespace: usize,
        itup: Vec<Vec<u8>>,
        oldoffnum: u16,
        leftchild: Option<u32>,
        markfollowright: bool,
        is_build: bool,
    ) -> Result<(bool, SplitInfo)> {
        let mut pg = self.read(blkno)?;
        if follow_right(&pg[..]) {
            return Err(incomplete_split());
        }
        let is_leaf = is_leaf(&pg[..]);
        let recptr = if is_build { BUILD_LSN } else { 0 };
        let mut splitinfo = Vec::new();
        let is_split = nospace(&pg[..], &itup, oldoffnum, freespace);
        if is_split {
            let mut itvec = page_items(&pg[..]);
            if oldoffnum != INVALID_OFF {
                itvec.remove(oldoffnum as usize - 1);
            }
            itvec.extend(itup);
            let mut dist = self.ix.split(&itvec)?;
            let is_root = blkno == GIST_ROOT_BLKNO;
            let npage = dist.len() + is_root as usize;
            if npage > GIST_MAX_SPLIT_PAGES {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "GiST page split into too many halves (%d, maximum %d)",
                    npage as i32,
                    GIST_MAX_SPLIT_PAGES as i32
                ));
            }
            let (oldrlink, oldnsn) = if is_root {
                (INVALID_BLOCK, 0)
            } else {
                (rightlink(&pg[..]), nsn(&pg[..]))
            };
            let f = if is_leaf { F_LEAF } else { 0 };
            let mut blocks = Vec::with_capacity(dist.len());
            for i in 0..dist.len() {
                blocks.push(if i == 0 && !is_root {
                    blkno
                } else {
                    let b = self.alloc(f)?;
                    // matches gist.c gistplacetopage: PredicateLockPageSplit
                    crate::predicate::page_split(self.c, &self.ix.loc, blkno, b);
                    b
                });
            }
            for (d, &b) in dist.iter_mut().zip(&blocks) {
                set_downlink(&mut d.itup, b);
            }
            // (block, flags, tuples) of each page, the new root first
            let mut pages: Vec<(u32, u16, Vec<Vec<u8>>)> = Vec::new();
            if is_root {
                pages.push((
                    GIST_ROOT_BLKNO,
                    0,
                    dist.iter().map(|d| d.itup.clone()).collect(),
                ));
            } else {
                splitinfo = dist
                    .iter()
                    .zip(&blocks)
                    .map(|(d, &b)| (b, d.itup.clone()))
                    .collect();
            }
            for (SplitPage { list, .. }, &b) in dist.into_iter().zip(&blocks) {
                pages.push((b, f, list));
            }
            let n = pages.len();
            for k in 0..n {
                let (b, fl, items) = &pages[k];
                let mut p = new_page();
                init_page(&mut p[..], *fl);
                for (i, t) in items.iter().enumerate() {
                    if !nbtree::add_item(&mut p[..], t, tuple_size(t), i as u16 + 1) {
                        return Err(error!(
                            sqlstate::INTERNAL_ERROR,
                            "failed to add item to index page in \"%s\"", &self.ix.name
                        ));
                    }
                }
                let next = (k + 1 < n).then(|| pages[k + 1].0);
                match next {
                    Some(nb) if *b != GIST_ROOT_BLKNO => set_rightlink(&mut p[..], nb),
                    _ => set_rightlink(&mut p[..], oldrlink),
                }
                if next.is_some() && !is_root && markfollowright {
                    let f = flags(&p[..]);
                    set_flags(&mut p[..], f | F_FOLLOW_RIGHT);
                }
                set_nsn(&mut p[..], oldnsn);
                self.write(*b, &p[..])?;
            }
        } else {
            if oldoffnum != INVALID_OFF {
                if itup.len() == 1 {
                    if !nbtree::overwrite_item(
                        &mut pg[..],
                        oldoffnum,
                        &itup[0][..tuple_size(&itup[0])],
                    ) {
                        return Err(error!(
                            sqlstate::INTERNAL_ERROR,
                            "failed to add item to index page in \"%s\"", &self.ix.name
                        ));
                    }
                } else {
                    crate::gin::delete_item(&mut pg[..], oldoffnum);
                    fill_buffer(&mut pg[..], &itup)?;
                }
            } else {
                fill_buffer(&mut pg[..], &itup)?;
            }
            self.write(blkno, &pg[..])?;
        }
        if let Some(lc) = leftchild {
            let mut lp = self.read(lc)?;
            set_nsn(&mut lp[..], recptr);
            let f = flags(&lp[..]);
            set_flags(&mut lp[..], f & !F_FOLLOW_RIGHT);
            self.write(lc, &lp[..])?;
        }
        Ok((is_split, splitinfo))
    }

    /// `gistfinishsplit`: insert the downlinks of the pages `at` split
    /// into (`splitinfo`, left to right) into its parent.
    fn finishsplit(
        &mut self,
        st: &mut Vec<Stk>,
        at: usize,
        splitinfo: Vec<(u32, Vec<u8>)>,
        freespace: usize,
        is_build: bool,
    ) -> Result<()> {
        for pos in (2..splitinfo.len()).rev() {
            let (rb, rd) = &splitinfo[pos];
            let (lb, _) = &splitinfo[pos - 1];
            let _ = rb;
            self.find_correct_parent(st, at)?;
            let parent = st[at].parent.unwrap();
            if self.inserttuples(
                st,
                parent,
                vec![rd.clone()],
                INVALID_OFF,
                Some(*lb),
                freespace,
                is_build,
            )? {
                st[at].downlinkoffnum = INVALID_OFF;
            }
        }
        let (lb, ld) = &splitinfo[0];
        let (_, rd) = &splitinfo[1];
        self.find_correct_parent(st, at)?;
        let parent = st[at].parent.unwrap();
        let off = st[at].downlinkoffnum;
        self.inserttuples(
            st,
            parent,
            vec![ld.clone(), rd.clone()],
            off,
            Some(*lb),
            freespace,
            is_build,
        )?;
        st[at].downlinkoffnum = INVALID_OFF;
        st[at].retry_from_parent = true;
        Ok(())
    }

    /// `gistfixsplit`: finish the incomplete split of `st[at]`: a
    /// downlink for each page of its rightlink chain, into the parent.
    fn fixsplit(
        &mut self,
        st: &mut Vec<Stk>,
        at: usize,
        freespace: usize,
        is_build: bool,
    ) -> Result<()> {
        // stock: ereport(LOG); ponytail: goes to the server's stderr
        let m = errors::report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "fixing incomplete split in index \"%s\", block %u",
            &self.ix.name,
            st[at].blkno
        );
        eprintln!("{m}");
        let mut splitinfo = Vec::new();
        let mut blk = st[at].blkno;
        loop {
            let p = self.read(blk)?;
            let dl = self.formdownlink(st, at, blk, &p[..])?;
            splitinfo.push((blk, dl));
            if !follow_right(&p[..]) {
                break;
            }
            blk = rightlink(&p[..]);
        }
        self.finishsplit(st, at, splitinfo, freespace, is_build)
    }

    /// `gistformdownlink`: the union of page `p`'s (block `blk`) tuples,
    /// as a downlink to it. An empty page gets a copy of the downlink of
    /// `st[at]`, the page that was split.
    fn formdownlink(
        &mut self,
        st: &mut Vec<Stk>,
        at: usize,
        blk: u32,
        p: &[u8],
    ) -> Result<Vec<u8>> {
        let mut dl: Option<Vec<u8>> = None;
        for i in 1..=page::max_offset(p) {
            let t = nbtree::item(p, i);
            dl = Some(match dl {
                None => t[..tuple_size(t)].to_vec(),
                Some(d) => self.ix.get_adjusted(&d, t)?.unwrap_or(d),
            });
        }
        let mut dl = match dl {
            Some(d) => d,
            None => {
                self.find_correct_parent(st, at)?;
                let pp = self.read(st[st[at].parent.unwrap()].blkno)?;
                let t = nbtree::item(&pp[..], st[at].downlinkoffnum);
                t[..tuple_size(t)].to_vec()
            }
        };
        set_downlink(&mut dl, blk);
        Ok(dl)
    }

    /// `gistFindCorrectParent`: make `st[child].parent` the page holding
    /// the child's downlink and `downlinkoffnum` its offset.
    fn find_correct_parent(&mut self, st: &mut Vec<Stk>, child: usize) -> Result<()> {
        let parent = st[child].parent.unwrap();
        let cblk = st[child].blkno;
        let mut p = self.read(st[parent].blkno)?;
        let off = st[child].downlinkoffnum;
        if off != INVALID_OFF
            && off <= page::max_offset(&p[..])
            && downlink(nbtree::item(&p[..], off)) == cblk
        {
            return Ok(());
        }
        loop {
            for i in 1..=page::max_offset(&p[..]) {
                if downlink(nbtree::item(&p[..], i)) == cblk {
                    st[child].downlinkoffnum = i;
                    return Ok(());
                }
            }
            let next = rightlink(&p[..]);
            st[parent].blkno = next;
            st[parent].downlinkoffnum = INVALID_OFF;
            if next == INVALID_BLOCK {
                break;
            }
            p = self.read(next)?;
        }
        let (np, off) = self.find_path(st, cblk)?;
        st[child].parent = Some(np);
        st[child].downlinkoffnum = off;
        self.find_correct_parent(st, child)
    }

    /// `gistFindPath`: a breadth-first search from the root for the page
    /// with `child`'s downlink; pushes that path and returns its last
    /// entry and the downlink's offset.
    fn find_path(&mut self, st: &mut Vec<Stk>, child: u32) -> Result<(usize, u16)> {
        let top = st.len();
        st.push(Stk {
            blkno: GIST_ROOT_BLKNO,
            downlinkoffnum: INVALID_OFF,
            retry_from_parent: false,
            parent: None,
        });
        let mut fifo = std::collections::VecDeque::from([top]);
        while let Some(t) = fifo.pop_front() {
            let p = self.read(st[t].blkno)?;
            if is_leaf(&p[..]) {
                break;
            }
            if follow_right(&p[..]) {
                return Err(incomplete_split());
            }
            for i in 1..=page::max_offset(&p[..]) {
                let b = downlink(nbtree::item(&p[..], i));
                if b == child {
                    return Ok((t, i));
                }
                st.push(Stk {
                    blkno: b,
                    downlinkoffnum: i,
                    retry_from_parent: false,
                    parent: Some(t),
                });
                fifo.push_back(st.len() - 1);
            }
        }
        Err(error!(
            sqlstate::INTERNAL_ERROR,
            "failed to re-find parent of a page in index \"%s\", block %u", &self.ix.name, child
        ))
    }
}

/// `gistnospace`.
fn nospace(p: &[u8], itvec: &[Vec<u8>], todelete: u16, freespace: usize) -> bool {
    let size: usize = freespace + itvec.iter().map(|t| tuple_size(t) + ITEMID).sum::<usize>();
    let deleted = if todelete != INVALID_OFF {
        tuple_size(nbtree::item(p, todelete)) + ITEMID
    } else {
        0
    };
    nbtree::free_space(p) + deleted < size
}

fn incomplete_split() -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "concurrent GiST page split was incomplete"
    )
}
