//! LOCK TABLE (src/backend/commands/lockcmds.c `LockTableCommand`,
//! `LockTableRecurse`, `LockViewRecurse`).
//!
//! There is no lock manager yet (P2-5): the locks a statement takes are
//! only remembered in the session until the transaction ends, so that
//! `pg_locks` shows them; nothing ever waits and NOWAIT never fails.
// ponytail: single-session semantics; blocking and NOWAIT errors arrive
// with the lock manager, which should replace `Session::locks`.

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

pub fn handles(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Lock(_))
}

/// The `mode` column of `pg_locks`.
pub(crate) fn mode_name(mode: i32) -> &'static str {
    match mode {
        1 => "AccessShareLock",
        2 => "RowShareLock",
        3 => "RowExclusiveLock",
        4 => "ShareUpdateExclusiveLock",
        5 => "ShareLock",
        6 => "ShareRowExclusiveLock",
        7 => "ExclusiveLock",
        _ => "AccessExclusiveLock",
    }
}

struct Lock<'a, 'b> {
    ctx: &'a QueryCtx<'b>,
    mode: i32,
}

impl Lock<'_, '_> {
    /// `LockRelationOid`.
    fn lock(&self, relid: Oid) {
        let s = self.ctx.session;
        let key = (s.xact_gen.get(), self.ctx.catalog.db.oid, relid, self.mode);
        let mut l = s.locks.borrow_mut();
        l.retain(|k| k.0 == key.0);
        if !l.contains(&key) {
            l.push(key);
        }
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
    fn recurse(&self, relid: Oid) {
        for c in self.ctx.catalog.find_all_inheritors(relid) {
            if c != relid {
                self.lock(c);
            }
        }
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
            self.lock(relid);
            if relkind == b'v' {
                self.view(relid, ancestors)?;
            } else if inh {
                self.recurse(relid);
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
        for e in q.exprs() {
            self.expr(e, as_user, ancestors, &mut err);
        }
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
    };
    let lk = Lock { ctx, mode: l.mode };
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
        if !lk.acl_ok(relid, ctx.role) {
            return Err(aclcheck_error(relkind_objtype(c.relkind), &rv.relname));
        }
        lk.lock(relid);
        if c.relkind == b'v' {
            lk.view(relid, &mut Vec::new())?;
        } else if rv.inh {
            lk.recurse(relid);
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
