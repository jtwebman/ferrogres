//! Searching a GiST index (src/backend/access/gist/gistget.c,
//! gistscan.c, lib/pairingheap.c): pages are visited best-first from a
//! pairing heap ordered by the ORDER BY distances (heap tuples before
//! pages on ties), exactly as stock does, so equal distances come out in
//! stock's order. Without ORDER BY a page's matches come out in page
//! order as soon as the page is read.
//!
//! ponytail: the whole result is computed at the first call under one
//! hold of the pool lock (no concurrent split can be half-seen); a LIMIT
//! over a KNN scan still reads every page the search reaches.

use super::*;
use std::cmp::Ordering;

/// What a scan key tests on its column.
#[derive(Clone, Debug)]
pub enum KeyTest {
    IsNull,
    IsNotNull,
    /// `col op arg` through the consistent function.
    Op {
        strategy: u16,
        subtype: u32,
        arg: Datum,
    },
}

/// A scan key (`ScanKeyData`): 1-based column and test.
#[derive(Clone, Debug)]
pub struct ScanKey {
    pub attno: usize,
    pub test: KeyTest,
}

/// An ORDER BY key: `col <-> arg` (`None`: a NULL argument).
#[derive(Clone, Debug)]
pub struct OrderBy {
    pub attno: usize,
    pub strategy: u16,
    pub subtype: u32,
    pub arg: Option<Datum>,
}

/// One heap row a scan returns.
#[derive(Clone, Debug)]
pub struct Hit {
    pub tid: Tid,
    /// The quals must be rechecked on the heap row.
    pub recheck: bool,
    /// The distances are lower bounds (`recheckDistances`).
    pub recheck_distances: bool,
    pub distances: Vec<Option<f64>>,
    /// For an index-only scan: the index columns (`gistFetchTuple`;
    /// `None` where the opclass can't give the value back).
    pub itup: Option<Vec<Key>>,
}

/// What to collect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    /// `gistgetbitmap`.
    Bitmap,
    /// `gistgettuple` (ordered when there are ORDER BY keys).
    Tuples { want_itup: bool },
}

/// `lib/pairingheap.c` over an arena: a max-heap by `cmp`.
pub struct PairingHeap<T> {
    nodes: Vec<PNode<T>>,
    root: Option<usize>,
}

struct PNode<T> {
    val: Option<T>,
    first_child: Option<usize>,
    next_sibling: Option<usize>,
}

impl<T> Default for PairingHeap<T> {
    fn default() -> Self {
        PairingHeap {
            nodes: Vec::new(),
            root: None,
        }
    }
}

impl<T> PairingHeap<T> {
    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    fn merge(
        &mut self,
        a: Option<usize>,
        b: Option<usize>,
        cmp: &mut dyn FnMut(&T, &T) -> i32,
    ) -> Option<usize> {
        let (Some(mut a), Some(mut b)) = (a, b) else {
            return a.or(b);
        };
        if cmp(
            self.nodes[a].val.as_ref().unwrap(),
            self.nodes[b].val.as_ref().unwrap(),
        ) < 0
        {
            std::mem::swap(&mut a, &mut b);
        }
        self.nodes[b].next_sibling = self.nodes[a].first_child;
        self.nodes[a].first_child = Some(b);
        Some(a)
    }

    /// `pairingheap_add`.
    pub fn add(&mut self, v: T, cmp: &mut dyn FnMut(&T, &T) -> i32) {
        self.nodes.push(PNode {
            val: Some(v),
            first_child: None,
            next_sibling: None,
        });
        let n = self.nodes.len() - 1;
        self.root = self.merge(self.root, Some(n), cmp);
        let r = self.root.unwrap();
        self.nodes[r].next_sibling = None;
    }

    /// `pairingheap_first`.
    pub fn first(&self) -> Option<&T> {
        self.root.and_then(|r| self.nodes[r].val.as_ref())
    }

    /// `pairingheap_remove_first`.
    pub fn remove_first(&mut self, cmp: &mut dyn FnMut(&T, &T) -> i32) -> Option<T> {
        let r = self.root?;
        let children = self.nodes[r].first_child;
        self.root = self.merge_children(children, cmp);
        if let Some(nr) = self.root {
            self.nodes[nr].next_sibling = None;
        }
        self.nodes[r].val.take()
    }

    fn merge_children(
        &mut self,
        children: Option<usize>,
        cmp: &mut dyn FnMut(&T, &T) -> i32,
    ) -> Option<usize> {
        let c = children?;
        if self.nodes[c].next_sibling.is_none() {
            return Some(c);
        }
        let mut next = Some(c);
        let mut pairs: Option<usize> = None;
        while let Some(curr) = next {
            let Some(sib) = self.nodes[curr].next_sibling else {
                self.nodes[curr].next_sibling = pairs;
                pairs = Some(curr);
                break;
            };
            next = self.nodes[sib].next_sibling;
            let m = self.merge(Some(curr), Some(sib), cmp).unwrap();
            self.nodes[m].next_sibling = pairs;
            pairs = Some(m);
        }
        let mut newroot = pairs;
        let mut next = pairs.and_then(|p| self.nodes[p].next_sibling);
        while let Some(curr) = next {
            next = self.nodes[curr].next_sibling;
            newroot = self.merge(newroot, Some(curr), cmp);
        }
        newroot
    }
}

/// `GISTSearchItem`.
struct Item {
    /// A page and the LSN of its parent, or a heap row.
    page: Option<(u32, u64)>,
    hit: Option<Hit>,
    distances: Vec<Option<f64>>,
}

/// `pairingheap_GISTSearchItem_cmp`.
fn item_cmp(a: &Item, b: &Item) -> i32 {
    for (x, y) in a.distances.iter().zip(&b.distances) {
        match (x, y) {
            (None, Some(_)) => return -1,
            (Some(_), None) => return 1,
            (Some(x), Some(y)) => {
                let c = -(types::float8_cmp(*x, *y) as i32);
                if c != 0 {
                    return c;
                }
            }
            (None, None) => {}
        }
    }
    match (a.page.is_none(), b.page.is_none()) {
        (true, false) => 1,
        (false, true) => -1,
        _ => 0,
    }
}

struct Search<'a, 'b> {
    rel: &'b Rel<'a>,
    keys: &'b [ScanKey],
    orderbys: &'b [OrderBy],
    mode: Mode,
    queue: PairingHeap<Item>,
    out: Vec<Hit>,
    ssi: Option<u64>,
}

/// The heap rows of index `ix` matching every key, in the order stock's
/// scan returns them. Serializable transaction `ssi` (if any) SIREAD-locks
/// each page read.
pub fn search(
    c: &Cluster,
    ix: &GistIndex,
    keys: &[ScanKey],
    orderbys: &[OrderBy],
    mode: Mode,
    ssi: Option<u64>,
) -> Result<Vec<Hit>> {
    let mut pool = c.buffers.share(&c.io);
    let rel = Rel::new(&mut pool, c, ix);
    let mut s = Search {
        rel: &rel,
        keys,
        orderbys,
        mode,
        queue: PairingHeap::default(),
        out: Vec::new(),
        ssi,
    };
    s.scan_page(GIST_ROOT_BLKNO, 0, &vec![None; orderbys.len()])?;
    while let Some(it) = s.queue.remove_first(&mut item_cmp) {
        match (it.page, it.hit) {
            (_, Some(h)) => s.out.push(h),
            (Some((blk, lsn)), None) => s.scan_page(blk, lsn, &it.distances)?,
            _ => {}
        }
    }
    Ok(s.out)
}

impl Search<'_, '_> {
    /// `gistScanPage`.
    fn scan_page(&mut self, blk: u32, parentlsn: u64, mydist: &[Option<f64>]) -> Result<()> {
        crate::predicate::lock_page(self.rel.c, self.ssi, &self.rel.ix.loc, Some(blk));
        let p = self.rel.read(blk)?;
        let lsn = page::header(&p[..]).lsn;
        let rl = rightlink(&p[..]);
        if parentlsn != 0
            && (follow_right(&p[..]) || parentlsn < nsn(&p[..]))
            && rl != INVALID_BLOCK
        {
            self.queue.add(
                Item {
                    page: Some((rl, parentlsn)),
                    hit: None,
                    distances: mydist.to_vec(),
                },
                &mut item_cmp,
            );
        }
        if is_deleted(&p[..]) {
            return Ok(());
        }
        let leaf = is_leaf(&p[..]);
        let ix = self.rel.ix;
        for i in 1..=page::max_offset(&p[..]) {
            if page::item_id(&p[..], i).flags == page::LP_DEAD {
                continue;
            }
            let t = nbtree::item(&p[..], i);
            let Some((recheck, recheck_dist, dist)) = self.keytest(t, leaf)? else {
                continue;
            };
            let want_itup = matches!(self.mode, Mode::Tuples { want_itup: true });
            if leaf {
                let hit = Hit {
                    tid: heap_tid(t),
                    recheck,
                    recheck_distances: recheck_dist,
                    distances: dist.clone(),
                    itup: if want_itup { Some(fetch(ix, t)?) } else { None },
                };
                if self.mode == Mode::Bitmap || self.orderbys.is_empty() {
                    self.out.push(hit);
                } else {
                    self.queue.add(
                        Item {
                            page: None,
                            hit: Some(hit),
                            distances: dist,
                        },
                        &mut item_cmp,
                    );
                }
            } else {
                self.queue.add(
                    Item {
                        page: Some((downlink(t), lsn)),
                        hit: None,
                        distances: dist,
                    },
                    &mut item_cmp,
                );
            }
        }
        Ok(())
    }

    /// `gistindex_keytest`: `None` if the tuple can't match, else
    /// (recheck, recheck distances, distances).
    #[allow(clippy::type_complexity)]
    fn keytest(&self, t: &[u8], leaf: bool) -> Result<Option<(bool, bool, Vec<Option<f64>>)>> {
        let ix = self.rel.ix;
        if tuple_is_invalid(t) {
            if leaf {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "invalid GiST tuple found on leaf page"
                ));
            }
            return Ok(Some((
                false,
                false,
                vec![Some(f64::NEG_INFINITY); self.orderbys.len()],
            )));
        }
        let cols = nbtree::deform(t, ix.key_atts(), ix.nkey)?;
        let mut recheck = false;
        for k in self.keys {
            let v = &cols[k.attno - 1];
            match &k.test {
                KeyTest::IsNull => {
                    if leaf && v.is_some() {
                        return Ok(None);
                    }
                }
                KeyTest::IsNotNull => {
                    if v.is_none() {
                        return Ok(None);
                    }
                }
                KeyTest::Op {
                    strategy,
                    subtype,
                    arg,
                } => {
                    let Some(d) = v else { return Ok(None) };
                    let op = &ix.ops[k.attno - 1];
                    let de = op.decompress(d)?;
                    let (ok, r) = op.consistent(&de, arg, *strategy, *subtype, leaf)?;
                    if !ok {
                        return Ok(None);
                    }
                    recheck |= r;
                }
            }
        }
        let mut recheck_dist = false;
        let mut dist = Vec::with_capacity(self.orderbys.len());
        for o in self.orderbys {
            match (&o.arg, &cols[o.attno - 1]) {
                (Some(a), Some(d)) => {
                    let op = &ix.ops[o.attno - 1];
                    let de = op.decompress(d)?;
                    let (v, r) = op.distance(&de, a, o.strategy, o.subtype, leaf)?;
                    recheck_dist |= r;
                    dist.push(Some(v));
                }
                _ => dist.push(None),
            }
        }
        Ok(Some((recheck, recheck_dist, dist)))
    }
}

/// `gistFetchTuple`: a leaf tuple's columns as the heap has them.
fn fetch(ix: &GistIndex, t: &[u8]) -> Result<Vec<Key>> {
    let cols = ix.columns(t)?;
    cols.into_iter()
        .enumerate()
        .map(|(i, v)| {
            if i >= ix.nkey {
                return Ok(v);
            }
            let op = &ix.ops[i];
            if op.has_fetch() {
                v.map(|d| op.fetch(&d)).transpose()
            } else if !op.has_compress() {
                Ok(v)
            } else {
                Ok(None)
            }
        })
        .collect()
}

/// `float8_cmp_internal` as an ordering, for callers sorting distances.
pub fn distance_cmp(a: f64, b: f64) -> Ordering {
    types::float8_cmp(a, b)
}
