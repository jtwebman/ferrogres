//! Triggers (src/backend/commands/trigger.c): CREATE [CONSTRAINT]
//! TRIGGER (`CreateTriggerFiringOn`), DROP TRIGGER, ALTER TRIGGER ...
//! RENAME (`renametrig`), ALTER TABLE ENABLE/DISABLE TRIGGER
//! (`EnableDisableTrigger`), and firing them: [`RelTriggers`] is a
//! table's `TriggerDesc`, [`AfterQueue`] the after-trigger event queue of
//! one statement (`AfterTriggerSaveEvent` .. `AfterTriggerEndQuery`).
//!
//! Deferred constraint triggers wait in the session ([`Deferred`]) for
//! COMMIT or SET CONSTRAINTS ... IMMEDIATE; RI triggers are
//! [`crate::ri_triggers`].
//!
//! Transition tables (REFERENCING): [`TransTables`] collect a statement's
//! old and new rows per (table, event); the triggers' events share them,
//! and the trigger function sees them as named relations
//! ([`crate::Session::enr`], `RteKind::Enr`).

use crate::QueryCtx;
use crate::analyze::{Cx, ExprKind, ParseState, collate::assign_expr_collations, not_supported};
use crate::exec::ExecCx;
use crate::exec::expr::{ExprState, Layout, Row, compile_checked};
use crate::spi::SpiColumn;
use crate::utility::UtilityResult;
use catalog::{CatalogSnapshot, FuncOpts, NewTrigger, PG_TRIGGER, PgClass, PgTrigger};
use errors::{Arg, PgError, Result, error, sqlstate};
use parser::ast::{self, DropBehavior, Node, ObjectType, Stmt};
use std::rc::Rc;
use storage::Oid;

pub(crate) const ROW: i16 = ast::TRIGGER_TYPE_ROW;
pub(crate) const BEFORE: i16 = ast::TRIGGER_TYPE_BEFORE;
pub(crate) const AFTER: i16 = ast::TRIGGER_TYPE_AFTER;
pub(crate) const INSTEAD: i16 = ast::TRIGGER_TYPE_INSTEAD;
pub(crate) const INSERT: i16 = ast::TRIGGER_TYPE_INSERT;
pub(crate) const DELETE: i16 = ast::TRIGGER_TYPE_DELETE;
pub(crate) const UPDATE: i16 = ast::TRIGGER_TYPE_UPDATE;
pub(crate) const TRUNCATE: i16 = ast::TRIGGER_TYPE_TRUNCATE;
const TRIGGER_TYPE: Oid = 2279;
const PG_CLASS: Oid = 1259;

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::CreateTrig(_) => true,
        Stmt::Drop(d) => d.remove_type == ObjectType::Trigger,
        Stmt::Rename(r) => r.rename_type == ObjectType::Trigger,
        _ => false,
    }
}

pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let tag = match stmt {
        Stmt::CreateTrig(_) => "CREATE TRIGGER",
        Stmt::Drop(_) => "DROP TRIGGER",
        _ => "ALTER TRIGGER",
    };
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction", tag
        ));
    }
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let mut notices = Vec::new();
    let catalog = match stmt {
        Stmt::CreateTrig(s) => Some(create_trigger(&cx, ctx, s)?),
        Stmt::Drop(d) => drop_triggers(&cx, ctx, d, &mut notices)?,
        Stmt::Rename(r) => Some(rename_trigger(&cx, ctx, r)?),
        _ => unreachable!(),
    };
    ctx.xact.command_counter_increment()?;
    Ok(UtilityResult {
        tag: tag.into(),
        catalog,
        notices,
        rows: None,
    })
}

fn relid_of(cx: &Cx, rv: &ast::RangeVar, missing_ok: bool) -> Result<Option<Oid>> {
    cx.cat.range_var_get_relid(
        cx.sp,
        rv.catalogname.as_deref(),
        rv.schemaname.as_deref(),
        &rv.relname,
        missing_ok,
    )
}

/// An error whose msgid is picked at run time.
fn err(code: errors::SqlState, id: &'static str, args: Vec<errors::Arg>) -> PgError {
    PgError::new(errors::Severity::Error, code, id, args)
}

fn wrong_type(what: &'static str, name: &str, detail: &'static str) -> PgError {
    err(sqlstate::WRONG_OBJECT_TYPE, what, errors::args![name]).detail(detail, vec![])
}

/// `CreateTriggerFiringOn` for a user's CREATE TRIGGER.
fn create_trigger(cx: &Cx, ctx: &QueryCtx, s: &ast::CreateTrigStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let relid = relid_of(cx, &s.relation, false)?.unwrap();
    // trigger.c CreateTriggerFiringOn: table_openrv(ShareRowExclusiveLock)
    crate::lockcmds::lock_rel(ctx, relid, storage::lmgr::SHARE_ROW_EXCLUSIVE)?;
    let rel = cat.rel(relid).unwrap();
    let rname = rel.relname.as_str();
    let not_before_after = s.timing != BEFORE && s.timing != AFTER;
    match rel.relkind {
        b'r' | b'p' => {
            if not_before_after {
                return Err(wrong_type(
                    "\"%s\" is a table",
                    rname,
                    "Tables cannot have INSTEAD OF triggers.",
                ));
            }
            if rel.relkind == b'p' && s.row && !s.transition_rels.is_empty() {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "\"%s\" is a partitioned table", rname
                )
                .detail(
                    "ROW triggers with transition tables are not supported on partitioned tables.",
                    vec![],
                ));
            }
        }
        b'v' => {
            if s.timing != INSTEAD && s.row {
                return Err(wrong_type(
                    "\"%s\" is a view",
                    rname,
                    "Views cannot have row-level BEFORE or AFTER triggers.",
                ));
            }
            if s.events & TRUNCATE != 0 {
                return Err(wrong_type(
                    "\"%s\" is a view",
                    rname,
                    "Views cannot have TRUNCATE triggers.",
                ));
            }
        }
        b'f' => {
            if not_before_after {
                return Err(wrong_type(
                    "\"%s\" is a foreign table",
                    rname,
                    "Foreign tables cannot have INSTEAD OF triggers.",
                ));
            }
            if s.isconstraint {
                return Err(wrong_type(
                    "\"%s\" is a foreign table",
                    rname,
                    "Foreign tables cannot have constraint triggers.",
                ));
            }
        }
        k => {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "relation \"%s\" cannot have triggers", rname
            )
            .detail(crate::tablecmds::relkind_detail(k), vec![]));
        }
    }
    if crate::tablecmds::is_system_class(cat, relid)
        && !ctx.guc.guc().bool("allow_system_table_mods")
    {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied: \"%s\" is a system catalog", rname
        ));
    }
    let constrrelid = match (&s.constrrel, s.isconstraint) {
        (Some(rv), true) => {
            let r = relid_of(cx, rv, false)?.unwrap();
            crate::lockcmds::lock_rel(ctx, r, storage::lmgr::ACCESS_SHARE)?;
            r
        }
        _ => 0,
    };
    crate::aclchk::check_rel(ctx, relid, catalog::ACL_TRIGGER)?;
    if constrrelid != 0 {
        crate::aclchk::check_rel(ctx, constrrelid, catalog::ACL_TRIGGER)?;
    }
    let tgtype = if s.row { ROW } else { 0 } | s.timing | s.events;
    if tgtype & ROW != 0 && tgtype & TRUNCATE != 0 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "TRUNCATE FOR EACH ROW triggers are not supported"
        ));
    }
    if tgtype & INSTEAD != 0 {
        let m = if tgtype & ROW == 0 {
            Some("INSTEAD OF triggers must be FOR EACH ROW")
        } else if s.when_clause.is_some() {
            Some("INSTEAD OF triggers cannot have WHEN conditions")
        } else if !s.columns.is_empty() {
            Some("INSTEAD OF triggers cannot have column lists")
        } else {
            None
        };
        if let Some(m) = m {
            return Err(err(sqlstate::FEATURE_NOT_SUPPORTED, m, vec![]));
        }
    }
    let (oldtable, newtable) = transition_tables(s, rel, tgtype, cat)?;
    // The WHEN condition, over OLD (varno 1) and NEW (varno 2).
    let (qual, qual_deps) = match &s.when_clause {
        Some(raw) => {
            let e = cook_when(cx, relid, raw, tgtype)?;
            let deps = crate::indexcmds::deps_of(cat, relid, &e)?
                .into_iter()
                .filter(|d| !(d.0 == PG_CLASS && d.1 == relid && d.2 == 0))
                .collect();
            (Some(crate::nodes::out::node_to_string(&e)), deps)
        }
        None => (None, Vec::new()),
    };
    // LookupFuncName(funcname, 0, NULL, false)
    let names: Vec<&str> = s.funcname.iter().map(String::as_str).collect();
    let fname = s.funcname.join(".");
    let (cands, _) = cat.func_candidates(cx.sp, &names, Some(0), FuncOpts::default())?;
    let Some(funcoid) = cands.iter().find(|c| c.oid != 0).map(|c| c.oid) else {
        return Err(error!(
            sqlstate::UNDEFINED_FUNCTION,
            "function %s does not exist",
            format!("{fname}()")
        ));
    };
    if !cat.object_aclcheck(
        catalog::PG_PROC_RELID,
        funcoid,
        ctx.role,
        catalog::ACL_EXECUTE,
    ) {
        return Err(crate::aclchk::aclcheck_error(ObjectType::Function, &fname));
    }
    if cat.proc(funcoid).map_or(0, |p| p.prorettype) != TRIGGER_TYPE {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "function %s must return type %s", fname, "trigger"
        ));
    }
    let mut replace = None;
    if let Some(old) = cat
        .triggers(relid)
        .into_iter()
        .find(|t| t.tgname == s.trigname)
    {
        let dup = |m: &'static str| {
            err(
                sqlstate::DUPLICATE_OBJECT,
                m,
                errors::args![s.trigname.as_str(), rname],
            )
        };
        if !s.replace {
            return Err(dup("trigger \"%s\" for relation \"%s\" already exists"));
        }
        if old.tgisinternal || old.tgparentid != 0 {
            return Err(dup(
                "trigger \"%s\" for relation \"%s\" is an internal or a child trigger",
            ));
        }
        if old.tgconstraint != 0 {
            return Err(dup(
                "trigger \"%s\" for relation \"%s\" is a constraint trigger",
            ));
        }
        replace = Some(old.oid);
    }
    let mut attrs: Vec<i16> = Vec::new();
    for c in &s.columns {
        let a = cat
            .columns(relid)
            .iter()
            .find(|a| !a.attisdropped && a.attname == *c)
            .ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_COLUMN,
                    "column \"%s\" of relation \"%s\" does not exist",
                    c.as_str(),
                    rname
                )
            })?;
        if attrs.contains(&a.attnum) {
            return Err(error!(
                sqlstate::DUPLICATE_COLUMN,
                "column \"%s\" specified more than once",
                c.as_str()
            ));
        }
        attrs.push(a.attnum);
    }
    if s.args.len() > i16::MAX as usize {
        return Err(error!(
            sqlstate::TOO_MANY_ARGUMENTS,
            "triggers cannot have more than %d arguments",
            i16::MAX as i32
        ));
    }
    let (trig, mut snap) = cat.create_trigger(
        ctx.xact,
        &NewTrigger {
            relid,
            name: s.trigname.clone(),
            funcoid,
            tgtype,
            constrrelid,
            isconstraint: s.isconstraint,
            deferrable: s.deferrable,
            initdeferred: s.initdeferred,
            args: s.args.clone(),
            attrs,
            qual,
            qual_deps,
            oldtable,
            newtable,
            replace,
            ..Default::default()
        },
    )?;
    if s.row && rel.relkind == b'p' {
        let row = snap.trigger(trig).unwrap().clone();
        snap = clone_to_partitions(ctx, snap, relid, &row, s.replace)?;
    }
    Ok(snap)
}

/// The partition-recursion part of `CreateTriggerFiringOn` and
/// `CloneRowTriggersToPartition`: a copy of ROW trigger `t` of partitioned
/// table `parent` on each of its partitions (recursively).
fn clone_to_partitions(
    ctx: &QueryCtx,
    mut snap: CatalogSnapshot,
    parent: Oid,
    t: &PgTrigger,
    replace: bool,
) -> Result<CatalogSnapshot> {
    for part in snap.inheritance_children(parent) {
        crate::lockcmds::lock_rel(ctx, part, storage::lmgr::SHARE_ROW_EXCLUSIVE)?;
        snap = clone_to_partition(ctx, snap, parent, t, part, replace)?;
    }
    Ok(snap)
}

fn clone_to_partition(
    ctx: &QueryCtx,
    snap: CatalogSnapshot,
    parent: Oid,
    t: &PgTrigger,
    part: Oid,
    replace: bool,
) -> Result<CatalogSnapshot> {
    let map = crate::plan::inherit::translation(&snap, parent, part)?;
    // The WHEN condition over the partition's columns.
    let (qual, qual_deps) = match &t.tgqual {
        Some(q) => {
            let mut e = crate::nodes::read::string_to_node(q)?;
            crate::nodes::read::map_vars(&mut e, 0, &mut |v, depth| {
                let m = *map.get(v.varattno.checked_sub(1)? as usize)?;
                (depth == 0 && v.varattno > 0 && m != v.varattno).then(|| {
                    crate::nodes::Expr::Var(crate::nodes::Var {
                        varattno: m,
                        ..v.clone()
                    })
                })
            });
            let deps = crate::indexcmds::deps_of(&snap, part, &e)?
                .into_iter()
                .filter(|d| !(d.0 == PG_CLASS && d.1 == part && d.2 == 0))
                .collect();
            (Some(crate::nodes::out::node_to_string(&e)), deps)
        }
        None => (None, Vec::new()),
    };
    // UPDATE OF columns, by name
    let attrs = (t.tgattr.iter())
        .filter_map(|&a| {
            let name = &snap.columns(parent).get(a as usize - 1)?.attname;
            let c = snap.columns(part).iter().find(|c| &c.attname == name)?;
            Some(c.attnum)
        })
        .collect();
    let replace = match snap
        .triggers(part)
        .into_iter()
        .find(|x| x.tgname == t.tgname)
    {
        Some(old) if replace => Some(old.oid),
        Some(_) => {
            return Err(err(
                sqlstate::DUPLICATE_OBJECT,
                "trigger \"%s\" for relation \"%s\" already exists",
                errors::args![
                    t.tgname.as_str(),
                    snap.rel(part).map_or("", |r| r.relname.as_str())
                ],
            ));
        }
        None => None,
    };
    let (trig, mut snap) = snap.create_trigger(
        ctx.xact,
        &NewTrigger {
            relid: part,
            name: t.tgname.clone(),
            funcoid: t.tgfoid,
            tgtype: t.tgtype,
            constrrelid: t.tgconstrrelid,
            isconstraint: t.tgconstraint != 0,
            deferrable: t.tgdeferrable,
            initdeferred: t.tginitdeferred,
            args: t.args(),
            attrs,
            qual,
            qual_deps,
            replace,
            parent: t.oid,
            enabled: t.tgenabled,
            ..Default::default()
        },
    )?;
    if snap.rel(part).is_some_and(|r| r.relkind == b'p') {
        let row = snap.trigger(trig).unwrap().clone();
        snap = clone_to_partitions(ctx, snap, part, &row, replace.is_some())?;
    }
    Ok(snap)
}

/// `CloneRowTriggersToPartition`: ATTACH PARTITION copies the parent's
/// user ROW triggers (the foreign keys' internal ones are cloned with the
/// constraints).
pub(crate) fn clone_row_triggers(
    ctx: &QueryCtx,
    mut snap: CatalogSnapshot,
    parent: Oid,
    part: Oid,
) -> Result<CatalogSnapshot> {
    let rows: Vec<PgTrigger> = (snap.triggers(parent).into_iter())
        .filter(|t| t.tgtype & ROW != 0 && !t.tgisinternal)
        .cloned()
        .collect();
    for t in rows {
        snap = clone_to_partition(ctx, snap, parent, &t, part, false)?;
    }
    Ok(snap)
}

/// The REFERENCING clause's checks: the OLD TABLE and NEW TABLE names.
type Transition = (Option<String>, Option<String>);
fn transition_tables(
    s: &ast::CreateTrigStmt,
    rel: &PgClass,
    tgtype: i16,
    cat: &CatalogSnapshot,
) -> Result<Transition> {
    let (mut old, mut new): Transition = (None, None);
    let bad = |code, m: &'static str| Err(err(code, m, vec![]));
    for tt in &s.transition_rels {
        if !tt.is_table {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "ROW variable naming in the REFERENCING clause is not supported"
            )
            .hint(
                "Use OLD TABLE or NEW TABLE for naming transition tables.",
                vec![],
            ));
        }
        let name = rel.relname.as_str();
        if rel.relkind == b'f' {
            return Err(wrong_type(
                "\"%s\" is a foreign table",
                name,
                "Triggers on foreign tables cannot have transition tables.",
            ));
        }
        if rel.relkind == b'v' {
            return Err(wrong_type(
                "\"%s\" is a view",
                name,
                "Triggers on views cannot have transition tables.",
            ));
        }
        if tgtype & ROW != 0 && !cat.inheritance_parents(rel.oid).is_empty() {
            return bad(
                sqlstate::FEATURE_NOT_SUPPORTED,
                if rel.relispartition {
                    "ROW triggers with transition tables are not supported on partitions"
                } else {
                    "ROW triggers with transition tables are not supported on inheritance children"
                },
            );
        }
        if s.timing != AFTER {
            return bad(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "transition table name can only be specified for an AFTER trigger",
            );
        }
        if tgtype & TRUNCATE != 0 {
            return bad(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "TRUNCATE triggers with transition tables are not supported",
            );
        }
        if [INSERT, UPDATE, DELETE]
            .iter()
            .filter(|&&e| tgtype & e != 0)
            .count()
            != 1
        {
            return bad(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "transition tables cannot be specified for triggers with more than one event",
            );
        }
        if !s.columns.is_empty() {
            return bad(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "transition tables cannot be specified for triggers with column lists",
            );
        }
        if tt.is_new {
            if tgtype & (INSERT | UPDATE) == 0 {
                return bad(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "NEW TABLE can only be specified for an INSERT or UPDATE trigger",
                );
            }
            if new.is_some() {
                return bad(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "NEW TABLE cannot be specified multiple times",
                );
            }
            new = Some(tt.name.clone());
        } else {
            if tgtype & (DELETE | UPDATE) == 0 {
                return bad(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "OLD TABLE can only be specified for a DELETE or UPDATE trigger",
                );
            }
            if old.is_some() {
                return bad(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "OLD TABLE cannot be specified multiple times",
                );
            }
            old = Some(tt.name.clone());
        }
    }
    if old.is_some() && old == new {
        return bad(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "OLD TABLE name and NEW TABLE name cannot be the same",
        );
    }
    Ok((old, new))
}

/// The WHEN condition (`transformWhereClause` with OLD and NEW in
/// range, then the checks on the Vars it uses).
fn cook_when(cx: &Cx, relid: Oid, raw: &Node, tgtype: i16) -> Result<crate::nodes::Expr> {
    let cat = cx.cat;
    let mut ps = ParseState::new(cx);
    for alias in ["old", "new"] {
        let rv = ast::RangeVar {
            alias: Some(ast::Alias {
                aliasname: alias.into(),
                colnames: Vec::new(),
            }),
            ..crate::constraints::rangevar_of(cat, relid)
        };
        let ns = ps.add_relation(&rv)?;
        ps.namespace.push(ns);
    }
    let e = ps.with_kind(ExprKind::TriggerWhen, |ps| ps.transform_expr(raw))?;
    let mut e = cx.coerce_to_boolean(e, "WHEN")?;
    assign_expr_collations(cat, &mut e);
    let row = tgtype & ROW != 0;
    // A whole-row reference to NEW arrives as a ROW of its columns.
    if tgtype & BEFORE != 0 && cat.columns(relid).iter().any(|a| a.attgenerated != 0) {
        let reltype = cat.rel(relid).map_or(0, |r| r.reltype);
        let mut at = None;
        crate::nodes::walk_expr(&e, 0, &mut |n, _| {
            if let crate::nodes::Expr::Row(r) = n
                && at.is_none()
                && r.row_typeid == reltype
                && r.args
                    .iter()
                    .any(|a| matches!(a, crate::nodes::Expr::Var(v) if v.varno == 2))
            {
                at = Some(r.location.0);
            }
            at.is_none()
        });
        if let Some(loc) = at {
            return Err(ps.pos(
                error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "BEFORE trigger's WHEN condition cannot reference NEW generated columns"
                )
                .detail(
                    "A whole-row reference is used and the table contains generated columns.",
                    vec![],
                ),
                loc,
            ));
        }
    }
    for v in e.vars() {
        let m = match v.varno {
            1 if !row => Some("statement trigger's WHEN condition cannot reference column values"),
            1 if tgtype & INSERT != 0 => {
                Some("INSERT trigger's WHEN condition cannot reference OLD values")
            }
            2 if !row => Some("statement trigger's WHEN condition cannot reference column values"),
            2 if tgtype & DELETE != 0 => {
                Some("DELETE trigger's WHEN condition cannot reference NEW values")
            }
            _ => None,
        };
        if let Some(m) = m {
            return Err(ps.pos(
                err(sqlstate::INVALID_OBJECT_DEFINITION, m, vec![]),
                v.location.0,
            ));
        }
        if v.varno == 2 && v.varattno < 0 && tgtype & BEFORE != 0 {
            return Err(ps.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "BEFORE trigger's WHEN condition cannot reference NEW system columns"
                ),
                v.location.0,
            ));
        }
        if v.varno == 2 && tgtype & BEFORE != 0 {
            let gen_col = cat
                .attribute(relid, v.varattno)
                .filter(|a| a.attgenerated != 0);
            let any_gen = cat.columns(relid).iter().any(|a| a.attgenerated != 0);
            if v.varattno == 0 && any_gen {
                return Err(ps.pos(
                    error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "BEFORE trigger's WHEN condition cannot reference NEW generated columns"
                    )
                    .detail(
                        "A whole-row reference is used and the table contains generated columns.",
                        vec![],
                    ),
                    v.location.0,
                ));
            }
            if let Some(a) = gen_col.filter(|_| v.varattno > 0) {
                return Err(ps.pos(
                    error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "BEFORE trigger's WHEN condition cannot reference NEW generated columns"
                    )
                    .detail(
                        "Column \"%s\" is a generated column.",
                        errors::args![a.attname.as_str()],
                    ),
                    v.location.0,
                ));
            }
        }
    }
    Ok(e)
}

/// A name list's relation part as a RangeVar (`makeRangeVarFromNameList`).
fn rangevar(names: &[String]) -> ast::RangeVar {
    let (catalogname, schemaname, relname) = match names {
        [r] => (None, None, r.clone()),
        [s, r] => (None, Some(s.clone()), r.clone()),
        [c, s, r, ..] => (Some(c.clone()), Some(s.clone()), r.clone()),
        [] => (None, None, String::new()),
    };
    ast::RangeVar {
        catalogname,
        schemaname,
        relname,
        inh: true,
        relpersistence: b'p',
        alias: None,
        location: -1,
    }
}

/// DROP TRIGGER (`RemoveObjects` for OBJECT_TRIGGER).
fn drop_triggers(
    cx: &Cx,
    ctx: &QueryCtx,
    d: &ast::DropStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let mut roots = Vec::new();
    for obj in &d.objects {
        let names: Vec<String> = match obj {
            Node::List(l) => l
                .iter()
                .filter_map(|n| match n {
                    Node::String(s) => Some(s.clone()),
                    _ => None,
                })
                .collect(),
            _ => return Err(not_supported("this DROP TRIGGER target")),
        };
        let (trig, relnames) = names.split_last().unwrap();
        let rv = rangevar(relnames);
        let skip = |m: &'static str, args: Vec<errors::Arg>| {
            PgError::new(
                errors::Severity::Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                m,
                args,
            )
        };
        if d.missing_ok
            && let Some(s) = &rv.schemaname
            && cat.get_namespace_oid(s, true)?.is_none()
        {
            notices.push(skip(
                "schema \"%s\" does not exist, skipping",
                errors::args![s.as_str()],
            ));
            continue;
        }
        let Some(relid) = relid_of(cx, &rv, d.missing_ok)? else {
            notices.push(skip(
                "relation \"%s\" does not exist, skipping",
                errors::args![relnames.join(".")],
            ));
            continue;
        };
        // get_object_address_relobject: AccessExclusiveLock on the table
        crate::lockcmds::lock_rel(ctx, relid, storage::lmgr::ACCESS_EXCLUSIVE)?;
        let rel = cat.rel(relid).unwrap();
        let Some(t) = cat.triggers(relid).into_iter().find(|t| t.tgname == *trig) else {
            if d.missing_ok {
                notices.push(skip(
                    "trigger \"%s\" for relation \"%s\" does not exist, skipping",
                    errors::args![trig.as_str(), relnames.join(".")],
                ));
                continue;
            }
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "trigger \"%s\" for table \"%s\" does not exist",
                trig.as_str(),
                rel.relname.as_str()
            ));
        };
        if !crate::aclchk::owns(ctx, rel.relowner) {
            return Err(crate::aclchk::not_owner_error(
                ObjectType::Trigger,
                &rel.relname,
            ));
        }
        // a partition's copy goes with its parent trigger only
        // (DEPENDENCY_PARTITION_PRI)
        if t.tgparentid != 0 {
            let m = |o: Oid| Arg::Msg(crate::typecmds::describe(cx, (PG_TRIGGER, o, 0)));
            return Err(error!(
                sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                "cannot drop %s because %s requires it",
                m(t.oid),
                m(t.tgparentid)
            )
            .hint("You can drop %s instead.", vec![m(t.tgparentid)]));
        }
        roots.push((PG_TRIGGER, t.oid, 0));
    }
    if roots.is_empty() {
        return Ok(None);
    }
    let cascade = d.behavior == DropBehavior::Cascade;
    crate::typecmds::perform_deletion(cx, ctx, &roots, cascade, notices).map(Some)
}

/// ALTER TRIGGER ... RENAME TO (`renametrig`).
fn rename_trigger(cx: &Cx, ctx: &QueryCtx, r: &ast::RenameStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let rv = r.relation.as_ref().unwrap();
    let relid = relid_of(cx, rv, false)?.unwrap();
    let rel = cat.rel(relid).unwrap();
    // RangeVarCallbackForRenameTrigger
    if !matches!(rel.relkind, b'r' | b'v' | b'f' | b'p') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "relation \"%s\" cannot have triggers",
            rv.relname.as_str()
        )
        .detail(crate::tablecmds::relkind_detail(rel.relkind), vec![]));
    }
    if !crate::aclchk::owns(ctx, rel.relowner) {
        return Err(crate::aclchk::not_owner_error(
            crate::aclchk::relkind_objtype(rel.relkind),
            &rv.relname,
        ));
    }
    if crate::tablecmds::is_system_class(cat, relid)
        && !ctx.guc.guc().bool("allow_system_table_mods")
    {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied: \"%s\" is a system catalog",
            rv.relname.as_str()
        ));
    }
    // renametrig: AccessExclusiveLock
    crate::lockcmds::lock_rel(ctx, relid, storage::lmgr::ACCESS_EXCLUSIVE)?;
    let sub = r.subname.as_deref().unwrap_or_default();
    let trigs = cat.triggers(relid);
    let Some(t) = trigs.iter().find(|t| t.tgname == sub) else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "trigger \"%s\" for table \"%s\" does not exist",
            sub,
            rel.relname.as_str()
        ));
    };
    if t.tgparentid != 0 {
        let parent = cat.partition_parent(relid).unwrap_or(0);
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot rename trigger \"%s\" on table \"%s\"",
            sub,
            rel.relname.as_str()
        )
        .hint(
            "Rename the trigger on the partitioned table \"%s\" instead.",
            errors::args![cat.rel(parent).map_or("", |r| r.relname.as_str())],
        ));
    }
    if t.tgname == r.newname {
        return Ok(CatalogSnapshot::new(cat.db, cat.rows.clone()));
    }
    if trigs.iter().any(|t| t.tgname == r.newname) {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "trigger \"%s\" for relation \"%s\" already exists",
            r.newname.as_str(),
            rel.relname.as_str()
        ));
    }
    let mut snap = cat.rename_trigger(ctx.xact, t.oid, &r.newname)?;
    // a partitioned table's partitions: the copies (matched by tgparentid)
    let mut todo = vec![(relid, t.oid)];
    while let Some((rel, trig)) = todo.pop() {
        for part in cat.inheritance_children(rel) {
            if let Some(c) = cat
                .triggers(part)
                .into_iter()
                .find(|c| c.tgparentid == trig)
            {
                // renametrig's own check, per partition
                if cat.triggers(part).iter().any(|t| t.tgname == r.newname) {
                    return Err(error!(
                        sqlstate::DUPLICATE_OBJECT,
                        "trigger \"%s\" for relation \"%s\" already exists",
                        r.newname.as_str(),
                        cat.rel(part).map_or("", |r| r.relname.as_str())
                    ));
                }
                snap = snap.rename_trigger(ctx.xact, c.oid, &r.newname)?;
                todo.push((part, c.oid));
            }
        }
    }
    Ok(snap)
}

/// ALTER TABLE ENABLE/DISABLE TRIGGER (`EnableDisableTrigger`): `name`,
/// or all (`None`; user triggers only with `skip_system`).
pub(crate) fn enable_disable(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    name: Option<&str>,
    fires: u8,
    skip_system: bool,
    recurse: bool,
) -> Result<CatalogSnapshot> {
    let mut hit = Vec::new();
    for t in cat.triggers(relid) {
        if name.is_some_and(|n| n != t.tgname) {
            continue;
        }
        if t.tgisinternal {
            if skip_system {
                continue;
            }
            if !ctx.superuser {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied: \"%s\" is a system trigger",
                    t.tgname.as_str()
                ));
            }
        }
        hit.push(t.oid);
    }
    // ROW triggers of a partitioned table: their copies on the partitions
    // too (matched by tgparentid)
    let mut i = 0;
    while i < hit.len() {
        let t = cat.trigger(hit[i]).unwrap();
        if recurse && t.tgtype & ROW != 0 && cat.rel(t.tgrelid).is_some_and(|r| r.relkind == b'p') {
            for part in cat.inheritance_children(t.tgrelid) {
                // EnableDisableTrigger: relation_open(partition, lockmode)
                crate::lockcmds::lock_rel(ctx, part, storage::lmgr::SHARE_ROW_EXCLUSIVE)?;
                let copies = cat.triggers(part).into_iter();
                hit.extend(copies.filter(|c| c.tgparentid == t.oid).map(|c| c.oid));
            }
        }
        i += 1;
    }
    if let Some(n) = name
        && hit.is_empty()
    {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "trigger \"%s\" for table \"%s\" does not exist",
            n,
            cat.rel(relid).map_or("", |r| r.relname.as_str())
        ));
    }
    cat.set_triggers_enabled(ctx.xact, &hit, fires)
}

// --- firing ---

/// `TRIGGER_TYPE_MATCHES`.
fn matches(tgtype: i16, level: i16, timing: i16, event: i16) -> bool {
    tgtype & (ROW | BEFORE | INSTEAD | event) == level | timing | event
}

/// `FindTriggerIncompatibleWithInheritance`: the name of a ROW trigger
/// of `relid` with transition tables.
pub(crate) fn incompatible_with_inheritance(cat: &CatalogSnapshot, relid: Oid) -> Option<&str> {
    (cat.triggers(relid).iter())
        .find(|t| t.tgtype & ROW != 0 && (t.tgoldtable.is_some() || t.tgnewtable.is_some()))
        .map(|t| t.tgname.as_str())
}

/// One trigger, ready to fire.
struct Trig {
    row: PgTrigger,
    args: Vec<String>,
    /// The WHEN condition over the old row then the new one (an error
    /// for what we can't evaluate, raised when it is needed).
    when: Option<std::result::Result<ExprState, PgError>>,
    /// A foreign key's `RI_FKey_*` trigger.
    ri: Option<crate::ri_triggers::RiFn>,
    /// A DEFERRABLE constraint's `unique_key_recheck` trigger.
    recheck: bool,
}

/// A table's triggers (`TriggerDesc`), in firing (name) order.
pub(crate) struct RelTriggers {
    pub rel: PgClass,
    natts: usize,
    /// The positions of the columns that aren't dropped, and those
    /// columns: the rows trigger functions see.
    keep: Vec<usize>,
    cols: Vec<SpiColumn>,
    trigs: Vec<Trig>,
    /// A partition's constraint, for what its inherited BEFORE ROW
    /// triggers change (`ExecBRInsertTriggers`).
    part_check: Option<ExprState>,
}

impl RelTriggers {
    /// `trig_insert_before_row || trig_insert_instead_row`.
    pub(crate) fn has_insert_before_row(&self) -> bool {
        self.trigs.iter().any(|t| {
            matches(t.row.tgtype, ROW, BEFORE, INSERT)
                || matches(t.row.tgtype, ROW, INSTEAD, INSERT)
        })
    }

    /// `RelationBuildTriggers`: `None` if the table has no triggers.
    pub(crate) fn load(cx: &ExecCx, relid: Oid) -> Result<Option<Rc<RelTriggers>>> {
        let cat = cx.io.cat;
        let rows = cat.triggers(relid);
        if rows.is_empty() {
            return Ok(None);
        }
        let rel = cat.rel(relid).unwrap().clone();
        let attrs = cat.columns(relid);
        let natts = attrs.len();
        let mut layout = Layout::new();
        for (i, a) in attrs.iter().enumerate() {
            layout.insert((1, a.attnum), i);
            layout.insert((2, a.attnum), natts + i);
        }
        // tableoid, the system column a WHEN condition can read
        layout.insert((1, -6), 2 * natts);
        layout.insert((2, -6), 2 * natts + 1);
        let mut trigs = Vec::new();
        for t in rows {
            let when = match &t.tgqual {
                Some(q) => {
                    let mut e = crate::nodes::read::string_to_node(q)?;
                    // OLD and NEW are range table entries 1 and 2
                    crate::generated::expand_in_expr_at(cat, rel.oid, &mut e, 1);
                    crate::generated::expand_in_expr_at(cat, rel.oid, &mut e, 2);
                    Some(compile_checked(cx, &e, &layout))
                }
                None => None,
            };
            trigs.push(Trig {
                row: t.clone(),
                args: t.args(),
                when,
                ri: crate::ri_triggers::RiFn::of(cat, t.tgfoid),
                recheck: (cat.proc(t.tgfoid)).is_some_and(|p| {
                    p.prolang == catalog::INTERNAL_LANGUAGE_ID && p.prosrc == "unique_key_recheck"
                }),
            });
        }
        let keep: Vec<usize> = (0..natts).filter(|&i| !attrs[i].attisdropped).collect();
        let cols = keep
            .iter()
            .map(|&i| SpiColumn {
                name: attrs[i].attname.clone(),
                typ: attrs[i].atttypid,
                typmod: attrs[i].atttypmod,
            })
            .collect();
        let part_check = match rel.relispartition && trigs.iter().any(|t| t.row.tgparentid != 0) {
            true => crate::partition::partition_check(cat, relid).ok().flatten(),
            false => None,
        };
        Ok(Some(Rc::new(RelTriggers {
            rel,
            natts,
            keep,
            cols,
            trigs,
            part_check,
        })))
    }

    /// Does an AFTER trigger on `event` name transition tables?
    pub(crate) fn wants_transition(&self, event: i16) -> bool {
        self.trigs.iter().any(|t| {
            t.row.tgtype & (AFTER | INSTEAD | event) == AFTER | event
                && (t.row.tgoldtable.is_some() || t.row.tgnewtable.is_some())
        })
    }

    /// Any row trigger for `event` (BEFORE, AFTER or INSTEAD OF)?
    /// A BEFORE ROW trigger for `event` (GetTupleForTrigger locks the row).
    pub(crate) fn has_before_row(&self, event: i16) -> bool {
        (self.trigs.iter())
            .any(|t| t.row.tgtype & (ROW | BEFORE) == ROW | BEFORE && t.row.tgtype & event != 0)
    }

    pub(crate) fn has_row(&self, event: i16) -> bool {
        self.trigs
            .iter()
            .any(|t| t.row.tgtype & ROW != 0 && t.row.tgtype & event != 0)
    }

    /// `TriggerEnabled`: `tgenabled` against `session_replication_role`,
    /// UPDATE OF columns against the updated ones, and the WHEN condition.
    fn enabled(
        &self,
        cx: &ExecCx,
        t: &Trig,
        event: i16,
        updated: Option<&[bool]>,
        old: Option<&Row>,
        new: Option<&Row>,
    ) -> Result<bool> {
        let replica = cx.io.env.is_some_and(|e| {
            e.guc.guc().get("session_replication_role").as_deref() == Some("replica")
        });
        let fires = match t.row.tgenabled {
            b'D' => false,
            b'R' => replica,
            b'A' => true,
            _ => !replica,
        };
        if !fires {
            return Ok(false);
        }
        if event & UPDATE != 0 && !t.row.tgattr.is_empty() {
            let upd = updated.unwrap_or_default();
            let any = (t.row.tgattr.iter())
                .any(|&a| a > 0 && upd.get(a as usize - 1).copied().unwrap_or(false));
            if !any {
                return Ok(false);
            }
        }
        if let Some(w) = &t.when {
            let w = w.as_ref().map_err(Clone::clone)?;
            let mut both = old.cloned().unwrap_or_else(|| vec![None; self.natts]);
            both.extend(new.cloned().unwrap_or_else(|| vec![None; self.natts]));
            let oid = Some(types::Datum::from_oid(self.rel.oid));
            both.extend([oid.clone(), oid]);
            if !w.eval(&both, cx, None)?.is_some_and(|v| v.as_bool()) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// `ExecCallTriggerFunc`: the row the function returned, as a whole
    /// row of the table.
    fn call(
        &self,
        cx: &ExecCx,
        t: &Trig,
        event: i16,
        old: Option<&Row>,
        new: Option<&Row>,
        trans: Option<&TransTables>,
    ) -> Result<Option<Row>> {
        let t0 = std::time::Instant::now();
        let r = self.call_func(cx, t, event, old, new, trans)?;
        cx.trigger_fired(self.rel.oid, &t.row, t0.elapsed().as_secs_f64());
        Ok(r)
    }

    fn call_func(
        &self,
        cx: &ExecCx,
        t: &Trig,
        event: i16,
        old: Option<&Row>,
        new: Option<&Row>,
        trans: Option<&TransTables>,
    ) -> Result<Option<Row>> {
        let cat = cx.io.cat;
        let p = cat.proc(t.row.tgfoid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for function %u", t.row.tgfoid
            )
        })?;
        if p.prolang == catalog::INTERNAL_LANGUAGE_ID
            && p.prosrc == "suppress_redundant_updates_trigger"
        {
            return suppress_redundant_updates(event, old, new);
        }
        if p.prolang == catalog::INTERNAL_LANGUAGE_ID
            && p.prosrc.starts_with("tsvector_update_trigger")
        {
            let kind = |m: &'static str| err(sqlstate::INTERNAL_ERROR, m, vec![]);
            if event & ROW == 0 {
                return Err(kind("tsvector_update_trigger: must be fired for row"));
            }
            if event & BEFORE == 0 {
                return Err(kind("tsvector_update_trigger: must be fired BEFORE event"));
            }
            if event & (INSERT | UPDATE) == 0 {
                return Err(kind(
                    "tsvector_update_trigger: must be fired for INSERT or UPDATE",
                ));
            }
            let pick = |r: &Row| self.keep.iter().map(|&i| r[i].clone()).collect::<Row>();
            let oldp = old.map(pick).filter(|_| event & UPDATE != 0);
            let out = crate::exec::tsfuncs::tsvector_update_trigger(
                &cx.io,
                &self.cols,
                &t.args,
                p.prosrc.ends_with("bycolumn"),
                oldp.as_ref(),
                &pick(new.ok_or_else(|| kind("tsvector_update_trigger: no new row"))?),
            )?;
            let mut full = vec![None; self.natts];
            for (k, &i) in self.keep.iter().enumerate() {
                full[i] = out[k].clone();
            }
            return Ok(Some(full));
        }
        let session = cx.io.env.map(|e| e.session);
        // an extension's trigger function (lo_manage, autoinc, ...), else
        // the call handler of the function's language
        let c_fn = match p.probin.as_deref() {
            Some(l) if p.prolang == catalog::C_LANGUAGE_ID => {
                match crate::funccmds::ext_function(cat, l, &p.prosrc) {
                    Some(ext::Function::Trigger(f)) => Some(f),
                    _ => None,
                }
            }
            _ => None,
        };
        let pl = match c_fn {
            Some(_) => None,
            None => {
                if let Some(e) = cx.io.env {
                    crate::modules::load_for_lang(cat, e.guc, p.prolang);
                }
                Some(
                    crate::spi::language_handler(cat, session, p.prolang).ok_or_else(|| {
                        error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "trigger functions in language %s are not supported yet",
                            cat.language(p.prolang).map_or("?", |l| l.lanname.as_str())
                        )
                    })?,
                )
            }
        };
        let pick = |r: &Row| self.keep.iter().map(|&i| r[i].clone()).collect::<Row>();
        let columns: Vec<ext::Column> = (self.cols.iter())
            .map(|c| ext::Column {
                name: c.name.clone(),
                typid: c.typ,
                typmod: c.typmod,
            })
            .collect();
        // ponytail: formed for every row-level call, used or not; make it
        // lazy if trigger-heavy loads show it
        let whole = |r: Option<&Row>| -> Result<Option<ext::Datum>> {
            let Some(r) = r.filter(|_| event & 1 != 0) else {
                return Ok(None);
            };
            use crate::exec::record;
            let desc = record::named_desc(cat, self.rel.reltype)?;
            if desc.len() != r.len() {
                return Ok(None);
            }
            let st = record::stamp(cat, self.rel.reltype, &desc)?;
            let d = record::form_datum(&st, &desc, r, true)?;
            Ok(Some(ext::host::datum(&d)))
        };
        let data = ext::TriggerData {
            old_row: whole(old)?,
            new_row: whole(new)?,
            name: &t.row.tgname,
            args: &t.args,
            event,
            relname: &self.rel.relname,
            relid: self.rel.oid,
            rowtype: self.rel.reltype,
            schema: cat
                .namespace(self.rel.relnamespace)
                .map_or("", |n| n.nspname.as_str()),
            columns: &columns,
            old: old.map(|r| ext::host::opt_datums(&pick(r))),
            new: new.map(|r| ext::host::opt_datums(&pick(r))),
            old_table: t.row.tgoldtable.as_deref(),
            new_table: t.row.tgnewtable.as_deref(),
        };
        let depth = session.map(|s| &s.trigger_depth);
        if let Some(d) = depth {
            d.set(d.get() + 1);
        }
        let out = match (c_fn, pl) {
            (Some(f), _) => {
                let ecx = crate::funccmds::ExtCx::exec(cx);
                let out = f(&ecx, &data);
                ext::host::host_result(out).map(|r| r.map(ext::host::host_opt_datums))
            }
            (None, None) => unreachable!("a C trigger function or a handler"),
            (None, Some(pl)) => {
                // SPI_register_trigger_data: the transition tables, by name
                let mut registered = 0;
                if let (Some(s), Some(tt)) = (session, trans) {
                    let mut enrs = s.enrs.borrow_mut();
                    tt.closed.set(true);
                    for (name, rows) in [(&t.row.tgoldtable, &tt.old), (&t.row.tgnewtable, &tt.new)]
                    {
                        if let Some(n) = name {
                            let rows = rows.borrow().iter().map(pick).collect();
                            enrs.push((
                                n.clone(),
                                Rc::new(rows),
                                self.cols
                                    .iter()
                                    .map(|c| (c.name.clone(), c.typ, c.typmod))
                                    .collect(),
                            ));
                            registered += 1;
                        }
                    }
                }
                let out = crate::exec::sqlfunc::as_definer(cx, t.row.tgfoid, |cx| {
                    pl.trigger(cx, t.row.tgfoid, &data)
                });
                if let Some(s) = session {
                    let mut enrs = s.enrs.borrow_mut();
                    let keep = enrs.len() - registered;
                    enrs.truncate(keep);
                }
                out
            }
        };
        if let Some(d) = depth {
            d.set(d.get() - 1);
        }
        Ok(out?.map(|v| {
            let mut full = vec![None; self.natts];
            for (k, &i) in self.keep.iter().enumerate() {
                full[i] = v.get(k).cloned().flatten();
            }
            full
        }))
    }

    /// `ExecBS*Triggers`' `before_stmt_triggers_fired` check: statements
    /// that share a queue (RI cascades) fire them once per table and event.
    pub(crate) fn before_statement_once(
        &self,
        cx: &ExecCx,
        after: &AfterQueue,
        event: i16,
        updated: Option<&[bool]>,
    ) -> Result<()> {
        let tt = after.trans_for(self.rel.oid, event);
        if tt.before_done.replace(true) {
            return Ok(());
        }
        self.before_statement(cx, event, updated)
    }

    /// `ExecBS*Triggers`: the BEFORE STATEMENT triggers of `event`.
    pub(crate) fn before_statement(
        &self,
        cx: &ExecCx,
        event: i16,
        updated: Option<&[bool]>,
    ) -> Result<()> {
        for t in &self.trigs {
            if matches(t.row.tgtype, 0, BEFORE, event)
                && self.enabled(cx, t, event, updated, None, None)?
            {
                self.call(cx, t, BEFORE | event, None, None, None)?;
            }
        }
        Ok(())
    }

    /// `ExecBR*Triggers` (`timing` BEFORE) and `ExecIR*Triggers`
    /// (INSTEAD): run the row triggers of `event` on `old` (UPDATE,
    /// DELETE) and `new` (INSERT, UPDATE; each trigger may replace it).
    /// `false`: a trigger returned NULL, skip the row.
    pub(crate) fn before_row(
        &self,
        cx: &ExecCx,
        timing: i16,
        event: i16,
        old: Option<&Row>,
        mut new: Option<&mut Row>,
        updated: Option<&[bool]>,
    ) -> Result<bool> {
        if timing == BEFORE {
            // ExecInsert, ExecUpdate, ExecDelete: pending foreign inserts are
            // visible to the triggers
            crate::fdw::flush_pending(cx)?;
        }
        for t in &self.trigs {
            if !matches(t.row.tgtype, ROW, timing, event)
                || !self.enabled(cx, t, event, updated, old, new.as_deref())?
            {
                continue;
            }
            match self.call(cx, t, ROW | timing | event, old, new.as_deref(), None)? {
                None => return Ok(false),
                Some(r) => {
                    if let Some(n) = &mut new {
                        // After a partition's row goes through a trigger
                        // it must still fit the partition.
                        if timing == BEFORE
                            && event == INSERT
                            && t.row.tgparentid != 0
                            && **n != r
                            && let Some(pc) = &self.part_check
                            && !pc.eval(&r, cx, None)?.is_none_or(|v| v.as_bool())
                        {
                            let cat = cx.io.cat;
                            return Err(error!(
                                sqlstate::FEATURE_NOT_SUPPORTED,
                                "moving row to another partition during a BEFORE FOR EACH ROW trigger is not supported"
                            )
                            .detail(
                                "Before executing trigger \"%s\", the row was to be in partition \"%s.%s\".",
                                errors::args![
                                    t.row.tgname.as_str(),
                                    cat.namespace(self.rel.relnamespace)
                                        .map_or("", |n| n.nspname.as_str()),
                                    self.rel.relname.as_str()
                                ],
                            ));
                        }
                        **n = r;
                        // a trigger's change to a generated column doesn't
                        // reach the next one
                        if timing == BEFORE {
                            for (v, a) in n.iter_mut().zip(cx.io.cat.columns(self.rel.oid)) {
                                // (stored ones only keep it on INSERT)
                                if a.attgenerated == b'v'
                                    || (a.attgenerated != 0 && event == UPDATE)
                                {
                                    *v = None;
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(true)
    }
}

/// One queued AFTER trigger call (`AfterTriggerEvent`).
#[derive(Clone)]
pub(crate) struct AfterEvent {
    rt: Rc<RelTriggers>,
    trig: usize,
    event: i16,
    old: Option<Row>,
    new: Option<Row>,
    /// The new row's tid (an RI check skips a row that is gone by then).
    new_tid: Option<storage::Tid>,
    /// The old row's tid.
    old_tid: Option<storage::Tid>,
    /// The statement's transition tables, for a trigger that names them.
    trans: Option<Rc<TransTables>>,
    /// The subtransaction that queued it: rolling that back drops it.
    subid: storage::SubTransactionId,
    /// The user that queued it: it fires as that user (`ats_rolid`).
    role: Option<Oid>,
}

impl AfterEvent {
    /// `cancel_prior_stmt_triggers`: a queued statement-level event the
    /// new set of the same table and operation replaces (it then fires
    /// after the row events queued meanwhile, once).
    fn superseded_by(&self, o: &AfterEvent) -> bool {
        self.event & ROW == 0
            && o.event & ROW == 0
            && self.event & (INSERT | UPDATE | DELETE) == o.event & (INSERT | UPDATE | DELETE)
            && self.rt.rel.oid == o.rt.rel.oid
            && match (&self.trans, &o.trans) {
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                _ => true,
            }
    }

    /// What the SET CONSTRAINTS state is kept by: the trigger's
    /// constraint (the trigger itself for a plain one).
    fn key(&self) -> Oid {
        let t = &self.rt.trigs[self.trig].row;
        if t.tgconstraint != 0 {
            t.tgconstraint
        } else {
            t.oid
        }
    }
}

/// SET CONSTRAINTS name: (constraint OID, deferred).
type ByCon = Vec<(Oid, bool)>;

/// The deferred after-trigger events of a transaction and its SET
/// CONSTRAINTS state (`afterTriggers.events`, `afterTriggers.state`).
#[derive(Default)]
pub(crate) struct Deferred {
    /// The transaction this is about (its start time); anything else is
    /// left over from an earlier one and forgotten.
    // ponytail: keyed by transaction start time, not a real transaction
    // id; two transactions of a session starting in the same microsecond
    // would share it.
    xact: i64,
    events: Vec<AfterEvent>,
    /// SET CONSTRAINTS ALL.
    all: Option<bool>,
    /// SET CONSTRAINTS name: (constraint OID, deferred).
    by_con: ByCon,
    /// The SET CONSTRAINTS state before a subtransaction first changed
    /// it (`trans_stack[].state`), back when that rolls back.
    saved: Vec<(storage::SubTransactionId, Option<bool>, ByCon)>,
}

impl Deferred {
    /// `afterTriggerCheckState`: does a deferrable trigger's event wait
    /// for commit?
    fn deferred(&self, key: Oid, initdeferred: bool) -> bool {
        if let Some(&(_, d)) = self.by_con.iter().find(|c| c.0 == key) {
            return d;
        }
        self.all.unwrap_or(initdeferred)
    }
}

/// The session's deferred-trigger state for transaction `x`.
fn deferred_state<'s>(
    session: &'s crate::Session,
    x: &storage::Transaction,
) -> std::cell::RefMut<'s, Deferred> {
    let mut d = session.deferred.borrow_mut();
    if d.xact != x.start_timestamp() {
        *d = Deferred {
            xact: x.start_timestamp(),
            ..Default::default()
        };
    }
    // AfterTriggerEndSubXact(false), done lazily: forget what rolled-back
    // subtransactions queued and set.
    while let Some((id, all, by_con)) = d.saved.last().cloned()
        && !x.subid_live(id)
    {
        d.saved.pop();
        d.all = all;
        d.by_con = by_con;
    }
    d.events.retain(|e| x.subid_live(e.subid));
    d
}

/// `CheckTableNotInUse`'s check of deferred events
/// (`AfterTriggerPendingOnRel`), for statement `stmt`.
pub(crate) fn check_not_in_use(ctx: &QueryCtx, relid: Oid, stmt: &str) -> Result<()> {
    if ctx.session.rels_open.borrow().contains(&relid) || crate::portalcmds::holds(ctx, relid) {
        return Err(error!(
            sqlstate::OBJECT_IN_USE,
            "cannot %s \"%s\" because it is being used by active queries in this session",
            stmt,
            ctx.catalog.rel(relid).map_or("", |r| r.relname.as_str())
        ));
    }
    let d = deferred_state(ctx.session, ctx.xact);
    if d.events.iter().any(|e| e.rt.rel.oid == relid) {
        return Err(error!(
            sqlstate::OBJECT_IN_USE,
            "cannot %s \"%s\" because it has pending trigger events",
            stmt,
            ctx.catalog.rel(relid).map_or("", |r| r.relname.as_str())
        ));
    }
    Ok(())
}

/// Whether COMMIT may have deferred trigger events to fire.
pub(crate) fn has_deferred(session: &crate::Session) -> bool {
    !session.deferred.borrow().events.is_empty()
}

/// The rows a statement wrote to one table for one event, in the table's
/// own columns: the OLD TABLE and NEW TABLE of its transition triggers
/// (`AfterTriggerSaveEvent`'s tuplestores).
#[derive(Default)]
pub(crate) struct TransTables {
    old: std::cell::RefCell<Vec<Row>>,
    new: std::cell::RefCell<Vec<Row>>,
    /// A trigger has seen these: more rows go to new tables.
    closed: std::cell::Cell<bool>,
    /// The BEFORE STATEMENT triggers already ran (`before_trig_done`).
    before_done: std::cell::Cell<bool>,
}

/// The AFTER trigger events of one statement, fired when it ends
/// (`AfterTriggerEndQuery`), in the order they were queued.
/// A handle: clones share the queue (a WITH query's ModifyTable queues
/// into the statement's).
#[derive(Default, Clone)]
pub(crate) struct AfterQueue(Rc<std::cell::RefCell<Vec<AfterEvent>>>, Trans);

/// A statement's transition tables, by (table, event).
type Trans = Rc<std::cell::RefCell<Vec<((Oid, i16), Rc<TransTables>)>>>;

impl AfterQueue {
    /// The transition tables of `rel`'s `event` rows.
    fn trans_for(&self, rel: Oid, event: i16) -> Rc<TransTables> {
        let key = (rel, event & (INSERT | UPDATE | DELETE));
        let mut all = self.1.borrow_mut();
        if let Some(t) = all.iter().find(|t| t.0 == key && !t.1.closed.get()) {
            return t.1.clone();
        }
        let t = Rc::<TransTables>::default();
        all.push((key, t.clone()));
        t
    }

    /// All the events, taken out of the queue.
    pub(crate) fn take_events(&self) -> Vec<AfterEvent> {
        std::mem::take(&mut *self.0.borrow_mut())
    }

    /// Queue `events` (a statement's set replaces its earlier one).
    pub(crate) fn push_events(&self, events: Vec<AfterEvent>) {
        let mut all = self.0.borrow_mut();
        all.retain(|x| !events.iter().any(|e| x.superseded_by(e)));
        all.extend(events);
    }

    /// An empty queue over the same transition tables (the events a
    /// cascaded statement or a WITH query queues, for the same query).
    pub(crate) fn share(&self) -> AfterQueue {
        AfterQueue(Default::default(), self.1.clone())
    }

    /// The transition-table half of `AfterTriggerSaveEvent`: keep a row
    /// this statement wrote to `rt`'s table (given in its columns) for the
    /// triggers that name the tables. A partition's or child's row goes to
    /// the statement's table (`rt`) as that table's row.
    pub(crate) fn capture(
        &mut self,
        rt: &RelTriggers,
        event: i16,
        old: Option<&Row>,
        new: Option<&Row>,
    ) {
        if !rt.wants_transition(event) {
            return;
        }
        let tt = self.trans_for(rt.rel.oid, event);
        if let Some(o) = old {
            tt.old.borrow_mut().push(o.clone());
        }
        if let Some(n) = new {
            tt.new.borrow_mut().push(n.clone());
        }
    }

    /// `AfterTriggerSaveEvent`: queue the AFTER triggers of `level` (ROW
    /// or 0) and `event` that are enabled for these rows; `tids` are the
    /// old and new rows'. Deferred ones wait in the session for commit.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add(
        &mut self,
        cx: &ExecCx,
        rt: &Rc<RelTriggers>,
        level: i16,
        event: i16,
        old: Option<&Row>,
        new: Option<&Row>,
        updated: Option<&[bool]>,
        tids: (Option<storage::Tid>, Option<storage::Tid>),
    ) -> Result<()> {
        self.add_crosspart(cx, rt, level, event, (old, new), updated, tids, None)
    }

    /// [`Self::add`] for a row moved to another partition by an UPDATE
    /// (`is_crosspart_update`): `Some(false)`, the source partition's
    /// DELETE, skips the referenced-side RI triggers copied from a parent;
    /// `Some(true)`, the root's UPDATE, queues only referenced-side RI
    /// triggers.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add_crosspart(
        &mut self,
        cx: &ExecCx,
        rt: &Rc<RelTriggers>,
        level: i16,
        event: i16,
        (old, new): (Option<&Row>, Option<&Row>),
        updated: Option<&[bool]>,
        tids: (Option<storage::Tid>, Option<storage::Tid>),
        crosspart: Option<bool>,
    ) -> Result<()> {
        let mut fresh = Vec::new();
        for (i, t) in rt.trigs.iter().enumerate() {
            if !matches(t.row.tgtype, level, AFTER, event)
                || !rt.enabled(cx, t, event, updated, old, new)?
            {
                continue;
            }
            let pk_side = t.ri.is_some_and(|f| {
                !matches!(
                    f,
                    crate::ri_triggers::RiFn::CheckIns | crate::ri_triggers::RiFn::CheckUpd
                )
            });
            match crosspart {
                Some(false) if pk_side && t.row.tgparentid != 0 => continue,
                Some(true) if !pk_side => continue,
                _ => {}
            }
            // queued only for a row that might conflict (AfterTriggerSaveEvent's
            // recheckIndexes)
            if t.recheck {
                let (Some(n), Some(tid)) = (new, tids.1) else {
                    continue;
                };
                let index = t.row.tgconstrindid;
                if !crate::indexcmds::unique_recheck(cx, rt.rel.oid, index, n, tid, false)? {
                    continue;
                }
            }
            if let Some(f) = t.ri
                && event & (UPDATE | DELETE) != 0
                && !crate::ri_triggers::needed(
                    cx,
                    f,
                    t.row.tgconstraint,
                    rt.rel.oid,
                    (old, new),
                    tids.0,
                )?
            {
                continue;
            }
            let ev = AfterEvent {
                rt: rt.clone(),
                trig: i,
                event: level | event,
                old: old.cloned(),
                new: new.cloned(),
                new_tid: tids.1,
                old_tid: tids.0,
                trans: (t.row.tgoldtable.is_some() || t.row.tgnewtable.is_some())
                    .then(|| self.trans_for(rt.rel.oid, event)),
                subid: cx.xact.subid(),
                role: cx.io.env.map(|e| e.role),
            };
            if t.row.tgdeferrable
                && let Some(env) = cx.io.env
            {
                let mut d = deferred_state(env.session, cx.xact);
                if d.deferred(ev.key(), t.row.tginitdeferred) {
                    // afterTriggerMarkEvents: deferred events can't wait for
                    // the end of the operation.
                    if env.session.in_security_restricted() {
                        return Err(error!(
                            sqlstate::INSUFFICIENT_PRIVILEGE,
                            "cannot fire deferred trigger within security-restricted operation"
                        ));
                    }
                    d.events.push(ev);
                    continue;
                }
            }
            fresh.push(ev);
        }
        self.push_events(fresh);
        Ok(())
    }

    /// `ExecCrossPartitionUpdateForeignKey`'s check: whether a partition
    /// between `leaf` and the root `root` is referenced by a foreign key of
    /// its own (the first such one).
    pub(crate) fn referenced_ancestor(
        cat: &catalog::CatalogSnapshot,
        leaf: Oid,
        root: Oid,
    ) -> Option<Oid> {
        let mut cur = cat.inheritance_parents(leaf).first().copied();
        while let Some(a) = cur.filter(|&a| a != root) {
            let own = cat.triggers(a).into_iter().any(|t| {
                t.tgparentid == 0
                    && t.tgtype & (ROW | UPDATE) == ROW | UPDATE
                    && t.tgtype & BEFORE == 0
                    && crate::ri_triggers::RiFn::of(cat, t.tgfoid).is_some_and(|f| {
                        !matches!(
                            f,
                            crate::ri_triggers::RiFn::CheckIns | crate::ri_triggers::RiFn::CheckUpd
                        )
                    })
            });
            if own {
                return Some(a);
            }
            cur = cat.inheritance_parents(a).first().copied();
        }
        None
    }

    /// `AfterTriggerEndQuery`: fire the queued events, then those the RI
    /// triggers' statements queued, until none are left.
    pub(crate) fn fire(self, cx: &ExecCx) -> Result<()> {
        let trans = self.1;
        let mut q: std::collections::VecDeque<AfterEvent> =
            std::mem::take(&mut *self.0.borrow_mut()).into();
        while let Some(e) = q.pop_front() {
            // AfterTriggerExecute fetches the rows into slots: their pages
            // stay pinned while the trigger runs (no pruning there)
            let pins: Vec<(storage::RelFileLocator, u32)> = match e.event & ROW {
                0 => Vec::new(),
                // A partitioned parent has no storage (its rows' tids are
                // the partitions'): nothing to pin.
                _ => match cx.io.cat.locator(cx.cluster, e.rt.rel.oid) {
                    Ok(loc) if e.rt.rel.relkind != b'p' => [e.old_tid, e.new_tid]
                        .into_iter()
                        .flatten()
                        .map(|t| (loc, t.0))
                        .collect(),
                    _ => Vec::new(),
                },
            };
            let pins: Vec<_> = pins.iter().map(|&(l, b)| cx.cluster.pin(l, b)).collect();
            let r = Self::fire_one(cx, &e, &trans, &mut q);
            for p in pins {
                cx.cluster.unpin(p);
            }
            r?;
        }
        Ok(())
    }

    /// One event of [`Self::fire`]; events it queues go on `q`.
    fn fire_one(
        cx: &ExecCx,
        e: &AfterEvent,
        trans: &Trans,
        q: &mut std::collections::VecDeque<AfterEvent>,
    ) -> Result<()> {
        let t = &e.rt.trigs[e.trig];
        if t.recheck
            && let (Some(n), Some(tid)) = (e.new.as_ref(), e.new_tid)
        {
            let t0 = std::time::Instant::now();
            let index = t.row.tgconstrindid;
            crate::indexcmds::unique_recheck(cx, e.rt.rel.oid, index, n, tid, true)?;
            cx.trigger_fired(e.rt.rel.oid, &t.row, t0.elapsed().as_secs_f64());
            return Ok(());
        }
        if let Some(f) = t.ri {
            let mut spill = AfterQueue(Default::default(), trans.clone());
            let t0 = std::time::Instant::now();
            crate::ri_triggers::fire(
                cx,
                f,
                t.row.tgconstraint,
                (e.old.as_ref(), e.new.as_ref()),
                e.new_tid,
                &mut spill,
            )?;
            cx.trigger_fired(e.rt.rel.oid, &t.row, t0.elapsed().as_secs_f64());
            let new = std::mem::take(&mut *spill.0.borrow_mut());
            q.retain(|x| !new.iter().any(|n| x.superseded_by(n)));
            q.extend(new);
            return Ok(());
        }
        // AfterTriggerExecute fetches the new row as stored: values TOAST
        // compressed show so in NEW's whole row. Only a row big enough to
        // have been toasted can differ from the one queued.
        let mut new = e.new.as_ref().map(std::borrow::Cow::Borrowed);
        if let (Some(n), Some(tid)) = (e.new.as_ref(), e.new_tid)
            && e.event & ROW != 0
            && e.rt.rel.relkind != b'p'
            && (n.iter().flatten())
                .map(|d| d.as_arc().map_or(8, |b| b.len()))
                .sum::<usize>()
                > storage::toast::TOAST_TUPLE_THRESHOLD - 64
        {
            let loc = cx.io.cat.locator(cx.cluster, e.rt.rel.oid)?;
            if let Some(tup) = storage::heapam::read_tuple(cx.cluster, loc, tid)? {
                let desc = cx.io.cat.tuple_desc(e.rt.rel.oid);
                let v = tup.deform(cx.cluster, cx.io.cat, &desc)?;
                if v.len() == n.len() {
                    new = Some(std::borrow::Cow::Owned(v));
                }
            }
        }
        let call = |cx: &ExecCx| {
            e.rt.call(
                cx,
                t,
                e.event,
                e.old.as_ref(),
                new.as_deref(),
                e.trans.as_deref(),
            )
        };
        match e.role {
            Some(r) => crate::exec::sqlfunc::as_role(cx, r, call)?,
            None => call(cx)?,
        };
        Ok(())
    }
}

/// `AfterTriggerFireDeferred` (COMMIT, `all`) or SET CONSTRAINTS ...
/// IMMEDIATE's firing: the deferred events now due, until none are left.
pub(crate) fn fire_deferred(cx: &ExecCx, all: bool) -> Result<()> {
    let Some(env) = cx.io.env else {
        return Ok(());
    };
    loop {
        let due: Vec<AfterEvent> = {
            let mut d = deferred_state(env.session, cx.xact);
            let events = std::mem::take(&mut d.events);
            let (due, keep): (Vec<_>, Vec<_>) = events
                .into_iter()
                .partition(|e| all || !d.deferred(e.key(), e.rt.trigs[e.trig].row.tginitdeferred));
            d.events = keep;
            due
        };
        if due.is_empty() {
            return Ok(());
        }
        // A failure leaves them queued: when an exception block or
        // ROLLBACK TO catches it they are due again (stock un-marks the
        // events fired in the failed subtransaction).
        let back: Vec<AfterEvent> = due.clone();
        if let Err(e) = AfterQueue(Rc::new(due.into()), Trans::default()).fire(cx) {
            let mut d = deferred_state(env.session, cx.xact);
            let rest = std::mem::replace(&mut d.events, back);
            d.events.extend(rest);
            return Err(e);
        }
    }
}

/// SET CONSTRAINTS (`AfterTriggerSetState`).
pub(crate) fn set_constraints(ctx: &QueryCtx, s: &ast::ConstraintsSetStmt) -> Result<()> {
    let cat = ctx.catalog;
    let mut cons: Vec<Oid> = Vec::new();
    for rv in &s.constraints {
        if let Some(c) = &rv.catalogname
            && cat.database(cat.db.oid).is_some_and(|d| d.datname != *c)
        {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cross-database references are not implemented: \"%s.%s.%s\"",
                c,
                rv.schemaname.as_deref().unwrap_or_default(),
                &rv.relname
            ));
        }
        let path = match &rv.schemaname {
            Some(n) => (cat.lookup_explicit_namespace(ctx.search_path, n, false)?)
                .into_iter()
                .collect(),
            None => ctx.search_path.path.clone(),
        };
        let mut found = false;
        for nsp in path {
            for c in (cat.rows.constraint.iter())
                .filter(|c| c.connamespace == nsp && c.conname == rv.relname)
            {
                if c.condeferrable {
                    // and its partitions' copies
                    cons.extend(cat.fk_and_copies(c.oid));
                } else if s.deferred {
                    return Err(error!(
                        sqlstate::WRONG_OBJECT_TYPE,
                        "constraint \"%s\" is not deferrable", &rv.relname
                    ));
                }
                found = true;
            }
            if found {
                break;
            }
        }
        if !found {
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "constraint \"%s\" does not exist", &rv.relname
            ));
        }
    }
    {
        let mut d = deferred_state(ctx.session, ctx.xact);
        let subid = ctx.xact.subid();
        if ctx.xact.nest_level() > 0 && d.saved.last().is_none_or(|e| e.0 != subid) {
            let saved = (subid, d.all, d.by_con.clone());
            d.saved.push(saved);
        }
        if s.constraints.is_empty() {
            d.by_con.clear();
            d.all = Some(s.deferred);
        } else {
            for c in cons {
                match d.by_con.iter_mut().find(|e| e.0 == c) {
                    Some(e) => e.1 = s.deferred,
                    None => d.by_con.push((c, s.deferred)),
                }
            }
        }
    }
    if !s.deferred {
        fire_deferred(&crate::copy::bare_cx(ctx), false)?;
    }
    Ok(())
}

/// `suppress_redundant_updates_trigger` (trigfuncs.c): skip an UPDATE
/// that changes nothing.
// ponytail: compares the column values, not the stored tuples (a row
// stored before an ADD COLUMN compares equal to its rewrite).
fn suppress_redundant_updates(
    event: i16,
    old: Option<&Row>,
    new: Option<&Row>,
) -> Result<Option<Row>> {
    let m = if event & UPDATE == 0 {
        Some("suppress_redundant_updates_trigger: must be called on update")
    } else if event & BEFORE == 0 {
        Some("suppress_redundant_updates_trigger: must be called before update")
    } else if event & ROW == 0 {
        Some("suppress_redundant_updates_trigger: must be called for each row")
    } else {
        None
    };
    if let Some(m) = m {
        return Err(err(sqlstate::E_R_I_E_TRIGGER_PROTOCOL_VIOLATED, m, vec![]));
    }
    Ok(new.filter(|n| Some(*n) != old).cloned())
}

/// The trigger event bit of a command.
pub(crate) fn event_of(op: crate::nodes::CmdType) -> i16 {
    match op {
        crate::nodes::CmdType::Insert => INSERT,
        crate::nodes::CmdType::Update => UPDATE,
        crate::nodes::CmdType::Delete => DELETE,
        crate::nodes::CmdType::Select | crate::nodes::CmdType::Merge => 0,
    }
}
