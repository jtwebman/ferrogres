//! Row-level security (src/backend/rewrite/rowsecurity.c,
//! utils/misc/rls.c): the rewriter adds each table's policies to the
//! queries reading or writing it, USING expressions as security quals of
//! its range table entry (so they run before quals that could leak rows)
//! and WITH CHECK expressions as [`WithCheckOption`]s the executor checks
//! on new rows.

use crate::nodes::*;
use catalog::{CatalogSnapshot, PgPolicy, SearchPath};
use errors::{Result, error, sqlstate};
use storage::Oid;

/// What row-level security depends on besides the catalogs: the current
/// user (`GetUserId`) and the `row_security` setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RlsEnv {
    pub user: Oid,
    pub row_security: bool,
    /// `session_replication_role` is replica (which rules fire).
    pub replica: bool,
    /// `restrict_nonsystem_relation_kind` has `view`.
    pub restrict_view: bool,
}

impl RlsEnv {
    /// For `user` with the session's settings.
    pub(crate) fn of(guc: &dyn crate::GucCell, user: Oid) -> RlsEnv {
        // (its own type: `memo` keeps one value per type)
        #[derive(Clone)]
        struct Gucs(bool, bool, bool);
        let Gucs(row_security, replica, restrict_view) = guc.guc().memo(|g| {
            Gucs(
                g.bool("row_security"),
                g.get("session_replication_role").as_deref() == Some("replica"),
                g.str("restrict_nonsystem_relation_kind")
                    .split(',')
                    .any(|t| t.trim().eq_ignore_ascii_case("view")),
            )
        });
        RlsEnv {
            user,
            row_security,
            replica,
            restrict_view,
        }
    }

    /// For the executor's environment, if it has one.
    pub(crate) fn of_env(env: &Option<crate::exec::typeio::Env>) -> Option<RlsEnv> {
        env.as_ref().map(|e| RlsEnv::of(e.guc, e.role))
    }
}

/// The rewriter's row-level security state.
pub(crate) struct Rls {
    /// `None`: no policies apply (referential integrity queries).
    pub env: Option<RlsEnv>,
    /// The `checkAsUser` of the relations being expanded: a view's owner
    /// inside a view (0: the current user).
    pub check_as: Oid,
    /// Some relation had row-level security (`hasRowSecurity`).
    pub used: bool,
    /// What the relations the policies' sublinks read need.
    pub perms: Vec<crate::aclchk::RelPerm>,
}

impl Rls {
    pub fn new(env: Option<RlsEnv>) -> Rls {
        Rls {
            env,
            check_as: 0,
            used: false,
            perms: Vec::new(),
        }
    }
}

/// `check_enable_rls`'s result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RlsStatus {
    /// The table has no row-level security.
    None,
    /// It has, but it doesn't apply to this user (the decision depends on
    /// the environment).
    NoneEnv,
    Enabled,
}

/// `has_bypassrls_privilege`: superusers bypass too.
fn bypasses(cat: &CatalogSnapshot, user: Oid) -> bool {
    cat.authid(user)
        .is_some_and(|a| a.rolsuper || a.rolbypassrls)
}

/// `check_enable_rls`: whether `relid`'s policies apply to `check_as` (0:
/// the current user). Unless `no_error`, a query RLS would affect is an
/// error when `row_security` is off.
pub(crate) fn check_enable_rls(
    cat: &CatalogSnapshot,
    relid: Oid,
    check_as: Oid,
    env: RlsEnv,
    no_error: bool,
) -> Result<RlsStatus> {
    if relid < storage::xact::FIRST_NORMAL_OBJECT_ID {
        return Ok(RlsStatus::None);
    }
    let Some(rel) = cat.rel(relid) else {
        return Ok(RlsStatus::None);
    };
    if !rel.relrowsecurity {
        return Ok(RlsStatus::None);
    }
    let user = if check_as != 0 { check_as } else { env.user };
    if bypasses(cat, user) {
        return Ok(RlsStatus::NoneEnv);
    }
    let owner = cat.has_privs_of_role(user, rel.relowner);
    if owner && !rel.relforcerowsecurity {
        return Ok(RlsStatus::NoneEnv);
    }
    if !env.row_security && !no_error {
        let e = error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "query would be affected by row-level security policy for table \"%s\"",
            rel.relname.as_str()
        );
        return Err(match owner {
            true => e.hint(
                "To disable the policy for the table's owner, use ALTER TABLE NO FORCE ROW LEVEL SECURITY.",
                vec![],
            ),
            false => e,
        });
    }
    Ok(RlsStatus::Enabled)
}

/// Does `q` read its result relation's columns (`ACL_SELECT` in its
/// `requiredPerms`)? Plain copies of old values in UPDATE's target list
/// don't count.
pub(crate) fn reads_result(q: &Query) -> bool {
    let rr = q.result_relation;
    let trivial = |t: &TargetEntry| {
        matches!(q.command_type, CmdType::Update | CmdType::Delete)
            && matches!(&t.expr, Expr::Var(v)
                if v.varno == rr && v.varlevelsup == 0 && (v.varattno == t.resno || t.resjunk))
    };
    let skip: Vec<*const Expr> = (q.target_list.iter())
        .filter(|t| trivial(t))
        .map(|t| &t.expr as *const Expr)
        .collect();
    // ON CONFLICT ON CONSTRAINT reads the constraint's columns
    let mut found = q.on_conflict.as_ref().is_some_and(|oc| oc.constraint != 0);
    for e in q.exprs() {
        if found {
            break;
        }
        if skip.contains(&(e as *const Expr)) {
            continue;
        }
        walk_expr(e, 0, &mut |e, d| {
            if let Expr::Var(v) = e
                && v.varlevelsup == d
                && v.varno == rr
            {
                found = true;
            }
            !found
        });
    }
    found
}

/// The relations of `q`'s FROM that `locking` (FOR UPDATE/SHARE) locks.
pub(crate) fn locked_rels(q: &Query, locking: &[parser::ast::LockingClause]) -> Vec<usize> {
    if locking.is_empty() {
        return Vec::new();
    }
    let from = in_from(q);
    let mut out = Vec::new();
    for l in locking {
        for (i, rte) in q.rtable.iter().enumerate() {
            if !from.contains(&(i + 1)) {
                continue;
            }
            let named = l.locked_rels.is_empty()
                || (l.locked_rels.iter()).any(|rv| rv.relname == rte.eref.aliasname);
            if named && matches!(rte.kind, RteKind::Relation { .. }) && !out.contains(&(i + 1)) {
                out.push(i + 1);
            }
        }
    }
    out
}

/// The entries of `q`'s FROM clause (`inFromCl`: not a rule's OLD and NEW).
fn in_from(q: &Query) -> Vec<usize> {
    fn walk(n: &JoinNode, out: &mut Vec<usize>) {
        match n {
            JoinNode::Rel(r) => out.push(*r),
            JoinNode::Join(j) => {
                out.push(j.rtindex);
                walk(&j.larg, out);
                walk(&j.rarg, out);
            }
        }
    }
    let mut out = Vec::new();
    q.jointree.fromlist.iter().for_each(|n| walk(n, &mut out));
    out
}

/// `transformLockingClause` / `applyLockingClause`: the row marks of the
/// plain relations `locking` names (all with no OF list); a relation named
/// twice gets the strongest strength and wait policy.
pub(crate) fn row_marks(
    q: &Query,
    locking: &[parser::ast::LockingClause],
) -> Vec<crate::nodes::RowMark> {
    use parser::ast::LockWaitPolicy as W;
    let rank = |w: W| match w {
        W::Block => 0,
        W::Skip => 1,
        W::Error => 2,
    };
    if locking.is_empty() {
        return Vec::new();
    }
    let from = in_from(q);
    let mut out: Vec<crate::nodes::RowMark> = Vec::new();
    for l in locking {
        // transformLockingClause: the relations of the OF list in its
        // order, else all of FROM's
        let order: Vec<(usize, &crate::nodes::RangeTblEntry)> = if l.locked_rels.is_empty() {
            q.rtable.iter().enumerate().collect()
        } else {
            (l.locked_rels.iter())
                .flat_map(|rv| {
                    // (an unaliased subquery or VALUES is never visible by
                    // name: transformLockingClause)
                    (q.rtable.iter().enumerate()).filter(move |(_, r)| {
                        rv.relname == r.eref.aliasname
                            && (r.alias.is_some()
                                || !matches!(r.kind, RteKind::Subquery(_) | RteKind::Values { .. }))
                    })
                })
                .collect()
        };
        for (i, rte) in order {
            // (a subquery's mark is for ruleutils and the rewriter: the
            // planner ignores it, its relations got pushed-down ones)
            if !from.contains(&(i + 1))
                || !matches!(rte.kind, RteKind::Relation { .. } | RteKind::Subquery(_))
            {
                continue;
            }
            match out.iter_mut().find(|m| m.rti == i + 1) {
                Some(m) => {
                    m.strength = m.strength.max(l.strength);
                    if rank(l.wait_policy) > rank(m.wait) {
                        m.wait = l.wait_policy;
                    }
                }
                None => out.push(crate::nodes::RowMark {
                    rti: i + 1,
                    strength: l.strength,
                    wait: l.wait_policy,
                    pushed: false,
                }),
            }
        }
    }
    out
}

/// Policies of `rel` for command `cmd` that apply to `user`
/// (`get_policies_for_relation`): (permissive, restrictive), each in name
/// order.
fn policies_for(
    cat: &CatalogSnapshot,
    relid: Oid,
    cmd: CmdType,
    user: Oid,
) -> (Vec<&PgPolicy>, Vec<&PgPolicy>) {
    let want = match cmd {
        CmdType::Select => b'r',
        CmdType::Insert => b'a',
        CmdType::Update => b'w',
        CmdType::Delete => b'd',
        CmdType::Merge => 0,
    };
    let (mut perm, mut restr) = (Vec::new(), Vec::new());
    // RelationBuildRowSecurity prepends each policy it reads in name order
    for p in cat.policies(relid).into_iter().rev() {
        if p.polcmd != b'*' && p.polcmd != want {
            continue;
        }
        // check_role_for_policy
        if !(p.polroles.first() == Some(&0)
            || p.polroles.iter().any(|&r| cat.has_privs_of_role(user, r)))
        {
            continue;
        }
        if p.polpermissive {
            perm.push(p);
        } else {
            restr.push(p);
        }
    }
    restr.reverse();
    (perm, restr)
}

/// A policy expression over range table entry `rti`.
fn policy_expr(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    relid: Oid,
    s: &str,
    rti: usize,
) -> Result<Expr> {
    let mut e = crate::nodes::read::string_to_node(s)?;
    crate::rewrite::complete_rel_expr(cat, sp, relid, &mut e)?;
    if rti != 1 {
        crate::nodes::read::map_vars(&mut e, 0, &mut |v, d| {
            (v.varno == 1 && v.varlevelsup == d).then(|| {
                Expr::Var(Var {
                    varno: rti,
                    ..v.clone()
                })
            })
        });
    }
    Ok(e)
}

fn has_sublink(e: &Expr) -> bool {
    let mut found = false;
    walk_expr(e, 0, &mut |e, _| {
        found |= matches!(e, Expr::SubLink(_));
        !found
    });
    found
}

/// What [`get_row_security_policies`] makes.
#[derive(Default)]
struct Added {
    quals: Vec<Expr>,
    wcos: Vec<WithCheckOption>,
    sublinks: bool,
    /// The `checkAsUser` they run as.
    check_as: Oid,
}

struct Ctx<'a> {
    cat: &'a CatalogSnapshot,
    sp: &'a SearchPath,
    relid: Oid,
    relname: &'a str,
    rti: usize,
    out: Added,
}

impl Ctx<'_> {
    fn expr(&mut self, s: &str) -> Result<Expr> {
        let e = policy_expr(self.cat, self.sp, self.relid, s, self.rti)?;
        self.out.sublinks |= has_sublink(&e);
        Ok(e)
    }

    /// `add_security_quals`.
    fn security_quals(&mut self, (perm, restr): &(Vec<&PgPolicy>, Vec<&PgPolicy>)) -> Result<()> {
        let mut permissive = Vec::new();
        for p in perm {
            if let Some(q) = &p.polqual {
                permissive.push(self.expr(q)?);
            }
        }
        if permissive.is_empty() {
            self.out
                .quals
                .push(crate::plan::clauses::bool_const(Some(false)));
            return Ok(());
        }
        for p in restr {
            if let Some(q) = &p.polqual {
                let e = self.expr(q)?;
                if !self.out.quals.contains(&e) {
                    self.out.quals.push(e);
                }
            }
        }
        let e = or(permissive);
        if !self.out.quals.contains(&e) {
            self.out.quals.push(e);
        }
        Ok(())
    }

    /// `add_with_check_options`: `force_using` checks the USING
    /// expressions even where there is a WITH CHECK one.
    fn with_check(
        &mut self,
        kind: WcoKind,
        (perm, restr): &(Vec<&PgPolicy>, Vec<&PgPolicy>),
        force_using: bool,
    ) -> Result<()> {
        let pick = |p: &PgPolicy| match (&p.polwithcheck, force_using) {
            (Some(w), false) => Some(w.clone()),
            _ => p.polqual.clone(),
        };
        let mut permissive = Vec::new();
        for p in perm {
            if let Some(q) = pick(p) {
                permissive.push(self.expr(&q)?);
            }
        }
        let wco = |polname: Option<String>, qual: Expr| WithCheckOption {
            kind,
            relname: self.relname.to_string(),
            polname,
            qual: Some(qual),
            cascaded: false,
        };
        if permissive.is_empty() {
            let w = wco(None, crate::plan::clauses::bool_const(Some(false)));
            self.out.wcos.push(w);
            return Ok(());
        }
        let w = wco(None, or(permissive));
        if !self.out.wcos.contains(&w) {
            self.out.wcos.push(w);
        }
        for p in restr {
            if let Some(q) = pick(p) {
                let e = self.expr(&q)?;
                let w = wco(Some(p.polname.clone()), e);
                if !self.out.wcos.contains(&w) {
                    self.out.wcos.push(w);
                }
            }
        }
        Ok(())
    }
}

fn or(mut args: Vec<Expr>) -> Expr {
    if args.len() == 1 {
        return args.pop().unwrap();
    }
    Expr::Bool(BoolExpr {
        boolop: parser::ast::BoolExprType::Or,
        args,
        location: Loc(-1),
    })
}

/// `get_row_security_policies` for range table entry `rti` of `q`.
fn get_row_security_policies(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    q: &Query,
    rti: usize,
    relid: Oid,
    rls: &mut Rls,
) -> Result<Added> {
    let Some(env) = rls.env else {
        return Ok(Added::default());
    };
    let check_as = if rti == q.result_relation && q.result_check_as != 0 {
        q.result_check_as
    } else {
        rls.check_as
    };
    let user = if check_as != 0 { check_as } else { env.user };
    match check_enable_rls(cat, relid, check_as, env, false)? {
        RlsStatus::None => return Ok(Added::default()),
        RlsStatus::NoneEnv => {
            rls.used = true;
            return Ok(Added::default());
        }
        RlsStatus::Enabled => rls.used = true,
    }
    let relname = &cat.rel(relid).unwrap().relname;
    let cmd = if rti == q.result_relation {
        q.command_type
    } else {
        CmdType::Select
    };
    let select = rti != q.result_relation || q.result_select.unwrap_or(false);
    let pols = |c| policies_for(cat, relid, c, user);
    let mut cx = Ctx {
        cat,
        sp,
        relid,
        relname,
        rti,
        out: Added {
            check_as,
            ..Added::default()
        },
    };
    // SELECT ... FOR UPDATE/SHARE: the UPDATE USING quals first
    // (ponytail: only the statement's own FROM relations are marked)
    if cmd == CmdType::Select && q.locked.contains(&rti) {
        cx.security_quals(&pols(CmdType::Update))?;
    }
    let main = pols(cmd);
    if matches!(cmd, CmdType::Select | CmdType::Update | CmdType::Delete) {
        cx.security_quals(&main)?;
    }
    let sel = pols(CmdType::Select);
    if matches!(cmd, CmdType::Update | CmdType::Delete | CmdType::Merge) && select {
        cx.security_quals(&sel)?;
    }
    if matches!(cmd, CmdType::Insert | CmdType::Update) {
        let kind = match cmd {
            CmdType::Insert => WcoKind::RlsInsertCheck,
            _ => WcoKind::RlsUpdateCheck,
        };
        cx.with_check(kind, &main, false)?;
        if select {
            cx.with_check(kind, &sel, true)?;
        }
        if cmd == CmdType::Insert
            && let Some(oc) = &q.on_conflict
            && matches!(oc.action, OnConflictKind::Update | OnConflictKind::Select)
        {
            let upd = pols(CmdType::Update);
            let needs_update = oc.action == OnConflictKind::Update || oc.lock_strength > 0;
            if needs_update {
                cx.with_check(WcoKind::RlsConflictCheck, &upd, true)?;
            }
            if select {
                cx.with_check(WcoKind::RlsConflictCheck, &sel, true)?;
            }
            if oc.action == OnConflictKind::Update {
                cx.with_check(WcoKind::RlsUpdateCheck, &upd, false)?;
                if select {
                    cx.with_check(WcoKind::RlsUpdateCheck, &sel, true)?;
                }
            }
        }
    }
    if cmd == CmdType::Merge {
        let upd = pols(CmdType::Update);
        cx.with_check(WcoKind::RlsMergeUpdateCheck, &upd, true)?;
        cx.with_check(WcoKind::RlsUpdateCheck, &upd, false)?;
        if select {
            cx.with_check(WcoKind::RlsUpdateCheck, &sel, true)?;
        }
        cx.with_check(WcoKind::RlsMergeDeleteCheck, &pols(CmdType::Delete), true)?;
        cx.with_check(WcoKind::RlsInsertCheck, &pols(CmdType::Insert), false)?;
        if select && !q.returning_list.is_empty() {
            cx.with_check(WcoKind::RlsInsertCheck, &sel, true)?;
        }
    }
    Ok(cx.out)
}

/// `fireRIRrules` of a policy's sublink query (with the views and tables
/// being expanded).
pub(crate) type FireRir<'a> = dyn FnMut(&mut Query, &mut Vec<Oid>, &mut Rls) -> Result<()> + 'a;

/// The row-level security part of `fireRIRrules`: each table's policies
/// as security quals (before those of security_barrier views) and WITH
/// CHECK options (before the views' check options). Their sublinks are
/// expanded with `fire` (`fireRIRonSubLink`), `active` holding the views
/// and tables being expanded.
pub(crate) fn apply(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    q: &mut Query,
    active: &mut Vec<Oid>,
    rls: &mut Rls,
    fire: &mut FireRir,
) -> Result<()> {
    for rti in 1..=q.rtable.len() {
        let RteKind::Relation {
            relid,
            relkind: b'r' | b'p',
            ..
        } = q.rtable[rti - 1].kind
        else {
            continue;
        };
        let mut added = get_row_security_policies(cat, sp, q, rti, relid, rls)?;
        if added.quals.is_empty() && added.wcos.is_empty() {
            continue;
        }
        if added.sublinks {
            if active.contains(&relid) {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "infinite recursion detected in policy for relation \"%s\"",
                    cat.rel(relid).map_or("", |r| &r.relname)
                ));
            }
            active.push(relid);
            let mut res = Ok(());
            let exprs =
                (added.quals.iter_mut()).chain(added.wcos.iter_mut().flat_map(|w| &mut w.qual));
            for e in exprs {
                crate::rewrite::sublinks_mut(e, &mut |s| {
                    if res.is_ok() {
                        // ExecCheckPermissions of what the sublink reads,
                        // as the policy's user (setRuleCheckAsUser)
                        let p = crate::aclchk::collect(cat, s, None);
                        rls.perms
                            .extend(p.rels.into_iter().map(|r| crate::aclchk::RelPerm {
                                check_as: added.check_as,
                                ..r
                            }));
                        res = fire(s, active, rls);
                    }
                });
            }
            active.pop();
            res?;
        }
        let rte = &mut q.rtable[rti - 1];
        added.quals.append(&mut rte.security_quals);
        rte.security_quals = added.quals;
        added.wcos.append(&mut q.with_check_options);
        q.with_check_options = added.wcos;
    }
    Ok(())
}

/// Row-level security applies to `relid` for the current user, so error
/// details must not show its data (`check_enable_rls(..., true) ==
/// RLS_ENABLED` in `ExecBuildSlotValueDescription` and friends).
pub(crate) fn hides(io: &crate::exec::typeio::IoCx, relid: Oid) -> bool {
    RlsEnv::of_env(&io.env).is_some_and(|env| row_security_active(io.cat, relid, env))
}

/// `row_security_active(regclass)`.
pub(crate) fn row_security_active(cat: &CatalogSnapshot, relid: Oid, env: RlsEnv) -> bool {
    matches!(
        check_enable_rls(cat, relid, 0, env, true),
        Ok(RlsStatus::Enabled)
    )
}
