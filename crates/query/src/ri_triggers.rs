//! Referential integrity: the `RI_FKey_*` trigger functions a FOREIGN
//! KEY's internal triggers call (src/backend/utils/adt/ri_triggers.c).
//! Like stock they run SQL (`SELECT 1 FROM ONLY pk x WHERE ...`,
//! `DELETE FROM ONLY fk WHERE ...`, ...) with the key values as `$n`;
//! the AFTER events of those statements (cascaded RI checks, user
//! triggers) join the queue being fired instead of firing inside them
//! (`SPI_execute_snapshot(..., fire_triggers = false)`).
//!
//! Not here: running the statements as the table owner
//! (we don't check permissions on them at all), nondeterministic
//! collations, the fast path that probes the
//! index directly, moving a referenced row to another partition (stock
//! fires the root's triggers instead).

use crate::analyze::{Cx, FnParams};
use crate::exec::expr::Row;
use crate::exec::typeio::{self, IoCx};
use crate::exec::{self, ExecCx};
use crate::nodes::RteKind;
use crate::trigger::AfterQueue;
use catalog::{CatalogSnapshot, PgConstraint};
use errors::{Arg, Msg, PgError, Result, error, sqlstate};
use parser::ast::Stmt;
use storage::{Oid, Tid};

/// Which `RI_FKey_*` function a trigger calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RiFn {
    CheckIns,
    CheckUpd,
    NoActionDel,
    NoActionUpd,
    RestrictDel,
    RestrictUpd,
    CascadeDel,
    CascadeUpd,
    SetNullDel,
    SetNullUpd,
    SetDefaultDel,
    SetDefaultUpd,
}

impl RiFn {
    /// `RI_FKey_trigger_type`: the function behind `tgfoid`, if it is one
    /// of ours.
    pub(crate) fn of(cat: &CatalogSnapshot, tgfoid: Oid) -> Option<RiFn> {
        let p = cat.proc(tgfoid)?;
        if p.prolang != catalog::INTERNAL_LANGUAGE_ID {
            return None;
        }
        Some(match p.prosrc.as_str() {
            "RI_FKey_check_ins" => RiFn::CheckIns,
            "RI_FKey_check_upd" => RiFn::CheckUpd,
            "RI_FKey_noaction_del" => RiFn::NoActionDel,
            "RI_FKey_noaction_upd" => RiFn::NoActionUpd,
            "RI_FKey_restrict_del" => RiFn::RestrictDel,
            "RI_FKey_restrict_upd" => RiFn::RestrictUpd,
            "RI_FKey_cascade_del" => RiFn::CascadeDel,
            "RI_FKey_cascade_upd" => RiFn::CascadeUpd,
            "RI_FKey_setnull_del" => RiFn::SetNullDel,
            "RI_FKey_setnull_upd" => RiFn::SetNullUpd,
            "RI_FKey_setdefault_del" => RiFn::SetDefaultDel,
            "RI_FKey_setdefault_upd" => RiFn::SetDefaultUpd,
            _ => return None,
        })
    }
}

/// `ri_NullCheck`.
#[derive(PartialEq)]
enum Nulls {
    All,
    Some,
    None,
}

fn null_check(row: &Row, attnums: &[i16]) -> Nulls {
    let nulls = attnums
        .iter()
        .filter(|&&a| row.get(a as usize - 1).is_none_or(|v| v.is_none()))
        .count();
    match nulls {
        0 => Nulls::None,
        n if n == attnums.len() => Nulls::All,
        _ => Nulls::Some,
    }
}

/// `ri_KeysEqual` of the referenced side (binary image equality).
fn keys_equal(old: &Row, new: &Row, attnums: &[i16]) -> bool {
    attnums
        .iter()
        .all(|&a| old.get(a as usize - 1) == new.get(a as usize - 1))
}

/// The constraint behind an RI trigger (`ri_FetchConstraintInfo`).
struct Info<'a> {
    con: &'a PgConstraint,
    fk: Vec<i16>,
    pk: Vec<i16>,
    pf: Vec<Oid>,
    pp: Vec<Oid>,
    /// PERIOD keys: the `<@`, `<@ range_agg(..)` and `*` operators
    /// (`FindFKPeriodOpers`).
    period: Option<(Oid, Oid, Oid)>,
}

fn info(cat: &CatalogSnapshot, con: Oid) -> Result<Info<'_>> {
    let c = cat.constraint(con).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for constraint %u", con
        )
    })?;
    if c.contype != b'f' {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "constraint %u is not a foreign key constraint", con
        ));
    }
    let period = match c.conperiod {
        true => {
            let n = c.conkey.as_ref().map_or(0, |k| k.len());
            let opc = (cat.index(c.conindid))
                .and_then(|i| i.indclass.get(n.wrapping_sub(1)).copied())
                .unwrap_or(0);
            Some(crate::fkeys::find_period_opers(cat, opc)?)
        }
        false => None,
    };
    Ok(Info {
        period,
        con: c,
        fk: c.conkey.clone().unwrap_or_default(),
        pk: c.confkey.clone().unwrap_or_default(),
        pf: c.conpfeqop.clone().unwrap_or_default(),
        pp: c.conppeqop.clone().unwrap_or_default(),
    })
}

/// `AfterTriggerSaveEvent`'s RI filters (`RI_FKey_pk_upd_check_required`,
/// `RI_FKey_fk_upd_check_required`): whether an UPDATE or DELETE event of
/// this trigger needs queuing at all.
pub(crate) fn needed(
    cx: &ExecCx,
    f: RiFn,
    con: Oid,
    relid: Oid,
    (old, new): (Option<&Row>, Option<&Row>),
    old_tid: Option<Tid>,
) -> Result<bool> {
    let cat = cx.io.cat;
    let i = info(cat, con)?;
    match f {
        RiFn::CheckIns => Ok(true),
        RiFn::CheckUpd => {
            let (Some(old), Some(new)) = (old, new) else {
                return Ok(true);
            };
            match null_check(new, &i.fk) {
                Nulls::All => return Ok(false),
                Nulls::Some if i.con.confmatchtype != b'f' => return Ok(false),
                Nulls::Some => return Ok(true),
                Nulls::None => {}
            }
            // slot_is_current_xact_tuple: a row this transaction made may
            // not have been checked (its check deferred, then skipped).
            if let Some(tid) = old_tid {
                let loc = cat.locator(cx.cluster, relid)?;
                if let Some(t) = storage::heapam::read_tuple(cx.cluster, loc, tid)?
                    && cx.xact.is_current(t.xmin)
                {
                    return Ok(true);
                }
            }
            // ri_KeysEqual -> ri_CompareWithCast: the FK column's cast function
            // to the equality operator's input type needs EXECUTE for the user;
            // the values compare with the FK = FK operator.
            // ponytail: binary equality where a cast function would be needed
            // or the operator's function isn't callable natively.
            let (role, su) = cx.io.env.map_or((0, true), |e| (e.role, e.superuser));
            for (n, &a) in i.fk.iter().enumerate() {
                let (_, ft) = att(cat, relid, a);
                let op = (i.con.conffeqop.as_ref())
                    .and_then(|o| o.get(n))
                    .and_then(|&o| cat.oper(o));
                let mut eq = op.and_then(|o| exec::expr::function_support(cat, o.oprcode).ok());
                if let Some(left) = op.map(|o| o.oprleft)
                    && left != ft
                    && let Some(c) = cat.cast(ft, left).filter(|c| c.castfunc != 0)
                {
                    eq = None;
                    let funcs = vec![(c.castfunc, false)];
                    crate::aclchk::check_as(
                        cat,
                        role,
                        su,
                        &crate::aclchk::Perms {
                            funcs,
                            ..Default::default()
                        },
                    )?;
                }
                let (o, v) = (old.get(a as usize - 1), new.get(a as usize - 1));
                let same = match (o.cloned().flatten(), v.cloned().flatten(), eq) {
                    (Some(o), Some(v), Some((f, _))) => f.call(&[o, v])?.as_bool(),
                    (None, _, _) => false,
                    _ => o == v,
                };
                if !same {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => {
            let Some(old) = old else { return Ok(true) };
            if null_check(old, &i.pk) != Nulls::None {
                return Ok(false);
            }
            Ok(!new.is_some_and(|n| keys_equal(old, n, &i.pk)))
        }
    }
}

/// `quoteOneName`.
fn qname(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn qident(s: &str) -> String {
    String::from_utf8_lossy(&types::quote_identifier(s.as_bytes())).into_owned()
}

/// `ONLY ` unless `relid` is partitioned (`pk_only` / `fk_only`).
fn only(cat: &CatalogSnapshot, relid: Oid) -> &'static str {
    match cat.rel(relid).is_some_and(|r| r.relkind == b'p') {
        true => "",
        false => "ONLY ",
    }
}

/// `quoteRelationName`.
fn qrel(cat: &CatalogSnapshot, relid: Oid) -> String {
    let r = cat.rel(relid).unwrap();
    let nsp = cat
        .namespace(r.relnamespace)
        .map_or("", |n| n.nspname.as_str());
    format!("{}.{}", qname(nsp), qname(&r.relname))
}

fn att(cat: &CatalogSnapshot, relid: Oid, attnum: i16) -> (String, Oid) {
    cat.attribute(relid, attnum)
        .map_or((String::new(), 0), |a| (a.attname.clone(), a.atttypid))
}

/// ruleutils.c `generate_operator_clause` (with `add_cast_to`), after
/// `ri_GenerateQual`'s ` sep `.
pub(crate) fn qual(
    cat: &CatalogSnapshot,
    out: &mut String,
    sep: &str,
    (left, ltype): (&str, Oid),
    op: Oid,
    (right, rtype): (&str, Oid),
) {
    let cast = |t: Oid| {
        let ty = cat.typ(t);
        let nsp = ty
            .and_then(|t| cat.namespace(t.typnamespace))
            .map_or("", |n| n.nspname.as_str());
        format!(
            "::{}.{}",
            qident(nsp),
            qident(ty.map_or("", |t| t.typname.as_str()))
        )
    };
    let o = cat.oper(op);
    let (oleft, oright) = o.map_or((0, 0), |o| (o.oprleft, o.oprright));
    out.push_str(&format!(" {sep} {left}"));
    if ltype != oleft {
        out.push_str(&cast(oleft));
    }
    let nsp = o
        .and_then(|o| cat.namespace(o.oprnamespace))
        .map_or("", |n| n.nspname.as_str());
    out.push_str(&format!(
        " OPERATOR({}.{}) {right}",
        qident(nsp),
        o.map_or("", |o| o.oprname.as_str())
    ));
    if rtype != oright {
        out.push_str(&cast(oright));
    }
}

/// Whose permissions an RI query runs with.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Who {
    /// The owner of this table (`ri_PerformCheck`'s
    /// `SetUserIdAndSecContext`); `true`: a check of the referenced table,
    /// whose table privileges stock tests before running SQL (the fast
    /// path), so the error has no statement context.
    Owner(Oid, bool),
    /// The current user.
    User,
    /// No checks, every row (our own scan of a table).
    Scan,
}

const KEY_SHARE: &str = " FOR KEY SHARE OF x";
const ANYMULTIRANGE: Oid = 4537;

/// `ri_PerformCheck`'s execution (`SPI_execute_snapshot` without firing
/// triggers): run `sql` with `vals` as `$1..`, of `types`. `fresh`: a new
/// snapshot even under REPEATABLE READ (`detectNewRows`). The first row
/// of a SELECT (all with [`Who::Scan`]), or the number of rows changed;
/// AFTER events go to `spill`.
pub(crate) fn run(
    cx: &ExecCx,
    sql: &str,
    (types, vals): (&[Oid], Row),
    fresh: bool,
    who: Who,
    spill: &mut AfterQueue,
) -> Result<(u64, Vec<Row>)> {
    // the fast path (ri_FastPathCheck) runs no SQL: its errors have no
    // SPI context
    let fast = matches!(who, Who::Owner(_, true));
    let wrap = |e| match fast {
        true => e,
        false => crate::exec::sqlfunc::add_context(
            e,
            Msg {
                id: "SQL statement \"%s\"",
                args: vec![Arg::from(sql)],
            },
        ),
    };
    let cat = cx.io.cat;
    let (q, stmt) = analyze(cx, sql, types).map_err(wrap)?;
    // ExecCheckXactReadOnly (execMain.c): a row lock on a non-temporary
    // relation is not allowed in a read-only transaction.
    if cx.read_only
        && let Some(tag) = q.not_read_only().filter(|_| {
            q.row_marks.iter().any(|m| {
                matches!(q.rtable[m.rti - 1].kind, RteKind::Relation { relid, .. }
                    if cat.rel(relid).is_some_and(|r| r.relpersistence != b't'))
            })
        })
    {
        return Err(wrap(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction", tag
        )));
    }
    if who != Who::Scan {
        let mut perms = crate::aclchk::collect(cat, &q, Some(&stmt));
        // FOR KEY SHARE needs UPDATE on some column (ACL_SELECT_FOR_UPDATE).
        if sql.ends_with(KEY_SHARE)
            && let Some(r) = perms.rels.first_mut()
        {
            r.required |= catalog::ACL_UPDATE;
        }
        let (role, su) = match who {
            Who::Owner(rel, _) => {
                let o = cat.rel(rel).map_or(0, |r| r.relowner);
                (o, cat.is_superuser(o))
            }
            _ => cx.io.env.map_or((0, true), |e| (e.role, e.superuser)),
        };
        let rels = crate::aclchk::Perms {
            rels: std::mem::take(&mut perms.rels),
            ..Default::default()
        };
        crate::aclchk::check_as(cat, role, su, &rels).map_err(wrap)?;
        crate::aclchk::check_as(cat, role, su, &perms).map_err(wrap)?;
    }
    execute(cx, q, vals, fresh, who == Who::Scan, spill).map_err(wrap)
}

fn analyze(cx: &ExecCx, text: &str, types: &[Oid]) -> Result<(crate::nodes::Query, Stmt)> {
    let cat = cx.io.cat;
    let mut notices = Vec::new();
    let raws = parser::raw_parser(text, Default::default(), &mut notices)?;
    let raw = raws
        .into_iter()
        .next()
        .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "empty RI query"))?;
    let hooks = FnParams {
        argtypes: types.to_vec(),
        ..Default::default()
    };
    let acx = Cx {
        cat,
        sp: cx.io.sp,
        dt: cx.io.dt,
        sql: text,
        params: Some(&hooks),
        warnings: Default::default(),
        opened: Default::default(),
    };
    let mut q = crate::analyze::analyze(&acx, &raw.stmt)?;
    crate::analyze::collate::assign_query_collations(cat, &mut q);
    // FOR KEY SHARE OF x (aclchk::mark's part for a SELECT)
    if let Stmt::Select(s) = &raw.stmt {
        q.locked = crate::rowsecurity::locked_rels(&q, &s.locking_clause);
        q.row_marks = crate::rowsecurity::row_marks(&q, &s.locking_clause);
    }
    Ok((q, raw.stmt))
}

/// Plan `q` costed with the session's planner settings (index scans, hash
/// joins, the tables' current sizes), as SPI_prepare does. `None` (no
/// session) falls back to the context-free planner.
pub(crate) fn plan_in_session(
    cat: &CatalogSnapshot,
    env: Option<crate::exec::typeio::Env>,
    q: &crate::nodes::Query,
) -> Result<crate::plan::Planned> {
    match env {
        Some(e) => {
            let mut pe = crate::plan::indxpath::Env::from_guc(e.xact.cluster(), &e.guc.guc());
            (pe.role, pe.superuser) = (e.role, e.superuser);
            pe.temp_nsp = e.session.temp_namespace(e.xact);
            pe.spc_costs = cat.tablespace_page_costs(e.xact)?;
            crate::plan::plan_with(cat, q, Some(&pe))
        }
        None => crate::plan::plan(cat, q),
    }
}

fn execute(
    cx: &ExecCx,
    mut q: crate::nodes::Query,
    vals: Row,
    fresh: bool,
    all: bool,
    spill: &mut AfterQueue,
) -> Result<(u64, Vec<Row>)> {
    cx.xact.command_counter_increment()?;
    let mut snap = if fresh || !cx.xact_snapshot {
        cx.xact.snapshot()
    } else {
        cx.snapshot.clone()
    };
    snap.curcid = cx.xact.command_id(false);
    // a partition pending detach is gone for the RI query's snapshot
    // (find_inheritance_children_extended with the pushed snapshot)
    let cat = (cx.io.cat.nodetached_for(cx.cluster, &snap)).map_or(cx.io.cat, |c| &**c);
    crate::rewrite::rewrite(cat, cx.io.sp, cx.io.dt, None, &mut q)?;
    let planned = plan_in_session(cat, cx.io.env, &q)?;
    let io = IoCx {
        cat,
        sp: cx.io.sp,
        cfg: cx.io.cfg,
        dt: cx.io.dt,
        env: cx.io.env,
    };
    let mut ecx = ExecCx::new(cx.cluster, cx.xact, &snap, io, cx.cancel, &planned);
    ecx.xact_snapshot = cx.xact_snapshot;
    // transaction-snapshot mode with a fresh snapshot: error out on rows
    // the transaction snapshot wouldn't see
    if fresh && cx.xact_snapshot {
        let mut cs = cx.snapshot.clone();
        cs.curcid = snap.curcid;
        ecx.crosscheck = Some(cs);
    }
    ecx.ext_params = vals;
    let out = if let crate::nodes::Plan::ModifyTable { .. } = planned.plan {
        let (n, _) = exec::modify::run_into(&ecx, &planned.plan, spill)?;
        (n, Vec::new())
    } else {
        let mut node = exec::init(&ecx, &planned.plan)?;
        let mut rows = Vec::new();
        while let Some(r) = node.next(&ecx)? {
            cx.check_cancel()?;
            rows.push(r);
            if !all {
                break;
            }
        }
        (rows.len() as u64, rows)
    };
    cx.notices.borrow_mut().extend(ecx.notices.take());
    Ok(out)
}

/// `errtableconstraint` of the referencing table.
fn on_table(cat: &CatalogSnapshot, mut e: PgError, relid: Oid, con: &str) -> PgError {
    let rel = cat.rel(relid);
    e.schema = rel
        .and_then(|r| cat.namespace(r.relnamespace))
        .map(|n| n.nspname.clone());
    e.table = rel.map(|r| r.relname.clone());
    e.constraint = Some(con.to_string());
    e
}

fn relname(cat: &CatalogSnapshot, relid: Oid) -> String {
    cat.rel(relid).map_or(String::new(), |r| r.relname.clone())
}

/// `ri_ReportViolation`: `keys` are `(column name, type, value)`.
fn violation(
    cx: &ExecCx,
    i: &Info,
    keys: &[(String, Oid, Option<types::Datum>)],
    onfk: bool,
    restrict: bool,
) -> Result<PgError> {
    let cat = cx.io.cat;
    let (mut names, mut vals) = (Vec::new(), Vec::new());
    for (n, t, v) in keys {
        names.push(n.clone());
        vals.push(match v {
            Some(d) => typeio::output(&cx.io, *t, d)?,
            None => "null".into(),
        });
    }
    let (names, vals) = (names.join(", "), vals.join(", "));
    let fkname = relname(cat, i.con.conrelid);
    let pkname = relname(cat, i.con.confrelid);
    let con = i.con.conname.as_str();
    // no key values when row-level security hides the rows
    let checked = if onfk {
        i.con.conrelid
    } else {
        i.con.confrelid
    };
    let shown = !crate::rowsecurity::hides(&cx.io, checked);
    let e = if onfk {
        let e = error!(
            sqlstate::FOREIGN_KEY_VIOLATION,
            "insert or update on table \"%s\" violates foreign key constraint \"%s\"", &fkname, con
        );
        match shown {
            true => e.detail(
                "Key (%s)=(%s) is not present in table \"%s\".",
                errors::args![names, vals, pkname],
            ),
            false => e.detail("Key is not present in table \"%s\".", errors::args![pkname]),
        }
    } else if restrict {
        let e = error!(
            sqlstate::RESTRICT_VIOLATION,
            "update or delete on table \"%s\" violates RESTRICT setting of foreign key constraint \"%s\" on table \"%s\"",
            &pkname,
            con,
            &fkname
        );
        match shown {
            true => e.detail(
                "Key (%s)=(%s) is referenced from table \"%s\".",
                errors::args![names, vals, fkname],
            ),
            false => e.detail(
                "Key is referenced from table \"%s\".",
                errors::args![fkname],
            ),
        }
    } else {
        let e = error!(
            sqlstate::FOREIGN_KEY_VIOLATION,
            "update or delete on table \"%s\" violates foreign key constraint \"%s\" on table \"%s\"",
            &pkname,
            con,
            &fkname
        );
        match shown {
            true => e.detail(
                "Key (%s)=(%s) is still referenced from table \"%s\".",
                errors::args![names, vals, fkname],
            ),
            false => e.detail(
                "Key is still referenced from table \"%s\".",
                errors::args![fkname],
            ),
        }
    };
    Ok(on_table(cat, e, i.con.conrelid, con))
}

fn match_full_error(cat: &CatalogSnapshot, i: &Info) -> PgError {
    let e = error!(
        sqlstate::FOREIGN_KEY_VIOLATION,
        "insert or update on table \"%s\" violates foreign key constraint \"%s\"",
        relname(cat, i.con.conrelid),
        i.con.conname.as_str()
    )
    .detail(
        "MATCH FULL does not allow mixing of null and nonnull key values.",
        vec![],
    );
    on_table(cat, e, i.con.conrelid, &i.con.conname)
}

/// The key values of `row` (a whole row of `relid`) at `attnums`, as
/// `(name, type, value)`.
fn key_of(
    cat: &CatalogSnapshot,
    relid: Oid,
    attnums: &[i16],
    row: &Row,
) -> Vec<(String, Oid, Option<types::Datum>)> {
    attnums
        .iter()
        .map(|&a| {
            let (n, t) = att(cat, relid, a);
            (n, t, row.get(a as usize - 1).cloned().flatten())
        })
        .collect()
}

/// One queued RI trigger call (`ExecCallTriggerFunc` of an `RI_FKey_*`
/// function): `old`/`new` are whole rows of the trigger's table, the
/// tids those of the rows.
pub(crate) fn fire(
    cx: &ExecCx,
    f: RiFn,
    con: Oid,
    (old, new): (Option<&Row>, Option<&Row>),
    new_tid: Option<Tid>,
    spill: &mut AfterQueue,
) -> Result<()> {
    let cat = cx.io.cat;
    // A deferred event of a constraint dropped since.
    if cat.constraint(con).is_none() {
        return Ok(());
    }
    let i = info(cat, con)?;
    match f {
        RiFn::CheckIns | RiFn::CheckUpd => {
            let Some(new) = new else { return Ok(()) };
            check(cx, &i, new, new_tid, spill)
        }
        RiFn::NoActionDel | RiFn::NoActionUpd => restrict(cx, &i, old.unwrap(), true, spill),
        RiFn::RestrictDel | RiFn::RestrictUpd => restrict(cx, &i, old.unwrap(), false, spill),
        RiFn::CascadeDel => {
            let (sql, types) = fk_where(cat, &i, format!("DELETE FROM {}", fkrel(cat, &i)), 1);
            let vals = key_vals(old.unwrap(), &i.pk);
            run(
                cx,
                &sql,
                (&types, vals),
                true,
                Who::Owner(i.con.conrelid, false),
                spill,
            )
            .map(drop)
        }
        RiFn::CascadeUpd => {
            let (old, new) = (old.unwrap(), new.unwrap());
            let n = i.fk.len();
            let mut sql = format!("UPDATE {} SET", fkrel(cat, &i));
            for (k, &a) in i.fk.iter().enumerate() {
                let sep = if k == 0 { "" } else { "," };
                sql.push_str(&format!(
                    "{sep} {} = ${}",
                    qname(&att(cat, i.con.conrelid, a).0),
                    k + 1
                ));
            }
            let (sql, mut types) = fk_where(cat, &i, sql, n + 1);
            let pk_types = types.clone();
            types.extend(pk_types);
            let mut vals = key_vals(new, &i.pk);
            vals.extend(key_vals(old, &i.pk));
            run(
                cx,
                &sql,
                (&types, vals),
                true,
                Who::Owner(i.con.conrelid, false),
                spill,
            )
            .map(drop)
        }
        RiFn::SetNullDel | RiFn::SetNullUpd | RiFn::SetDefaultDel | RiFn::SetDefaultUpd => {
            let null = matches!(f, RiFn::SetNullDel | RiFn::SetNullUpd);
            let del = matches!(f, RiFn::SetNullDel | RiFn::SetDefaultDel);
            let set_cols = match &i.con.confdelsetcols {
                Some(c) if del && !c.is_empty() => c.clone(),
                _ => i.fk.clone(),
            };
            let mut sql = format!("UPDATE {} SET", fkrel(cat, &i));
            for (k, &a) in set_cols.iter().enumerate() {
                let sep = if k == 0 { "" } else { "," };
                sql.push_str(&format!(
                    "{sep} {} = {}",
                    qname(&att(cat, i.con.conrelid, a).0),
                    if null { "NULL" } else { "DEFAULT" }
                ));
            }
            let (sql, types) = fk_where(cat, &i, sql, 1);
            let old = old.unwrap();
            let who = Who::Owner(i.con.conrelid, false);
            run(cx, &sql, (&types, key_vals(old, &i.pk)), true, who, spill)?;
            if null {
                return Ok(());
            }
            // The default may be the deleted key itself.
            restrict(cx, &i, old, true, spill)
        }
    }
}

fn fkrel(cat: &CatalogSnapshot, i: &Info) -> String {
    let r = i.con.conrelid;
    format!("{}{}", only(cat, r), qrel(cat, r))
}

fn key_vals(row: &Row, attnums: &[i16]) -> Row {
    attnums
        .iter()
        .map(|&a| row.get(a as usize - 1).cloned().flatten())
        .collect()
}

/// `sql` + ` WHERE $n = fkatt1 [AND ...]` with the PK = FK operators,
/// the parameters numbered from `first`; their types (the PK columns').
fn fk_where(cat: &CatalogSnapshot, i: &Info, mut sql: String, first: usize) -> (String, Vec<Oid>) {
    let mut types = Vec::new();
    for k in 0..i.fk.len() {
        let pt = att(cat, i.con.confrelid, i.pk[k]).1;
        let (fname, ft) = att(cat, i.con.conrelid, i.fk[k]);
        let sep = if k == 0 { "WHERE" } else { "AND" };
        qual(
            cat,
            &mut sql,
            sep,
            (&format!("${}", first + k), pt),
            i.pf[k],
            (&qname(&fname), ft),
        );
        types.push(pt);
    }
    (sql, types)
}

/// `RI_FKey_check`: the new row's key must be in the referenced table.
fn check(
    cx: &ExecCx,
    i: &Info,
    new: &Row,
    new_tid: Option<Tid>,
    spill: &mut AfterQueue,
) -> Result<()> {
    let cat = cx.io.cat;
    let fk_rel = i.con.conrelid;
    // Only the latest live version of the row is checked (SnapshotSelf).
    if let Some(tid) = new_tid {
        cx.xact.command_counter_increment()?;
        let mut snap = cx.xact.snapshot();
        snap.curcid = cx.xact.command_id(false);
        let loc = cat.locator(cx.cluster, fk_rel)?;
        if cx.xact.fetch(loc, tid, &snap)?.is_none() {
            return Ok(());
        }
    }
    match null_check(new, &i.fk) {
        Nulls::All => return Ok(()),
        Nulls::Some if i.con.confmatchtype == b'f' => return Err(match_full_error(cat, i)),
        Nulls::Some => return Ok(()),
        Nulls::None => {}
    }
    let pk_rel = i.con.confrelid;
    let n = i.fk.len();
    // PERIOD: the referencing range must be covered by the referenced
    // rows' ranges together.
    let mut sql = match i.period {
        Some(_) => format!(
            "SELECT 1 FROM (SELECT {} AS r FROM {}{} x",
            qname(&att(cat, pk_rel, i.pk[n - 1]).0),
            only(cat, pk_rel),
            qrel(cat, pk_rel)
        ),
        None => format!("SELECT 1 FROM {}{} x", only(cat, pk_rel), qrel(cat, pk_rel)),
    };
    let mut types = Vec::new();
    for k in 0..n {
        let (pname, pt) = att(cat, pk_rel, i.pk[k]);
        let ft = att(cat, fk_rel, i.fk[k]).1;
        let sep = if k == 0 { "WHERE" } else { "AND" };
        qual(
            cat,
            &mut sql,
            sep,
            (&qname(&pname), pt),
            i.pf[k],
            (&format!("${}", k + 1), ft),
        );
        types.push(ft);
    }
    sql.push_str(" FOR KEY SHARE OF x");
    if let Some((_, agged, _)) = i.period {
        sql.push_str(") x1 HAVING ");
        let p = format!("${n}");
        let agg = ("pg_catalog.range_agg", ANYMULTIRANGE);
        qual(cat, &mut sql, "", (&p, types[n - 1]), agged, agg);
        sql.push_str("(x1.r)");
    }
    // ri_fastpath_is_applicable / ri_check_fastpath_index (the part that
    // changes which errors carry SPI's context)
    // ponytail: btree index, collation and opfamily conditions not checked.
    let fast = i.period.is_none()
        && cat.rel(pk_rel).is_some_and(|r| r.relkind != b'p')
        && (0..n).all(|k| {
            let ft = att(cat, fk_rel, i.fk[k]).1;
            cat.oper(i.pf[k])
                .is_some_and(|o| cat.is_binary_coercible(ft, o.oprright))
        });
    if fast {
        storage::injection_point!(cx.xact, "ri-before-pk-lock")?;
    }
    let who = Who::Owner(pk_rel, fast);
    // detectNewRows must be true when a partitioned table is on the
    // referenced side (a fresh snapshot for find_inheritance_children)
    let parted = cat.rel(pk_rel).is_some_and(|r| r.relkind == b'p');
    let vals = key_vals(new, &i.fk);
    let (n, _) = run(cx, &sql, (&types, vals), parted, who, spill)?;
    if n == 0 {
        return Err(violation(
            cx,
            i,
            &key_of(cat, fk_rel, &i.fk, new),
            true,
            false,
        )?);
    }
    Ok(())
}

/// `ri_restrict`: no referencing row may have the old key (NO ACTION:
/// unless another row now has it).
fn restrict(
    cx: &ExecCx,
    i: &Info,
    old: &Row,
    no_action: bool,
    spill: &mut AfterQueue,
) -> Result<()> {
    let cat = cx.io.cat;
    let (fk_rel, pk_rel) = (i.con.conrelid, i.con.confrelid);
    let vals = key_vals(old, &i.pk);
    // PERIOD: the main query looks for replacement rows itself.
    if no_action && i.period.is_none() {
        // ri_Check_Pk_Match
        let mut sql = format!("SELECT 1 FROM {}{} x", only(cat, pk_rel), qrel(cat, pk_rel));
        let mut types = Vec::new();
        for k in 0..i.pk.len() {
            let (pname, pt) = att(cat, pk_rel, i.pk[k]);
            let sep = if k == 0 { "WHERE" } else { "AND" };
            qual(
                cat,
                &mut sql,
                sep,
                (&qname(&pname), pt),
                i.pp[k],
                (&format!("${}", k + 1), pt),
            );
            types.push(pt);
        }
        sql.push_str(" FOR KEY SHARE OF x");
        if run(
            cx,
            &sql,
            (&types, vals.clone()),
            true,
            Who::Owner(pk_rel, false),
            spill,
        )?
        .0 > 0
        {
            return Ok(());
        }
    }
    let (mut sql, types) = fk_where(cat, i, format!("SELECT 1 FROM {} x", fkrel(cat, i)), 1);
    // PERIOD (NO ACTION): only the part of a referencing range within the
    // old row's range counts, and only if the remaining referenced rows
    // don't cover it:
    //   AND NOT coalesce((x.fkperiod * $n) <@ (SELECT range_agg(r) FROM
    //     (SELECT y.pkperiod r FROM pk y WHERE $1 = y.pkatt1 [AND ...]
    //      FOR KEY SHARE OF y) y2), false)
    if let (Some((_, agged, intersect)), true) = (i.period, no_action) {
        let n = i.pk.len();
        let p = format!("${n}");
        let pk_period = att(cat, pk_rel, i.pk[n - 1]);
        let fk_period = att(cat, fk_rel, i.fk[n - 1]);
        sql.push_str(" AND NOT coalesce(");
        let mut inter = String::from("(");
        qual(
            cat,
            &mut inter,
            "",
            (&qname(&fk_period.0), fk_period.1),
            intersect,
            (&p, pk_period.1),
        );
        inter.push(')');
        let mut repl = format!(
            "(SELECT pg_catalog.range_agg(r) FROM (SELECT y.{} r FROM {}{} y",
            qname(&pk_period.0),
            only(cat, pk_rel),
            qrel(cat, pk_rel)
        );
        for k in 0..n {
            let (pname, pt) = att(cat, pk_rel, i.pk[k]);
            let sep = if k == 0 { "WHERE" } else { "AND" };
            qual(
                cat,
                &mut repl,
                sep,
                (&format!("${}", k + 1), pt),
                i.pp[k],
                (&qname(&pname), pt),
            );
        }
        repl.push_str(" FOR KEY SHARE OF y) y2)");
        qual(
            cat,
            &mut sql,
            "",
            (&inter, fk_period.1),
            agged,
            (&repl, ANYMULTIRANGE),
        );
        sql.push_str(", false)");
    }
    sql.push_str(" FOR KEY SHARE OF x");
    if run(
        cx,
        &sql,
        (&types, vals),
        true,
        Who::Owner(fk_rel, false),
        spill,
    )?
    .0 > 0
    {
        return Err(violation(
            cx,
            i,
            &key_of(cat, pk_rel, &i.pk, old),
            false,
            !no_action,
        )?);
    }
    Ok(())
}

/// `RI_Initial_Check`: the existing rows of the referencing table against
/// a new (or validated) constraint, with one outer join.
pub(crate) fn initial_check(cx: &ExecCx, con: Oid) -> Result<()> {
    let cat = cx.io.cat;
    let i = info(cat, con)?;
    let (fk_rel, pk_rel) = (i.con.conrelid, i.con.confrelid);
    let fk_names: Vec<(String, Oid)> = i.fk.iter().map(|&a| att(cat, fk_rel, a)).collect();
    // the planner of the check query opens both tables' indexes (get_relation_info)
    if let Some(env) = cx.io.env {
        for rel in [fk_rel, pk_rel] {
            for ix in cat.indexes_of(rel).filter(|i| i.indislive) {
                env.xact.lock_relation(
                    cat.db.oid,
                    ix.indexrelid,
                    parser::ast::ACCESS_SHARE_LOCK,
                )?;
            }
        }
    }
    // No outer join for PERIOD keys (validateForeignKeyConstraint).
    if i.period.is_some() {
        return check_each(cx, &i, &fk_names);
    }
    let mut sql = String::from("SELECT ");
    for (k, (n, _)) in fk_names.iter().enumerate() {
        let sep = if k == 0 { "" } else { ", " };
        sql.push_str(&format!("{sep}fk.{}", qname(n)));
    }
    sql.push_str(&format!(
        " FROM {}{} fk LEFT OUTER JOIN {}{} pk ON",
        only(cat, fk_rel),
        qrel(cat, fk_rel),
        only(cat, pk_rel),
        qrel(cat, pk_rel)
    ));
    for (k, (fname, ftype)) in fk_names.iter().enumerate() {
        let (pname, pt) = att(cat, pk_rel, i.pk[k]);
        let pcoll = cat.attribute(pk_rel, i.pk[k]).map_or(0, |a| a.attcollation);
        let fcoll = cat.attribute(fk_rel, i.fk[k]).map_or(0, |a| a.attcollation);
        let sep = if k == 0 { "(" } else { "AND" };
        qual(
            cat,
            &mut sql,
            sep,
            (&format!("pk.{}", qname(&pname)), pt),
            i.pf[k],
            (&format!("fk.{}", qname(fname)), *ftype),
        );
        if pcoll != fcoll
            && let Some(c) = cat.collation(pcoll)
        {
            let nsp = cat
                .namespace(c.collnamespace)
                .map_or("", |n| n.nspname.as_str());
            sql.push_str(&format!(" COLLATE {}.{}", qname(nsp), qname(&c.collname)));
        }
    }
    let pk0 = att(cat, pk_rel, i.pk[0]).0;
    sql.push_str(&format!(") WHERE pk.{} IS NULL AND (", qname(&pk0)));
    for (k, (n, _)) in fk_names.iter().enumerate() {
        let sep = match (k, i.con.confmatchtype) {
            (0, _) => "",
            (_, b'f') => " OR ",
            _ => " AND ",
        };
        sql.push_str(&format!("{sep}fk.{} IS NOT NULL", qname(n)));
    }
    sql.push(')');
    let mut spill = AfterQueue::default();
    // SELECT on both tables' key columns, else a check of each row.
    let sel = |relid: Oid, cols: &[i16]| crate::aclchk::RelPerm {
        relid,
        required: catalog::ACL_SELECT,
        selected: cols.iter().copied().collect(),
        ..Default::default()
    };
    let perms = crate::aclchk::Perms {
        rels: vec![sel(pk_rel, &i.pk), sel(fk_rel, &i.fk)],
        ..Default::default()
    };
    let (role, su) = cx.io.env.map_or((0, true), |e| (e.role, e.superuser));
    if crate::aclchk::check_as(cat, role, su, &perms).is_err() {
        return check_each(cx, &i, &fk_names);
    }
    let (_, rows) = run(cx, &sql, (&[], Vec::new()), true, Who::User, &mut spill)?;
    let Some(row) = rows.into_iter().next() else {
        return Ok(());
    };
    let keys: Vec<(String, Oid, Option<types::Datum>)> = fk_names
        .into_iter()
        .zip(row)
        .map(|((n, t), v)| (n, t, v))
        .collect();
    if i.con.confmatchtype == b'f' && keys.iter().any(|k| k.2.is_none()) {
        return Err(match_full_error(cat, &i));
    }
    Err(violation(cx, &i, &keys, true, false)?)
}

/// `validateForeignKeyConstraint`'s fallback: `RI_FKey_check_ins` for
/// each existing row.
fn check_each(cx: &ExecCx, i: &Info, fk_names: &[(String, Oid)]) -> Result<()> {
    let cat = cx.io.cat;
    let fk_rel = i.con.conrelid;
    let cols: Vec<String> = fk_names.iter().map(|(n, _)| qname(n)).collect();
    let sql = format!("SELECT {} FROM ONLY {}", cols.join(", "), qrel(cat, fk_rel));
    let mut spill = AfterQueue::default();
    let (_, rows) = run(cx, &sql, (&[], Vec::new()), true, Who::Scan, &mut spill)?;
    let natts = cat.columns(fk_rel).len();
    for r in rows {
        let mut full: Row = vec![None; natts];
        for (k, v) in r.into_iter().take(i.fk.len()).enumerate() {
            full[i.fk[k] as usize - 1] = v;
        }
        check(cx, i, &full, None, &mut spill)?;
    }
    Ok(())
}

/// `RI_PartitionRemove_Check`: no row of the referencing table may
/// reference a row of the partition being detached (the referenced side
/// of copy `con`).
// ponytail: no `pg_get_partconstrdef_string` filter (the partition's rows
// satisfy it anyway; stock adds it for the planner).
pub(crate) fn partition_remove_check(cx: &ExecCx, con: Oid) -> Result<()> {
    let cat = cx.io.cat;
    let i = info(cat, con)?;
    let (fk_rel, pk_rel) = (i.con.conrelid, i.con.confrelid);
    let fk_names: Vec<(String, Oid)> = i.fk.iter().map(|&a| att(cat, fk_rel, a)).collect();
    let cols: Vec<String> = fk_names
        .iter()
        .map(|(n, _)| format!("fk.{}", qname(n)))
        .collect();
    let mut sql = format!(
        "SELECT {} FROM {}{} fk JOIN {} pk ON",
        cols.join(", "),
        only(cat, fk_rel),
        qrel(cat, fk_rel),
        qrel(cat, pk_rel)
    );
    for (k, (fname, ftype)) in fk_names.iter().enumerate() {
        let (pname, pt) = att(cat, pk_rel, i.pk[k]);
        let sep = if k == 0 { "(" } else { "AND" };
        qual(
            cat,
            &mut sql,
            sep,
            (&format!("pk.{}", qname(&pname)), pt),
            i.pf[k],
            (&format!("fk.{}", qname(fname)), *ftype),
        );
    }
    sql.push_str(") WHERE (");
    let sep = if i.con.confmatchtype == b'f' {
        " OR "
    } else {
        " AND "
    };
    sql.push_str(
        &cols
            .iter()
            .map(|c| format!("{c} IS NOT NULL"))
            .collect::<Vec<_>>()
            .join(sep),
    );
    sql.push(')');
    let mut spill = AfterQueue::default();
    let (_, rows) = run(cx, &sql, (&[], Vec::new()), true, Who::Scan, &mut spill)?;
    let Some(row) = rows.into_iter().next() else {
        return Ok(());
    };
    let (mut names, mut vals) = (Vec::new(), Vec::new());
    for ((n, t), v) in fk_names.into_iter().zip(row) {
        names.push(n);
        vals.push(match v {
            Some(d) => typeio::output(&cx.io, t, &d)?,
            None => "null".into(),
        });
    }
    let e = error!(
        sqlstate::FOREIGN_KEY_VIOLATION,
        "removing partition \"%s\" violates foreign key constraint \"%s\"",
        relname(cat, pk_rel),
        i.con.conname.as_str()
    )
    .detail(
        "Key (%s)=(%s) is still referenced from table \"%s\".",
        errors::args![names.join(", "), vals.join(", "), relname(cat, fk_rel)],
    );
    Err(on_table(cat, e, fk_rel, &i.con.conname))
}
