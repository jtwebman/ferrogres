//! The executor: volcano-style pull iterators, one per plan node
//! (src/backend/executor/node*.c). Each `next()` returns one row.

pub mod aclfuncs;
pub mod adminfuncs;
pub mod agg;
pub mod amutils;
pub mod arrayfuncs;
pub mod backupfuncs;
pub mod clock;
pub mod dbsizefuncs;
pub mod expr;
pub mod fdwfuncs;
pub mod funcs;
pub mod genfile;
pub(crate) mod hashjoin;
mod incsort;
mod indexscan;
pub mod instr;
pub mod jsonfuncs;
pub mod lofuncs;
pub mod logicalfuncs;
pub mod logicalrep;
pub mod logtape;
mod memoize;
mod mergejoin;
pub mod modify;
pub mod originfuncs;
mod parallel;
mod phj;
pub mod pubfuncs;
pub mod rangefuncs;
pub mod record;
pub(crate) mod regproc;
pub mod sample;
pub mod seqfuncs;
pub mod slotfuncs;
pub(crate) mod sort;
pub(crate) mod spill;
pub mod sqlfunc;
pub mod sqljson;
pub mod statfuncs;
mod sysfk;
pub mod sysfuncs;
pub mod sysviewfuncs;
mod tablefunc;
pub(crate) mod tidscan;
pub mod tsfuncs;
mod tuplehash;
pub(crate) mod tuplestore;
pub mod typeio;
pub mod upgradefuncs;
pub mod walfuncs;
pub mod window;
pub mod xidfuncs;
pub mod xmlfuncs;
#[cfg(feature = "xml")]
mod xmlmapfuncs;
mod xpathfuncs;

use crate::nodes::{Plan, SetOpKind, SortKey};
use errors::{PgError, Result, error, sqlstate};
use expr::{ExprState, Layout, Row, compile, layout_of, qual, qual_n};
use parser::ast::JoinType;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering as AtOrd};
use storage::{Attr, Cluster, HeapScan, Oid, Snapshot, Transaction};
use typeio::IoCx;
use types::{Datum, Support};

/// What a running plan reads.
pub struct ExecCx<'a> {
    pub cluster: &'a Cluster,
    pub xact: &'a Transaction,
    /// What scans see (`es_snapshot`).
    pub snapshot: &'a Snapshot,
    /// REPEATABLE READ or SERIALIZABLE (`IsolationUsesXactSnapshot`).
    pub xact_snapshot: bool,
    /// `transaction_read_only`.
    pub read_only: bool,
    pub io: IoCx<'a>,
    pub cancel: &'a AtomicBool,
    /// WARNINGs raised while running (page checksum failures).
    pub notices: RefCell<Vec<PgError>>,
    /// `PARAM_EXEC` values (`es_param_exec_vals`).
    pub params: RefCell<Vec<Option<Datum>>>,
    /// `PARAM_EXTERN` values (`es_param_list_info`): a SQL function's
    /// arguments, `$1` first.
    pub ext_params: Vec<Option<Datum>>,
    /// The statement's plan (where the data-modifying WITH items start).
    pub(crate) root: *const Plan,
    /// The materialized WITH queries' plans and their rows so far.
    pub cte_plans: &'a [Plan],
    /// [`crate::plan::Planned::cte_params`].
    pub cte_params: &'a [Vec<usize>],
    pub ctes: Vec<RefCell<CteState>>,
    /// The working tables of recursive unions.
    pub worktables: RefCell<Vec<WorkTable>>,
    /// EXPLAIN ANALYZE's per-node statistics.
    pub instr: Option<instr::Instrumentation>,
    /// Where the data-modifying WITH items of the ModifyTable running
    /// queue their AFTER events: the same query's (its transition tables
    /// are shared, and the events fire with the statement's).
    pub(crate) cte_after: RefCell<Option<crate::trigger::AfterQueue>>,
    /// The data-modifying WITH queries under way.
    pub(crate) cte_runs: RefCell<Vec<(usize, modify::CteRun<'a>)>>,
    /// A SELECT's queue for its data-modifying WITH queries' AFTER events,
    /// fired when it finishes; `None` once it has.
    pub(crate) select_after: RefCell<Option<crate::trigger::AfterQueue>>,
    /// The running ModifyTable's target columns (`modifiedCols` of
    /// `ExecBuildSlotValueDescription`).
    pub(crate) modified_cols: RefCell<Vec<i16>>,
    /// The row a direct modify scan under an Append returned last, as the
    /// wrapper sent it: what the ModifyTable's RETURNING reads
    /// (IterateDirectModify's `ecxt_scantuple`).
    pub(crate) direct_row: RefCell<Option<Row>>,
    /// The relations the plan's nodes opened (`ExecOpenScanRelation`,
    /// `ExecOpenIndices`), in the session's `rels_open` until this drops.
    pub(crate) held: RefCell<Vec<Oid>>,
    /// Bumped whenever a `PARAM_EXEC` value is set.
    pub(crate) param_gen: std::cell::Cell<u64>,
    /// Bumped whenever an uncorrelated SubPlan keeps its answer: a
    /// correlated SubPlan whose run did that builds its plan again for the
    /// next run (the kept answer may depend on its parameters), instead of
    /// rescanning it.
    pub(crate) subplans_cached: std::cell::Cell<u64>,
    /// Correlated SubPlans' plan states between runs, by plan (stock's
    /// `es_subplanstates`: one per SubPlan, whichever expression runs it).
    /// The plan is kept too, so its address names no other plan meanwhile.
    pub(crate) subplan_nodes: RefCell<HashMap<usize, (std::sync::Arc<Plan>, Node)>>,
    /// Rows of FunctionScan calls whose arguments never change, by call.
    /// Compiled calls of user support functions ([`types::SupportCx`]).
    pub(crate) procs: RefCell<HashMap<Oid, Rc<expr::ExprState>>>,
    pub(crate) fn_cache:
        RefCell<std::collections::HashMap<usize, Rc<RefCell<tuplestore::Tuplestore>>>>,
    /// Initplan values (uncorrelated SubPlans: by plan and MULTIEXPR
    /// column) with the [`Self::param_gen`] they were computed at: stock
    /// computes an initplan once, until a parameter changes
    /// (`ExecSetParamPlan`, `chgParam`), however many expressions read it.
    pub(crate) initplans: RefCell<HashMap<(usize, usize), InitPlanValue>>,
    /// No relation the statement scans is written or row-locked by it
    /// (`ScanRelIsReadOnly`, statement-wide: no UPDATE/DELETE/MERGE, no
    /// FOR UPDATE/SHARE).
    pub(crate) scan_read_only: bool,
    /// EvalPlanQual's re-run of a plan (`es_epq_active`).
    pub(crate) epq: Epq,
    /// `es_crosscheck_snapshot`: an UPDATE or DELETE of a row this
    /// snapshot doesn't see fails as a concurrent update (RI actions under
    /// REPEATABLE READ, ri_triggers.c ri_PerformCheck).
    pub(crate) crosscheck: Option<Snapshot>,
    /// The shared state of the parallel-aware nodes of the Gathers
    /// running, by the address of their [`Plan`] node.
    pub(crate) pscans: RefCell<HashMap<usize, parallel::Shared>>,
    /// The queues of the workers of the Gathers running (gone ones fail
    /// to upgrade).
    pub(crate) queues: RefCell<Vec<std::rc::Weak<parallel::Queue>>>,
}

/// `EPQState`, as far as scans see it: while `scans` is set, a scan of a
/// range table entry in it returns just that row version, if any
/// (execScan.h `ExecScanFetch`); `latest` is the row version an UPDATE or
/// DELETE goes on with after the recheck, readable whatever the snapshot
/// says (`table_tuple_fetch_row_version` with `SnapshotAny`).
#[derive(Default)]
pub(crate) struct Epq {
    pub scans: RefCell<Option<EpqScans>>,
    pub latest: std::cell::Cell<Option<(Oid, storage::Tid)>>,
}

/// A computed initplan: its parameter generation, value, and plan (kept
/// alive so that its address stays its key).
pub(crate) type InitPlanValue = (u64, Option<Datum>, std::sync::Arc<Plan>);

/// Whether plan `p` writes or row-locks a relation it scans (an UPDATE,
/// DELETE, MERGE or FOR UPDATE/SHARE somewhere in it).
fn plan_writes(p: &Plan) -> bool {
    matches!(p, Plan::ModifyTable { operation, .. } if *operation != crate::nodes::CmdType::Insert)
        || matches!(p, Plan::LockRows { .. })
        || crate::explain::plan_children(p)
            .into_iter()
            .any(plan_writes)
}

impl Drop for ExecCx<'_> {
    fn drop(&mut self) {
        if let Some(env) = &self.io.env {
            let mut v = env.session.rels_open.borrow_mut();
            for r in self.held.get_mut().iter() {
                if let Some(i) = v.iter().rposition(|x| x == r) {
                    v.remove(i);
                }
            }
        }
    }
}

/// A recursive union's working table, shared with its scans.
pub type WorkTable = Rc<RefCell<tuplestore::Tuplestore>>;

/// A materialized WITH query: computed as its scans need rows, once.
#[derive(Default)]
pub struct CteState {
    node: Option<Node>,
    /// The rows so far (`cte_table`), once there is one.
    rows: Option<tuplestore::Tuplestore>,
    done: bool,
}

impl CteState {
    /// EXPLAIN ANALYZE: the store's statistics as they are now, for WITH
    /// query `id`.
    fn note_storage(&mut self, cx: &ExecCx, id: usize) {
        if let (Some(i), Some(t)) = (&cx.instr, &mut self.rows) {
            i.ctes.borrow_mut().insert(id, t.stats());
        }
    }
}

impl<'a> ExecCx<'a> {
    /// The state for a statement planned as `p`.
    pub fn new(
        cluster: &'a Cluster,
        xact: &'a Transaction,
        snapshot: &'a Snapshot,
        io: IoCx<'a>,
        cancel: &'a AtomicBool,
        p: &'a crate::plan::Planned,
    ) -> ExecCx<'a> {
        ExecCx {
            cluster,
            xact,
            snapshot,
            xact_snapshot: false,
            read_only: false,
            crosscheck: None,
            io,
            cancel,
            notices: Default::default(),
            params: RefCell::new(vec![None; p.nparams]),
            ext_params: Vec::new(),
            root: &p.plan,
            cte_plans: &p.ctes,
            cte_params: &p.cte_params,
            ctes: p.ctes.iter().map(|_| Default::default()).collect(),
            worktables: RefCell::new((0..p.nworktables).map(|_| Rc::default()).collect()),
            instr: None,
            cte_after: RefCell::new(None),
            cte_runs: Default::default(),
            select_after: Default::default(),
            modified_cols: RefCell::new(Vec::new()),
            direct_row: Default::default(),
            held: Default::default(),
            param_gen: Default::default(),
            subplans_cached: Default::default(),
            subplan_nodes: Default::default(),
            procs: Default::default(),
            fn_cache: Default::default(),
            initplans: Default::default(),
            scan_read_only: !plan_writes(&p.plan) && !p.ctes.iter().any(plan_writes),
            epq: Default::default(),
            pscans: Default::default(),
            queues: Default::default(),
        }
    }

    /// How a scan of `relid` prunes its pages (`heap_page_prune_opt`'s
    /// arguments).
    pub(crate) fn prune_opt(&self, relid: Oid) -> storage::vacuumlazy::PruneOpt {
        let ff: usize = (self.io.cat.rel(relid))
            .and_then(|r| {
                (r.reloptions.iter().flatten())
                    .find_map(|o| o.strip_prefix("fillfactor=")?.parse().ok())
            })
            .unwrap_or(100);
        storage::vacuumlazy::PruneOpt {
            target_free: storage::BLCKSZ * (100 - ff) / 100,
            read_only: self.scan_read_only,
            xid: self.xact.xid_if_any().unwrap_or(0),
            top_xid: self.xact.top_xid_if_any().unwrap_or(0),
        }
    }

    /// The buffer manager's `RELATION_IS_OTHER_TEMP` check (`ReadBuffer_common`,
    /// `RelationAddBlocks`): no data access to another session's temp relation.
    pub(crate) fn check_other_temp(&self, relid: Oid) -> Result<()> {
        let (Some(env), Some(r)) = (&self.io.env, self.io.cat.rel(relid)) else {
            return Ok(());
        };
        if r.relpersistence == b't'
            && self
                .io
                .cat
                .temp_backend(r.relnamespace)
                .is_some_and(|b| b != env.session.proc_number)
        {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot access temporary tables of other sessions"
            ));
        }
        Ok(())
    }

    /// `relation_open` of `relid` for as long as this runs.
    pub(crate) fn hold(&self, relid: Oid) {
        if let Some(env) = &self.io.env
            && !self.held.borrow().contains(&relid)
        {
            env.session.rels_open.borrow_mut().push(relid);
            self.held.borrow_mut().push(relid);
        }
    }

    /// EXPLAIN ANALYZE starts: every WITH query's store exists, as
    /// ExecInitCteScan makes it, so a scan never run shows one too.
    pub fn instrument_ctes(&self) -> Result<()> {
        for (id, c) in self.ctes.iter().enumerate() {
            let mut st = c.borrow_mut();
            if st.rows.is_none() {
                st.rows = Some(tuplestore::Tuplestore::new(self)?);
            }
            st.note_storage(self, id);
        }
        Ok(())
    }

    /// Forget the rows of WITH queries `ids` (they read parameters that
    /// changed).
    pub fn reset_ctes(&self, ids: std::ops::Range<usize>) {
        for i in ids {
            // (ExecReScanCteScan: tuplestore_clear, which keeps its stats)
            let mut st = self.ctes[i].borrow_mut();
            st.node = None;
            st.done = false;
            if let Some(t) = &mut st.rows {
                t.clear();
            }
        }
    }

    /// The next RETURNING row of data-modifying WITH query `id`, which
    /// starts at its first row (`ExecModifyTable` returns a row at a time);
    /// `None` when it is done. Its AFTER events go to the statement's queue
    /// as they come.
    fn modify_cte_next(&self, id: usize) -> Result<Option<Row>> {
        let plans: &'a [Plan] = self.cte_plans;
        let i = self.cte_runs.borrow().iter().position(|r| r.0 == id);
        // (out of the list while it runs: it may read another one)
        let mut run = match i {
            Some(i) => self.cte_runs.borrow_mut().swap_remove(i).1,
            None => {
                let q = self.cte_after.borrow().as_ref().map(|m| m.share());
                modify::CteRun::start(self, &plans[id], q.unwrap_or_default())?
            }
        };
        let r = run.next(self)?;
        match self.cte_after.borrow().as_ref() {
            Some(main) => main.push_events(run.after.take_events()),
            // (no statement queue: it fires its own when it is done)
            None if r.is_none() => run.after.clone().fire(self)?,
            None => {}
        }
        if r.is_some() {
            self.cte_runs.borrow_mut().push((id, run));
        }
        Ok(r)
    }

    /// `ExecPostprocessPlan`: run the data-modifying WITH queries to
    /// completion, the last first (`es_auxmodifytables` is built with
    /// lcons); rows nothing read are dropped, not kept for readers.
    pub(crate) fn finish_modify_ctes(&self) -> Result<()> {
        for (id, p) in self.cte_plans.iter().enumerate().rev() {
            if let Plan::ModifyTable { .. } = p
                && !self.ctes[id].borrow().done
            {
                while self.modify_cte_next(id)?.is_some() {}
                self.ctes[id].borrow_mut().done = true;
            }
        }
        Ok(())
    }

    /// `ExecutorFinish` of a SELECT with data-modifying WITH items: run
    /// them to completion, then fire their AFTER triggers
    /// (`AfterTriggerEndQuery`). Once; a no-op for other statements.
    pub fn finish(&self) -> Result<()> {
        let Some(q) = self.select_after.borrow().clone() else {
            return Ok(());
        };
        self.finish_modify_ctes()?;
        self.select_after.replace(None);
        self.cte_after.replace(None);
        q.fire(self)
    }

    /// The statement starts: a SELECT with data-modifying WITH items
    /// queues their AFTER events for when it finishes.
    fn start(&self, plan: &Plan) -> Result<()> {
        if std::ptr::eq(plan, self.root)
            && self.cte_after.borrow().is_none()
            && (self.cte_plans.iter()).any(|p| matches!(p, Plan::ModifyTable { .. }))
        {
            let q = crate::trigger::AfterQueue::default();
            self.cte_after.replace(Some(q.clone()));
            self.select_after.replace(Some(q));
        }
        Ok(())
    }

    /// Row `pos` of WITH query `id`, computing it if need be.
    fn cte_row(&self, id: usize, pos: usize) -> Result<Option<Row>> {
        let mut st = self.ctes[id].borrow_mut();
        loop {
            if let Some(t) = &mut st.rows
                && pos < t.len()
            {
                return t.get(pos);
            }
            if st.done {
                return Ok(None);
            }
            let r = if let Plan::ModifyTable { .. } = &self.cte_plans[id] {
                drop(st);
                let r = self.modify_cte_next(id)?;
                st = self.ctes[id].borrow_mut();
                r
            } else {
                if st.node.is_none() {
                    st.node = Some(init(self, &self.cte_plans[id])?);
                }
                st.node.as_mut().unwrap().next(self)?
            };
            match r {
                Some(r) => {
                    if st.rows.is_none() {
                        st.rows = Some(tuplestore::Tuplestore::new(self)?);
                    }
                    st.rows.as_mut().unwrap().put(r)?
                }
                None => {
                    st.done = true;
                    st.node = None;
                }
            }
            st.note_storage(self, id);
        }
    }
}

/// What a portal keeps of its [`ExecCx`] between calls (the parts that
/// don't borrow): see [`ExecCx::swap_state`].
#[derive(Default)]
pub struct ExecState {
    params: RefCell<Vec<Option<Datum>>>,
    ext_params: Vec<Option<Datum>>,
    ctes: Vec<RefCell<CteState>>,
    worktables: RefCell<Vec<WorkTable>>,
    /// The relations its nodes hold open (see [`Self::holds`]).
    held: RefCell<Vec<Oid>>,
    /// Its FunctionScans' results, temporary files and all, kept until
    /// the portal goes (ExecEndFunctionScan's `tuplestore_end`).
    fn_cache: RefCell<std::collections::HashMap<usize, Rc<RefCell<tuplestore::Tuplestore>>>>,
}

impl ExecState {
    /// Whether the suspended executor holds `relid` open.
    pub(crate) fn holds(&self, relid: Oid) -> bool {
        self.held.borrow().contains(&relid)
    }
}

impl ExecCx<'_> {
    /// Count into the session's pending statistics; `f` gets the
    /// transaction nest level too (`GetCurrentTransactionNestLevel`).
    pub(crate) fn stat(&self, f: impl FnOnce(&mut crate::pgstat::Local, usize)) {
        if let Some(e) = self.io.env {
            f(
                &mut e.session.stats.borrow_mut(),
                self.xact.nest_level() + 1,
            );
        }
    }

    /// Trade this state's run-time parts for `s`'s: a portal moves its
    /// saved state into a fresh context to resume, then back out.
    pub fn swap_state(&mut self, s: &mut ExecState) {
        std::mem::swap(&mut self.params, &mut s.params);
        std::mem::swap(&mut self.ext_params, &mut s.ext_params);
        std::mem::swap(&mut self.ctes, &mut s.ctes);
        std::mem::swap(&mut self.worktables, &mut s.worktables);
        // A suspended executor's relations count only through its portal
        // (`portalcmds::holds`), so `rels_open` gets them while it runs.
        std::mem::swap(&mut self.held, &mut s.held);
        std::mem::swap(&mut self.fn_cache, &mut s.fn_cache);
        if let Some(env) = &self.io.env {
            let mut v = env.session.rels_open.borrow_mut();
            for r in s.held.get_mut().iter() {
                if let Some(i) = v.iter().rposition(|x| x == r) {
                    v.remove(i);
                }
            }
            v.extend(self.held.get_mut().iter());
        }
    }

    /// How waits for other transactions on rows of `rel` end early: a
    /// query cancel, `lock_timeout`.
    pub fn wait<'b>(&'b self, rel: &'b str) -> storage::lmgr::Wait<'b> {
        let lock_timeout = self
            .io
            .env
            .map_or(0, |e| e.guc.guc().int("lock_timeout").max(0) as u32);
        storage::lmgr::Wait {
            cancel: self.cancel,
            lock_timeout,
            rel,
        }
    }

    /// The state parallel-aware node `p` shares with the other
    /// participants of its Gather, if workers run it.
    pub(crate) fn shared(&self, p: &Plan) -> Option<parallel::Shared> {
        self.pscans.borrow().get(&instr::key(p)).cloned()
    }

    /// `CHECK_FOR_INTERRUPTS` while waiting for other participants: a
    /// cancel, and the leader takes in its workers' messages.
    pub(crate) fn wait_tick(&self) -> Result<()> {
        let mut qs = self.queues.borrow_mut();
        qs.retain(|q| q.strong_count() > 0);
        for q in qs.iter().filter_map(|q| q.upgrade()) {
            q.pump();
        }
        drop(qs);
        self.check_cancel()
    }

    /// `CHECK_FOR_INTERRUPTS` for a query cancel.
    pub fn check_cancel(&self) -> Result<()> {
        if self.cancel.load(AtOrd::Relaxed) {
            return Err(error!(
                sqlstate::QUERY_CANCELED,
                "canceling statement due to user request"
            ));
        }
        Ok(())
    }
}

/// nodeLockRows.c `ExecLockRows` for one mark: lock `row`'s row of the
/// mark's table, under READ COMMITTED its newest version
/// (`TUPLE_LOCK_FLAG_FIND_LAST_VERSION`); the tid locked, or `None` to drop
/// the row (deleted meanwhile under READ COMMITTED, locked with SKIP
/// LOCKED, or changed by this command).
fn lock_row(
    cx: &ExecCx,
    m: &crate::nodes::LockMark,
    loc: storage::RelFileLocator,
    rel: &str,
    row: &Row,
) -> Result<Option<storage::Tid>> {
    use parser::ast::{LockClauseStrength as S, LockWaitPolicy as W};
    use storage::TmFailure;
    use storage::heapam::LockMode;
    use storage::lmgr::WaitPolicy;
    let Some(d) = &row[m.col] else {
        return Err(error!(sqlstate::INTERNAL_ERROR, "ctid is NULL"));
    };
    let tid = types::tid::tid_parts(d.as_bytes());
    let mode = match m.strength {
        S::ForUpdate => LockMode::Exclusive,
        S::ForNoKeyUpdate => LockMode::NoKeyExclusive,
        S::ForShare => LockMode::Share,
        _ => LockMode::KeyShare,
    };
    let policy = match m.wait {
        W::Block => WaitPolicy::Block,
        W::Skip => WaitPolicy::Skip,
        W::Error => WaitPolicy::Error,
    };
    let w = cx.wait(rel);
    let (x, cid) = (cx.xact, cx.snapshot.curcid);
    let r = if cx.xact_snapshot {
        storage::heapam::lock_tuple(x, &w, policy, loc, tid, mode, cid)?.map(|_| tid)
    } else {
        storage::heapam::lock_latest(x, &w, policy, loc, tid, mode, cid)?
    };
    match r {
        Ok(t) => Ok(Some(t)),
        Err(TmFailure::Deleted { .. }) if cx.xact_snapshot => Err(error!(
            sqlstate::T_R_SERIALIZATION_FAILURE,
            "could not serialize access due to concurrent delete"
        )),
        Err(TmFailure::Updated { .. }) if cx.xact_snapshot => Err(error!(
            sqlstate::T_R_SERIALIZATION_FAILURE,
            "could not serialize access due to concurrent update"
        )),
        Err(_) => Ok(None),
    }
}

/// A seq scan's deforming in stages, lazily like `slot_getsomeattrs`
/// before each qual: stage `k` (before qual `k`; the last one before the
/// row is returned) deforms the columns `need` marks (of the first
/// `maxatt`) and fills the row positions `fill` (of `cols`) that qual `k`
/// is the first to read. A qual reading the row in ways
/// [`ExprState::slots`] doesn't follow, or a text encoding conversion
/// (which converts the whole buffer), gets all the rest at once.
/// `direct`: the quals read the deformed tuple (attno - 1), not the row.
/// Not `direct`: a by-value column a later stage would read comes along
/// with the first stage whose walk passes it (reading it there is one
/// load, cheaper than another deform call; stock's slot has every value
/// up to `tts_nvalid`). `direct` reads a later stage's columns the walk
/// passed where they start ([`storage::heap::HeapTuple::walked_value`]),
/// so they wait for the rows that pass the quals.
fn scan_stages(
    cols: &[i16],
    desc: &[Attr],
    qual: &[ExprState],
    convert: bool,
    direct: bool,
) -> Vec<(Vec<bool>, Vec<usize>)> {
    let maxatt = desc.len();
    let mut stage = vec![qual.len(); cols.len()];
    for (k, q) in qual.iter().enumerate().rev() {
        let mut read = Vec::new();
        if convert || !q.slots(&mut read) {
            read = (0..cols.len()).collect();
        } else if direct {
            read = (read.iter())
                .filter_map(|&i| cols.iter().position(|&a| a as usize == i + 1))
                .collect();
        }
        for j in read {
            stage[j] = k;
        }
    }
    let byval = |a: i16| a > 0 && desc[a as usize - 1].len > 0 && desc[a as usize - 1].byval;
    let mut walked = 0;
    for k in (0..qual.len()).filter(|_| !direct) {
        for j in (0..cols.len()).filter(|&j| stage[j] == k) {
            walked = walked.max(cols[j].max(0) as usize);
        }
        for j in 0..cols.len() {
            if stage[j] > k && byval(cols[j]) && cols[j] as usize <= walked {
                stage[j] = k;
            }
        }
    }
    (0..=qual.len())
        .map(|k| {
            let fill: Vec<usize> = (0..cols.len()).filter(|&j| stage[j] == k).collect();
            let mut need = vec![false; maxatt];
            for &j in &fill {
                if cols[j] > 0 {
                    need[cols[j] as usize - 1] = true;
                }
            }
            // (up to the last column wanted: where the deform stops)
            need.truncate(need.iter().rposition(|&b| b).map_or(0, |i| i + 1));
            (need, fill)
        })
        .collect()
}

/// A seq scan's visible tuples not yet in its table's counts: added at
/// each block, at the end, and when the scan is dropped (a LIMIT stops
/// pulling rows), not per row (a table lookup each).
pub struct Returned {
    n: crate::pgstat::Counter,
    relid: Oid,
    stats: Option<Rc<RefCell<crate::pgstat::Local>>>,
}

impl Drop for Returned {
    fn drop(&mut self) {
        if self.n > 0
            && let Some(s) = &self.stats
            && let Ok(mut s) = s.try_borrow_mut()
        {
            s.count_returned(self.relid, self.n);
        }
    }
}

/// A [`Node::next_probe`] test over a scan's deformed tuple, or (second
/// argument, `vals` then empty) over the lone `int4` key the scan read in
/// place ([`Node::probe_int4`]).
pub type Keep<'k> = dyn FnMut(&[Option<Datum>], Option<i32>) -> Result<bool> + 'k;

/// A table's first `n` columns' storage descriptor, shared with the
/// catalog snapshot's ([`catalog::CatalogSnapshot::tuple_desc_shared`]:
/// no column name copied per statement).
#[derive(Clone)]
pub struct Desc {
    all: std::sync::Arc<[Attr]>,
    n: usize,
}

impl Desc {
    pub fn new(cat: &catalog::CatalogSnapshot, relid: Oid, n: usize) -> Desc {
        let all = cat.tuple_desc_shared(relid);
        let n = n.min(all.len());
        Desc { all, n }
    }
}

impl std::ops::Deref for Desc {
    type Target = [Attr];
    fn deref(&self) -> &[Attr] {
        &self.all[..self.n]
    }
}

/// A Seq Scan's state (`SeqScanState`), boxed: inline it made every
/// [`Node`] 432 bytes, moved around by value through executor startup.
pub struct SeqScanNode {
    scan: HeapScan<'static>,
    relid: Oid,
    desc: Desc,
    cols: Vec<i16>,
    /// How many of `cols` the row returns; the others only the quals
    /// read (`Plan::SeqScan::qual_only`): NULL in the row.
    ret: usize,
    missing: Vec<Option<Datum>>,
    qual: Vec<ExprState>,
    /// What to deform before each qual (and, last, before returning
    /// the row): see [`scan_stages`].
    stages: Vec<(Vec<bool>, Vec<usize>)>,
    /// The last stage's columns a hash join probe deforms only for the
    /// rows that find a candidate ([`Node::defer`], [`Node::fill`]).
    later: Option<(Vec<bool>, Vec<usize>)>,
    /// A probe's lone `int4` key: its column and where it starts in a
    /// tuple without NULLs ([`Node::probe_int4`]).
    key4: Option<(usize, usize)>,
    convert: bool,
    /// Every column is a distinct user column (no conversion): the
    /// quals read `vals` (compiled for attno - 1, like stock's quals
    /// over the scan slot), and a passing row's values move out of it.
    direct: bool,
    /// The deformed tuple and the row built from it, reused across
    /// tuples (a row leaves as a copy once it passes the quals).
    vals: Row,
    row: Row,
    /// How far the stages deformed the current tuple.
    pos: storage::heap::DeformPos,
    /// Tuples returned not yet counted (`pgstat_count_heap_getnext`).
    returned: Returned,
    /// The tuple returned last (`ss_ScanTupleSlot`'s).
    last: Option<storage::Tid>,
    /// A row buffer the parent handed back ([`Node::recycle`]).
    spare: Row,
    /// A Sample Scan's sampler.
    sample: Option<Box<sample::SampleState>>,
    /// `pgstat_count_heap_scan` done (at the first row, like
    /// `table_beginscan`).
    counted: bool,
}

/// A plan node's run-time state (`PlanState`).
pub enum Node {
    Result {
        tlist: Vec<ExprState>,
        qual: Vec<ExprState>,
        child: Option<Box<Node>>,
        done: bool,
        /// A row buffer the parent handed back ([`Node::recycle`]).
        spare: Row,
    },
    SeqScan(Box<SeqScanNode>),
    IndexScan(Box<indexscan::IndexScanNode>),
    /// A Foreign Scan (nodeForeignscan.c).
    ForeignScan(Box<ForeignNode>),
    BitmapHeapScan(Box<indexscan::BitmapHeapNode>),
    TidScan(Box<tidscan::TidNode>),
    Values {
        rows: Vec<Vec<ExprState>>,
        next: usize,
        qual: Vec<ExprState>,
    },
    Subquery {
        child: Box<Node>,
        ncols: usize,
        qual: Vec<ExprState>,
    },
    NestLoop(Box<NestLoop>),
    HashJoin(Box<hashjoin::HashJoin>),
    MergeJoin(Box<mergejoin::MergeJoin>),
    IncSort(Box<incsort::IncSort>),
    Sort {
        child: Box<Node>,
        sort: Box<sort::Tuplesort>,
        /// The child's rows went in and were sorted.
        started: bool,
        /// Extra sort columns, computed over the child's rows of `width`.
        exprs: Vec<ExprState>,
        width: usize,
    },
    LockRows {
        child: Box<Node>,
        /// With the mark's table's file (`None`: an inheritance parent).
        marks: Vec<(
            crate::nodes::LockMark,
            Option<storage::RelFileLocator>,
            String,
        )>,
        /// The other relations' marks EvalPlanQual reuses
        /// ([`Plan::LockRows`]).
        copies: Vec<(usize, usize, bool)>,
        /// The rows locked for the row returned last (`WHERE CURRENT OF`
        /// reads the row mark's ctid, execCurrent.c `execCurrentOf`): the
        /// mark's table, the member the row is in, its tid.
        last: Vec<(Oid, Oid, storage::Tid)>,
        /// The child's plan, for EvalPlanQual.
        plan: Box<Plan>,
    },
    Limit {
        child: Box<Node>,
        offset: Option<Box<ExprState>>,
        count: Option<Box<ExprState>>,
        /// Rows still to return; `None` = not started.
        left: Option<Option<i64>>,
        /// WITH TIES: the sort columns, the last row within the count, and
        /// whether the tied rows ran out.
        ties: Vec<(SortKey, Support)>,
        last: Option<Row>,
        done: bool,
    },
    Agg(Box<agg::AggNode>),
    Window(Box<window::WindowNode>),
    ProjectSet(Box<ProjectSet>),
    FunctionScan(Box<FunctionScan>),
    TableFuncScan(Box<TableFuncScan>),
    Unique {
        child: Box<Node>,
        keys: Vec<(SortKey, Support)>,
        prev: Option<Row>,
    },
    /// `begin`: the async children not yet requested
    /// (`ExecAppendAsyncBegin`).
    Append {
        children: Vec<Node>,
        cur: usize,
        begin: Vec<usize>,
    },
    MergeAppend(Box<MergeAppend>),
    SetOp(Box<SetOp>),
    CteScan {
        cte: usize,
        pos: usize,
        /// The WITH query's columns; its plan may add resjunk ones after.
        ncols: usize,
        qual: Vec<ExprState>,
    },
    WorkTableScan {
        rows: WorkTable,
        pos: usize,
        qual: Vec<ExprState>,
    },
    RecursiveUnion(Box<RecursiveUnion>),
    /// A node counted by EXPLAIN ANALYZE.
    Instr(Box<instr::InstrNode>),
    /// A SELECT with data-modifying WITH items: when its rows run out it
    /// finishes them ([`ExecCx::finish`]).
    Finish(Box<Node>),
    /// Gather and Gather Merge ([`parallel`]).
    Gather(Box<parallel::Gather>),
    /// The rows of one parallel worker, under a Gather Merge.
    Stream(Box<parallel::Stream>),
    /// A Parallel Append run by workers.
    PAppend(Box<parallel::PAppend>),
}

/// The values of a foreign scan's `fdw_exprs` (`ExecInitExprList`, and
/// evaluated by the wrapper's `BeginForeignScan`): each with its type.
pub(crate) fn fdw_args(
    cx: &ExecCx,
    fdw: &crate::nodes::ForeignScan,
) -> Result<Vec<(Oid, Option<Datum>)>> {
    fdw.exprs
        .iter()
        .map(|e| {
            let st = compile(cx.io.cat, e, &Layout::new())?;
            Ok((e.typ(), st.eval(&[], cx, None)?))
        })
        .collect()
}

/// `ForeignScanState`: the wrapper's rows of `relid`, as `cols`.
pub struct ForeignNode {
    state: Box<dyn crate::fdw::ForeignScanState>,
    relid: Oid,
    cols: Vec<i16>,
    qual: Vec<ExprState>,
    ended: bool,
    /// A table's whole row (column 0), formed from its columns.
    whole: Option<(record::Stamp, Vec<storage::heap::Attr>)>,
}

impl ForeignNode {
    /// `ForeignNext`, `ExecScan`'s qual.
    fn next(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
        loop {
            cx.check_cancel()?;
            let Some(full) = self.state.iterate(cx)? else {
                if !self.ended {
                    self.ended = true;
                    self.state.end(cx)?;
                }
                return Ok(None);
            };
            // a virtual slot: tableoid set, ctid invalid, no other
            // system columns (slot_getsysattr)
            let row: Row = (self.cols.iter())
                .map(|&a| match a {
                    a if a > 0 => Ok(full.get(a as usize - 1).cloned().flatten()),
                    0 if let Some((stamp, desc)) = &self.whole => {
                        let vals: Vec<_> = (0..desc.len())
                            .map(|i| full.get(i).cloned().flatten())
                            .collect();
                        record::form(stamp, desc, &vals).map(Some)
                    }
                    -1 => Ok(Some(
                        self.state
                            .ctid()
                            .unwrap_or_else(|| modify::tid_datum((u32::MAX, 0))),
                    )),
                    -6 => Ok(Some(Datum::from_oid(self.relid))),
                    _ => Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot retrieve a system column in this context"
                    )),
                })
                .collect::<Result<_>>()?;
            if qual(&self.qual, &row, cx)? {
                return Ok(Some(row));
            }
        }
    }
}

/// A direct modify scan of an Append's member (`BeginDirectModify`,
/// `IterateDirectModify`): the wrapper's statement runs at the first row;
/// one row per row changed, each left in `cx.direct_row` for RETURNING.
struct DirectScan {
    relid: Oid,
    private: Vec<String>,
    args: Vec<(Oid, Option<Datum>)>,
    natts: usize,
    rows: Option<std::vec::IntoIter<Row>>,
}

impl crate::fdw::ForeignScanState for DirectScan {
    fn iterate(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
        if self.rows.is_none() {
            let r = crate::fdw::routine_by_relid(cx.io.cat, self.relid)?;
            let (n, mut got) = r.exec_direct(cx, self.relid, &self.private, &self.args)?;
            // (no RETURNING: rows without columns, counted)
            if got.is_empty() {
                got = vec![Row::new(); n as usize];
            }
            self.rows = Some(got.into_iter());
        }
        let Some(mut r) = self.rows.as_mut().and_then(|r| r.next()) else {
            return Ok(None);
        };
        r.resize(self.natts, None);
        cx.direct_row.replace(Some(r.clone()));
        Ok(Some(r))
    }

    fn end(&mut self, _cx: &ExecCx) -> Result<()> {
        Ok(())
    }
}

/// INTERSECT/EXCEPT over two sorted inputs (`setop_retrieve_sorted`).
pub struct SetOp {
    op: SetOpKind,
    all: bool,
    keys: Vec<(SortKey, Support)>,
    /// Hashed: the keys and the initial table size.
    hash: Option<(tuplehash::Keys, u32)>,
    left: Node,
    right: Node,
    out: Option<std::vec::IntoIter<Row>>,
}

/// `MergeAppendState`: the children's next rows (`slots`) and a binary
/// heap of the children that have one, the smallest row on top.
pub struct MergeAppend {
    children: Vec<Node>,
    keys: Vec<(SortKey, Support)>,
    slots: Vec<Option<Row>>,
    heap: Vec<usize>,
    initialized: bool,
    /// Gather Merge's computed keys: evaluated over each row's first
    /// `width` columns and appended for the merge, cut off on return.
    exprs: Vec<ExprState>,
    width: usize,
}

/// `RecursiveUnionState`.
pub struct RecursiveUnion {
    nonrec: Option<Node>,
    rec_plan: Plan,
    rec_key: usize,
    rec_ctes: std::ops::Range<usize>,
    rec: Option<Node>,
    /// The working table its scans read, and this round's rows: the
    /// next round's working table (`working_table`, `intermediate_table`).
    work: WorkTable,
    intermediate: tuplestore::Tuplestore,
    /// UNION: the rows seen so far.
    seen: Option<RowSet>,
}

/// Rows hashed by their columns' hash functions, compared by their
/// equality operators (TupleHashTable).
pub struct RowSet {
    cols: Vec<(Support, Support)>,
    map: std::collections::HashMap<u32, Vec<Row>, catalog::FastHash>,
}

impl RowSet {
    fn new(cat: &catalog::CatalogSnapshot, types: &[Oid]) -> Result<RowSet> {
        const HASH_AM_OID: Oid = 405;
        let mut cols = Vec::new();
        for &t in types {
            let opc = cat
                .default_opclass(t, HASH_AM_OID)?
                .and_then(|o| cat.opclass(o))
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_FUNCTION,
                        "could not identify a hash function for type %u", t
                    )
                })?;
            let (fam, ty) = (opc.opcfamily, opc.opcintype);
            let hash = cat.amproc(fam, ty, ty, 1).map(|p| p.amproc);
            let eq = cat
                .amop(fam, ty, ty, 1)
                .and_then(|o| cat.oper(o.amopopr))
                .map(|o| o.oprcode);
            let (Some(hash), Some(eq)) = (hash, eq) else {
                return Err(error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "could not identify a hash function for type %u", t
                ));
            };
            cols.push((
                expr::function_support(cat, hash)?.0,
                expr::function_support(cat, eq)?.0,
            ));
        }
        Ok(RowSet {
            cols,
            map: Default::default(),
        })
    }

    /// Add `r`; false if an equal row is there already (NULLs equal).
    fn insert(&mut self, r: &Row) -> Result<bool> {
        let mut h: u32 = 0;
        for (v, (hash, _)) in r.iter().zip(&self.cols) {
            let x = match v {
                Some(d) => hash.call(std::slice::from_ref(d))?.as_i32() as u32,
                None => 0,
            };
            h = h.rotate_left(1) ^ x;
        }
        let bucket = self.map.entry(h).or_default();
        'rows: for other in bucket.iter() {
            for ((a, b), (_, eq)) in other.iter().zip(r).zip(&self.cols) {
                match (a, b) {
                    (None, None) => {}
                    (Some(a), Some(b)) if eq.call(&[a.clone(), b.clone()])?.as_bool() => {}
                    _ => continue 'rows,
                }
            }
            return Ok(false);
        }
        bucket.push(r.clone());
        Ok(true)
    }
}

/// Rows from one input row's calls of set-returning functions, lockstep.
struct SetRun {
    input: Row,
    rows: Vec<std::iter::Fuse<funcs::Rows>>,
    /// Columns per call (for NULL padding).
    widths: Vec<usize>,
}

impl SetRun {
    /// The next step: the input row followed by each call's columns, or
    /// `None` when every call is done.
    fn step(&mut self) -> Result<Option<Row>> {
        let mut row = self.input.clone();
        let mut any = false;
        for (it, &w) in self.rows.iter_mut().zip(&self.widths) {
            match it.next() {
                Some(r) => {
                    any = true;
                    // nodeFunctionscan.c: columns the row type gained
                    // since parsing are ignored
                    let mut r = r?;
                    r.resize(w, None);
                    row.extend(r);
                }
                None => row.extend(std::iter::repeat_n(None, w)),
            }
        }
        Ok(any.then_some(row))
    }
}

/// The input of ProjectSet and FunctionScan: a child, or one empty row.
enum Input {
    Child(Box<Node>),
    Once(bool),
}

impl<'a> Input {
    fn next(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        match self {
            Input::Child(c) => c.next(cx),
            Input::Once(done) if *done => Ok(None),
            Input::Once(done) => {
                *done = true;
                Ok(Some(Vec::new()))
            }
        }
    }
}

/// What a FROM function runs: a set-returning (or record-returning)
/// call, or an expression giving one value.
enum FromCall {
    Set(expr::SetCall),
    /// The expected columns of a composite result.
    Value(ExprState, Option<Vec<Oid>>),
    /// A registered transition table, by name.
    Enr(String),
}

pub struct ProjectSet {
    input: Input,
    srfs: Vec<expr::SetCall>,
    qual: Vec<ExprState>,
    cur: Option<SetRun>,
}

pub struct FunctionScan {
    input: Input,
    calls: Vec<(FromCall, usize)>,
    /// Per call: a key into [`ExecCx::fn_cache`] when its arguments don't
    /// change between rescans, so later scans replay the first run's rows
    /// (ExecReScanFunctionScan only re-runs the functions whose parameters
    /// changed; the others rewind their result store).
    fixed: Vec<Option<usize>>,
    ordinality: Option<i64>,
    qual: Vec<ExprState>,
    cur: Option<SetRun>,
}

pub struct TableFuncScan {
    input: Input,
    state: tablefunc::TableFuncState,
    qual: Vec<ExprState>,
    rows: std::vec::IntoIter<Row>,
}

pub struct NestLoop {
    jointype: JoinType,
    outer: Node,
    /// LATERAL: the inner plan, run again per outer row after setting
    /// these parameters from it.
    inner_plan: Option<Plan>,
    inner_key: usize,
    params: Vec<(usize, ExprState)>,
    /// A Memoize inner side: its cache keys (on the outer row) and cache.
    /// (`floats`: logical mode's float keys, see [`memoize::normalize`].)
    memo: Option<(Vec<ExprState>, Vec<u8>, memoize::Cache)>,
    /// `inner_unique`: a Memoize entry is complete after its first row
    /// (nodeMemoize.c `singlerow`).
    single_row: bool,
    /// The inner side, read once (a Material's tuplestore; stats go to
    /// `inner_key` when `material`).
    inner: tuplestore::Tuplestore,
    material: bool,
    /// The inner side before it is read.
    lazy: Option<Node>,
    inner_width: usize,
    outer_width: usize,
    inner_matched: Vec<bool>,
    joinqual: Vec<ExprState>,
    qual: Vec<ExprState>,
    cur: Option<Row>,
    cur_matched: bool,
    pos: usize,
    /// Emitting unmatched inner rows (RIGHT/FULL) after the outer side ran out.
    tail: Option<usize>,
    /// The parameterized inner side kept for the next outer row when it can
    /// start over in place ([`Node::rescan`]) rather than be built again.
    rescan: Option<Node>,
    /// The parameterized inner side of the current outer row, read as the
    /// join goes (`ExecProcNode(innerPlan)`), so a semi/anti/unique join
    /// stops at its first match instead of reading every inner row.
    stream: Option<Node>,
    /// The unparameterized inner side once read into `inner`, kept for a
    /// rescan of the join.
    read: Option<Node>,
}

/// `ExecInitNode`.
pub fn init<'a>(cx: &ExecCx<'a>, plan: &Plan) -> Result<Node> {
    cx.start(plan)?;
    let n = init_node(cx, plan)?;
    let n = match &cx.instr {
        // (EvalPlanQual's run of the plan isn't counted)
        Some(i) if cx.epq.scans.borrow().is_none() => {
            Node::Instr(Box::new(instr::InstrNode::new(i, i.resolve(plan), n)))
        }
        _ => n,
    };
    let finish = cx.select_after.borrow().is_some() && std::ptr::eq(plan, cx.root);
    Ok(if finish { Node::Finish(Box::new(n)) } else { n })
}

/// execScan.h `ExecScanFetch` under EvalPlanQual: a scan of a relation
/// with a test tuple returns that tuple if it passes the scan's quals (the
/// index conditions rechecked too, `ExecIndexRecheck`); a result relation
/// without one returns nothing (`relsubs_blocked`).
fn epq_scan(cx: &ExecCx, plan: &Plan) -> Result<Option<Node>> {
    let scans = cx.epq.scans.borrow();
    let Some(map) = scans.as_ref() else {
        return Ok(None);
    };
    // EvalPlanQualFetchRowMark (execMain.c) for ROW_MARK_COPY: the stored
    // whole row, deformed with the row type as it is now
    // (ExecStoreHeapTupleDatum, heaptuple.c heap_datum_check); a LATERAL
    // function's after each row of its input
    let copy = match plan {
        Plan::FunctionScan {
            scanrelid,
            qual,
            child,
            ..
        }
        | Plan::TableFuncScan {
            scanrelid,
            qual,
            child,
            ..
        } => Some((scanrelid, qual, child.as_deref())),
        Plan::ValuesScan {
            scanrelid, qual, ..
        }
        | Plan::SubqueryScan {
            scanrelid, qual, ..
        }
        | Plan::CteScan {
            scanrelid, qual, ..
        } => Some((scanrelid, qual, None)),
        _ => None,
    };
    if let Some((scanrelid, qual, child)) = copy
        && let Some(d) = map.by_copy.get(scanrelid).cloned()
    {
        drop(scans);
        let mut rows = Vec::new();
        if let Some(d) = d {
            let vals = record::deform_io(&cx.io, &d)?.vals;
            match child {
                None => rows.push(vals),
                Some(c) => {
                    let mut n = init(cx, c)?;
                    while let Some(mut r) = n.next(cx)? {
                        r.extend(vals.iter().cloned());
                        rows.push(r);
                    }
                }
            }
        }
        let l = layout_of(&plan.layout());
        return Ok(Some(Node::WorkTableScan {
            rows: Rc::new(RefCell::new(tuplestore::Tuplestore::in_memory(rows))),
            pos: 0,
            qual: (qual.iter())
                .map(|e| compile(cx.io.cat, e, &l))
                .collect::<Result<_>>()?,
        }));
    }
    let mut tidcond = None;
    let (scanrelid, relid, cols, quals): (_, _, _, Vec<&crate::nodes::Expr>) = match plan {
        Plan::SeqScan {
            scanrelid,
            relid,
            cols,
            qual,
            ..
        } => (scanrelid, relid, cols, qual.iter().collect()),
        Plan::TidScan {
            scanrelid,
            relid,
            cols,
            qual,
            tidcond: c,
            ..
        } => {
            // TidRecheck / TidRangeRecheck: the version's ctid must still
            // be one asked for (WHERE CURRENT OF: whatever it is now)
            if !matches!(c, crate::nodes::Expr::CurrentOf(_)) {
                tidcond = Some(c);
            }
            (scanrelid, relid, cols, qual.iter().collect())
        }
        Plan::IndexScan {
            scanrelid,
            relid,
            cols,
            qual,
            index,
            ..
        } => (
            scanrelid,
            relid,
            cols,
            (qual.iter())
                .chain(index.quals.iter().map(|(_, e)| e))
                .collect(),
        ),
        Plan::BitmapHeapScan {
            scanrelid,
            relid,
            cols,
            qual,
            recheck,
            ..
        } => (scanrelid, relid, cols, qual.iter().chain(recheck).collect()),
        _ => return Ok(None),
    };
    let Some(slot) = (map.by_rti.get(scanrelid)).or_else(|| map.by_rel.get(relid)) else {
        return Ok(None);
    };
    let mut rows = Vec::new();
    let l = layout_of(&plan.layout());
    if let Some(tid) = slot {
        let h = indexscan::HeapCols::new(cx, *relid, cols)?;
        let loc = cx.io.cat.locator(cx.cluster, *relid)?;
        if let Some(t) = storage::heapam::read_tuple(cx.cluster, loc, *tid)? {
            let row = h.row(cx, &t)?;
            let keep = match tidcond {
                Some(c) => {
                    let mut l2 = l.clone();
                    l2.insert((*scanrelid, -1), row.len());
                    let mut r2 = row.clone();
                    r2.push(Some(modify::tid_datum(t.tid)));
                    let v = compile(cx.io.cat, c, &l2)?.eval(&r2, cx, None)?;
                    v.is_some_and(|v| v.as_bool())
                }
                None => true,
            };
            if keep {
                rows.push(row);
            }
        }
    }
    Ok(Some(Node::WorkTableScan {
        rows: Rc::new(RefCell::new(tuplestore::Tuplestore::in_memory(rows))),
        pos: 0,
        qual: (quals.into_iter())
            .map(|e| compile(cx.io.cat, e, &l))
            .collect::<Result<_>>()?,
    }))
}

/// EvalPlanQual's test tuples (`relsubs_slot`; `None`: `relsubs_blocked`):
/// by range table entry, or (an inheritance parent's members under
/// LockRows) by table.
#[derive(Default)]
pub(crate) struct EpqScans {
    pub by_rti: HashMap<usize, Option<storage::Tid>>,
    pub by_rel: HashMap<Oid, Option<storage::Tid>>,
    /// The whole rows of non-table relations (`ROW_MARK_COPY`) by range
    /// table entry; NULL: none (an outer join's missing side).
    pub by_copy: HashMap<usize, Option<Datum>>,
}

/// EvalPlanQual's test tuples set aside until dropped.
pub(crate) struct EpqOff<'c>(&'c Epq, Option<EpqScans>);

impl<'c> EpqOff<'c> {
    pub fn new(cx: &'c ExecCx) -> Self {
        EpqOff(&cx.epq, cx.epq.scans.take())
    }
}

impl Drop for EpqOff<'_> {
    fn drop(&mut self) {
        *self.0.scans.borrow_mut() = self.1.take();
    }
}

fn init_node<'a>(cx: &ExecCx<'a>, plan: &Plan) -> Result<Node> {
    errors::check_stack_depth()?;
    let cat = cx.io.cat;
    // ExecOpenScanRelation, and index_open of a scan's index
    match plan {
        Plan::SeqScan { relid, .. }
        | Plan::BitmapHeapScan { relid, .. }
        | Plan::TidScan { relid, .. } => {
            cx.check_other_temp(*relid)?;
            cx.hold(*relid)
        }
        Plan::IndexScan { relid, index, .. } => {
            cx.check_other_temp(*relid)?;
            cx.hold(*relid);
            cx.hold(index.indexid);
        }
        Plan::BitmapIndexScan { index, .. } => cx.hold(index.indexid),
        _ => {}
    }
    // ExecOpenScanRelation: RelationIsScannable
    if let Plan::SeqScan { relid, .. }
    | Plan::IndexScan { relid, .. }
    | Plan::BitmapHeapScan { relid, .. }
    | Plan::TidScan { relid, .. } = plan
        && let Some(r) = cat.rel(*relid)
        && r.relkind == b'm'
        && !r.relispopulated
    {
        return Err(crate::matview::not_populated(cat, r.oid));
    }
    if let Some(n) = epq_scan(cx, plan)? {
        return Ok(n);
    }
    let quals = |q: &[crate::nodes::Expr], l: &Layout| {
        q.iter()
            .map(|e| compile(cat, e, l))
            .collect::<Result<Vec<_>>>()
    };
    Ok(match plan {
        Plan::Project { tlist, child, .. } => Node::Result {
            tlist: quals(tlist, &layout_of(&child.layout()))?,
            qual: Vec::new(),
            child: Some(Box::new(init(cx, child)?)),
            done: false,
            spare: Vec::new(),
        },
        Plan::Result { tlist, qual, child } => {
            let l = child
                .as_ref()
                .map_or(Layout::new(), |c| layout_of(&c.layout()));
            Node::Result {
                tlist: quals(tlist, &l)?,
                qual: quals(qual, &l)?,
                child: child
                    .as_ref()
                    .map(|c| init(cx, c))
                    .transpose()?
                    .map(Box::new),
                done: false,
                spare: Vec::new(),
            }
        }
        Plan::ForeignRel {
            relid,
            layout,
            qual,
            fdw,
            ..
        } => {
            // a join or upper relation: the wrapper's rows are its columns
            crate::fdw::check_restricted(cx, *relid)?;
            let r = crate::fdw::routine_by_relid(cat, *relid)?;
            let args = fdw_args(cx, fdw)?;
            let cols: Vec<i16> = (1..=layout.len() as i16).collect();
            Node::ForeignScan(Box::new(ForeignNode {
                state: r.begin_scan(cx, *relid, &cols, fdw, &args)?,
                relid: *relid,
                cols,
                qual: quals(qual, &layout_of(layout))?,
                ended: false,
                whole: None,
            }))
        }
        Plan::SeqScan {
            relid,
            cols,
            qual,
            fdw: Some(fdw),
            ..
        } => {
            // ExecInitForeignScan: BeginForeignScan
            crate::fdw::check_restricted(cx, *relid)?;
            let r = crate::fdw::routine_by_relid(cat, *relid)?;
            let args = fdw_args(cx, fdw)?;
            let state: Box<dyn crate::fdw::ForeignScanState> = match fdw.operation {
                // a direct modify member (ExecForeignScan with operation
                // != CMD_SELECT)
                Some(_) => Box::new(DirectScan {
                    relid: *relid,
                    private: fdw.private.clone(),
                    args,
                    natts: cat.columns(*relid).len(),
                    rows: None,
                }),
                None => r.begin_scan(cx, *relid, cols, fdw, &args)?,
            };
            Node::ForeignScan(Box::new(ForeignNode {
                state,
                relid: *relid,
                cols: cols.clone(),
                qual: quals(qual, &layout_of(&plan.layout()))?,
                ended: false,
                whole: match cols.contains(&0) {
                    true => {
                        let t = cat.rel(*relid).map_or(0, |r| r.reltype);
                        let desc = record::named_desc(cat, t)?;
                        Some((record::stamp(cat, t, &desc)?, desc))
                    }
                    false => None,
                },
            }))
        }
        Plan::SeqScan {
            relid,
            cols,
            qual_only,
            qual,
            sample,
            ..
        } => {
            let maxatt = cols.iter().copied().max().unwrap_or(0).max(0) as usize;
            let attrs = cat.columns(*relid);
            let desc = Desc::new(cat, *relid, maxatt);
            let missing = attrs[..maxatt].iter().map(|a| a.missing_value()).collect();
            let loc = cat.locator(cx.cluster, *relid)?;
            let convert = storage::dbenc::converts(cx.cluster, loc.db);
            let mut layout = layout_of(&plan.layout());
            let direct = !convert
                && (cols.iter().enumerate()).all(|(j, &a)| a > 0 && !cols[..j].contains(&a));
            if direct {
                layout.values_mut().for_each(|j| *j = cols[*j] as usize - 1);
            }
            let qual = quals(qual, &layout)?;
            let stages = scan_stages(cols, &desc, &qual, convert, direct);
            let mut scan = HeapScan::shared(cx.xact.cluster().clone(), loc)?;
            scan.prune_on_access(cx.prune_opt(*relid));
            if let Some(parallel::Shared::Blocks(b)) = cx.shared(plan) {
                scan.set_parallel(b);
            }
            Node::SeqScan(Box::new(SeqScanNode {
                scan,
                relid: *relid,
                desc,
                cols: cols.clone(),
                ret: cols.len() - qual_only,
                missing,
                qual,
                stages,
                later: None,
                key4: None,
                convert,
                direct,
                vals: Vec::new(),
                row: Vec::new(),
                pos: Default::default(),
                returned: Returned {
                    n: 0,
                    relid: *relid,
                    stats: cx.io.env.map(|e| e.session.stats.clone()),
                },
                last: None,
                spare: Vec::new(),
                sample: sample
                    .as_ref()
                    .map(|ts| sample::SampleState::new(cat, ts).map(Box::new))
                    .transpose()?,
                counted: false,
            }))
        }
        Plan::IndexScan { .. } => {
            Node::IndexScan(Box::new(indexscan::IndexScanNode::new(cx, plan)?))
        }
        Plan::BitmapHeapScan { .. } => {
            Node::BitmapHeapScan(Box::new(indexscan::BitmapHeapNode::new(cx, plan)?))
        }
        Plan::TidScan { .. } => Node::TidScan(Box::new(tidscan::TidNode::new(cx, plan)?)),
        Plan::BitmapIndexScan { .. } | Plan::BitmapAnd { .. } | Plan::BitmapOr { .. } => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "bitmap scan node outside a Bitmap Heap Scan"
            ));
        }
        Plan::ValuesScan { lists, qual, .. } => Node::Values {
            rows: lists
                .iter()
                .map(|l| quals(l, &Layout::new()))
                .collect::<Result<_>>()?,
            next: 0,
            qual: quals(qual, &layout_of(&plan.layout()))?,
        },
        Plan::SubqueryScan {
            ncols, child, qual, ..
        } => Node::Subquery {
            child: Box::new(init(cx, child)?),
            ncols: *ncols,
            qual: quals(qual, &layout_of(&plan.layout()))?,
        },
        Plan::NestLoop {
            jointype,
            outer,
            inner,
            joinqual,
            qual,
            params,
            inner_unique,
            ..
        } => {
            let l = layout_of(&plan.layout());
            // The inner side is read when the first outer row arrives
            // (stock never runs it for an empty outer side).
            let lazy = if params.is_empty() {
                let mut n = init(cx, inner)?;
                // (ExecInitMaterial clears the flags for what is below it)
                if !matches!(&**inner, Plan::Material { .. }) {
                    n.set_random_access();
                }
                Some(n)
            } else {
                None
            };
            let ol = layout_of(&outer.layout());
            Node::NestLoop(Box::new(NestLoop {
                jointype: *jointype,
                outer: init(cx, outer)?,
                inner_key: cx.instr.as_ref().map_or(0, |i| i.resolve(inner)),
                inner_plan: (!params.is_empty()).then(|| {
                    let copy = (**inner).clone();
                    if let Some(i) = &cx.instr {
                        i.alias_tree(&copy, inner);
                    }
                    copy
                }),
                params: params
                    .iter()
                    .map(|(id, e)| Ok((*id, compile(cat, e, &ol)?)))
                    .collect::<Result<_>>()?,
                memo: match &**inner {
                    Plan::Memoize {
                        keys,
                        binary,
                        mem_limit,
                        ..
                    } if !params.is_empty() => Some((
                        quals(keys, &ol)?,
                        (keys.iter())
                            .map(|k| match k.typ() {
                                _ if *binary => 0,
                                types::typoid::FLOAT4 => 4,
                                types::typoid::FLOAT8 => 8,
                                _ => 0,
                            })
                            .collect(),
                        memoize::Cache::new(*mem_limit),
                    )),
                    _ => None,
                },
                single_row: inner_unique.is_some(),
                inner_matched: Vec::new(),
                inner: tuplestore::Tuplestore::new(cx)?,
                material: matches!(&**inner, Plan::Material { .. }) && params.is_empty(),
                lazy,
                inner_width: inner.layout().len(),
                outer_width: outer.layout().len(),
                joinqual: quals(joinqual, &l)?,
                qual: quals(qual, &l)?,
                cur: None,
                cur_matched: false,
                pos: 0,
                tail: None,
                rescan: None,
                stream: None,
                read: None,
            }))
        }
        Plan::HashJoin { .. } => Node::HashJoin(Box::new(hashjoin::HashJoin::new(cx, plan)?)),
        Plan::MergeJoin { .. } => Node::MergeJoin(Box::new(mergejoin::MergeJoin::new(cx, plan)?)),
        // A nested loop keeps its inner rows anyway, a merge join those
        // back to its mark.
        Plan::Hash { child, .. } | Plan::Material { child, .. } | Plan::Memoize { child, .. } => {
            init(cx, child)?
        }
        Plan::Gather { .. } => Node::Gather(Box::new(parallel::Gather::new(cx, plan)?)),
        Plan::Sort {
            keys,
            exprs,
            presorted,
            child,
        } if *presorted > 0 => Node::IncSort(Box::new(incsort::IncSort::new(
            init(cx, child)?,
            sort_fns(cat, keys)?,
            *presorted,
            quals(exprs, &layout_of(&child.layout()))?,
            child.layout().len(),
        ))),
        Plan::Sort {
            keys, exprs, child, ..
        } => {
            let width = child.layout().len();
            Node::Sort {
                child: Box::new(init(cx, child)?),
                sort: Box::new({
                    let mut s = sort::Tuplesort::with_mem(
                        &sort_fns(cat, keys)?,
                        spill::work_mem(cx) as i64,
                        spill::Spill::new(cx)?,
                        width + exprs.len() == 1 && keys.len() == 1,
                    );
                    s.set_types(sort::sort_types(cat, child, exprs));
                    s
                }),
                started: false,
                exprs: quals(exprs, &layout_of(&child.layout()))?,
                width,
            }
        }
        Plan::LockRows {
            marks,
            copies,
            child,
        } => Node::LockRows {
            copies: copies.clone(),
            last: Vec::new(),
            plan: child.clone(),
            child: Box::new(init(cx, child)?),
            marks: marks
                .iter()
                .map(|m| {
                    let rel = cat.rel(m.relid).ok_or_else(|| {
                        error!(
                            sqlstate::UNDEFINED_TABLE,
                            "could not open relation with OID %u", m.relid
                        )
                    })?;
                    let loc = match m.tableoid {
                        Some(_) => None,
                        None => Some(cat.locator(cx.cluster, m.relid)?),
                    };
                    Ok((m.clone(), loc, rel.relname.clone()))
                })
                .collect::<Result<_>>()?,
        },
        Plan::Limit {
            offset,
            count,
            ties,
            child,
        } => Node::Limit {
            ties: sort_fns(cat, ties)?,
            last: None,
            done: false,
            child: Box::new(init(cx, child)?),
            offset: offset
                .as_ref()
                .map(|e| compile(cat, e, &Layout::new()).map(Box::new))
                .transpose()?,
            count: count
                .as_ref()
                .map(|e| compile(cat, e, &Layout::new()).map(Box::new))
                .transpose()?,
            left: None,
        },
        Plan::Agg {
            group,
            hashed,
            aggs,
            grouping,
            sets,
            layout,
            split,
            grouped,
            has_aggs: _,
            child,
        } => {
            let width = layout.len() - aggs.len() - grouping.len();
            // A Finalize Agg combines the Partial Agg's state columns
            // (nodeAgg.c DO_AGGSPLIT_COMBINE: the one argument).
            let finals;
            let aggs = if *split == crate::nodes::AggSplit::Final {
                finals = (aggs.iter().enumerate())
                    .map(|(j, a)| crate::nodes::Aggref {
                        args: vec![crate::nodes::TargetEntry {
                            expr: crate::analyze::var(
                                crate::nodes::PARTIAL_VARNO,
                                j as i16 + 1,
                                a.aggtype,
                                -1,
                                a.aggcollid,
                            ),
                            resno: 1,
                            resname: None,
                            ressortgroupref: 0,
                            resorigtbl: 0,
                            resorigcol: 0,
                            resjunk: false,
                        }],
                        aggorder: Vec::new(),
                        aggdistinct: Vec::new(),
                        aggfilter: None,
                        aggdirectargs: Vec::new(),
                        ..a.clone()
                    })
                    .collect::<Vec<_>>();
                &finals
            } else {
                aggs
            };
            // A plain aggregate whose input is only a choice of its
            // child's columns reads them in the child's rows: no Result
            // copying each row (stock evaluates the arguments over the
            // scan's slot). `proj`: where its input columns are.
            let mut feed: &Plan = child;
            let mut proj = None;
            if let Plan::Result {
                tlist,
                qual,
                child: Some(gc),
            } = &**child
                && qual.is_empty()
                && group.is_empty()
                && hashed.is_none()
                && sets.is_none()
                && *split != crate::nodes::AggSplit::Final
            {
                let gl = gc.layout();
                let at = |(j, e): (usize, &crate::nodes::Expr)| match e {
                    crate::nodes::Expr::Var(v)
                        if v.varlevelsup == 0 && layout.get(j) == Some(&(v.varno, v.varattno)) =>
                    {
                        gl.iter().position(|&k| k == (v.varno, v.varattno))
                    }
                    _ => None,
                };
                if tlist.len() == width
                    && let Some(p) = tlist.iter().enumerate().map(at).collect::<Option<Vec<_>>>()
                {
                    feed = gc;
                    proj = Some(p);
                    // (EXPLAIN ANALYZE shows the Result's counts: the child's)
                    if let Some(i) = &cx.instr {
                        i.share(child, gc);
                    }
                }
            }
            let input = match proj {
                Some(_) => layout_of(&feed.layout()),
                None => layout_of(&layout[..width]),
            };
            let f = |p, c: Option<Oid>| expr::collated_support(cat, p, c.unwrap_or(0));
            let hash = match hashed {
                Some(h) => Some(agg::HashPlan {
                    sets: vec![agg::Hashed {
                        keys: tuplehash::Keys::new(
                            (group.iter().zip(&h.procs))
                                .map(|(k, &(hf, eq))| {
                                    Ok((k.col, f(hf, k.collation)?, f(eq, k.collation)?))
                                })
                                .collect::<Result<_>>()?,
                        ),
                        nbuckets: h.nbuckets,
                        groups: h.groups,
                        cols: Vec::new(),
                    }],
                    planned: h.partitions,
                    entry: h.entry,
                }),
                None => None,
            };
            let sets = match sets {
                Some(s) => Some(agg::SetsRun::new(cat, s, group.len())?),
                None => None,
            };
            // Direct arguments read the group key columns (NULL where a
            // grouping set leaves them out), not the ungrouped inputs.
            let mut input_plan = &**child;
            while let Plan::Sort { child, .. } = input_plan {
                input_plan = child;
            }
            // A group key column the aggregates read: the planner doesn't
            // repeat it as an input column (add_new_columns_to_pathtarget).
            let mut input = input;
            let outs = input_plan.layout();
            for i in 0..group.len() {
                let key = match input_plan {
                    Plan::Result { tlist, .. } => match tlist.get(i) {
                        Some(crate::nodes::Expr::Var(v)) if v.varlevelsup == 0 => {
                            Some((v.varno, v.varattno))
                        }
                        _ => None,
                    },
                    _ => outs.get(i).copied(),
                };
                if let Some(key) = key {
                    input.entry(key).or_insert(i);
                }
            }
            let aggs: Vec<crate::nodes::Aggref> = match input_plan {
                Plan::Result { tlist, .. } if aggs.iter().any(|a| !a.aggdirectargs.is_empty()) => {
                    let keys = &tlist[..group.len().min(tlist.len())];
                    let mut aggs = aggs.clone();
                    for a in &mut aggs {
                        for d in &mut a.aggdirectargs {
                            agg::group_refs(d, keys);
                        }
                    }
                    aggs
                }
                _ => aggs.clone(),
            };
            let aggs = &aggs;
            Node::Agg(Box::new(agg::AggNode {
                child: init(cx, feed)?,
                proj,
                group: match (&hash, &sets) {
                    (Some(_), _) | (_, Some(_)) => Vec::new(),
                    _ => group
                        .iter()
                        .map(|k| sort_fn(cat, k))
                        .collect::<Result<_>>()?,
                },
                hash,
                grouping: (grouping.iter())
                    .map(|g| g.iter().map(|a| a.0).collect())
                    .collect(),
                sets,
                out: None,
                hashed: None,
                aggs: aggs
                    .iter()
                    .map(|a| agg::AggRun::new_split(&cx.io, a, &input, *split))
                    .collect::<Result<_>>()?,
                share: agg::shared_trans(cat, aggs),
                width,
                pending: None,
                done: false,
                grouped: *grouped,
                tys: sort::plan_types(cat, child).into(),
                spill: agg::spill_shape(cat, child),
            }))
        }
        Plan::WindowAgg {
            funcs,
            partition,
            order,
            clause,
            layout,
            run_condition,
            qual,
            top,
            child,
            ..
        } => {
            let out = layout_of(&plan.layout());
            let comp = |es: &[crate::nodes::Expr]| {
                es.iter()
                    .map(|e| expr::compile(cat, e, &out))
                    .collect::<Result<Vec<_>>>()
            };
            let mut w = window::WindowNode::new(
                cx,
                funcs,
                partition,
                order,
                clause,
                &layout_of(layout),
                init(cx, child)?,
            )?;
            w.set_run_condition(comp(run_condition)?, comp(qual)?, *top);
            Node::Window(Box::new(w))
        }
        Plan::ProjectSet {
            srfs, qual, child, ..
        } => {
            let l = child
                .as_ref()
                .map_or(Layout::new(), |c| layout_of(&c.layout()));
            let srfs = srfs
                .iter()
                .map(|e| match e {
                    crate::nodes::Expr::Func(f) => {
                        let mut c = expr::compile_set_call(cat, f, &l)?;
                        c.make_record(cat, f)?;
                        Ok(c)
                    }
                    _ => unreachable!("ProjectSet item is not a function call"),
                })
                .collect::<Result<_>>()?;
            Node::ProjectSet(Box::new(ProjectSet {
                input: input(cx, child)?,
                srfs,
                qual: quals(qual, &l)?,
                cur: None,
            }))
        }
        Plan::FunctionScan {
            functions,
            ordinality,
            qual,
            child,
            ..
        } => {
            let l = child
                .as_ref()
                .map_or(Layout::new(), |c| layout_of(&c.layout()));
            let mut calls = Vec::new();
            let varies = |e: &crate::nodes::Expr| {
                let mut v = !e.vars().is_empty();
                crate::nodes::walk_expr(e, 0, &mut |e, _| {
                    v |= matches!(
                        e,
                        crate::nodes::Expr::Param(_) | crate::nodes::Expr::SubLink(_)
                    );
                    true
                });
                v
            };
            let mut fixed = Vec::new();
            for f in functions {
                let key = &f.funcexpr as *const _ as usize;
                fixed.push((!varies(&f.funcexpr)).then_some(key));
                let call = match &f.funcexpr {
                    crate::nodes::Expr::Const(c) if c.consttype == 25 && !f.coldefs.is_empty() => {
                        // (RteKind::Enr: the call is the table's name)
                        FromCall::Enr(
                            String::from_utf8_lossy(c.value.as_ref().unwrap().as_bytes())
                                .into_owned(),
                        )
                    }
                    crate::nodes::Expr::Func(fe)
                        if fe.funcretset
                            || expr::returns_rows(cat, fe)?
                            || (!f.coldefs.is_empty() && expr::is_sql_impl(cat, fe.funcid)) =>
                    {
                        let mut c = expr::compile_set_call(cat, fe, &l)?;
                        c.coldefs = f.coldefs.clone();
                        if let expr::SetImpl::Sql(s) = &mut c.f {
                            s.coldefs = f.coldefs.clone();
                        }
                        FromCall::Set(c)
                    }
                    e => {
                        // a composite result is its columns (execSRF.c)
                        let t = cat.base_type(e.typ());
                        let expected = if !f.coldefs.is_empty() {
                            Some(f.coldefs.iter().map(|c| c.1).collect())
                        } else if cat.typ(t).is_some_and(|t| t.typrelid != 0) {
                            Some(
                                record::named_desc(cat, t)?
                                    .iter()
                                    .map(|a| a.typid)
                                    .collect(),
                            )
                        } else {
                            None
                        };
                        FromCall::Value(compile(cat, e, &l)?, expected)
                    }
                };
                calls.push((call, f.colcount));
            }
            Node::FunctionScan(Box::new(FunctionScan {
                input: input(cx, child)?,
                calls,
                fixed,
                ordinality: ordinality.then_some(0),
                qual: quals(qual, &layout_of(&plan.layout()))?,
                cur: None,
            }))
        }
        Plan::TableFuncScan {
            tf, qual, child, ..
        } => {
            let l = child
                .as_ref()
                .map_or(Layout::new(), |c| layout_of(&c.layout()));
            Node::TableFuncScan(Box::new(TableFuncScan {
                input: input(cx, child)?,
                state: tablefunc::compile_table_func(cat, tf, &l)?,
                qual: quals(qual, &layout_of(&plan.layout()))?,
                rows: Vec::new().into_iter(),
            }))
        }
        Plan::Unique { keys, child } => Node::Unique {
            child: Box::new(init(cx, child)?),
            keys: sort_fns(cat, keys)?,
            prev: None,
        },
        Plan::Dummy { .. } => Node::Append {
            children: Vec::new(),
            cur: 0,
            begin: Vec::new(),
        },
        Plan::Append {
            children,
            prune,
            merge,
            aware,
            ..
        } => {
            // ExecInitPartitionExecPruning; this executor re-initializes a
            // rescanned node, so exec-time pruning happens here too
            let keep = crate::plan::partprune::append_mask(cx, prune, false)?
                .unwrap_or_else(|| vec![true; children.len()]);
            // as_first_partial_plan among the children kept
            let first_partial = match aware {
                Some(f) => keep[..*f].iter().filter(|k| **k).count(),
                None => 0,
            };
            let mut kept: Vec<&Plan> = (children.iter().zip(keep))
                .filter(|(_, k)| *k)
                .map(|(c, _)| c)
                .collect();
            // matches src/backend/executor/nodeAppend.c ExecAppend: the
            // async subplans are requested first, but the sync ones run
            // while those are pending; the async results come after.
            // ponytail: no remote work overlaps (a request starts its
            // scan when its turn comes); to overlap, send the remote
            // FETCH at the request and poll the connections.
            kept.sort_by_key(|c| crate::explain::async_child(c));
            let nsync = kept.len()
                - kept
                    .iter()
                    .filter(|c| crate::explain::async_child(c))
                    .count();
            let begin = (nsync..kept.len()).collect();
            let children = (kept.into_iter())
                .map(|c| init(cx, c))
                .collect::<Result<Vec<_>>>()?;
            if let Some(parallel::Shared::Append(st)) = cx.shared(plan) {
                Node::PAppend(Box::new(parallel::PAppend::new(
                    cx,
                    children,
                    st,
                    first_partial,
                )))
            } else if merge.is_empty() {
                Node::Append {
                    children,
                    cur: 0,
                    begin,
                }
            } else {
                Node::MergeAppend(Box::new(MergeAppend::new(
                    children,
                    sort_fns(cat, merge)?,
                    Vec::new(),
                    0,
                )))
            }
        }
        Plan::SetOp {
            op,
            all,
            keys,
            hashed,
            left,
            right,
        } => Node::SetOp(Box::new(SetOp {
            op: *op,
            all: *all,
            keys: match hashed {
                Some(_) => Vec::new(),
                None => sort_fns(cat, keys)?,
            },
            hash: match hashed {
                Some(h) => {
                    let f = |p, c: Option<Oid>| expr::collated_support(cat, p, c.unwrap_or(0));
                    Some((
                        tuplehash::Keys::new(
                            (keys.iter().zip(&h.procs))
                                .map(|(k, &(hf, eq))| {
                                    Ok((k.col, f(hf, k.collation)?, f(eq, k.collation)?))
                                })
                                .collect::<Result<_>>()?,
                        ),
                        h.nbuckets,
                    ))
                }
                None => None,
            },
            left: init(cx, left)?,
            right: init(cx, right)?,
            out: None,
        })),
        Plan::CteScan {
            cte, qual, ncols, ..
        } => Node::CteScan {
            cte: *cte,
            pos: 0,
            ncols: *ncols,
            qual: quals(qual, &layout_of(&plan.layout()))?,
        },
        Plan::WorkTableScan { wt, qual, .. } => Node::WorkTableScan {
            rows: cx.worktables.borrow()[*wt].clone(),
            pos: 0,
            qual: quals(qual, &layout_of(&plan.layout()))?,
        },
        Plan::RecursiveUnion {
            wt,
            nonrec,
            rec,
            rec_ctes,
            distinct,
        } => Node::RecursiveUnion(Box::new(RecursiveUnion {
            nonrec: Some(init(cx, nonrec)?),
            rec_plan: {
                let copy = (**rec).clone();
                if let Some(i) = &cx.instr {
                    i.alias_tree(&copy, rec);
                }
                copy
            },
            rec_key: cx.instr.as_ref().map_or(0, |i| i.resolve(rec)),
            rec_ctes: rec_ctes.clone(),
            rec: None,
            work: {
                let w = WorkTable::new(RefCell::new(tuplestore::Tuplestore::new(cx)?));
                cx.worktables.borrow_mut()[*wt] = w.clone();
                w
            },
            intermediate: tuplestore::Tuplestore::new(cx)?,
            seen: distinct.as_ref().map(|t| RowSet::new(cat, t)).transpose()?,
        })),
        Plan::ModifyTable { .. } => unreachable!("ModifyTable runs through modify::run"),
    })
}

/// Sort keys with their comparison functions.
fn sort_fns(cat: &catalog::CatalogSnapshot, keys: &[SortKey]) -> Result<Vec<(SortKey, Support)>> {
    keys.iter().map(|k| sort_fn(cat, k)).collect()
}

/// A sort key with its comparison function. varstr_cmp's check_collation_set
/// fails when two rows are compared with no collation (bttextcmp, bpcharcmp).
pub(crate) fn sort_fn(cat: &catalog::CatalogSnapshot, k: &SortKey) -> Result<(SortKey, Support)> {
    // matches src/backend/utils/sort/sortsupport.c FinishSortSupportFunction
    // (ponytail: fails at the first comparison, not when the sort starts)
    if let (0, Some((family, typ))) = (k.cmp_proc, k.opfamily) {
        let f = Support::new(move |_| {
            Err(error!(
                sqlstate::INTERNAL_ERROR,
                "missing support function %d(%u,%u) in opfamily %u", 1, typ, typ, family
            ))
        });
        return Ok((k.clone(), f));
    }
    if k.collation == Some(0) && matches!(k.cmp_proc, 360 | 1078) {
        let f = Support::new(|_| {
            Err(error!(
                sqlstate::INDETERMINATE_COLLATION,
                "could not determine which collation to use for string comparison"
            )
            .hint(
                "Use the COLLATE clause to set the collation explicitly.",
                vec![],
            ))
        });
        return Ok((
            SortKey {
                cmp_proc: 0,
                ..k.clone()
            },
            f,
        ));
    }
    // ICU collations: no abbreviated keys (they are bytewise here)
    if let Some(f) = cat.collated_builtin(k.cmp_proc, k.collation.unwrap_or(0)) {
        let k = SortKey {
            cmp_proc: 0,
            ..k.clone()
        };
        return Ok((k, f));
    }
    Ok((k.clone(), expr::sort_function(cat, k.cmp_proc, 0)?))
}

fn input<'a>(cx: &ExecCx<'a>, child: &Option<Box<Plan>>) -> Result<Input> {
    Ok(match child {
        Some(c) => Input::Child(Box::new(init(cx, c)?)),
        None => Input::Once(false),
    })
}

/// Compare two rows on sort keys (NULLs as `nulls_first` says; equal to
/// each other).
pub(crate) fn compare(
    scx: Option<&dyn types::SupportCx>,
    keys: &[(SortKey, Support)],
    a: &[Option<Datum>],
    b: &[Option<Datum>],
) -> Result<Ordering> {
    for (k, f) in keys {
        let o = match (&a[k.col], &b[k.col]) {
            (None, None) => Ordering::Equal,
            (None, _) if k.nulls_first => Ordering::Less,
            (None, _) => Ordering::Greater,
            (_, None) if k.nulls_first => Ordering::Greater,
            (_, None) => Ordering::Less,
            (Some(x), Some(y)) => {
                // The common built-in comparators inline (the result
                // their call gives; no argument clones, no call).
                let o = match k.cmp_proc {
                    351 | 1092 => x.as_i32().cmp(&y.as_i32()), // btint4cmp, date_cmp
                    // btint8cmp, timestamp_cmp, timestamptz_cmp
                    842 | 2045 | 1314 => x.as_i64().cmp(&y.as_i64()),
                    350 => x.as_i16().cmp(&y.as_i16()), // btint2cmp
                    356 => x.as_oid().cmp(&y.as_oid()), // btoidcmp
                    1769 => types::numeric_cmp(x.as_bytes(), y.as_bytes()),
                    _ => f.call_cx(scx, &[x.clone(), y.clone()])?.as_i32().cmp(&0),
                };
                if k.reverse { o.reverse() } else { o }
            }
        };
        if o != Ordering::Equal {
            return Ok(o);
        }
    }
    Ok(Ordering::Equal)
}

fn project(tlist: &[ExprState], row: &[Option<Datum>], cx: &ExecCx) -> Result<Row> {
    // Not `collect`: through `Result` it can't presize and regrows per row.
    let mut out = Vec::with_capacity(tlist.len());
    for e in tlist {
        out.push(e.eval(row, cx, None)?);
    }
    Ok(out)
}

impl<'a> Node {
    /// `ExecEndNode` for the nodes with an end callback (a foreign scan's
    /// `EndForeignScan`, which may fail: postgres_fdw closes its remote
    /// cursor), as a portal is dropped before running off its end.
    /// ponytail: walks the common pass-through nodes only (not hash/merge
    /// join, window, gather inputs: their foreign scans close on drop,
    /// errors unreported); add arms when one needs it.
    pub fn end(&mut self, cx: &ExecCx<'a>) -> Result<()> {
        match self {
            Node::ForeignScan(n) if !n.ended => {
                n.ended = true;
                n.state.end(cx)
            }
            Node::Instr(i) => i.inner.end(cx),
            Node::Result { child: Some(c), .. }
            | Node::Subquery { child: c, .. }
            | Node::Sort { child: c, .. }
            | Node::Limit { child: c, .. }
            | Node::LockRows { child: c, .. }
            | Node::Unique { child: c, .. }
            | Node::Finish(c) => c.end(cx),
            Node::IncSort(s) => s.child.end(cx),
            Node::Agg(a) => a.child.end(cx),
            Node::NestLoop(n) => n.outer.end(cx),
            Node::SetOp(s) => {
                s.left.end(cx)?;
                s.right.end(cx)
            }
            Node::Append { children, .. } => children.iter_mut().try_for_each(|c| c.end(cx)),
            Node::MergeAppend(m) => m.children.iter_mut().try_for_each(|c| c.end(cx)),
            _ => Ok(()),
        }
    }

    /// `EXEC_FLAG_REWIND`/`EXEC_FLAG_MARK` from a join's inner side: a
    /// Sort there sorts for random access (`TUPLESORT_RANDOMACCESS`).
    fn set_random_access(&mut self) {
        match self {
            Node::Instr(i) => i.inner.set_random_access(),
            Node::Sort { sort, .. } => sort.random_access = true,
            Node::Subquery { child, qual, .. } if qual.is_empty() => child.set_random_access(),
            _ => {}
        }
    }

    /// `ExecSetTupleBound`: tell Sorts below that only the first `n` rows
    /// are needed (through nodes that don't drop rows).
    fn set_bound(&mut self, n: Option<i64>) {
        match self {
            Node::Instr(i) => i.inner.set_bound(n),
            Node::Gather(g) => g.set_bound(n),
            Node::Sort { sort, .. } => sort.set_bound(n),
            Node::IncSort(s) => s.set_bound(n),
            Node::Result {
                child: Some(c),
                qual,
                ..
            }
            | Node::Subquery { child: c, qual, .. }
                if qual.is_empty() =>
            {
                c.set_bound(n)
            }
            Node::Append { children, .. } => children.iter_mut().for_each(|c| c.set_bound(n)),
            Node::MergeAppend(m) => m.children.iter_mut().for_each(|c| c.set_bound(n)),
            _ => {}
        }
    }

    /// `ExecProcNode`: the next row, or `None` at the end.
    /// The table row the scan under Result, Limit, SubqueryScan and
    /// Append nodes returned last (execCurrent.c `search_plan_tree`), for
    /// `WHERE CURRENT OF`.
    pub fn current_tid(&self) -> Option<(Oid, storage::Tid)> {
        match self {
            Node::SeqScan(s) => s.last.map(|t| (s.relid, t)),
            Node::IndexScan(n) => n.current_tid(),
            Node::TidScan(n) => n.current_tid(),
            Node::Result { child: Some(c), .. } => c.current_tid(),
            Node::Limit { child, .. }
            | Node::LockRows { child, .. }
            | Node::Subquery { child, .. } => child.current_tid(),
            Node::Append { children, cur, .. } => children.get(*cur)?.current_tid(),
            Node::Instr(i) => i.inner.current_tid(),
            Node::Gather(g) => g.local()?.current_tid(),
            _ => None,
        }
    }

    /// The rows a LockRows node under Limit and Result nodes locked last.
    pub fn locked_tids(&self) -> Vec<(Oid, Oid, storage::Tid)> {
        match self {
            Node::LockRows { last, .. } => last.clone(),
            Node::Limit { child, .. } | Node::Subquery { child, .. } => child.locked_tids(),
            Node::Result { child: Some(c), .. } => c.locked_tids(),
            Node::Instr(i) => i.inner.locked_tids(),
            Node::Gather(g) => g.local().map_or(Vec::new(), Node::locked_tids),
            _ => Vec::new(),
        }
    }

    /// Hand a row [`Self::next`] returned back once done with it: a seq
    /// scan or projection fills it again instead of allocating a new one
    /// per row (stock reuses its `TupleTableSlot`). Other nodes drop it.
    #[inline]
    /// `ExecReScan` for the nodes that can start over in place (an index
    /// scan, the usual parameterized inner side): whether it did; else the
    /// caller builds the node again.
    fn rescan(&mut self) -> bool {
        match self {
            Node::IndexScan(n) => n.rescan(),
            Node::Instr(i) => i.rescan(),
            // (ExecReScanSeqScan: table_rescan)
            Node::SeqScan(s) if s.sample.is_none() => {
                s.last = None;
                s.counted = false;
                s.scan.rescan().unwrap_or(false)
            }
            Node::BitmapHeapScan(n) => n.rescan(),
            Node::Result { child, done, .. } => {
                *done = false;
                child.as_mut().is_none_or(|c| c.rescan())
            }
            Node::Subquery { child, .. } => child.rescan(),
            Node::Agg(a) => a.rescan(),
            Node::NestLoop(n) => n.rescan(),
            _ => false,
        }
    }

    /// Leave the columns at row positions other than `keep` out of the
    /// rows this returns until [`Node::fill`] asks for them (a hash join's
    /// probe: stock's slot deforms the key columns, `slot_getattr` the
    /// rest for the rows that match): whether it does. Only a plain seq
    /// scan does.
    pub fn defer(&mut self, keep: &[usize]) -> bool {
        match self {
            Node::Instr(i) => i.inner.defer(keep),
            Node::SeqScan(s) if s.direct && s.sample.is_none() => {
                let SeqScanNode {
                    desc,
                    cols,
                    stages,
                    later,
                    ..
                } = &mut **s;
                let (_, last) = stages.last().unwrap();
                let (now, rest): (Vec<usize>, Vec<usize>) =
                    last.iter().partition(|j| keep.contains(j));
                if rest.is_empty() {
                    return false;
                }
                let need = |fill: &[usize]| {
                    let mut need = vec![false; desc.len()];
                    for &j in fill {
                        need[cols[j] as usize - 1] = true;
                    }
                    need.truncate(need.iter().rposition(|&b| b).map_or(0, |i| i + 1));
                    need
                };
                *later = Some((need(&rest), rest));
                *stages.last_mut().unwrap() = (need(&now), now);
                true
            }
            _ => false,
        }
    }

    /// Put the columns [`Node::defer`] left out into `row`, the row this
    /// returned last (its tuple is still the scan's current one).
    pub fn fill(&mut self, cx: &ExecCx<'a>, row: &mut Row) -> Result<()> {
        match self {
            Node::Instr(i) => i.inner.fill(cx, row),
            Node::SeqScan(s) if s.later.is_some() => {
                let SeqScanNode {
                    scan,
                    desc,
                    cols,
                    missing,
                    later: Some((need, fill)),
                    vals,
                    pos,
                    ..
                } = &mut **s
                else {
                    unreachable!()
                };
                let t = scan.current();
                let n = Some(&need[..]);
                t.deform_some(cx.cluster, cx.io.cat, desc, n, false, vals, Some(pos))?;
                let natts = t.natts();
                for &j in fill.iter() {
                    let i = cols[j] as usize - 1;
                    row[j] = match i >= natts {
                        true => missing[i].clone(),
                        false => std::mem::take(&mut vals[i]),
                    };
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Where a [`Node::next_probe`] test finds row position `j`: the
    /// deformed tuple's index, for a direct seq scan.
    pub fn probe_col(&self, j: usize) -> Option<usize> {
        match self {
            Node::Instr(i) => i.inner.probe_col(j),
            Node::SeqScan(s) if s.direct && s.sample.is_none() => Some(s.cols[j] as usize - 1),
            _ => None,
        }
    }

    /// Have [`Node::next_probe`] read a lone `int4` probe key, tuple
    /// column `i` ([`Node::probe_col`]), in place where it can, without a
    /// deform: whether it will. A direct seq scan without quals (they run
    /// first) does.
    pub fn probe_int4(&mut self, i: usize) -> bool {
        match self {
            Node::Instr(n) => n.inner.probe_int4(i),
            Node::SeqScan(s)
                if s.direct
                    && s.sample.is_none()
                    && s.qual.is_empty()
                    && s.desc[i].len == 4
                    && s.desc[i].byval =>
            {
                s.key4 = storage::heap::fixed_start(&s.desc, i).map(|st| (i, st));
                s.key4.is_some()
            }
            _ => false,
        }
    }

    /// [`Node::next`] leaving out the rows `keep` rejects: a seq scan
    /// tests each passing tuple's deformed values (see
    /// [`Node::probe_col`]) before it builds the row (a hash join's probe
    /// of a selective join: most outer rows find no candidate). Other
    /// nodes don't test.
    pub fn next_probe(&mut self, cx: &ExecCx<'a>, keep: &mut Keep) -> Result<Option<Row>> {
        match self {
            Node::SeqScan(_) => self.seq_next(cx, Some(keep)),
            Node::Instr(i) => i.next_probe(cx, keep),
            _ => self.next(cx),
        }
    }

    #[inline]
    pub fn recycle(&mut self, r: Row) {
        match self {
            Node::SeqScan(s) => s.spare = r,
            Node::Result { spare, .. } => *spare = r,
            Node::IndexScan(n) => n.recycle(r),
            Node::HashJoin(n) => n.recycle(r),
            Node::Instr(i) => i.inner.recycle(r),
            _ => {}
        }
    }

    /// The next row (`ExecProcNode`). Seq and index scans, the usual
    /// per-row sources, run outside [`Self::next_node`]'s big frame.
    #[inline]
    pub fn next(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        match self {
            Node::SeqScan(_) => self.seq_next(cx, None),
            Node::IndexScan(n) => n.next(cx),
            Node::Instr(i) => i.next(cx),
            _ => self.next_node(cx),
        }
    }

    #[inline(never)]
    fn seq_next(&mut self, cx: &ExecCx<'a>, mut keep: Option<&mut Keep>) -> Result<Option<Row>> {
        let Node::SeqScan(s) = self else {
            unreachable!()
        };
        let SeqScanNode {
            scan,
            relid,
            desc,
            cols,
            ret,
            missing,
            qual: q,
            stages,
            convert,
            direct,
            vals,
            later: _,
            key4,
            row,
            pos,
            returned,
            last,
            spare,
            sample,
            counted,
        } = &mut **s;
        loop {
            cx.check_cancel()?;
            if !*counted {
                *counted = true;
                cx.stat(|s, _| s.count_scan(*relid, 1));
                // heap_beginscan: a seq (or sample) scan reads it all
                storage::predicate::lock_relation(cx.xact, &scan.rel());
            }
            let ext;
            let (t, all_visible) = match sample {
                // the usual scan: its own small path (the sample
                // machinery's moves of whole tuples stay out of it)
                None => {
                    let more = scan.advance();
                    seq_stats(cx, *relid, scan, returned, !matches!(more, Ok(true)));
                    *last = None;
                    if !more? {
                        return Ok(None);
                    }
                    (scan.current(), scan.page_all_visible())
                }
                Some(s) => {
                    let next = match s.is_ext() {
                        true => Some(s.next_ext(cx, scan)),
                        false => None,
                    };
                    let more = match next {
                        None => scan.advance(),
                        Some(_) => Ok(false),
                    };
                    seq_stats(cx, *relid, scan, returned, !matches!(more, Ok(true)));
                    *last = None;
                    ext = next.transpose()?;
                    let more = more?;
                    let t = match &ext {
                        Some(t) => t.as_ref().map(|t| t.view()),
                        None => more.then(|| scan.current()),
                    };
                    if !s.is_ext() && !s.keep(cx, t.as_ref().map(|t| t.tid))? {
                        if t.is_none() {
                            return Ok(None);
                        }
                        continue;
                    }
                    let Some(t) = t else {
                        return Ok(None);
                    };
                    (t, ext.is_none() && scan.page_all_visible())
                }
            };
            let t = &t;
            // The scan outlives its borrows (a portal resumes it), so
            // visibility is checked here.
            let visible = all_visible || storage::heap::satisfies_mvcc(t, cx.snapshot, cx.xact)?;
            storage::predicate::check_conflict_out(cx.xact, visible, t)?;
            if !visible {
                continue;
            }
            returned.n += 1;
            let natts = t.natts();
            // (the key read in place: no deform for the rows without a
            // candidate, most of them)
            let mut probed = false;
            if let Some((i, start)) = *key4
                && let Some(k) = keep.as_mut()
                && let Some(v) = t.fixed_i32(i, start)
            {
                if !k(&[], Some(v))? {
                    continue;
                }
                probed = true;
            }
            if !*direct {
                if row.capacity() == 0 {
                    *row = std::mem::take(spare);
                }
                row.clear();
                row.resize(cols.len(), None);
            }
            let mut pass = true;
            pos.reset();
            for (k, (need, fill)) in stages.iter().enumerate() {
                if *direct && k > 0 && !fill.is_empty() && need.len() <= pos.walked() {
                    // (columns an earlier stage walked past: read where they start)
                    for &j in fill.iter() {
                        let i = cols[j] as usize - 1;
                        vals[i] = match i >= natts {
                            true => missing[i].clone(),
                            false => t.walked_value(cx.cluster, cx.io.cat, i, pos)?,
                        };
                    }
                } else if !fill.is_empty() {
                    let n = Some(&need[..]);
                    t.deform_some(cx.cluster, cx.io.cat, desc, n, *convert, vals, Some(pos))?;
                    if *direct {
                        // columns added after the tuple was written
                        for i in natts..need.len() {
                            if need[i] {
                                vals[i] = missing[i].clone();
                            }
                        }
                    }
                    for &j in fill.iter().filter(|_| !*direct) {
                        row[j] = match cols[j] {
                            a if a > 0 => {
                                let i = a as usize - 1;
                                if i >= natts {
                                    missing[i].clone()
                                } else {
                                    vals[i].clone()
                                }
                            }
                            -1 => Some(modify::tid_datum(t.tid)),
                            -2 => Some(Datum::from_oid(t.xmin)),
                            -3 | -5 => Some(Datum::from_oid(t.cid)),
                            -4 => Some(Datum::from_oid(t.xmax)),
                            _ => Some(Datum::from_oid(*relid)),
                        };
                    }
                }
                let r = if *direct { &vals[..] } else { &row[..] };
                if k < q.len() && !expr::qual_one(&q[k], r, cx, 1)? {
                    pass = false;
                    break;
                }
            }
            if pass {
                if let Some(k) = keep.as_mut()
                    && *direct
                    && !probed
                    && !k(vals, None)?
                {
                    continue;
                }
                *last = Some(t.tid);
                if *direct {
                    let mut out = std::mem::take(spare);
                    out.clear();
                    out.reserve(cols.len());
                    for &a in &cols[..*ret] {
                        out.push(std::mem::take(&mut vals[a as usize - 1]));
                    }
                    // (the quals' own columns stay in `vals`: the next
                    // tuple's deform drops them)
                    out.resize(cols.len(), None);
                    return Ok(Some(out));
                }
                row[*ret..].fill(None);
                return Ok(Some(std::mem::take(row)));
            }
        }
    }

    #[inline(never)]
    fn next_node(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        match self {
            Node::Result {
                tlist,
                qual: q,
                child,
                done,
                spare,
            } => loop {
                let input = match child {
                    Some(c) => match c.next(cx)? {
                        Some(r) => r,
                        None => return Ok(None),
                    },
                    None if *done => return Ok(None),
                    None => {
                        *done = true;
                        Vec::new()
                    }
                };
                if qual(q, &input, cx)? {
                    let mut out = std::mem::take(spare);
                    out.clear();
                    out.reserve(tlist.len());
                    for e in tlist.iter() {
                        // (a column, the usual entry: no call)
                        out.push(match e {
                            ExprState::Slot(i) => input[*i].clone(),
                            e => e.eval(&input, cx, None)?,
                        });
                    }
                    if let Some(c) = child {
                        c.recycle(input);
                    }
                    return Ok(Some(out));
                }
                if let Some(c) = child {
                    c.recycle(input);
                }
            },
            Node::SeqScan(_) => unreachable!(),
            Node::IndexScan(n) => n.next(cx),
            Node::BitmapHeapScan(n) => n.next(cx),
            Node::TidScan(n) => n.next(cx),
            Node::ForeignScan(n) => n.next(cx),
            Node::Values {
                rows,
                next,
                qual: q,
            } => loop {
                let Some(r) = rows.get(*next) else {
                    return Ok(None);
                };
                *next += 1;
                let row = project(r, &[], cx)?;
                if qual(q, &row, cx)? {
                    return Ok(Some(row));
                }
            },
            Node::Subquery {
                child,
                ncols,
                qual: q,
            } => loop {
                let Some(mut r) = child.next(cx)? else {
                    return Ok(None);
                };
                r.truncate(*ncols);
                if qual(q, &r, cx)? {
                    return Ok(Some(r));
                }
            },
            Node::Instr(i) => i.next(cx),
            Node::Finish(n) => match n.next(cx)? {
                None => cx.finish().map(|_| None),
                r => Ok(r),
            },
            Node::Gather(g) => g.next(cx),
            Node::Stream(s) => s.next(cx),
            Node::PAppend(a) => a.next(cx),
            Node::NestLoop(n) => n.next(cx),
            Node::HashJoin(n) => n.next(cx),
            Node::MergeJoin(n) => n.next(cx),
            Node::ProjectSet(p) => loop {
                if p.cur.is_none() {
                    let Some(input) = p.input.next(cx)? else {
                        return Ok(None);
                    };
                    if !qual(&p.qual, &input, cx)? {
                        continue;
                    }
                    let rows = p
                        .srfs
                        .iter()
                        .map(|s| Ok(s.start(&input, cx)?.fuse()))
                        .collect::<Result<_>>()?;
                    p.cur = Some(SetRun {
                        widths: vec![1; p.srfs.len()],
                        input,
                        rows,
                    });
                }
                cx.check_cancel()?;
                match p.cur.as_mut().unwrap().step()? {
                    Some(r) => return Ok(Some(r)),
                    None => p.cur = None,
                }
            },
            Node::FunctionScan(f) => loop {
                if f.cur.is_none() {
                    let Some(input) = f.input.next(cx)? else {
                        return Ok(None);
                    };
                    let mut rows = Vec::with_capacity(f.calls.len());
                    for (i, (c, _)) in f.calls.iter().enumerate() {
                        let it: funcs::Rows = match c {
                            FromCall::Set(s) => {
                                // ExecMakeTableFunctionResult: every call's
                                // rows into its own tuplestore first
                                let hit =
                                    f.fixed[i].and_then(|k| cx.fn_cache.borrow().get(&k).cloned());
                                let store = match hit {
                                    Some(t) => t,
                                    None => {
                                        let mut t = tuplestore::Tuplestore::new(cx)?;
                                        for r in s.start(&input, cx)? {
                                            cx.check_cancel()?;
                                            t.put(r?)?;
                                        }
                                        let t = Rc::new(RefCell::new(t));
                                        if let Some(k) = f.fixed[i] {
                                            cx.fn_cache.borrow_mut().insert(k, t.clone());
                                        }
                                        t
                                    }
                                };
                                Box::new(
                                    (0..).map_while(move |i| store.borrow_mut().get(i).transpose()),
                                )
                            }
                            FromCall::Value(e, expected) => {
                                let v = e.eval(&input, cx, None)?;
                                let r = match expected {
                                    Some(x) => record::split_result(&cx.io, v, Some(x))?,
                                    None => vec![v],
                                };
                                Box::new(std::iter::once(Ok(r)))
                            }
                            FromCall::Enr(name) => {
                                let rows = (cx.io.env)
                                    .and_then(|e| e.session.enr(name))
                                    .ok_or_else(|| {
                                        error!(
                                            sqlstate::UNDEFINED_TABLE,
                                            "relation \"%s\" does not exist", name
                                        )
                                    })?;
                                Box::new((0..rows.len()).map(move |i| Ok(rows[i].clone())))
                            }
                        };
                        rows.push(it.fuse());
                    }
                    f.cur = Some(SetRun {
                        widths: f.calls.iter().map(|c| c.1).collect(),
                        input,
                        rows,
                    });
                    if let Some(o) = &mut f.ordinality {
                        *o = 0;
                    }
                }
                cx.check_cancel()?;
                match f.cur.as_mut().unwrap().step()? {
                    Some(mut r) => {
                        if let Some(o) = &mut f.ordinality {
                            *o += 1;
                            r.push(Some(Datum::from_i64(*o)));
                        }
                        if qual(&f.qual, &r, cx)? {
                            return Ok(Some(r));
                        }
                    }
                    None => f.cur = None,
                }
            },
            Node::TableFuncScan(t) => loop {
                if let Some(r) = t.rows.next() {
                    if qual(&t.qual, &r, cx)? {
                        return Ok(Some(r));
                    }
                    continue;
                }
                let Some(input) = t.input.next(cx)? else {
                    return Ok(None);
                };
                t.rows = t.state.rows(&input, cx)?.into_iter();
            },
            Node::Agg(a) => a.next(cx),
            Node::Window(w) => w.next(cx),
            Node::Unique { child, keys, prev } => loop {
                let Some(r) = child.next(cx)? else {
                    return Ok(None);
                };
                if let Some(p) = prev
                    && compare(Some(cx), keys, p, &r)? == Ordering::Equal
                {
                    continue;
                }
                *prev = Some(r.clone());
                return Ok(Some(r));
            },
            Node::Append {
                children,
                cur,
                begin,
            } => loop {
                // ExecAsyncRequest's instrumentation of a request still
                // pending
                for i in begin.drain(..) {
                    if let Node::Instr(n) = &mut children[i] {
                        n.start(cx);
                    }
                }
                let Some(c) = children.get_mut(*cur) else {
                    return Ok(None);
                };
                match c.next(cx)? {
                    Some(r) => return Ok(Some(r)),
                    None => *cur += 1,
                }
            },
            Node::MergeAppend(m) => m.next(cx),
            Node::SetOp(s) => s.next(cx),
            Node::CteScan {
                cte,
                pos,
                ncols,
                qual: q,
            } => loop {
                let Some(mut r) = cx.cte_row(*cte, *pos)? else {
                    return Ok(None);
                };
                *pos += 1;
                // (as Node::Subquery: a join above places the next
                // relation's columns right after ours; nodeCtescan.c
                // projects the scan tuple to the scan's own columns)
                r.truncate(*ncols);
                if qual(q, &r, cx)? {
                    return Ok(Some(r));
                }
            },
            Node::WorkTableScan { rows, pos, qual: q } => loop {
                let Some(r) = rows.borrow_mut().get(*pos)? else {
                    return Ok(None);
                };
                *pos += 1;
                if qual(q, &r, cx)? {
                    return Ok(Some(r));
                }
            },
            Node::RecursiveUnion(u) => u.next(cx),
            Node::IncSort(s) => s.next(cx),
            Node::Sort {
                child,
                sort,
                started,
                exprs,
                width,
            } => {
                if !*started {
                    *started = true;
                    while let Some(mut r) = child.next(cx)? {
                        for e in exprs.iter() {
                            let v = e.eval(&r[..*width], cx, None)?;
                            r.push(v);
                        }
                        sort.put(Some(cx), r)?;
                    }
                    sort.perform(Some(cx))?;
                    let (method, disk, kb) = sort.stats();
                    cx.instr(|i| {
                        i.extra = instr::Extra::Sort {
                            method,
                            space_type: if disk { "Disk" } else { "Memory" },
                            kb,
                        }
                    });
                }
                let mut r = sort.next(Some(cx))?;
                if let Some(r) = &mut r
                    && !exprs.is_empty()
                {
                    r.truncate(*width);
                }
                Ok(r)
            }
            Node::LockRows {
                child,
                marks,
                copies,
                last,
                plan,
            } => 'row: loop {
                let Some(mut row) = child.next(cx)? else {
                    break Ok(None);
                };
                let mut locked = Vec::new();
                let mut traversed = false;
                for (m, loc, name) in marks.iter() {
                    // an inheritance parent: lock in the row's member
                    let member;
                    let (rel, loc, name) = match (loc, m.tableoid) {
                        (Some(l), _) => (m.relid, *l, name.as_str()),
                        (None, Some(c)) => {
                            let Some(d) = &row[c] else {
                                return Err(error!(sqlstate::INTERNAL_ERROR, "tableoid is NULL"));
                            };
                            let r = d.as_oid();
                            // a foreign member's mark is ROW_MARK_COPY
                            // (select_rowmark_type): nothing to lock
                            if cx.io.cat.rel(r).is_some_and(|c| c.relkind == b'f') {
                                let tid = row[m.col].as_ref().map(|d| d.as_bytes());
                                let tid = tid.map_or((u32::MAX, 0), types::tid::tid_parts);
                                locked.push((m.relid, r, tid));
                                continue;
                            }
                            member = cx.io.cat.rel(r).map(|c| c.relname.clone());
                            let n = member.as_deref().unwrap_or_default();
                            (r, cx.io.cat.locator(cx.cluster, r)?, n)
                        }
                        (None, None) => unreachable!(),
                    };
                    let Some(tid) = lock_row(cx, m, loc, name, &row)? else {
                        continue 'row;
                    };
                    if let Some(d) = row[m.col].as_ref() {
                        traversed |= types::tid::tid_parts(d.as_bytes()) != tid;
                    }
                    locked.push((m.relid, rel, tid));
                }
                if traversed {
                    // EvalPlanQual: the row again from the locked versions.
                    // ponytail: an inheritance parent's members are found
                    // by table, not by their range table entries (unknown
                    // here), so a self-join of such a tree may misread.
                    let mut map = EpqScans::default();
                    for ((m, ..), l) in marks.iter().zip(&locked) {
                        if m.tableoid.is_some() {
                            for r in cx.io.cat.find_all_inheritors(m.relid) {
                                map.by_rel.insert(r, (r == l.1).then_some(l.2));
                            }
                        } else {
                            map.by_rti.insert(m.rti, Some(l.2));
                        }
                    }
                    for &(r, c, copy) in copies.iter() {
                        if copy {
                            map.by_copy.insert(r, row[c].clone());
                        } else {
                            let tid = |d: &Datum| types::tid::tid_parts(d.as_bytes());
                            map.by_rti.insert(r, row[c].as_ref().map(tid));
                        }
                    }
                    let saved = cx.epq.scans.replace(Some(map));
                    let r = init(cx, plan).and_then(|mut n| n.next(cx));
                    cx.epq.scans.replace(saved);
                    match r? {
                        Some(r) => row = r,
                        None => continue 'row,
                    }
                }
                *last = locked;
                break Ok(Some(row));
            },
            Node::Limit {
                child,
                offset,
                count,
                left,
                ties,
                last,
                done,
            } => {
                if left.is_none() {
                    let eval = |e: &Option<Box<ExprState>>| -> Result<Option<i64>> {
                        Ok(match e {
                            Some(e) => e.eval(&[], cx, None)?.map(|d| d.as_i64()),
                            None => None,
                        })
                    };
                    let off = eval(offset)?.unwrap_or(0);
                    if off < 0 {
                        return Err(error!(
                            sqlstate::INVALID_ROW_COUNT_IN_RESULT_OFFSET_CLAUSE,
                            "OFFSET must not be negative"
                        ));
                    }
                    let cnt = eval(count)?;
                    if cnt.is_some_and(|c| c < 0) {
                        return Err(error!(
                            sqlstate::INVALID_ROW_COUNT_IN_LIMIT_CLAUSE,
                            "LIMIT must not be negative"
                        ));
                    }
                    *left = Some(cnt);
                    // compute_tuples_needed
                    // (WITH TIES can't say how many rows it needs)
                    if ties.is_empty() {
                        child.set_bound(cnt.and_then(|c| c.checked_add(off)));
                    }
                    if cnt != Some(0) {
                        for _ in 0..off {
                            if child.next(cx)?.is_none() {
                                break;
                            }
                        }
                    }
                }
                let l = left.as_mut().unwrap();
                if *l == Some(0) {
                    // nodeLimit.c LIMIT_WINDOWEND_TIES: rows equal to the last
                    if ties.is_empty() || *done || last.is_none() {
                        return Ok(None);
                    }
                    if let Some(r) = child.next(cx)?
                        && compare(Some(cx), ties, last.as_ref().unwrap(), &r)? == Ordering::Equal
                    {
                        return Ok(Some(r));
                    }
                    *done = true;
                    return Ok(None);
                }
                if let Some(n) = l {
                    *n -= 1;
                }
                let r = child.next(cx)?;
                if !ties.is_empty() && *l == Some(0) {
                    *last = r.clone();
                }
                Ok(r)
            }
        }
    }
}

// matches src/backend/executor/nodeMergeAppend.c ExecMergeAppend and
// src/common/binaryheap.c (the same heap moves, so rows that compare equal
// come out in stock's order)
impl MergeAppend {
    pub(super) fn new(
        children: Vec<Node>,
        keys: Vec<(SortKey, Support)>,
        exprs: Vec<ExprState>,
        width: usize,
    ) -> MergeAppend {
        MergeAppend {
            slots: vec![None; children.len()],
            children,
            keys,
            heap: Vec::new(),
            initialized: false,
            exprs,
            width,
        }
    }

    fn next(&mut self, cx: &ExecCx<'_>) -> Result<Option<Row>> {
        if !self.initialized {
            for i in 0..self.children.len() {
                self.slots[i] = self.fetch(i, cx)?;
                if self.slots[i].is_some() {
                    self.heap.push(i);
                }
            }
            // binaryheap_build
            if self.heap.len() > 1 {
                for i in (0..=(self.heap.len() - 2) / 2).rev() {
                    self.sift_down(i, cx)?;
                }
            }
            self.initialized = true;
        } else if let Some(&i) = self.heap.first() {
            self.slots[i] = self.fetch(i, cx)?;
            if self.slots[i].is_some() {
                // binaryheap_replace_first
                if self.heap.len() > 1 {
                    self.sift_down(0, cx)?;
                }
            } else {
                // binaryheap_remove_first
                let last = self.heap.pop().unwrap();
                if !self.heap.is_empty() {
                    self.heap[0] = last;
                    self.sift_down(0, cx)?;
                }
            }
        }
        let mut r = self.heap.first().and_then(|&i| self.slots[i].clone());
        if let Some(r) = &mut r
            && !self.exprs.is_empty()
        {
            r.truncate(self.width);
        }
        Ok(r)
    }

    /// Child `i`'s next row, with the computed keys after its columns.
    fn fetch(&mut self, i: usize, cx: &ExecCx<'_>) -> Result<Option<Row>> {
        let mut r = self.children[i].next(cx)?;
        if let Some(r) = &mut r {
            for e in &self.exprs {
                let v = e.eval(&r[..self.width], cx, None)?;
                r.push(v);
            }
        }
        Ok(r)
    }

    /// `heap_compare_slots`: inverted, so the heap's largest is the
    /// smallest row.
    fn cmp(&self, a: usize, b: usize, cx: &ExecCx) -> Result<Ordering> {
        let (Some(x), Some(y)) = (&self.slots[a], &self.slots[b]) else {
            unreachable!("merge append heap member without a row")
        };
        Ok(compare(Some(cx), &self.keys, x, y)?.reverse())
    }

    fn sift_down(&mut self, mut off: usize, cx: &ExecCx) -> Result<()> {
        let val = self.heap[off];
        let n = self.heap.len();
        loop {
            let (left, right) = (2 * off + 1, 2 * off + 2);
            let mut swap = left;
            if right < n && self.cmp(self.heap[left], self.heap[right], cx)? == Ordering::Less {
                swap = right;
            }
            if left >= n || self.cmp(val, self.heap[swap], cx)? != Ordering::Less {
                break;
            }
            self.heap[off] = self.heap[swap];
            off = swap;
        }
        self.heap[off] = val;
        Ok(())
    }
}

impl<'a> SetOp {
    /// The number of copies of a group's row to return
    /// (`set_output_count`).
    fn output_count(&self, nl: usize, nr: usize) -> usize {
        match (self.op, self.all) {
            (SetOpKind::Intersect, false) => usize::from(nl > 0 && nr > 0),
            (SetOpKind::Intersect, true) => nl.min(nr),
            (_, false) => usize::from(nl > 0 && nr == 0),
            (_, true) => nl.saturating_sub(nr),
        }
    }

    /// `setop_fill_hash_table` + `setop_retrieve_hash_table`: the left
    /// input's groups with their counts on both sides, in table order.
    fn hashed(&mut self, cx: &ExecCx<'a>) -> Result<Vec<Row>> {
        let (keys, nbuckets) = self.hash.as_ref().unwrap();
        let mut table = tuplehash::SimpleHash::new(*nbuckets);
        let mut groups: Vec<(Row, usize, usize)> = Vec::new();
        while let Some(r) = self.left.next(cx)? {
            cx.check_cancel()?;
            let h = keys.hash(&r)?;
            let (g, found) = table.insert(h, groups.len(), |g| keys.equal(&groups[g].0, &r))?;
            if !found {
                groups.push((r, 0, 0));
            }
            groups[g].1 += 1;
        }
        if !groups.is_empty() {
            while let Some(r) = self.right.next(cx)? {
                cx.check_cancel()?;
                let h = keys.hash(&r)?;
                if let Some(g) = table.lookup(h, |g| keys.equal(&groups[g].0, &r))? {
                    groups[g].2 += 1;
                }
            }
        }
        let mut out = Vec::new();
        for g in table.order() {
            let (row, nl, nr) = &groups[g];
            out.extend(std::iter::repeat_n(
                row.clone(),
                self.output_count(*nl, *nr),
            ));
        }
        Ok(out)
    }

    fn next(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        if self.out.is_none() && self.hash.is_some() {
            self.out = Some(self.hashed(cx)?.into_iter());
        }
        if self.out.is_none() {
            let mut sides = [Vec::new(), Vec::new()];
            for (side, node) in sides.iter_mut().zip([&mut self.left, &mut self.right]) {
                while let Some(r) = node.next(cx)? {
                    cx.check_cancel()?;
                    side.push(r);
                }
            }
            // The planner sorted both inputs on `keys`.
            let [l, r] = sides;
            let mut out = Vec::new();
            let (mut i, mut j) = (0, 0);
            while i < l.len() {
                // The next group of the left side; skip smaller right rows.
                while j < r.len() && compare(Some(cx), &self.keys, &r[j], &l[i])? == Ordering::Less
                {
                    j += 1;
                }
                let mut nl = 1;
                while i + nl < l.len()
                    && compare(Some(cx), &self.keys, &l[i], &l[i + nl])? == Ordering::Equal
                {
                    nl += 1;
                }
                let mut nr = 0;
                while j + nr < r.len()
                    && compare(Some(cx), &self.keys, &l[i], &r[j + nr])? == Ordering::Equal
                {
                    nr += 1;
                }
                let n = self.output_count(nl, nr);
                out.extend(std::iter::repeat_n(l[i].clone(), n));
                i += nl;
                j += nr;
            }
            self.out = Some(out.into_iter());
        }
        Ok(self.out.as_mut().unwrap().next())
    }
}

impl<'a> RecursiveUnion {
    fn next(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        loop {
            let r = if let Some(n) = &mut self.nonrec {
                match n.next(cx)? {
                    Some(r) => r,
                    None => {
                        self.nonrec = None;
                        continue;
                    }
                }
            } else {
                if self.rec.is_none() {
                    if self.intermediate.len() == 0 {
                        return Ok(None);
                    }
                    // the intermediate table becomes the working table,
                    // the old one (cleared) the next intermediate table
                    let mut w = self.work.borrow_mut();
                    w.clear();
                    std::mem::swap(&mut *w, &mut self.intermediate);
                    drop(w);
                    // WITH queries inside the recursive term read the new
                    // working table.
                    cx.reset_ctes(self.rec_ctes.clone());
                    if let Some(i) = &cx.instr {
                        i.alias_root(&self.rec_plan, self.rec_key);
                    }
                    self.rec = Some(init(cx, &self.rec_plan)?);
                }
                cx.check_cancel()?;
                match self.rec.as_mut().unwrap().next(cx)? {
                    Some(r) => r,
                    None => {
                        self.rec = None;
                        continue;
                    }
                }
            };
            if let Some(seen) = &mut self.seen
                && !seen.insert(&r)?
            {
                continue;
            }
            self.intermediate.put(r.clone())?;
            if cx.instr.is_some() {
                // show_recursive_union_info: the larger one's type, the sum
                let (wd, wb) = self.work.borrow_mut().stats();
                let (id, ib) = self.intermediate.stats();
                cx.instr(|i| {
                    i.extra = instr::Extra::Storage {
                        disk: if wb > ib { wd } else { id },
                        bytes: wb + ib,
                    }
                });
            }
            return Ok(Some(r));
        }
    }
}

impl<'a> NestLoop {
    /// `ExecReScanNestLoop` (a SubPlan's next run): the outer side starts
    /// over, and the inner side with it: a parameterized one at the next
    /// outer row as usual, an unparameterized one read again (its rows may
    /// depend on the SubPlan's parameters: no chgParam to tell). Not with
    /// a Memoize inner side (its cache would need purging).
    fn rescan(&mut self) -> bool {
        if self.memo.is_some() || !self.outer.rescan() {
            return false;
        }
        if self.inner_plan.is_some() {
            if let Some(n) = self.stream.take() {
                self.rescan = Some(n);
            }
        } else {
            let mut n = self.lazy.take().or_else(|| self.read.take());
            if !n.as_mut().is_some_and(|n| n.rescan()) {
                return false;
            }
            self.lazy = n;
        }
        // (ExecReScanMaterial: a new tuplestore)
        self.inner.restart();
        self.inner_matched.clear();
        self.cur = None;
        self.cur_matched = false;
        self.pos = 0;
        self.tail = None;
        true
    }

    /// Done with the current outer row's inner side: keep it to start over
    /// in place for the next one where that is allowed (see `rescan`).
    fn end_stream(&mut self, cx: &ExecCx<'a>) {
        if let Some(n) = self.stream.take()
            && cx.epq.scans.borrow().is_none()
        {
            self.rescan = Some(n);
        }
    }

    fn load(&mut self, n: &mut Node, cx: &ExecCx<'a>) -> Result<()> {
        while let Some(r) = n.next(cx)? {
            self.push_inner(r, cx)?;
        }
        self.note_storage(cx);
        Ok(())
    }

    /// Keep an inner row (`tuplestore_puttupleslot` of a Material).
    fn push_inner(&mut self, r: Row, cx: &ExecCx<'a>) -> Result<()> {
        self.inner.put(r)?;
        self.inner_matched.push(false);
        self.note_storage(cx);
        Ok(())
    }

    /// A Material inner's Storage line: its tuplestore exists from its
    /// first execution on, rows or not (`show_material_info`).
    fn note_storage(&mut self, cx: &ExecCx<'a>) {
        if self.material
            && let Some(i) = &cx.instr
        {
            let (disk, bytes) = self.inner.stats();
            i.with(self.inner_key, |i| {
                i.extra = instr::Extra::Storage { disk, bytes }
            });
        }
    }

    fn next(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        let right_side = matches!(self.jointype, JoinType::Right | JoinType::Full);
        let left_side = matches!(
            self.jointype,
            JoinType::Left | JoinType::Full | JoinType::Anti
        );
        loop {
            if self.tail.is_some()
                && let Some(mut n) = self.lazy.take()
            {
                self.load(&mut n, cx)?;
                self.read = Some(n);
            }
            if let Some(i) = &mut self.tail {
                while *i < self.inner.len() {
                    let j = *i;
                    *i += 1;
                    if !self.inner_matched[j] {
                        let mut row = vec![None; self.outer_width];
                        row.extend(self.inner.get(j)?.unwrap());
                        if qual_n(&self.qual, &row, cx, 2)? {
                            return Ok(Some(row));
                        }
                    }
                }
                return Ok(None);
            }
            if self.cur.is_none() {
                match self.outer.next(cx)? {
                    Some(r) => {
                        if let Some(p) = &self.inner_plan {
                            // nestloop params: run the LATERAL side for this row.
                            for (id, e) in &self.params {
                                let v = e.eval(&r, cx, None)?;
                                cx.params.borrow_mut()[*id] = v;
                                cx.param_gen.set(cx.param_gen.get() + 1);
                            }
                            // ExecReScanCteScan: WITH queries reading them
                            // start over (their chgParam)
                            for (c, ps) in cx.cte_params.iter().enumerate() {
                                if self.params.iter().any(|(id, _)| ps.contains(id)) {
                                    cx.reset_ctes(c..c + 1);
                                }
                            }
                            if let (Some((keys, floats, cache)), Plan::Memoize { child, .. }) =
                                (&mut self.memo, p)
                            {
                                // ExecMemoize: the cached rows, else the child's
                                let mut key = (keys.iter())
                                    .map(|k| k.eval(&r, cx, None))
                                    .collect::<Result<Vec<_>>>()?;
                                memoize::normalize(&mut key, floats);
                                // (a miss runs the child: its blocks are the
                                // Memoize node's too, as ExecProcNodeInstr counts)
                                let b0 = (cx.instr.as_ref())
                                    .filter(|i| i.buffers)
                                    .map(|_| cx.usage());
                                self.inner =
                                    tuplestore::Tuplestore::in_memory(match cache.lookup(&key) {
                                        Some(rows) => rows,
                                        None => {
                                            let mut n = init(cx, child)?;
                                            let mut rows = Vec::new();
                                            while let Some(ir) = n.next(cx)? {
                                                rows.push(ir);
                                                if self.single_row {
                                                    break;
                                                }
                                            }
                                            cache.insert(key, rows.clone());
                                            rows
                                        }
                                    });
                                if let Some(i) = &cx.instr {
                                    let st = &cache.stats;
                                    let b1 = b0.map(|_| cx.usage());
                                    i.with(self.inner_key, |i| {
                                        if let (Some(b0), Some(b1)) = (b0, b1) {
                                            i.blocks.0 += b1[0] - b0[0];
                                            i.blocks.1 += b1[1] - b0[1];
                                            i.temp.0 += b1[2] - b0[2];
                                            i.temp.1 += b1[3] - b0[3];
                                        }
                                        i.nloops += 1.0;
                                        i.ntuples += self.inner.len() as f64;
                                        i.extra = instr::Extra::Memoize {
                                            hits: st.hits,
                                            misses: st.misses,
                                            evictions: st.evictions,
                                            overflows: st.overflows,
                                            peak_bytes: st.mem_peak,
                                        };
                                    });
                                }
                            } else {
                                if let Some(i) = &cx.instr {
                                    i.alias_root(p, self.inner_key);
                                }
                                // ExecReScan of the inner plan where it can (not
                                // under EvalPlanQual, which swaps scans per init)
                                let plain = cx.epq.scans.borrow().is_none();
                                let reuse = self.rescan.take().filter(|_| plain);
                                let mut n = match reuse {
                                    Some(mut n) => match n.rescan() {
                                        true => n,
                                        false => init(cx, p)?,
                                    },
                                    None => init(cx, p)?,
                                };
                                self.inner.clear();
                                if right_side {
                                    while let Some(ir) = n.next(cx)? {
                                        self.inner.put(ir)?;
                                    }
                                    if plain {
                                        self.rescan = Some(n);
                                    }
                                } else {
                                    self.stream = Some(n);
                                }
                            }
                            self.inner_matched = vec![false; self.inner.len()];
                        }
                        self.cur = Some(r);
                        self.cur_matched = false;
                        self.pos = 0;
                    }
                    None if right_side => {
                        self.tail = Some(0);
                        continue;
                    }
                    None => return Ok(None),
                }
            }
            // nodeNestloop.c single_match
            let single = self.jointype == JoinType::Semi || self.single_row;
            while let Some(n) = &mut self.stream {
                let Some(mut ir) = n.next(cx)? else {
                    self.end_stream(cx);
                    break;
                };
                cx.check_cancel()?;
                let cur = self.cur.as_ref().unwrap();
                let mut row = Vec::with_capacity(cur.len() + ir.len());
                row.extend_from_slice(cur);
                row.append(&mut ir);
                n.recycle(ir);
                if qual_n(&self.joinqual, &row, cx, 1)? {
                    self.cur_matched = true;
                    if self.jointype == JoinType::Anti {
                        self.end_stream(cx);
                        break;
                    }
                    if single {
                        self.end_stream(cx);
                    }
                    if qual_n(&self.qual, &row, cx, 2)? {
                        return Ok(Some(row));
                    }
                }
            }
            loop {
                // the first pass reads the inner side as it goes, as
                // stock's rescanned inner (a Material) does
                if self.pos == self.inner.len()
                    && let Some(n) = &mut self.lazy
                {
                    match n.next(cx)? {
                        Some(r) => self.push_inner(r, cx)?,
                        None => {
                            self.read = self.lazy.take();
                            self.note_storage(cx);
                        }
                    }
                }
                if self.pos >= self.inner.len() {
                    break;
                }
                cx.check_cancel()?;
                let j = self.pos;
                self.pos += 1;
                let cur = self.cur.as_ref().unwrap();
                let mut row = Vec::with_capacity(cur.len() + self.inner_width);
                row.extend_from_slice(cur);
                self.inner.append_to(j, &mut row)?;
                if qual_n(&self.joinqual, &row, cx, 1)? {
                    self.cur_matched = true;
                    self.inner_matched[j] = true;
                    // matches nodeNestloop.c ExecNestLoop: anti joins drop a
                    // matched outer row, semi joins stop at the first match.
                    match self.jointype {
                        JoinType::Anti => break,
                        _ if single => self.pos = usize::MAX,
                        _ => {}
                    }
                    if qual_n(&self.qual, &row, cx, 2)? {
                        return Ok(Some(row));
                    }
                }
            }
            self.end_stream(cx);
            let outer = self.cur.take().unwrap();
            if left_side && !self.cur_matched {
                let mut row = outer;
                row.extend(std::iter::repeat_n(None, self.inner_width));
                if qual_n(&self.qual, &row, cx, 2)? {
                    return Ok(Some(row));
                }
            }
        }
    }
}

/// A user support function (btree comparison written in SQL or PL/pgSQL)
/// runs as an ordinary function call (matches
/// src/backend/utils/sort/sortsupport.c comparison_shim).
impl types::SupportCx for ExecCx<'_> {
    fn call_proc(&self, proc: Oid, a: &[Datum]) -> Result<Datum> {
        let cat = self.io.cat;
        let cached = self.procs.borrow().get(&proc).cloned();
        let node = match cached {
            Some(n) => n,
            None => {
                let p = cat.proc(proc).ok_or_else(|| {
                    error!(
                        sqlstate::INTERNAL_ERROR,
                        "cache lookup failed for function %u", proc
                    )
                })?;
                let args = (p.proargtypes.iter().enumerate())
                    .map(|(i, &t)| {
                        crate::nodes::Expr::Param(crate::nodes::Param {
                            paramkind: crate::nodes::ParamKind::Extern,
                            paramid: i + 1,
                            paramtype: t,
                            paramtypmod: -1,
                            paramcollid: 0,
                            location: crate::nodes::Loc(-1),
                        })
                    })
                    .collect();
                let f = crate::nodes::Expr::Func(crate::nodes::FuncExpr {
                    funcid: proc,
                    funcresulttype: p.prorettype,
                    funcretset: false,
                    funcvariadic: false,
                    funcformat: parser::ast::CoercionForm::ExplicitCall,
                    funccollid: 0,
                    inputcollid: 0,
                    args,
                    location: crate::nodes::Loc(-1),
                    syn: Default::default(),
                });
                let n = Rc::new(expr::compile(cat, &f, &expr::Layout::new())?);
                self.procs.borrow_mut().insert(proc, n.clone());
                n
            }
        };
        let Some(spi) = crate::spi::Spi::from_exec(self, false) else {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "function %u cannot be called here", proc
            ));
        };
        let params = a.iter().cloned().map(Some).collect();
        spi.eval(cat, &node, params)?
            .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "function %u returned NULL", proc))
    }
}

/// A seq scan's statistics of the blocks read (after a page change, or at
/// the end) and the tuples pruned.
#[inline(always)]
fn seq_stats(
    cx: &ExecCx,
    relid: Oid,
    scan: &mut storage::heap::HeapScan,
    returned: &mut Returned,
    end: bool,
) {
    let (h, r) = scan.take_blocks();
    if h + r > 0 || end {
        let n = std::mem::take(&mut returned.n);
        cx.stat(|s, _| {
            s.count_blocks(relid, h, r);
            s.count_returned(relid, n)
        });
    }
    let pruned = scan.take_pruned();
    if pruned > 0 {
        cx.stat(|s, _| s.count_pruned(relid, pruned));
    }
}

#[cfg(test)]
mod tests {
    use super::{ExprState, scan_stages};
    use storage::heap::Attr;

    /// Columns int4, numeric, int4, bpchar (lineitem's shape): a qual on
    /// column 4 deforms only that; the by-value column 1 the row returns
    /// comes along with the first stage only when the quals read the row
    /// (a direct scan reads it after the quals, where the walk put it).
    #[test]
    fn byval_columns_wait_in_direct_scans() {
        let a = |len: i16, byval| Attr {
            name: String::new(),
            typid: 0,
            len,
            byval,
            align: b'i',
            storage: b'p',
        };
        let desc = [a(4, true), a(-1, false), a(4, true), a(-1, false)];
        let cols = [1, 2, 4];
        // direct: the qual reads attno - 1; else row position 2
        let direct = scan_stages(&cols, &desc, &[ExprState::Slot(3)], false, true);
        assert_eq!(direct[0], (vec![false, false, false, true], vec![2]));
        assert_eq!(direct[1], (vec![true, true], vec![0, 1]));
        let rows = scan_stages(&cols, &desc, &[ExprState::Slot(2)], false, false);
        assert_eq!(rows[0], (vec![true, false, false, true], vec![0, 2]));
        assert_eq!(rows[1], (vec![false, true], vec![1]));
    }
}
