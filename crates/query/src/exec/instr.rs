//! Per-node run-time statistics for EXPLAIN ANALYZE (executor/instrument.c,
//! `InstrStartNode`/`InstrStopNode`). Nodes are keyed by the address of
//! their [`Plan`], so EXPLAIN finds the numbers of the node it prints; a
//! running node holds its own counters ([`Stat`], as `PlanState` holds its
//! `Instrumentation`), so a row costs no lookup.

use super::{ExecCx, Keep, Node, Row};
use crate::nodes::Plan;
use errors::Result;
use std::cell::{Cell, RefCell};
use std::collections::HashMap as StdMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;
use std::sync::Arc;

/// Node keys are addresses: one multiply instead of SipHash per row.
#[derive(Default)]
pub struct KeyHasher(u64);
impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, b: &[u8]) {
        for &x in b {
            self.0 = (self.0 << 8 | x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }
    fn write_usize(&mut self, n: usize) {
        self.0 = (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}
pub type HashMap<K, V> = StdMap<K, V, BuildHasherDefault<KeyHasher>>;

/// Node-specific detail lines (`show_sort_info`, `show_hash_info`, ...).
#[derive(Clone, Debug, Default)]
pub enum Extra {
    #[default]
    None,
    Sort {
        method: &'static str,
        space_type: &'static str,
        kb: u64,
    },
    /// `IncrementalSortInfo`: its full-sort and prefix-sort groups.
    IncSort {
        full: GroupInfo,
        prefix: GroupInfo,
    },
    Hash {
        buckets: u64,
        buckets_orig: u64,
        batches: u64,
        batches_orig: u64,
        kb: u64,
    },
    HashAgg {
        batches: u64,
        kb: u64,
        disk_kb: u64,
    },
    /// `tuplestore_get_stats`: on disk, and the most bytes used.
    Storage {
        disk: bool,
        bytes: i64,
    },
    /// `MemoizeInstrumentation`.
    Memoize {
        hits: u64,
        misses: u64,
        evictions: u64,
        overflows: u64,
        peak_bytes: u64,
    },
}

/// `IncrementalSortGroupInfo`.
#[derive(Clone, Copy, Debug, Default)]
pub struct GroupInfo {
    pub count: u64,
    /// `TuplesortMethod` bits: 1 top-N heapsort, 2 quicksort, 4 external
    /// sort, 8 external merge.
    pub methods: u32,
    pub total_kb: u64,
    pub max_kb: u64,
    pub total_disk_kb: u64,
    pub max_disk_kb: u64,
}

/// `Instrumentation`.
#[derive(Clone, Debug, Default)]
pub struct Instr {
    pub ntuples: f64,
    pub nloops: f64,
    /// Seconds.
    pub startup: f64,
    pub total: f64,
    pub nfiltered1: f64,
    pub nfiltered2: f64,
    /// Index Only Scan heap fetches (`ntuples2`).
    pub heap_fetches: f64,
    /// Index Searches.
    pub searches: f64,
    /// Bitmap Heap Scan's exact heap blocks.
    pub exact_pages: f64,
    /// ... and lossy ones.
    pub lossy_pages: f64,
    /// MERGE's rows inserted, updated and deleted.
    pub merged: [f64; 3],
    /// Shared blocks hit and read under this node (`bufusage`, children
    /// included).
    // ponytail: no dirtied/written/local/temp counts (storage keeps no
    // per-session ones); those print as 0.
    pub blocks: (i64, i64),
    /// Temp blocks read and written under this node.
    pub temp: (i64, i64),
    /// WAL records, full page images, bytes and image bytes written under
    /// this node (`walusage`, children included).
    pub wal: [i64; 4],
    pub extra: Extra,
    /// Gather: the workers its last run launched (`nworkers_launched`).
    pub launched: u32,
    /// What each parallel worker counted of this node, by worker number
    /// (`worker_instrument`); the totals above include it.
    pub workers: Vec<Instr>,
}

impl Instr {
    /// `InstrAggNode`: add a parallel worker's statistics.
    // matches src/backend/executor/instrument.c InstrAggNode
    pub fn add(&mut self, o: &Instr) {
        self.ntuples += o.ntuples;
        self.nloops += o.nloops;
        self.startup += o.startup;
        self.total += o.total;
        self.nfiltered1 += o.nfiltered1;
        self.nfiltered2 += o.nfiltered2;
        self.heap_fetches += o.heap_fetches;
        self.searches += o.searches;
        self.exact_pages += o.exact_pages;
        self.lossy_pages += o.lossy_pages;
        for (a, b) in self.merged.iter_mut().zip(o.merged) {
            *a += b;
        }
        self.blocks.0 += o.blocks.0;
        self.blocks.1 += o.blocks.1;
        self.temp.0 += o.temp.0;
        self.temp.1 += o.temp.1;
        for (a, b) in self.wal.iter_mut().zip(o.wal) {
            *a += b;
        }
    }
}

/// One trigger's firings (`TriggerInstrumentation`).
#[derive(Clone, Debug)]
pub struct TrigStat {
    pub relid: u32,
    pub name: String,
    /// `tgconstraint`.
    pub constraint: u32,
    pub firings: u64,
    pub secs: f64,
}

/// One node's statistics, shared by the map and the node's [`InstrNode`]s.
type Stat = Rc<RefCell<Instr>>;

pub struct Instrumentation {
    pub timing: bool,
    /// `INSTRUMENT_WAL`: count each node's WAL ([`Instr::wal`]).
    pub wal: bool,
    /// `INSTRUMENT_BUFFERS`: count each node's blocks ([`Instr::blocks`],
    /// [`Instr::temp`]).
    pub buffers: bool,
    map: RefCell<HashMap<usize, Stat>>,
    /// The node whose `next` is running.
    cur: Cell<Option<Stat>>,
    /// Nodes of copied plan trees (LATERAL, recursive terms) -> originals.
    alias: RefCell<HashMap<usize, usize>>,
    pub trigs: RefCell<Vec<TrigStat>>,
    /// Each WITH query's store (disk, bytes): every scan of it shows the
    /// shared one (`show_ctescan_info`).
    pub ctes: RefCell<HashMap<usize, (bool, i64)>>,
    /// Index-only scans' visibility map pins (hits, reads) counted here
    /// and not in the session yet (added to [`ExecCx::blocks`]; the scan
    /// moves them to the session when it ends).
    pub(crate) vm_pins: Rc<Cell<(i64, i64)>>,
    /// Parallel workers' statistics not yet added ([`Late`]).
    pub(crate) late: Rc<RefCell<Vec<Late>>>,
}

/// A parallel worker's statistics as it ended: its number, the leader's
/// keys of the plan below the Gather and the worker's, in pre-order, and
/// the worker's statistics by its keys (`ExecParallelRetrieveInstrumentation`
/// adds them when the Gather shuts down; ours when they are read).
pub(crate) type Late = (usize, Arc<Vec<usize>>, Vec<usize>, HashMap<usize, Instr>);

/// A plan node's statistics key.
pub fn key(p: &Plan) -> usize {
    p as *const Plan as usize
}

impl Instrumentation {
    pub fn new(timing: bool) -> Self {
        Instrumentation {
            timing,
            wal: false,
            // (parallel workers aren't told: they count)
            buffers: true,
            map: RefCell::default(),
            cur: Cell::new(None),
            alias: RefCell::default(),
            trigs: RefCell::default(),
            ctes: RefCell::default(),
            late: Rc::default(),
            vm_pins: Rc::default(),
        }
    }

    /// Add the parallel workers' statistics that came in.
    // matches src/backend/executor/execParallel.c ExecParallelRetrieveInstrumentation
    fn absorb(&self) {
        let late = std::mem::take(&mut *self.late.borrow_mut());
        for (n, keys, wkeys, map) in late {
            let to: HashMap<usize, usize> = wkeys.into_iter().zip(keys.iter().copied()).collect();
            for (k, w) in map {
                self.with(to.get(&k).copied().unwrap_or(k), |dst| {
                    dst.add(&w);
                    // show_hash_info: the most any participant saw
                    // (ExecHashAccumInstrumentation)
                    if let Extra::Hash {
                        buckets,
                        buckets_orig,
                        batches,
                        batches_orig,
                        kb,
                    } = w.extra
                    {
                        dst.extra = match std::mem::take(&mut dst.extra) {
                            Extra::Hash {
                                buckets: b,
                                buckets_orig: bo,
                                batches: n,
                                batches_orig: no,
                                kb: k,
                            } => Extra::Hash {
                                buckets: b.max(buckets),
                                buckets_orig: bo.max(buckets_orig),
                                batches: n.max(batches),
                                batches_orig: no.max(batches_orig),
                                kb: k.max(kb),
                            },
                            _ => w.extra.clone(),
                        };
                    }
                    if dst.workers.len() <= n {
                        dst.workers.resize_with(n + 1, Instr::default);
                    }
                    dst.workers[n] = w;
                });
            }
        }
    }

    /// The statistics key of `p` (of its original if it is a copy).
    pub fn resolve(&self, p: &Plan) -> usize {
        let k = key(p);
        self.alias.borrow().get(&k).copied().unwrap_or(k)
    }

    /// The (moved) root of a copy counts as the original with key `k`.
    pub fn alias_root(&self, copy: &Plan, k: usize) {
        self.alias.borrow_mut().insert(key(copy), k);
    }

    /// `copy` is a clone of `orig`: count its nodes as the originals
    /// (a root that is moved afterwards needs [`Self::alias_root`]).
    pub fn alias_tree(&self, copy: &Plan, orig: &Plan) {
        let orig_key = self.resolve(orig);
        self.alias.borrow_mut().insert(key(copy), orig_key);
        let (a, b) = (
            crate::explain::plan_children(copy),
            crate::explain::plan_children(orig),
        );
        for (c, o) in a.into_iter().zip(b) {
            self.alias_tree(c, o);
        }
    }

    /// Every node's statistics (a parallel worker's, for its leader).
    pub(crate) fn take_all(&self) -> HashMap<usize, Instr> {
        let map = std::mem::take(&mut *self.map.borrow_mut());
        map.into_iter().map(|(k, s)| (k, s.take())).collect()
    }

    pub fn get(&self, p: &Plan) -> Option<Instr> {
        self.absorb();
        self.map.borrow().get(&key(p)).map(|s| s.borrow().clone())
    }

    fn stat(&self, k: usize) -> Stat {
        self.map.borrow_mut().entry(k).or_default().clone()
    }

    /// `p`, which doesn't run, counts as `child` (the same statistics).
    pub fn share(&self, p: &Plan, child: &Plan) {
        let s = self.stat(self.resolve(child));
        self.map.borrow_mut().insert(self.resolve(p), s);
    }

    /// Whether `a` and `b` count as one ([`Self::share`]).
    pub fn shared(&self, a: &Plan, b: &Plan) -> bool {
        let m = self.map.borrow();
        matches!((m.get(&key(a)), m.get(&key(b))), (Some(x), Some(y)) if Rc::ptr_eq(x, y))
    }

    pub fn with<R>(&self, k: usize, f: impl FnOnce(&mut Instr) -> R) -> R {
        f(&mut self.stat(k).borrow_mut())
    }
}

impl ExecCx<'_> {
    /// Count a firing of trigger `t` on `relid`.
    pub fn trigger_fired(&self, relid: u32, t: &catalog::PgTrigger, secs: f64) {
        if let Some(i) = &self.instr {
            let mut v = i.trigs.borrow_mut();
            match v
                .iter_mut()
                .find(|x| x.relid == relid && x.name == t.tgname)
            {
                Some(x) => {
                    x.firings += 1;
                    x.secs += secs;
                }
                None => v.push(TrigStat {
                    relid,
                    name: t.tgname.clone(),
                    constraint: t.tgconstraint,
                    firings: 1,
                    secs,
                }),
            }
        }
    }

    /// Update the statistics of the running node (a no-op without ANALYZE).
    pub fn instr(&self, f: impl FnOnce(&mut Instr)) {
        if let Some(i) = &self.instr {
            match i.cur.take() {
                Some(s) => {
                    f(&mut s.borrow_mut());
                    i.cur.set(Some(s));
                }
                None => i.with(0, f),
            }
        }
    }

    /// The session's shared block hits and reads so far (`pgBufferUsage`).
    pub(crate) fn blocks(&self) -> (i64, i64) {
        let (h, r) = self.io.env.map_or((0, 0), |e| {
            let s = e.session.stats.borrow();
            (s.io_hits, s.io_reads)
        });
        let v = self.instr.as_ref().map_or((0, 0), |i| i.vm_pins.get());
        (h + v.0, r + v.1)
    }

    /// The session's shared block hits and reads ([`Self::blocks`]) and
    /// temp blocks read and written so far, in one read.
    pub(super) fn usage(&self) -> [i64; 4] {
        let Some(e) = self.io.env else {
            return [0; 4];
        };
        let (tr, tw) = match &*e.session.temp_files.borrow() {
            Some(t) => t.temp_blocks(),
            None => (0, 0),
        };
        let s = e.session.stats.borrow();
        let v = self.instr.as_ref().map_or((0, 0), |i| i.vm_pins.get());
        [
            s.io_hits + v.0,
            s.io_reads + v.1,
            tr as i64 + s.io_temp.0,
            tw as i64 + s.io_temp.1,
        ]
    }

    /// The session's WAL usage so far (`pgWalUsage`) if WAL is counted,
    /// as [`Instr::wal`] keeps it.
    pub(crate) fn wal_usage(&self) -> Option<[i64; 4]> {
        self.instr.as_ref().filter(|i| i.wal)?;
        let w = self.xact.cluster().io.wal_usage();
        Some([w.records, w.fpi, w.bytes, w.fpi_bytes].map(|n| n as i64))
    }

    /// Add what the WAL usage grew by since `w0` ([`Self::wal_usage`]) to
    /// `i`.
    pub(crate) fn add_wal(&self, w0: Option<[i64; 4]>, i: &mut Instr) {
        if let (Some(w0), Some(w1)) = (w0, self.wal_usage()) {
            for k in 0..4 {
                i.wal[k] += w1[k] - w0[k];
            }
        }
    }

    /// `nfiltered1` (`which` 1) or `nfiltered2` (2) of the running node.
    /// (Inline: a scan's quals ask it per row filtered out.)
    #[inline]
    pub fn filtered(&self, which: u8) {
        if self.instr.is_none() {
            return;
        }
        self.instr(|i| {
            if which == 2 {
                i.nfiltered2 += 1.0
            } else {
                i.nfiltered1 += 1.0
            }
        });
    }
}

/// A node with `InstrStartNode`/`InstrStopNode` around its `next`.
pub struct InstrNode {
    /// (in [`Instrumentation::cur`] while the node runs)
    stat: Option<Stat>,
    pub(super) inner: Node,
    started: bool,
}

impl<'a> InstrNode {
    pub(super) fn new(ins: &Instrumentation, key: usize, inner: Node) -> Self {
        InstrNode {
            stat: Some(ins.stat(key)),
            inner,
            started: false,
        }
    }

    fn stat(&self) -> std::cell::RefMut<'_, Instr> {
        self.stat.as_ref().expect("node not running").borrow_mut()
    }

    /// Count the node's loop without running it (an async request that
    /// returns no row yet).
    pub(super) fn start(&mut self, cx: &ExecCx<'a>) {
        if cx.instr.is_some() && !std::mem::replace(&mut self.started, true) {
            self.stat().nloops += 1.0;
        }
    }

    /// [`Node::rescan`] of the node inside: its next row starts a loop.
    pub(super) fn rescan(&mut self) -> bool {
        self.started = false;
        self.inner.rescan()
    }

    #[inline]
    pub(super) fn next(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        match &cx.instr {
            None => self.inner.next(cx),
            Some(ins) if !(ins.timing || ins.buffers || ins.wal) => self.next_rows(cx, ins),
            Some(ins) => self.next_all(cx, ins),
        }
    }

    /// [`Self::next`] counting rows only (TIMING, BUFFERS and WAL off): a
    /// smaller frame.
    #[inline(never)]
    fn next_rows(&mut self, cx: &ExecCx<'a>, ins: &Instrumentation) -> Result<Option<Row>> {
        self.run::<false>(cx, ins, |n, cx| n.next(cx))
    }

    #[inline(never)]
    fn next_all(&mut self, cx: &ExecCx<'a>, ins: &Instrumentation) -> Result<Option<Row>> {
        self.run::<true>(cx, ins, |n, cx| n.next(cx))
    }

    /// [`Node::next_probe`]: the rows `keep` drops count as returned, as
    /// stock's scan returns them to the join that drops them.
    pub(super) fn next_probe(&mut self, cx: &ExecCx<'a>, keep: &mut Keep) -> Result<Option<Row>> {
        let Some(ins) = &cx.instr else {
            return self.inner.next_probe(cx, keep);
        };
        let mut dropped = 0u32;
        let r = self.run::<true>(cx, ins, |n, cx| {
            n.next_probe(cx, &mut |v, k| {
                let ok = keep(v, k)?;
                dropped += !ok as u32;
                Ok(ok)
            })
        });
        if dropped > 0 {
            self.stat().ntuples += dropped as f64;
        }
        r
    }

    // matches src/backend/executor/execProcnode.c ExecProcNodeInstr
    #[inline(always)]
    fn run<const ALL: bool>(
        &mut self,
        cx: &ExecCx<'a>,
        ins: &Instrumentation,
        f: impl FnOnce(&mut Node, &ExecCx<'a>) -> Result<Option<Row>>,
    ) -> Result<Option<Row>> {
        let first = !std::mem::replace(&mut self.started, true);
        if first {
            self.stat().nloops += 1.0;
        }
        let t = (ALL && ins.timing).then(super::clock::now);
        let b0 = (ALL && ins.buffers).then(|| cx.usage());
        let w0 = cx.wal_usage().filter(|_| ALL);
        // (moved, not cloned: no reference count per row)
        let prev = ins.cur.replace(self.stat.take());
        let r = f(&mut self.inner, cx);
        self.stat = ins.cur.replace(prev);
        let el = t.map(|t| super::clock::secs(super::clock::now() - t));
        let i = &mut *self.stat();
        if let Some(b0) = b0 {
            let b1 = cx.usage();
            let d: [i64; 4] = std::array::from_fn(|k| (b1[k] - b0[k]).max(0));
            i.blocks.0 += d[0];
            i.blocks.1 += d[1];
            i.temp.0 += d[2];
            i.temp.1 += d[3];
        }
        cx.add_wal(w0, i);
        if let Some(el) = el {
            if first {
                i.startup += el;
            }
            i.total += el;
        }
        if matches!(r, Ok(Some(_))) {
            i.ntuples += 1.0;
        }
        r
    }
}
