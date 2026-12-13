//! Portals and SQL cursors: DECLARE, FETCH/MOVE and CLOSE
//! (commands/portalcmds.c), running a portal's query a few rows at a time
//! (tcop/pquery.c `PortalRunSelect`, `DoPortalRunFetch`) and the cursors'
//! life with the transaction (utils/mmgr/portalmem.c).
//!
//! A [`Portal`] keeps its executor ([`exec::Node`] owns its scans) between
//! calls; the extended protocol's Execute with a row limit resumes it the
//! same way FETCH does. Moving backward reads rows kept as they came: a
//! SCROLL portal keeps every row it read in a tuplestore spilling past
//! `work_mem` (stock rescans backward, or puts a Material on top when the
//! plan can't), a NO SCROLL one none. WITH HOLD cursors run to the end at
//! commit into the same store (`PersistHoldablePortal`'s `holdStore`).

use crate::exec::tuplestore::Tuplestore;
use crate::exec::{self, ExecCx, ExecState, Node, expr::Row};
use crate::utility::UtilityResult;
use crate::{Prepared, QueryCtx, Session};
use errors::{PgError, Result, error, sqlstate};
use parser::ast::{
    CURSOR_OPT_ASENSITIVE, CURSOR_OPT_BINARY, CURSOR_OPT_HOLD, CURSOR_OPT_INSENSITIVE,
    CURSOR_OPT_NO_SCROLL, CURSOR_OPT_SCROLL, ClosePortalStmt, DeclareCursorStmt, FETCH_ALL,
    FetchDirection, FetchStmt, RawStmt, Stmt,
};
use std::rc::Rc;
use storage::{Oid, Snapshot, Tid, Transaction};
use types::Datum;

/// Where rows go: text values and the WARNINGs raised since the last row.
pub type Sink<'s> = &'s mut dyn FnMut(Vec<Option<String>>, Vec<PgError>) -> Result<()>;

/// Where rows go as values (procedural code's FETCH; text sinks wrap it).
type RowSink<'s> = &'s mut dyn FnMut(&ExecCx, Row, Vec<PgError>) -> Result<()>;

/// The table row a scan returned, for `WHERE CURRENT OF`.
type CurTid = Option<(Oid, Tid)>;

/// A started query whose rows come out a few at a time (`PortalData` of
/// a `PORTAL_ONE_SELECT` portal).
pub struct Portal {
    prepared: Rc<Prepared>,
    /// The snapshot it runs with (`queryDesc->snapshot`).
    snapshot: Snapshot,
    xact_snapshot: bool,
    /// `CURSOR_OPT_*`, with SCROLL or NO SCROLL decided.
    pub options: i32,
    /// The executor, while it may return more rows.
    node: Option<Node>,
    state: ExecState,
    /// Rows read and kept, each with its [`CurTid`] (see [`put_row`]):
    /// all of them (SCROLL), or those not returned yet (NO SCROLL, after
    /// WITH HOLD ran it to the end; trimmed as they are).
    store: Tuplestore,
    /// Rows before the store's row 0.
    skip: usize,
    /// The executor's position: 0 before the first row, k on row k,
    /// one past the last after running off the end.
    cur: usize,
    cur_tid: CurTid,
    /// The rows FOR UPDATE/SHARE locked for the current row.
    cur_locked: Vec<(Oid, Oid, Tid)>,
    at_start: bool,
    at_end: bool,
    /// `portalPos`.
    pos: u64,
}

fn no_backward() -> PgError {
    error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "cursor can only scan forward"
    )
    .hint(
        "Declare it with SCROLL option to enable backward scan.",
        vec![],
    )
}

impl Portal {
    /// `PortalStart`: check permissions, start the executor with the
    /// current snapshot. `ext` are the values of `$n`.
    pub fn start(
        ctx: &QueryCtx,
        p: Rc<Prepared>,
        ext: Vec<Option<Datum>>,
        options: i32,
    ) -> Result<Portal> {
        crate::aclchk::check(ctx, &p.perms)?;
        let mut state = ExecState::default();
        let (node, store) = {
            let mut cx = crate::exec_cx(&p, ctx);
            cx.ext_params = ext;
            let mut store = Tuplestore::new(&cx)?;
            // PORTAL_ONE_RETURNING: run to completion, keep the rows
            let node = if let crate::nodes::Plan::ModifyTable { .. } = p.plan.plan {
                let (_, rows) = exec::modify::run(&cx, &p.plan.plan)?;
                for r in rows {
                    put_row(&mut store, r, None)?;
                }
                None
            } else {
                Some(exec::init(&cx, &p.plan.plan)?)
            };
            cx.swap_state(&mut state);
            (node, store)
        };
        Ok(Portal {
            prepared: p,
            snapshot: ctx.snapshot.clone(),
            xact_snapshot: ctx.xact_snapshot,
            options,
            node,
            state,
            store,
            skip: 0,
            cur: 0,
            cur_tid: None,
            cur_locked: Vec::new(),
            at_start: true,
            at_end: false,
            pos: 0,
        })
    }

    fn scroll(&self) -> bool {
        self.options & CURSOR_OPT_SCROLL != 0
    }

    /// The query's result columns.
    pub fn columns(&self) -> Option<&[crate::Column]> {
        self.prepared.columns()
    }

    /// Whether it ran off the end (`atEnd`).
    pub fn at_end(&self) -> bool {
        self.at_end
    }

    /// Run `f` with an executor context for this portal in `ctx`.
    fn with_cx<R>(
        &mut self,
        ctx: &QueryCtx,
        f: impl FnOnce(&mut Self, &ExecCx) -> Result<R>,
    ) -> Result<R> {
        let p = self.prepared.clone();
        let snap = self.snapshot.clone();
        let mut cx = crate::exec_cx(&p, ctx);
        cx.snapshot = &snap;
        cx.xact_snapshot = self.xact_snapshot;
        cx.swap_state(&mut self.state);
        let r = f(self, &cx);
        cx.swap_state(&mut self.state);
        r
    }

    /// Row `k` (1-based) if kept.
    fn stored(&mut self, k: usize) -> Result<Option<(Row, CurTid)>> {
        if k <= self.skip {
            return Ok(None);
        }
        Ok(self.store.get(k - self.skip - 1)?.map(get_row))
    }

    fn forward_row(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
        let k = self.cur + 1;
        let kept = self.stored(k)?;
        if !self.scroll() && kept.is_some() {
            // (NO SCROLL: a row returned is never read again)
            self.store.trim(k - self.skip);
        }
        if let Some((r, t)) = kept {
            self.cur = k;
            self.cur_tid = t;
            return Ok(Some(r));
        }
        let Some(node) = self.node.as_mut() else {
            self.cur = self.skip + self.store.len() + 1;
            self.cur_tid = None;
            return Ok(None);
        };
        cx.check_cancel()?;
        let r = node.next(cx)?;
        self.cur = k;
        let Some(r) = r else {
            self.node = None;
            self.cur_tid = None;
            return Ok(None);
        };
        let t = self.node.as_ref().and_then(Node::current_tid);
        self.cur_tid = t;
        self.cur_locked = self.node.as_ref().map_or_else(Vec::new, Node::locked_tids);
        if self.scroll() {
            put_row(&mut self.store, r.clone(), t)?;
        } else {
            self.skip += 1;
        }
        Ok(Some(r))
    }

    fn backward_row(&mut self) -> Result<Option<Row>> {
        self.cur = self.cur.saturating_sub(1);
        let (r, t) = self.stored(self.cur)?.unzip();
        self.cur_tid = t.flatten();
        if r.is_none() {
            self.cur = 0;
        }
        Ok(r)
    }

    /// `ExecutorRun` in a direction: up to `count` rows (0 = all) to
    /// `sink` (none: skip them).
    fn exec_run(
        &mut self,
        ctx: &QueryCtx,
        forward: bool,
        count: u64,
        mut sink: Option<RowSink>,
    ) -> Result<u64> {
        self.with_cx(ctx, |this, cx| {
            let p = this.prepared.clone();
            let mut n = 0;
            while count == 0 || n < count {
                let r = if forward {
                    this.forward_row(cx)?
                } else {
                    this.backward_row()?
                };
                let Some(r) = r else { break };
                n += 1;
                if let Some(s) = &mut sink {
                    let mut notes = p.take_notices();
                    notes.extend(cx.notices.take());
                    s(cx, r, notes)?;
                }
            }
            Ok(n)
        })
    }

    /// `PortalRunSelect`: up to `count` rows (`FETCH_ALL`: all) forward
    /// or backward to `sink` as text; returns how many.
    pub fn run_select(
        &mut self,
        ctx: &QueryCtx,
        forward: bool,
        count: i64,
        sink: Option<Sink>,
    ) -> Result<u64> {
        match sink {
            None => self.select(ctx, forward, count, None),
            Some(s) => {
                let p = self.prepared.clone();
                let cols = p.columns().unwrap_or_default();
                let mut text = |cx: &ExecCx, r, n| s(crate::output_row(&cx.io, cols, r)?, n);
                self.select(ctx, forward, count, Some(&mut text))
            }
        }
    }

    /// [`Self::run_select`] with rows as values.
    fn select(
        &mut self,
        ctx: &QueryCtx,
        forward: bool,
        count: i64,
        sink: Option<RowSink>,
    ) -> Result<u64> {
        let all = count == FETCH_ALL;
        let want = if all { 0 } else { count.max(0) as u64 };
        if forward {
            if self.at_end || count <= 0 {
                return Ok(0);
            }
            let n = self.exec_run(ctx, true, want, sink)?;
            if n > 0 {
                self.at_start = false;
            }
            if all || n < want {
                self.at_end = true;
            }
            self.pos += n;
            Ok(n)
        } else {
            if self.options & CURSOR_OPT_NO_SCROLL != 0 {
                return Err(no_backward());
            }
            if self.at_start || count <= 0 {
                return Ok(0);
            }
            let n = self.exec_run(ctx, false, want, sink)?;
            if n > 0 && self.at_end {
                self.at_end = false;
                self.pos += 1;
            }
            if all || n < want {
                self.at_start = true;
                self.pos = 0;
            } else {
                self.pos -= n;
            }
            Ok(n)
        }
    }

    /// `DoPortalRewind`.
    fn rewind(&mut self) -> Result<()> {
        if self.at_start && !self.at_end {
            return Ok(());
        }
        if self.options & CURSOR_OPT_NO_SCROLL != 0 {
            return Err(no_backward());
        }
        self.cur = 0;
        self.cur_tid = None;
        self.at_start = true;
        self.at_end = false;
        self.pos = 0;
        Ok(())
    }

    /// `DoPortalRunFetch`: FETCH (rows to `sink`) or MOVE (`sink` none).
    fn fetch(
        &mut self,
        ctx: &QueryCtx,
        dir: FetchDirection,
        mut count: i64,
        sink: Option<RowSink>,
    ) -> Result<u64> {
        use FetchDirection::*;
        let mut forward = match dir {
            Forward | Backward => {
                let f = dir == Forward;
                if count < 0 {
                    count = -count;
                    !f
                } else {
                    f
                }
            }
            Absolute => {
                if count > 0 {
                    if (count - 1) as u64 <= self.pos / 2 || self.pos >= i64::MAX as u64 {
                        self.rewind()?;
                        if count > 1 {
                            self.select(ctx, true, count - 1, None)?;
                        }
                    } else {
                        let pos = self.pos as i64 + self.at_end as i64;
                        if count <= pos {
                            self.select(ctx, false, pos - count + 1, None)?;
                        } else if count > pos + 1 {
                            self.select(ctx, true, count - pos - 1, None)?;
                        }
                    }
                    return self.select(ctx, true, 1, sink);
                } else if count < 0 {
                    self.select(ctx, true, FETCH_ALL, None)?;
                    if count < -1 {
                        self.select(ctx, false, -count - 1, None)?;
                    }
                    return self.select(ctx, false, 1, sink);
                }
                self.rewind()?;
                return self.select(ctx, true, 0, sink);
            }
            Relative => {
                if count > 0 {
                    if count > 1 {
                        self.select(ctx, true, count - 1, None)?;
                    }
                    return self.select(ctx, true, 1, sink);
                } else if count < 0 {
                    if count < -1 {
                        self.select(ctx, false, -count - 1, None)?;
                    }
                    return self.select(ctx, false, 1, sink);
                }
                true
            }
        };
        if count == 0 {
            let on_row = !self.at_start && !self.at_end;
            if sink.is_none() {
                return Ok(on_row as u64);
            }
            if on_row {
                // re-fetch the current row: back one, then forward one
                self.select(ctx, false, 1, None)?;
                count = 1;
                forward = true;
            }
        }
        if !forward && count == FETCH_ALL && sink.is_none() {
            let mut n = self.pos;
            if n > 0 && !self.at_end {
                n -= 1;
            }
            self.rewind()?;
            return Ok(n);
        }
        self.select(ctx, forward, count, sink)
    }

    /// `PersistHoldablePortal`: run the query to its end, keeping the
    /// rows, so the portal outlives the transaction.
    fn persist(&mut self, ctx: &QueryCtx) -> Result<()> {
        if self.node.is_none() {
            return Ok(());
        }
        self.with_cx(ctx, |this, cx| {
            while let Some(r) = this.node.as_mut().unwrap().next(cx)? {
                cx.check_cancel()?;
                put_row(&mut this.store, r, None)?;
            }
            this.node = None;
            Ok(())
        })
    }
}

/// Keep `r` with its table row: one more column, the table's OID, block
/// and offset (10 bytes), or NULL.
fn put_row(store: &mut Tuplestore, mut r: Row, t: CurTid) -> Result<()> {
    r.push(t.map(|(oid, (blk, off))| {
        let mut b = [0; 10];
        b[..4].copy_from_slice(&oid.to_le_bytes());
        b[4..8].copy_from_slice(&blk.to_le_bytes());
        b[8..].copy_from_slice(&off.to_le_bytes());
        Datum::from_bytes(b.to_vec())
    }));
    store.put(r)
}

/// A row [`put_row`] kept.
fn get_row(mut r: Row) -> (Row, CurTid) {
    let t = r.pop().flatten().map(|d| {
        let b = d.as_bytes();
        let u = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        (u(0), (u(4), u16::from_le_bytes([b[8], b[9]])))
    });
    (r, t)
}

/// A SQL cursor: a visible portal with a name.
pub(crate) struct Cursor {
    portal: Portal,
    /// The query string it was declared in (`sourceText`).
    source: String,
    /// `creation_time`: the declaring statement's start.
    created: i64,
    /// [`Session::xact_gen`] and subtransaction it was declared in.
    xact_gen: u64,
    subid: storage::SubTransactionId,
    /// WITH HOLD, run to its end at commit: no executor any more.
    held: bool,
    /// Failed while running (`PORTAL_FAILED`): FETCH refuses it.
    failed: bool,
    /// FOR UPDATE/SHARE: the tables it locks, once per reference
    /// (`es_rowmarks`).
    locks: Option<Vec<Oid>>,
    /// `portalPinned`: a procedural language's loop iterates it
    /// ([`pin`]); held at COMMIT/ROLLBACK ([`hold_pinned`]).
    pinned: bool,
}

/// Forget the cursors of ended transactions and rolled-back
/// subtransactions (`AtCleanup_Portals`, `AtSubCleanup_Portals`), done
/// lazily on the next look. Held ones stay, failed or not.
fn prune(session: &Session, x: &Transaction) {
    let g = session.xact_gen.get();
    session
        .cursors
        .borrow_mut()
        .retain(|_, c| c.held || c.xact_gen == g && x.subid_live(c.subid));
}

/// Whether a cursor of the running transaction may still read with its
/// snapshot (a registered snapshot: `SnapshotResetXmin` keeps the xmin).
pub fn cursors_hold_snapshot(session: &Session) -> bool {
    let g = session.xact_gen.get();
    (session.cursors.borrow().values()).any(|c| !c.held && c.xact_gen == g)
}

/// Drop the cursors of ended transactions and rolled-back
/// subtransactions now, letting go of their buffer pins (the resource
/// owner release of `AbortTransaction`/`AbortSubTransaction`); run before
/// each statement.
pub fn drop_dead_cursors(ctx: &QueryCtx) {
    prune(ctx.session, ctx.xact);
}

/// Whether an open cursor's executor holds `relid` open (its portal's
/// `rd_refcnt` share, for `CheckTableNotInUse`).
pub(crate) fn holds(ctx: &QueryCtx, relid: Oid) -> bool {
    prune(ctx.session, ctx.xact);
    (ctx.session.cursors.borrow().values()).any(|c| !c.held && c.portal.state.holds(relid))
}

/// Whether an open cursor of the running transaction may still read from
/// a Sort (its tuplesort's "Caller tuples" context stays alive,
/// tuplesort.c `tuplesort_begin_common`).
pub(crate) fn sort_alive(session: &Session) -> bool {
    fn has_sort(p: &crate::nodes::Plan) -> bool {
        matches!(p, crate::nodes::Plan::Sort { .. })
            || crate::explain::plan_children(p).into_iter().any(has_sort)
    }
    let g = session.xact_gen.get();
    (session.cursors.borrow().values()).any(|c| {
        !c.held
            && c.xact_gen == g
            && c.portal.node.is_some()
            && has_sort(&c.portal.prepared.plan.plan)
    })
}

/// Whether a SQL cursor named `name` is open (`GetPortalByName`), for
/// protocol portals sharing its name space.
pub fn cursor_exists(ctx: &QueryCtx, name: &str) -> bool {
    prune(ctx.session, ctx.xact);
    ctx.session.cursors.borrow().contains_key(name)
}

fn does_not_exist(name: &str) -> PgError {
    error!(
        sqlstate::UNDEFINED_CURSOR,
        "cursor \"%s\" does not exist", name
    )
}

fn done(tag: &str) -> UtilityResult {
    UtilityResult {
        tag: tag.into(),
        catalog: None,
        notices: Vec::new(),
        rows: None,
    }
}

/// Whether [`run`] handles `stmt`.
pub fn handles(stmt: &Stmt) -> bool {
    matches!(
        stmt,
        Stmt::DeclareCursor(_) | Stmt::Fetch(_) | Stmt::ClosePortal(_)
    )
}

/// DECLARE, FETCH/MOVE (text rows) or CLOSE.
pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    match stmt {
        Stmt::DeclareCursor(d) => declare(sql, d, ctx),
        Stmt::Fetch(f) => fetch(f, ctx).map(|r| r.0),
        Stmt::ClosePortal(c) => close(c, ctx),
        _ => unreachable!(),
    }
}

/// `ExecSupportsBackwardScan`.
pub(crate) fn supports_backward(p: &crate::nodes::Plan) -> bool {
    use crate::nodes::Plan::*;
    match p {
        Result { child, .. } => child.as_deref().is_some_and(supports_backward),
        Append { children, .. } => children.iter().all(supports_backward),
        SubqueryScan { child, .. } | Limit { child, .. } | LockRows { child, .. } => {
            supports_backward(child)
        }
        // btree can scan backward
        SeqScan { .. }
        | IndexScan { .. }
        | TidScan { .. }
        | FunctionScan { .. }
        | ValuesScan { .. } => true,
        CteScan { .. } | Material { .. } | Sort { .. } => true,
        _ => false,
    }
}

/// `PerformCursorOpen` (with `transformDeclareCursorStmt`'s checks). The
/// caller checked the transaction block (`RequireTransactionBlock`).
pub fn declare(sql: &str, d: &DeclareCursorStmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    // a protocol portal's parameters (DECLARE .. WHERE x = $1 through Parse/Bind)
    let Some((types, vals)) = ctx.session.call_params.take() else {
        return declare_with(sql, d, ctx, None, Vec::new());
    };
    let pp = crate::analyze::ParseParams {
        types: std::cell::RefCell::new(types),
        variable: false,
    };
    declare_with(sql, d, ctx, Some(&pp), vals)
}

/// Parse of DECLARE CURSOR: the types of the `$n` of its query
/// (`transformDeclareCursorStmt` analyzes it with the Parse's parameters).
pub fn declare_param_types(
    sql: &str,
    d: &DeclareCursorStmt,
    ctx: &QueryCtx,
    given: &[Oid],
) -> Result<Vec<Oid>> {
    let raw = RawStmt {
        stmt: (*d.query).clone(),
        stmt_location: 0,
        stmt_len: 0,
    };
    crate::prepare_for_bind_params(sql, &raw, ctx, given).map(|(_, t)| t)
}

/// DECLARE CURSOR in a function body: `$n` are resolved by `hooks` and
/// take their values from `ext`, which the portal keeps.
pub(crate) fn declare_with(
    sql: &str,
    d: &DeclareCursorStmt,
    ctx: &QueryCtx,
    hooks: Option<&dyn crate::analyze::ParamHooks>,
    ext: Vec<Option<Datum>>,
) -> Result<UtilityResult> {
    let both = |a, b| {
        error!(
            sqlstate::INVALID_CURSOR_DEFINITION,
            "cannot specify both %s and %s", a, b
        )
    };
    let opts = d.options;
    // matches src/backend/commands/portalcmds.c PerformCursorOpen
    if opts & CURSOR_OPT_HOLD != 0 && ctx.session.in_security_restricted() {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "cannot create a cursor WITH HOLD within security-restricted operation"
        ));
    }
    if opts & CURSOR_OPT_SCROLL != 0 && opts & CURSOR_OPT_NO_SCROLL != 0 {
        return Err(both("SCROLL", "NO SCROLL"));
    }
    if opts & CURSOR_OPT_ASENSITIVE != 0 && opts & CURSOR_OPT_INSENSITIVE != 0 {
        return Err(both("ASENSITIVE", "INSENSITIVE"));
    }
    let raw = RawStmt {
        stmt: (*d.query).clone(),
        stmt_location: 0,
        stmt_len: 0,
    };
    ctx.session
        .planning_cursor
        .set(opts & parser::ast::CURSOR_OPT_FAST_PLAN != 0);
    let p = crate::prepare_full(sql, &raw, ctx, false, None, None, hooks);
    ctx.session.planning_cursor.set(false);
    let p = p?;
    // ExecutorStart_hook .. ExecutorEnd_hook
    // ponytail: both at DECLARE (stock ends at the portal's drop), so
    // hooks see no rows or time of its FETCHes
    if let Some(w) = crate::modules::executor_start(ctx, &p, &[])? {
        crate::modules::executor_end(ctx, &p, &[], w, None, 0)?;
    }
    let locking = match &raw.stmt {
        Stmt::Select(s) if !s.locking_clause.is_empty() => Some(&s.locking_clause[..]),
        _ => None,
    };
    let lock = locking.map(|l| l[0].strength);
    if let Some(l) = lock {
        let lcs = crate::analyze::setop::lcs_as_string(l);
        if opts & CURSOR_OPT_HOLD != 0 {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "DECLARE CURSOR WITH HOLD ... %s is not supported", lcs
            )
            .detail("Holdable cursors must be READ ONLY.", vec![]));
        }
        if opts & CURSOR_OPT_SCROLL != 0 {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "DECLARE SCROLL CURSOR ... %s is not supported", lcs
            )
            .detail("Scrollable cursors must be READ ONLY.", vec![]));
        }
        if opts & CURSOR_OPT_INSENSITIVE != 0 {
            return Err(error!(
                sqlstate::INVALID_CURSOR_DEFINITION,
                "DECLARE INSENSITIVE CURSOR ... %s is not valid", lcs
            )
            .detail("Insensitive cursors must be READ ONLY.", vec![]));
        }
    }
    if d.portalname.is_empty() {
        return Err(error!(
            sqlstate::INVALID_CURSOR_NAME,
            "invalid cursor name: must not be empty"
        ));
    }
    prune(ctx.session, ctx.xact);
    if ctx.session.cursors.borrow().contains_key(&d.portalname) {
        return Err(error!(
            sqlstate::DUPLICATE_CURSOR,
            "cursor \"%s\" already exists",
            d.portalname.as_str()
        ));
    }
    let mut options = opts;
    if opts & (CURSOR_OPT_SCROLL | CURSOR_OPT_NO_SCROLL) == 0 {
        options |= if lock.is_none() && supports_backward(&p.plan.plan) {
            CURSOR_OPT_SCROLL
        } else {
            CURSOR_OPT_NO_SCROLL
        };
    }
    let locks = locking.map(|l| locked_rels(&p.query, l));
    let mut notices = p.take_notices();
    let portal = Portal::start(ctx, Rc::new(p), ext, options)?;
    notices.extend(portal.prepared.take_notices());
    ctx.session.cursors.borrow_mut().insert(
        d.portalname.clone(),
        Cursor {
            portal,
            source: sql.into(),
            created: ctx.dt.stmt_start,
            xact_gen: ctx.session.xact_gen.get(),
            subid: ctx.xact.subid(),
            held: false,
            failed: false,
            locks,
            pinned: false,
        },
    );
    let mut r = done("DECLARE CURSOR");
    r.notices = notices;
    Ok(r)
}

/// The tables FOR UPDATE/SHARE `l` locks in `q`'s FROM list: all of
/// them, or those named after OF (`transformLockingClause`).
fn locked_rels(q: &crate::nodes::Query, l: &[parser::ast::LockingClause]) -> Vec<Oid> {
    let all = l.iter().any(|c| c.locked_rels.is_empty());
    q.rtable
        .iter()
        .filter_map(|r| match r.kind {
            crate::nodes::RteKind::Relation { relid, .. } => Some((relid, &r.eref.aliasname)),
            _ => None,
        })
        .filter(|(_, n)| {
            all || l
                .iter()
                .any(|c| c.locked_rels.iter().any(|rv| &rv.relname == *n))
        })
        .map(|(r, _)| r)
        .collect()
}

/// Whether a scan of `relid` is reachable through Result, Limit,
/// SubqueryScan and Append nodes, once (execCurrent.c `search_plan_tree`).
fn search_plan(p: &crate::nodes::Plan, relid: Oid) -> bool {
    use crate::nodes::Plan::*;
    match p {
        SeqScan { relid: r, .. }
        | IndexScan { relid: r, .. }
        | BitmapHeapScan { relid: r, .. }
        | TidScan { relid: r, .. } => *r == relid,
        Append { children, .. } => children.iter().filter(|c| search_plan(c, relid)).count() == 1,
        Result { child: Some(c), .. } => search_plan(c, relid),
        Limit { child, .. } | LockRows { child, .. } | SubqueryScan { child, .. } => {
            search_plan(child, relid)
        }
        _ => false,
    }
}

fn tid_of(d: &Datum) -> Tid {
    let b = d.as_bytes();
    let hi = u16::from_le_bytes([b[0], b[1]]) as u32;
    let lo = u16::from_le_bytes([b[2], b[3]]) as u32;
    ((hi << 16) | lo, u16::from_le_bytes([b[4], b[5]]))
}

/// `execCurrentOf` (`WHERE CURRENT OF`): arguments cursor name, target
/// table, the row's ctid and tableoid; true for the row the cursor is on.
pub(crate) fn current_of(cx: &exec::funcs::FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let arg = |i: usize| a[i].as_ref().unwrap();
    let name = String::from_utf8_lossy(arg(0).as_bytes()).into_owned();
    let row = (arg(3).as_oid(), tid_of(arg(2)));
    // matches execExprInterp.c ExecEvalCurrentOfExpr: a foreign table's
    // scan checks it, not a TID scan
    if cx.io.cat.rel(row.0).is_some_and(|r| r.relkind == b'f') {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "WHERE CURRENT OF is not supported for this table type"
        ));
    }
    let cur = current_of_tid(cx.io, &name, arg(1).as_oid())?;
    Ok(Some(Datum::from_bool(cur == Some(row))))
}

/// The row of table `relid` cursor `name` is on (`execCurrentOf`'s tid), if
/// the cursor is a simple scan of it, or `None` for no usable row.
pub(crate) fn current_of_tid(
    io: &exec::typeio::IoCx,
    name: &str,
    relid: Oid,
) -> Result<Option<(Oid, Tid)>> {
    let env = io.env.ok_or_else(|| does_not_exist(name))?;
    prune(env.session, env.xact);
    let map = env.session.cursors.borrow();
    let c = map.get(name).ok_or_else(|| does_not_exist(name))?;
    let table = io.cat.rel(relid).map_or("", |r| r.relname.as_str());
    let n = name;
    if c.held {
        return Err(error!(
            sqlstate::INVALID_CURSOR_STATE,
            "cursor \"%s\" is held from a previous transaction", n
        ));
    }
    match &c.locks {
        Some(l) => match l.iter().filter(|&&r| r == relid).count() {
            0 => {
                return Err(error!(
                    sqlstate::INVALID_CURSOR_STATE,
                    "cursor \"%s\" does not have a FOR UPDATE/SHARE reference to table \"%s\"",
                    n,
                    table
                ));
            }
            1 => {}
            _ => {
                return Err(error!(
                    sqlstate::INVALID_CURSOR_STATE,
                    "cursor \"%s\" has multiple FOR UPDATE/SHARE references to table \"%s\"",
                    n,
                    table
                ));
            }
        },
        None if !search_plan(&c.portal.prepared.plan.plan, relid) => {
            return Err(error!(
                sqlstate::INVALID_CURSOR_STATE,
                "cursor \"%s\" is not a simply updatable scan of table \"%s\"", n, table
            ));
        }
        None => {}
    }
    if c.portal.at_start || c.portal.at_end {
        return Err(error!(
            sqlstate::INVALID_CURSOR_STATE,
            "cursor \"%s\" is not positioned on a row", n
        ));
    }
    let cur = match c.portal.cur_locked.iter().find(|(m, ..)| *m == relid) {
        Some(&(_, r, t)) => Some((r, t)),
        None => c.portal.cur_tid,
    };
    let Some((rel, tid)) = cur else {
        return Ok(None);
    };
    let loc = io.cat.locator(env.xact.cluster(), rel)?;
    let tid = latest_tid(env.xact, loc, tid)?;
    Ok(Some((rel, tid)))
}

/// `heap_get_latest_tid`: the newest version of the row at `tid` along
/// its update chain, skipping versions of rolled-back writes.
// ponytail: "stands" (ours or committed) instead of the statement
// snapshot's visibility; enough for the cursor's own transaction.
fn latest_tid(x: &Transaction, rel: storage::RelFileLocator, mut tid: Tid) -> Result<Tid> {
    const HEAP_XMAX_LOCK_ONLY: u16 = 0x0080;
    const HEAP_XMAX_INVALID: u16 = 0x0800;
    let mut found = tid;
    let mut prior = None;
    while let Some(t) = storage::heapam::read_tuple(x.cluster(), rel, tid)? {
        if prior.is_some_and(|p| p != t.xmin) || !crate::xid_stands(x, t.xmin) {
            break;
        }
        found = tid;
        if t.infomask & (HEAP_XMAX_INVALID | HEAP_XMAX_LOCK_ONLY) != 0 || t.ctid == t.tid {
            break;
        }
        prior = Some(t.xmax);
        tid = t.ctid;
    }
    Ok(found)
}

/// Take cursor `name` out of the session's map while it runs.
fn take(ctx: &QueryCtx, name: &str) -> Result<Cursor> {
    prune(ctx.session, ctx.xact);
    ctx.session
        .cursors
        .borrow_mut()
        .remove(name)
        .ok_or_else(|| does_not_exist(name))
}

/// Run `f` on cursor `name`, out of the session's map meanwhile; a
/// failure marks it failed (`PORTAL_FAILED`), which it can't be run in.
fn with_cursor<R>(
    ctx: &QueryCtx,
    name: &str,
    f: impl FnOnce(&mut Cursor) -> Result<R>,
) -> Result<R> {
    let mut c = take(ctx, name)?;
    let r = if c.failed {
        Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "portal \"%s\" cannot be run", name
        ))
    } else {
        // A composite datum failing its version check while the row is
        // output leaves a held cursor usable (checked against stock: FETCH
        // works again after the transaction rolls back), other errors
        // fail the portal.
        let mismatch = |r: &Result<R>| {
            r.as_ref()
                .err()
                .is_some_and(|e| e.code == sqlstate::DATUM_VERSION_MISMATCH)
        };
        let pos = (c.held && c.portal.scroll()).then(|| {
            let p = &c.portal;
            (p.cur, p.cur_tid, p.at_start, p.at_end, p.pos)
        });
        let r = f(&mut c);
        if let (Some(p), true) = (pos, mismatch(&r)) {
            // the stored result is read again from where it was
            (c.portal.cur, c.portal.cur_tid) = (p.0, p.1);
            (c.portal.at_start, c.portal.at_end, c.portal.pos) = (p.2, p.3, p.4);
        }
        c.failed |= r.is_err() && !(c.held && mismatch(&r));
        r
    };
    ctx.session.cursors.borrow_mut().insert(name.into(), c);
    r
}

/// `PerformPortalFetch`: the result and whether the cursor is BINARY.
pub fn fetch(f: &FetchStmt, ctx: &QueryCtx) -> Result<(UtilityResult, bool)> {
    let mut rows = Vec::new();
    let mut notices = Vec::new();
    let (n, cols, binary) = with_cursor(ctx, &f.portalname, |c| {
        let p = c.portal.prepared.clone();
        let cols = p.columns().unwrap_or_default();
        let mut sink = |cx: &ExecCx, r, n: Vec<PgError>| {
            rows.push(crate::output_row(&cx.io, cols, r)?);
            notices.extend(n);
            Ok(())
        };
        let sink = (!f.ismove).then_some(&mut sink as RowSink);
        let n = c.portal.fetch(ctx, f.direction, f.how_many, sink)?;
        let binary = c.portal.options & CURSOR_OPT_BINARY != 0;
        Ok((n, p.columns().map(<[_]>::to_vec), binary))
    })?;
    let mut res = done(&format!("{} {n}", if f.ismove { "MOVE" } else { "FETCH" }));
    res.notices = notices;
    if !f.ismove {
        res.rows = cols.map(|c| (c, rows));
    }
    Ok((res, binary))
}

/// `SPI_cursor_open`: start `p` as cursor `name` with `$n` values `ext`
/// (`CreatePortal` checked the name is free). `source`: its query text.
pub(crate) fn spi_open(
    ctx: &QueryCtx,
    name: &str,
    p: crate::Prepared,
    ext: Vec<Option<Datum>>,
    mut options: i32,
    source: &str,
) -> Result<()> {
    // matches src/backend/executor/spi.c SPI_cursor_open_internal
    let marks = &p.query.row_marks;
    if options & (CURSOR_OPT_SCROLL | CURSOR_OPT_NO_SCROLL) == 0 {
        options |= if marks.is_empty() && supports_backward(&p.plan.plan) {
            CURSOR_OPT_SCROLL
        } else {
            CURSOR_OPT_NO_SCROLL
        };
    }
    if options & CURSOR_OPT_SCROLL != 0 && !marks.is_empty() {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "DECLARE SCROLL CURSOR ... FOR UPDATE/SHARE is not supported"
        )
        .detail("Scrollable cursors must be READ ONLY.", vec![]));
    }
    let locks = (!marks.is_empty()).then(|| {
        (marks.iter())
            .filter_map(|m| match p.query.rtable[m.rti - 1].kind {
                crate::nodes::RteKind::Relation { relid, .. } => Some(relid),
                _ => None,
            })
            .collect()
    });
    let portal = Portal::start(ctx, Rc::new(p), ext, options)?;
    ctx.session.cursors.borrow_mut().insert(
        name.into(),
        Cursor {
            portal,
            source: source.into(),
            created: ctx.dt.stmt_start,
            xact_gen: ctx.session.xact_gen.get(),
            subid: ctx.xact.subid(),
            held: false,
            failed: false,
            locks,
            pinned: false,
        },
    );
    Ok(())
}

/// `SPI_scroll_cursor_fetch` / `SPI_scroll_cursor_move`: the columns,
/// the rows as values (none for MOVE) and how many passed.
pub(crate) fn spi_fetch(
    ctx: &QueryCtx,
    name: &str,
    dir: FetchDirection,
    count: i64,
    is_move: bool,
) -> Result<(Vec<crate::spi::SpiColumn>, Vec<Row>, u64)> {
    with_cursor(ctx, name, |c| {
        let cols = crate::spi::columns_of(&c.portal.prepared.query).unwrap_or_default();
        let ncols = cols.len();
        let mut rows = Vec::new();
        let mut sink = |_: &ExecCx, mut r: Row, n: Vec<PgError>| {
            r.truncate(ncols);
            rows.push(r);
            ctx.session.notices.borrow_mut().extend(n);
            Ok(())
        };
        let sink = (!is_move).then_some(&mut sink as RowSink);
        let n = c.portal.fetch(ctx, dir, count, sink)?;
        Ok((cols, rows, n))
    })
}

/// `HoldPinnedPortals` for cursor `name` (a procedure's cursor loop
/// ending the transaction): run it to its end so it outlives it.
pub(crate) fn hold(ctx: &QueryCtx, name: &str) -> Result<()> {
    with_cursor(ctx, name, |c| {
        if !c.held {
            c.portal.persist(ctx)?;
            c.portal.options |= CURSOR_OPT_HOLD;
            c.held = true;
        }
        Ok(())
    })
}

/// `PinPortal` / `UnpinPortal` of cursor `name`.
pub(crate) fn pin(ctx: &QueryCtx, name: &str, pin: bool) -> Result<()> {
    prune(ctx.session, ctx.xact);
    let mut map = ctx.session.cursors.borrow_mut();
    let c = map.get_mut(name).ok_or_else(|| does_not_exist(name))?;
    c.pinned = pin;
    Ok(())
}

/// `HoldPinnedPortals`: before a procedure's COMMIT or ROLLBACK, the
/// pinned cursors run to their end so they outlive the transaction.
// matches src/backend/utils/mmgr/portalmem.c HoldPinnedPortals
pub(crate) fn hold_pinned(ctx: &QueryCtx) -> Result<()> {
    prune(ctx.session, ctx.xact);
    let names: Vec<String> = (ctx.session.cursors.borrow().iter())
        .filter(|(_, c)| c.pinned && !c.held)
        .map(|(n, _)| n.clone())
        .collect();
    for n in names {
        // ponytail: a SELECT with a data-modifying WITH passes (stock's
        // PORTAL_ONE_MOD_WITH refuses it)
        let dml = (ctx.session.cursors.borrow().get(&n))
            .is_some_and(|c| c.portal.prepared.query.command_type != crate::nodes::CmdType::Select);
        if dml {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot perform transaction commands inside a cursor loop that is not read-only"
            ));
        }
        hold(ctx, &n)?;
    }
    Ok(())
}

/// FETCH's result columns (`UtilityTupleDescriptor`): the cursor's, none
/// for MOVE or a cursor that doesn't exist.
pub fn fetch_columns(f: &FetchStmt, ctx: &QueryCtx) -> Option<Vec<crate::Column>> {
    if f.ismove {
        return None;
    }
    prune(ctx.session, ctx.xact);
    let map = ctx.session.cursors.borrow();
    map.get(&f.portalname)?.portal.columns().map(<[_]>::to_vec)
}

/// `PerformPortalClose`.
pub fn close(c: &ClosePortalStmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    prune(ctx.session, ctx.xact);
    let mut map = ctx.session.cursors.borrow_mut();
    match &c.portalname {
        None => {
            map.clear();
            Ok(done("CLOSE CURSOR ALL"))
        }
        Some(n) => {
            // matches portalmem.c PortalDrop
            if ctx.session.setting_up.borrow().contains(n) {
                return Err(error!(
                    sqlstate::INVALID_CURSOR_STATE,
                    "cannot drop portal \"%s\" while it is being set up", n
                ));
            }
            if map.get(n).is_some_and(|c| c.pinned) {
                return Err(error!(
                    sqlstate::INVALID_CURSOR_STATE,
                    "cannot drop pinned portal \"%s\"", n
                ));
            }
            let mut c = map.remove(n).ok_or_else(|| does_not_exist(n))?;
            drop(map);
            // PortalCleanup: ExecutorEnd (a foreign scan's end may fail)
            if c.portal.node.is_some() {
                c.portal
                    .with_cx(ctx, |p, cx| p.node.as_mut().map_or(Ok(()), |n| n.end(cx)))?;
            }
            Ok(done("CLOSE CURSOR"))
        }
    }
}

/// Whether a WITH HOLD cursor still needs its rows at commit.
pub(crate) fn has_unheld(session: &Session) -> bool {
    session
        .cursors
        .borrow()
        .values()
        .any(|c| c.portal.options & CURSOR_OPT_HOLD != 0 && !c.held)
}

/// `PreCommit_Portals`: WITH HOLD cursors keep their rows; others go.
pub(crate) fn pre_commit(ctx: &QueryCtx) -> Result<()> {
    prune(ctx.session, ctx.xact);
    let names: Vec<String> = ctx
        .session
        .cursors
        .borrow()
        .iter()
        .filter(|(_, c)| c.portal.options & CURSOR_OPT_HOLD != 0 && !c.held && !c.failed)
        .map(|(n, _)| n.clone())
        .collect();
    for n in names {
        let mut c = take(ctx, &n)?;
        let r = c.portal.persist(ctx);
        c.held = r.is_ok();
        if r.is_ok() {
            ctx.session.cursors.borrow_mut().insert(n, c);
        }
        r?;
    }
    Ok(())
}

/// `pg_cursor()`: name, statement, is_holdable, is_binary,
/// is_scrollable, creation_time.
pub(crate) fn cursors(session: &Session, x: &Transaction) -> exec::funcs::Rows {
    prune(session, x);
    let rows: Vec<_> = session
        .cursors
        .borrow()
        .iter()
        .map(|(n, c)| {
            let o = c.portal.options;
            Ok(vec![
                Some(Datum::from_bytes(n.as_bytes())),
                Some(Datum::from_bytes(c.source.as_bytes())),
                Some(Datum::from_bool(o & CURSOR_OPT_HOLD != 0)),
                Some(Datum::from_bool(o & CURSOR_OPT_BINARY != 0)),
                Some(Datum::from_bool(o & CURSOR_OPT_SCROLL != 0)),
                Some(Datum::from_i64(c.created)),
            ])
        })
        .collect();
    // ponytail: a cursor being set up has no statement text or options here
    let setup: Vec<_> = (session.setting_up.borrow().iter())
        .map(|n| {
            Ok(vec![
                Some(Datum::from_bytes(n.as_bytes())),
                Some(Datum::from_bytes(*b"")),
                Some(Datum::from_bool(false)),
                Some(Datum::from_bool(false)),
                Some(Datum::from_bool(false)),
                Some(Datum::from_i64(0)),
            ])
        })
        .collect();
    Box::new(rows.into_iter().chain(setup))
}
