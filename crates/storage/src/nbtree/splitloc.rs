//! Choosing where to split a page (src/backend/access/nbtree/
//! nbtsplitloc.c `_bt_findsplitloc`), with src/include/lib/
//! sort_template.h's quicksort (`pg_qsort`): the candidates are sorted
//! with an unstable sort, so the same algorithm gives the same split.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Strategy {
    Default,
    ManyDuplicates,
    SingleValue,
}

#[derive(Clone, Copy, Debug)]
struct SplitPoint {
    curdelta: i16,
    leftfree: i16,
    rightfree: i16,
    firstrightoff: u16,
    newitemonleft: bool,
}

struct State<'a> {
    ix: &'a BtIndex,
    origpage: &'a [u8],
    newitem: &'a [u8],
    /// Includes the line pointer.
    newitemsz: usize,
    is_leaf: bool,
    is_rightmost: bool,
    newitemoff: u16,
    leftspace: i32,
    rightspace: i32,
    olddataitemstotal: i32,
    minfirstrightsz: usize,
    splits: Vec<SplitPoint>,
    interval: usize,
}

/// `_bt_findsplitloc`: the first item to go on the right page, and
/// whether the new item goes on the left.
pub(crate) fn findsplitloc(
    ix: &BtIndex,
    origpage: &[u8],
    newitemoff: u16,
    newitemsz: usize,
    newitem: &[u8],
) -> Result<(u16, bool)> {
    let maxoff = page::max_offset(origpage);
    let leftspace = (BLCKSZ - page::HEADER_SIZE - maxalign(OPAQUE)) as i32;
    let mut rightspace = leftspace;
    if !is_rightmost(origpage) {
        let id = page::item_id(origpage, P_HIKEY);
        rightspace -= (maxalign(id.len as usize) + ITEMID) as i32;
    }
    let olddataitemstotal = rightspace - exact_free_space(origpage) as i32;
    let leaffillfactor = ix.fillfactor;
    let mut st = State {
        ix,
        origpage,
        newitem,
        newitemsz: newitemsz + ITEMID,
        is_leaf: is_leaf(origpage),
        is_rightmost: is_rightmost(origpage),
        newitemoff,
        leftspace,
        rightspace,
        olddataitemstotal,
        minfirstrightsz: usize::MAX,
        splits: Vec::with_capacity(maxoff as usize),
        interval: 0,
    };
    let mut olddataitemstoleft = 0i32;
    for off in first_data_key(origpage)..=maxoff {
        let itemsz = maxalign(page::item_id(origpage, off).len as usize) + ITEMID;
        if off < newitemoff {
            st.recsplitloc(off, false, olddataitemstoleft, itemsz);
        } else if off > newitemoff {
            st.recsplitloc(off, true, olddataitemstoleft, itemsz);
        } else {
            st.recsplitloc(off, false, olddataitemstoleft, itemsz);
            st.recsplitloc(off, true, olddataitemstoleft, itemsz);
        }
        olddataitemstoleft += itemsz as i32;
    }
    if newitemoff > maxoff {
        st.recsplitloc(newitemoff, false, st.olddataitemstotal, 0);
    }
    if st.splits.is_empty() {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "could not find a feasible split point for index \"%s\"", &ix.name
        ));
    }
    let (mut usemult, mut fillfactormult);
    if !st.is_leaf {
        usemult = st.is_rightmost;
        fillfactormult = BTREE_NONLEAF_FILLFACTOR as f64 / 100.0;
    } else if st.is_rightmost {
        usemult = true;
        fillfactormult = leaffillfactor as f64 / 100.0;
    } else if let Some(mult) = st.afternewitemoff(maxoff, leaffillfactor)? {
        usemult = mult;
        if usemult {
            fillfactormult = leaffillfactor as f64 / 100.0;
        } else {
            if st
                .splits
                .iter()
                .any(|s| s.newitemonleft && newitemoff == s.firstrightoff)
            {
                return Ok((newitemoff, true));
            }
            fillfactormult = 0.50;
        }
    } else {
        usemult = false;
        fillfactormult = 0.50;
    }
    let leftpage = st.splits[0];
    let rightpage = st.splits[st.splits.len() - 1];
    st.deltasortsplits(fillfactormult, usemult);
    st.interval = st.defaultinterval();
    let (perfectpenalty, strategy) = st.strategy(&leftpage, &rightpage)?;
    match strategy {
        Strategy::Default => {}
        Strategy::ManyDuplicates => st.interval = st.splits.len(),
        Strategy::SingleValue => {
            usemult = true;
            fillfactormult = BTREE_SINGLEVAL_FILLFACTOR as f64 / 100.0;
            st.deltasortsplits(fillfactormult, usemult);
            st.interval = 1;
        }
    }
    st.bestsplitloc(perfectpenalty, strategy)
}

impl State<'_> {
    /// `_bt_recsplitloc`.
    fn recsplitloc(
        &mut self,
        firstrightoff: u16,
        newitemonleft: bool,
        olddataitemstoleft: i32,
        firstrightofforigpagetuplesz: usize,
    ) {
        let newitemisfirstright = firstrightoff == self.newitemoff && !newitemonleft;
        let mut postingsz = 0usize;
        let firstrightsz = if newitemisfirstright {
            self.newitemsz
        } else {
            let sz = firstrightofforigpagetuplesz;
            if self.is_leaf && sz > 64 {
                let t = item(self.origpage, firstrightoff);
                if is_posting(t) {
                    postingsz = tuple_size(t) - posting_offset(t);
                }
            }
            sz
        };
        let mut leftfree = (self.leftspace - olddataitemstoleft) as i16;
        let mut rightfree =
            (self.rightspace - (self.olddataitemstotal - olddataitemstoleft)) as i16;
        if self.is_leaf {
            leftfree = leftfree.wrapping_sub((firstrightsz + TID_ALIGNED - postingsz) as i16);
        } else {
            leftfree = leftfree.wrapping_sub(firstrightsz as i16);
        }
        if newitemonleft {
            leftfree = leftfree.wrapping_sub(self.newitemsz as i16);
        } else {
            rightfree = rightfree.wrapping_sub(self.newitemsz as i16);
        }
        if !self.is_leaf {
            rightfree = rightfree
                .wrapping_add(firstrightsz as i16)
                .wrapping_sub((maxalign(ITUP_HDR) + ITEMID) as i16);
        }
        if leftfree >= 0 && rightfree >= 0 {
            self.minfirstrightsz = self.minfirstrightsz.min(firstrightsz);
            self.splits.push(SplitPoint {
                curdelta: 0,
                leftfree,
                rightfree,
                firstrightoff,
                newitemonleft,
            });
        }
    }

    /// `_bt_deltasortsplits`.
    fn deltasortsplits(&mut self, fillfactormult: f64, usemult: bool) {
        for s in &mut self.splits {
            let delta = if usemult {
                (fillfactormult * s.leftfree as f64 - (1.0 - fillfactormult) * s.rightfree as f64)
                    as i16
            } else {
                s.leftfree.wrapping_sub(s.rightfree)
            };
            s.curdelta = delta.wrapping_abs();
        }
        pg_qsort(&mut self.splits, &|a, b| a.curdelta.cmp(&b.curdelta) as i32);
    }

    /// `_bt_afternewitemoff`: `Some(usemult)` if the new item looks like
    /// part of a run of ascending insertions into a composite index.
    fn afternewitemoff(&self, maxoff: u16, leaffillfactor: usize) -> Result<Option<bool>> {
        let nkeyatts = self.ix.nkeyatts();
        if nkeyatts == 1
            || self.newitemoff == P_FIRSTKEY
            || self.newitemsz != self.minfirstrightsz
            || self.newitemsz as i64 * (maxoff as i64 - 1) != self.olddataitemstotal as i64
            || self.newitemsz > maxalign(ITUP_HDR + 8 * 2) + ITEMID
        {
            return Ok(None);
        }
        if self.newitemoff > maxoff {
            let tup = item(self.origpage, maxoff);
            let keep = keep_natts_fast(self.ix, tup, self.newitem)?;
            return Ok((keep > 1 && keep <= nkeyatts).then_some(true));
        }
        let tup = item(self.origpage, self.newitemoff - 1);
        if is_posting(tup) || !adjacenthtid(read_tid(tup, 0), read_tid(self.newitem, 0)) {
            return Ok(None);
        }
        let keep = keep_natts_fast(self.ix, tup, self.newitem)?;
        if keep > 1 && keep <= nkeyatts {
            let interp = self.newitemoff as f64 / (maxoff as f64 + 1.0);
            let leaffillfactormult = leaffillfactor as f64 / 100.0;
            return Ok(Some(interp > leaffillfactormult));
        }
        Ok(None)
    }

    /// `_bt_bestsplitloc`.
    fn bestsplitloc(&self, perfectpenalty: usize, strategy: Strategy) -> Result<(u16, bool)> {
        let highsplit = self.interval.min(self.splits.len());
        let mut bestpenalty = usize::MAX;
        let mut lowsplit = 0;
        for i in 0..highsplit {
            let penalty = self.split_penalty(&self.splits[i])?;
            if penalty < bestpenalty {
                bestpenalty = penalty;
                lowsplit = i;
            }
            if penalty <= perfectpenalty {
                break;
            }
        }
        let mut fin = self.splits[lowsplit];
        if strategy == Strategy::ManyDuplicates
            && !self.is_rightmost
            && !fin.newitemonleft
            && fin.firstrightoff >= self.newitemoff
            && fin.firstrightoff < self.newitemoff + 9
        {
            fin = self.splits[0];
        }
        Ok((fin.firstrightoff, fin.newitemonleft))
    }

    /// `_bt_defaultinterval`.
    fn defaultinterval(&self) -> usize {
        let dist = if self.is_leaf { 0.050 } else { 0.075 };
        let tolerance = (self.olddataitemstotal as f64 * dist) as i16;
        let opt = self.splits[0];
        let lowleftfree = opt.leftfree.wrapping_sub(tolerance);
        let lowrightfree = opt.rightfree.wrapping_sub(tolerance);
        let highleftfree = opt.leftfree.wrapping_add(tolerance);
        let highrightfree = opt.rightfree.wrapping_add(tolerance);
        for (i, s) in self.splits.iter().enumerate().skip(1) {
            if s.leftfree < lowleftfree
                || s.rightfree < lowrightfree
                || s.leftfree > highleftfree
                || s.rightfree > highrightfree
            {
                return i;
            }
        }
        self.splits.len()
    }

    /// `_bt_strategy`.
    fn strategy(&self, leftpage: &SplitPoint, rightpage: &SplitPoint) -> Result<(usize, Strategy)> {
        let nkeyatts = self.ix.nkeyatts();
        if !self.is_leaf {
            return Ok((self.minfirstrightsz, Strategy::Default));
        }
        let (li, ri) = self.interval_edges();
        let perfect = keep_natts_fast(self.ix, self.lastleft(&li), self.firstright(&ri))?;
        if perfect <= nkeyatts {
            return Ok((perfect, Strategy::Default));
        }
        let perfect =
            keep_natts_fast(self.ix, self.lastleft(leftpage), self.firstright(rightpage))?;
        if perfect <= nkeyatts {
            return Ok((nkeyatts, Strategy::ManyDuplicates));
        }
        if self.is_rightmost {
            return Ok((perfect, Strategy::SingleValue));
        }
        let hikey = item(self.origpage, P_HIKEY);
        let p = keep_natts_fast(self.ix, hikey, self.newitem)?;
        Ok(if p <= nkeyatts {
            (p, Strategy::SingleValue)
        } else {
            (p, Strategy::Default)
        })
    }

    /// `_bt_interval_edges`.
    fn interval_edges(&self) -> (SplitPoint, SplitPoint) {
        let highsplit = self.interval.min(self.splits.len());
        let opt = self.splits[0];
        let (mut l, mut r) = (None, None);
        for i in (0..highsplit).rev() {
            let d = self.splits[i];
            if d.firstrightoff < opt.firstrightoff {
                l = l.or(Some(d));
            } else if d.firstrightoff > opt.firstrightoff {
                r = r.or(Some(d));
            } else if !d.newitemonleft && opt.newitemonleft {
                l = l.or(Some(d));
            } else if d.newitemonleft && !opt.newitemonleft {
                r = r.or(Some(d));
            } else {
                l = l.or(Some(d));
                r = r.or(Some(d));
            }
            if let (Some(l), Some(r)) = (l, r) {
                return (l, r);
            }
        }
        unreachable!("interval edges")
    }

    /// `_bt_split_penalty`.
    fn split_penalty(&self, s: &SplitPoint) -> Result<usize> {
        if !self.is_leaf {
            if !s.newitemonleft && s.firstrightoff == self.newitemoff {
                return Ok(self.newitemsz);
            }
            let id = page::item_id(self.origpage, s.firstrightoff);
            return Ok(maxalign(id.len as usize) + ITEMID);
        }
        keep_natts_fast(self.ix, self.lastleft(s), self.firstright(s))
    }

    fn lastleft(&self, s: &SplitPoint) -> &[u8] {
        if s.newitemonleft && s.firstrightoff == self.newitemoff {
            return self.newitem;
        }
        item(self.origpage, s.firstrightoff - 1)
    }

    fn firstright(&self, s: &SplitPoint) -> &[u8] {
        if !s.newitemonleft && s.firstrightoff == self.newitemoff {
            return self.newitem;
        }
        item(self.origpage, s.firstrightoff)
    }
}

/// `_bt_adjacenthtid`.
fn adjacenthtid(low: Tid, high: Tid) -> bool {
    low.0 == high.0 || (low.0 + 1 == high.0 && high.1 == 1)
}

/// `pg_qsort` (src/include/lib/sort_template.h): Bentley & McIlroy's
/// quicksort with an insertion sort for small inputs and a presorted check.
pub(crate) fn pg_qsort<T: Copy>(a: &mut [T], cmp: &dyn Fn(&T, &T) -> i32) {
    let mut lo = 0usize;
    let mut n = a.len();
    loop {
        let v = &mut a[lo..lo + n];
        if n < 7 {
            for pm in 1..n {
                let mut pl = pm;
                while pl > 0 && cmp(&v[pl - 1], &v[pl]) > 0 {
                    v.swap(pl, pl - 1);
                    pl -= 1;
                }
            }
            return;
        }
        if (1..n).all(|i| cmp(&v[i - 1], &v[i]) <= 0) {
            return;
        }
        let med3 = |v: &[T], a: usize, b: usize, c: usize| -> usize {
            if cmp(&v[a], &v[b]) < 0 {
                if cmp(&v[b], &v[c]) < 0 {
                    b
                } else if cmp(&v[a], &v[c]) < 0 {
                    c
                } else {
                    a
                }
            } else if cmp(&v[b], &v[c]) > 0 {
                b
            } else if cmp(&v[a], &v[c]) < 0 {
                a
            } else {
                c
            }
        };
        let mut pm = n / 2;
        if n > 7 {
            let mut pl = 0;
            let mut pn = n - 1;
            if n > 40 {
                let d = n / 8;
                pl = med3(v, pl, pl + d, pl + 2 * d);
                pm = med3(v, pm - d, pm, pm + d);
                pn = med3(v, pn - 2 * d, pn - d, pn);
            }
            pm = med3(v, pl, pm, pn);
        }
        v.swap(0, pm);
        let (mut pa, mut pb) = (1usize, 1usize);
        let (mut pc, mut pd) = (n as isize - 1, n as isize - 1);
        loop {
            while pb as isize <= pc {
                let r = cmp(&v[pb], &v[0]);
                if r > 0 {
                    break;
                }
                if r == 0 {
                    v.swap(pa, pb);
                    pa += 1;
                }
                pb += 1;
            }
            while pb as isize <= pc {
                let r = cmp(&v[pc as usize], &v[0]);
                if r < 0 {
                    break;
                }
                if r == 0 {
                    v.swap(pc as usize, pd as usize);
                    pd -= 1;
                }
                pc -= 1;
            }
            if pb as isize > pc {
                break;
            }
            v.swap(pb, pc as usize);
            pb += 1;
            pc -= 1;
        }
        let pn = n;
        let d1 = pa.min(pb - pa);
        for i in 0..d1 {
            v.swap(i, pb - d1 + i);
        }
        let (pc, pd) = ((pc + 1) as usize, (pd + 1) as usize); // as exclusive ends
        // C: d1 = Min(pd - pc, pn - pd - 1) with pd, pc pointing at elements.
        let d1b = (pd - pc).min(pn - pd);
        for i in 0..d1b {
            v.swap(pb + i, pn - d1b + i);
        }
        let d1 = pb - pa;
        let d2 = pd - pc;
        if d1 <= d2 {
            pg_qsort(&mut v[..d1], cmp);
            lo += pn - d2;
            n = d2;
        } else {
            pg_qsort(&mut v[pn - d2..], cmp);
            n = d1;
        }
    }
}
