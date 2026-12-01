//! ModifyTable: INSERT, UPDATE and DELETE (src/backend/executor/
//! nodeModifyTable.c `ExecInsert`/`ExecUpdate`/`ExecDelete`, execMain.c
//! `ExecConstraints` for NOT NULL and CHECK, `ExecBuildSlotValueDescription`).
//!
//! Indexes are maintained (`crate::indexcmds::insert_entries`; no HOT),
//! except system catalogs' (P2-4b), whose tables are refused.
//! Triggers fire here ([`crate::trigger`]): statement and row, BEFORE,
//! AFTER (queued, fired when the statement ends) and INSTEAD OF on views.
//! Refused for now (clear errors, not silent wrong data): rules,
//! relations other than plain tables (and views with INSTEAD OF
//! triggers), and values of
//! types whose storage format we can't produce yet (numeric is kept as
//! literal text until the types crate has it). A row being changed by a
//! concurrent transaction is an error instead of a wait (no lock manager,
//! P2-5), and so is one updated by a committed transaction under READ
//! COMMITTED (EvalPlanQual, P2-5).

use super::expr::{ExprState, Layout, Row, compile};
use super::{ExecCx, init, typeio};
use crate::nodes::{CmdType, Expr, OnConflictKind, OnConflictPlan, Plan};
use crate::trigger::{AfterQueue, BEFORE, DELETE, INSERT, INSTEAD, ROW, RelTriggers, UPDATE};
use catalog::{PgAttribute, PgClass};
use errors::{PgError, Result, error, sqlstate};
use std::collections::HashSet;
use std::rc::Rc;
use storage::{Attr, Tid, TmFailure, heapam};
use types::Datum;

/// Our own msgid for the tables we can't write yet.
fn cannot_write(rel: &PgClass, why: &str) -> PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "cannot write to table \"%s\": %s are not supported yet",
        &rel.relname,
        why.to_string()
    )
}

/// `CheckValidResultRel` and what we can't maintain yet.
pub(crate) fn check_writable(rel: &PgClass) -> Result<()> {
    if rel.relkind != b'r' {
        return Err(cannot_write(rel, "relations other than plain tables"));
    }
    // Catalog indexes aren't kept up to date by our DDL yet (P2-4b), so
    // don't start writing entries into them from DML either.
    if rel.relhasindex && rel.oid < storage::xact::FIRST_NORMAL_OBJECT_ID {
        return Err(cannot_write(rel, "indexes"));
    }
    if rel.relhasrules {
        return Err(cannot_write(rel, "rules"));
    }
    Ok(())
}

/// The old row's tid from the ctid column (`ItemPointerData`).
fn tid_of(d: &Datum) -> Tid {
    let b = d.as_bytes();
    let hi = u16::from_le_bytes([b[0], b[1]]) as u32;
    let lo = u16::from_le_bytes([b[2], b[3]]) as u32;
    ((hi << 16) | lo, u16::from_le_bytes([b[4], b[5]]))
}

/// A tid as the ctid column holds it.
pub(crate) fn tid_datum((blk, off): Tid) -> Datum {
    let mut b = Vec::with_capacity(6);
    b.extend(((blk >> 16) as u16).to_le_bytes());
    b.extend((blk as u16).to_le_bytes());
    b.extend(off.to_le_bytes());
    Datum::from_bytes(b)
}

/// `ExecBuildSlotValueDescription`: `(v1, v2, ...)`.
fn row_description(cx: &ExecCx, attrs: &[PgAttribute], row: &Row) -> Result<String> {
    let mut vals = Vec::new();
    for (a, v) in attrs.iter().zip(row).filter(|(a, _)| !a.attisdropped) {
        let s = match v {
            None => "null".to_string(),
            Some(d) => typeio::output(&cx.io, a.atttypid, d)?,
        };
        vals.push(clip(s, 64));
    }
    Ok(format!("({})", vals.join(", ")))
}

/// `ExecRelCheck`'s constraints: the table's enforced CHECK constraints,
/// by name, compiled over the new row (their Vars have varno 1).
pub(crate) fn check_constraints(
    cx: &ExecCx,
    rel: &PgClass,
    attrs: &[PgAttribute],
) -> Result<Vec<(String, ExprState)>> {
    if rel.relchecks == 0 {
        return Ok(Vec::new());
    }
    let cat = cx.io.cat;
    let layout: Layout = attrs
        .iter()
        .enumerate()
        .map(|(i, a)| ((1, a.attnum), i))
        .collect();
    let mut cons: Vec<_> = cat
        .constraints_of(rel.oid)
        .filter(|c| c.contype == b'c' && c.conenforced)
        .collect();
    cons.sort_by(|a, b| a.conname.cmp(&b.conname));
    cons.into_iter()
        .map(|c| {
            let bin = c.conbin.as_deref().ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "null conbin for relation \"%s\"", &rel.relname
                )
            })?;
            let e = crate::nodes::read::string_to_node(bin)?;
            Ok((c.conname.clone(), compile(cat, &e, &layout)?))
        })
        .collect()
}

/// `ExecConstraints`, CHECK part: NULL passes.
pub(crate) fn check_checks(
    cx: &ExecCx,
    rel: &PgClass,
    attrs: &[PgAttribute],
    checks: &[(String, ExprState)],
    row: &Row,
) -> Result<()> {
    for (name, e) in checks {
        if e.eval(row, cx, None)?.is_some_and(|v| !v.as_bool()) {
            let mut e = error!(
                sqlstate::CHECK_VIOLATION,
                "new row for relation \"%s\" violates check constraint \"%s\"", &rel.relname, name
            )
            .detail(
                "Failing row contains %s.",
                errors::args![row_description(cx, attrs, row)?],
            );
            // errtableconstraint
            e.schema = cx
                .io
                .cat
                .namespace(rel.relnamespace)
                .map(|n| n.nspname.clone());
            e.table = Some(rel.relname.clone());
            e.constraint = Some(name.clone());
            return Err(e);
        }
    }
    Ok(())
}

/// `ExecConstraints` of a row routed to (or updated in) a child: the
/// failing row is shown in the statement's table's columns.
pub(crate) fn in_root(cx: &ExecCx, e: PgError, attrs: &[PgAttribute], row: &Row) -> PgError {
    if e.code != sqlstate::CHECK_VIOLATION && e.code != sqlstate::NOT_NULL_VIOLATION {
        return e;
    }
    match row_description(cx, attrs, row) {
        Ok(d) => e.detail("Failing row contains %s.", errors::args![d]),
        Err(_) => e,
    }
}

/// `row` of a child (its columns by `map`, per parent column) in the
/// parent's columns.
pub(crate) fn to_root(map: &[i16], row: &Row) -> Row {
    map.iter()
        .map(|&m| {
            if m > 0 {
                row[m as usize - 1].clone()
            } else {
                None
            }
        })
        .collect()
}

/// `ExecPartitionCheck`: `row` (in `t`'s columns) fits `t`'s partition
/// constraint (NULL passes).
fn part_ok(cx: &ExecCx, t: &Target, row: &Row) -> Result<bool> {
    match &t.part_check {
        None => Ok(true),
        Some(c) => Ok(c.eval(row, cx, None)?.is_none_or(|v| v.as_bool())),
    }
}

/// `ExecPartitionCheckEmitError`, the row shown in `attrs`' columns.
pub(crate) fn partition_error(
    cx: &ExecCx,
    rel: &PgClass,
    attrs: &[PgAttribute],
    row: &Row,
) -> Result<PgError> {
    let mut e = error!(
        sqlstate::CHECK_VIOLATION,
        "new row for relation \"%s\" violates partition constraint", &rel.relname
    )
    .detail(
        "Failing row contains %s.",
        errors::args![row_description(cx, attrs, row)?],
    );
    e.schema = cx
        .io
        .cat
        .namespace(rel.relnamespace)
        .map(|n| n.nspname.clone());
    e.table = Some(rel.relname.clone());
    Ok(e)
}

/// `ExecConstraints`, NOT NULL part.
pub(crate) fn check_not_null(
    cx: &ExecCx,
    rel: &PgClass,
    attrs: &[PgAttribute],
    row: &Row,
) -> Result<()> {
    for (a, v) in attrs.iter().zip(row) {
        if a.attnotnull && !a.attisdropped && v.is_none() {
            let mut e = error!(
                sqlstate::NOT_NULL_VIOLATION,
                "null value in column \"%s\" of relation \"%s\" violates not-null constraint",
                &a.attname,
                &rel.relname
            )
            .detail(
                "Failing row contains %s.",
                errors::args![row_description(cx, attrs, row)?],
            );
            // errtablecol
            e.schema = cx
                .io
                .cat
                .namespace(rel.relnamespace)
                .map(|n| n.nspname.clone());
            e.table = Some(rel.relname.clone());
            e.column = Some(a.attname.clone());
            return Err(e);
        }
    }
    Ok(())
}

/// A value as error details show it: at most 64 bytes, then `...`.
pub(crate) fn clip64(s: String) -> String {
    clip(s, 64)
}

/// At most `max` bytes (on a character boundary), then `...`.
fn clip(mut s: String, max: usize) -> String {
    if s.len() <= max {
        return s;
    }
    let mut n = max;
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    s.truncate(n);
    s + "..."
}

fn concurrent(xact_snapshot: bool, update: bool, f: TmFailure) -> PgError {
    match f {
        TmFailure::Updated { .. } | TmFailure::Deleted { .. } if xact_snapshot => error!(
            sqlstate::T_R_SERIALIZATION_FAILURE,
            "could not serialize access due to concurrent %s",
            if matches!(f, TmFailure::Updated { .. }) {
                "update"
            } else {
                "delete"
            }
        ),
        TmFailure::SelfModified { .. } if update => error!(
            sqlstate::TRIGGERED_DATA_CHANGE_VIOLATION,
            "tuple to be updated was already modified by an operation triggered by the current command"
        )
        .hint(
            "Consider using an AFTER trigger instead of a BEFORE trigger to propagate changes to other rows.",
            vec![],
        ),
        TmFailure::SelfModified { .. } => error!(
            sqlstate::TRIGGERED_DATA_CHANGE_VIOLATION,
            "tuple to be deleted was already modified by an operation triggered by the current command"
        )
        .hint(
            "Consider using an AFTER trigger instead of a BEFORE trigger to propagate changes to other rows.",
            vec![],
        ),
        // Our own msgids: stock waits (BeingModified) or rechecks the new
        // version (EvalPlanQual) here.
        TmFailure::BeingModified { .. } => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "could not change a row that a concurrent transaction is changing: waiting for it is not supported yet"
        ),
        TmFailure::Updated { .. } | TmFailure::Deleted { .. } => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "could not change a row updated by a concurrent transaction: READ COMMITTED rechecks are not supported yet"
        ),
    }
}

/// Run a `Plan::ModifyTable`: the number of rows written and the
/// RETURNING rows.
/// One table rows are written to (`ResultRelInfo`).
struct Target<'c> {
    rel: &'c PgClass,
    attrs: &'c [PgAttribute],
    desc: Vec<Attr>,
    loc: storage::RelFileLocator,
    checks: Vec<(String, ExprState)>,
    /// An inheritance child's attnum per parent column; `None` for the
    /// statement's own table.
    map: Option<Vec<i16>>,
    indexes: Vec<crate::indexcmds::IndexInfo>,
    trigs: Option<Rc<RelTriggers>>,
    /// A partition's constraint (`ExecPartitionCheck`), when written.
    part_check: Option<ExprState>,
}

fn target<'c>(
    cx: &ExecCx<'c>,
    relid: storage::Oid,
    operation: CmdType,
    map: Option<Vec<i16>>,
) -> Result<Target<'c>> {
    let cat = cx.io.cat;
    let rel = cat.rel(relid).ok_or_else(|| {
        error!(
            sqlstate::UNDEFINED_TABLE,
            "could not open relation with OID %u", relid
        )
    })?;
    let attrs = cat.columns(relid);
    let part_check = match operation {
        CmdType::Delete => None,
        _ if rel.relispartition => crate::partition::partition_check(cat, relid)?,
        _ => None,
    };
    if rel.relkind == b'p' {
        // A partitioned table: rows go to its partitions.
        return Ok(Target {
            rel,
            attrs,
            desc: attrs.iter().map(PgAttribute::attr).collect(),
            loc: storage::RelFileLocator {
                spc: 0,
                db: 0,
                rel: 0,
                backend: None,
            },
            checks: Vec::new(),
            map,
            indexes: Vec::new(),
            trigs: RelTriggers::load(cx, relid)?,
            part_check,
        });
    }
    check_writable(rel)?;
    Ok(Target {
        part_check,
        rel,
        attrs,
        desc: attrs.iter().map(PgAttribute::attr).collect(),
        loc: cat.locator(cx.cluster, relid)?,
        checks: match operation {
            CmdType::Delete => Vec::new(),
            _ => check_constraints(cx, rel, attrs)?,
        },
        map,
        indexes: match operation {
            CmdType::Delete => Vec::new(),
            _ => crate::indexcmds::open_indexes(cat, cx.cluster, relid)?,
        },
        trigs: RelTriggers::load(cx, relid)?,
    })
}

/// `GetTupleForTrigger`: the row at `tid` as the statement sees it.
fn fetch_row(cx: &ExecCx, t: &Target, tid: Tid) -> Result<Option<Row>> {
    let Some(tup) = cx.xact.fetch(t.loc, tid, cx.snapshot)? else {
        return Ok(None);
    };
    let natts = tup.natts();
    let mut r = tup.deform(cx.cluster, &t.desc)?;
    for (i, v) in r.iter_mut().enumerate().skip(natts) {
        *v = t.attrs[i].missing_value();
    }
    Ok(Some(r))
}

/// INSERT ... ON CONFLICT, ready to run.
struct Conflict<'p> {
    plan: &'p OnConflictPlan,
    /// The arbiters, as positions in the target's `indexes`.
    arbiters: Vec<usize>,
    /// DO UPDATE SET: column position and value over `[old row, EXCLUDED row]`.
    set: Vec<(usize, ExprState)>,
    /// The columns SET assigns (UPDATE OF triggers).
    set_cols: Vec<bool>,
    where_clause: Option<ExprState>,
}

fn conflict_target<'p>(
    cx: &ExecCx,
    plan: &'p OnConflictPlan,
    main: &Target,
    rti: usize,
) -> Result<Conflict<'p>> {
    let cat = cx.io.cat;
    let attrs = main.attrs;
    let mut layout: Layout = attrs
        .iter()
        .enumerate()
        .map(|(i, a)| ((rti, a.attnum), i))
        .collect();
    for (i, a) in attrs.iter().enumerate() {
        layout.insert((plan.excl_rel_index, a.attnum), attrs.len() + i);
    }
    let arbiters = if plan.arbiters.is_empty() {
        (main.indexes.iter().enumerate())
            .filter(|(_, ix)| ix.bt.unique)
            .map(|(i, _)| i)
            .collect()
    } else {
        // A partition's arbiters: its partitions of the parent's.
        let cat = cx.io.cat;
        let ancestors = |mut i: storage::Oid| {
            let mut v = vec![i];
            while let Some(&p) = cat.inheritance_parents(i).first() {
                v.push(p);
                i = p;
            }
            v
        };
        (plan.arbiters.iter())
            .filter_map(|o| {
                main.indexes
                    .iter()
                    .position(|ix| ix.oid == *o || ancestors(ix.oid).contains(o))
            })
            .collect()
    };
    Ok(Conflict {
        plan,
        arbiters,
        set: plan
            .set
            .iter()
            .map(|(n, e)| Ok((*n as usize - 1, compile(cat, e, &layout)?)))
            .collect::<Result<_>>()?,
        set_cols: (1..=attrs.len() as i16)
            .map(|n| plan.set.iter().any(|s| s.0 == n))
            .collect(),
        where_clause: plan
            .where_clause
            .as_ref()
            .map(|e| compile(cat, e, &layout))
            .transpose()?,
    })
}

/// `ExecOnConflictSelect`: the existing row, if the WHERE condition holds.
fn select_row(
    cx: &ExecCx,
    t: &Target,
    c: &Conflict,
    tup: storage::heap::HeapTuple,
    excluded: &Row,
) -> Result<Option<(Row, Tid)>> {
    let natts = tup.natts();
    let tid = tup.tid;
    let mut old = tup.deform(cx.cluster, &t.desc)?;
    for (i, v) in old.iter_mut().enumerate().skip(natts) {
        *v = t.attrs[i].missing_value();
    }
    let mut both = old.clone();
    both.extend(excluded.iter().cloned());
    if let Some(w) = &c.where_clause
        && !w.eval(&both, cx, None)?.is_some_and(|v| v.as_bool())
    {
        return Ok(None);
    }
    Ok(Some((old, tid)))
}

/// `ExecOnConflictUpdate`: the row at `tid` conflicts with the proposed
/// `excluded`; the updated row and its tid, or `None` if the WHERE
/// condition says to leave it. (No lock waits: single session only.)
fn on_conflict_update(
    cx: &ExecCx,
    t: &Target,
    c: &Conflict,
    tid: Tid,
    excluded: &Row,
    after: &mut AfterQueue,
) -> Result<Option<(Row, Tid)>> {
    let select = c.plan.action == OnConflictKind::Select;
    let Some(tup) = cx.xact.fetch(t.loc, tid, cx.snapshot)? else {
        // Not visible to the snapshot: made by this command (a second
        // proposed row for the same key), or by a transaction we'd have to
        // wait for.
        let raw = heapam::read_tuple(cx.cluster, t.loc, tid)?;
        let ours = raw.as_ref().is_some_and(|r| {
            cx.xact.is_current(r.xmin) && r.cmin(cx.xact) >= cx.xact.command_id(false)
        });
        // DO SELECT without a row lock reads it anyway.
        if select && ours && c.plan.lock_strength == 0 {
            return select_row(cx, t, c, raw.unwrap(), excluded);
        }
        if ours {
            return Err(error!(
                sqlstate::CARDINALITY_VIOLATION,
                "ON CONFLICT DO %s command cannot affect row a second time",
                if select { "SELECT" } else { "UPDATE" }
            )
            .hint(
                "Ensure that no rows proposed for insertion within the same command have duplicate constrained values.",
                vec![],
            ));
        }
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "could not update a row a concurrent transaction is changing: waiting for it is not supported yet"
        ));
    };
    if select {
        return select_row(cx, t, c, tup, excluded);
    }
    let natts = tup.natts();
    let mut old = tup.deform(cx.cluster, &t.desc)?;
    for (i, v) in old.iter_mut().enumerate().skip(natts) {
        *v = t.attrs[i].missing_value();
    }
    let mut both = old.clone();
    both.extend(excluded.iter().cloned());
    if let Some(w) = &c.where_clause
        && !w.eval(&both, cx, None)?.is_some_and(|v| v.as_bool())
    {
        return Ok(None);
    }
    let mut new = old.clone();
    for (i, e) in &c.set {
        new[*i] = e.eval(&both, cx, None)?;
    }
    let upd = Some(&c.set_cols[..]);
    if let Some(rt) = &t.trigs
        && !rt.before_row(cx, BEFORE, UPDATE, Some(&old), Some(&mut new), upd)?
    {
        return Ok(None);
    }
    check_not_null(cx, t.rel, t.attrs, &new)?;
    check_checks(cx, t.rel, t.attrs, &t.checks, &new)?;
    let newtid = match heapam::update(cx.xact, t.loc, tid, &t.desc, &new)? {
        Ok(n) => n,
        Err(f) => return Err(concurrent(cx.xact_snapshot, true, f)),
    };
    crate::indexcmds::insert_entries(cx, t.loc, &t.indexes, &new, newtid)?;
    if let Some(rt) = &t.trigs {
        after.add(
            cx,
            rt,
            ROW,
            UPDATE,
            Some(&old),
            Some(&new),
            upd,
            (Some(tid), Some(newtid)),
        )?;
    }
    Ok(Some((new, newtid)))
}

/// Run a `Plan::ModifyTable`: the number of rows written and the
/// RETURNING rows.
pub fn run(cx: &ExecCx, plan: &Plan) -> Result<(u64, Vec<Row>)> {
    let mut after = AfterQueue::default();
    let out = run_into(cx, plan, &mut after)?;
    after.fire(cx)?;
    Ok(out)
}

/// [`run`], its AFTER trigger events queued to `after` instead of fired.
pub(crate) fn run_into(
    cx: &ExecCx,
    plan: &Plan,
    after: &mut AfterQueue,
) -> Result<(u64, Vec<Row>)> {
    let Plan::ModifyTable {
        operation,
        relid,
        rti,
        attnums,
        returning,
        child,
        children,
        on_conflict,
    } = plan
    else {
        unreachable!("not a ModifyTable")
    };
    let cat = cx.io.cat;
    if cx.read_only {
        let what = match operation {
            CmdType::Insert => "INSERT",
            CmdType::Update => "UPDATE",
            _ => "DELETE",
        };
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction", what
        ));
    }
    if cat.rel(*relid).is_some_and(|r| r.relkind == b'v') {
        return run_view(cx, plan);
    }
    let main = Rc::new(target(cx, *relid, *operation, None)?);
    // The inheritance children, by OID (ExecInitModifyTable).
    let mut others: Vec<(storage::Oid, Rc<Target>)> = Vec::new();
    for c in children.iter().filter(|c| c.relid != *relid) {
        others.push((
            c.relid,
            Rc::new(target(cx, c.relid, *operation, Some(c.attmap.clone()))?),
        ));
    }
    // Tuple routing (ExecSetupPartitionTupleRouting): INSERT into a
    // partitioned table, or an UPDATE moving rows between its partitions.
    let partitioned = main.rel.relkind == b'p';
    let mut router = None;
    if partitioned && *operation == CmdType::Insert {
        router = Some(crate::partition::Router::new(cat, *relid)?);
    }
    let attrs = main.attrs;
    // RETURNING reads the row, then ctid and tableoid.
    let mut layout: Layout = attrs
        .iter()
        .enumerate()
        .map(|(i, a)| ((*rti, a.attnum), i))
        .collect();
    layout.insert((*rti, -1), attrs.len());
    layout.insert((*rti, -6), attrs.len() + 1);
    let ret: Vec<ExprState> = returning
        .iter()
        .map(|e| compile(cat, e, &layout))
        .collect::<Result<_>>()?;
    // Columns given new values, whose Datums must be in storage format.
    let assigned: Vec<bool> = match (operation, &**child) {
        (CmdType::Insert, _) => attrs.iter().map(|a| attnums.contains(&a.attnum)).collect(),
        (CmdType::Update, Plan::Result { tlist, .. }) => attrs
            .iter()
            .zip(tlist)
            .map(|(a, e)| !matches!(e, Expr::Var(v) if v.varno == *rti && v.varattno == a.attnum))
            .collect(),
        _ => vec![false; attrs.len()],
    };
    // The columns UPDATE's SET names (for UPDATE OF triggers): those the
    // analyzer filled in as plain copies have no location.
    let updated: Vec<bool> = match (operation, &**child) {
        (CmdType::Update, Plan::Result { tlist, .. }) => attrs
            .iter()
            .zip(tlist)
            .map(|(a, e)| {
                !matches!(e, Expr::Var(v)
                    if v.varno == *rti && v.varattno == a.attnum && v.location.0 < 0)
            })
            .collect(),
        _ => assigned.clone(),
    };
    let conflict = match on_conflict {
        Some(oc) if *operation == CmdType::Insert && !partitioned => {
            Some(conflict_target(cx, oc, &main, *rti)?)
        }
        _ => None,
    };
    // Per partition (ExecInitPartitionInfo's ON CONFLICT part).
    let mut leaf_conflicts: Vec<(storage::Oid, Conflict)> = Vec::new();
    if let (Some(oc), true) = (on_conflict, partitioned && *operation == CmdType::Insert) {
        for leaf in crate::plan::inherit::partition_leaves(cat, *relid)? {
            let map = crate::plan::inherit::translation(cat, *relid, leaf)?;
            if oc.action == OnConflictKind::Update
                && map.iter().enumerate().any(|(i, &m)| m != i as i16 + 1)
            {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "INSERT ... ON CONFLICT DO UPDATE into partitions with other column orders is not supported yet"
                ));
            }
            ensure_target(cx, &mut others, *relid, leaf, *operation)?;
            let t = others.iter().find(|o| o.0 == leaf).unwrap().1.clone();
            leaf_conflicts.push((leaf, conflict_target(cx, oc, &t, *rti)?));
        }
    }
    // fireBSTriggers
    let event = crate::trigger::event_of(*operation);
    let upd = Some(&updated[..]);
    let conflict_update = conflict
        .as_ref()
        .filter(|c| c.plan.action == OnConflictKind::Update);
    if let Some(rt) = &main.trigs {
        rt.before_statement(cx, event, upd)?;
        if let Some(c) = conflict_update {
            rt.before_statement(cx, UPDATE, Some(&c.set_cols))?;
        }
    }
    // The rows this statement changed (to tell those from rows its
    // triggers changed).
    let mut mine: HashSet<(storage::Oid, Tid)> = HashSet::new();
    let mut node = init(cx, child)?;
    let (mut count, mut out) = (0u64, Vec::new());
    while let Some(input) = node.next(cx)? {
        cx.check_cancel()?;
        let (row, old, tableoid) = match operation {
            CmdType::Insert => {
                let mut row: Row = vec![None; attrs.len()];
                for (v, &n) in input.into_iter().zip(attnums) {
                    row[n as usize - 1] = v;
                }
                (row, None, *relid)
            }
            _ => {
                let mut row = input;
                let ctid = row.pop().flatten().expect("ctid");
                let tableoid = match children.is_empty() {
                    true => *relid,
                    false => row.pop().flatten().expect("tableoid").as_oid(),
                };
                (row, Some(tid_of(&ctid)), tableoid)
            }
        };
        // ExecFindPartition: a partition written directly is checked
        // before routing.
        let (tableoid, routed) = match &router {
            Some(r) if *operation == CmdType::Insert => {
                if main.rel.relispartition && !part_ok(cx, &main, &row)? {
                    return Err(partition_error(cx, main.rel, attrs, &row)?);
                }
                let (leaf, lrow) = r.route(cx, &row)?;
                ensure_target(cx, &mut others, *relid, leaf, *operation)?;
                (leaf, Some(lrow))
            }
            _ => (tableoid, None),
        };
        let tt: Rc<Target> = match others.iter().find(|o| o.0 == tableoid) {
            Some((_, t)) => t.clone(),
            None => main.clone(),
        };
        let t: &Target = &tt;
        if *operation != CmdType::Delete {
            for ((a, v), &new) in attrs.iter().zip(&row).zip(&assigned) {
                if new
                    && v.is_some()
                    && !a.attbyval
                    && cat.type_io(a.atttypid).is_none()
                    && cat.element_type(cat.base_type(a.atttypid)) == 0
                    && !is_range_type(cat, cat.base_type(a.atttypid))
                    && cat
                        .typ(cat.base_type(a.atttypid))
                        .is_none_or(|t| t.typtype != b'c')
                {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "writing values of type %s is not supported yet",
                        cat.typ(a.atttypid).map_or("?", |t| t.typname.as_str())
                    ));
                }
            }
        }
        // An inheritance child's whole new row: its old row with the
        // parent's columns replaced.
        let child_row = match (&t.map, operation, old) {
            (Some(map), CmdType::Update, Some(tid)) => {
                let Some(tup) = cx.xact.fetch(t.loc, tid, cx.snapshot)? else {
                    continue;
                };
                let natts = tup.natts();
                let mut full = tup.deform(cx.cluster, &t.desc)?;
                for (i, v) in full.iter_mut().enumerate().skip(natts) {
                    *v = t.attrs[i].missing_value();
                }
                for (i, &m) in map.iter().enumerate() {
                    if m > 0 {
                        full[m as usize - 1] = row[i].clone();
                    }
                }
                Some(full)
            }
            _ => None,
        };
        // The row to write and, writing into a child, the row in the
        // statement's table's columns (for RETURNING).
        let (mut wrow, mut prow) = match (child_row, routed) {
            (Some(full), _) | (None, Some(full)) => (full, Some(row)),
            (None, None) => (row, None),
        };
        // Row triggers see the old row (GetTupleForTrigger).
        let trig = t.trigs.as_ref();
        let oldrow = match (trig, old) {
            (Some(rt), Some(tid)) if rt.has_row(event) => match fetch_row(cx, t, tid)? {
                Some(r) => Some(r),
                None => continue,
            },
            _ => None,
        };
        if let Some(rt) = trig {
            let new = (*operation != CmdType::Delete).then_some(&mut wrow);
            if !rt.before_row(cx, BEFORE, event, oldrow.as_ref(), new, upd)? {
                continue;
            }
            if let (Some(p), Some(map)) = (&mut prow, &t.map) {
                for (i, &m) in map.iter().enumerate() {
                    if m > 0 {
                        p[i] = wrow[m as usize - 1].clone();
                    }
                }
            }
        }
        let wrow = wrow;
        // ExecUpdate: a row no longer in its partition moves
        // (ExecCrossPartitionUpdate), unless there's nowhere to move it.
        if *operation == CmdType::Update && !part_ok(cx, t, &wrow)? {
            let (sa, sr) = match &prow {
                Some(p) => (attrs, p),
                None => (t.attrs, &wrow),
            };
            if !partitioned || std::ptr::eq(t, &*main) {
                return Err(partition_error(cx, t.rel, sa, sr)?);
            }
            let root_row = sr.clone();
            let otid = old.unwrap();
            if let Some(rt) = trig
                && rt.has_row(DELETE)
            {
                let Some(o) = fetch_row(cx, t, otid)? else {
                    continue;
                };
                if !rt.before_row(cx, BEFORE, DELETE, Some(&o), None, None)? {
                    continue;
                }
            }
            let old_full = fetch_row(cx, t, otid)?;
            match heapam::delete(cx.xact, t.loc, otid)? {
                Ok(_) => {}
                Err(TmFailure::SelfModified { .. }) if mine.contains(&(t.rel.oid, otid)) => {
                    continue;
                }
                Err(f) => return Err(concurrent(cx.xact_snapshot, true, f)),
            }
            mine.insert((t.rel.oid, otid));
            if let Some(rt) = trig {
                after.add(
                    cx,
                    rt,
                    ROW,
                    DELETE,
                    old_full.as_ref(),
                    None,
                    None,
                    (Some(otid), None),
                )?;
            }
            if router.is_none() {
                router = Some(crate::partition::Router::new(cat, *relid)?);
            }
            if main.rel.relispartition && !part_ok(cx, &main, &root_row)? {
                return Err(partition_error(cx, main.rel, attrs, &root_row)?);
            }
            let (leaf, mut lrow) = router.as_ref().unwrap().route(cx, &root_row)?;
            ensure_target(cx, &mut others, *relid, leaf, *operation)?;
            let dt = others.iter().find(|o| o.0 == leaf).unwrap().1.clone();
            if let Some(rt) = &dt.trigs
                && !rt.before_row(cx, BEFORE, INSERT, None, Some(&mut lrow), None)?
            {
                continue;
            }
            let rr = to_root(dt.map.as_deref().unwrap_or(&[]), &lrow);
            check_not_null(cx, dt.rel, dt.attrs, &lrow).map_err(|e| in_root(cx, e, attrs, &rr))?;
            check_checks(cx, dt.rel, dt.attrs, &dt.checks, &lrow)
                .map_err(|e| in_root(cx, e, attrs, &rr))?;
            let ntid = heapam::insert(cx.xact, dt.loc, &dt.desc, &lrow)?;
            mine.insert((dt.rel.oid, ntid));
            crate::indexcmds::insert_entries(cx, dt.loc, &dt.indexes, &lrow, ntid)?;
            if let Some(rt) = &dt.trigs {
                after.add(
                    cx,
                    rt,
                    ROW,
                    INSERT,
                    None,
                    Some(&lrow),
                    None,
                    (None, Some(ntid)),
                )?;
            }
            count += 1;
            if !ret.is_empty() {
                let map = dt.map.as_deref().unwrap_or(&[]);
                let mut r: Row = (0..attrs.len())
                    .map(|i| match map.get(i) {
                        Some(&m) if m > 0 => lrow[m as usize - 1].clone(),
                        _ => None,
                    })
                    .collect();
                r.push(Some(tid_datum(ntid)));
                r.push(Some(Datum::from_oid(leaf)));
                out.push(
                    ret.iter()
                        .map(|e| e.eval(&r, cx, None))
                        .collect::<Result<Row>>()?,
                );
            }
            continue;
        }
        if *operation != CmdType::Delete {
            let shown = |e| match &prow {
                Some(p) => in_root(cx, e, attrs, p),
                None => e,
            };
            check_not_null(cx, t.rel, t.attrs, &wrow).map_err(shown)?;
            check_checks(cx, t.rel, t.attrs, &t.checks, &wrow).map_err(shown)?;
        }
        // ExecInsert: a partition written directly (or reached by routing
        // with BEFORE ROW triggers) must take the row.
        if *operation == CmdType::Insert
            && (router.is_none() || trig.is_some_and(|rt| rt.has_row(INSERT)))
            && !part_ok(cx, t, &wrow)?
        {
            return Err(match &prow {
                Some(p) => partition_error(cx, t.rel, attrs, p)?,
                None => partition_error(cx, t.rel, t.attrs, &wrow)?,
            });
        }
        // ExecCheckIndexConstraints: a live row with the same key in an
        // arbiter index means no insertion.
        let leaf_conflict = leaf_conflicts
            .iter()
            .find(|l| l.0 == tableoid)
            .map(|l| &l.1);
        if let Some(c) = conflict.as_ref().or(leaf_conflict) {
            let mut hit = None;
            for &i in &c.arbiters {
                if let Some(h) = crate::indexcmds::find_conflict(cx, t.loc, &t.indexes[i], &wrow)? {
                    hit = Some(h);
                    break;
                }
            }
            if let Some(h) = hit {
                if c.plan.action != OnConflictKind::Nothing
                    && let Some((new, ntid)) = on_conflict_update(cx, t, c, h, &wrow, after)?
                {
                    count += 1;
                    if !ret.is_empty() {
                        let mut r = new;
                        r.push(Some(tid_datum(ntid)));
                        r.push(Some(Datum::from_oid(tableoid)));
                        out.push(
                            ret.iter()
                                .map(|e| e.eval(&r, cx, None))
                                .collect::<Result<Row>>()?,
                        );
                    }
                }
                continue;
            }
        }
        // A BEFORE trigger changed the row itself (ExecUpdate/ExecDelete
        // seeing TM_SelfModified with another command id).
        if let (Some(_), Some(tid)) = (trig, old)
            && !mine.contains(&(t.rel.oid, tid))
            && let Some(raw) = heapam::read_tuple(cx.cluster, t.loc, tid)?
            && raw.infomask
                & (storage::heap::HEAP_XMAX_INVALID | storage::heap::HEAP_XMAX_LOCK_ONLY)
                == 0
            && raw.xmax != 0
            && cx.xact.is_current(raw.xmax)
        {
            let cmax = raw.cmax(cx.xact);
            return Err(concurrent(
                cx.xact_snapshot,
                *operation == CmdType::Update,
                TmFailure::SelfModified { cmax },
            ));
        }
        let done = match (operation, old) {
            (CmdType::Insert, _) => Ok(heapam::insert(cx.xact, t.loc, &t.desc, &wrow)?),
            (CmdType::Update, Some(tid)) => heapam::update(cx.xact, t.loc, tid, &t.desc, &wrow)?,
            (_, Some(tid)) => heapam::delete(cx.xact, t.loc, tid)?.map(|_| tid),
            _ => unreachable!(),
        };
        let tid = match done {
            Ok(tid) => tid,
            // Already changed by this command (a join matched the row
            // twice), or deleted under READ COMMITTED: nothing to do.
            // (With triggers running statements, the command id moves on.)
            Err(TmFailure::SelfModified { cmax })
                if mine.contains(&(t.rel.oid, old.unwrap()))
                    || (t.trigs.is_none() && cmax == cx.xact.command_id(false)) =>
            {
                continue;
            }
            Err(TmFailure::Deleted { .. }) if !cx.xact_snapshot => continue,
            Err(f) => {
                return Err(concurrent(
                    cx.xact_snapshot,
                    *operation == CmdType::Update,
                    f,
                ));
            }
        };
        if let Some(o) = old {
            mine.insert((t.rel.oid, o));
        }
        if *operation != CmdType::Delete {
            crate::indexcmds::insert_entries(cx, t.loc, &t.indexes, &wrow, tid)?;
        }
        if let Some(rt) = trig {
            let new = (*operation != CmdType::Delete).then_some(&wrow);
            let new_tid = (*operation != CmdType::Delete).then_some(tid);
            after.add(
                cx,
                rt,
                ROW,
                event,
                oldrow.as_ref(),
                new,
                upd,
                (old, new_tid),
            )?;
        }
        count += 1;
        if !ret.is_empty() {
            let mut row = prow.unwrap_or(wrow);
            row.push(Some(tid_datum(tid)));
            row.push(Some(Datum::from_oid(tableoid)));
            out.push(
                ret.iter()
                    .map(|e| e.eval(&row, cx, None))
                    .collect::<Result<Row>>()?,
            );
        }
    }
    // fireASTriggers, then AfterTriggerEndQuery
    if let Some(rt) = &main.trigs {
        if let Some(c) = conflict_update {
            after.add(
                cx,
                rt,
                0,
                UPDATE,
                None,
                None,
                Some(&c.set_cols),
                (None, None),
            )?;
        }
        after.add(cx, rt, 0, event, None, None, upd, (None, None))?;
    }
    Ok((count, out))
}

/// Open partition `leaf` for writing (once), its columns mapped from
/// `root`'s.
fn ensure_target<'c>(
    cx: &ExecCx<'c>,
    others: &mut Vec<(storage::Oid, Rc<Target<'c>>)>,
    root: storage::Oid,
    leaf: storage::Oid,
    operation: CmdType,
) -> Result<()> {
    if others.iter().any(|o| o.0 == leaf) {
        return Ok(());
    }
    let map = crate::plan::inherit::translation(cx.io.cat, root, leaf)?;
    let op = match operation {
        CmdType::Delete => CmdType::Insert,
        o => o,
    };
    others.push((leaf, Rc::new(target(cx, leaf, op, Some(map))?)));
    Ok(())
}

/// INSERT, UPDATE or DELETE on a view with INSTEAD OF triggers
/// (`ExecIRInsertTriggers` and friends): the triggers do the writing.
/// UPDATE and DELETE rows end with the old row (the rewriter's junk
/// columns; `ExecModifyTable`'s wholerow attribute).
fn run_view(cx: &ExecCx, plan: &Plan) -> Result<(u64, Vec<Row>)> {
    let Plan::ModifyTable {
        operation,
        relid,
        rti,
        attnums,
        returning,
        child,
        ..
    } = plan
    else {
        unreachable!("not a ModifyTable")
    };
    let cat = cx.io.cat;
    let Some(rt) = RelTriggers::load(cx, *relid)? else {
        let rel = cat.rel(*relid).unwrap();
        return Err(cannot_write(rel, "relations other than plain tables"));
    };
    let attrs = cat.columns(*relid);
    let n = attrs.len();
    let mut layout: Layout = attrs
        .iter()
        .enumerate()
        .map(|(i, a)| ((*rti, a.attnum), i))
        .collect();
    layout.insert((*rti, -1), n);
    layout.insert((*rti, -6), n + 1);
    let ret: Vec<ExprState> = returning
        .iter()
        .map(|e| compile(cat, e, &layout))
        .collect::<Result<_>>()?;
    let event = crate::trigger::event_of(*operation);
    rt.before_statement(cx, event, None)?;
    let mut node = init(cx, child)?;
    let (mut count, mut out) = (0u64, Vec::new());
    while let Some(input) = node.next(cx)? {
        cx.check_cancel()?;
        let (mut new, old) = match operation {
            CmdType::Insert => {
                let mut row: Row = vec![None; n];
                for (v, &a) in input.into_iter().zip(attnums) {
                    row[a as usize - 1] = v;
                }
                (Some(row), None)
            }
            CmdType::Update => (
                Some(input[..n].to_vec()),
                Some(input[input.len() - n..].to_vec()),
            ),
            _ => (None, Some(input[input.len() - n..].to_vec())),
        };
        if !rt.before_row(cx, INSTEAD, event, old.as_ref(), new.as_mut(), None)? {
            continue;
        }
        count += 1;
        if !ret.is_empty() {
            let mut row = new.or(old).unwrap();
            row.push(None);
            row.push(Some(Datum::from_oid(*relid)));
            out.push(
                ret.iter()
                    .map(|e| e.eval(&row, cx, None))
                    .collect::<Result<Row>>()?,
            );
        }
    }
    let mut after = AfterQueue::default();
    after.add(cx, &rt, 0, event, None, None, None, (None, None))?;
    after.fire(cx)?;
    Ok((count, out))
}

/// Range and multirange values are plain varlenas we can store.
pub(crate) fn is_range_type(cat: &catalog::CatalogSnapshot, typ: storage::Oid) -> bool {
    cat.typ(typ)
        .is_some_and(|t| matches!(t.typtype, b'r' | b'm'))
}
