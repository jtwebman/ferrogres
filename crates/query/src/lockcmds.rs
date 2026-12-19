//! LOCK TABLE (src/backend/commands/lockcmds.c `LockTableCommand`,
//! `LockTableRecurse`, `LockViewRecurse`), and the relation locks other
//! statements take ([`lock_rel`], [`lock_query`]) through `storage::lmgr`.

use crate::QueryCtx;
use crate::aclchk::{aclcheck_error, relkind_objtype};
use crate::analyze::Cx;
use crate::nodes::{Expr, Query, RteKind, walk_expr};
use crate::utility::UtilityResult;
use catalog::{
    ACL_DELETE, ACL_INSERT, ACL_MAINTAIN, ACL_SELECT, ACL_TRUNCATE, ACL_UPDATE, MaskHow,
};
use errors::{Result, error, sqlstate};
use parser::ast::{ACCESS_SHARE_LOCK, ROW_EXCLUSIVE_LOCK, RangeVar, Stmt};
use storage::Oid;
use storage::lmgr::{self, Got};

pub fn handles(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Lock(_))
}

/// The `mode` column of `pg_locks`.
pub(crate) fn mode_name(mode: i32) -> &'static str {
    lmgr::mode_name(mode)
}

/// The lock tag's database of relation `relid`: 0 for a shared one.
pub(crate) fn lock_db(ctx: &QueryCtx, relid: Oid) -> Oid {
    match ctx.catalog.rel(relid) {
        Some(r) if r.relisshared => 0,
        _ => ctx.catalog.db.oid,
    }
}

/// `LockRelationOid`: hold `mode` on `relid` until the transaction ends.
pub(crate) fn lock_rel(ctx: &QueryCtx, relid: Oid, mode: i32) -> Result<()> {
    // relation.c relation_open, lockcmds.c: a temp relation was used
    if ctx
        .catalog
        .rel(relid)
        .is_some_and(|r| r.relpersistence == b't')
    {
        ctx.xact.note_temp_access();
    }
    ctx.xact.lock_relation(lock_db(ctx, relid), relid, mode)?;
    Ok(())
}

/// `ConditionalLockRelationOid`: [`lock_rel`] if `mode` is free now;
/// false (and no lock) otherwise.
pub(crate) fn try_lock_rel(ctx: &QueryCtx, relid: Oid, mode: i32) -> Result<bool> {
    let got = ctx
        .xact
        .try_lock_relation(lock_db(ctx, relid), relid, mode)?;
    if got != Got::No
        && ctx
            .catalog
            .rel(relid)
            .is_some_and(|r| r.relpersistence == b't')
    {
        ctx.xact.note_temp_access();
    }
    Ok(got != Got::No)
}

/// `WaitForLockers`: wait for the transactions holding a lock on `relid`
/// that conflicts with `mode` to end, without queueing for it. `peer`:
/// the session lock owner of the statement (0: none), not waited for.
pub(crate) fn wait_for_lockers(ctx: &QueryCtx, relid: Oid, mode: i32, peer: u64) -> Result<()> {
    ctx.xact
        .wait_for_lockers(lock_db(ctx, relid), relid, mode, peer)
}

/// [`lock_rel`] on `relid` and its indexes: the planner locks each index
/// in the table's mode (plancat.c get_relation_info), the executor the
/// result relation's (execIndexing.c ExecOpenIndices).
fn lock_rel_indexes(ctx: &QueryCtx, relid: Oid, mode: i32) -> Result<()> {
    lock_rel(ctx, relid, mode)?;
    if ctx.catalog.rel(relid).is_some_and(|r| r.relhasindex) {
        // (RelationGetIndexList skips indexes being dropped)
        for i in ctx.catalog.indexes_of(relid).filter(|i| i.indislive) {
            lock_rel(ctx, i.indexrelid, mode)?;
        }
    }
    Ok(())
}

/// [`lock_rel_indexes`] on `relid` and, if `inh`, its inheritance children
/// (the planner's `expand_inherited_rtentry` locks them with the parent's
/// mode).
///
/// A plain inheritance parent's children are the ones its list showed
/// before a child's lock wait (inherit.c `find_all_inheritors` locks the
/// children it read): the retry after the wait keeps those lists
/// ([`inh_members`]), minus children dropped meanwhile.
fn lock_rel_inh(ctx: &QueryCtx, relid: Oid, inh: bool, mode: i32) -> Result<()> {
    lock_rel_indexes(ctx, relid, mode)?;
    let cat = ctx.catalog;
    let Some(rel) = cat.rel(relid) else {
        return Ok(());
    };
    if rel.relkind == b'p' {
        // partitions come from the fresh partition descriptor
        if inh && rel.relhassubclass {
            for c in cat.find_all_inheritors(relid).into_iter().skip(1) {
                if !crate::tablecmds::others_temp(cat, ctx, c) {
                    lock_rel_indexes(ctx, c, mode)?;
                }
            }
        }
        return Ok(());
    }
    let pins = ctx.xact.inh_pins();
    if !inh || !(rel.relhassubclass || pins.contains_key(&relid)) {
        return Ok(());
    }
    // (parent, children) read so far, each after the parent's lock
    let mut read: Vec<(Oid, Vec<Oid>)> = Vec::new();
    let mut v = vec![relid];
    let mut i = 0;
    while i < v.len() {
        let p = v[i];
        if i > 0
            && !crate::tablecmds::others_temp(cat, ctx, p)
            && let Err(e) = lock_rel_indexes(ctx, p, mode)
        {
            ctx.xact.pin_inh_for_retry(read);
            return Err(e);
        }
        let kids = pins
            .get(&p)
            .cloned()
            .unwrap_or_else(|| cat.inheritance_children(p));
        for &c in &kids {
            if !v.contains(&c) && cat.rel(c).is_some() {
                v.push(c);
            }
        }
        read.push((p, kids));
        i += 1;
    }
    Ok(())
}

/// A plain inheritance parent and its descendants, breadth first
/// (`find_all_inheritors`), with the children lists `pins` kept from
/// before a lock wait ([`lock_rel_inh`]); children gone since are left
/// out.
pub(crate) fn inh_members(
    cat: &catalog::CatalogSnapshot,
    relid: Oid,
    pins: &std::collections::HashMap<Oid, Vec<Oid>>,
) -> Vec<Oid> {
    let mut v = vec![relid];
    let mut i = 0;
    while i < v.len() {
        let kids = match pins.get(&v[i]) {
            Some(k) => k.clone(),
            None => cat.inheritance_children(v[i]),
        };
        for c in kids {
            if !v.contains(&c) && cat.rel(c).is_some() {
                v.push(c);
            }
        }
        i += 1;
    }
    v
}

/// The locks parse analysis and the rewriter take on the relations a
/// query uses (parse_relation.c `parserOpenTable`, `addRangeTableEntry`,
/// rewriteHandler.c `AcquireRewriteLocks`): RowExclusiveLock on the
/// target, RowShareLock on FOR UPDATE/SHARE tables, else AccessShareLock.
/// A failed wait points at where `cx`'s analysis found the relation.
pub(crate) fn lock_query(ctx: &QueryCtx, q: &Query, cx: Option<&Cx>) -> Result<()> {
    for (i, rte) in q.rtable.iter().enumerate() {
        let rti = i + 1;
        match &rte.kind {
            &RteKind::Relation { relid, inh, .. } => {
                let mode = if rti == q.result_relation || rti == q.merge_target_relation {
                    lmgr::ROW_EXCLUSIVE
                } else if q.locked.contains(&rti) || q.row_marks.iter().any(|m| m.rti == rti) {
                    lmgr::ROW_SHARE
                } else {
                    lmgr::ACCESS_SHARE
                };
                // parse_node.c pcb_error_callback (not for a cancel); its
                // position also goes on the log_lock_waits lines
                let pos = cx.and_then(|cx| {
                    let opened = cx.opened.rels.borrow();
                    let at = opened.iter().find(|o| o.0 == relid).map_or(-1, |o| o.1);
                    // (what `cx.pos` gives an error without a position)
                    (at >= 0 && !cx.sql.is_empty())
                        .then(|| parser::char_position(cx.sql, at as usize))
                });
                ctx.xact.set_wait_position(pos);
                let locked = lock_rel_inh(ctx, relid, inh, mode);
                ctx.xact.set_wait_position(None);
                locked.map_err(|e| match cx {
                    Some(cx) if e.code != sqlstate::QUERY_CANCELED => {
                        let opened = cx.opened.rels.borrow();
                        let at = opened.iter().find(|o| o.0 == relid).map_or(-1, |o| o.1);
                        cx.pos(e, at)
                    }
                    _ => e,
                })?;
            }
            RteKind::Subquery(sq) => lock_query(ctx, sq, cx)?,
            _ => {}
        }
    }
    for c in &q.cte_list {
        lock_query(ctx, &c.query, cx)?;
    }
    // (`q` is `cx`'s analysis: it made no sublinks)
    if cx.is_some_and(|cx| !cx.opened.sublinks.get()) {
        return Ok(());
    }
    let mut err = None;
    q.for_each_expr(|e| {
        lock_sublinks(ctx, e, cx, &mut err);
    });
    err.map_or(Ok(()), Err)
}

fn lock_sublinks(ctx: &QueryCtx, e: &Expr, cx: Option<&Cx>, err: &mut Option<errors::PgError>) {
    walk_expr(e, 0, &mut |e, _| {
        if err.is_some() {
            return false;
        }
        let Expr::SubLink(s) = e else { return true };
        if let Err(x) = lock_query(ctx, &s.subselect, cx) {
            *err = Some(x);
        }
        if let Some(t) = &s.testexpr {
            lock_sublinks(ctx, t, cx, err);
        }
        false
    });
}

struct Lock<'a, 'b> {
    ctx: &'a QueryCtx<'b>,
    mode: i32,
    nowait: bool,
}

impl Lock<'_, '_> {
    /// `LockRelationOid`, or with NOWAIT `ConditionalLockRelationOid`
    /// failing with `name`'s error.
    fn lock(&self, relid: Oid, name: &str) -> Result<()> {
        let ctx = self.ctx;
        let db = lock_db(ctx, relid);
        if self.nowait {
            if ctx.xact.try_lock_relation(db, relid, self.mode)? == Got::No {
                return Err(error!(
                    sqlstate::LOCK_NOT_AVAILABLE,
                    "could not obtain lock on relation \"%s\"", name
                ));
            }
        } else {
            ctx.xact.lock_relation(db, relid, self.mode)?;
        }
        Ok(())
    }

    /// `LockTableAclCheck`.
    fn acl_ok(&self, relid: Oid, user: Oid) -> bool {
        let mut mask = ACL_MAINTAIN | ACL_UPDATE | ACL_DELETE | ACL_TRUNCATE;
        if self.mode <= ACCESS_SHARE_LOCK {
            mask |= ACL_SELECT;
        }
        if self.mode <= ROW_EXCLUSIVE_LOCK {
            mask |= ACL_INSERT;
        }
        self.ctx
            .catalog
            .pg_class_aclmask(relid, user, mask, MaskHow::Any)
            != 0
    }

    /// `LockTableRecurse`.
    fn recurse(&self, relid: Oid) -> Result<()> {
        for c in self.ctx.catalog.find_all_inheritors(relid) {
            if c != relid {
                let name = self
                    .ctx
                    .catalog
                    .rel(c)
                    .map_or(String::new(), |r| r.relname.clone());
                self.lock(c, &name)?;
            }
        }
        Ok(())
    }

    /// `LockViewRecurse`.
    fn view(&self, relid: Oid, ancestors: &mut Vec<Oid>) -> Result<()> {
        let cat = self.ctx.catalog;
        let q = crate::rewrite::view_query(cat, self.ctx.search_path, relid)?;
        let as_user = match crate::rewrite::view_check_as(cat, relid) {
            0 => self.ctx.role,
            u => u,
        };
        ancestors.push(relid);
        self.query(&q, as_user, ancestors)?;
        ancestors.pop();
        Ok(())
    }

    /// `LockViewRecurse_walker` on a query.
    fn query(&self, q: &Query, as_user: Oid, ancestors: &mut Vec<Oid>) -> Result<()> {
        let cat = self.ctx.catalog;
        for rte in &q.rtable {
            let RteKind::Relation {
                relid,
                relkind,
                inh,
            } = rte.kind
            else {
                continue;
            };
            if !matches!(relkind, b'r' | b'p' | b'v') || ancestors.contains(&relid) {
                continue;
            }
            if !self.acl_ok(relid, as_user) {
                let name = cat.rel(relid).map_or("", |r| r.relname.as_str());
                return Err(aclcheck_error(relkind_objtype(relkind), name));
            }
            let name = cat.rel(relid).map_or(String::new(), |r| r.relname.clone());
            self.lock(relid, &name)?;
            if relkind == b'v' {
                self.view(relid, ancestors)?;
            } else if inh {
                self.recurse(relid)?;
            }
        }
        for rte in &q.rtable {
            if let RteKind::Subquery(sq) = &rte.kind {
                self.query(sq, as_user, ancestors)?;
            }
        }
        for c in &q.cte_list {
            self.query(&c.query, as_user, ancestors)?;
        }
        let mut err = None;
        q.for_each_expr(|e| {
            self.expr(e, as_user, ancestors, &mut err);
        });
        err.map_or(Ok(()), Err)
    }

    fn expr(
        &self,
        e: &Expr,
        as_user: Oid,
        ancestors: &mut Vec<Oid>,
        err: &mut Option<errors::PgError>,
    ) {
        walk_expr(e, 0, &mut |e, _| {
            if err.is_some() {
                return false;
            }
            let Expr::SubLink(s) = e else { return true };
            if let Err(x) = self.query(&s.subselect, as_user, ancestors) {
                *err = Some(x);
            }
            if let Some(t) = &s.testexpr {
                self.expr(t, as_user, ancestors, err);
            }
            false
        });
    }
}

/// `LockTableCommand`.
pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let Stmt::Lock(l) = stmt else { unreachable!() };
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let lk = Lock {
        ctx,
        mode: l.mode,
        nowait: l.nowait,
    };
    for rv in &l.relations {
        let relid = relation_oid(&cx, rv)?;
        let c = ctx.catalog.rel(relid).unwrap();
        // RangeVarCallbackForLockTable
        if !matches!(c.relkind, b'r' | b'p' | b'v') {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "cannot lock relation \"%s\"",
                rv.relname.as_str()
            )
            .detail(crate::tablecmds::relkind_detail(c.relkind), errors::args![]));
        }
        if c.relpersistence == b't' {
            ctx.xact.note_temp_access();
        }
        if !lk.acl_ok(relid, ctx.role) {
            return Err(aclcheck_error(relkind_objtype(c.relkind), &rv.relname));
        }
        // namespace.c RangeVarGetRelidExtended's RVR_NOWAIT error
        match lk.lock(relid, &rv.relname) {
            Err(e) if e.code == sqlstate::LOCK_NOT_AVAILABLE && rv.schemaname.is_some() => {
                return Err(error!(
                    sqlstate::LOCK_NOT_AVAILABLE,
                    "could not obtain lock on relation \"%s.%s\"",
                    rv.schemaname.as_deref().unwrap(),
                    rv.relname.as_str()
                ));
            }
            r => r?,
        }
        if c.relkind == b'v' {
            lk.view(relid, &mut Vec::new())?;
        } else if rv.inh {
            lk.recurse(relid)?;
        }
    }
    Ok(UtilityResult {
        tag: "LOCK TABLE".into(),
        catalog: None,
        notices: Vec::new(),
        rows: None,
    })
}

fn relation_oid(cx: &Cx, rv: &RangeVar) -> Result<Oid> {
    crate::grantcmds::rv_relid(cx, rv)
}
