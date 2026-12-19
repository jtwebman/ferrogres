//! Parallel query: Gather and Gather Merge with worker threads
//! (access/transam/parallel.c, executor/execParallel.c, nodeGather.c,
//! nodeGatherMerge.c, tqueue.c). A worker is a thread with its own
//! session and executor state, made from what the leader hands it: the
//! transaction's xids, command id and combo cids, the snapshot, settings,
//! parameters and a copy of the plan. Its rows come back through a bounded
//! channel (the tuple queue), its errors and notices through the same one.
//! Workers share the state of the parallel-aware nodes ([`Shared`]):
//! Parallel Seq Scans' block allocators, Parallel Index Scans' btree
//! positions, Parallel Bitmap Heap Scans' bitmaps, Parallel Appends'
//! subplan choices and Parallel Hashes' tables ([`super::phj`]).
//!
//! ponytail: a Gather over other parallel-aware nodes (non-btree index
//! scans) runs in the leader alone, which gives the same
//! rows.

use super::instr::{self, Instr, Instrumentation};
use super::typeio::{Env, IoCx};
use super::{ExecCx, MergeAppend, Node, Row, init, sort_fns};
use crate::nodes::Plan;
use errors::{Msg as ErrMsg, PgError, Result, error, sqlstate};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex, atomic::AtomicU32};
use std::thread::JoinHandle;
use storage::nbtree::scan::BtParallel;
use storage::{Cluster, Oid, ParallelBlocks, Snapshot, Transaction};

/// Row batches a worker may have queued before it waits for the leader.
const QUEUE_BATCHES: usize = 4;

/// A worker sends its rows when it has this many bytes of them, or at its
/// end (shm_mq_send's flush at a quarter of `PARALLEL_TUPLE_QUEUE_SIZE`):
/// a worker that fails soon after its first rows reports only its error.
const BATCH_BYTES: usize = 65536 / 4;

/// What a worker sends its leader: rows (the tuple queue), notices (the
/// error queue), and at its end its error if any and its statistics.
enum Msg {
    Rows(Vec<Row>),
    Notice(PgError),
    End(Result<()>, Option<Box<WorkerEnd>>),
}

/// A worker's statistics at its end: EXPLAIN ANALYZE's, with its plan's
/// node keys in pre-order, and its table counts.
struct WorkerEnd {
    instr: Option<(Vec<usize>, super::instr::HashMap<usize, Instr>)>,
    counts: crate::pgstat::WorkerCounts,
}

/// What a worker is started with (`InitializeParallelDSM`'s serialized
/// state, `ExecInitParallelPlan`'s plan and parameters).
#[derive(Clone)]
struct Setup {
    cluster: Arc<Cluster>,
    xact: storage::xact::ParallelXact,
    snapshot: Snapshot,
    xact_snapshot: bool,
    read_only: bool,
    catalog: Arc<catalog::CatalogSnapshot>,
    sp: catalog::SearchPath,
    cfg: types::OutputConfig,
    dt: types::DateTimeConfig,
    guc: guc::Guc,
    role: Oid,
    superuser: bool,
    proc_number: u32,
    /// The leader's pid: the lock group the worker's locks join.
    leader_pid: i32,
    db: Oid,
    stats_hub: Option<Arc<crate::pgstat::StatsHub>>,
    sec_restricted: u32,
    temp: Option<crate::TempNamespace>,
    planned: Arc<crate::plan::Planned>,
    params: Vec<Option<types::Datum>>,
    ext_params: Vec<Option<types::Datum>>,
    /// The leader's values of the InitPlans below ([`level_init_plans`]).
    /// (Keyed as `cx.initplans`, at the workers' first parameter generation.)
    inits: Vec<((usize, usize), super::InitPlanValue)>,
    pscans: Vec<Shared>,
    timing: Option<bool>,
    bound: Option<i64>,
}

/// The plan nodes under `p`, in pre-order.
fn preorder<'p>(p: &'p Plan, out: &mut Vec<&'p Plan>) {
    out.push(p);
    for c in crate::explain::plan_children(p) {
        preorder(c, out);
    }
}

/// The InitPlans that the nodes of `p`'s query level read (stock's Gather
/// `initParam`, setrefs.c set_param_references): the leader evaluates them
/// before it launches the workers and sends them the values
/// (execParallel.c ExecInitParallelPlan), so no worker runs one again.
/// Stops at a Subquery Scan (another level's). ponytail: only the usual
/// nodes' expressions are looked at; an InitPlan elsewhere still runs in
/// each worker, as before.
fn level_init_plans<'p>(p: &'p Plan, out: &mut Vec<&'p crate::nodes::SubPlan>) {
    use crate::nodes::{Expr, SubLinkType};
    fn inits<'p>(e: &'p Expr, out: &mut Vec<&'p crate::nodes::SubPlan>) {
        if let Expr::SubPlan(sp) = e
            && sp.par_params.is_empty()
            && match sp.sub_link_type {
                SubLinkType::Exists | SubLinkType::Expr | SubLinkType::Array => true,
                SubLinkType::MultiExpr => sp.out_col > 0,
                _ => false,
            }
            && !(out.iter()).any(|o| Arc::ptr_eq(&o.plan, &sp.plan) && o.out_col == sp.out_col)
        {
            out.push(sp);
        }
        e.children().for_each(|c| inits(c, out));
    }
    let mut es: Vec<&Expr> = Vec::new();
    match p {
        Plan::Result { tlist, qual, .. } => es.extend(tlist.iter().chain(qual)),
        Plan::Project { tlist, .. } => es.extend(tlist),
        Plan::SeqScan { qual, .. }
        | Plan::SubqueryScan { qual, .. }
        | Plan::CteScan { qual, .. }
        | Plan::ValuesScan { qual, .. }
        | Plan::FunctionScan { qual, .. } => es.extend(qual),
        Plan::IndexScan { qual, index, .. } => {
            es.extend(qual.iter().chain(index.quals.iter().map(|q| &q.1)))
        }
        Plan::BitmapIndexScan { index, .. } => es.extend(index.quals.iter().map(|q| &q.1)),
        Plan::BitmapHeapScan { qual, recheck, .. } => es.extend(qual.iter().chain(recheck)),
        Plan::NestLoop {
            joinqual,
            qual,
            params,
            ..
        } => es.extend(
            joinqual
                .iter()
                .chain(qual)
                .chain(params.iter().map(|p| &p.1)),
        ),
        Plan::HashJoin {
            hashclauses: c,
            joinqual,
            qual,
            ..
        }
        | Plan::MergeJoin {
            mergeclauses: c,
            joinqual,
            qual,
            ..
        } => es.extend(c.iter().chain(joinqual).chain(qual)),
        Plan::Sort { exprs, .. } => es.extend(exprs),
        Plan::Limit { offset, count, .. } => es.extend(offset.iter().chain(count)),
        Plan::Agg { aggs, .. } => {
            for a in aggs {
                es.extend(a.aggdirectargs.iter().chain(&a.aggfilter));
                es.extend(a.args.iter().map(|t| &t.expr));
            }
        }
        _ => {}
    }
    for e in es {
        inits(e, out);
    }
    if !matches!(p, Plan::SubqueryScan { .. }) {
        for c in crate::explain::plan_children(p) {
            level_init_plans(c, out);
        }
    }
}

/// A parallel-aware node's state that the leader and its workers share
/// (what `ExecParallelInitializeDSM` puts in the DSM segment).
#[derive(Clone)]
pub(crate) enum Shared {
    Blocks(Arc<ParallelBlocks>),
    Btree(Arc<BtParallel>),
    Bitmap(Arc<SharedBitmap>),
    Append(Arc<Mutex<PaState>>),
    Hash(Arc<super::phj::SharedHash>),
}

const BTREE_AM_OID: Oid = 403;

/// The nodes under `p` with shared state, in pre-order: the parallel-aware
/// ones but a Parallel Hash's join (its Hash has it).
fn aware_nodes(p: &Plan) -> Vec<&Plan> {
    let mut all = Vec::new();
    preorder(p, &mut all);
    all.retain(|n| n.parallel_aware() && !matches!(n, Plan::HashJoin { .. }));
    all
}

/// Fresh shared state for parallel-aware node `p`; `None` if workers
/// can't share its work.
fn new_shared(cat: &catalog::CatalogSnapshot, p: &Plan) -> Option<Shared> {
    Some(match p {
        Plan::SeqScan { sample: None, .. } | Plan::TidScan { range: true, .. } => {
            Shared::Blocks(Default::default())
        }
        Plan::IndexScan { index, .. } if cat.rel_am(index.indexid) == BTREE_AM_OID => {
            Shared::Btree(Default::default())
        }
        Plan::BitmapHeapScan { .. } => Shared::Bitmap(Default::default()),
        Plan::Append { aware: Some(_), .. } => Shared::Append(Default::default()),
        Plan::Hash { .. } => Shared::Hash(Default::default()),
        _ => return None,
    })
}

/// The shared state of the nodes under `p` ([`aware_nodes`]), if workers
/// can run it: every one of them can share its work.
fn shared_states(cat: &catalog::CatalogSnapshot, p: &Plan) -> Option<Vec<Shared>> {
    aware_nodes(p)
        .into_iter()
        .map(|n| new_shared(cat, n))
        .collect()
}

/// A Parallel Bitmap Heap Scan's shared state (`ParallelBitmapHeapState`):
/// the bitmap's pages, built by the first participant, with their
/// offsets (0: a lossy page), and the next page to hand out (the shared
/// `TBMIterator`).
#[derive(Default)]
pub(crate) struct SharedBitmap {
    pub pages: std::sync::OnceLock<Result<BitmapPages>>,
    pub next: std::sync::atomic::AtomicUsize,
}

/// A bitmap's heap pages in order, each with its offsets.
pub(crate) type BitmapPages = Vec<(u32, Vec<u16>)>;

/// A Parallel Append's shared state (`ParallelAppendState`): the next
/// subplan to hand out and which are finished.
#[derive(Default)]
pub(crate) struct PaState {
    next_plan: Option<usize>,
    finished: Vec<bool>,
    init: bool,
}

/// `GatherState` / `GatherMergeState`.
pub struct Gather {
    /// The leader's copy of the plan below (`None` once a Gather Merge
    /// took it).
    local: Option<Node>,
    /// What workers run, if they can: the plan below and its
    /// parallel-aware nodes' shared state, in pre-order.
    plan: Option<Arc<Plan>>,
    pscans: Vec<Shared>,
    workers: u32,
    single_copy: bool,
    /// Gather Merge: the sort keys, the computed ones' expressions and the
    /// child's width.
    merge: Option<Vec<(crate::nodes::SortKey, types::Support)>>,
    exprs: Vec<super::ExprState>,
    width: usize,
    /// EXPLAIN ANALYZE: this node's statistics key and the plan below's in
    /// pre-order.
    key: usize,
    keys: Arc<Vec<usize>>,
    bound: Option<i64>,
    run: Option<Run>,
    /// Gather Merge's merge of the leader's and the workers' rows.
    merger: Option<MergeAppend>,
    done: bool,
}

/// Launched workers.
struct Run {
    /// Gather: every worker's queue; Gather Merge: each worker's, which
    /// its [`Stream`] reads.
    rxs: Vec<Rc<Queue>>,
    threads: Vec<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    /// Gather: workers not ended yet, and rows they sent not returned yet.
    live: usize,
    rows: VecDeque<Row>,
    /// The leader runs the plan too (`need_to_scan_locally`), and has
    /// started it.
    need_local: bool,
    local_started: bool,
    sink: Rc<Sink>,
}

/// A worker's queue as the leader reads it: messages taken off it while
/// the leader waited elsewhere come first.
pub(crate) struct Queue {
    rx: Receiver<(usize, Msg)>,
    held: RefCell<VecDeque<(usize, Msg)>>,
}

impl Queue {
    fn new(rx: Receiver<(usize, Msg)>) -> Rc<Queue> {
        Rc::new(Queue {
            rx,
            held: Default::default(),
        })
    }

    fn try_recv(&self) -> std::result::Result<(usize, Msg), TryRecvError> {
        match self.held.borrow_mut().pop_front() {
            Some(m) => Ok(m),
            None => self.rx.try_recv(),
        }
    }

    fn recv_timeout(
        &self,
        d: std::time::Duration,
    ) -> std::result::Result<(usize, Msg), RecvTimeoutError> {
        match self.held.borrow_mut().pop_front() {
            Some(m) => Ok(m),
            None => self.rx.recv_timeout(d),
        }
    }

    /// Take what the workers sent so far, so none waits on a full queue
    /// while the leader waits for it at a Parallel Hash barrier (stock's
    /// leader reads its workers' error queues in `CHECK_FOR_INTERRUPTS`).
    pub(crate) fn pump(&self) {
        let mut held = self.held.borrow_mut();
        while let Ok(m) = self.rx.try_recv() {
            held.push_back(m);
        }
    }
}

/// Where the leader puts what its workers report.
struct Sink {
    /// No `CONTEXT: parallel worker` (debug_parallel_query = regress).
    regress: bool,
    /// EXPLAIN ANALYZE's statistics to add the workers' to, and the
    /// leader's keys of the plan below the Gather.
    late: Option<Rc<RefCell<Vec<instr::Late>>>>,
    keys: Arc<Vec<usize>>,
    /// The session's pending statistics.
    stats: Option<Rc<RefCell<crate::pgstat::Local>>>,
}

impl Sink {
    /// A worker's message: its rows, or none after taking in a notice
    /// (into `notices`) or its end; its error.
    // matches src/backend/access/transam/parallel.c ProcessParallelMessage
    fn take(&self, n: usize, m: Msg, notices: &mut Vec<PgError>) -> Result<Option<Vec<Row>>> {
        let context = |e: PgError| match self.regress {
            true => e,
            false => super::sqlfunc::add_context(e, ErrMsg::new("parallel worker")),
        };
        match m {
            Msg::Rows(r) => return Ok(Some(r)),
            Msg::Notice(e) => notices.push(context(e)),
            Msg::End(r, end) => {
                if let Some(end) = end {
                    if let Some(s) = &self.stats
                        && let Ok(mut s) = s.try_borrow_mut()
                    {
                        s.add_worker(&end.counts);
                    }
                    if let (Some(late), Some((wkeys, map))) = (&self.late, end.instr) {
                        late.borrow_mut().push((n, self.keys.clone(), wkeys, map));
                    }
                }
                r.map_err(context)?;
            }
        }
        Ok(None)
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        // stop the workers (their queues detach), take in their ends,
        // wait for them (ExecParallelFinish, DestroyParallelContext)
        self.stop.store(true, Ordering::Relaxed);
        let mut ignored = Vec::new();
        for q in &self.rxs {
            let held = std::mem::take(&mut *q.held.borrow_mut());
            for (n, m) in held
                .into_iter()
                .chain(std::iter::from_fn(|| q.rx.recv().ok()))
            {
                let _ = self.sink.take(n, m, &mut ignored);
            }
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for Gather {
    fn drop(&mut self) {
        if let Some(r) = &self.run {
            r.stop.store(true, Ordering::Relaxed);
        }
        self.merger = None;
        self.run = None;
    }
}

impl Gather {
    // matches src/backend/executor/nodeGather.c ExecInitGather,
    // nodeGatherMerge.c ExecInitGatherMerge
    pub(super) fn new(cx: &ExecCx, plan: &Plan) -> Result<Gather> {
        let Plan::Gather {
            child,
            workers,
            single_copy,
            merge,
            exprs,
            ..
        } = plan
        else {
            unreachable!()
        };
        let shared = (*workers > 0)
            .then(|| shared_states(cx.io.cat, child))
            .flatten();
        let ok = shared.is_some();
        let pscans = shared.unwrap_or_default();
        let mut m = cx.pscans.borrow_mut();
        for (p, s) in aware_nodes(child).into_iter().zip(&pscans) {
            m.insert(instr::key(p), s.clone());
        }
        drop(m);
        let (key, keys) = match &cx.instr {
            Some(i) => {
                let mut all = Vec::new();
                preorder(child, &mut all);
                (i.resolve(plan), all.iter().map(|p| i.resolve(p)).collect())
            }
            None => (0, Vec::new()),
        };
        Ok(Gather {
            local: Some(init(cx, child)?),
            plan: ok.then(|| Arc::new((**child).clone())),
            pscans,
            workers: *workers,
            single_copy: *single_copy,
            merge: (!merge.is_empty())
                .then(|| sort_fns(cx.io.cat, merge))
                .transpose()?,
            exprs: (exprs.iter())
                .map(|e| super::expr::compile(cx.io.cat, e, &super::layout_of(&child.layout())))
                .collect::<Result<_>>()?,
            width: child.layout().len(),
            key,
            keys: Arc::new(keys),
            bound: None,
            run: None,
            merger: None,
            done: false,
        })
    }

    /// The leader's copy of the plan below (`WHERE CURRENT OF`).
    pub(super) fn local(&self) -> Option<&Node> {
        match &self.merger {
            Some(m) => m.children.iter().find(|c| !matches!(c, Node::Stream(_))),
            None => self.local.as_ref(),
        }
    }

    /// `ExecSetTupleBound`: workers get it too (`tuples_needed`).
    pub(super) fn set_bound(&mut self, n: Option<i64>) {
        self.bound = n;
        if let Some(l) = &mut self.local {
            l.set_bound(n);
        }
    }

    pub(super) fn next(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
        if self.done {
            return Ok(None);
        }
        if self.run.is_none() {
            self.start(cx)?;
        }
        let r = match &mut self.merger {
            Some(m) => m.next(cx)?,
            None => self.gather_next(cx)?,
        };
        if r.is_none() {
            self.done = true;
            // the workers have ended: wait for their threads
            self.merger = None;
            self.run = None;
        }
        Ok(r)
    }

    /// Launch the workers (`ExecInitParallelPlan`, `LaunchParallelWorkers`).
    // matches src/backend/executor/nodeGather.c ExecGather,
    // nodeGatherMerge.c ExecGatherMerge
    fn start(&mut self, cx: &ExecCx) -> Result<()> {
        let setup = match &self.plan {
            Some(p) => setup(cx, p, &self.pscans, self.bound)?,
            None => None,
        };
        let (guc_ok, regress, participate) = match &cx.io.env {
            Some(env) => {
                let g = env.guc.guc();
                (
                    (g.int("max_parallel_workers").max(0) as u32)
                        .min(g.int("max_worker_processes").max(0) as u32),
                    g.get("debug_parallel_query").as_deref() == Some("regress"),
                    g.bool("parallel_leader_participation"),
                )
            }
            None => (0, false, true),
        };
        let launched = match &setup {
            Some(s) => reserve(&s.cluster.parallel_workers, self.workers, guc_ok),
            None => 0,
        };
        let sink = Rc::new(Sink {
            regress,
            late: cx.instr.as_ref().map(|i| i.late.clone()),
            keys: self.keys.clone(),
            stats: cx.io.env.as_ref().map(|e| e.session.stats.clone()),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        let mut streams = Vec::new();
        let mut rxs = Vec::new();
        let (shared_tx, shared_rx) = sync_channel(QUEUE_BATCHES * launched.max(1) as usize);
        for n in 0..launched as usize {
            let s = setup.clone().unwrap();
            let tx = match self.merge {
                Some(_) => {
                    let (tx, rx) = sync_channel(QUEUE_BATCHES);
                    let rx = Queue::new(rx);
                    rxs.push(rx.clone());
                    streams.push(Node::Stream(Box::new(Stream {
                        rx: Some(rx),
                        rows: VecDeque::new(),
                        sink: sink.clone(),
                    })));
                    tx
                }
                None => shared_tx.clone(),
            };
            let stop = stop.clone();
            let cluster = s.cluster.clone();
            let spawned = errors::stack::spawn_server_thread(
                "parallel worker",
                || {},
                move || {
                    worker_main(s, n, tx, &stop);
                    cluster.parallel_workers.fetch_sub(1, Ordering::Relaxed);
                },
            );
            match spawned {
                Ok(t) => threads.push(t),
                Err(_) => {
                    // (its slot was reserved; the closure that frees it is gone)
                    if let Some(s) = &setup {
                        s.cluster.parallel_workers.fetch_sub(1, Ordering::Relaxed);
                    }
                    streams.pop();
                    rxs.pop();
                    break;
                }
            }
        }
        drop(shared_tx);
        let launched = threads.len() as u32;
        if let Some(i) = &cx.instr {
            i.with(self.key, |i| i.launched = launched);
        }
        if self.plan.is_some() || self.workers > 0 {
            cx.stat(|s, _| s.count_parallel_workers(self.workers, launched));
            if let Some(e) = cx.io.env {
                let (a, b) = e.session.parallel_workers.get();
                (e.session.parallel_workers).set((a + self.workers as i64, b + launched as i64));
            }
        }
        let need_local = launched == 0 || (!self.single_copy && participate);
        if self.merge.is_some() {
            // gm_slots[0] is the leader's
            let mut children = Vec::new();
            let local = self.local.take();
            if need_local {
                children.extend(local);
            }
            children.extend(streams);
            self.merger = Some(MergeAppend::new(
                children,
                self.merge.clone().unwrap(),
                std::mem::take(&mut self.exprs),
                self.width,
            ));
        }
        if self.merge.is_none() {
            rxs.push(Queue::new(shared_rx));
        }
        (cx.queues.borrow_mut()).extend(rxs.iter().map(Rc::downgrade));
        self.run = Some(Run {
            rxs,
            threads,
            stop,
            live: launched as usize,
            rows: VecDeque::new(),
            need_local,
            local_started: false,
            sink,
        });
        Ok(())
    }

    /// `gather_getnext`: a worker's row if one is ready, else one of the
    /// leader's, else wait for the workers.
    // matches src/backend/executor/nodeGather.c gather_getnext, gather_readnext
    fn gather_next(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
        let run = self.run.as_mut().unwrap();
        loop {
            if let Some(r) = run.rows.pop_front() {
                return Ok(Some(r));
            }
            // (the leader's plan first: stock's workers take longer to
            // start than its first local row, so the leader always runs it)
            if run.live > 0 && (run.local_started || !run.need_local) {
                let m = match run.rxs[0].try_recv() {
                    Ok(m) => Some(m),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return Err(lost()),
                };
                if let Some((n, m)) = m {
                    run.take(cx, n, m)?;
                    continue;
                }
            }
            if run.need_local {
                run.local_started = true;
                match self.local.as_mut().unwrap().next(cx)? {
                    Some(r) => return Ok(Some(r)),
                    None => run.need_local = false,
                }
                continue;
            }
            if run.live == 0 {
                return Ok(None);
            }
            match run.rxs[0].recv_timeout(WAIT) {
                Ok((n, m)) => run.take(cx, n, m)?,
                Err(RecvTimeoutError::Timeout) => cx.check_cancel()?,
                Err(RecvTimeoutError::Disconnected) => return Err(lost()),
            }
        }
    }
}

impl Run {
    /// Take in a worker's message (Gather).
    fn take(&mut self, cx: &ExecCx, n: usize, m: Msg) -> Result<()> {
        let end = matches!(m, Msg::End(..));
        let r = self.sink.take(n, m, &mut cx.notices.borrow_mut());
        self.live -= usize::from(end);
        self.rows.extend(r?.into_iter().flatten());
        Ok(())
    }
}

/// How long the leader waits for a worker before it checks for a cancel.
pub(super) const WAIT: std::time::Duration = std::time::Duration::from_millis(20);

/// One worker's rows, read in order (a Gather Merge's input).
pub struct Stream {
    rx: Option<Rc<Queue>>,
    rows: VecDeque<Row>,
    sink: Rc<Sink>,
}

impl Stream {
    // matches src/backend/executor/nodeGatherMerge.c gather_merge_readnext
    pub(super) fn next(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
        loop {
            if let Some(r) = self.rows.pop_front() {
                return Ok(Some(r));
            }
            let Some(rx) = &self.rx else { return Ok(None) };
            match rx.recv_timeout(WAIT) {
                Ok((n, m)) => {
                    if matches!(m, Msg::End(..)) {
                        self.rx = None;
                    }
                    let r = self.sink.take(n, m, &mut cx.notices.borrow_mut())?;
                    self.rows.extend(r.into_iter().flatten());
                }
                Err(RecvTimeoutError::Timeout) => cx.check_cancel()?,
                Err(RecvTimeoutError::Disconnected) => return Err(lost()),
            }
        }
    }
}

/// "lost connection to parallel worker": it ended without a word.
fn lost() -> PgError {
    error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "lost connection to parallel worker"
    )
}

/// Reserve up to `want` of the `max` parallel workers' slots: how many
/// it got (`RegisterDynamicBackgroundWorker`'s `max_parallel_workers`
/// check).
fn reserve(count: &AtomicU32, want: u32, max: u32) -> u32 {
    let mut cur = count.load(Ordering::Relaxed);
    loop {
        let n = want.min(max.saturating_sub(cur));
        if n == 0 {
            return 0;
        }
        match count.compare_exchange(cur, cur + n, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return n,
            Err(c) => cur = c,
        }
    }
}

/// What workers of a Gather over `plan` start with; `None` if they
/// can't run here (no session, a parallel worker itself, serializable,
/// catalogs the session doesn't hold).
fn setup(
    cx: &ExecCx,
    plan: &Arc<Plan>,
    pscans: &[Shared],
    bound: Option<i64>,
) -> Result<Option<Setup>> {
    let Some(env) = cx.io.env.as_ref() else {
        return Ok(None);
    };
    let session = env.session;
    if session.parallel_worker
        || storage::predicate::sxact(cx.xact).is_some()
        || cx.epq.scans.borrow().is_some()
    {
        return Ok(None);
    }
    let cluster = cx.xact.cluster().clone();
    let Some(held) = session.catalog.borrow().clone() else {
        return Ok(None);
    };
    let catalog = if std::ptr::eq(&*held, cx.io.cat) {
        held
    } else {
        match (held.nodetached_for(&cluster, cx.snapshot))
            .filter(|c| std::ptr::eq(&***c, cx.io.cat))
        {
            Some(c) => c.clone(),
            None => return Ok(None),
        }
    };
    // ExecSetParamPlanMulti(sendParams): computed here once (and kept in
    // `cx.initplans` for the leader's own copy of the plan)
    let mut sps = Vec::new();
    level_init_plans(plan, &mut sps);
    let mut inits = Vec::new();
    for sp in sps {
        let e = crate::nodes::Expr::SubPlan(Box::new(sp.clone()));
        let v = super::expr::compile(cx.io.cat, &e, &super::layout_of(&[]))?.eval(&[], cx, None)?;
        let key = (Arc::as_ptr(&sp.plan) as usize, sp.out_col);
        inits.push((key, (0, v, sp.plan.clone())));
    }
    let planned = crate::plan::Planned {
        plan: (**plan).clone(),
        nparams: cx.params.borrow().len(),
        ctes: cx.cte_plans.to_vec(),
        nworktables: cx.worktables.borrow().len(),
        cte_info: Vec::new(),
        cte_params: cx.cte_params.to_vec(),
        levels: Vec::new(),
        expr_stats_denied: Vec::new(),
    };
    Ok(Some(Setup {
        xact: cx.xact.parallel_state(),
        snapshot: cx.snapshot.clone(),
        xact_snapshot: cx.xact_snapshot,
        read_only: cx.read_only,
        catalog,
        sp: cx.io.sp.clone(),
        cfg: cx.io.cfg,
        dt: cx.io.dt.clone(),
        guc: env.guc.guc().clone(),
        role: env.role,
        superuser: env.superuser,
        proc_number: session.proc_number,
        leader_pid: session.backend_pid,
        db: session.stats.borrow().db,
        stats_hub: session.stats_hub.clone(),
        sec_restricted: session.sec_restricted.get(),
        temp: session.temp.get(),
        planned: Arc::new(planned),
        params: cx.params.borrow().clone(),
        ext_params: cx.ext_params.clone(),
        inits,
        pscans: pscans.to_vec(),
        timing: cx.instr.as_ref().map(|i| i.timing),
        bound,
        cluster,
    }))
}

/// A worker thread (`ParallelWorkerMain`, `ParallelQueryMain`): run the
/// plan, send its rows, then its end.
fn worker_main(mut s: Setup, n: usize, tx: SyncSender<(usize, Msg)>, stop: &Arc<AtomicBool>) {
    let send = |m: Msg| tx.send((n, m)).is_ok();
    // its own buffer accounting, added to the leader's once its plan is gone
    let leader = s.cluster.io.clone();
    s.cluster = Arc::new(s.cluster.worker());
    let io = s.cluster.io.clone();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_worker(s, stop, &send)));
    leader.absorb(&io);
    let (r, end) = r.unwrap_or_else(|_| (Err(lost()), None));
    send(Msg::End(r, end));
}

/// The size of `r` in a tuple queue, about (`MinimalTuple` plus length word).
fn row_bytes(r: &Row) -> usize {
    24 + (r.iter().flatten())
        .map(|d| match d {
            types::Datum::ByVal(_) => 8,
            b => b.as_bytes().len(),
        })
        .sum::<usize>()
}

// matches src/backend/executor/execParallel.c ParallelQueryMain
fn run_worker(
    s: Setup,
    stop: &Arc<AtomicBool>,
    send: &dyn Fn(Msg) -> bool,
) -> (Result<()>, Option<Box<WorkerEnd>>) {
    let Setup {
        cluster,
        xact,
        snapshot,
        xact_snapshot,
        read_only,
        catalog,
        sp,
        cfg,
        dt,
        mut guc,
        role,
        superuser,
        proc_number,
        leader_pid,
        db,
        stats_hub,
        sec_restricted,
        temp,
        planned,
        params,
        ext_params,
        inits,
        pscans,
        timing,
        bound,
    } = s;
    let xact = Transaction::parallel_worker(&cluster, &xact);
    // BecomeLockGroupMember: the lock table groups owners by pid, so
    // under the leader's the worker's locks don't conflict with the
    // leader's, and its waits are the leader's to the deadlock detector
    // and pg_blocking_pids.
    // ponytail: pg_locks shows the worker's locks under the leader's pid.
    // matches src/backend/storage/lmgr/proc.c BecomeLockGroupMember
    xact.set_pid(leader_pid);
    // its lock waits: the leader's settings, ended by the leader's stop
    let st = stop.clone();
    xact.set_lock_wait(storage::lmgr::LockWait {
        cancel: Some(Rc::new(move || st.load(Ordering::Relaxed))),
        lock_timeout: guc.int("lock_timeout").max(0) as u32,
        deadlock_timeout: guc.int("deadlock_timeout").max(0) as u32,
        ..Default::default()
    });
    // (its own process number: the leader's would share its temp files)
    let pid = -1 - cluster.worker_ids.fetch_add(1, Ordering::Relaxed);
    let mut session = crate::Session::new(pid);
    session.parallel_worker = true;
    session.proc_number = proc_number;
    session.stats_hub = stats_hub;
    session.sec_restricted.set(sec_restricted);
    session.temp.set(temp);
    session.stats.borrow_mut().db = db;
    *session.catalog.borrow_mut() = Some(catalog.clone());
    let gcell = RefCell::new(&mut guc);
    let io = IoCx {
        cat: &catalog,
        sp: &sp,
        cfg,
        dt: &dt,
        env: Some(Env {
            guc: &gcell,
            session: &session,
            role,
            superuser,
            xact: &xact,
            read_only,
            cancel: stop,
            snapshot: Some(&snapshot),
        }),
    };
    let mut cx = ExecCx::new(&cluster, &xact, &snapshot, io, stop, &planned);
    cx.xact_snapshot = xact_snapshot;
    cx.read_only = read_only;
    *cx.params.get_mut() = params;
    cx.ext_params = ext_params;
    for (key, (g, v, plan)) in inits {
        // a copy of its own: the workers' per-row clones of one value
        // would contend on its reference count
        let v = v.map(|d| match d {
            types::Datum::ByRef(b) => types::Datum::from_bytes(&b[..]),
            d => d,
        });
        cx.initplans.get_mut().insert(key, (g, v, plan));
    }
    cx.instr = timing.map(Instrumentation::new);
    for (p, b) in aware_nodes(&planned.plan).into_iter().zip(pscans) {
        cx.pscans.get_mut().insert(instr::key(p), b);
    }
    // notices go out at once (the error queue), rows in batches
    let notices = |cx: &ExecCx| {
        super::typeio::drain_dt_warnings(&cx.io);
        let mut v: Vec<PgError> = cx.notices.borrow_mut().drain(..).collect();
        v.append(&mut session.notices.borrow_mut());
        v.into_iter().all(|e| send(Msg::Notice(e)))
    };
    let r = (|| {
        let mut node = init(&cx, &planned.plan)?;
        if bound.is_some() {
            node.set_bound(bound);
        }
        let (mut batch, mut bytes) = (Vec::new(), 0);
        while let Some(r) = node.next(&cx)? {
            bytes += row_bytes(&r);
            batch.push(r);
            if !notices(&cx) {
                return Ok(());
            }
            if bytes >= BATCH_BYTES {
                bytes = 0;
                if !send(Msg::Rows(std::mem::take(&mut batch))) {
                    // the leader needs no more
                    return Ok(());
                }
            }
        }
        if !batch.is_empty() {
            send(Msg::Rows(batch));
        }
        Ok(())
    })();
    notices(&cx);
    let instr = cx.instr.as_ref().map(|i| {
        let mut all = Vec::new();
        preorder(&planned.plan, &mut all);
        (all.iter().map(|p| i.resolve(p)).collect(), i.take_all())
    });
    let mut counts = session.stats.borrow().worker_counts();
    if let Some(t) = session.temp_files.borrow().as_ref() {
        let (r, w) = t.temp_blocks();
        counts.temp = (r as i64, w as i64);
    }
    (r, Some(Box::new(WorkerEnd { instr, counts })))
}

/// A Parallel Append (`AppendState` with `as_pstate`): each participant
/// runs the subplans it picks, a non-partial one alone, a partial one
/// with whoever else picks it.
pub struct PAppend {
    children: Vec<Node>,
    shared: Arc<Mutex<PaState>>,
    /// `as_first_partial_plan`: the children before it are non-partial.
    first_partial: usize,
    worker: bool,
    which: Option<usize>,
    done: bool,
}

impl PAppend {
    pub(super) fn new(
        cx: &ExecCx,
        children: Vec<Node>,
        shared: Arc<Mutex<PaState>>,
        first_partial: usize,
    ) -> PAppend {
        PAppend {
            children,
            shared,
            first_partial,
            worker: cx
                .io
                .env
                .as_ref()
                .is_some_and(|e| e.session.parallel_worker),
            which: None,
            done: false,
        }
    }

    // matches src/backend/executor/nodeAppend.c ExecAppend
    pub(super) fn next(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
        while !self.done {
            if let Some(w) = self.which
                && let Some(r) = self.children[w].next(cx)?
            {
                return Ok(Some(r));
            }
            let n = self.children.len();
            let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if !st.init {
                st.init = true;
                st.next_plan = (n > 0).then_some(0);
                st.finished = vec![false; n];
            }
            self.which = match self.worker {
                true => choose_for_worker(&mut st, self.which, self.first_partial),
                false => choose_for_leader(&mut st, self.which, self.first_partial),
            };
            self.done = self.which.is_none();
        }
        Ok(None)
    }
}

/// `choose_next_subplan_for_leader`: from the last subplan back, so the
/// leader takes the non-partial ones workers would reach last.
// matches src/backend/executor/nodeAppend.c choose_next_subplan_for_leader
fn choose_for_leader(
    st: &mut PaState,
    which: Option<usize>,
    first_partial: usize,
) -> Option<usize> {
    let mut w = match which {
        Some(w) => {
            st.finished[w] = true;
            w
        }
        None => st.finished.len().checked_sub(1)?,
    };
    while st.finished[w] {
        if w == 0 {
            st.next_plan = None;
            return None;
        }
        w -= 1;
    }
    if w < first_partial {
        st.finished[w] = true;
    }
    Some(w)
}

/// `choose_next_subplan_for_worker`: round the subplans from the first,
/// a non-partial one to one participant, then back to the partial ones.
// matches src/backend/executor/nodeAppend.c choose_next_subplan_for_worker
fn choose_for_worker(
    st: &mut PaState,
    which: Option<usize>,
    first_partial: usize,
) -> Option<usize> {
    let n = st.finished.len();
    if let Some(w) = which {
        st.finished[w] = true;
    }
    // bms_next_member over the subplans (all valid: pruned ones are gone)
    let next_member = |x: usize| (x + 1 < n).then_some(x + 1);
    let first_partial_member = (first_partial < n).then_some(first_partial);
    let start = st.next_plan?;
    let mut next = start;
    while st.finished[next] {
        next = match next_member(next) {
            Some(p) => p,
            None if start > first_partial => first_partial_member.unwrap_or(start),
            None => start,
        };
        if next == start {
            st.next_plan = None;
            return None;
        }
    }
    st.next_plan = next_member(next).or(first_partial_member);
    if next < first_partial {
        st.finished[next] = true;
    }
    Some(next)
}
