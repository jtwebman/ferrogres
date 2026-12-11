//! Searching an SP-GiST index (src/backend/access/spgist/spgscan.c
//! `spgWalk`): items (pages to visit, or heap rows of an ordered scan) come
//! off a pairing heap ordered by distance, nulls first, rows before pages
//! on ties, exactly as stock does, so rows come out in stock's order.
//!
//! ponytail: the whole result is computed at the first call under one
//! hold of the pool lock (`spggettuple` would stop after each page).

use super::*;
use crate::gist::scan::{Hit, KeyTest, OrderBy, PairingHeap, ScanKey};
use types::spgist::{InnerIn, Key, LeafIn};

/// `SpGistSearchItem`.
struct Item {
    is_null: bool,
    is_leaf: bool,
    /// The index tuple to visit, or the heap row.
    ptr: Tid,
    level: u32,
    /// Reconstructed value (inner), or the leaf value (row).
    value: Option<Datum>,
    leaf_tuple: Option<Vec<u8>>,
    traversal: Option<Datum>,
    recheck: bool,
    recheck_distances: bool,
    distances: Vec<f64>,
}

/// `pairingheap_SpGistSearchItem_cmp`.
fn item_cmp(a: &Item, b: &Item) -> i32 {
    if a.is_null {
        if !b.is_null {
            return -1;
        }
    } else if b.is_null {
        return 1;
    } else {
        for (x, y) in a.distances.iter().zip(&b.distances) {
            if x.is_nan() && y.is_nan() {
                continue;
            }
            if x.is_nan() {
                return -1;
            }
            if y.is_nan() {
                return 1;
            }
            if x != y {
                return if x < y { 1 } else { -1 };
            }
        }
    }
    match (a.is_leaf, b.is_leaf) {
        (true, false) => 1,
        (false, true) => -1,
        _ => 0,
    }
}

struct Search<'a> {
    c: &'a Cluster,
    ix: &'a SpgIndex,
    pool: &'a Pool,
    keys: Vec<Key>,
    orderbys: Vec<Key>,
    /// Per ORDER BY key: its index among the non-null ones.
    nonnull_ob: Vec<Option<usize>>,
    want_itup: bool,
    queue: PairingHeap<Item>,
    out: Vec<Hit>,
    page: Option<(u32, Page)>,
}

/// The heap rows of index `ix` matching every key, in the order stock's
/// scan returns them (`want_itup`: with the index columns for an
/// index-only scan).
pub fn search(
    c: &Cluster,
    ix: &SpgIndex,
    keys: &[ScanKey],
    orderbys: &[OrderBy],
    want_itup: bool,
) -> Result<Vec<Hit>> {
    // spgPrepareScanKeys
    let mut nonnull_ob = Vec::new();
    let mut obs = Vec::new();
    for o in orderbys {
        match &o.arg {
            Some(a) => {
                nonnull_ob.push(Some(obs.len()));
                obs.push(Key {
                    strategy: o.strategy,
                    subtype: o.subtype,
                    arg: a.clone(),
                });
            }
            None => nonnull_ob.push(None),
        }
    }
    let (mut is_null, mut not_null) = (false, false);
    let mut ks = Vec::new();
    for k in keys {
        match &k.test {
            KeyTest::IsNull => is_null = true,
            KeyTest::IsNotNull => not_null = true,
            KeyTest::Op {
                strategy,
                subtype,
                arg,
            } => {
                ks.push(Key {
                    strategy: *strategy,
                    subtype: *subtype,
                    arg: arg.clone(),
                });
                not_null = true;
            }
        }
    }
    let (search_nulls, search_nonnulls) = if keys.is_empty() {
        (true, true)
    } else if is_null && not_null {
        (false, false)
    } else {
        (is_null, not_null)
    };
    let pool = c.buffers.share(&c.io);
    let mut s = Search {
        c,
        ix,
        pool: &pool,
        keys: ks,
        nonnull_ob,
        want_itup,
        queue: PairingHeap::default(),
        out: Vec::new(),
        page: None,
        orderbys: obs,
    };
    let n_ob = s.orderbys.len();
    for (null, blk) in [(true, NULL_BLKNO), (false, ROOT_BLKNO)] {
        if (null && search_nulls) || (!null && search_nonnulls) {
            s.add(Item {
                is_null: null,
                is_leaf: false,
                ptr: (blk, 1),
                level: 0,
                value: None,
                leaf_tuple: None,
                traversal: None,
                recheck: false,
                recheck_distances: false,
                distances: if null { Vec::new() } else { vec![0.0; n_ob] },
            });
        }
    }
    s.walk()?;
    Ok(s.out)
}

enum Next {
    Off(u16),
    Redirect(Tid),
}

impl Search<'_> {
    fn add(&mut self, it: Item) {
        self.queue.add(it, &mut item_cmp);
    }

    fn read(&mut self, blk: u32) -> Result<&Page> {
        if self.page.as_ref().is_none_or(|(b, _)| *b != blk) {
            let mut p = new_page();
            (self.pool).get(
                &self.c.smgr,
                self.c.checksums(),
                self.ix.loc,
                Fork::Main,
                blk,
                &mut p,
            )?;
            self.page = Some((blk, p));
        }
        Ok(&self.page.as_ref().unwrap().1)
    }

    /// `spgWalk` over the whole index.
    fn walk(&mut self) -> Result<()> {
        while let Some(mut si) = self.queue.remove_first(&mut item_cmp) {
            'redirect: loop {
                if si.is_leaf {
                    self.store(
                        &si.ptr,
                        si.value.clone(),
                        si.is_null,
                        si.leaf_tuple.as_deref(),
                        si.recheck,
                        si.recheck_distances,
                        Some(&si.distances),
                    )?;
                    break;
                }
                let (blk, mut off) = si.ptr;
                let p = self.read(blk)?.clone();
                let isnull = stores_nulls(&p[..]);
                if is_leaf(&p[..]) {
                    let max = page::max_offset(&p[..]);
                    if block_is_root(blk) {
                        for o in 1..=max {
                            self.test_leaf(&si, &p, o, isnull, true)?;
                        }
                    } else {
                        while off != 0 {
                            match self.test_leaf(&si, &p, off, isnull, false)? {
                                Next::Off(n) => off = n,
                                Next::Redirect(t) => {
                                    si.ptr = t;
                                    continue 'redirect;
                                }
                            }
                        }
                    }
                } else {
                    let t = item(&p[..], off);
                    match tupstate(t) {
                        LIVE => self.inner_test(&si, t, isnull)?,
                        REDIRECT => {
                            si.ptr = dead_pointer(t);
                            continue 'redirect;
                        }
                        s => return Err(unexpected(s)),
                    }
                }
                break;
            }
        }
        Ok(())
    }

    /// `spgTestLeafTuple`.
    fn test_leaf(
        &mut self,
        si: &Item,
        p: &Page,
        off: u16,
        isnull: bool,
        isroot: bool,
    ) -> Result<Next> {
        let t = item(&p[..], off);
        match tupstate(t) {
            LIVE => {}
            REDIRECT if !isroot => return Ok(Next::Redirect(dead_pointer(t))),
            DEAD if !isroot => return Ok(Next::Off(0)),
            s => return Err(unexpected(s)),
        }
        self.leaf_test(si, t, isnull)?;
        Ok(Next::Off(leaf_next(t)))
    }

    /// `spgLeafTest`.
    fn leaf_test(&mut self, si: &Item, t: &[u8], isnull: bool) -> Result<()> {
        let (value, distances, recheck, recheck_distances) = if isnull {
            (None, None, false, false)
        } else {
            let leaf = leaf_datum(self.ix, t)?;
            let out = self.ix.ops.leaf_consistent(&LeafIn {
                keys: &self.keys,
                orderbys: &self.orderbys,
                reconstructed: si.value.as_ref(),
                traversal: si.traversal.as_ref(),
                level: si.level,
                return_data: self.want_itup,
                leaf: &leaf,
            })?;
            if !out.matches {
                return Ok(());
            }
            (
                out.leaf_value,
                out.distances,
                out.recheck,
                out.recheck_distances,
            )
        };
        if !self.orderbys.is_empty() {
            let want = self.want_itup;
            self.add(Item {
                is_null: isnull,
                is_leaf: true,
                ptr: leaf_heap_tid(t),
                level: si.level,
                value: if want { value } else { None },
                leaf_tuple: (want && self.ix.atts.len() > 1).then(|| t.to_vec()),
                traversal: None,
                recheck,
                recheck_distances,
                distances: if isnull {
                    Vec::new()
                } else {
                    distances.unwrap_or_default()
                },
            });
        } else {
            self.store(
                &leaf_heap_tid(t),
                value,
                isnull,
                Some(t),
                recheck,
                false,
                None,
            )?;
        }
        Ok(())
    }

    /// `spgInnerTest`.
    fn inner_test(&mut self, si: &Item, t: &[u8], isnull: bool) -> Result<()> {
        let n_nodes = inner_nnodes(t);
        let nodes = if isnull {
            (0..n_nodes)
                .map(|n| types::spgist::InnerNode {
                    node: n,
                    level_add: 0,
                    reconstructed: None,
                    traversal: None,
                    distances: None,
                })
                .collect()
        } else {
            let prefix = inner_prefix(self.ix, t)?;
            let labels = node_labels(self.ix, t)?;
            self.ix.ops.inner_consistent(&InnerIn {
                keys: &self.keys,
                orderbys: &self.orderbys,
                reconstructed: si.value.as_ref(),
                traversal: si.traversal.as_ref(),
                level: si.level,
                return_data: self.want_itup,
                all_the_same: inner_all_the_same(t),
                prefix: prefix.as_ref(),
                n_nodes,
                labels: labels.as_deref(),
            })?
        };
        if inner_all_the_same(t) && !nodes.is_empty() && nodes.len() != n_nodes {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "inconsistent inner_consistent results for allTheSame inner tuple"
            ));
        }
        let at = inner_nodes(t);
        let n_ob = self.orderbys.len();
        for n in nodes {
            let Some(link) = node_link(&t[at[n.node].0..]) else {
                continue;
            };
            self.add(Item {
                is_null: isnull,
                is_leaf: false,
                ptr: link,
                level: si.level + n.level_add,
                value: n.reconstructed,
                leaf_tuple: None,
                traversal: n.traversal,
                recheck: false,
                recheck_distances: false,
                distances: if isnull {
                    Vec::new()
                } else {
                    n.distances.unwrap_or_else(|| vec![f64::INFINITY; n_ob])
                },
            });
        }
        Ok(())
    }

    /// `storeGettuple` / `storeBitmap`.
    #[allow(clippy::too_many_arguments)]
    fn store(
        &mut self,
        tid: &Tid,
        value: Option<Datum>,
        isnull: bool,
        leaf: Option<&[u8]>,
        recheck: bool,
        recheck_distances: bool,
        distances: Option<&[f64]>,
    ) -> Result<()> {
        let distances = match distances {
            Some(d) if !isnull && !d.is_empty() => {
                self.nonnull_ob.iter().map(|o| o.map(|i| d[i])).collect()
            }
            _ => vec![None; self.nonnull_ob.len()],
        };
        let itup = if self.want_itup {
            let mut cols = if self.ix.atts.len() > 1
                && let Some(l) = leaf
            {
                deform_leaf(self.ix, l, isnull)?
            } else {
                vec![None]
            };
            cols[0] = if isnull { None } else { value };
            Some(cols)
        } else {
            None
        };
        self.out.push(Hit {
            tid: *tid,
            recheck,
            recheck_distances,
            distances,
            itup,
        });
        Ok(())
    }
}

fn unexpected(s: u32) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "unexpected SPGiST tuple state: %d", s as i32
    )
}
