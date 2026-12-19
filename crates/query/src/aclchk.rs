//! Permission checks of queries and the error texts of denied access
//! (aclchk.c `aclcheck_error`, executor/execMain.c `ExecCheckPermissions`
//! with the range table permission info rebuilt from the analyzed query).
//!
//! Stock records, per range table entry, the privileges required and the
//! columns selected, inserted and updated while analyzing. Our analyzer
//! doesn't (and already merges defaults into INSERT and old values into
//! UPDATE target lists), so [`mark`] derives them right after analysis
//! and puts them on the entries (`RangeTblEntry::perm`): columns read from
//! the `Var`s of the query, columns written from the INSERT's column list
//! and the UPDATE target entries that aren't plain copies. The rewriter
//! marks view queries and rule actions as their owner ([`mark_stored`])
//! and moves a target view's needs to its base relation; [`gather`] then
//! collects them all from the rewritten queries.
//! ponytail: `UPDATE t SET a = a` counts as not updating `a`.

use crate::QueryCtx;
use crate::nodes::{CmdType, Expr, OnConflictKind, Query, RteKind, walk_expr, walk_query};
use catalog::{
    ACL_DELETE, ACL_EXECUTE, ACL_INSERT, ACL_SELECT, ACL_UPDATE, CatalogSnapshot, MaskHow,
    PG_PROC_RELID,
};
use errors::{PgError, Result, error, sqlstate};
use parser::ast::{ObjectType, Stmt};
use storage::Oid;

/// `object_aclcheck(TypeRelationId, typ, role, ACL_USAGE)` failing with
/// `aclcheck_error_type` (an array names its element type), the name as
/// search path `sp` shows it.
// matches src/backend/catalog/aclchk.c aclcheck_error_type
pub(crate) fn check_type_usage_in(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    sp: &catalog::SearchPath,
    typ: Oid,
) -> Result<()> {
    if ctx.superuser
        || cat.object_aclcheck(catalog::PG_TYPE_RELID, typ, ctx.role, catalog::ACL_USAGE)
    {
        return Ok(());
    }
    let t = match cat.element_type(typ) {
        0 => typ,
        e => e,
    };
    let name = crate::analyze::format_type_be(cat, sp, t);
    Err(aclcheck_error(ObjectType::Type, &name))
}

/// [`check_type_usage_in`] with the current search path.
pub(crate) fn check_type_usage(ctx: &QueryCtx, cat: &CatalogSnapshot, typ: Oid) -> Result<()> {
    check_type_usage_in(ctx, cat, ctx.search_path, typ)
}

/// `check_usage_on_types` (dependency.c `CheckUsageOnTypesInExpr`): USAGE
/// on each type among an expression's references `refs` (`(classid,
/// objid, objsubid)`), pinned ones aside.
pub(crate) fn check_usage_on_types(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    refs: &[(Oid, Oid, i32)],
) -> Result<()> {
    check_usage_on_types_in(ctx, cat, ctx.search_path, refs)
}

pub(crate) fn check_usage_on_types_in(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    sp: &catalog::SearchPath,
    refs: &[(Oid, Oid, i32)],
) -> Result<()> {
    const FIRST_UNPINNED_OBJECT_ID: Oid = 12000;
    for &(class, obj, _) in refs {
        if class == catalog::PG_TYPE_RELID && obj >= FIRST_UNPINNED_OBJECT_ID {
            check_type_usage_in(ctx, cat, sp, obj)?;
        }
    }
    Ok(())
}

/// `aclcheck_error(ACLCHECK_NO_PRIV, objtype, name)`.
pub fn aclcheck_error(objtype: ObjectType, name: &str) -> PgError {
    use ObjectType as O;
    macro_rules! m {
        ($msg:literal) => {
            error!(sqlstate::INSUFFICIENT_PRIVILEGE, $msg, name)
        };
    }
    match objtype {
        O::Aggregate => m!("permission denied for aggregate %s"),
        O::Collation => m!("permission denied for collation %s"),
        O::Column => m!("permission denied for column %s"),
        O::Conversion => m!("permission denied for conversion %s"),
        O::Database => m!("permission denied for database %s"),
        O::Domain => m!("permission denied for domain %s"),
        O::EventTrigger => m!("permission denied for event trigger %s"),
        O::Extension => m!("permission denied for extension %s"),
        O::Fdw => m!("permission denied for foreign-data wrapper %s"),
        O::ForeignServer => m!("permission denied for foreign server %s"),
        O::ForeignTable => m!("permission denied for foreign table %s"),
        O::Function => m!("permission denied for function %s"),
        O::Index => m!("permission denied for index %s"),
        O::Language => m!("permission denied for language %s"),
        O::Largeobject => m!("permission denied for large object %s"),
        O::Matview => m!("permission denied for materialized view %s"),
        O::Opclass => m!("permission denied for operator class %s"),
        O::Operator => m!("permission denied for operator %s"),
        O::Opfamily => m!("permission denied for operator family %s"),
        O::ParameterAcl => m!("permission denied for parameter %s"),
        O::Policy => m!("permission denied for policy %s"),
        O::Procedure => m!("permission denied for procedure %s"),
        O::Publication => m!("permission denied for publication %s"),
        O::Routine => m!("permission denied for routine %s"),
        O::Schema => m!("permission denied for schema %s"),
        O::Sequence => m!("permission denied for sequence %s"),
        O::StatisticExt => m!("permission denied for statistics object %s"),
        O::Subscription => m!("permission denied for subscription %s"),
        O::Tablespace => m!("permission denied for tablespace %s"),
        O::TsConfiguration => m!("permission denied for text search configuration %s"),
        O::TsDictionary => m!("permission denied for text search dictionary %s"),
        O::Type => m!("permission denied for type %s"),
        O::View => m!("permission denied for view %s"),
        _ => m!("permission denied for table %s"),
    }
}

/// `aclcheck_error(ACLCHECK_NOT_OWNER, objtype, name)`.
pub fn not_owner_error(objtype: ObjectType, name: &str) -> PgError {
    use ObjectType as O;
    macro_rules! m {
        ($msg:literal) => {
            error!(sqlstate::INSUFFICIENT_PRIVILEGE, $msg, name)
        };
    }
    match objtype {
        O::Aggregate => m!("must be owner of aggregate %s"),
        O::Collation => m!("must be owner of collation %s"),
        O::Conversion => m!("must be owner of conversion %s"),
        O::Database => m!("must be owner of database %s"),
        O::Domain => m!("must be owner of domain %s"),
        O::EventTrigger => m!("must be owner of event trigger %s"),
        O::Extension => m!("must be owner of extension %s"),
        O::Fdw => m!("must be owner of foreign-data wrapper %s"),
        O::ForeignServer => m!("must be owner of foreign server %s"),
        O::ForeignTable => m!("must be owner of foreign table %s"),
        O::Function => m!("must be owner of function %s"),
        O::Index => m!("must be owner of index %s"),
        O::Language => m!("must be owner of language %s"),
        O::Largeobject => m!("must be owner of large object %s"),
        O::Matview => m!("must be owner of materialized view %s"),
        O::Opclass => m!("must be owner of operator class %s"),
        O::Operator => m!("must be owner of operator %s"),
        O::Opfamily => m!("must be owner of operator family %s"),
        O::Procedure => m!("must be owner of procedure %s"),
        O::Publication => m!("must be owner of publication %s"),
        O::Routine => m!("must be owner of routine %s"),
        O::Sequence => m!("must be owner of sequence %s"),
        O::Subscription => m!("must be owner of subscription %s"),
        O::Type => m!("must be owner of type %s"),
        O::View => m!("must be owner of view %s"),
        O::Schema => m!("must be owner of schema %s"),
        O::StatisticExt => m!("must be owner of statistics object %s"),
        O::Tablespace => m!("must be owner of tablespace %s"),
        O::TsConfiguration => m!("must be owner of text search configuration %s"),
        O::TsDictionary => m!("must be owner of text search dictionary %s"),
        O::Column | O::Policy | O::Rule | O::Tabconstraint | O::Trigger => {
            m!("must be owner of relation %s")
        }
        _ => m!("must be owner of table %s"),
    }
}

/// `get_relkind_objtype`.
pub fn relkind_objtype(relkind: u8) -> ObjectType {
    match relkind {
        b'r' | b'p' => ObjectType::Table,
        b'i' | b'I' => ObjectType::Index,
        b'S' => ObjectType::Sequence,
        b'v' => ObjectType::View,
        b'm' => ObjectType::Matview,
        b'c' => ObjectType::Type,
        b'f' => ObjectType::ForeignTable,
        _ => ObjectType::Table,
    }
}

/// Whether the current user may act as the owner (`object_ownercheck`,
/// with superusers always allowed).
/// `pg_class_aclcheck(relid, GetUserId(), ACL_MAINTAIN) == ACLCHECK_OK`
/// (`RangeVarCallbackMaintainsTable`).
pub fn maintains(ctx: &QueryCtx, cat: &CatalogSnapshot, relid: Oid) -> bool {
    ctx.superuser || cat.pg_class_aclmask(relid, ctx.role, catalog::ACL_MAINTAIN, MaskHow::Any) != 0
}

pub fn owns(ctx: &QueryCtx, owner: Oid) -> bool {
    ctx.superuser || ctx.catalog.has_privs_of_role(ctx.role, owner)
}

/// A set of column numbers, 0 the whole row (`Bitmapset` of attnums):
/// one word for most tables, no tree to build and free per statement.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cols(Vec<u64>);

impl Cols {
    pub fn insert(&mut self, c: i16) -> bool {
        debug_assert!(c >= 0, "negative column {c} in a column set");
        let (w, b) = (c as usize / 64, 1u64 << (c as usize % 64));
        if w >= self.0.len() {
            self.0.resize(w + 1, 0);
        }
        let new = self.0[w] & b == 0;
        self.0[w] |= b;
        new
    }

    pub fn contains(&self, c: &i16) -> bool {
        let c = *c as usize;
        self.0.get(c / 64).is_some_and(|w| w & (1 << (c % 64)) != 0)
    }

    /// (only [`Cols::insert`] adds words, each with a bit set)
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The columns in ascending order.
    pub fn iter(&self) -> impl Iterator<Item = i16> + '_ {
        (self.0.iter().enumerate()).flat_map(|(w, &bits)| {
            (0..64)
                .filter(move |b| bits & (1 << b) != 0)
                .map(move |b| (w * 64 + b) as i16)
        })
    }
}

impl Extend<i16> for Cols {
    fn extend<I: IntoIterator<Item = i16>>(&mut self, it: I) {
        for c in it {
            self.insert(c);
        }
    }
}

impl FromIterator<i16> for Cols {
    fn from_iter<I: IntoIterator<Item = i16>>(it: I) -> Self {
        let mut s = Cols::default();
        s.extend(it);
        s
    }
}

/// What a query needs on one relation (`RTEPermissionInfo`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RelPerm {
    pub relid: Oid,
    /// `checkAsUser` (0: the current user).
    pub check_as: Oid,
    pub required: u64,
    /// Columns read; 0 is the whole row.
    pub selected: Cols,
    pub inserted: Cols,
    pub updated: Cols,
    /// ON CONFLICT's EXCLUDED (a composite-type entry in stock): the
    /// planner's view check passes it by.
    pub excluded: bool,
}

/// Everything [`check`] needs about a statement.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Perms {
    pub rels: Vec<RelPerm>,
    /// Functions called (`ExecInitFunc`, `ExecInitAgg`): EXECUTE needed.
    pub funcs: Vec<(Oid, bool)>,
    /// Relations named by regclass constants (`nextval('seq')`): not
    /// checked, but the plan depends on them.
    pub const_rels: Vec<Oid>,
    /// Domains coerced to (`ExecInitCoerceToDomain`): EXECUTE needed on
    /// the functions their CHECK constraints call.
    pub domains: Vec<Oid>,
}

impl Perms {
    /// The relations a plan depends on (`relationOids`): those checked
    /// and those named by regclass constants.
    pub fn relids(&self) -> Vec<Oid> {
        let checked = self.rels.iter().map(|r| r.relid);
        checked.chain(self.const_rels.iter().copied()).collect()
    }
}

/// The permissions `q` (from statement `stmt`, not rewritten) needs.
pub fn collect(cat: &CatalogSnapshot, q: &Query, stmt: Option<&Stmt>) -> Perms {
    let mut q = q.clone();
    mark(cat, &mut q, stmt);
    perms_of(&q)
}

/// [`mark`] for a stored rule action or view query, whose relations are
/// checked as `check_as` (`setRuleCheckAsUser`; 0: the current user). An
/// INSERT action's target list holds just the columns it names.
pub fn mark_stored(cat: &CatalogSnapshot, q: &mut Query, check_as: Oid) {
    let inserted: Option<Cols> = (q.command_type == CmdType::Insert).then(|| {
        (q.target_list.iter())
            .filter(|t| !t.resjunk)
            .map(|t| t.resno)
            .collect()
    });
    mark_query(cat, q, inserted.as_ref(), check_as, None);
}

/// The permissions rewritten query `q` needs (marked by [`mark`] before
/// rewriting).
pub fn perms_of(q: &Query) -> Perms {
    let mut p = Perms::default();
    gather(q, &mut p);
    p.rels.extend(q.rls_perms.iter().cloned());
    collect_funcs(q, &mut p);
    p
}

/// [`mark_stored`] for the sublinks of a stored expression (a rule's
/// qualification).
pub fn mark_sublinks(cat: &CatalogSnapshot, e: &mut Expr, check_as: Oid) {
    crate::rewrite::sublinks_mut(e, &mut |s| mark_query(cat, s, None, check_as, None));
}

/// Every relation permission recorded in `q` and the queries nested in it
/// (the planner's flattened `permInfos`).
pub fn gather(q: &Query, out: &mut Perms) {
    for rte in &q.rtable {
        if let Some(p) = &rte.perm {
            out.rels.push((**p).clone());
        }
        if let RteKind::Subquery(sq) = &rte.kind {
            gather(sq, out);
        }
    }
    for c in &q.cte_list {
        gather(&c.query, out);
    }
    for e in q.exprs() {
        walk_expr(e, 0, &mut |e, d| {
            if let Expr::SubLink(s) = e {
                gather(&s.subselect, out);
                return false;
            }
            d == 0
        });
    }
}

/// Record on each relation entry of analyzed statement `q` (and of the
/// queries nested in it) what it needs (`addRTEPermissionInfo`,
/// `markVarForSelectPriv`, the analyzer's target perms), checked as the
/// current user.
pub fn mark(cat: &CatalogSnapshot, q: &mut Query, stmt: Option<&Stmt>) {
    mark_ex(cat, q, stmt, None);
}

/// [`mark`], and [`collect_funcs`] into `funcs` in the same walk.
pub fn mark_with_funcs(
    cat: &CatalogSnapshot,
    q: &mut Query,
    stmt: Option<&Stmt>,
    funcs: &mut Perms,
) {
    mark_ex(cat, q, stmt, Some(funcs));
}

fn mark_ex(cat: &CatalogSnapshot, q: &mut Query, stmt: Option<&Stmt>, funcs: Option<&mut Perms>) {
    if let Some(Stmt::Select(s)) = stmt {
        q.locked = crate::rowsecurity::locked_rels(q, &s.locking_clause);
        q.row_marks = crate::rowsecurity::row_marks(q, &s.locking_clause);
    }
    let inserted: Option<Cols> = match stmt {
        Some(Stmt::Merge(m)) => {
            let rel = match q
                .rtable
                .get(q.result_relation.wrapping_sub(1))
                .map(|r| &r.kind)
            {
                Some(RteKind::Relation { relid, .. }) => *relid,
                _ => 0,
            };
            let mut s = Cols::default();
            for w in m.merge_when_clauses.iter().filter(|w| !w.values.is_empty()) {
                if w.target_list.is_empty() {
                    s.extend(
                        (cat.columns(rel).iter())
                            .filter(|a| !a.attisdropped)
                            .map(|a| a.attnum)
                            .take(w.values.len()),
                    );
                }
                s.extend(w.target_list.iter().filter_map(|c| {
                    cat.attribute_by_name(rel, c.name.as_deref()?)
                        .map(|a| a.attnum)
                }));
            }
            Some(s)
        }
        _ => None,
    };
    mark_query(cat, q, inserted.as_ref(), 0, funcs);
}

/// Functions in `q` that [`collect`] hasn't seen (after inlining), and
/// the relations its regclass constants name.
pub fn collect_funcs(q: &Query, p: &mut Perms) {
    walk_query(q, 0, &mut |e, _| {
        note_func(e, p);
        true
    });
}

/// [`collect_funcs`]' part for one node.
fn note_func(e: &Expr, p: &mut Perms) {
    let f = match e {
        // matches src/backend/optimizer/plan/setrefs.c fix_expr_common:
        // a regclass Const goes into relationOids, so dropping that
        // relation invalidates the plan (plancache.c PlanCacheRelCallback)
        Expr::Const(c) if c.consttype == crate::exec::typeio::oid::REGCLASS => {
            if let Some(oid) = c.value.as_ref().map(|d| d.as_oid())
                && !p.const_rels.contains(&oid)
            {
                p.const_rels.push(oid);
            }
            return;
        }
        Expr::Func(f) => (f.funcid, false),
        Expr::Op(o) => (o.opfuncid, false),
        Expr::ScalarArrayOp(o) => (o.opfuncid, false),
        Expr::Aggref(a) => (a.aggfnoid, true),
        Expr::WindowFunc(w) => (w.winfnoid, false),
        Expr::CoerceToDomain(d) => {
            if !p.domains.contains(&d.resulttype) {
                p.domains.push(d.resulttype);
            }
            return;
        }
        _ => return,
    };
    if !p.funcs.contains(&f) {
        p.funcs.push(f);
    }
}

/// [`gather`] into `rels` and [`collect_funcs`] into `p` in one walk of
/// rewritten query `q`, each in its own order.
pub fn gather_with_funcs(q: &Query, rels: &mut Vec<RelPerm>, p: &mut Perms) {
    // `rels` of the sublinks gather finds (`top`), else thrown away; funcs
    // in walk_expr's order
    fn expr(e: &Expr, top: bool, rels: &mut Vec<RelPerm>, p: &mut Perms) {
        errors::check_stack_depth_unwind();
        note_func(e, p);
        let top = if let Expr::SubLink(s) = e {
            match top {
                true => gather_with_funcs(&s.subselect, rels, p),
                false => gather_with_funcs(&s.subselect, &mut Vec::new(), p),
            }
            false
        } else {
            top
        };
        e.for_each_child(|c| expr(c, top, rels, p));
    }
    errors::check_stack_depth_unwind();
    // (gather: the range table's, then the WITH items', then the sublinks')
    let mut sub = Vec::new();
    q.for_each_expr(|e| expr(e, true, &mut sub, p));
    for rte in &q.rtable {
        if let Some(r) = &rte.perm {
            rels.push((**r).clone());
        }
        if let RteKind::Subquery(sq) = &rte.kind {
            gather_with_funcs(sq, rels, p);
        }
    }
    for c in &q.cte_list {
        gather_with_funcs(&c.query, rels, p);
    }
    rels.append(&mut sub);
}

/// EXECUTE on the functions `e` calls (`ExecInitFunc`), for expressions
/// the executor builds on its own (generation expressions).
pub fn check_expr_funcs(cat: &CatalogSnapshot, role: Oid, superuser: bool, e: &Expr) -> Result<()> {
    if superuser {
        return Ok(());
    }
    let mut p = Perms::default();
    crate::nodes::walk_expr(e, 0, &mut |e, _| {
        let f = match e {
            Expr::Func(f) => (f.funcid, false),
            Expr::Op(o) => (o.opfuncid, false),
            Expr::ScalarArrayOp(o) => (o.opfuncid, false),
            Expr::CoerceToDomain(d) => {
                if !p.domains.contains(&d.resulttype) {
                    p.domains.push(d.resulttype);
                }
                return true;
            }
            _ => return true,
        };
        if !p.funcs.contains(&f) {
            p.funcs.push(f);
        }
        true
    });
    for (f, _) in p.funcs {
        if !cat.object_aclcheck(PG_PROC_RELID, f, role, ACL_EXECUTE) {
            let name = cat.proc(f).map_or("", |p| p.proname.as_str());
            return Err(aclcheck_error(ObjectType::Function, name));
        }
    }
    check_domain_funcs(cat, role, &p.domains)
}

/// EXECUTE on the functions the CHECK constraints of `domains` call
/// (`ExecInitCoerceToDomain` compiles them as the current user).
fn check_domain_funcs(cat: &CatalogSnapshot, role: Oid, domains: &[Oid]) -> Result<()> {
    for &d in domains {
        for (_, e) in crate::exec::expr::domain_constraints(cat, d)?.1 {
            check_expr_funcs(cat, role, false, &e)?;
        }
    }
    Ok(())
}

/// `transformMergeStmt`'s `targetPerms`: what each action needs.
fn merge_perms(q: &Query) -> u64 {
    use parser::ast::CmdType as C;
    q.merge_action_list
        .iter()
        .map(|a| match a.command {
            C::Insert => ACL_INSERT,
            C::Update => ACL_UPDATE,
            C::Delete => ACL_DELETE,
            _ => ACL_SELECT,
        })
        .fold(0, |a, b| a | b)
}

/// With `funcs`, also [`collect_funcs`] (in walk_query's order: the
/// expression walk below goes into the sublinks).
fn mark_query(
    cat: &CatalogSnapshot,
    q: &mut Query,
    inserted: Option<&Cols>,
    check_as: Oid,
    mut funcs: Option<&mut Perms>,
) {
    let mut rels: Vec<Option<RelPerm>> = q
        .rtable
        .iter()
        .enumerate()
        .map(|(i, r)| match r.kind {
            RteKind::Relation { relid, .. } => Some(RelPerm {
                relid,
                check_as,
                required: if i + 1 == q.result_relation {
                    match q.command_type {
                        CmdType::Insert => ACL_INSERT,
                        CmdType::Update => ACL_UPDATE,
                        CmdType::Delete => ACL_DELETE,
                        CmdType::Select => ACL_SELECT,
                        CmdType::Merge => merge_perms(q),
                    }
                } else if q.locked.contains(&(i + 1)) || q.row_marks.iter().any(|m| m.rti == i + 1)
                {
                    // ACL_SELECT_FOR_UPDATE
                    ACL_SELECT | ACL_UPDATE
                } else {
                    ACL_SELECT
                },
                excluded: q
                    .on_conflict
                    .as_ref()
                    .is_some_and(|oc| oc.excl_rel_index == i + 1),
                ..Default::default()
            }),
            _ => None,
        })
        .collect();
    // ON CONFLICT DO UPDATE and DO SELECT FOR UPDATE/SHARE need UPDATE on
    // the target (transformInsertStmt's requiresUpdatePerm); ON CONSTRAINT
    // reads the constraint's columns.
    if let Some(oc) = &q.on_conflict
        && let Some(Some(r)) = rels.get_mut(q.result_relation.wrapping_sub(1))
    {
        if oc.action == OnConflictKind::Update
            || (oc.action == OnConflictKind::Select && oc.lock_strength > 0)
        {
            r.required |= ACL_UPDATE;
        }
        r.updated.extend(oc.set.iter().map(|s| s.0));
        if let Some(c) = cat.constraint(oc.constraint) {
            r.required |= ACL_SELECT;
            r.selected.extend(c.conkey.iter().flatten().copied());
        }
    }
    // The analyzer records the columns an INSERT gives values and an
    // UPDATE sets on the target entry.
    let rr = q.result_relation.wrapping_sub(1);
    let prior = q.rtable.get(rr).and_then(|r| r.perm.as_deref());
    // UPDATE and DELETE target lists carry every column; the ones that
    // are plain copies of the old value aren't "selected" or "updated".
    // (by target list position)
    let mut skip: Vec<bool> = Vec::new();
    if matches!(q.command_type, CmdType::Update | CmdType::Delete) {
        skip.resize(q.target_list.len(), false);
        for (ti, t) in q.target_list.iter().enumerate() {
            let trivial = matches!(&t.expr, Expr::Var(v)
                if v.varno == q.result_relation && v.varlevelsup == 0
                    && (v.varattno == t.resno || t.resjunk));
            let set = match prior {
                Some(p) => !t.resjunk && p.updated.contains(&t.resno),
                None => !trivial,
            };
            if set && let Some(Some(r)) = rels.get_mut(rr) {
                r.updated.insert(t.resno);
            } else if trivial {
                skip[ti] = true;
            }
        }
    }
    if let Some(Some(r)) = rels.get_mut(rr) {
        for a in &q.merge_action_list {
            if a.command == parser::ast::CmdType::Update {
                r.updated.extend(a.target_list.iter().map(|t| t.resno));
            }
        }
    }
    if let (Some(ins), Some(Some(r))) = (inserted.or(prior.map(|p| &p.inserted)), rels.get_mut(rr))
    {
        r.inserted = ins.clone();
    }
    // (the join alias Vars' expressions are marked, not walked for funcs)
    fn mark(
        q: &Query,
        rels: &mut [Option<RelPerm>],
        e: &Expr,
        depth: u32,
        mut funcs: Option<&mut Perms>,
        sublinks: &mut bool,
    ) {
        walk_expr(e, depth, &mut |e, d| {
            if let Some(p) = funcs.as_deref_mut() {
                note_func(e, p);
            }
            *sublinks |= matches!(e, Expr::SubLink(_));
            if let Expr::Var(v) = e
                && v.varlevelsup == d
                && v.varno >= 1
                && v.varno <= q.rtable.len()
            {
                match &q.rtable[v.varno - 1].kind {
                    RteKind::Relation { .. } => {
                        if let Some(Some(r)) = rels.get_mut(v.varno - 1)
                            && v.varattno >= 0
                        {
                            r.selected.insert(v.varattno);
                        }
                    }
                    RteKind::Join { aliasvars, .. } => {
                        if let Some(a) = aliasvars.get((v.varattno as usize).wrapping_sub(1)) {
                            mark(q, rels, a, d, None, sublinks);
                        }
                    }
                    _ => {}
                }
            }
            true
        });
    }
    // (the target list's expressions come first; the skipped ones are
    // plain Vars)
    let mut i = 0;
    let mut sublinks = false;
    q.for_each_expr(|e| {
        if !skip.get(i).copied().unwrap_or(false) {
            mark(q, &mut rels, e, 0, funcs.as_deref_mut(), &mut sublinks);
        }
        i += 1;
    });
    for (i, r) in rels.iter_mut().enumerate() {
        if let Some(r) = r
            && i + 1 == q.result_relation
            && !r.selected.is_empty()
        {
            r.required |= ACL_SELECT;
        }
    }
    for (rte, p) in q.rtable.iter_mut().zip(rels) {
        if p.is_some() {
            rte.perm = p.map(std::sync::Arc::new);
        }
    }
    // Nested queries have relations of their own.
    for rte in &mut q.rtable {
        if let RteKind::Subquery(sq) = &mut rte.kind {
            mark_query(cat, sq, None, check_as, funcs.as_deref_mut());
        }
    }
    for c in &mut q.cte_list {
        mark_query(cat, &mut c.query, None, check_as, funcs.as_deref_mut());
    }
    // (their functions were collected by the walk above, which met no
    // SubLink without any: the skipped entries are plain Vars)
    if sublinks {
        q.for_each_expr_mut(|e| {
            crate::rewrite::sublinks_mut(e, &mut |s| mark_query(cat, s, None, check_as, None));
        });
    }
}

/// `ExecCheckOneRelPerms`.
fn check_one(cat: &CatalogSnapshot, role: Oid, p: &RelPerm) -> bool {
    let rel_perms = cat.pg_class_aclmask(p.relid, role, p.required, MaskHow::All);
    if rel_perms == p.required {
        return true;
    }
    let remaining = p.required & !rel_perms;
    if remaining & !(ACL_SELECT | ACL_INSERT | ACL_UPDATE) != 0 {
        return false;
    }
    if remaining & ACL_SELECT != 0 {
        if p.selected.is_empty()
            && !cat.pg_attribute_aclcheck_all(p.relid, role, ACL_SELECT, MaskHow::Any)
        {
            return false;
        }
        for c in p.selected.iter() {
            let ok = if c == 0 {
                cat.pg_attribute_aclcheck_all(p.relid, role, ACL_SELECT, MaskHow::All)
            } else {
                cat.pg_attribute_aclcheck(p.relid, c, role, ACL_SELECT)
            };
            if !ok {
                return false;
            }
        }
    }
    let modified = |cols: &Cols, mode| {
        if cols.is_empty() {
            return cat.pg_attribute_aclcheck_all(p.relid, role, mode, MaskHow::Any);
        }
        cols.iter()
            .all(|c| cat.pg_attribute_aclcheck(p.relid, c, role, mode))
    };
    if remaining & ACL_INSERT != 0 && !modified(&p.inserted, ACL_INSERT) {
        return false;
    }
    if remaining & ACL_UPDATE != 0 && !modified(&p.updated, ACL_UPDATE) {
        return false;
    }
    true
}

/// `ExecCheckPermissions` and the EXECUTE checks of function calls.
pub fn check(ctx: &QueryCtx, p: &Perms) -> Result<()> {
    check_as(ctx.catalog, ctx.role, ctx.superuser, p)
}

/// [`check`] for role `role`.
pub fn check_as(cat: &CatalogSnapshot, role: Oid, superuser: bool, p: &Perms) -> Result<()> {
    // views first: stock's planner checks them before ExecutorStart
    let view = |r: &&RelPerm| !r.excluded && cat.rel(r.relid).is_some_and(|c| c.relkind == b'v');
    let (views, rest): (Vec<&RelPerm>, Vec<&RelPerm>) = p.rels.iter().partition(view);
    for r in views.into_iter().chain(rest) {
        let ok = match r.check_as {
            0 => superuser || check_one(cat, role, r),
            u => cat.is_superuser(u) || check_one(cat, u, r),
        };
        if !ok {
            let rel = cat.rel(r.relid);
            return Err(aclcheck_error(
                relkind_objtype(rel.map_or(b'r', |r| r.relkind)),
                rel.map_or("", |r| r.relname.as_str()),
            ));
        }
    }
    if superuser {
        return Ok(());
    }
    for &(f, agg) in &p.funcs {
        if !cat.object_aclcheck(PG_PROC_RELID, f, role, ACL_EXECUTE) {
            let name = cat.proc(f).map_or("", |p| p.proname.as_str());
            return Err(aclcheck_error(
                if agg {
                    ObjectType::Aggregate
                } else {
                    ObjectType::Function
                },
                name,
            ));
        }
    }
    check_domain_funcs(cat, role, &p.domains)
}

/// COPY FROM: INSERT on the relation or on each listed column.
pub fn check_insert_cols(
    ctx: &QueryCtx,
    relid: Oid,
    cols: impl Iterator<Item = i16>,
) -> Result<()> {
    check(
        ctx,
        &Perms {
            rels: vec![RelPerm {
                relid,
                required: ACL_INSERT,
                inserted: cols.collect(),
                ..Default::default()
            }],
            ..Default::default()
        },
    )
}

/// COPY TO: SELECT on the relation or on each listed column.
pub fn check_select_cols(
    ctx: &QueryCtx,
    relid: Oid,
    cols: impl Iterator<Item = i16>,
) -> Result<()> {
    check(
        ctx,
        &Perms {
            rels: vec![RelPerm {
                relid,
                required: ACL_SELECT,
                selected: cols.collect(),
                ..Default::default()
            }],
            ..Default::default()
        },
    )
}

/// `pg_class_aclcheck` of one privilege on a table: the error to raise
/// if it's denied.
pub fn check_rel(ctx: &QueryCtx, relid: Oid, mode: u64) -> Result<()> {
    let cat = ctx.catalog;
    if cat.pg_class_aclmask(relid, ctx.role, mode, MaskHow::Any) != 0 {
        return Ok(());
    }
    let rel = cat.rel(relid);
    Err(aclcheck_error(
        relkind_objtype(rel.map_or(b'r', |r| r.relkind)),
        rel.map_or("", |r| r.relname.as_str()),
    ))
}

#[cfg(test)]
mod tests {
    use super::Cols;

    #[test]
    fn cols() {
        let mut s: Cols = [3, 0, 70, 3].into_iter().collect();
        assert!(!s.is_empty() && s.contains(&0) && s.contains(&70) && !s.contains(&4));
        assert!(!s.contains(&1000));
        assert!(!s.insert(70) && s.insert(64));
        assert_eq!(s.iter().collect::<Vec<_>>(), [0, 3, 64, 70]);
        assert_eq!(s, [70, 64, 3, 0].into_iter().collect());
        assert!(Cols::default().is_empty());
    }
}
