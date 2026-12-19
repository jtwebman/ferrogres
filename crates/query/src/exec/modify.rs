//! ModifyTable: INSERT, UPDATE and DELETE (src/backend/executor/
//! nodeModifyTable.c `ExecInsert`/`ExecUpdate`/`ExecDelete`, execMain.c
//! `ExecConstraints` for NOT NULL and CHECK, `ExecBuildSlotValueDescription`).
//!
//! Indexes are maintained (`crate::indexcmds::insert_entries`; HOT updates
//! add no entries),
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

use super::expr::{ExprState, Layout, Row, compile, compile_checked};
use super::{ExecCx, init, typeio};
use crate::nodes::{
    CmdType, Expr, OnConflictKind, OnConflictPlan, Plan, ReturningType, WcoKind, WithCheckOption,
};
use crate::trigger::{AfterQueue, BEFORE, DELETE, INSERT, INSTEAD, ROW, RelTriggers, UPDATE};
use catalog::{PgAttribute, PgClass};
use errors::{PgError, Result, error, sqlstate};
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

/// Heap `rel`'s fillfactor reloption for inserts into `loc` (its file,
/// or a rewrite's new one): `RelationGetTargetPageFreeSpace`.
pub(crate) fn note_fillfactor(
    x: &storage::xact::Transaction,
    loc: storage::RelFileLocator,
    rel: &PgClass,
) {
    let fillfactor = (rel.reloptions.iter().flatten())
        .find_map(|o| o.strip_prefix("fillfactor=")?.parse().ok())
        .unwrap_or(100);
    x.set_fillfactor(loc, fillfactor);
}

/// `rel`'s REPLICA IDENTITY for the old rows logical decoding logs
/// (`RelationGetIndexAttrBitmap(INDEX_ATTR_BITMAP_IDENTITY_KEY)`).
pub(crate) fn note_replica_identity(
    x: &storage::xact::Transaction,
    cat: &catalog::CatalogSnapshot,
    loc: storage::RelFileLocator,
    rel: &PgClass,
) {
    use storage::heapam::ReplIdent;
    let ident = match rel.relreplident {
        b'f' => ReplIdent::Full,
        b'n' => ReplIdent::Nothing,
        r => {
            let idx = cat.indexes_of(rel.oid).find(|i| match r {
                b'd' => i.indisprimary && i.indisvalid && i.indimmediate,
                _ => i.indisreplident && i.indisvalid && i.indimmediate && i.indislive,
            });
            let cols = idx.map_or(Vec::new(), |i| {
                (i.indkey.iter().take(i.indnkeyatts.max(0) as usize))
                    .filter(|&&a| a > 0)
                    .map(|&a| {
                        let m = cat.attribute(rel.oid, a).and_then(|c| c.missing_value());
                        (a as usize - 1, m)
                    })
                    .collect()
            });
            ReplIdent::Key(cols)
        }
    };
    x.set_replica_identity(loc, ident);
}

/// `CheckValidResultRel` and what we can't maintain yet.
pub(crate) fn check_writable(rel: &PgClass) -> Result<()> {
    if rel.relkind != b'r' {
        return Err(cannot_write(rel, "relations other than plain tables"));
    }
    Ok(())
}

/// After DML on a system catalog, the session's next commands see the
/// change (the catalog invalidation `CommandCounterIncrement` sends).
pub(crate) fn catalog_written(cx: &ExecCx, relid: storage::Oid) -> Result<()> {
    if relid >= storage::xact::FIRST_NORMAL_OBJECT_ID {
        return Ok(());
    }
    let Some(env) = cx.io.env else { return Ok(()) };
    // the session's newest catalogs: a cached plan may predate them
    let now = env.session.catalog.borrow().clone();
    if let Some(new) = now.as_deref().unwrap_or(cx.io.cat).reread(cx.xact, relid)? {
        env.session.set_catalog(std::sync::Arc::new(new));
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

/// A `Failing row contains ...` detail.
trait FailingRow: Sized {
    fn failing_row(self, cx: &ExecCx, attrs: &[PgAttribute], row: &Row) -> Result<PgError>;
}

impl FailingRow for PgError {
    /// None when row-level security applies to the table
    /// (`ExecBuildSlotValueDescription` returns NULL then).
    fn failing_row(self, cx: &ExecCx, attrs: &[PgAttribute], row: &Row) -> Result<PgError> {
        if attrs
            .first()
            .is_some_and(|a| crate::rowsecurity::hides(&cx.io, a.attrelid))
        {
            return Ok(self);
        }
        match row_description(cx, attrs, row)? {
            Some(d) => Ok(self.detail("Failing row contains %s.", errors::args![d])),
            None => Ok(self),
        }
    }
}

/// `ExecBuildSlotValueDescription`: `(v1, v2, ...)`, or `(c1, c2) = (...)`
/// when the user may see only some columns (those with SELECT or being
/// written); None when none.
fn row_description(cx: &ExecCx, attrs: &[PgAttribute], row: &Row) -> Result<Option<String>> {
    use catalog::{ACL_SELECT, MaskHow};
    let mut vals = Vec::new();
    let mut cols = Vec::new();
    let cat = cx.io.cat;
    let who = cx
        .io
        .env
        .filter(|e| !e.superuser)
        .zip(attrs.first())
        .map(|(e, a)| (e.role, a.attrelid));
    let table_perm = who
        .is_none_or(|(role, rel)| cat.pg_class_aclmask(rel, role, ACL_SELECT, MaskHow::Any) != 0);
    let modified = cx.modified_cols.borrow();
    for (a, v) in attrs.iter().zip(row).filter(|(a, _)| !a.attisdropped) {
        if !table_perm {
            let (role, rel) = who.unwrap();
            if modified.contains(&a.attnum)
                || cat.pg_attribute_aclcheck(rel, a.attnum, role, ACL_SELECT)
            {
                cols.push(a.attname.clone());
            } else {
                continue;
            }
        }
        let s = match v {
            _ if a.attgenerated == b'v' => "virtual".to_string(),
            None => "null".to_string(),
            Some(d) => typeio::output(&cx.io, a.atttypid, d)?,
        };
        vals.push(clip(s, 64));
    }
    if !table_perm && cols.is_empty() {
        return Ok(None);
    }
    let body = format!("({})", vals.join(", "));
    Ok(Some(if table_perm {
        body
    } else {
        format!("({}) = {body}", cols.join(", "))
    }))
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
            let mut e = crate::nodes::read::string_to_node(bin)?;
            crate::generated::expand_in_expr(cat, rel.oid, &mut e);
            tableoid_const(&mut e, rel.oid);
            Ok((c.conname.clone(), compile_checked(cx, &e, &layout)?))
        })
        .collect()
}

/// A CHECK constraint's `tableoid` is the table's OID (the only system
/// column it may read; ExecConstraints sets `tts_tableOid` first).
fn tableoid_const(e: &mut Expr, oid: storage::Oid) {
    if let Expr::Var(v) = e
        && v.varattno == -6
    {
        *e = Expr::Const(crate::nodes::Const {
            consttype: types::typoid::OID,
            consttypmod: -1,
            constcollid: 0,
            constlen: 4,
            value: Some(Datum::from_oid(oid)),
            location: v.location,
        });
        return;
    }
    for c in e.children_mut() {
        tableoid_const(c, oid);
    }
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
            .failing_row(cx, attrs, row)?;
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
    let mut e = e;
    e.detail = None;
    let plain = e.clone();
    e.failing_row(cx, attrs, row).unwrap_or(plain)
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

/// A row of `t` in the statement's table's columns.
fn in_main(t: &Target, row: &Row) -> Row {
    match &t.map {
        Some(map) => to_root(map, row),
        None => row.clone(),
    }
}

/// The RETURNING list reads OLD or NEW rows.
fn uses_old_new(returning: &[Expr]) -> bool {
    let mut found = false;
    for e in returning {
        crate::nodes::walk_expr(e, 0, &mut |x, _| {
            found |= match x {
                Expr::Var(v) => v.varreturningtype != ReturningType::Default,
                x => matches!(x, Expr::Returning(_)),
            };
            !found
        });
    }
    found
}

/// Whether RETURNING reads xmin, cmin, xmax or cmax of a written row.
fn uses_sys(returning: &[Expr]) -> bool {
    let mut found = false;
    for e in returning {
        crate::nodes::walk_expr(e, 0, &mut |x, _| {
            found |= matches!(x, Expr::Var(v) if (-5..=-2).contains(&v.varattno));
            !found
        });
    }
    found
}

/// The Layout entries for the system columns [`Mt::push_sys`] appends from
/// `base` on: the written row's, then OLD's and NEW's.
fn sys_layout(layout: &mut Layout, rti: usize, base: usize) {
    use super::expr::{NEW_VARNO, OLD_VARNO};
    for (k, bit) in [0, OLD_VARNO, NEW_VARNO].into_iter().enumerate() {
        for a in 0..4 {
            layout.insert((rti | bit, -2 - a as i16), base + 4 * k + a);
        }
    }
}

/// `convert_tuples_by_name` returns no map: the leaf's columns are the root's.
fn needs_no_conversion(t: &Target) -> bool {
    t.map.as_ref().is_none_or(|m| {
        m.len() == t.attrs.len() && m.iter().enumerate().all(|(i, &a)| a as usize == i + 1)
    })
}

/// A row RETURNING's OLD or NEW reads: columns, tid, tableoid.
type Side<'a> = Option<(&'a [Option<Datum>], Option<Tid>, storage::Oid)>;

/// RETURNING's OLD and NEW slots, from `ext` on in the row it evaluates
/// over: OLD's columns, NEW's, then ctid and tableoid of each and whether
/// each row exists (an absent row reads as NULLs, `ExecGetAllNullSlot`).
fn push_old_new(r: &mut Row, natts: usize, old: Side, new: Side) {
    for side in [&old, &new] {
        match side {
            Some((row, ..)) => r.extend(row.iter().cloned()),
            None => r.extend(std::iter::repeat_n(None, natts)),
        }
    }
    for side in [&old, &new] {
        match side {
            Some((_, tid, toid)) => {
                r.push(tid.map(tid_datum));
                r.push(Some(Datum::from_oid(*toid)));
            }
            None => r.extend([None, None]),
        }
    }
    for side in [&old, &new] {
        r.push(side.map(|_| Datum::from_bool(true)));
    }
}

/// The [`Layout`] entries for [`push_old_new`]'s slots.
fn old_new_layout(layout: &mut Layout, rti: usize, attrs: &[PgAttribute], ext: usize) {
    use super::expr::{NEW_VARNO, OLD_VARNO};
    let n = attrs.len();
    for (k, bit) in [OLD_VARNO, NEW_VARNO].into_iter().enumerate() {
        for (i, a) in attrs.iter().enumerate() {
            layout.insert((rti | bit, a.attnum), ext + k * n + i);
        }
        layout.insert((rti | bit, -1), ext + 2 * n + 2 * k);
        layout.insert((rti | bit, -6), ext + 2 * n + 2 * k + 1);
        layout.insert((rti | bit, 0), ext + 2 * n + 4 + k);
        // for ReturningExpr, which doesn't know its target
        layout.insert((bit, 0), ext + 2 * n + 4 + k);
    }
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
    .failing_row(cx, attrs, row)?;
    e.schema = cx
        .io
        .cat
        .namespace(rel.relnamespace)
        .map(|n| n.nspname.clone());
    e.table = Some(rel.relname.clone());
    Ok(e)
}

/// `ItemPointerSetInvalid`.
const INVALID_TID: Tid = (u32::MAX, 0);

/// `row` followed by its ctid and tableoid, which system columns read.
fn with_sys(row: &[Option<Datum>], tid: Tid, toid: storage::Oid) -> Row {
    let mut r = row.to_vec();
    r.push(Some(tid_datum(tid)));
    r.push(Some(Datum::from_oid(toid)));
    r
}

/// `ExecWithCheckOptions(WCO_VIEW_CHECK)`: the written row `r` (its
/// ctid and tableoid are what system columns read) must satisfy each
/// view's check option.
fn check_options(
    cx: &ExecCx,
    checks: &[(&str, ExprState)],
    attrs: &[PgAttribute],
    r: &mut Row,
    tid: Tid,
    toid: storage::Oid,
) -> Result<()> {
    if checks.is_empty() {
        return Ok(());
    }
    let n = r.len();
    r.push(Some(tid_datum(tid)));
    r.push(Some(Datum::from_oid(toid)));
    for (view, e) in checks {
        if !e.eval(r, cx, None)?.is_some_and(|v| v.as_bool()) {
            r.truncate(n);
            return Err(error!(
                sqlstate::WITH_CHECK_OPTION_VIOLATION,
                "new row violates check option for view \"%s\"", *view
            )
            .failing_row(cx, attrs, r)?);
        }
    }
    r.truncate(n);
    Ok(())
}

/// `ExecConstraints`, NOT NULL part.
pub(crate) fn check_not_null(
    cx: &ExecCx,
    rel: &PgClass,
    attrs: &[PgAttribute],
    row: &Row,
) -> Result<()> {
    for (a, v) in attrs.iter().zip(row) {
        if a.attnotnull
            && !a.attisdropped
            && if a.attgenerated == b'v' {
                virtual_value(cx, rel.oid, attrs, row, a)?.is_none()
            } else {
                v.is_none()
            }
        {
            let mut e = error!(
                sqlstate::NOT_NULL_VIOLATION,
                "null value in column \"%s\" of relation \"%s\" violates not-null constraint",
                &a.attname,
                &rel.relname
            )
            .failing_row(cx, attrs, row)?;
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

/// A VIRTUAL generated column's value in `row`, computed (the heap holds
/// NULL). ponytail: compiled per row; only NOT NULL virtual columns get here.
fn virtual_value(
    cx: &ExecCx,
    relid: storage::Oid,
    attrs: &[PgAttribute],
    row: &Row,
    a: &PgAttribute,
) -> Result<Option<Datum>> {
    let cat = cx.io.cat;
    let Some(d) = cat.attrdef(relid, a.attnum) else {
        return Ok(None);
    };
    let layout: Layout = attrs
        .iter()
        .enumerate()
        .map(|(i, a)| ((1, a.attnum), i))
        .collect();
    let e = crate::generated::with_collation(
        crate::nodes::read::string_to_node(&d.adbin)?,
        a.attcollation,
    );
    compile(cat, &e, &layout)?.eval(row, cx, None)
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
        TmFailure::BeingModified { .. } | TmFailure::WouldBlock => error!(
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
    desc: std::sync::Arc<[Attr]>,
    loc: storage::RelFileLocator,
    checks: Vec<(String, ExprState)>,
    /// The STORED generated columns: index into the row and expression.
    gens: Vec<(usize, ExprState)>,
    /// An inheritance child's attnum per parent column; `None` for the
    /// statement's own table.
    map: Option<Vec<i16>>,
    indexes: Vec<crate::indexcmds::IndexInfo>,
    /// The heap columns of indexes not ready for inserts yet (HOT-blocking).
    unready: Vec<i16>,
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
    // ExecInitResultRelation, ExecOpenIndices (not for DELETE)
    cx.check_other_temp(relid)?;
    cx.hold(relid);
    if operation != CmdType::Delete {
        for i in cat.indexes_of(relid) {
            cx.hold(i.indexrelid);
        }
    }
    let attrs = cat.columns(relid);
    let part_check = match operation {
        CmdType::Delete => None,
        _ if rel.relispartition => crate::partition::partition_check_as(cx, relid)?,
        _ => None,
    };
    if rel.relkind == b'p' {
        // A partitioned table: rows go to its partitions.
        return Ok(Target {
            rel,
            attrs,
            desc: cat.tuple_desc_shared(relid),
            loc: storage::RelFileLocator {
                spc: 0,
                db: 0,
                rel: 0,
                backend: None,
            },
            checks: Vec::new(),
            gens: Vec::new(),
            map,
            indexes: Vec::new(),
            unready: Vec::new(),
            trigs: RelTriggers::load(cx, relid)?,
            part_check,
        });
    }
    if rel.relkind == b'f' {
        // A foreign table: its wrapper writes, there is no storage.
        return Ok(Target {
            rel,
            attrs,
            desc: cat.tuple_desc_shared(relid),
            loc: storage::RelFileLocator {
                spc: 0,
                db: 0,
                rel: 0,
                backend: None,
            },
            checks: match operation {
                CmdType::Delete => Vec::new(),
                _ => check_constraints(cx, rel, attrs)?,
            },
            gens: match operation {
                CmdType::Delete => Vec::new(),
                _ => stored_generated(cx, relid, attrs)?,
            },
            map,
            indexes: Vec::new(),
            unready: Vec::new(),
            trigs: RelTriggers::load(cx, relid)?,
            part_check,
        });
    }
    check_writable(rel)?;
    let loc = cat.locator(cx.cluster, relid)?;
    if rel.relisshared && catalog::is_reread_shared(relid) {
        cx.xact.note_shared_catalogs();
    }
    note_fillfactor(cx.xact, loc, rel);
    if cx.xact.cluster().slots.logical_info_active() {
        note_replica_identity(cx.xact, cat, loc, rel);
    }
    cat.open_toast(cx.xact, loc, relid)?;
    Ok(Target {
        part_check,
        rel,
        attrs,
        desc: cat.tuple_desc_shared(relid),
        loc,
        checks: match operation {
            CmdType::Delete => Vec::new(),
            _ => check_constraints(cx, rel, attrs)?,
        },
        gens: match operation {
            CmdType::Delete => Vec::new(),
            _ => stored_generated(cx, relid, attrs)?,
        },
        map,
        indexes: match operation {
            CmdType::Delete => Vec::new(),
            _ => crate::indexcmds::open_indexes_as(cx, relid)?,
        },
        unready: match operation {
            CmdType::Delete => Vec::new(),
            _ => crate::indexcmds::unready_cols(cat, relid)?,
        },
        trigs: RelTriggers::load(cx, relid)?,
    })
}

/// The STORED generated columns' expressions, compiled over the new row.
pub(crate) fn stored_generated(
    cx: &ExecCx,
    relid: storage::Oid,
    attrs: &[PgAttribute],
) -> Result<Vec<(usize, ExprState)>> {
    let cat = cx.io.cat;
    if !attrs.iter().any(|a| a.attgenerated == b's') {
        return Ok(Vec::new());
    }
    let mut layout: Layout = attrs
        .iter()
        .enumerate()
        .map(|(i, a)| ((1, a.attnum), i))
        .collect();
    // tableoid, which the expression may read (computed over the row + it)
    layout.insert((1, -6), attrs.len());
    let mut out = Vec::new();
    for (i, a) in attrs.iter().enumerate() {
        if a.attgenerated == b's'
            && let Some(d) = cat.attrdef(relid, a.attnum)
        {
            let e = crate::generated::with_collation(
                crate::nodes::read::string_to_node(&d.adbin)?,
                a.attcollation,
            );
            // (the plan's own expression: a statement that reads no row never fails)
            out.push((i, super::expr::compile_checked(cx, &e, &layout)?));
        }
    }
    Ok(out)
}

/// `ExecComputeStoredGenerated`.
fn compute_stored(cx: &ExecCx, t: &Target, row: &mut Row) -> Result<()> {
    compute_generated(cx, t.rel, t.attrs, &t.gens, row)
}

/// [`compute_stored`] for any table: `gens` from [`stored_generated`].
pub(crate) fn compute_generated(
    cx: &ExecCx,
    rel: &PgClass,
    attrs: &[PgAttribute],
    gens: &[(usize, ExprState)],
    row: &mut Row,
) -> Result<()> {
    // a trigger's change to a VIRTUAL column doesn't stick
    for (v, a) in row.iter_mut().zip(attrs) {
        if a.attgenerated == b'v' {
            *v = None;
        }
    }
    if gens.is_empty() {
        return Ok(());
    }
    let mut ext = row.clone();
    ext.push(Some(Datum::from_oid(rel.oid)));
    for (i, e) in gens {
        row[*i] = e.eval(&ext, cx, None)?;
    }
    Ok(())
}

/// The tuple at `tid` if the statement sees it, or it is the version
/// EvalPlanQual locked and rechecked (fetched with `SnapshotAny`).
fn fetch_tuple(cx: &ExecCx, t: &Target, tid: Tid) -> Result<Option<storage::heap::HeapTuple>> {
    if cx.epq.latest.get() == Some((t.rel.oid, tid)) {
        return heapam::read_tuple(cx.cluster, t.loc, tid);
    }
    cx.xact.fetch(t.loc, tid, cx.snapshot)
}

/// An UPDATE's new row has NULL in the dropped columns, not the old
/// row's stored values.
// matches src/backend/executor/execExpr.c ExecBuildUpdateProjection
fn null_dropped(attrs: &[PgAttribute], row: &mut Row) {
    for (v, a) in row.iter_mut().zip(attrs) {
        if a.attisdropped {
            *v = None;
        }
    }
}

/// `GetTupleForTrigger`: the row at `tid` as the statement sees it.
fn fetch_row(cx: &ExecCx, t: &Target, tid: Tid) -> Result<Option<Row>> {
    let Some(tup) = fetch_tuple(cx, t, tid)? else {
        return Ok(None);
    };
    let natts = tup.natts();
    let mut r = tup.deform(cx.cluster, cx.io.cat, &t.desc)?;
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
    /// `WCO_RLS_CONFLICT_CHECK`s, then `WCO_VIEW_CONFLICT_CHECK`s
    /// (innermost view first) on the existing row, and the
    /// `WCO_RLS_UPDATE_CHECK`s of DO UPDATE's new row.
    checks: Checks<'p>,
}

/// Compiled [`WithCheckOption`]s.
type Checks<'p> = Vec<(&'p WithCheckOption, ExprState)>;

/// The `kinds` of `wcos`, compiled for rows laid out by `layout`.
fn compile_checks<'p>(
    cat: &catalog::CatalogSnapshot,
    wcos: &'p [WithCheckOption],
    kinds: &[WcoKind],
    layout: &Layout,
) -> Result<Checks<'p>> {
    (wcos.iter())
        .filter(|w| kinds.contains(&w.kind))
        .filter_map(|w| Some((w, w.qual.as_ref()?)))
        .map(|(w, e)| Ok((w, compile(cat, e, layout)?)))
        .collect()
}

/// `ExecWithCheckOptions` of the checks of `kind` (other than
/// `WCO_VIEW_CHECK`, see [`check_options`]) on `row`.
fn exec_checks(cx: &ExecCx, checks: &Checks, kind: WcoKind, row: &Row) -> Result<()> {
    for (w, e) in checks.iter().filter(|c| c.0.kind == kind) {
        if e.eval(row, cx, None)?.is_some_and(|v| v.as_bool()) {
            continue;
        }
        let rel = w.relname.as_str();
        let pol = w.polname.as_deref();
        let priv_ = sqlstate::INSUFFICIENT_PRIVILEGE;
        return Err(match (kind, pol) {
            (WcoKind::ViewConflictCheck, _) => error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "conflicting row is not visible through view \"%s\"", rel
            ),
            (WcoKind::RlsMergeUpdateCheck | WcoKind::RlsMergeDeleteCheck, Some(p)) => error!(
                priv_,
                "target row violates row-level security policy \"%s\" (USING expression) for table \"%s\"",
                p,
                rel
            ),
            (WcoKind::RlsMergeUpdateCheck | WcoKind::RlsMergeDeleteCheck, None) => error!(
                priv_,
                "target row violates row-level security policy (USING expression) for table \"%s\"",
                rel
            ),
            (WcoKind::RlsConflictCheck, Some(p)) => error!(
                priv_,
                "new row violates row-level security policy \"%s\" (USING expression) for table \"%s\"",
                p,
                rel
            ),
            (WcoKind::RlsConflictCheck, None) => error!(
                priv_,
                "new row violates row-level security policy (USING expression) for table \"%s\"",
                rel
            ),
            (_, Some(p)) => error!(
                priv_,
                "new row violates row-level security policy \"%s\" for table \"%s\"", p, rel
            ),
            (_, None) => error!(
                priv_,
                "new row violates row-level security policy for table \"%s\"", rel
            ),
        });
    }
    Ok(())
}

fn conflict_target<'p>(
    cx: &ExecCx,
    plan: &'p OnConflictPlan,
    main: &Target,
    rti: usize,
    wcos: &'p [WithCheckOption],
) -> Result<Conflict<'p>> {
    let cat = cx.io.cat;
    let attrs = main.attrs;
    // The clauses name the statement's table's columns; a partition's row
    // has its own (ExecInitPartitionInfo maps them: map_variable_attnos).
    let pos = |attno: i16| -> Option<usize> {
        match &main.map {
            Some(map) => map
                .get(attno as usize - 1)
                .filter(|&&m| m > 0)
                .map(|&m| m as usize - 1),
            None => Some(attno as usize - 1),
        }
    };
    let nroot = main.map.as_ref().map_or(attrs.len(), Vec::len);
    let mut layout = Layout::new();
    for attno in 1..=nroot as i16 {
        if let Some(i) = pos(attno) {
            layout.insert((rti, attno), i);
            layout.insert((plan.excl_rel_index, attno), attrs.len() + i);
        }
    }
    let arbiters = if plan.arbiters.is_empty() {
        (main.indexes.iter().enumerate())
            .filter(|(_, ix)| ix.checks_conflicts())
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
    let checks = compile_checks(
        cat,
        wcos,
        &[
            WcoKind::RlsConflictCheck,
            WcoKind::ViewConflictCheck,
            WcoKind::RlsUpdateCheck,
        ],
        &layout,
    )?;
    Ok(Conflict {
        plan,
        checks,
        arbiters,
        set: (plan.set.iter())
            .filter_map(|(n, e)| Some((pos(*n)?, e)))
            .map(|(i, e)| Ok((i, compile(cat, e, &layout)?)))
            .collect::<Result<_>>()?,
        set_cols: (0..attrs.len())
            .map(|i| plan.set.iter().any(|s| pos(s.0) == Some(i)))
            .collect(),
        where_clause: plan
            .where_clause
            .as_ref()
            .map(|e| compile(cat, e, &layout))
            .transpose()?,
    })
}

/// `ExecWithCheckOptions(WCO_RLS_CONFLICT_CHECK)` and
/// `(WCO_VIEW_CONFLICT_CHECK)`: the existing row must pass the policies
/// and be visible through each view the INSERT went through.
fn conflict_view_check(cx: &ExecCx, c: &Conflict, old: &Row, excluded: &Row) -> Result<()> {
    if c.checks.is_empty() {
        return Ok(());
    }
    let mut both = old.clone();
    both.extend(excluded.iter().cloned());
    exec_checks(cx, &c.checks, WcoKind::RlsConflictCheck, &both)?;
    exec_checks(cx, &c.checks, WcoKind::ViewConflictCheck, &both)
}

/// `ExecOnConflictSelect`: the existing row, if the WHERE condition holds.
fn select_row(
    cx: &ExecCx,
    t: &Target,
    c: &Conflict,
    tup: storage::heap::HeapTuple,
    excluded: &Row,
) -> Result<Option<(Row, Tid, Row)>> {
    let natts = tup.natts();
    let tid = tup.tid;
    let mut old = tup.deform(cx.cluster, cx.io.cat, &t.desc)?;
    for (i, v) in old.iter_mut().enumerate().skip(natts) {
        *v = t.attrs[i].missing_value();
    }
    conflict_view_check(cx, c, &old, excluded)?;
    let mut both = old.clone();
    both.extend(excluded.iter().cloned());
    if let Some(w) = &c.where_clause
        && !w.eval(&both, cx, None)?.is_some_and(|v| v.as_bool())
    {
        return Ok(None);
    }
    Ok(Some((old.clone(), tid, old)))
}

/// `ExecOnConflictUpdate` (and `ExecOnConflictSelect`): the row at `tid`
/// conflicts with the proposed `excluded`; it is locked, then the updated
/// row and its tid, or `Some(None)` if the WHERE condition says to leave
/// it. `None`: a concurrent transaction changed or deleted the row before
/// it was locked, start the insertion over.
#[allow(clippy::type_complexity)]
fn on_conflict_update(
    cx: &ExecCx,
    t: &Target,
    c: &Conflict,
    tid: Tid,
    excluded: &Row,
    after: &mut AfterQueue,
    main: &Target,
) -> Result<Option<Option<(Row, Tid, Row)>>> {
    use heapam::LockMode;
    let select = c.plan.action == OnConflictKind::Select;
    let Some(raw) = heapam::read_tuple(cx.cluster, t.loc, tid)? else {
        return Ok(None);
    };
    // made by this command (a second proposed row for the same key):
    // ExecOnConflictLockRow's TM_Invisible
    let ours = cx.xact.is_current(raw.xmin) && raw.cmin(cx.xact) >= cx.xact.command_id(false);
    // DO SELECT without a row lock reads it anyway.
    if select && c.plan.lock_strength == 0 {
        if !ours {
            check_tuple_visible(cx, t, &raw)?;
        }
        return select_row(cx, t, c, raw, excluded).map(Some);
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
    // ExecOnConflictLockRow, in ExecUpdateLockMode's mode (DO SELECT: its
    // FOR ... strength)
    let mode = match c.plan.lock_strength {
        1 => LockMode::KeyShare,
        2 => LockMode::Share,
        3 => LockMode::NoKeyExclusive,
        4 => LockMode::Exclusive,
        _ if crate::indexcmds::key_cols_in(&t.indexes, &c.set_cols) => LockMode::Exclusive,
        _ => LockMode::NoKeyExclusive,
    };
    let w = cx.wait(&t.rel.relname);
    let policy = storage::lmgr::WaitPolicy::Block;
    match heapam::lock_tuple(cx.xact, &w, policy, t.loc, tid, mode, cx.snapshot.curcid)? {
        Ok(()) => {}
        Err(TmFailure::SelfModified { cmax })
            if t.trigs.is_none() && cmax == cx.xact.command_id(false) =>
        {
            return Ok(Some(None));
        }
        Err(TmFailure::Updated { .. } | TmFailure::Deleted { .. }) if !cx.xact_snapshot => {
            return Ok(None);
        }
        Err(f) => return Err(concurrent(cx.xact_snapshot, true, f)),
    }
    let Some(tup) = heapam::read_tuple(cx.cluster, t.loc, tid)? else {
        return Ok(None);
    };
    check_tuple_visible(cx, t, &tup)?;
    if select {
        return select_row(cx, t, c, tup, excluded).map(Some);
    }
    let natts = tup.natts();
    let mut old = tup.deform(cx.cluster, cx.io.cat, &t.desc)?;
    for (i, v) in old.iter_mut().enumerate().skip(natts) {
        *v = t.attrs[i].missing_value();
    }
    conflict_view_check(cx, c, &old, excluded)?;
    let mut both = old.clone();
    both.extend(excluded.iter().cloned());
    if let Some(w) = &c.where_clause
        && !w.eval(&both, cx, None)?.is_some_and(|v| v.as_bool())
    {
        return Ok(Some(None));
    }
    let mut new = old.clone();
    for (i, e) in &c.set {
        new[*i] = e.eval(&both, cx, None)?;
    }
    null_dropped(t.attrs, &mut new);
    let upd = Some(&c.set_cols[..]);
    if let Some(rt) = &t.trigs
        && !rt.before_row(cx, BEFORE, UPDATE, Some(&old), Some(&mut new), upd)?
    {
        return Ok(Some(None));
    }
    compute_stored(cx, t, &mut new)?;
    if !c.checks.is_empty() {
        let mut both = new.clone();
        both.extend(excluded.iter().cloned());
        exec_checks(cx, &c.checks, WcoKind::RlsUpdateCheck, &both)?;
    }
    check_not_null(cx, t.rel, t.attrs, &new)?;
    check_checks(cx, t.rel, t.attrs, &t.checks, &new)?;
    let keys = crate::indexcmds::keys_updated(&t.indexes, &old, &new);
    let (hot_ok, summarized) = crate::indexcmds::hot_update(&t.indexes, &t.unready, &old, &new);
    let newtid =
        match heapam::update_wait(cx.xact, Some(&w), t.loc, tid, &t.desc, &new, keys, hot_ok)? {
            Ok(n) => n,
            // ExecUpdate's TM_SelfModified: already updated by this command
            // (a data-modifying WITH query the SET read), nothing to do.
            Err(TmFailure::SelfModified { cmax })
                if t.trigs.is_none() && cmax == cx.xact.command_id(false) =>
            {
                return Ok(Some(None));
            }
            Err(f) => return Err(concurrent(cx.xact_snapshot, true, f)),
        };
    let hot = hot_ok && newtid.0 == tid.0;
    cx.stat(|s, n| s.count_update(t.rel.oid, n, hot, newtid.0 != tid.0));
    let set = &c.set_cols;
    crate::indexcmds::update_entries(cx, t.loc, &t.indexes, &new, newtid, (hot, summarized), set)?;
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
    if let Some(m) = &main.trigs {
        after.capture(m, UPDATE, Some(&in_main(t, &old)), Some(&in_main(t, &new)));
    }
    Ok(Some(Some((new, newtid, old))))
}

/// `ExecCheckTupleVisible`: under REPEATABLE READ a conflicting row the
/// snapshot doesn't see (another transaction's, committed since) is a
/// serialization failure.
fn check_tuple_visible(cx: &ExecCx, t: &Target, tup: &storage::heap::HeapTuple) -> Result<()> {
    if cx.xact_snapshot
        && cx.xact.fetch(t.loc, tup.tid, cx.snapshot)?.is_none()
        && !cx.xact.is_current(tup.xmin)
    {
        return Err(error!(
            sqlstate::T_R_SERIALIZATION_FAILURE,
            "could not serialize access due to concurrent update"
        ));
    }
    Ok(())
}

/// Run a `Plan::ModifyTable`: the number of rows written and the
/// RETURNING rows.
pub fn run(cx: &ExecCx, plan: &Plan) -> Result<(u64, Vec<Row>)> {
    run_with(cx, plan, &mut |_| Ok(()))
}

/// [`run`], handing the RETURNING rows to `emit` before the AFTER triggers
/// fire (rows reach the receiver as ExecutePlan produces them).
pub fn run_with(
    cx: &ExecCx,
    plan: &Plan,
    emit: &mut dyn FnMut(&[Row]) -> Result<()>,
) -> Result<(u64, Vec<Row>)> {
    crate::fdw::check_result_rels(cx.io.cat, plan)?;
    // matches execMain.c standard_ExecutorStart: a data-modifying command
    // claims its command id even when it writes no rows
    cx.xact.command_id(true);
    let mut after = AfterQueue::default();
    let saved = cx.cte_after.replace(Some(after.clone()));
    let out = run_into(cx, plan, &mut after).and_then(|out| {
        // ExecPostprocessPlan: the WITH queries nothing read
        if std::ptr::eq(plan, cx.root) {
            cx.finish_modify_ctes()?;
        }
        Ok(out)
    });
    cx.cte_after.replace(saved);
    let out = out?;
    emit(&out.1)?;
    after.fire(cx)?;
    Ok(out)
}

/// What a ModifyTable keeps while it writes rows (`ModifyTableState`).
struct Mt<'c, 'p> {
    relid: storage::Oid,
    rti: usize,
    main: Rc<Target<'c>>,
    /// The inheritance children and partitions, by OID.
    others: Vec<(storage::Oid, Rc<Target<'c>>)>,
    router: Option<crate::partition::Router>,
    partitioned: bool,
    conflict: Option<Conflict<'p>>,
    leaf_conflicts: Vec<(storage::Oid, Conflict<'p>)>,
    /// The rows this statement changed (to tell those from rows its
    /// triggers changed).
    mine: storage::FastSet<(storage::Oid, Tid)>,
    after: AfterQueue,
    /// MERGE: a row changed twice is an error, not skipped.
    merge: bool,
    /// RETURNING reads OLD or NEW rows.
    want_old: bool,
    /// The row the last `write` replaced or deleted (in the statement's
    /// table's columns), its tid and tableoid; for RETURNING's OLD.
    old: Option<(Row, Tid, storage::Oid)>,
    /// The row-level security checks of new rows (and MERGE's of target
    /// rows), over the statement's table's columns.
    rls: Checks<'p>,
    /// MERGE: the view check options of rows INSERT and UPDATE actions write.
    view_checks: Vec<(&'p str, ExprState)>,
    /// INSERT ... ON CONFLICT DO UPDATE: routed partitions must allow UPDATE.
    on_conflict_update: bool,
    /// The last written row was routed to a partition needing no tuple
    /// conversion, so stock's slot stays virtual: no system columns.
    virtual_slot: bool,
    /// Set when `write` returned `None` because a concurrent transaction
    /// updated the row: the newest version, locked, for EvalPlanQual.
    epq_tid: Option<Tid>,
    /// Set when `write` returned `None` because a concurrent transaction
    /// deleted the row (READ COMMITTED): MERGE runs its NOT MATCHED
    /// actions then.
    gone: bool,
    /// RETURNING or the check options read the written row (a routed
    /// foreign partition's wrapper sends it back:
    /// postgresBeginForeignInsert's ri_WithCheckOptions, ri_returningList).
    want_returning: bool,
    /// The foreign members a direct modify scan changes
    /// (`ri_usesFdwDirectModify`).
    direct: Vec<storage::Oid>,
    /// The foreign result relations' wrapper state (`ri_FdwState`).
    fdw: std::collections::HashMap<storage::Oid, Box<dyn crate::fdw::ForeignModifyState>>,
    /// The foreign result relations (BeginForeignModify): `fdw` also holds
    /// the partitions rows were routed to (BeginForeignInsert).
    fdw_result: Vec<storage::Oid>,
    /// A foreign UPDATE/DELETE's old row: its remote ctid, and the whole
    /// row (in the table's own columns) where the statement reads it.
    fdw_old: Option<(Datum, Option<Row>)>,
}

/// `CheckValidResultRel`'s replica identity checks of the commands `relid`
/// is a result relation of.
fn check_replica_identity(cx: &ExecCx, relid: storage::Oid, ops: &[CmdType]) -> Result<()> {
    let cat = cx.io.cat;
    let Some(rel) = cat.rel(relid) else {
        return Ok(());
    };
    for &op in ops {
        crate::publicationcmds::check_cmd_replica_identity(cat, rel, op)?;
    }
    Ok(())
}

/// A plan the planner emptied (a constant-false WHERE): no result
/// relation but the root is initialized.
fn is_dummy(p: &Plan) -> bool {
    match p {
        Plan::Dummy { .. } => true,
        Plan::Result { child: Some(c), .. } => is_dummy(c),
        _ => false,
    }
}

/// MERGE's `%s command cannot affect row a second time`.
fn merge_twice() -> PgError {
    error!(
        sqlstate::CARDINALITY_VIOLATION,
        "%s command cannot affect row a second time", "MERGE"
    )
    .hint(
        "Ensure that not more than one source row matches any one target row.",
        vec![],
    )
}

/// The columns of `attrs` a target list (`Plan::Result` child of UPDATE)
/// gives new values: `(assigned, named in SET)`.
fn update_columns<'e>(
    attrs: &[PgAttribute],
    rti: usize,
    set: impl Iterator<Item = (&'e i16, &'e Expr)>,
) -> (Vec<bool>, Vec<bool>) {
    let (mut assigned, mut named) = (vec![false; attrs.len()], vec![false; attrs.len()]);
    for (&attno, e) in set {
        let plain = matches!(e, Expr::Var(v) if v.varno == rti && v.varattno == attno);
        assigned[attno as usize - 1] = !plain;
        named[attno as usize - 1] = true;
    }
    (assigned, named)
}

/// [`run`], its AFTER trigger events queued to `after` instead of fired.
pub(crate) fn run_into(
    cx: &ExecCx,
    plan: &Plan,
    after: &mut AfterQueue,
) -> Result<(u64, Vec<Row>)> {
    let out = run_rows(cx, plan, after)?;
    if let Plan::ModifyTable { relid, .. } = plan {
        catalog_written(cx, *relid)?;
    }
    Ok(out)
}

fn run_rows(cx: &ExecCx, plan: &Plan, after: &mut AfterQueue) -> Result<(u64, Vec<Row>)> {
    with_cols(cx, plan, || run_rows_inner(cx, plan, after))
}

/// Run `f` with `cx.modified_cols` set to `plan`'s target columns.
fn with_cols<T>(cx: &ExecCx, plan: &Plan, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let Plan::ModifyTable { attnums, .. } = plan else {
        unreachable!("not a ModifyTable")
    };
    // an INSERT's own columns were set from the statement's permissions
    let keep = matches!(
        plan,
        Plan::ModifyTable {
            operation: CmdType::Insert,
            ..
        }
    ) && !cx.modified_cols.borrow().is_empty();
    let saved = if keep {
        cx.modified_cols.borrow().clone()
    } else {
        cx.modified_cols.replace(attnums.clone())
    };
    let r = f();
    cx.modified_cols.replace(saved);
    r
}

/// A data-modifying WITH query under way: its rows come as its readers
/// pull them, and the rest when the statement finishes
/// (nodeModifyTable.c, execMain.c ExecPostprocessPlan).
pub(crate) struct CteRun<'c> {
    plan: &'c Plan,
    rows: Rows<'c, 'c>,
    /// Where its AFTER trigger events queue.
    pub(crate) after: AfterQueue,
}

impl<'c> CteRun<'c> {
    pub(crate) fn start(cx: &ExecCx<'c>, plan: &'c Plan, mut after: AfterQueue) -> Result<Self> {
        let rows = with_cols(cx, plan, || start_rows(cx, plan, &mut after))?;
        Ok(CteRun { plan, rows, after })
    }

    /// Its next RETURNING row; `None` when it is done.
    pub(crate) fn next(&mut self, cx: &ExecCx<'c>) -> Result<Option<Row>> {
        let r = match &mut self.rows {
            Rows::Done(_, rows) => rows.next(),
            Rows::Plain(p) => with_cols(cx, self.plan, || p.next(cx))?,
        };
        if r.is_none()
            && let Plan::ModifyTable { relid, .. } = self.plan
        {
            catalog_written(cx, *relid)?;
        }
        Ok(r)
    }
}

fn run_rows_inner<'c, 'p>(
    cx: &ExecCx<'c>,
    plan: &'p Plan,
    after: &mut AfterQueue,
) -> Result<(u64, Vec<Row>)> {
    match start_rows(cx, plan, after)? {
        Rows::Done(n, rows) => Ok((n, rows.collect())),
        Rows::Plain(mut p) => {
            let mut out = Vec::new();
            while let Some(r) = p.next(cx)? {
                out.push(r);
            }
            Ok((p.count, out))
        }
    }
}

/// A ModifyTable's RETURNING rows to come: a table's INSERT, UPDATE or
/// DELETE runs a row at a time, as its reader pulls (`ExecModifyTable`);
/// MERGE and views run to completion first.
pub(crate) enum Rows<'c, 'p> {
    Done(u64, std::vec::IntoIter<Row>),
    Plain(Box<Plain<'c, 'p>>),
}

/// A table's INSERT, UPDATE or DELETE under way (`ModifyTableState`).
pub(crate) struct Plain<'c, 'p> {
    plan: &'p Plan,
    mt: Mt<'c, 'p>,
    node: super::Node,
    ret: Vec<ExprState>,
    checks: Vec<(&'p str, ExprState)>,
    assigned: Vec<bool>,
    updated: Vec<bool>,
    nextras: usize,
    sys: bool,
    result_rtis: Vec<(storage::Oid, usize)>,
    set_cols: Option<Vec<bool>>,
    /// The rows written so far.
    pub(crate) count: u64,
    done: bool,
}

/// Start ModifyTable `plan`: BEFORE STATEMENT triggers fired, the input
/// plan initialized (`ExecInitModifyTable`).
fn start_rows<'c, 'p>(
    cx: &ExecCx<'c>,
    plan: &'p Plan,
    after: &mut AfterQueue,
) -> Result<Rows<'c, 'p>> {
    let Plan::ModifyTable {
        operation,
        relid,
        rti,
        attnums,
        returning,
        epq_marks,
        child,
        children,
        on_conflict,
        merge,
        wcos,
        fdw_modify,
        ..
    } = plan
    else {
        unreachable!("not a ModifyTable")
    };
    let cat = cx.io.cat;
    // ExecCheckXactReadOnly (execMain.c) lets temporary relations be modified
    if cx.read_only && !cat.rel(*relid).is_some_and(|r| r.relpersistence == b't') {
        let what = match operation {
            CmdType::Insert => "INSERT",
            CmdType::Update => "UPDATE",
            CmdType::Merge => "MERGE",
            _ => "DELETE",
        };
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction", what
        ));
    }
    if cat.rel(*relid).is_some_and(|r| r.relkind == b'v') {
        let (n, rows) = match merge {
            Some(m) => run_view_merge(cx, plan, m)?,
            None => run_view(cx, plan)?,
        };
        return Ok(Rows::Done(n, rows.into_iter()));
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
    let on_conflict_update = on_conflict
        .as_ref()
        .is_some_and(|oc| oc.action == OnConflictKind::Update);
    {
        let mut ops: Vec<CmdType> = match merge {
            Some(m) => (m.actions.iter())
                .filter_map(|a| match a.command {
                    parser::ast::CmdType::Update => Some(CmdType::Update),
                    parser::ast::CmdType::Delete => Some(CmdType::Delete),
                    _ => None,
                })
                .collect(),
            None => vec![*operation],
        };
        if on_conflict_update {
            ops.push(CmdType::Update);
        }
        check_replica_identity(cx, *relid, &ops)?;
        if !is_dummy(child) {
            for (o, _) in &others {
                check_replica_identity(cx, *o, &ops)?;
            }
        }
    }
    // Tuple routing (ExecSetupPartitionTupleRouting): INSERT into a
    // partitioned table, or an UPDATE moving rows between its partitions.
    let partitioned = main.rel.relkind == b'p';
    let inserts = *operation == CmdType::Insert
        || merge
            .as_ref()
            .is_some_and(|m| (m.actions.iter()).any(|a| a.command == parser::ast::CmdType::Insert));
    let mut router = None;
    if partitioned && inserts {
        router = Some(crate::partition::Router::for_insert(cat, *relid)?);
    }
    let attrs = main.attrs;
    let rls = if wcos.is_empty() {
        Vec::new()
    } else {
        // (the row, then its ctid and tableoid: see `with_sys`)
        let mut layout: Layout = (attrs.iter().enumerate())
            .map(|(i, a)| ((*rti, a.attnum), i))
            .collect();
        layout.insert((*rti, -1), attrs.len());
        layout.insert((*rti, -6), attrs.len() + 1);
        let kinds = [
            WcoKind::RlsInsertCheck,
            WcoKind::RlsUpdateCheck,
            WcoKind::RlsMergeUpdateCheck,
            WcoKind::RlsMergeDeleteCheck,
        ];
        compile_checks(cat, wcos, &kinds, &layout)?
    };
    // EvalPlanQual's result relations (`relsubs_blocked`) by table.
    let result_rtis: Vec<(storage::Oid, usize)> = std::iter::once((*relid, *rti))
        .chain(children.iter().map(|c| (c.relid, c.rti)))
        .collect();
    if let Some(m) = merge {
        let mut layout: Layout = (attrs.iter().enumerate())
            .map(|(i, a)| ((*rti, a.attnum), i))
            .collect();
        layout.insert((*rti, -1), attrs.len());
        layout.insert((*rti, -6), attrs.len() + 1);
        let view_checks = (wcos.iter())
            .filter(|w| w.kind == WcoKind::ViewCheck)
            .filter_map(|w| Some((w.relname.as_str(), w.qual.as_ref()?)))
            .map(|(n, e)| Ok((n, compile(cat, e, &layout)?)))
            .collect::<Result<_>>()?;
        let mut mt = Mt {
            relid: *relid,
            rti: *rti,
            main,
            others,
            router,
            partitioned,
            conflict: None,
            leaf_conflicts: Vec::new(),
            mine: Default::default(),
            after: after.clone(),
            merge: true,
            want_old: uses_old_new(returning),
            old: None,
            rls,
            view_checks,
            on_conflict_update,
            virtual_slot: false,
            epq_tid: None,
            gone: false,
            fdw: Default::default(),
            fdw_result: Vec::new(),
            fdw_old: None,
            want_returning: !returning.is_empty() || !wcos.is_empty(),
            direct: Vec::new(),
        };
        let key = super::instr::key(plan);
        let (n, rows) = run_merge(
            cx,
            &mut mt,
            m,
            returning,
            child,
            &result_rtis,
            key,
            epq_marks,
        )?;
        return Ok(Rows::Done(n, rows.into_iter()));
    }
    // RETURNING reads the row, then ctid and tableoid. (Not built for a
    // statement with neither RETURNING nor view checks: per statement.)
    let mut layout = Layout::new();
    let extras = if returning.is_empty() && wcos.is_empty() {
        Vec::new()
    } else {
        layout = (attrs.iter().enumerate())
            .map(|(i, a)| ((*rti, a.attnum), i))
            .collect();
        layout.insert((*rti, -1), attrs.len());
        layout.insert((*rti, -6), attrs.len() + 1);
        // then the FROM/USING tables' columns RETURNING reads
        let extras = match operation {
            CmdType::Insert => Vec::new(),
            _ => crate::analyze::returning_extras(*rti, returning),
        };
        for (i, v) in extras.iter().enumerate() {
            layout.insert((v.varno, v.varattno), attrs.len() + 2 + i);
        }
        extras
    };
    // (OLD/NEW appear only in RETURNING)
    if !returning.is_empty() {
        old_new_layout(&mut layout, *rti, attrs, attrs.len() + 2 + extras.len());
    }
    let sys = uses_sys(returning);
    if sys {
        let n = attrs.len();
        let old_len = if uses_old_new(returning) {
            2 * n + 6
        } else {
            0
        };
        sys_layout(&mut layout, *rti, n + 2 + extras.len() + old_len);
    }
    let ret: Vec<ExprState> = returning
        .iter()
        .map(|e| compile(cat, e, &layout))
        .collect::<Result<_>>()?;
    let checks: Vec<(&str, ExprState)> = (wcos.iter())
        .filter(|w| w.kind == crate::nodes::WcoKind::ViewCheck)
        .filter_map(|w| Some((w.relname.as_str(), w.qual.as_ref()?)))
        .map(|(n, e)| Ok((n, compile(cat, e, &layout)?)))
        .collect::<Result<_>>()?;
    // Columns given new values, whose Datums must be in storage format,
    // and the columns UPDATE's SET names (for UPDATE OF triggers): those
    // the analyzer filled in as plain copies have no location.
    let (assigned, mut updated): (Vec<bool>, Vec<bool>) = match (operation, &**child) {
        (CmdType::Insert, _) => {
            let a: Vec<bool> = attrs.iter().map(|a| attnums.contains(&a.attnum)).collect();
            (a.clone(), a)
        }
        (CmdType::Update, Plan::Result { tlist, .. }) => {
            update_columns(attrs, *rti, attnums.iter().zip(tlist))
        }
        // (an inheritance tree's rows come through an Append of the
        // children's projections: the SET columns are still named)
        (CmdType::Update, _) => {
            let mut named = vec![false; attrs.len()];
            for &a in attnums {
                named[a as usize - 1] = true;
            }
            (vec![false; attrs.len()], named)
        }
        _ => (vec![false; attrs.len()], vec![false; attrs.len()]),
    };
    // A stored generated column counts as updated when a column it uses is
    // (ExecGetExtraUpdatedCols), so UPDATE OF triggers on it fire.
    if *operation == CmdType::Update {
        let named = updated.clone();
        for (i, a) in attrs.iter().enumerate() {
            if matches!(a.attgenerated, b's' | b'v')
                && let Some(d) = cx.io.cat.attrdef(a.attrelid, a.attnum)
                && let Ok(e) = crate::nodes::read::string_to_node(&d.adbin)
                && e.vars()
                    .iter()
                    .any(|v| v.varattno > 0 && named.get(v.varattno as usize - 1) == Some(&true))
            {
                updated[i] = true;
            }
        }
    }
    let conflict = match on_conflict {
        Some(oc) if *operation == CmdType::Insert && !partitioned => {
            Some(conflict_target(cx, oc, &main, *rti, wcos)?)
        }
        _ => None,
    };
    // Per partition (ExecInitPartitionInfo's ON CONFLICT part).
    let mut leaf_conflicts: Vec<(storage::Oid, Conflict)> = Vec::new();
    if let (Some(oc), true) = (on_conflict, partitioned && *operation == CmdType::Insert) {
        for leaf in crate::plan::inherit::partition_leaves(cat, *relid)? {
            ensure_target(cx, &mut others, *relid, leaf, *operation)?;
            let t = others.iter().find(|o| o.0 == leaf).unwrap().1.clone();
            leaf_conflicts.push((leaf, conflict_target(cx, oc, &t, *rti, wcos)?));
        }
    }
    // fireBSTriggers
    let event = crate::trigger::event_of(*operation);
    let upd = Some(&updated[..]);
    let set_cols = on_conflict
        .as_ref()
        .filter(|_| on_conflict_update && (conflict.is_some() || !leaf_conflicts.is_empty()))
        .map(|c| {
            (1..=attrs.len() as i16)
                .map(|n| c.set.iter().any(|s| s.0 == n))
                .collect::<Vec<_>>()
        });
    if let Some(rt) = &main.trigs {
        rt.before_statement_once(cx, after, event, upd)?;
        if let Some(c) = &set_cols {
            rt.before_statement_once(cx, after, UPDATE, Some(c))?;
        }
    }
    let mt = Mt {
        relid: *relid,
        rti: *rti,
        main,
        others,
        router,
        partitioned,
        conflict,
        leaf_conflicts,
        mine: Default::default(),
        after: after.clone(),
        merge: false,
        want_old: uses_old_new(returning),
        old: None,
        rls,
        view_checks: Vec::new(),
        on_conflict_update,
        virtual_slot: false,
        epq_tid: None,
        gone: false,
        fdw: Default::default(),
        fdw_result: Vec::new(),
        fdw_old: None,
        want_returning: !returning.is_empty() || !wcos.is_empty(),
        direct: Vec::new(),
    };
    let mut mt = mt;
    // ExecInitModifyTable: BeginForeignModify of the foreign result
    // relations not modified directly
    crate::fdw::direct_members(child, &mut mt.direct);
    for (oid, private) in fdw_modify.iter().filter(|f| !mt.direct.contains(&f.0)) {
        crate::fdw::check_restricted(cx, *oid)?;
        mt.fdw.insert(
            *oid,
            crate::fdw::routine_by_relid(cat, *oid)?.begin_modify(cx, *oid, *operation, private)?,
        );
    }
    mt.fdw_result = mt.fdw.keys().copied().collect();
    if let Plan::SeqScan {
        fdw: Some(f),
        relid: srel,
        ..
    }
    | Plan::ForeignRel {
        fdw: f,
        relid: srel,
        ..
    } = &**child
        && f.operation.is_some()
    {
        // ExecInitForeignScan, ExecForeignScan of a direct modify: the
        // wrapper changes the rows, RETURNING reads what it sends back
        // (of a join: the table's columns, then the other relations'
        // ones, `direct_others`)
        crate::fdw::check_restricted(cx, *srel)?;
        let args = super::fdw_args(cx, f)?;
        let (n, got) =
            crate::fdw::routine_by_relid(cat, *srel)?.exec_direct(cx, *srel, &f.private, &args)?;
        let join = matches!(&**child, Plan::ForeignRel { .. });
        let others = match join {
            true => crate::fdw::direct_others(&|_| 0, *rti, returning),
            false => Vec::new(),
        };
        let at = |k: (usize, i16)| {
            (others.iter()).position(|o| matches!(o, Expr::Var(o) if (o.varno, o.varattno) == k))
        };
        // the other relations' whole rows the wrapper sent (NULL where an
        // outer join nulls them) after the columns; RETURNING's ROWs of
        // them read those
        let mut layout = layout.clone();
        let width = layout.values().max().map_or(0, |m| m + 1);
        let wholes: Vec<usize> = (others.iter())
            .filter_map(|o| match o {
                Expr::Var(v) if v.varattno == 0 => Some(v.varno),
                _ => None,
            })
            .collect();
        for (k, &r) in wholes.iter().enumerate() {
            layout.insert((r, 0), width + k);
        }
        let ret: Vec<ExprState> = match wholes.is_empty() {
            true => ret,
            false => (returning.iter())
                .map(|e| {
                    let mut e = e.clone();
                    whole_row_vars(&mut e, &wholes);
                    compile(cat, &e, &layout)
                })
                .collect::<Result<_>>()?,
        };
        let mut rows = Vec::new();
        // (a wrapper that fetched no columns: each row changed reads as
        // all NULL, get_returning_data's ExecStoreAllNullTuple)
        let mut got = got;
        if !ret.is_empty() && got.is_empty() {
            got = vec![Row::new(); n as usize];
        }
        for mut r in got {
            let vals = r.split_off(attrs.len().min(r.len()));
            r.resize(attrs.len(), None);
            r.push(None);
            // (stock's join scan slot has no table OID)
            r.push(Some(Datum::from_oid(if join { 0 } else { *srel })));
            for v in &extras {
                let val = match (at((v.varno, v.varattno)), at((v.varno, 0))) {
                    (Some(i), _) => vals.get(i).cloned().flatten(),
                    (None, Some(i)) => match vals.get(i).cloned().flatten() {
                        Some(w) => (super::record::deform_io(&cx.io, &w)?.vals)
                            .get(v.varattno as usize - 1)
                            .cloned()
                            .flatten(),
                        None => None,
                    },
                    _ => None,
                };
                r.push(val);
            }
            r.resize(width, None);
            for &w in &wholes {
                r.push(at((w, 0)).and_then(|i| vals.get(i).cloned().flatten()));
            }
            rows.push(
                ret.iter()
                    .map(|e| e.eval(&r, cx, None))
                    .collect::<Result<Row>>()?,
            );
        }
        if let Some(rt) = &mt.main.trigs {
            let mut after = mt.after.clone();
            after.add(cx, rt, 0, event, None, None, Some(&updated), (None, None))?;
        }
        return Ok(Rows::Done(n, rows.into_iter()));
    }
    let node = init(cx, child)?;
    Ok(Rows::Plain(Box::new(Plain {
        plan,
        mt,
        node,
        ret,
        checks,
        assigned,
        updated,
        nextras: extras.len(),
        sys,
        result_rtis,
        set_cols,
        count: 0,
        done: false,
    })))
}

impl<'c> Plain<'c, '_> {
    /// The next RETURNING row (rows without RETURNING are written on the
    /// way); `None` once the input ran out and AFTER STATEMENT triggers
    /// were queued.
    pub(crate) fn next(&mut self, cx: &ExecCx<'c>) -> Result<Option<Row>> {
        if self.done {
            return Ok(None);
        }
        let Plan::ModifyTable {
            operation,
            relid,
            rti,
            attnums,
            row: rl,
            epq_marks,
            child,
            children,
            ..
        } = self.plan
        else {
            unreachable!("not a ModifyTable")
        };
        let Plain {
            mt,
            node,
            ret,
            checks,
            assigned,
            updated,
            nextras,
            sys,
            result_rtis,
            count,
            ..
        } = self;
        let (attrs, sys, nextras) = (mt.main.attrs, *sys, *nextras);
        'rows: while let Some(mut input) = node.next(cx)? {
            cx.check_cancel()?;
            cx.epq.latest.set(None);
            let mut copies = Vec::new();
            let toid = (rl.tableoid)
                .filter(|_| !mt.direct.is_empty())
                .and_then(|i| input[i].as_ref().map(|d| d.as_oid()));
            let written = if let Some(toid) = toid.filter(|t| mt.direct.contains(t)) {
                // a row a direct modify scan changed: RETURNING reads the
                // row the wrapper sent (ExecModifyTable,
                // ri_usesFdwDirectModify)
                let sent = cx.direct_row.take().unwrap_or_default();
                let mut r = match (mt.others.iter().find(|o| o.0 == toid))
                    .and_then(|o| o.1.map.as_deref())
                {
                    Some(map) => to_root(map, &sent),
                    None => sent,
                };
                r.resize(attrs.len(), None);
                let extra_row = input[rl.extras..rl.extras + nextras].to_vec();
                ((r, (u32::MAX, 0), toid), extra_row)
            } else {
                loop {
                    let mut extra_row = Row::new();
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
                            extra_row = row[rl.extras..rl.extras + nextras].to_vec();
                            copies = (epq_marks.iter())
                                .map(|&(r, i, copy)| (r, row[rl.marks + i].clone(), copy))
                                .collect();
                            let ctid = row[rl.rowid].take().expect("ctid");
                            let tableoid = match rl.tableoid.filter(|_| !children.is_empty()) {
                                Some(i) => row[i].as_ref().expect("tableoid").as_oid(),
                                None => *relid,
                            };
                            let foreign = cat_foreign(cx, tableoid);
                            let whole = match (foreign, rl.wholerow) {
                                (true, Some(i)) => row[i].take(),
                                _ => None,
                            };
                            row.truncate(attnums.len());
                            let tid = tid_of(&ctid);
                            if foreign {
                                // a foreign table's old row: the remote ctid, and
                                // the whole row for its triggers
                                // (an inheritance member's whole row is its own;
                                // the new row starts as its columns of the parent's)
                                let old = match whole {
                                    Some(w) => Some(super::record::deform_io(&cx.io, &w)?.vals),
                                    None => None,
                                };
                                let member = (mt.others.iter().find(|o| o.0 == tableoid))
                                    .and_then(|o| o.1.map.as_deref());
                                let mut new = match (&old, member) {
                                    (Some(o), Some(map)) => to_root(map, o),
                                    (Some(o), None) => o.clone(),
                                    (None, _) => vec![None; attrs.len()],
                                };
                                for (v, &a) in row.into_iter().zip(attnums) {
                                    new[a as usize - 1] = v;
                                }
                                mt.fdw_old = Some((ctid, old));
                                (new, Some(tid), tableoid)
                            } else {
                                // The old row, with the new values over it (UPDATE), or
                                // for RETURNING (DELETE).
                                let row = if *operation == CmdType::Update || !ret.is_empty() {
                                    let Some(mut old) = mt.old_row(cx, tableoid, tid)? else {
                                        continue 'rows;
                                    };
                                    for (v, &a) in row.into_iter().zip(attnums) {
                                        old[a as usize - 1] = v;
                                    }
                                    old
                                } else {
                                    row
                                };
                                (row, Some(tid), tableoid)
                            }
                        }
                    };
                    if let Some(w) =
                        mt.write(cx, *operation, row, old, tableoid, assigned, updated)?
                    {
                        break (w, extra_row);
                    }
                    let Some(ntid) = mt.epq_tid.take() else {
                        continue 'rows;
                    };
                    // EvalPlanQual (execMain.c): the plan's row again, with the newest
                    // version of the target row in place of the old one; none if it
                    // no longer qualifies.
                    let target_rti = (result_rtis.iter().rev())
                        .find(|r| r.0 == tableoid)
                        .map_or(*rti, |r| r.1);
                    let Some(r) = epq_row(cx, child, result_rtis, target_rti, ntid, &copies)?
                    else {
                        continue 'rows;
                    };
                    cx.epq.latest.set(Some((tableoid, ntid)));
                    input = r;
                }
            };
            cx.epq.latest.set(None);
            let ((mut r, tid, toid), extra_row) = written;
            *count += 1;
            if *operation != CmdType::Delete {
                check_options(cx, checks, attrs, &mut r, tid, toid)?;
            }
            if !ret.is_empty() {
                let old = mt.old.take();
                let old_ids = old.as_ref().map(|(_, t, o)| (*t, *o));
                let mut ext = Row::new();
                if mt.want_old {
                    let new = (*operation != CmdType::Delete).then_some((&r[..], Some(tid), toid));
                    let old = old
                        .as_ref()
                        .map(|(row, tid, toid)| (row.as_slice(), Some(*tid), *toid));
                    push_old_new(&mut ext, attrs.len(), old, new);
                }
                r.push(Some(tid_datum(tid)));
                r.push(Some(Datum::from_oid(toid)));
                r.extend(extra_row);
                r.extend(ext);
                if sys {
                    let new = (*operation != CmdType::Delete).then_some((tid, toid));
                    mt.push_sys(cx, &mut r, new, old_ids, (tid, toid))?;
                }
                return Ok(Some(
                    ret.iter()
                        .map(|e| e.eval(&r, cx, None))
                        .collect::<Result<Row>>()?,
                ));
            }
        }
        self.done = true;
        // ExecEndModifyTable: EndForeignModify
        for s in self.mt.fdw.values_mut() {
            s.end(cx)?;
        }
        // fireASTriggers, then AfterTriggerEndQuery
        let mt = &mut self.mt;
        let event = crate::trigger::event_of(*operation);
        if let Some(rt) = &mt.main.trigs {
            if let Some(c) = &self.set_cols {
                mt.after
                    .add(cx, rt, 0, UPDATE, None, None, Some(c), (None, None))?;
            }
            mt.after.add(
                cx,
                rt,
                0,
                event,
                None,
                None,
                Some(&self.updated),
                (None, None),
            )?;
        }
        Ok(None)
    }
}

/// The whole-row ROWs of relations `wholes` in `e` as their whole-row
/// Vars (a direct modify of a join reads them as the wrapper sent them).
fn whole_row_vars(e: &mut Expr, wholes: &[usize]) {
    if let Expr::Row(r) = e
        && r.wholerow.2 == 0
        && wholes.contains(&r.wholerow.0)
    {
        *e = crate::analyze::var(r.wholerow.0, 0, r.row_typeid, -1, 0);
        return;
    }
    for c in e.children_mut() {
        whole_row_vars(c, wholes);
    }
}

/// Is `relid` a foreign table?
fn cat_foreign(cx: &ExecCx, relid: storage::Oid) -> bool {
    cx.io.cat.rel(relid).is_some_and(|r| r.relkind == b'f')
}

/// `EvalPlanQual`: the first row of `plan` run again with the scans of the
/// result relations `rtis` returning only `tid` (for `target`) or nothing
/// (`EvalPlanQualBegin`, `EvalPlanQualNext`); the relations in `marks`
/// return the row the plan's row had of them (`EvalPlanQualFetchRowMark`):
/// the whole row kept (`ROW_MARK_COPY`) or the table's row version at the
/// ctid kept (`ROW_MARK_REFERENCE`); none where that is NULL.
fn epq_row(
    cx: &ExecCx,
    plan: &Plan,
    rtis: &[(storage::Oid, usize)],
    target: usize,
    tid: Tid,
    marks: &[(usize, Option<Datum>, bool)],
) -> Result<Option<Row>> {
    let mut map = super::EpqScans {
        by_rti: (rtis.iter())
            .map(|&(_, r)| (r, (r == target).then_some(tid)))
            .collect(),
        ..Default::default()
    };
    for (r, d, copy) in marks {
        if *copy {
            map.by_copy.insert(*r, d.clone());
        } else {
            map.by_rti.insert(*r, d.as_ref().map(tid_of));
        }
    }
    let saved = cx.epq.scans.replace(Some(map));
    let r = init(cx, plan).and_then(|mut n| n.next(cx));
    cx.epq.scans.replace(saved);
    r
}

/// One MERGE action, ready to run (`MergeActionState`).
struct MergeActionState<'p> {
    action: &'p crate::nodes::MergeAction,
    qual: Option<ExprState>,
    /// The new values by column position (UPDATE: the SET columns only).
    set: Vec<(usize, ExprState)>,
    assigned: Vec<bool>,
}

/// MERGE (`ExecMerge`, `ExecMergeMatched`, `ExecMergeNotMatched`): per
/// joined row, the first action of its kind whose condition holds.
#[allow(clippy::too_many_arguments)]
fn run_merge<'c>(
    cx: &ExecCx<'c>,
    mt: &mut Mt<'c, '_>,
    m: &crate::nodes::MergePlan,
    returning: &[Expr],
    child: &Plan,
    result_rtis: &[(storage::Oid, usize)],
    key: usize,
    epq_marks: &[(usize, usize, bool)],
) -> Result<(u64, Vec<Row>)> {
    let inherited = result_rtis.len() > 1;
    // the source's row marks out of a child row, which ends with them,
    // then the target's tableoid (inherited) and ctid
    let take_copies = |row: &mut Row| -> Vec<(usize, Option<Datum>, bool)> {
        let tail = row.split_off(row.len() - 1 - usize::from(inherited));
        let marks = row.split_off(row.len() - epq_marks.len());
        row.extend(tail);
        (epq_marks.iter())
            .map(|&(r, i, copy)| (r, marks[i].clone(), copy))
            .collect()
    };
    use parser::ast::{CmdType as Cmd, MergeMatchKind as K};
    let cat = cx.io.cat;
    let attrs = mt.main.attrs;
    let (natts, rti) = (attrs.len(), mt.rti);
    // A child row in the layout below: the ctid moved last and the target
    // row (fetched by it, ExecMergeMatched; NULLs when none matched) first.
    let with_target = |mt: &Mt, row: &mut Row| -> Result<()> {
        if m.ctid_first {
            let ctid = row.remove(0);
            row.push(ctid);
        }
        let n = row.len();
        let old = match &row[n - 1] {
            Some(t) => {
                let toid = match inherited {
                    true => row[n - 2].as_ref().map_or(mt.relid, |d| d.as_oid()),
                    false => mt.relid,
                };
                mt.old_row(cx, toid, tid_of(t))?
            }
            None => None,
        };
        row.splice(0..0, old.unwrap_or_else(|| vec![None; natts]));
        Ok(())
    };
    // The child row: target columns, then the other Vars.
    let mut jl: Layout = attrs
        .iter()
        .enumerate()
        .map(|(i, a)| ((rti, a.attnum), i))
        .collect();
    for (i, k) in m.cols.iter().enumerate() {
        jl.insert(*k, natts + i);
    }
    let marker = m.source_present.as_ref().map(|_| natts + m.cols.len());
    let join_cond = (m.join_condition.as_ref())
        .map(|e| compile(cat, e, &jl))
        .transpose()?;
    let mut actions = Vec::new();
    for a in &m.actions {
        let set = (a.target_list.iter())
            .map(|t| Ok((t.resno as usize - 1, compile(cat, &t.expr, &jl)?)))
            .collect::<Result<Vec<_>>>()?;
        let mut assigned = vec![false; natts];
        for (i, _) in &set {
            assigned[*i] = true;
        }
        actions.push(MergeActionState {
            action: a,
            qual: a.qual.as_ref().map(|e| compile(cat, e, &jl)).transpose()?,
            set,
            assigned,
        });
    }
    // RETURNING: the written row, its ctid and tableoid, the action's
    // name, then the child row.
    let base = natts + 3;
    let mut rl: Layout = attrs
        .iter()
        .enumerate()
        .map(|(i, a)| ((rti, a.attnum), i))
        .collect();
    for (i, k) in m.cols.iter().enumerate() {
        rl.insert(*k, base + natts + i);
    }
    rl.insert((rti, -1), natts);
    rl.insert((rti, -6), natts + 1);
    rl.insert((0, 0), natts + 2);
    let input_len = natts + m.cols.len() + usize::from(marker.is_some());
    old_new_layout(&mut rl, rti, attrs, base + input_len);
    let sys = uses_sys(returning);
    if sys {
        let old_len = if uses_old_new(returning) {
            2 * natts + 6
        } else {
            0
        };
        sys_layout(&mut rl, rti, base + input_len + old_len);
    }
    let ret: Vec<ExprState> = returning
        .iter()
        .map(|e| compile(cat, e, &rl))
        .collect::<Result<_>>()?;
    // fireBSTriggers: one per kind of action.
    let has = |c: Cmd| m.actions.iter().any(|a| a.command == c);
    let mut upd_cols = vec![false; natts];
    for a in actions.iter().filter(|a| a.action.command == Cmd::Update) {
        for (u, &s) in upd_cols.iter_mut().zip(&a.assigned) {
            *u |= s;
        }
    }
    if let Some(rt) = &mt.main.trigs {
        if has(Cmd::Insert) {
            rt.before_statement_once(cx, &mt.after, INSERT, None)?;
        }
        if has(Cmd::Update) {
            rt.before_statement_once(cx, &mt.after, UPDATE, Some(&upd_cols))?;
        }
        if has(Cmd::Delete) {
            rt.before_statement_once(cx, &mt.after, DELETE, None)?;
        }
    }
    let mut node = init(cx, child)?;
    let (mut count, mut out) = (0u64, Vec::new());
    let mut counts = [0f64; 3];
    while let Some(mut input) = node.next(cx)? {
        cx.check_cancel()?;
        cx.epq.latest.set(None);
        with_target(mt, &mut input)?;
        let copies = take_copies(&mut input);
        // ExecMergeMatched's `lmerge_matched:` (the newest version of a
        // row a concurrent transaction updated) and its NOT MATCHED retry
        let mut not_matched = false;
        // a MATCHED row EvalPlanQual found no longer joining: its source
        // row gets the NOT MATCHED [BY TARGET] actions after (a full
        // join's two not matched rows)
        let mut was_matched: Option<Row> = None;
        'lmerge: loop {
            let ctid = input.pop().flatten();
            let tableoid = match inherited {
                true => input.pop().flatten().map(|d| d.as_oid()),
                false => Some(mt.relid),
            };
            let kind = match &ctid {
                _ if not_matched => K::NotMatchedByTarget,
                None => K::NotMatchedByTarget,
                Some(_) => {
                    let present = match (marker, &join_cond) {
                        (Some(i), _) => input[i].is_some(),
                        (None, Some(c)) => c.eval(&input, cx, None)?.is_some_and(|v| v.as_bool()),
                        (None, None) => true,
                    };
                    if present {
                        K::Matched
                    } else {
                        K::NotMatchedBySource
                    }
                }
            };
            for a in actions.iter().filter(|a| a.action.match_kind == kind) {
                if let Some(q) = &a.qual
                    && !q.eval(&input, cx, None)?.is_some_and(|v| v.as_bool())
                {
                    continue;
                }
                let (op, name, slot) = match a.action.command {
                    Cmd::Insert => (CmdType::Insert, "INSERT", 0),
                    Cmd::Update => (CmdType::Update, "UPDATE", 1),
                    Cmd::Delete => (CmdType::Delete, "DELETE", 2),
                    _ => break,
                };
                // the UPDATE/DELETE policies' USING on the target row
                if op != CmdType::Insert && !mt.rls.is_empty() {
                    let k = match op {
                        CmdType::Update => WcoKind::RlsMergeUpdateCheck,
                        _ => WcoKind::RlsMergeDeleteCheck,
                    };
                    let tid = ctid.as_ref().map_or(INVALID_TID, tid_of);
                    let r = with_sys(&input[..natts], tid, tableoid.unwrap_or(mt.relid));
                    exec_checks(cx, &mt.rls, k, &r)?;
                }
                let mut row: Row = match op {
                    CmdType::Insert => vec![None; natts],
                    _ => input[..natts].to_vec(),
                };
                for (i, e) in &a.set {
                    row[*i] = e.eval(&input, cx, None)?;
                }
                let (old, toid) = match op {
                    CmdType::Insert => (None, mt.relid),
                    _ => (
                        ctid.as_ref().map(tid_of),
                        tableoid.expect("tableoid of a matched row"),
                    ),
                };
                let Some((mut r, tid, toid)) =
                    mt.write(cx, op, row, old, toid, &a.assigned, &a.assigned)?
                else {
                    if std::mem::take(&mut mt.gone) && kind == K::Matched {
                        // deleted meanwhile: the NOT MATCHED [BY TARGET] actions
                        // (for NOT MATCHED BY SOURCE neither row exists now)
                        not_matched = true;
                        input.extend(
                            tableoid
                                .filter(|_| inherited)
                                .map(Datum::from_oid)
                                .map(Some),
                        );
                        input.push(None);
                        continue 'lmerge;
                    }
                    if let Some(ntid) = mt.epq_tid.take() {
                        let toid = tableoid.unwrap_or(mt.relid);
                        let target_rti = (result_rtis.iter().rev())
                            .find(|r| r.0 == toid)
                            .map_or(rti, |r| r.1);
                        let mut r = epq_row(cx, child, result_rtis, target_rti, ntid, &copies)?;
                        // (the newest version is what the target row is read from)
                        cx.epq.latest.set(Some((toid, ntid)));
                        if let Some(r) = &mut r {
                            with_target(mt, r)?;
                            take_copies(r);
                        }
                        match r {
                            Some(r) if r.last().is_some_and(Option::is_some) => {
                                let old = std::mem::replace(&mut input, r);
                                if kind == K::Matched {
                                    was_matched = Some(old);
                                }
                            }
                            // the target row no longer joins: NOT MATCHED
                            _ => {
                                cx.epq.latest.set(None);
                                not_matched = true;
                                input.extend(
                                    tableoid
                                        .filter(|_| inherited)
                                        .map(Datum::from_oid)
                                        .map(Some),
                                );
                                input.push(None);
                            }
                        }
                        continue 'lmerge;
                    }
                    break;
                };
                count += 1;
                counts[slot] += 1.0;
                if op != CmdType::Delete {
                    check_options(cx, &mt.view_checks, attrs, &mut r, tid, toid)?;
                }
                if !ret.is_empty() {
                    r.push(Some(tid_datum(tid)));
                    r.push(Some(Datum::from_oid(toid)));
                    r.push(Some(Datum::from_bytes(name.as_bytes().to_vec())));
                    r.extend(input.iter().cloned());
                    let mut old_ids = None;
                    if mt.want_old {
                        let old = mt.old.take();
                        old_ids = old.as_ref().map(|(_, t, o)| (*t, *o));
                        let old = old
                            .as_ref()
                            .map(|(row, tid, toid)| (row.as_slice(), Some(*tid), *toid));
                        let new = (op != CmdType::Delete).then_some((&r[..natts], Some(tid), toid));
                        let mut ext = Row::new();
                        push_old_new(&mut ext, natts, old, new);
                        r.extend(ext);
                    }
                    if sys {
                        let new = (op != CmdType::Delete).then_some((tid, toid));
                        mt.push_sys(cx, &mut r, new, old_ids, (tid, toid))?;
                    }
                    out.push(
                        ret.iter()
                            .map(|e| e.eval(&r, cx, None))
                            .collect::<Result<Row>>()?,
                    );
                }
                break;
            }
            if let Some(orig) = was_matched.take()
                && kind == K::NotMatchedBySource
            {
                // (InstrUpdateTupleCount: counted as two rows of the join)
                if let Some(i) = &cx.instr {
                    i.with(i.resolve(child), |n| n.ntuples += 1.0);
                }
                input = orig;
                not_matched = true;
                input.extend(
                    tableoid
                        .filter(|_| inherited)
                        .map(Datum::from_oid)
                        .map(Some),
                );
                input.push(None);
                continue 'lmerge;
            }
            break 'lmerge;
        }
    }
    if let Some(instr) = &cx.instr {
        instr.with(key, |i| i.merged = counts);
    }
    // fireASTriggers
    if let Some(rt) = &mt.main.trigs {
        if has(Cmd::Delete) {
            mt.after
                .add(cx, rt, 0, DELETE, None, None, None, (None, None))?;
        }
        if has(Cmd::Update) {
            mt.after
                .add(cx, rt, 0, UPDATE, None, None, Some(&upd_cols), (None, None))?;
        }
        if has(Cmd::Insert) {
            mt.after
                .add(cx, rt, 0, INSERT, None, None, None, (None, None))?;
        }
    }
    Ok((count, out))
}

impl<'c> Mt<'c, '_> {
    /// `ExecInsert` / `ExecUpdate` / `ExecDelete` of one row: `row` is the
    /// new row (the old one for DELETE) in the statement's table's
    /// columns, `old` the old row's tid, `tableoid` the table it is in.
    /// The written row (in the statement's table's columns), its tid and
    /// table, or `None` if nothing was written.
    /// The row at `tid` of the table `tableoid` (the statement's own or one
    /// of its inheritance children), in the statement's table's columns.
    fn old_row(&self, cx: &ExecCx, tableoid: storage::Oid, tid: Tid) -> Result<Option<Row>> {
        let t = match self.others.iter().find(|o| o.0 == tableoid) {
            Some((_, t)) => t,
            None => &self.main,
        };
        Ok(fetch_row(cx, t, tid)?.map(|r| match &t.map {
            Some(map) => to_root(map, &r),
            None => r,
        }))
    }

    /// xmin, cmin, xmax and cmax of the tuple at `tid` (what a scan shows).
    fn sys_values(&self, cx: &ExecCx, toid: storage::Oid, tid: Tid) -> Result<[Option<Datum>; 4]> {
        let t = match self.others.iter().find(|o| o.0 == toid) {
            Some((_, t)) => t,
            None => &self.main,
        };
        let Some(h) = storage::heapam::read_tuple(cx.cluster, t.loc, tid)? else {
            return Ok([None, None, None, None]);
        };
        Ok([
            Some(Datum::from_oid(h.xmin)),
            Some(Datum::from_oid(h.cid)),
            Some(Datum::from_oid(h.xmax)),
            Some(Datum::from_oid(h.cid)),
        ])
    }

    /// RETURNING's system columns (see [`sys_layout`]): the written row
    /// (for DELETE, the deleted one), then OLD's and NEW's.
    fn push_sys(
        &self,
        cx: &ExecCx,
        r: &mut Row,
        new: Option<(Tid, storage::Oid)>,
        old: Option<(Tid, storage::Oid)>,
        main: (Tid, storage::Oid),
    ) -> Result<()> {
        if self.virtual_slot {
            // matches execExprInterp.c ExecEvalSysVar / tuptable.c tts_virtual_getsysattr
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot retrieve a system column in this context"
            ));
        }
        for ids in [Some(main), old, new] {
            match ids {
                Some((tid, toid)) => r.extend(self.sys_values(cx, toid, tid)?),
                None => r.extend([None, None, None, None]),
            }
        }
        Ok(())
    }

    /// `table_tuple_lock(..., TUPLE_LOCK_FLAG_FIND_LAST_VERSION)` of the
    /// row at `tid` a committed transaction changed: `None` to skip it
    /// (deleted, or changed by this command), else `epq_tid` set to the
    /// newest version for the caller's EvalPlanQual.
    fn epq_lock<T>(
        &mut self,
        cx: &ExecCx,
        t: &Target,
        tid: Tid,
        mode: heapam::LockMode,
        update: bool,
    ) -> Result<Option<T>> {
        if let Some(ntid) = self.lock_for_trigger(cx, t, tid, mode, update)? {
            self.epq_tid = Some(ntid);
        }
        Ok(None)
    }

    /// GetTupleForTrigger's lock: the tid of the version locked (the
    /// newest under READ COMMITTED), `None` if the row is gone or this
    /// command changed it.
    fn lock_for_trigger(
        &mut self,
        cx: &ExecCx,
        t: &Target,
        tid: Tid,
        mode: heapam::LockMode,
        update: bool,
    ) -> Result<Option<Tid>> {
        let w = cx.wait(&t.rel.relname);
        let policy = storage::lmgr::WaitPolicy::Block;
        let cid = cx.snapshot.curcid;
        let r = if cx.xact_snapshot {
            heapam::lock_tuple(cx.xact, &w, policy, t.loc, tid, mode, cid)?.map(|_| tid)
        } else {
            heapam::lock_latest(cx.xact, &w, policy, t.loc, tid, mode, cid)?
        };
        match r {
            Ok(ntid) => Ok(Some(ntid)),
            Err(TmFailure::Deleted { .. }) if !cx.xact_snapshot => {
                self.gone = true;
                Ok(None)
            }
            // (ExecMergeMatched: following the chain to a version this
            // command changed)
            Err(TmFailure::SelfModified { cmax }) if cmax == cx.xact.command_id(false) => {
                if self.merge {
                    return Err(merge_twice());
                }
                Ok(None)
            }
            Err(f) => Err(concurrent(cx.xact_snapshot, update, f)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn write(
        &mut self,
        cx: &ExecCx<'c>,
        operation: CmdType,
        row: Row,
        old: Option<Tid>,
        tableoid: storage::Oid,
        assigned: &[bool],
        updated: &[bool],
    ) -> Result<Option<(Row, Tid, storage::Oid)>> {
        let cat = cx.io.cat;
        let main = self.main.clone();
        let attrs = main.attrs;
        let relid = self.relid;
        let event = crate::trigger::event_of(operation);
        let upd = Some(updated);
        self.old = None;
        // ExecFindPartition: a partition written directly is checked
        // before routing.
        let (tableoid, routed) = match &self.router {
            Some(r) if operation == CmdType::Insert => {
                if main.rel.relispartition && !part_ok(cx, &main, &row)? {
                    return Err(partition_error(cx, main.rel, attrs, &row)?);
                }
                let (leaf, lrow) = r.route(cx, &row)?;
                ensure_target(cx, &mut self.others, relid, leaf, operation)?;
                if self.on_conflict_update {
                    check_replica_identity(cx, leaf, &[CmdType::Update])?;
                }
                (leaf, Some(lrow))
            }
            _ => (tableoid, None),
        };
        let tt: Rc<Target> = match self.others.iter().find(|o| o.0 == tableoid) {
            Some((_, t)) => t.clone(),
            None => main.clone(),
        };
        let t: &Target = &tt;
        if t.rel.relkind == b'f' {
            return self.write_foreign(cx, &tt, operation, row, routed, upd);
        }
        // ExecInsert (execPartition.c): a tuple needing no conversion stays in the
        // plan's virtual slot, which has no system columns.
        self.virtual_slot = routed.is_some() && needs_no_conversion(t);
        // the updated columns, as the child's attribute numbers
        // (ExecGetUpdatedCols)
        let leaf_updated: Vec<bool>;
        let upd = match &t.map {
            Some(map) if operation == CmdType::Update => {
                let mut v = vec![false; t.attrs.len()];
                for (i, &m) in map.iter().enumerate() {
                    if m > 0 && updated.get(i) == Some(&true) {
                        v[m as usize - 1] = true;
                    }
                }
                leaf_updated = v;
                Some(&leaf_updated[..])
            }
            _ => upd,
        };
        if operation != CmdType::Delete {
            for ((a, v), &new) in attrs.iter().zip(&row).zip(assigned) {
                if new
                    && v.is_some()
                    && !a.attbyval
                    && cat.type_io(a.atttypid).is_none()
                    && cat
                        .typ(cat.base_type(a.atttypid))
                        .is_none_or(|t| !crate::exec::typeio::user_base_type(t))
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
                let Some(tup) = fetch_tuple(cx, t, tid)? else {
                    return Ok(None);
                };
                let natts = tup.natts();
                let mut full = tup.deform(cx.cluster, cx.io.cat, &t.desc)?;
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
        if operation == CmdType::Update {
            null_dropped(t.attrs, &mut wrow);
        }
        // Row triggers see the old row (GetTupleForTrigger).
        let trig = t.trigs.as_ref();
        // GetTupleForTrigger: BEFORE ROW triggers get the row locked
        // first, under READ COMMITTED its newest version (rechecked by
        // EvalPlanQual before the triggers run).
        if let (Some(rt), Some(tid)) = (trig, old)
            && operation != CmdType::Insert
            && rt.has_before_row(event)
            && !self.mine.contains(&(t.rel.oid, tid))
        {
            let key_cols = operation == CmdType::Delete
                || crate::indexcmds::key_cols_in(&t.indexes, upd.unwrap_or(&[]));
            let mode = if key_cols {
                heapam::LockMode::Exclusive
            } else {
                heapam::LockMode::NoKeyExclusive
            };
            // (trigger.c says "tuple to be updated" for both)
            match self.lock_for_trigger(cx, t, tid, mode, true)? {
                Some(ntid) if ntid == tid => {}
                Some(ntid) => {
                    self.epq_tid = Some(ntid);
                    return Ok(None);
                }
                None => return Ok(None),
            }
        }
        let capturing = main
            .trigs
            .as_ref()
            .is_some_and(|m| m.wants_transition(event));
        let oldrow = match old {
            Some(tid) if capturing || trig.is_some_and(|rt| rt.has_row(event)) => {
                match fetch_row(cx, t, tid)? {
                    Some(r) => Some(r),
                    None => return Ok(None),
                }
            }
            _ => None,
        };
        // RETURNING's OLD: the row as it was.
        if self.want_old
            && let Some(tid) = old
        {
            let Some(o) = (match &oldrow {
                Some(r) => Some(r.clone()),
                None => fetch_row(cx, t, tid)?,
            }) else {
                return Ok(None);
            };
            let o = match &t.map {
                Some(map) => to_root(map, &o),
                None => o,
            };
            self.old = Some((o, tid, tableoid));
        }
        // BEFORE triggers see generated columns as NULL
        if operation != CmdType::Delete && trig.is_some() {
            for (v, a) in wrow.iter_mut().zip(t.attrs) {
                if a.attgenerated != 0 {
                    *v = None;
                }
            }
        }
        // GetTupleForTrigger's TM_SelfModified: the row was changed by an
        // earlier statement of this command (a trigger's), not by this node.
        if let (Some(rt), Some(tid)) = (trig, old)
            && rt.has_row(event)
            && operation != CmdType::Insert
            && !self.mine.contains(&(t.rel.oid, tid))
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
                true,
                TmFailure::SelfModified { cmax },
            ));
        }
        if let Some(rt) = trig {
            let new = (operation != CmdType::Delete).then_some(&mut wrow);
            if !rt.before_row(cx, BEFORE, event, oldrow.as_ref(), new, upd)? {
                return Ok(None);
            }
            if let (Some(p), Some(map)) = (&mut prow, &t.map) {
                for (i, &m) in map.iter().enumerate() {
                    if m > 0 {
                        p[i] = wrow[m as usize - 1].clone();
                    }
                }
            }
        }
        if operation != CmdType::Delete && t.attrs.iter().any(|a| a.attgenerated != 0) {
            compute_stored(cx, t, &mut wrow)?;
            if let (Some(p), Some(map)) = (&mut prow, &t.map) {
                for (i, &m) in map.iter().enumerate() {
                    if m > 0 {
                        p[i] = wrow[m as usize - 1].clone();
                    }
                }
            }
        }
        let wrow = wrow;
        // matches nodeModifyTable.c ExecUpdateAct: a row leaving its partition
        // skips the RLS UPDATE check here (ExecInsert does it at the destination)
        let moves = operation == CmdType::Update && !part_ok(cx, t, &wrow)?;
        // ExecWithCheckOptions(WCO_RLS_INSERT_CHECK / _UPDATE_CHECK), before
        // the constraints
        if !self.rls.is_empty() && !moves {
            let kind = match operation {
                CmdType::Insert => Some(WcoKind::RlsInsertCheck),
                CmdType::Update => Some(WcoKind::RlsUpdateCheck),
                _ => None,
            };
            if let Some(k) = kind {
                // the new row has no ctid yet
                let r = with_sys(prow.as_ref().unwrap_or(&wrow), INVALID_TID, t.rel.oid);
                exec_checks(cx, &self.rls, k, &r)?;
            }
        }
        // ExecUpdate: a row no longer in its partition moves
        // (ExecCrossPartitionUpdate), unless there's nowhere to move it.
        if moves {
            let (sa, sr) = match &prow {
                Some(p) => (attrs, p),
                None => (t.attrs, &wrow),
            };
            if !self.partitioned || std::ptr::eq(t, &*main) {
                return Err(partition_error(cx, t.rel, sa, sr)?);
            }
            let root_row = sr.clone();
            let otid = old.unwrap();
            if let Some(rt) = trig
                && rt.has_row(DELETE)
            {
                // ExecBRDeleteTriggers' GetTupleForTrigger
                if rt.has_before_row(DELETE) {
                    let mode = heapam::LockMode::Exclusive;
                    match self.lock_for_trigger(cx, t, otid, mode, true)? {
                        Some(ntid) if ntid == otid => {}
                        Some(ntid) => {
                            self.epq_tid = Some(ntid);
                            return Ok(None);
                        }
                        None => return Ok(None),
                    }
                }
                let Some(o) = fetch_row(cx, t, otid)? else {
                    return Ok(None);
                };
                if !rt.before_row(cx, BEFORE, DELETE, Some(&o), None, None)? {
                    return Ok(None);
                }
            }
            let old_full = fetch_row(cx, t, otid)?;
            if let (Some(m), Some(o)) = (&main.trigs, &old_full) {
                self.after.capture(m, UPDATE, Some(&in_main(t, o)), None);
            }
            match heapam::delete_wait(
                cx.xact,
                Some(&cx.wait(&t.rel.relname)),
                t.loc,
                otid,
                true,
                Some(&t.desc),
            )? {
                Ok(_) => cx.stat(|s, n| s.count_delete(t.rel.oid, n)),
                Err(TmFailure::SelfModified { .. }) if self.mine.contains(&(t.rel.oid, otid)) => {
                    if self.merge {
                        return Err(merge_twice());
                    }
                    return Ok(None);
                }
                Err(TmFailure::Updated { .. }) if !cx.xact_snapshot => {
                    return self.epq_lock(cx, t, otid, heapam::LockMode::Exclusive, true);
                }
                Err(TmFailure::Deleted { .. }) if !cx.xact_snapshot => {
                    self.gone = true;
                    return Ok(None);
                }
                Err(f) => return Err(concurrent(cx.xact_snapshot, true, f)),
            }
            self.mine.insert((t.rel.oid, otid));
            if let Some(rt) = trig {
                self.after.add_crosspart(
                    cx,
                    rt,
                    ROW,
                    DELETE,
                    (old_full.as_ref(), None),
                    None,
                    (Some(otid), None),
                    Some(false),
                )?;
            }
            if self.router.is_none() {
                self.router = Some(crate::partition::Router::for_insert(cat, relid)?);
            }
            if main.rel.relispartition && !part_ok(cx, &main, &root_row)? {
                return Err(partition_error(cx, main.rel, attrs, &root_row)?);
            }
            let (leaf, mut lrow) = self.router.as_ref().unwrap().route(cx, &root_row)?;
            // ExecCrossPartitionUpdate: not into a foreign table this UPDATE
            // is changing itself
            if cat_foreign(cx, leaf)
                && (self.fdw_result.contains(&leaf) || self.direct.contains(&leaf))
            {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot route tuples into foreign table to be updated \"%s\"",
                    cat.rel(leaf).map_or("", |r| r.relname.as_str())
                ));
            }
            ensure_target(cx, &mut self.others, relid, leaf, operation)?;
            let dt = self.others.iter().find(|o| o.0 == leaf).unwrap().1.clone();
            self.virtual_slot = needs_no_conversion(&dt);
            if let Some(rt) = &dt.trigs
                && !rt.before_row(cx, BEFORE, INSERT, None, Some(&mut lrow), None)?
            {
                return Ok(None);
            }
            compute_stored(cx, &dt, &mut lrow)?;
            let rr = to_root(dt.map.as_deref().unwrap_or(&[]), &lrow);
            // ExecInsert: WCO_RLS_UPDATE_CHECK on the moved row, after the
            // destination's BEFORE ROW triggers
            if !self.rls.is_empty() {
                let r = with_sys(&rr, INVALID_TID, dt.rel.oid);
                exec_checks(cx, &self.rls, WcoKind::RlsUpdateCheck, &r)?;
            }
            if let Some(m) = &main.trigs {
                self.after.capture(m, UPDATE, None, Some(&rr));
            }
            // (a foreign table's constraints are the remote's)
            if dt.rel.relkind != b'f' {
                check_not_null(cx, dt.rel, dt.attrs, &lrow)
                    .map_err(|e| in_root(cx, e, attrs, &rr))?;
                check_checks(cx, dt.rel, dt.attrs, &dt.checks, &lrow)
                    .map_err(|e| in_root(cx, e, attrs, &rr))?;
            }
            let ntid = if dt.rel.relkind == b'f' {
                // ExecForeignInsert (BeginForeignInsert for the partition);
                // RETURNING reads the row the wrapper sends back
                let ret = self.want_returning;
                let state = match self.fdw.entry(leaf) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert(crate::fdw::begin_insert(cx, leaf, ret)?)
                    }
                };
                let Some(sent) = state.exec(cx, CmdType::Insert, None, &lrow)? else {
                    return Ok(None);
                };
                lrow = sent;
                state.ctid().map_or(INVALID_TID, |d| tid_of(&d))
            } else {
                let ntid = heapam::insert(cx.xact, dt.loc, &dt.desc, &lrow)?;
                cx.stat(|s, n| s.count_insert(dt.rel.oid, n, 1));
                self.mine.insert((dt.rel.oid, ntid));
                crate::indexcmds::insert_entries(cx, dt.loc, &dt.indexes, &lrow, ntid)?;
                ntid
            };
            if let Some(rt) = &dt.trigs {
                self.after.add(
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
            // ExecCrossPartitionUpdateForeignKey: the root's UPDATE event
            // for the foreign keys referencing it
            if let (Some(m), Some(o)) = (&main.trigs, &old_full) {
                if let Some(a) =
                    crate::trigger::AfterQueue::referenced_ancestor(cat, t.rel.oid, relid)
                {
                    let name =
                        |r: storage::Oid| cat.rel(r).map_or(String::new(), |r| r.relname.clone());
                    return Err(errors::error!(
                        errors::sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot move tuple across partitions when a non-root ancestor of the source partition is directly referenced in a foreign key"
                    )
                    .detail(
                        "A foreign key points to ancestor \"%s\" but not the root ancestor \"%s\".",
                        errors::args![name(a), name(relid)],
                    )
                    .hint(
                        "Consider defining the foreign key on table \"%s\".",
                        errors::args![name(relid)],
                    ));
                }
                self.after.add_crosspart(
                    cx,
                    m,
                    ROW,
                    UPDATE,
                    (Some(&in_main(t, o)), Some(&rr)),
                    None,
                    (Some(otid), None),
                    Some(true),
                )?;
            }
            let map = dt.map.as_deref().unwrap_or(&[]);
            let r: Row = (0..attrs.len())
                .map(|i| match map.get(i) {
                    Some(&m) if m > 0 => lrow[m as usize - 1].clone(),
                    _ => None,
                })
                .collect();
            return Ok(Some((r, ntid, leaf)));
        }
        if operation != CmdType::Delete {
            let shown = |e| match &prow {
                Some(p) => in_root(cx, e, attrs, p),
                None => e,
            };
            check_not_null(cx, t.rel, t.attrs, &wrow).map_err(shown)?;
            check_checks(cx, t.rel, t.attrs, &t.checks, &wrow).map_err(shown)?;
        }
        // ExecInsert: a partition written directly (or reached by routing
        // with BEFORE ROW triggers) must take the row.
        if operation == CmdType::Insert
            && (self.router.is_none() || trig.is_some_and(|rt| rt.has_row(INSERT)))
            && !part_ok(cx, t, &wrow)?
        {
            return Err(match &prow {
                Some(p) => partition_error(cx, t.rel, attrs, p)?,
                None => partition_error(cx, t.rel, t.attrs, &wrow)?,
            });
        }
        // ExecCheckIndexConstraints: a live row with the same key in an
        // arbiter index means no insertion.
        let leaf_conflict = (self.leaf_conflicts.iter())
            .find(|l| l.0 == tableoid)
            .map(|l| &l.1);
        // the new row, inserted speculatively
        let mut spec = None;
        if let Some(c) = self.conflict.as_ref().or(leaf_conflict) {
            // (`vlock:` in ExecInsert: start over when the conflicting row
            // changed before it could be locked, or another transaction's
            // equal key came in while ours was inserted)
            loop {
                cx.check_cancel()?;
                let mut hit = None;
                for &i in &c.arbiters {
                    if let Some(h) =
                        crate::indexcmds::find_conflict(cx, t.loc, &t.indexes[i], &wrow)?
                    {
                        hit = Some(h);
                        break;
                    }
                }
                let Some(h) = hit else {
                    if t.indexes.is_empty() {
                        break;
                    }
                    // ExecInsert's speculative insertion: others meeting
                    // the new row wait for our token, not our transaction
                    let token = cx.xact.spec_lock_acquire()?;
                    let tid = heapam::insert_speculative(cx.xact, t.loc, &t.desc, &wrow, token)?;
                    cx.stat(|s, n| s.count_insert(t.rel.oid, n, 1));
                    let arbiters: Vec<storage::Oid> =
                        c.arbiters.iter().map(|&i| t.indexes[i].oid).collect();
                    let conflict = crate::indexcmds::insert_entries_spec(
                        cx, t.loc, &t.indexes, &wrow, tid, &arbiters,
                    )?;
                    if conflict {
                        heapam::abort_speculative(cx.xact, t.loc, tid, &t.desc)?;
                        cx.stat(|s, n| s.count_delete(t.rel.oid, n));
                    } else {
                        heapam::finish_speculative(cx.xact, t.loc, tid)?;
                    }
                    cx.xact.spec_lock_release(token)?;
                    if conflict {
                        continue;
                    }
                    spec = Some(tid);
                    break;
                };
                if c.plan.action == OnConflictKind::Nothing {
                    // ExecCheckTIDVisible
                    if let Some(raw) = heapam::read_tuple(cx.cluster, t.loc, h)? {
                        check_tuple_visible(cx, t, &raw)?;
                    }
                    return Ok(None);
                }
                match on_conflict_update(cx, t, c, h, &wrow, &mut self.after, &main)? {
                    None => continue,
                    Some(None) => return Ok(None),
                    Some(Some((new, ntid, oldrow))) => {
                        // RETURNING reads the statement's table's columns
                        if self.want_old {
                            self.old = Some((in_main(t, &oldrow), h, tableoid));
                        }
                        return Ok(Some((in_main(t, &new), ntid, tableoid)));
                    }
                }
            }
        }
        // A BEFORE trigger changed the row itself (ExecUpdate/ExecDelete
        // seeing TM_SelfModified with another command id).
        if let (Some(_), Some(tid)) = (trig, old)
            && !self.mine.contains(&(t.rel.oid, tid))
            && let Some(raw) = heapam::read_tuple(cx.cluster, t.loc, tid)?
            && raw.infomask
                & (storage::heap::HEAP_XMAX_INVALID | storage::heap::HEAP_XMAX_LOCK_ONLY)
                == 0
            && raw.xmax != 0
            && cx.xact.is_current(raw.xmax)
        {
            let cmax = raw.cmax(cx.xact);
            if self.merge {
                // ExecMergeMatched
                return Err(error!(
                    sqlstate::TRIGGERED_DATA_CHANGE_VIOLATION,
                    "tuple to be updated or deleted was already modified by an operation triggered by the current command"
                )
                .hint(
                    "Consider using an AFTER trigger instead of a BEFORE trigger to propagate changes to other rows.",
                    vec![],
                ));
            }
            return Err(concurrent(
                cx.xact_snapshot,
                operation == CmdType::Update,
                TmFailure::SelfModified { cmax },
            ));
        }
        // heap_update/heap_delete's crosscheck: a row the transaction
        // snapshot doesn't see was changed concurrently. (Checked before
        // the change, not after the wait: the row's xmin can't change.)
        if let (Some(cs), Some(tid)) = (&cx.crosscheck, old)
            && operation != CmdType::Insert
            && let Some(raw) = heapam::read_tuple(cx.cluster, t.loc, tid)?
            && !storage::heap::satisfies_mvcc(&raw, cs, cx.xact)?
        {
            return Err(error!(
                sqlstate::T_R_SERIALIZATION_FAILURE,
                "could not serialize access due to concurrent %s", "update"
            ));
        }
        let mut hot = (false, false);
        let mut mode = heapam::LockMode::Exclusive;
        let done = match (operation, old) {
            (CmdType::Insert, _) => Ok(match spec {
                Some(tid) => tid,
                None => heapam::insert(cx.xact, t.loc, &t.desc, &wrow)?,
            }),
            (CmdType::Update, Some(tid)) => {
                let w = cx.wait(&t.rel.relname);
                let fetched;
                let o = match &oldrow {
                    Some(o) => Some(o),
                    None if !t.indexes.is_empty() || !t.unready.is_empty() => {
                        fetched = fetch_row(cx, t, tid)?;
                        fetched.as_ref()
                    }
                    None => None,
                };
                let keys = t.indexes.iter().any(|i| i.is_fk_key())
                    && o.is_some_and(|o| crate::indexcmds::keys_updated(&t.indexes, o, &wrow));
                // (a row gone since can't be updated: whatever HOT says)
                hot = o.map_or((true, false), |o| {
                    crate::indexcmds::hot_update(&t.indexes, &t.unready, o, &wrow)
                });
                if !keys {
                    mode = heapam::LockMode::NoKeyExclusive;
                }
                heapam::update_wait(cx.xact, Some(&w), t.loc, tid, &t.desc, &wrow, keys, hot.0)?
            }
            (_, Some(tid)) => {
                let w = cx.wait(&t.rel.relname);
                heapam::delete_wait(cx.xact, Some(&w), t.loc, tid, false, Some(&t.desc))?
                    .map(|_| tid)
            }
            _ => unreachable!(),
        };
        let tid = match done {
            Ok(tid) => tid,
            // Already changed by this command (a join matched the row
            // twice), or deleted under READ COMMITTED: nothing to do.
            // (With triggers running statements, the command id moves on.)
            Err(TmFailure::SelfModified { cmax })
                if self.mine.contains(&(t.rel.oid, old.unwrap()))
                    || (t.trigs.is_none() && cmax == cx.xact.command_id(false)) =>
            {
                if self.merge {
                    return Err(merge_twice());
                }
                return Ok(None);
            }
            Err(TmFailure::Deleted { .. }) if !cx.xact_snapshot => {
                self.gone = true;
                return Ok(None);
            }
            // ExecMergeMatched
            Err(TmFailure::Updated { ctid, .. })
                if self.merge && !cx.xact_snapshot && ctid == heapam::MOVED_PARTITIONS =>
            {
                return Err(error!(
                    sqlstate::T_R_SERIALIZATION_FAILURE,
                    "tuple to be merged was already moved to another partition due to concurrent update"
                ));
            }
            // ExecUpdate/ExecDelete's TM_Updated under READ COMMITTED: lock
            // the newest version for EvalPlanQual.
            Err(TmFailure::Updated { .. }) if !cx.xact_snapshot => {
                return self.epq_lock(cx, t, old.unwrap(), mode, operation == CmdType::Update);
            }
            Err(f) => {
                return Err(concurrent(
                    cx.xact_snapshot,
                    operation == CmdType::Update,
                    f,
                ));
            }
        };
        if let Some(o) = old {
            hot.0 &= o.0 == tid.0;
        }
        cx.stat(|s, n| match (operation, old) {
            (CmdType::Insert, _) if spec.is_some() => {}
            (CmdType::Insert, _) => s.count_insert(t.rel.oid, n, 1),
            (CmdType::Update, Some(o)) => s.count_update(t.rel.oid, n, hot.0, o.0 != tid.0),
            _ => s.count_delete(t.rel.oid, n),
        });
        if let Some(o) = old {
            self.mine.insert((t.rel.oid, o));
        }
        if operation != CmdType::Delete && spec.is_none() {
            let set = match operation {
                CmdType::Update => upd.unwrap_or(&[]),
                _ => &[],
            };
            crate::indexcmds::update_entries(cx, t.loc, &t.indexes, &wrow, tid, hot, set)?;
        }
        if let Some(rt) = trig {
            let new = (operation != CmdType::Delete).then_some(&wrow);
            let new_tid = (operation != CmdType::Delete).then_some(tid);
            self.after.add(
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
        if let Some(m) = main.trigs.as_ref().filter(|_| capturing) {
            let new = (operation != CmdType::Delete).then(|| in_main(t, &wrow));
            let old = oldrow.as_ref().map(|o| in_main(t, o));
            self.after.capture(m, event, old.as_ref(), new.as_ref());
        }
        Ok(Some((prow.unwrap_or(wrow), tid, tableoid)))
    }
}

impl<'c> Mt<'c, '_> {
    /// [`Mt::write`] for a foreign table: its wrapper does the writing
    /// (nodeModifyTable.c ExecInsert/ExecUpdate/ExecDelete's foreign
    /// branches). `row` is the new row (UPDATE: the old row, when read,
    /// with the SET values over it) in the statement's table's columns,
    /// `routed` the INSERT's row in this partition's.
    /// ponytail: no row-level security checks on foreign tables.
    fn write_foreign(
        &mut self,
        cx: &ExecCx<'c>,
        t: &Rc<Target<'c>>,
        operation: CmdType,
        row: Row,
        routed: Option<Row>,
        upd: Option<&[bool]>,
    ) -> Result<Option<(Row, Tid, storage::Oid)>> {
        let cat = cx.io.cat;
        let main = self.main.clone();
        let event = crate::trigger::event_of(operation);
        let toid = t.rel.oid;
        let (ctid, old_whole) = match operation {
            CmdType::Insert => (None, None),
            _ => match self.fdw_old.take() {
                Some((c, o)) => (Some(c), o),
                None => (None, None),
            },
        };
        // (the new row's unchanged columns are the old row's)
        if operation == CmdType::Update && old_whole.is_none() {
            return Err(error!(sqlstate::INTERNAL_ERROR, "wholerow is NULL"));
        }
        // (the old row is the member's own: its other columns stay)
        let to_child = |r: &Row| -> Row {
            match &t.map {
                Some(map) => {
                    let mut c = (old_whole.clone()).unwrap_or_else(|| vec![None; t.attrs.len()]);
                    for (i, &m) in map.iter().enumerate() {
                        if m > 0 {
                            c[m as usize - 1] = r[i].clone();
                        }
                    }
                    c
                }
                None => r.clone(),
            }
        };
        let (mut wrow, mut oldrow) = match routed {
            Some(leaf) => (leaf, None),
            None if operation == CmdType::Insert => (row, None),
            None => (to_child(&row), old_whole.clone()),
        };
        if self.want_old
            && let Some(o) = &old_whole
        {
            self.old = Some((in_main(t, o), INVALID_TID, toid));
        }
        if let Some(rt) = t.trigs.as_ref() {
            // BEFORE triggers see generated columns as NULL
            if operation != CmdType::Delete {
                for (v, a) in wrow.iter_mut().zip(t.attrs) {
                    if a.attgenerated != 0 {
                        *v = None;
                    }
                }
            }
            let new = (operation != CmdType::Delete).then_some(&mut wrow);
            if !rt.before_row(cx, BEFORE, event, oldrow.as_ref(), new, upd)? {
                return Ok(None);
            }
        }
        // (no constraint checks: a foreign table's are the remote's)
        if operation != CmdType::Delete && t.attrs.iter().any(|a| a.attgenerated != 0) {
            compute_stored(cx, t, &mut wrow)?;
        }
        if !self.fdw.contains_key(&toid) {
            // a partition rows were routed to (BeginForeignInsert)
            let r = crate::fdw::routine_by_relid(cat, toid)?;
            let m = crate::fdw::ModifyRel {
                cat,
                relid: toid,
                operation,
                updated: Vec::new(),
                returning: if self.want_returning {
                    vec![0]
                } else {
                    Vec::new()
                },
                do_nothing: (self.conflict.as_ref())
                    .or(self
                        .leaf_conflicts
                        .iter()
                        .find(|l| l.0 == toid)
                        .map(|l| &l.1))
                    .is_some_and(|c| c.plan.action == OnConflictKind::Nothing),
                plain: !self.want_returning,
            };
            let Some(private) = r.plan_modify(&m)? else {
                return Err(crate::fdw::result_rel_error(cat, toid, operation));
            };
            self.fdw
                .insert(toid, r.begin_modify(cx, toid, operation, &private)?);
        }
        let state = self.fdw.get_mut(&toid).unwrap();
        let Some(res) = state.exec(cx, operation, ctid.as_ref(), &wrow)? else {
            return Ok(None);
        };
        let state_tid = state.ctid();
        // matches commands/trigger.c ExecARInsertTriggers (and the UPDATE
        // and DELETE ones): a foreign member of a statement whose table
        // has transition tables
        if (main.trigs.as_ref()).is_some_and(|m| m.wants_transition(event)) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot collect transition tuples from child foreign tables"
            ));
        }
        if let Some(rt) = t.trigs.as_ref() {
            let new = (operation != CmdType::Delete).then_some(&res);
            self.after
                .add(cx, rt, ROW, event, oldrow.as_ref(), new, upd, (None, None))?;
        }
        oldrow = None;
        let _ = (oldrow, &main);
        let res = in_main(t, &res);
        // ExecDelete: the row the wrapper deleted is RETURNING's old row
        // (store_returning_result: the remote row's ctid)
        let tid = state_tid.map_or(INVALID_TID, |d| tid_of(&d));
        if self.want_old && operation == CmdType::Delete && old_whole.is_none() {
            self.old = Some((res.clone(), tid, toid));
        }
        Ok(Some((res, tid, toid)))
    }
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
/// UPDATE rows start with the SET columns; UPDATE and DELETE rows then
/// have the old row (`ExecModifyTable`'s wholerow attribute), the row
/// marks and RETURNING's columns of other relations.
fn run_view(cx: &ExecCx, plan: &Plan) -> Result<(u64, Vec<Row>)> {
    let Plan::ModifyTable {
        operation,
        relid,
        rti,
        attnums,
        returning,
        child,
        wcos,
        row: rl,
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
    // then the FROM/USING tables' columns RETURNING reads
    let extras = match operation {
        CmdType::Insert => Vec::new(),
        _ => crate::analyze::returning_extras(*rti, returning),
    };
    for (i, v) in extras.iter().enumerate() {
        layout.insert((v.varno, v.varattno), n + 2 + i);
    }
    let nx = extras.len();
    old_new_layout(&mut layout, *rti, attrs, n + 2 + nx);
    let ret: Vec<ExprState> = returning
        .iter()
        .map(|e| compile(cat, e, &layout))
        .collect::<Result<_>>()?;
    let checks: Vec<(&str, ExprState)> = (wcos.iter())
        .filter(|w| w.kind == crate::nodes::WcoKind::ViewCheck)
        .filter_map(|w| Some((w.relname.as_str(), w.qual.as_ref()?)))
        .map(|(n, e)| Ok((n, compile(cat, e, &layout)?)))
        .collect::<Result<_>>()?;
    let event = crate::trigger::event_of(*operation);
    rt.before_statement(cx, event, None)?;
    let mut node = init(cx, child)?;
    let (mut count, mut out) = (0u64, Vec::new());
    while let Some(mut input) = node.next(cx)? {
        cx.check_cancel()?;
        let (mut new, old, extra) = match operation {
            CmdType::Insert => {
                let mut row: Row = vec![None; n];
                for (v, &a) in input.into_iter().zip(attnums) {
                    row[a as usize - 1] = v;
                }
                (Some(row), None, Vec::new())
            }
            _ => {
                let extra = input[rl.extras..rl.extras + nx].to_vec();
                let whole = input[rl.rowid].take().expect("the old row");
                input.truncate(attnums.len());
                let old = super::record::deform_io(&cx.io, &whole)?.vals;
                let new = (*operation == CmdType::Update).then(|| {
                    let mut row = old.clone();
                    for (v, &a) in input.into_iter().zip(attnums) {
                        row[a as usize - 1] = v;
                    }
                    row
                });
                (new, Some(old), extra)
            }
        };
        if !rt.before_row(cx, INSTEAD, event, old.as_ref(), new.as_mut(), None)? {
            continue;
        }
        count += 1;
        if let Some(r) = new.as_mut() {
            check_options(cx, &checks, attrs, r, (0, 0), *relid)?;
        }
        if !ret.is_empty() {
            let mut ext = Row::new();
            fn side(r: &Option<Row>, relid: storage::Oid) -> Side<'_> {
                r.as_ref().map(|r| (r.as_slice(), None, relid))
            }
            push_old_new(&mut ext, n, side(&old, *relid), side(&new, *relid));
            let mut row = new.or(old).unwrap();
            row.push(None);
            row.push(Some(Datum::from_oid(*relid)));
            row.extend(extra);
            row.extend(ext);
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

/// MERGE into a view with INSTEAD OF triggers (`ExecMergeMatched` and
/// `ExecMergeNotMatched` with `ExecIR*Triggers`): each action fires the
/// matching trigger, which does the writing. The input rows start with the
/// target (the expanded view) columns, as for a table.
fn run_view_merge(
    cx: &ExecCx,
    plan: &Plan,
    m: &crate::nodes::MergePlan,
) -> Result<(u64, Vec<Row>)> {
    use parser::ast::{CmdType as Cmd, MergeMatchKind as K};
    let Plan::ModifyTable {
        relid,
        rti,
        returning,
        child,
        wcos,
        ..
    } = plan
    else {
        unreachable!("not a ModifyTable")
    };
    let cat = cx.io.cat;
    // no triggers: every action is DO NOTHING (checked by the rewriter)
    let rt = RelTriggers::load(cx, *relid)?;
    let attrs = cat.columns(*relid);
    let natts = attrs.len();
    let mut jl: Layout = (attrs.iter().enumerate())
        .map(|(i, a)| ((m.target_rti, a.attnum), i))
        .collect();
    for (i, k) in m.cols.iter().enumerate() {
        jl.insert(*k, natts + i);
    }
    let marker = m.source_present.as_ref().map(|_| natts + m.cols.len());
    let join_cond = (m.join_condition.as_ref())
        .map(|e| compile(cat, e, &jl))
        .transpose()?;
    let mut actions = Vec::new();
    for a in &m.actions {
        let set = (a.target_list.iter())
            .map(|t| Ok((t.resno as usize - 1, compile(cat, &t.expr, &jl)?)))
            .collect::<Result<Vec<_>>>()?;
        actions.push((
            a,
            a.qual.as_ref().map(|e| compile(cat, e, &jl)).transpose()?,
            set,
        ));
    }
    // RETURNING: the written row, its ctid and tableoid, the action's
    // name, then the child row.
    let base = natts + 3;
    let mut rl: Layout = (attrs.iter().enumerate())
        .map(|(i, a)| ((*rti, a.attnum), i))
        .collect();
    for (i, k) in m.cols.iter().enumerate() {
        rl.insert(*k, base + natts + i);
    }
    rl.insert((*rti, -1), natts);
    rl.insert((*rti, -6), natts + 1);
    rl.insert((0, 0), natts + 2);
    let input_len = natts + m.cols.len() + usize::from(marker.is_some());
    old_new_layout(&mut rl, *rti, attrs, base + input_len);
    let ret: Vec<ExprState> = returning
        .iter()
        .map(|e| compile(cat, e, &rl))
        .collect::<Result<_>>()?;
    let mut cl: Layout = (attrs.iter().enumerate())
        .map(|(i, a)| ((*rti, a.attnum), i))
        .collect();
    cl.insert((*rti, -1), natts);
    cl.insert((*rti, -6), natts + 1);
    let checks: Vec<(&str, ExprState)> = (wcos.iter())
        .filter(|w| w.kind == WcoKind::ViewCheck)
        .filter_map(|w| Some((w.relname.as_str(), w.qual.as_ref()?)))
        .map(|(n, e)| Ok((n, compile(cat, e, &cl)?)))
        .collect::<Result<_>>()?;
    let has = |c: Cmd| m.actions.iter().any(|a| a.command == c);
    let mut upd_cols = vec![false; natts];
    for (a, _, set) in actions.iter().filter(|a| a.0.command == Cmd::Update) {
        let _ = a;
        for (i, _) in set {
            upd_cols[*i] = true;
        }
    }
    if let Some(rt) = &rt {
        if has(Cmd::Insert) {
            rt.before_statement(cx, INSERT, None)?;
        }
        if has(Cmd::Update) {
            rt.before_statement(cx, UPDATE, Some(&upd_cols))?;
        }
        if has(Cmd::Delete) {
            rt.before_statement(cx, DELETE, None)?;
        }
    }
    let mut node = init(cx, child)?;
    let (mut count, mut out) = (0u64, Vec::new());
    let mut counts = [0f64; 3];
    while let Some(mut input) = node.next(cx)? {
        cx.check_cancel()?;
        let ctid = input.pop().flatten();
        let kind = match &ctid {
            None => K::NotMatchedByTarget,
            Some(_) => {
                let present = match (marker, &join_cond) {
                    (Some(i), _) => input[i].is_some(),
                    (None, Some(c)) => c.eval(&input, cx, None)?.is_some_and(|v| v.as_bool()),
                    (None, None) => true,
                };
                if present {
                    K::Matched
                } else {
                    K::NotMatchedBySource
                }
            }
        };
        for (a, qual, set) in actions.iter().filter(|a| a.0.match_kind == kind) {
            if let Some(q) = qual
                && !q.eval(&input, cx, None)?.is_some_and(|v| v.as_bool())
            {
                continue;
            }
            let (event, name, slot) = match a.command {
                Cmd::Insert => (INSERT, "INSERT", 0),
                Cmd::Update => (UPDATE, "UPDATE", 1),
                Cmd::Delete => (DELETE, "DELETE", 2),
                _ => break,
            };
            let old: Option<Row> = (event != INSERT).then(|| input[..natts].to_vec());
            let mut new: Option<Row> = match event {
                INSERT => Some(vec![None; natts]),
                UPDATE => old.clone(),
                _ => None,
            };
            if let Some(row) = new.as_mut() {
                for (i, e) in set {
                    row[*i] = e.eval(&input, cx, None)?;
                }
            }
            let rt = rt
                .as_ref()
                .expect("INSTEAD OF trigger of a data-modifying action");
            if !rt.before_row(cx, INSTEAD, event, old.as_ref(), new.as_mut(), None)? {
                break;
            }
            count += 1;
            counts[slot] += 1.0;
            if let Some(r) = new.as_mut() {
                check_options(cx, &checks, attrs, r, (0, 0), *relid)?;
            }
            if !ret.is_empty() {
                fn side(r: &Option<Row>, relid: storage::Oid) -> Side<'_> {
                    r.as_ref().map(|r| (r.as_slice(), None, relid))
                }
                let mut row = new.clone().or(old.clone()).unwrap();
                row.push(None);
                row.push(Some(Datum::from_oid(*relid)));
                row.push(Some(Datum::from_bytes(name.as_bytes().to_vec())));
                row.extend(input.iter().cloned());
                let mut ext = Row::new();
                push_old_new(&mut ext, natts, side(&old, *relid), side(&new, *relid));
                row.extend(ext);
                out.push(
                    ret.iter()
                        .map(|e| e.eval(&row, cx, None))
                        .collect::<Result<Row>>()?,
                );
            }
            break;
        }
    }
    if let Some(instr) = &cx.instr {
        instr.with(super::instr::key(plan), |i| i.merged = counts);
    }
    if let Some(rt) = &rt {
        let mut after = AfterQueue::default();
        if has(Cmd::Delete) {
            after.add(cx, rt, 0, DELETE, None, None, None, (None, None))?;
        }
        if has(Cmd::Update) {
            after.add(cx, rt, 0, UPDATE, None, None, Some(&upd_cols), (None, None))?;
        }
        if has(Cmd::Insert) {
            after.add(cx, rt, 0, INSERT, None, None, None, (None, None))?;
        }
        after.fire(cx)?;
    }
    Ok((count, out))
}

/// Range and multirange values are plain varlenas we can store.
pub(crate) fn is_range_type(cat: &catalog::CatalogSnapshot, typ: storage::Oid) -> bool {
    cat.typ(typ)
        .is_some_and(|t| matches!(t.typtype, b'r' | b'm'))
}
