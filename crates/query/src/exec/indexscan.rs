//! Index scans over `storage::nbtree::scan::BtScan`: executor/
//! nodeIndexscan.c and nodeIndexonlyscan.c (heap rows in index order),
//! nodeBitmapIndexscan.c, nodeBitmapAnd.c, nodeBitmapOr.c and
//! nodeBitmapHeapscan.c (TID sets, then heap rows in physical order).
//!
//! Scan keys come from the plan's index conditions (`ExecIndexBuildScanKeys`):
//! `col op value`, `col IS NULL`, and `col = ANY (array)` on the leading
//! columns that all have an equality, run as one btree scan per
//! combination of array elements in index order (what nbtree's array
//! keys do). Conditions the keys don't enforce (other `ANY`s, `IS NOT
//! NULL`, a second key of the same strategy on a column) are rechecked
//! on the heap row, so results are exact whatever keys were used.
//!
//! A btree index-only scan takes its rows from the index tuples on heap
//! pages the visibility map says are all-visible, and reads the heap
//! elsewhere (nodeIndexonlyscan.c). ponytail: GiST and hash index-only
//! scans read the heap for every row (counting `Heap Fetches` as stock
//! does); returning GiST's fetched values is left to do. Bitmaps are TID
//! sets; `(page, 0)` stands for a lossy page (all its tuples,
//! rechecked), as BRIN gives them.

use super::expr::{ExprState, Layout, Row, compile, layout_of, qual};
use super::{ExecCx, modify};
use crate::nodes::{Expr, IndexScanSpec, Plan};
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use parser::ast::NullTestType;
use std::collections::BTreeSet;
use storage::nbtree::BtIndex;
use storage::nbtree::scan::{BT_EQUAL, BtScan, ScanKey};
use storage::{Attr, Oid, RelFileLocator, Tid};
use types::Datum;

/// A table's rows as a scan returns them (`cols` of the plan).
pub struct HeapCols {
    loc: RelFileLocator,
    relid: Oid,
    desc: Vec<Attr>,
    /// The columns `cols` reads: only those are deformed.
    need: Vec<bool>,
    /// The deform buffer, reused across rows.
    vals: std::cell::RefCell<Row>,
    /// Deform state: the leading fixed-width columns' offsets are kept
    /// (attcacheoff), so a wanted column after them is reached directly.
    pos: std::cell::RefCell<storage::heap::DeformPos>,
    /// A returned row given back ([`Node::recycle`]): the next row's buffer.
    spare: std::cell::RefCell<Row>,
    cols: Vec<i16>,
    missing: Vec<Option<Datum>>,
    /// The block the last index entry led to, kept pinned, and how to
    /// prune a new one (`heapam_index_fetch_tuple`'s `xs_cbuf` and
    /// `heap_page_prune_opt`).
    fetch: std::cell::RefCell<storage::heapam::IndexFetch>,
    last_blk: std::cell::Cell<Option<u32>>,
    prune: storage::vacuumlazy::PruneOpt,
    /// An index-only scan's visibility map buffer (`ioss_VMBuffer`), and
    /// the per-row counts it adds up.
    vm: std::cell::RefCell<Option<storage::vacuumlazy::VmBuffer>>,
    pend: Option<Pending>,
    /// The map bits of the entries of the leaf copy in use ([`Self::vm_leaf`]).
    vm_leaf: std::cell::RefCell<VmLeaf>,
    /// The heap block an index-only scan last SIREAD-locked.
    locked: std::cell::Cell<Option<u32>>,
    /// The database stores text in another encoding than UTF8
    /// ([`storage::dbenc::converts`], asked once).
    convert: bool,
}

impl HeapCols {
    pub fn new(cx: &ExecCx, relid: Oid, cols: &[i16]) -> Result<HeapCols> {
        let cat = cx.io.cat;
        let maxatt = cols.iter().copied().max().unwrap_or(0).max(0) as usize;
        let attrs = cat.columns(relid);
        let loc = cat.locator(cx.cluster, relid)?;
        Ok(HeapCols {
            loc,
            relid,
            desc: attrs[..maxatt].iter().map(|a| a.attr()).collect(),
            need: (1..=maxatt as i16).map(|a| cols.contains(&a)).collect(),
            vals: Default::default(),
            pos: Default::default(),
            spare: Default::default(),
            cols: cols.to_vec(),
            missing: attrs[..maxatt].iter().map(|a| a.missing_value()).collect(),
            fetch: storage::heapam::IndexFetch::new(cx.xact.cluster().clone(), loc).into(),
            last_blk: Default::default(),
            prune: cx.prune_opt(relid),
            vm: Default::default(),
            pend: None,
            vm_leaf: Default::default(),
            locked: Default::default(),
            convert: storage::dbenc::converts(cx.cluster, loc.db),
        })
    }

    pub(super) fn relid(&self) -> Oid {
        self.relid
    }

    /// The row an index entry `tid` points at (the visible member of its
    /// HOT chain) and that row's own tid, if any (`index_fetch_heap`).
    pub(super) fn fetch(&self, cx: &ExecCx, tid: Tid) -> Result<Option<(Row, Tid)>> {
        self.fetch_with(cx, tid, true)
    }

    /// The scan ran out of index entries: let go of the block pinned
    /// (`index_getnext_tid`'s `table_index_fetch_reset`).
    pub(super) fn done(&self) {
        self.fetch.borrow_mut().release();
        self.last_blk.set(None);
    }

    /// The row at exactly `tid`, if visible to the statement's snapshot
    /// (`heap_fetch`, as TID scans read).
    pub(super) fn fetch_tid(&self, cx: &ExecCx, tid: Tid) -> Result<Option<Row>> {
        Ok(self.fetch_with(cx, tid, false)?.map(|(r, _)| r))
    }

    /// Make this an index-only scan's heap: [`Self::skip_heap`] reads the
    /// visibility map.
    fn index_only(&mut self, cx: &ExecCx, index: Oid) {
        let vm = storage::vacuumlazy::VmBuffer::new(cx.xact.cluster().clone(), self.loc);
        self.vm = Some(vm).into();
        self.pend = Some(Pending {
            stats: cx.io.env.map(|e| e.session.stats.clone()),
            heap: self.relid,
            index,
            returned: Default::default(),
            hits: Default::default(),
            reads: Default::default(),
            vm_pins: cx.instr.as_ref().map(|i| i.vm_pins.clone()),
        });
    }

    /// An index-only scan returned an entry without visiting the heap
    /// (`pgstat_count_index_tuples`).
    fn count_returned(&self) {
        if let Some(p) = &self.pend {
            p.returned.set(p.returned.get() + 1);
        }
    }

    /// `IndexOnlyNext`: an index-only scan needs no heap visit for heap
    /// block `blk` when the visibility map says it is all-visible (and
    /// `stable` holds as well); else the visit is a `Heap Fetches`.
    /// `false` for other scans.
    ///
    /// The bit comes from [`Self::vm_leaf`] when the entry is the next one
    /// of the leaf copy it was given.
    // matches src/backend/executor/nodeIndexonlyscan.c IndexOnlyNext
    pub(super) fn skip_heap(&self, cx: &ExecCx, blk: u32, stable: impl FnOnce() -> bool) -> bool {
        let Some(vm) = &mut *self.vm.borrow_mut() else {
            return false;
        };
        let (vis, pinned) = {
            let l = &mut *self.vm_leaf.borrow_mut();
            match l.blks.get(l.pos) {
                Some(&b) if b == blk => {
                    let e = l.bits[l.pos];
                    l.pos += 1;
                    vm.used(&e);
                    (e.vis, e.pinned)
                }
                _ => {
                    l.blks.clear();
                    vm.all_visible(blk)
                }
            }
        };
        match (pinned, &self.pend) {
            (None, _) => {}
            // (counted at once under EXPLAIN ANALYZE: Buffers per node)
            (Some(hit), Some(p)) => {
                let c = if hit { &p.hits } else { &p.reads };
                c.set(c.get() + 1);
                if let Some(v) = &p.vm_pins {
                    let (h, r) = v.get();
                    v.set((h + hit as i64, r + !hit as i64));
                }
            }
            (Some(hit), _) => cx.stat(|s, _| s.count_blocks(self.relid, hit as u32, !hit as u32)),
        }
        let skip = vis && stable();
        if !skip {
            cx.instr(|i| i.heap_fetches += 1.0);
        }
        skip
    }

    /// A new copy of a leaf: read the map bits of its entries' heap
    /// blocks `blks` (in the order they'll be asked about) at once, each
    /// map block under one lock. Read after the leaf, a bit is as good as
    /// one read per entry (`IndexOnlyNext`'s reasoning needs no more).
    fn vm_leaf(&self, blks: impl Iterator<Item = u32>) {
        let Some(vm) = &mut *self.vm.borrow_mut() else {
            return;
        };
        let l = &mut *self.vm_leaf.borrow_mut();
        l.blks.clear();
        l.blks.extend(blks);
        l.pos = 0;
        vm.all_visible_many(&l.blks, &mut l.bits);
    }

    /// Forget [`Self::vm_leaf`]'s bits (a rescan, a new key set).
    fn vm_reset(&self) {
        self.vm_leaf.borrow_mut().blks.clear();
    }

    /// `PredicateLockPage` of heap block `blk`, which an index-only scan
    /// returned a row of without visiting it (once per block in a row).
    fn lock_page(&self, cx: &ExecCx, blk: u32) {
        if self.locked.replace(Some(blk)) != Some(blk) {
            let sx = storage::predicate::sxact(cx.xact);
            storage::predicate::lock_page(cx.cluster, sx, &self.loc, Some(blk));
        }
    }

    fn fetch_with(&self, cx: &ExecCx, tid: Tid, hot: bool) -> Result<Option<(Row, Tid)>> {
        // heapam_index_fetch_tuple reads (and counts) a block only when it
        // changes; a TID fetch reads each time.
        let new_blk = !hot || self.last_blk.replace(Some(tid.0)) != Some(tid.0);
        if !hot {
            let hit = cx.cluster.block_cached(self.loc, tid.0);
            cx.stat(|s, _| s.count_blocks(self.relid, hit as u32, !hit as u32));
        }
        let t = if hot {
            let mut fetch = self.fetch.borrow_mut();
            if new_blk {
                let (hit, pruned) = fetch.move_to(tid.0, &self.prune)?;
                cx.stat(|s, _| {
                    s.count_blocks(self.relid, hit as u32, !hit as u32);
                    if let Some(n) = pruned.filter(|&n| n > 0) {
                        s.count_pruned(self.relid, n);
                    }
                });
            }
            // (in place unless converting text, which may read the catalog)
            if !self.convert {
                let row = |t: &storage::heap::HeapTuple<&[u8]>| self.row(cx, t);
                return cx.xact.fetch_hot_with(&fetch, tid, cx.snapshot, row);
            }
            cx.xact.fetch_hot(&fetch, tid, cx.snapshot)?
        } else {
            cx.xact.fetch(self.loc, tid, cx.snapshot)?
        };
        let Some(t) = t else {
            return Ok(None);
        };
        Ok(Some((self.row(cx, &t)?, t.tid)))
    }

    /// The number of line pointers on heap page `blk` (0 past the end).
    pub(super) fn max_offset(&self, cx: &ExecCx, blk: u32) -> Result<u16> {
        storage::brin::heap_max_offset(cx.cluster, self.loc, blk)
    }

    /// The scan's columns of tuple `t`.
    pub fn row<D: AsRef<[u8]>>(&self, cx: &ExecCx, t: &storage::HeapTuple<D>) -> Result<Row> {
        let vals = &mut *self.vals.borrow_mut();
        let pos = &mut *self.pos.borrow_mut();
        pos.reset();
        t.deform_some(
            cx.cluster,
            cx.io.cat,
            &self.desc,
            Some(&self.need),
            self.convert,
            vals,
            Some(pos),
        )?;
        let natts = t.natts();
        let mut out = std::mem::take(&mut *self.spare.borrow_mut());
        out.clear();
        out.extend(self.cols.iter().map(|&a| match a {
            a if a > 0 => {
                let i = a as usize - 1;
                if i >= natts {
                    self.missing[i].clone()
                } else {
                    vals[i].clone()
                }
            }
            -1 => Some(modify::tid_datum(t.tid)),
            -2 => Some(Datum::from_oid(t.xmin)),
            -3 | -5 => Some(Datum::from_oid(t.cid)),
            -4 => Some(Datum::from_oid(t.xmax)),
            _ => Some(Datum::from_oid(self.relid)),
        }));
        Ok(out)
    }

    /// Keep `r` as the next row's buffer.
    pub(super) fn recycle(&self, r: Row) {
        *self.spare.borrow_mut() = r;
    }
}

/// [`HeapCols::vm_leaf`]'s heap blocks, their bits and pins, and the
/// next one to use.
#[derive(Default)]
struct VmLeaf {
    blks: Vec<u32>,
    bits: Vec<storage::vacuumlazy::VmBit>,
    pos: usize,
}

/// An index-only scan's per-row counts, added up instead of a table
/// lookup each and counted when the scan is dropped: index entries
/// returned without a heap visit, visibility map pins (hits, reads).
struct Pending {
    stats: Option<std::rc::Rc<std::cell::RefCell<crate::pgstat::Local>>>,
    heap: Oid,
    index: Oid,
    returned: std::cell::Cell<crate::pgstat::Counter>,
    hits: std::cell::Cell<u32>,
    reads: std::cell::Cell<u32>,
    /// Under EXPLAIN ANALYZE: the pins as the nodes' Buffers see them.
    vm_pins: Option<std::rc::Rc<std::cell::Cell<(i64, i64)>>>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        let (n, h, r) = (self.returned.get(), self.hits.get(), self.reads.get());
        if let Some(v) = &self.vm_pins {
            let (a, b) = v.get();
            v.set((a - h as i64, b - r as i64));
        }
        if n + (h + r) as crate::pgstat::Counter > 0
            && let Some(s) = &self.stats
            && let Ok(mut s) = s.try_borrow_mut()
        {
            s.count_returned(self.index, n);
            s.count_blocks(self.heap, h, r);
        }
    }
}

/// One index condition, ready to make a scan key from.
struct KeyQual {
    /// 1-based column.
    col: usize,
    kind: KeyKind,
    /// The value (or array) side, evaluated at scan start.
    arg: Option<ExprState>,
    /// The condition over the heap row, for a recheck.
    recheck: ExprState,
    /// `arg` is a composite datum (checked against its row type as it is
    /// when the scan starts).
    row_arg: bool,
    /// The operator's function is written in SQL or a PL: `_bt_checkkeys`
    /// calls it (`sk_func`), not the opfamily's comparison, so it runs, on
    /// the fetched row, for its side effects too.
    call_op: bool,
}

enum KeyKind {
    Op {
        strategy: u16,
        cmp: types::Support,
    },
    /// `= ANY`, compared with `cmp`; elements sorted by `elem_cmp`.
    Array {
        strategy: u16,
        cmp: types::Support,
        elem_cmp: types::Support,
        elem: types::array::Elem,
    },
    IsNull,
    /// A row comparison: a key on its first column (`<` / `>` loosened to
    /// `<=` / `>=`), and the whole row rechecked on the heap row.
    // ponytail: no SK_ROW_HEADER keys in BtScan; the leading column
    // positions and stops the scan, the recheck decides the rest.
    Row {
        strategy: u16,
        cmp: types::Support,
    },
    /// Rechecked only.
    Other,
}

/// An index's conditions, compiled.
pub struct IndexKeys {
    bt: std::sync::Arc<BtIndex>,
    quals: Vec<KeyQual>,
    /// The key set's layout when it is the same at every probe (no array
    /// keys, no row-typed arguments), from the first [`Self::key_sets`].
    simple: std::cell::OnceCell<Simple>,
}

/// [`IndexKeys::key_sets`]' one key set when only its arguments change:
/// per operator qual in order, the scan key its argument goes to (if
/// any); the scan keys; the quals rechecked.
struct Simple {
    args: Vec<(usize, Option<usize>)>,
    nkeys: usize,
    recheck: Vec<usize>,
}

fn not_btree(cat: &CatalogSnapshot, opno: Oid, fam: Oid) -> errors::PgError {
    let _ = cat;
    error!(
        sqlstate::INTERNAL_ERROR,
        "operator %u is not a member of opfamily %u", opno, fam
    )
}

impl IndexKeys {
    pub fn new(cx: &ExecCx, spec: &IndexScanSpec, heap: &Layout) -> Result<IndexKeys> {
        let cat = cx.io.cat;
        let bt = crate::partsupport::btree_shared(cat, cx.cluster, spec.indexid)?;
        let ind = cat.index(spec.indexid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for index %u", spec.indexid
            )
        })?;
        let mut quals = Vec::new();
        for (col, e) in &spec.quals {
            let fam = cat
                .opclass(ind.indclass[col - 1])
                .map_or(0, |o| o.opcfamily);
            let recheck = compile(cat, e, heap)?;
            let amop = |opno: Oid| {
                cat.amops_of(opno)
                    .find(|a| a.amopfamily == fam)
                    .map(|a| (a.amopstrategy as u16, a.amoplefttype, a.amoprighttype))
                    .ok_or_else(|| not_btree(cat, opno, fam))
            };
            let colopc = cat.opclass(ind.indclass[col - 1]);
            let coltype = bt.atts[col - 1].typid;
            let cmp_of = |l: Oid, r: Oid| -> Result<types::Support> {
                let missing = || {
                    error!(
                        sqlstate::INTERNAL_ERROR,
                        "missing support function %d(%u,%u) in opfamily %u", 1, l, r, fam
                    )
                };
                let p = cat.amproc(fam, l, r, 1).ok_or_else(missing)?;
                let own = colopc.and_then(|o| cat.amproc(fam, o.opcintype, o.opcintype, 1));
                if own.is_some_and(|o| o.amproc == p.amproc) {
                    return Ok(bt.keys[col - 1].cmp.clone());
                }
                cat.cmp_support(p.amproc, coltype)?.ok_or_else(missing)
            };
            let empty = Layout::new();
            let (kind, arg) = match e {
                Expr::Op(o) => {
                    let (strategy, l, r) = amop(o.opno)?;
                    (
                        KeyKind::Op {
                            strategy,
                            cmp: cmp_of(l, r)?,
                        },
                        Some(compile(cat, &o.args[1], &empty)?),
                    )
                }
                Expr::ScalarArrayOp(s) => {
                    let (strategy, l, r) = amop(s.opno)?;
                    let et = cat.element_type(cat.base_type(s.args[1].typ()));
                    (
                        KeyKind::Array {
                            strategy,
                            cmp: cmp_of(l, r)?,
                            elem_cmp: cmp_of(r, r)?,
                            elem: super::typeio::elem_info(cat, et)?,
                        },
                        Some(compile(cat, &s.args[1], &empty)?),
                    )
                }
                Expr::RowCompare(rc) => {
                    let (strategy, l, r) = amop(rc.opnos[0])?;
                    let strategy = match strategy {
                        1 => 2,
                        5 => 4,
                        s => s,
                    };
                    (
                        KeyKind::Row {
                            strategy,
                            cmp: cmp_of(l, r)?,
                        },
                        Some(compile(cat, &rc.rargs[0], &empty)?),
                    )
                }
                Expr::NullTest(n) if n.nulltesttype == NullTestType::IsNull => {
                    (KeyKind::IsNull, None)
                }
                _ => (KeyKind::Other, None),
            };
            let row_arg = match e {
                Expr::Op(o) => {
                    let t = cat.base_type(o.args[1].typ());
                    t == catalog::pseudo::RECORD || cat.typ(t).is_some_and(|t| t.typtype == b'c')
                }
                _ => false,
            };
            // ponytail: run per row returned, not per index tuple checked
            // (nor with the leaf page locked); a builtin's result is the
            // comparison's, so builtins aren't called.
            let call_op = match e {
                Expr::Op(o) => cat.proc(o.opfuncid).is_some_and(|p| {
                    !matches!(
                        p.prolang,
                        catalog::INTERNAL_LANGUAGE_ID | catalog::C_LANGUAGE_ID
                    )
                }),
                _ => false,
            };
            quals.push(KeyQual {
                col: *col,
                kind,
                arg,
                recheck,
                row_arg,
                call_op,
            });
        }
        Ok(IndexKeys {
            bt,
            quals,
            simple: Default::default(),
        })
    }

    /// [`Self::key_sets`] of a probe once its layout is known ([`Simple`]):
    /// the scan keys' arguments into `args` (`None`: an `IS NULL` key's),
    /// the quals rechecked into `recheck`; `Some(false)` if an argument is
    /// NULL (nothing matches); `None` before the layout is known. No key
    /// built, no comparison cloned.
    fn eval_args(
        &self,
        cx: &ExecCx,
        args: &mut Vec<Option<Datum>>,
        recheck: &mut Vec<usize>,
    ) -> Result<Option<bool>> {
        let Some(s) = self.simple.get() else {
            return Ok(None);
        };
        args.clear();
        args.resize(s.nkeys, None);
        recheck.clone_from(&s.recheck);
        for &(qi, key) in &s.args {
            let Some(v) = self.quals[qi].arg.as_ref().unwrap().eval(&[], cx, None)? else {
                return Ok(Some(false));
            };
            if let Some(k) = key {
                args[k] = Some(v);
            }
        }
        Ok(Some(true))
    }

    /// Whether `cmp` is column `col`'s own comparison (not cross-type).
    fn own_cmp(&self, col: usize, cmp: &types::Support) -> bool {
        cmp.same(&self.bt.keys[col - 1].cmp)
    }

    /// `ExecIndexEvalRuntimeKeys` + array key setup: the key sets to scan
    /// with, in index order (reversed for a backward scan), and the
    /// conditions to recheck on the heap row. No key sets: nothing can
    /// match.
    fn key_sets(&self, cx: &ExecCx, backward: bool) -> Result<(Vec<Vec<ScanKey>>, Vec<usize>)> {
        let mut keys: Vec<ScanKey> = Vec::new();
        let mut recheck: Vec<usize> = Vec::new();
        // (column, sorted elements, cmp, strategy, qual) of array keys
        let mut arrays: Vec<(usize, Vec<Datum>, types::Support, u16, usize)> = Vec::new();
        let mut rows = Vec::new();
        // (the Simple layout)
        let mut layout = Vec::new();
        let has = |keys: &[ScanKey], col: usize, s: u16| {
            keys.iter().any(|k| k.attno == col && k.strategy == s)
        };
        for (qi, q) in self.quals.iter().enumerate() {
            match &q.kind {
                KeyKind::Op { strategy, cmp } | KeyKind::Row { strategy, cmp } => {
                    let v = q.arg.as_ref().unwrap().eval(&[], cx, None)?;
                    let Some(v) = v else {
                        return Ok((Vec::new(), recheck));
                    };
                    if q.row_arg {
                        rows.push(v.clone());
                    }
                    if matches!(q.kind, KeyKind::Row { .. }) {
                        recheck.push(qi);
                    }
                    // ponytail: BtScan can't position on a cross-type key
                    // (and then stops early on it), so those are rechecked.
                    if has(&keys, q.col, *strategy) || !self.own_cmp(q.col, cmp) {
                        if !recheck.contains(&qi) {
                            recheck.push(qi);
                        }
                        layout.push((qi, None));
                        continue;
                    }
                    layout.push((qi, Some(keys.len())));
                    keys.push(ScanKey {
                        attno: q.col,
                        strategy: *strategy,
                        arg: Some(v),
                        cmp: cmp.clone(),
                    });
                    if q.call_op {
                        recheck.push(qi);
                    }
                }
                KeyKind::IsNull => {
                    if keys
                        .iter()
                        .any(|k| k.attno == q.col && k.strategy == BT_EQUAL)
                    {
                        recheck.push(qi);
                        continue;
                    }
                    keys.push(ScanKey {
                        attno: q.col,
                        strategy: BT_EQUAL,
                        arg: None,
                        cmp: self.bt.keys[q.col - 1].cmp.clone(),
                    });
                }
                KeyKind::Array {
                    strategy,
                    cmp,
                    elem_cmp,
                    elem,
                } => {
                    let Some(a) = q.arg.as_ref().unwrap().eval(&[], cx, None)? else {
                        return Ok((Vec::new(), recheck));
                    };
                    let arr = types::array::Array::decode(a.as_bytes(), elem)?;
                    let mut vals: Vec<Datum> = arr.items.into_iter().flatten().collect();
                    if vals.is_empty() {
                        return Ok((Vec::new(), recheck));
                    }
                    if *strategy != BT_EQUAL
                        || arrays.iter().any(|x| x.0 == q.col)
                        || !self.own_cmp(q.col, cmp)
                    {
                        recheck.push(qi);
                        continue;
                    }
                    let mut err = None;
                    vals.sort_by(|x, y| match elem_cmp.call(&[x.clone(), y.clone()]) {
                        Ok(d) => d.as_i32().cmp(&0),
                        Err(e) => {
                            err.get_or_insert(e);
                            std::cmp::Ordering::Equal
                        }
                    });
                    vals.dedup_by(|x, y| {
                        elem_cmp
                            .call(&[x.clone(), y.clone()])
                            .is_ok_and(|d| d.as_i32() == 0)
                    });
                    if let Some(e) = err {
                        return Err(e);
                    }
                    if self.bt.keys[q.col - 1].desc {
                        vals.reverse();
                    }
                    arrays.push((q.col, vals, cmp.clone(), *strategy, qi));
                }
                KeyKind::Other => recheck.push(qi),
            }
        }
        // btrecordcmp deforms a composite key with its row type as it is
        // now: one evaluated before another key's evaluation ALTERed the
        // type fails the datum version check (heaptuple.c heap_datum_check).
        // ponytail: checked once here; the btree comparisons themselves
        // use the row types of the statement's catalog.
        for v in &rows {
            super::record::deform_io(&cx.io, v)?;
        }
        // Array keys only on the leading columns that each have an
        // equality; the rest are rechecked.
        let eq_col =
            |c: usize,
             keys: &[ScanKey],
             arrays: &[(usize, Vec<Datum>, types::Support, u16, usize)]| {
                keys.iter().any(|k| k.attno == c && k.strategy == BT_EQUAL)
                    || arrays.iter().any(|a| a.0 == c)
            };
        if rows.is_empty()
            && !(self.quals.iter()).any(|q| matches!(q.kind, KeyKind::Array { .. }))
            && self.simple.get().is_none()
        {
            let _ = self.simple.set(Simple {
                args: layout,
                nkeys: keys.len(),
                recheck: recheck.clone(),
            });
        }
        let mut prefix = 0;
        while prefix < self.bt.keys.len() && eq_col(prefix + 1, &keys, &arrays) {
            prefix += 1;
        }
        let mut used = Vec::new();
        for (i, a) in arrays.iter().enumerate() {
            let shadowed = keys
                .iter()
                .any(|k| k.attno == a.0 && k.strategy == BT_EQUAL);
            if a.0 <= prefix && !shadowed {
                used.push(i);
            } else {
                recheck.push(a.4);
            }
        }
        used.sort_by_key(|&i| arrays[i].0);
        let mut sets: Vec<Vec<ScanKey>> = vec![keys];
        for i in used {
            let (col, vals, cmp, strategy, _) = &arrays[i];
            let mut next = Vec::with_capacity(sets.len() * vals.len());
            for s in &sets {
                for v in vals {
                    let mut s = s.clone();
                    s.push(ScanKey {
                        attno: *col,
                        strategy: *strategy,
                        arg: Some(v.clone()),
                        cmp: cmp.clone(),
                    });
                    next.push(s);
                }
            }
            sets = next;
        }
        if backward {
            sets.reverse();
        }
        Ok((sets, recheck))
    }

    /// All the TIDs matching (for a bitmap).
    /// Index Searches: the btree descents for `nsets` key sets.
    // ponytail: stock continues an array scan on the same leaf page
    // without a new descent; an index of one leaf page counts as one search.
    fn searches(&self, cx: &ExecCx, nsets: usize) -> usize {
        if nsets > 1 && cx.cluster.nblocks(self.bt.loc).is_ok_and(|n| n <= 2) {
            1
        } else {
            nsets
        }
    }

    fn tids(&self, cx: &ExecCx, out: &mut BTreeSet<Tid>) -> Result<usize> {
        let (sets, _) = self.key_sets(cx, false)?;
        let n = self.searches(cx, sets.len());
        for keys in sets {
            for r in (BtScan::new(cx.cluster, &self.bt, keys, false).tids_only()).predicate(cx.xact)
            {
                cx.check_cancel()?;
                out.insert(r?.0);
            }
        }
        Ok(n)
    }
}

/// A GiST index scan's state: the hits in scan order, the quals and
/// ORDER BY expressions over the heap row (`indexqualorig`,
/// `indexorderbyorig`) and the reorder queue of nodeIndexscan.c
/// `IndexNextWithReorder`.
struct GistNode {
    keys: crate::gistutil::GistKeys,
    hits: Option<std::vec::IntoIter<storage::gist::scan::Hit>>,
    recheck: Vec<ExprState>,
    /// Per ORDER BY: the expression and whether it is float4.
    orderby: Vec<(ExprState, bool)>,
    reorder: storage::gist::scan::PairingHeap<(Vec<Option<f64>>, Row, Tid)>,
    /// `xs_orderbyvals` of the last index tuple.
    last: Vec<Option<f64>>,
    reached_end: bool,
    /// An index-only scan (`IndexOnlyNext`: no reordering).
    index_only: bool,
}

/// `cmp_orderbyvals` (NULLs last).
fn cmp_orderbyvals(a: &[Option<f64>], b: &[Option<f64>]) -> i32 {
    for (x, y) in a.iter().zip(b) {
        match (x, y) {
            (None, Some(_)) => return 1,
            (Some(_), None) => return -1,
            (None, None) => return 0,
            (Some(x), Some(y)) => {
                let c = types::float8_cmp(*x, *y) as i32;
                if c != 0 {
                    return c;
                }
            }
        }
    }
    0
}

fn reorder_cmp(a: &(Vec<Option<f64>>, Row, Tid), b: &(Vec<Option<f64>>, Row, Tid)) -> i32 {
    cmp_orderbyvals(&b.0, &a.0)
}

impl GistNode {
    fn new(cx: &ExecCx, spec: &IndexScanSpec, heap: &Layout, index_only: bool) -> Result<GistNode> {
        let cat = cx.io.cat;
        Ok(GistNode {
            keys: crate::gistutil::GistKeys::new(cx, spec)?,
            hits: None,
            recheck: (spec.quals.iter())
                .map(|(_, e)| compile(cat, e, heap))
                .collect::<Result<_>>()?,
            orderby: (spec.orderbys.iter())
                .map(|(_, e)| Ok((compile(cat, e, heap)?, e.typ() == types::typoid::FLOAT4)))
                .collect::<Result<_>>()?,
            reorder: Default::default(),
            last: Vec::new(),
            reached_end: false,
            index_only,
        })
    }

    /// The index's distances as the ORDER BY type has them.
    fn index_dists(&self, d: &[Option<f64>]) -> Vec<Option<f64>> {
        d.iter()
            .zip(&self.orderby)
            .map(|(v, (_, f4))| v.map(|x| if *f4 { x as f32 as f64 } else { x }))
            .collect()
    }

    /// `IndexNext` / `IndexNextWithReorder`.
    fn next(&mut self, cx: &ExecCx, heap: &HeapCols) -> Result<Option<(Row, Tid)>> {
        if self.hits.is_none() {
            let (h, n) = self.keys.hits(cx)?;
            cx.instr(|i| i.searches += n as f64);
            self.hits = Some(h.into_iter());
        }
        loop {
            cx.check_cancel()?;
            let has_top = !self.reorder.is_empty();
            if has_top {
                let top = self.reorder.first().unwrap();
                if self.reached_end || cmp_orderbyvals(&top.0, &self.last) <= 0 {
                    let (_, row, tid) = self.reorder.remove_first(&mut reorder_cmp).unwrap();
                    return Ok(Some((row, tid)));
                }
            } else if self.reached_end {
                heap.done();
                return Ok(None);
            }
            let Some(mut hit) = self.hits.as_mut().unwrap().next() else {
                self.reached_end = true;
                continue;
            };
            // (the heap is read even when it needn't be: Heap Fetches only)
            heap.skip_heap(cx, hit.tid.0, || true);
            let Some((row, tid)) = heap.fetch(cx, hit.tid)? else {
                continue;
            };
            hit.tid = tid;
            if hit.recheck && !super::expr::qual_n(&self.recheck, &row, cx, 2)? {
                continue;
            }
            if self.index_only && !self.orderby.is_empty() && hit.recheck_distances {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "lossy distance functions are not supported in index-only scans"
                ));
            }
            if self.orderby.is_empty() || self.index_only {
                return Ok(Some((row, hit.tid)));
            }
            self.last = self.index_dists(&hit.distances);
            let (exact, fetched) = if hit.recheck_distances {
                let mut v = Vec::with_capacity(self.orderby.len());
                for (e, f4) in &self.orderby {
                    v.push(
                        e.eval(&row, cx, None)?
                            .map(|d| if *f4 { d.as_f32() as f64 } else { d.as_f64() }),
                    );
                }
                let c = cmp_orderbyvals(&v, &self.last);
                if c < 0 {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "index returned tuples in wrong order"
                    ));
                }
                (c == 0, v)
            } else {
                (true, self.last.clone())
            };
            let later = has_top && cmp_orderbyvals(&fetched, &self.reorder.first().unwrap().0) > 0;
            if !exact || later {
                self.reorder.add((fetched, row, hit.tid), &mut reorder_cmp);
                continue;
            }
            return Ok(Some((row, hit.tid)));
        }
    }
}

/// A hash index scan: the candidate TIDs (fetched at the first row) and
/// the conditions every row is rechecked against.
struct HashNode {
    keys: crate::hashutil::HashKeys,
    recheck: Vec<ExprState>,
    tids: Option<std::vec::IntoIter<Tid>>,
}

/// How a btree index-only scan makes its row from an index tuple
/// (`StoreIndexTuple`): per column of the row, the index column holding
/// it and whether that is a `name` stored as `cstring` (btree's
/// `name_ops`: `ioss_NameCStringAttNums`).
struct IndexCols {
    cols: Vec<(usize, bool)>,
    /// The index columns to deform, and the buffer they go to.
    natts: usize,
    vals: std::cell::RefCell<Row>,
    /// `cols` are the index's first `natts` columns, in order (no name
    /// padding): the row is the deformed columns.
    direct: bool,
}

impl IndexCols {
    /// `None` when some column of `cols` isn't an index column (the
    /// planner's `check_index_only` makes sure they all are; system
    /// columns aren't).
    fn new(cx: &ExecCx, relid: Oid, indexid: Oid, cols: &[i16], bt: &BtIndex) -> Option<Self> {
        const CSTRING: Oid = super::typeio::oid::CSTRING;
        let cat = cx.io.cat;
        let indkey = &cat.index(indexid)?.indkey;
        let heap = cat.columns(relid);
        let cols = (cols.iter())
            .map(|&a| {
                let j = indkey.iter().position(|&k| k == a && a > 0)?;
                let name = bt.atts.get(j)?.typid == CSTRING
                    && heap.get(a as usize - 1)?.atttypid == types::typoid::NAME;
                Some((j, name))
            })
            .collect::<Option<Vec<_>>>()?;
        let natts = cols.iter().map(|&(j, _)| j + 1).max().unwrap_or(0);
        let direct = cols
            .iter()
            .enumerate()
            .all(|(i, &(j, name))| i == j && !name);
        Some(IndexCols {
            cols,
            natts,
            vals: Default::default(),
            direct,
        })
    }

    /// The row of index tuple `itup`, in `out` (a recycled buffer).
    fn row(&self, bt: &BtIndex, itup: &[u8], mut out: Row) -> Result<Row> {
        out.clear();
        if self.natts == 0 {
            return Ok(out);
        }
        // (the usual case: the leading columns in order, deformed in place)
        if self.direct {
            bt.deform_into(itup, self.natts, &mut out)?;
            return Ok(out);
        }
        let vals = &mut *self.vals.borrow_mut();
        bt.deform_into(itup, self.natts, vals)?;
        out.extend((self.cols.iter()).map(|&(j, name)| match (&vals[j], name) {
            (Some(d), true) => {
                // namestrcpy: NUL-padded to NAMEDATALEN
                let mut b = d.as_bytes().to_vec();
                b.resize(types::NAMEDATALEN, 0);
                Some(Datum::from_bytes(b))
            }
            (v, _) => v.clone(),
        }));
        Ok(out)
    }
}

/// `IndexScanState` (and `IndexOnlyScanState`).
pub struct IndexScanNode {
    heap: HeapCols,
    /// A btree index-only scan: how rows come from index tuples.
    itup: Option<IndexCols>,
    indexid: Oid,
    keys: Option<IndexKeys>,
    gist: Option<Box<GistNode>>,
    hash: Option<Box<HashNode>>,
    backward: bool,
    filter: Vec<ExprState>,
    started: bool,
    sets: std::vec::IntoIter<Vec<ScanKey>>,
    recheck: Vec<usize>,
    /// The btree scan, kept across rescans (`btrescan`); `live` while it
    /// runs a key set.
    cur: Option<BtScan<'static>>,
    live: bool,
    /// A Parallel Index Scan's shared btree position, its key sets (one
    /// primitive scan each) and the one `cur` runs.
    par: Option<std::sync::Arc<storage::nbtree::scan::BtParallel>>,
    par_sets: Vec<Vec<ScanKey>>,
    par_set: usize,
    /// The heap row returned last.
    last: Option<storage::Tid>,
    /// A rescan's key arguments ([`IndexKeys::eval_args`]), reused.
    args: Vec<Option<Datum>>,
}

impl<'a> IndexScanNode {
    pub fn new(cx: &ExecCx<'a>, plan: &Plan) -> Result<IndexScanNode> {
        let Plan::IndexScan {
            relid,
            cols,
            qual: q,
            index,
            backward,
            index_only,
            ..
        } = plan
        else {
            unreachable!()
        };
        let l = layout_of(&plan.layout());
        let cat = cx.io.cat;
        let is_gist = crate::gistutil::gist_like(cat.rel_am(index.indexid));
        let hash = match cat.rel(index.indexid) {
            Some(_) if cat.rel_am(index.indexid) == storage::hash::HASH_AM_OID => {
                Some(Box::new(HashNode {
                    keys: crate::hashutil::HashKeys::new(cx, index)?,
                    recheck: (index.quals.iter())
                        .map(|(_, e)| compile(cat, e, &l))
                        .collect::<Result<_>>()?,
                    tids: None,
                }))
            }
            _ => None,
        };
        let mut heap = HeapCols::new(cx, *relid, cols)?;
        if *index_only {
            heap.index_only(cx, index.indexid);
        }
        let keys = if is_gist || hash.is_some() {
            None
        } else {
            Some(IndexKeys::new(cx, index, &l)?)
        };
        let itup = (keys.as_ref())
            .filter(|_| *index_only)
            .and_then(|k| IndexCols::new(cx, *relid, index.indexid, cols, &k.bt));
        Ok(IndexScanNode {
            heap,
            itup,
            indexid: index.indexid,
            keys,
            gist: if is_gist {
                Some(Box::new(GistNode::new(cx, index, &l, *index_only)?))
            } else {
                None
            },
            hash,
            backward: *backward,
            filter: q
                .iter()
                .map(|e| compile(cat, e, &l))
                .collect::<Result<_>>()?,
            started: false,
            sets: Vec::new().into_iter(),
            recheck: Vec::new(),
            cur: None,
            live: false,
            par: match cx.shared(plan) {
                Some(super::parallel::Shared::Btree(b)) => Some(b),
                _ => None,
            },
            par_sets: Vec::new(),
            par_set: 0,
            last: None,
            args: Vec::new(),
        })
    }

    /// `ExecReScanIndexScan` of a plain btree scan: the next [`Self::next`]
    /// evaluates its keys again (for new parameter values) and starts at
    /// the first entry. False for GiST, hash and parallel scans.
    pub fn rescan(&mut self) -> bool {
        if self.gist.is_some() || self.hash.is_some() || self.par.is_some() {
            return false;
        }
        self.started = false;
        self.sets = Vec::new().into_iter();
        self.recheck.clear();
        self.live = false;
        self.last = None;
        self.heap.vm_reset();
        // (index_rescan's table_index_fetch_reset keeps the heap block
        // pinned: the next probe often reads the same one)
        true
    }

    pub fn recycle(&self, r: Row) {
        self.heap.recycle(r);
    }

    pub fn current_tid(&self) -> Option<(Oid, storage::Tid)> {
        self.last.map(|t| (self.heap.relid, t))
    }

    #[inline(never)]
    pub fn next(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        let id = self.indexid;
        if let Some(g) = &mut self.gist {
            self.last = None;
            if !self.started {
                self.started = true;
                cx.stat(|s, _| s.count_index_scan(id, 1));
            }
            loop {
                let Some((row, tid)) = g.next(cx, &self.heap)? else {
                    return Ok(None);
                };
                cx.stat(|s, _| {
                    s.count_returned(id, 1);
                    s.count_fetched(id, 1);
                });
                if qual(&self.filter, &row, cx)? {
                    self.last = Some(tid);
                    return Ok(Some(row));
                }
            }
        }
        if let Some(h) = &mut self.hash {
            self.last = None;
            if h.tids.is_none() {
                let (mut t, n) = h.keys.tids(cx)?;
                cx.instr(|i| i.searches += n as f64);
                cx.stat(|s, _| s.count_index_scan(id, n as i64));
                if self.backward {
                    t.reverse();
                }
                h.tids = Some(t.into_iter());
            }
            loop {
                cx.check_cancel()?;
                let Some(tid) = h.tids.as_mut().unwrap().next() else {
                    self.heap.done();
                    return Ok(None);
                };
                cx.stat(|s, _| s.count_returned(id, 1));
                // (the heap is read even when it needn't be: Heap Fetches only)
                self.heap.skip_heap(cx, tid.0, || true);
                let Some((row, tid)) = self.heap.fetch(cx, tid)? else {
                    continue;
                };
                cx.stat(|s, _| s.count_fetched(id, 1));
                if super::expr::qual_n(&h.recheck, &row, cx, 2)? && qual(&self.filter, &row, cx)? {
                    self.last = Some(tid);
                    return Ok(Some(row));
                }
            }
        }
        let keys = self.keys.as_ref().unwrap();
        if !self.started
            && self.par.is_none()
            && let Some(s) = self.cur.as_mut()
            && let Some(any) = keys.eval_args(cx, &mut self.args, &mut self.recheck)?
        {
            // a rescan with new arguments: the scan's keys get them in place
            self.started = true;
            if any {
                cx.instr(|i| i.searches += 1.0);
                cx.stat(|s, _| s.count_scan(id, 1));
                // (as below: start on the last leaf, except under EXPLAIN ANALYZE)
                let near = s.leaf().filter(|_| cx.instr.is_none());
                s.rescan_args(&self.args, near)?;
                self.live = true;
            } else {
                cx.stat(|s, _| s.count_scan(id, 0));
            }
        }
        if !self.started {
            self.started = true;
            let (sets, re) = keys.key_sets(cx, self.backward)?;
            self.recheck = re;
            if self.par.is_some() {
                // counted as participants descend
                self.par_sets = sets;
            } else {
                let n = keys.searches(cx, sets.len());
                cx.instr(|i| i.searches += n as f64);
                // (its pages counted as read)
                cx.stat(|s, _| s.count_scan(id, n as i64));
                self.sets = sets.into_iter();
            }
        }
        self.last = None;
        loop {
            cx.check_cancel()?;
            if !self.live {
                // (a new key set: entries from a new leaf copy)
                self.heap.vm_reset();
                let keys = match &self.par {
                    None => self.sets.next(),
                    Some(p) => {
                        let s = p.set().filter(|&s| s < self.par_sets.len());
                        self.par_set = s.unwrap_or(0);
                        s.map(|s| self.par_sets[s].clone())
                    }
                };
                // (the heap block stays pinned, as table_index_fetch_reset
                // keeps it: matches heapam_indexscan.c heapam_index_fetch_reset)
                let Some(keys) = keys else {
                    return Ok(None);
                };
                self.live = true;
                // Start on the leaf the last key set got to (BtScan::near),
                // except under EXPLAIN ANALYZE, whose Buffers count stock's
                // descents.
                let near = (self.cur.as_ref())
                    .and_then(BtScan::leaf)
                    .filter(|_| cx.instr.is_none());
                if let Some(s) = self.cur.as_mut().filter(|_| self.par.is_none()) {
                    s.rescan(keys, near)?;
                    continue;
                }
                let mut scan = BtScan::shared(
                    cx.xact.cluster().clone(),
                    self.keys.as_ref().unwrap().bt.clone(),
                    keys,
                    self.backward,
                );
                // (no columns from the index: count(*))
                if self.itup.as_ref().is_none_or(|ic| ic.natts == 0) {
                    scan = scan.tids_only();
                }
                let scan = scan.predicate(cx.xact);
                self.cur = Some(match &self.par {
                    Some(p) => scan.parallel(p.clone(), self.par_set, self.par_sets.len()),
                    None => scan,
                });
            }
            let r = self.cur.as_mut().unwrap().next_tid();
            let (hits, reads) = self.cur.as_mut().unwrap().take_pages();
            if hits + reads > 0 {
                cx.stat(|s, _| s.count_blocks(id, hits, reads));
            }
            // (no page read since the last entry: the same leaf copy)
            let same_leaf = hits + reads == 0;
            if self.par.is_some() {
                // _bt_first's pgstat_count_index_scan, by whoever descends
                let d = self.cur.as_mut().unwrap().take_descents();
                let n = self.par_sets.len();
                let keys = self.keys.as_ref().unwrap();
                if d > 0 && (self.par_set == 0 || keys.searches(cx, n) == n) {
                    cx.instr(|i| i.searches += d as f64);
                    cx.stat(|s, _| s.count_scan(id, d as i64));
                }
            }
            let Some(r) = r else {
                self.live = false;
                if self.par.is_some() {
                    self.cur = None;
                }
                continue;
            };
            let tid = r?;
            // IndexOnlyNext: the VM bit read first, then whether the TID
            // may have been recycled since the leaf was read
            let cur = self.cur.as_ref().unwrap();
            if !same_leaf {
                let rest = cur.queued_tids().map(|t| t.0);
                self.heap.vm_leaf(std::iter::once(tid.0).chain(rest));
            }
            let skip = self.heap.skip_heap(cx, tid.0, || cur.tids_stable());
            let (row, tid) = match &self.itup {
                Some(ic) if skip => {
                    self.heap.count_returned();
                    self.heap.lock_page(cx, tid.0);
                    let spare = std::mem::take(&mut *self.heap.spare.borrow_mut());
                    // (the index tuple read in the scan's copy of the leaf)
                    let itup = self.cur.as_mut().unwrap().last_tuple();
                    (ic.row(&self.keys.as_ref().unwrap().bt, itup, spare)?, tid)
                }
                _ => {
                    let fetched = self.heap.fetch(cx, tid);
                    cx.stat(|s, _| s.count_index_tuple(id, matches!(fetched, Ok(Some(_)))));
                    let Some(rt) = fetched? else {
                        // kill_prior_tuple (index_fetch_heap's all_dead)
                        if cx.xact.surely_dead(self.heap.loc, tid)? {
                            self.cur.as_mut().unwrap().kill_prior();
                        }
                        continue;
                    };
                    rt
                }
            };
            let mut ok = true;
            for &i in &self.recheck {
                let q = &self.keys.as_ref().unwrap().quals[i];
                if !q.recheck.eval(&row, cx, None)?.is_some_and(|d| d.as_bool()) {
                    // nbtree checks row comparisons and keys itself: not counted
                    if !matches!(q.kind, KeyKind::Row { .. }) && !q.call_op {
                        cx.filtered(2);
                    }
                    ok = false;
                    break;
                }
            }
            if ok && qual(&self.filter, &row, cx)? {
                self.last = Some(tid);
                return Ok(Some(row));
            }
        }
    }
}

/// A bitmap tree (BitmapIndexScan / BitmapAnd / BitmapOr), compiled.
enum BitmapTree {
    Index(usize, Oid, IndexKeys),
    Gin(usize, Oid, crate::ginutil::GinKeys),
    Gist(usize, Oid, crate::gistutil::GistKeys),
    Hash(usize, Oid, crate::hashutil::HashKeys),
    Brin(usize, Oid, crate::brinutil::BrinKeys),
    Ext(usize, Oid, crate::extam::ExtKeys),
    And(usize, Vec<BitmapTree>),
    Or(usize, Vec<BitmapTree>),
}

impl BitmapTree {
    fn new(cx: &ExecCx, p: &Plan, heap: &Layout) -> Result<BitmapTree> {
        Ok(match p {
            Plan::BitmapIndexScan { index, .. }
                if cx.io.cat.rel_am(index.indexid) == crate::ginutil::GIN_AM_OID =>
            {
                BitmapTree::Gin(
                    cx.instr
                        .as_ref()
                        .map_or(super::instr::key(p), |i| i.resolve(p)),
                    index.indexid,
                    crate::ginutil::GinKeys::new(cx, index)?,
                )
            }
            Plan::BitmapIndexScan { index, .. }
                if crate::gistutil::gist_like(cx.io.cat.rel_am(index.indexid)) =>
            {
                BitmapTree::Gist(
                    cx.instr
                        .as_ref()
                        .map_or(super::instr::key(p), |i| i.resolve(p)),
                    index.indexid,
                    crate::gistutil::GistKeys::new(cx, index)?,
                )
            }
            Plan::BitmapIndexScan { index, .. }
                if cx.io.cat.rel_am(index.indexid) == storage::hash::HASH_AM_OID =>
            {
                BitmapTree::Hash(
                    cx.instr
                        .as_ref()
                        .map_or(super::instr::key(p), |i| i.resolve(p)),
                    index.indexid,
                    crate::hashutil::HashKeys::new(cx, index)?,
                )
            }
            Plan::BitmapIndexScan { index, .. }
                if cx.io.cat.rel_am(index.indexid) == crate::brinutil::BRIN_AM_OID =>
            {
                BitmapTree::Brin(
                    cx.instr
                        .as_ref()
                        .map_or(super::instr::key(p), |i| i.resolve(p)),
                    index.indexid,
                    crate::brinutil::BrinKeys::new(cx, index)?,
                )
            }
            Plan::BitmapIndexScan { index, .. }
                if cx.io.cat.rel_am(index.indexid) == catalog::EXT_AM_KIND =>
            {
                BitmapTree::Ext(
                    cx.instr
                        .as_ref()
                        .map_or(super::instr::key(p), |i| i.resolve(p)),
                    index.indexid,
                    crate::extam::ExtKeys::new(cx, index)?,
                )
            }
            Plan::BitmapIndexScan { index, .. } => BitmapTree::Index(
                cx.instr
                    .as_ref()
                    .map_or(super::instr::key(p), |i| i.resolve(p)),
                index.indexid,
                IndexKeys::new(cx, index, heap)?,
            ),
            Plan::BitmapAnd { children, .. } => BitmapTree::And(
                cx.instr
                    .as_ref()
                    .map_or(super::instr::key(p), |i| i.resolve(p)),
                children
                    .iter()
                    .map(|c| BitmapTree::new(cx, c, heap))
                    .collect::<Result<_>>()?,
            ),
            Plan::BitmapOr { children, .. } => BitmapTree::Or(
                cx.instr
                    .as_ref()
                    .map_or(super::instr::key(p), |i| i.resolve(p)),
                children
                    .iter()
                    .map(|c| BitmapTree::new(cx, c, heap))
                    .collect::<Result<_>>()?,
            ),
            _ => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unrecognized node type in bitmap tree"
                ));
            }
        })
    }

    /// `MultiExecProcNode`: the TID set (`tbm_intersect` / `tbm_union`).
    fn exec(&self, cx: &ExecCx) -> Result<BTreeSet<Tid>> {
        let (key, searches, set) = match self {
            BitmapTree::Index(k, id, i) => {
                let mut s = BTreeSet::new();
                let n = i.tids(cx, &mut s)?;
                count_bitmap(cx, *id, n, s.len());
                (*k, n, s)
            }
            BitmapTree::Gin(k, id, g) => {
                let mut s = BTreeSet::new();
                let n = g.tids(cx, &mut s)?;
                count_bitmap(cx, *id, 1, s.len());
                (*k, n, s)
            }
            BitmapTree::Gist(k, id, g) => {
                let mut s = BTreeSet::new();
                let n = g.tids(cx, &mut s)?;
                count_bitmap(cx, *id, 1, s.len());
                (*k, n, s)
            }
            BitmapTree::Hash(k, id, h) => {
                let (t, n) = h.tids(cx)?;
                count_bitmap(cx, *id, n, t.len());
                (*k, n, t.into_iter().collect())
            }
            BitmapTree::Ext(k, id, b) => {
                let t = b.tids(cx)?;
                count_bitmap(cx, *id, 1, t.len());
                (*k, 1, t.into_iter().collect())
            }
            BitmapTree::Brin(k, id, b) => {
                let pages = b.pages(cx)?;
                count_bitmap(cx, *id, 1, pages.len() * 10);
                // bringetbitmap's return: 10 per page
                if let Some(i) = &cx.instr {
                    i.with(*k, |i| {
                        i.nloops += 1.0;
                        i.ntuples += pages.len() as f64 * 10.0;
                        i.searches += 1.0;
                    });
                }
                return Ok(pages.into_iter().map(|p| (p, 0)).collect());
            }

            BitmapTree::And(k, cs) => {
                let mut acc: Option<BTreeSet<Tid>> = None;
                for c in cs {
                    let s = c.exec(cx)?;
                    acc = Some(match acc {
                        None => s,
                        Some(a) => intersect(&a, &s),
                    });
                    if acc.as_ref().is_some_and(|a| a.is_empty()) {
                        break;
                    }
                }
                (*k, 0, acc.unwrap_or_default())
            }
            BitmapTree::Or(k, cs) => {
                let mut acc = BTreeSet::new();
                for c in cs {
                    acc.extend(c.exec(cx)?);
                }
                // a lossy page covers its exact TIDs
                let lossy: BTreeSet<u32> = acc.iter().filter(|t| t.1 == 0).map(|t| t.0).collect();
                acc.retain(|t| t.1 == 0 || !lossy.contains(&t.0));
                (*k, 0, acc)
            }
        };
        if let Some(i) = &cx.instr {
            i.with(key, |i| {
                i.nloops += 1.0;
                i.ntuples += set.len() as f64;
                i.searches += searches as f64;
            });
        }
        Ok(set)
    }
}

/// An index's part in a bitmap scan: `pgstat_count_index_scan` per
/// search, `pgstat_count_index_tuples` of the TIDs it returned.
fn count_bitmap(cx: &ExecCx, index: Oid, searches: usize, ntids: usize) {
    cx.stat(|s, _| {
        s.count_index_scan(index, searches as i64);
        s.count_returned(index, ntids as i64);
    });
}

/// `tbm_intersect`: a lossy page keeps the other side's TIDs on it.
fn intersect(a: &BTreeSet<Tid>, b: &BTreeSet<Tid>) -> BTreeSet<Tid> {
    let mut out = BTreeSet::new();
    for &t in a {
        if t.1 == 0 {
            if b.contains(&t) {
                out.insert(t);
            } else {
                out.extend(b.range((t.0, 1)..=(t.0, u16::MAX)));
            }
        } else if b.contains(&t) || b.contains(&(t.0, 0)) {
            out.insert(t);
        }
    }
    out
}

/// `BitmapHeapScanState`: the bitmap's TIDs in order, rechecked.
pub struct BitmapHeapNode {
    heap: HeapCols,
    tree: BitmapTree,
    recheck: Vec<ExprState>,
    filter: Vec<ExprState>,
    tids: Option<std::iter::Peekable<std::collections::btree_set::IntoIter<Tid>>>,
    /// The visible rows left on the page being read.
    page: std::vec::IntoIter<Row>,
    /// A Parallel Bitmap Heap Scan's shared bitmap and page iterator.
    par: Option<std::sync::Arc<super::parallel::SharedBitmap>>,
}

impl BitmapHeapNode {
    pub fn new(cx: &ExecCx, plan: &Plan) -> Result<BitmapHeapNode> {
        let Plan::BitmapHeapScan {
            relid,
            cols,
            qual: q,
            recheck,
            bitmap,
            ..
        } = plan
        else {
            unreachable!()
        };
        let l = layout_of(&plan.layout());
        let cat = cx.io.cat;
        Ok(BitmapHeapNode {
            heap: HeapCols::new(cx, *relid, cols)?,
            tree: BitmapTree::new(cx, bitmap, &l)?,
            recheck: recheck
                .iter()
                .map(|e| compile(cat, e, &l))
                .collect::<Result<_>>()?,
            filter: q
                .iter()
                .map(|e| compile(cat, e, &l))
                .collect::<Result<_>>()?,
            tids: None,
            page: Vec::new().into_iter(),
            par: match cx.shared(plan) {
                Some(super::parallel::Shared::Bitmap(b)) => Some(b),
                _ => None,
            },
        })
    }

    /// The next heap page of the bitmap and its offsets (0: all of a
    /// lossy page's), `None` at the end. In a parallel scan the first
    /// participant builds the bitmap (`BitmapShouldInitializeSharedState`)
    /// and each page goes to one participant (`tbm_shared_iterate`).
    // matches src/backend/executor/nodeBitmapHeapscan.c BitmapTableScanSetup
    fn next_page(&mut self, cx: &ExecCx) -> Result<Option<(u32, Vec<u16>)>> {
        let Some(par) = &self.par else {
            let tids = self.tids.as_mut().unwrap();
            let Some(&(blk, _)) = tids.peek() else {
                return Ok(None);
            };
            let mut offs = Vec::new();
            while let Some((_, o)) = tids.next_if(|t| t.0 == blk) {
                offs.push(o);
            }
            return Ok(Some((blk, offs)));
        };
        let pages = par.pages.get_or_init(|| {
            let set = self.tree.exec(cx)?;
            let mut pages: Vec<(u32, Vec<u16>)> = Vec::new();
            for (blk, off) in set {
                match pages.last_mut() {
                    Some((b, offs)) if *b == blk => offs.push(off),
                    _ => pages.push((blk, vec![off])),
                }
            }
            Ok(pages)
        });
        let pages = pages.as_ref().map_err(|e| e.clone())?;
        let i = par.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let Some((blk, offs)) = pages.get(i) else {
            return Ok(None);
        };
        // (heapam_scan_bitmap_next_block's stats, per page read)
        let lossy = offs.contains(&0);
        cx.instr(|i| match lossy {
            true => i.lossy_pages += 1.0,
            false => i.exact_pages += 1.0,
        });
        Ok(Some((*blk, offs.clone())))
    }

    /// `ExecReScanBitmapHeapScan`: the bitmap is built again at the next
    /// row. Not for a parallel scan.
    pub fn rescan(&mut self) -> bool {
        if self.par.is_some() {
            return false;
        }
        self.tids = None;
        self.page = Vec::new().into_iter();
        true
    }

    pub fn next(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
        if self.tids.is_none() && self.par.is_none() {
            let set = self.tree.exec(cx)?;
            let lossy: BTreeSet<u32> = set.iter().filter(|t| t.1 == 0).map(|t| t.0).collect();
            let pages = set
                .iter()
                .map(|t| t.0)
                .collect::<std::collections::BTreeSet<_>>()
                .len();
            cx.instr(|i| {
                i.exact_pages += (pages - lossy.len()) as f64;
                i.lossy_pages += lossy.len() as f64;
            });
            self.tids = Some(set.into_iter().peekable());
        }
        loop {
            cx.check_cancel()?;
            let Some(row) = self.page.next() else {
                // heapam_scan_bitmap_next_block: on entering a page, fetch
                // (SIREAD-lock, conflict-out check) every visible tuple of
                // it before returning any row
                let Some((blk, mut offs)) = self.next_page(cx)? else {
                    self.heap.done();
                    return Ok(None);
                };
                if offs.contains(&0) {
                    // a lossy page: every line pointer on it
                    offs = (1..=self.heap.max_offset(cx, blk)?).collect();
                }
                let mut rows = Vec::new();
                for o in offs {
                    if let Some((row, _)) = self.heap.fetch(cx, (blk, o))? {
                        rows.push(row);
                    }
                }
                self.page = rows.into_iter();
                continue;
            };
            let rel = self.heap.relid;
            cx.stat(|s, _| s.count_fetched(rel, 1));
            // ponytail: always rechecked, as if every page were lossy
            if super::expr::qual_n(&self.recheck, &row, cx, 2)? && qual(&self.filter, &row, cx)? {
                return Ok(Some(row));
            }
        }
    }
}
