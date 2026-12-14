//! Partitioning DDL: CREATE TABLE ... PARTITION BY / PARTITION OF
//! (tablecmds.c `DefineRelation`'s partition parts, `transformPartitionSpec`,
//! `ComputePartitionAttrs`), ALTER TABLE ATTACH/DETACH PARTITION
//! (`ATExecAttachPartition`, `ATExecDetachPartition`) and
//! partbounds.c `check_default_partition_contents`.

use crate::QueryCtx;
use crate::analyze::collate::assign_expr_collations;
use crate::analyze::{Cx, ExprKind, ParseState};
use crate::nodes::out::{list_to_string, partbound_to_string};
use crate::nodes::*;
use crate::partition::{self as part, BTREE_AM, HASH_AM, PartKey};
use catalog::{CatalogSnapshot, PartitionKeyDef};
use errors::{Result, error, report, sqlstate};
use parser::ast;
use storage::Oid;

/// `PARTITION_MAX_KEYS`.
const PARTITION_MAX_KEYS: usize = 32;

fn sub_cx<'a>(cx: &'a Cx, cat: &'a CatalogSnapshot) -> Cx<'a> {
    Cx {
        cat,
        sp: cx.sp,
        sql: cx.sql,
        dt: cx.dt,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    }
}

/// A partition's columns take their identity from the parent's
/// (MergeAttributes / MergeAttributesIntoExisting `is_partition`).
fn inherit_identity(
    ctx: &QueryCtx,
    mut snap: CatalogSnapshot,
    parent: Oid,
    child: Oid,
) -> Result<CatalogSnapshot> {
    let cols: Vec<(String, u8)> = (snap.columns(parent).iter())
        .filter(|a| !a.attisdropped && a.attidentity != 0)
        .map(|a| (a.attname.clone(), a.attidentity))
        .collect();
    for (name, ident) in cols {
        let Some(n) = snap.attribute_by_name(child, &name).map(|a| a.attnum) else {
            continue;
        };
        snap = snap.set_attidentity(ctx.xact, child, n, ident)?;
        ctx.xact.command_counter_increment()?;
    }
    Ok(snap)
}

/// `DefineRelation` after `heap_create_with_catalog`: the partition bound
/// (checked against the parent's other partitions and the default
/// partition's rows), then the partition key. `snap` has the new table.
pub(crate) fn define_partitioning(
    cx: &Cx,
    ctx: &QueryCtx,
    stmt: &ast::CreateStmt,
    mut snap: CatalogSnapshot,
    relid: Oid,
) -> Result<CatalogSnapshot> {
    let x = ctx.xact;
    let relname = stmt.relation.relname.as_str();
    if let Some(bound) = &stmt.partbound {
        let parent = snap.inheritance_parents(relid)[0];
        let prel = snap.rel(parent).unwrap();
        if prel.relkind != b'p' {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "\"%s\" is not partitioned", &prel.relname
            ));
        }
        let spec = {
            let pcx = sub_cx(cx, &snap);
            let mut ps = ParseState::new(&pcx);
            let key = part::part_key(&snap, parent)?;
            let desc = part::part_desc(&snap, &key, parent)?;
            let spec = part::transform_bound(&mut ps, ctx, parent, &key, bound)?;
            part::check_new_bound(&ps, ctx, relname, &key, parent, &spec)?;
            if let Some(def) = desc.default_oid() {
                check_default_partition_contents(&snap, ctx, parent, &key, def, &spec)?;
            }
            spec
        };
        snap = snap.store_partition_bound(
            x,
            relid,
            parent,
            &partbound_to_string(&spec),
            spec.is_default,
        )?;
        x.command_counter_increment()?;
    }
    if let Some(spec) = &stmt.partspec {
        let k = {
            let pcx = sub_cx(cx, &snap);
            compute_partition_attrs(&pcx, relid, spec)?
        };
        // matches src/backend/catalog/heap.c StorePartitionKey
        crate::aclchk::check_usage_on_types(ctx, &snap, &k.expr_deps)?;
        snap = snap.store_partition_key(x, relid, &k)?;
        x.command_counter_increment()?;
    }
    // The parent's indexes, made on the new partition.
    if stmt.partbound.is_some() {
        let parent = snap.inheritance_parents(relid)[0];
        snap = inherit_identity(ctx, snap, parent, relid)?;
        let idxs: Vec<Oid> = snap.indexes_of(parent).map(|i| i.indexrelid).collect();
        let foreign = snap.rel(relid).is_some_and(|r| r.relkind == b'f');
        for i in idxs {
            if foreign {
                // No indexes on foreign tables: skip, or fail for a unique one.
                if snap.index(i).is_some_and(|x| x.indisunique) {
                    let pname = snap.rel(parent).map_or("", |r| r.relname.as_str());
                    return Err(error!(
                        sqlstate::WRONG_OBJECT_TYPE,
                        "cannot create foreign partition of partitioned table \"%s\"", pname
                    )
                    .detail(
                        "Table \"%s\" contains indexes that are unique.",
                        errors::args![pname],
                    ));
                }
                continue;
            }
            snap = crate::indexcmds::attach_or_clone_index(ctx, &snap, i, relid, true)?;
        }
        snap = crate::trigger::clone_row_triggers(ctx, snap, parent, relid)?;
        // empty: nothing to check
        snap = crate::fkeys::clone_fks(ctx, snap, parent, relid, &mut Vec::new())?;
    }
    Ok(snap)
}

/// `transformPartitionSpec` + `ComputePartitionAttrs`.
fn compute_partition_attrs(
    cx: &Cx,
    relid: Oid,
    spec: &ast::PartitionSpec,
) -> Result<PartitionKeyDef> {
    let cat = cx.cat;
    if spec.part_params.len() > PARTITION_MAX_KEYS {
        return Err(error!(
            sqlstate::TOO_MANY_COLUMNS,
            "cannot partition using more than %d columns", PARTITION_MAX_KEYS as i32
        ));
    }
    if spec.strategy == ast::PARTITION_STRATEGY_LIST && spec.part_params.len() != 1 {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "cannot use \"list\" partition strategy with more than one column"
        ));
    }
    let mut ps = ParseState::new(cx);
    let ns = ps.add_relation(&crate::constraints::rangevar_of(cat, relid))?;
    ps.namespace.push(ns);
    // transformPartitionSpec: the expressions first.
    let mut cooked: Vec<Option<Expr>> = Vec::new();
    for p in &spec.part_params {
        cooked.push(match &p.expr {
            Some(raw) => {
                let mut e = ps
                    .with_kind(ExprKind::PartitionExpression, |ps| ps.transform_expr(raw))
                    .map_err(|mut e| {
                        // transformPartitionSpec has no query text.
                        e.position = None;
                        e
                    })?;
                assign_expr_collations(cat, &mut e);
                Some(e)
            }
            None => None,
        });
    }
    let hash = spec.strategy == ast::PARTITION_STRATEGY_HASH;
    let mut k = PartitionKeyDef {
        strategy: spec.strategy,
        attrs: Vec::new(),
        opclass: Vec::new(),
        collation: Vec::new(),
        exprs: None,
        expr_deps: Vec::new(),
    };
    let mut exprs: Vec<Expr> = Vec::new();
    for (i, (p, e)) in spec.part_params.iter().zip(cooked).enumerate() {
        let (attnum, atttype, mut attcoll);
        match (&p.name, e) {
            (Some(n), _) => {
                let a = cat
                    .attributes(relid)
                    .iter()
                    .find(|a| a.attname == *n && !a.attisdropped)
                    .ok_or_else(|| {
                        ps.pos(
                            error!(
                                sqlstate::UNDEFINED_COLUMN,
                                "column \"%s\" named in partition key does not exist", n
                            ),
                            p.location,
                        )
                    })?;
                if a.attnum <= 0 {
                    return Err(ps.pos(
                        error!(
                            sqlstate::INVALID_OBJECT_DEFINITION,
                            "cannot use system column \"%s\" in partition key", n
                        ),
                        p.location,
                    ));
                }
                if a.attgenerated != 0 {
                    return Err(ps.pos(
                        error!(
                            sqlstate::INVALID_OBJECT_DEFINITION,
                            "cannot use generated column in partition key"
                        )
                        .detail("Column \"%s\" is a generated column.", errors::args![n]),
                        p.location,
                    ));
                }
                (attnum, atttype, attcoll) = (a.attnum, a.atttypid, a.attcollation);
            }
            (None, Some(mut e)) => {
                atttype = e.typ();
                attcoll = e.collation();
                if let Some(t) = cat.typ(atttype)
                    && t.typtype == b'p'
                {
                    return Err(error!(
                        sqlstate::INVALID_TABLE_DEFINITION,
                        "partition key column %s has pseudo-type %s",
                        (i + 1).to_string(),
                        cx.format_type(atttype)
                    ));
                }
                while let Expr::Collate(c) = e {
                    e = *c.arg;
                }
                // Stored generated columns are computed after the routing;
                // virtual ones are refused too.
                if let Some(a) = e
                    .vars()
                    .iter()
                    .filter(|v| v.varattno > 0)
                    .filter_map(|v| cat.attribute(relid, v.varattno))
                    .find(|a| a.attgenerated != 0)
                {
                    return Err(ps.pos(
                        error!(
                            sqlstate::INVALID_OBJECT_DEFINITION,
                            "cannot use generated column in partition key"
                        )
                        .detail(
                            "Column \"%s\" is a generated column.",
                            errors::args![a.attname.clone()],
                        ),
                        p.location,
                    ));
                }
                if e.vars().iter().any(|v| v.varattno < 0) {
                    return Err(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "partition key expressions cannot contain system column references"
                    ));
                }
                match &e {
                    Expr::Var(v) if v.varattno > 0 => attnum = v.varattno,
                    _ => {
                        attnum = 0;
                        // expression_planner first: SQL functions inlined.
                        let mut planned = e.clone();
                        crate::inline::inline_one(cat, cx.sp, cx.dt, &mut planned)?;
                        if crate::indexcmds::is_mutable(cat, &planned) {
                            return Err(error!(
                                sqlstate::INVALID_OBJECT_DEFINITION,
                                "functions in partition key expression must be marked IMMUTABLE"
                            ));
                        }
                        // expression_planner would fold it to a Const.
                        if e.vars().is_empty() {
                            return Err(error!(
                                sqlstate::INVALID_OBJECT_DEFINITION,
                                "cannot use constant expression as partition key"
                            ));
                        }
                        k.expr_deps
                            .extend(crate::indexcmds::deps_of(cat, relid, &e)?);
                        // recordDependencyOnSingleRelExpr: the result type too
                        k.expr_deps.push((1247, e.typ(), 0));
                        exprs.push(e);
                    }
                }
            }
            (None, None) => unreachable!("partition element without name or expression"),
        }
        if !p.collation.is_empty() {
            attcoll = crate::indexcmds::collation_oid(cat, cx.sp, &p.collation)?;
        }
        let collatable = cat.typ(atttype).is_some_and(|t| t.typcollation != 0);
        if collatable {
            if attcoll == 0 {
                return Err(error!(
                    sqlstate::INDETERMINATE_COLLATION,
                    "could not determine which collation to use for partition expression"
                )
                .hint(
                    "Use the COLLATE clause to set the collation explicitly.",
                    vec![],
                ));
            }
        } else if attcoll != 0 {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "collations are not supported by type %s",
                cx.format_type(atttype)
            ));
        }
        let (am, amname) = if hash {
            (HASH_AM, "hash")
        } else {
            (BTREE_AM, "btree")
        };
        let opclass = if p.opclass.is_empty() {
            cat.default_opclass(atttype, am)?.ok_or_else(|| {
                let hint = if hash {
                    "You must specify a hash operator class or define a default hash operator class for the data type."
                } else {
                    "You must specify a btree operator class or define a default btree operator class for the data type."
                };
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "data type %s has no default operator class for access method \"%s\"",
                    cx.format_type(atttype),
                    amname
                )
                .hint(hint, vec![])
            })?
        } else {
            crate::indexcmds::resolve_opclass_am(cx, &p.opclass, atttype, am, amname)?
        };
        k.attrs.push(attnum);
        k.opclass.push(opclass);
        k.collation.push(attcoll);
    }
    if !exprs.is_empty() {
        k.exprs = Some(list_to_string(&exprs));
    }
    k.expr_deps.sort_unstable();
    k.expr_deps.dedup();
    Ok(k)
}

/// Every leaf partition of `relid` (itself if it isn't partitioned).
fn leaves(cat: &CatalogSnapshot, relid: Oid) -> Vec<Oid> {
    cat.find_all_inheritors(relid)
        .into_iter()
        .filter(|&r| cat.rel(r).is_some_and(|c| c.relkind == b'r'))
        .collect()
}

/// Whether some row of `relid`'s leaves makes `qual` (over `over`'s
/// columns, Vars of table 1) false (`ExecCheck`: NULL passes).
fn violated(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    over: Oid,
    relid: Oid,
    qual: &Expr,
) -> Result<bool> {
    for leaf in leaves(cat, relid) {
        let mut q = qual.clone();
        part::map_vars(cat, &mut q, over, leaf)?;
        let rows = crate::tablecmds::scan_table(cat, ctx, leaf, vec![q])?;
        if rows
            .iter()
            .any(|r| r[0].as_ref().is_some_and(|d| !d.as_bool()))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `QueuePartitionConstraintValidation`: the leaves under `scan` that must
/// be checked against `qual` (over `over`'s columns) because their existing
/// constraints don't imply it (that is said at DEBUG1).
fn queue_partition_qual(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    over: Oid,
    scan: Oid,
    qual: &Expr,
    default: bool,
    queue: &mut Vec<Oid>,
) -> Result<()> {
    let mut q = qual.clone();
    part::map_vars(cat, &mut q, over, scan)?;
    let name = &cat.rel(scan).unwrap().relname;
    // eval_const_expressions pushes a NOT down (negate_clause)
    fn push_not(cat: &CatalogSnapshot, e: Expr) -> Expr {
        match e {
            Expr::Bool(mut b) => {
                b.args = b.args.into_iter().map(|a| push_not(cat, a)).collect();
                if b.boolop == ast::BoolExprType::Not {
                    crate::plan::clauses::negate(cat, b.args.pop().unwrap())
                } else {
                    Expr::Bool(b)
                }
            }
            e => e,
        }
    }
    let q = push_not(cat, q);
    if crate::tablecmds::part_constraint_implied_by_rel(cat, scan, std::slice::from_ref(&q))? {
        if default {
            ctx.xact.notice(report!(
                Debug1,
                sqlstate::SUCCESSFUL_COMPLETION,
                "updated partition constraint for default partition \"%s\" is implied by existing constraints",
                name
            ));
        } else {
            ctx.xact.notice(report!(
                Debug1,
                sqlstate::SUCCESSFUL_COMPLETION,
                "partition constraint for table \"%s\" is implied by existing constraints",
                name
            ));
        }
        return Ok(());
    }
    match cat.rel(scan).unwrap().relkind {
        b'r' => queue.push(scan),
        b'p' => {
            for child in cat.inheritance_children(scan) {
                queue_partition_qual(cat, ctx, over, child, qual, default, queue)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Phase 3 of the above: the first queued table with a row violating
/// `qual` (`announce`: the DEBUG1 "verifying table" message).
fn check_queued(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    over: Oid,
    qual: &Expr,
    queue: &[Oid],
    announce: bool,
) -> Result<Option<Oid>> {
    for &t in queue {
        if announce {
            ctx.xact.notice(report!(
                Debug1,
                sqlstate::SUCCESSFUL_COMPLETION,
                "verifying table \"%s\"",
                &cat.rel(t).unwrap().relname
            ));
        }
        if violated(cat, ctx, over, t, qual)? {
            return Ok(Some(t));
        }
    }
    Ok(None)
}

/// `check_default_partition_contents`: no row of the default partition
/// may belong to the new partition.
fn check_default_partition_contents(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    parent: Oid,
    key: &PartKey,
    def: Oid,
    spec: &PartitionBoundSpec,
) -> Result<()> {
    let q = part::qual_from_bound(cat, parent, key, spec)?;
    // get_proposed_default_constraint
    let not = Expr::Bool(BoolExpr {
        boolop: ast::BoolExprType::Not,
        args: vec![part::ands_explicit(q)],
        location: Loc(-1),
    });
    let mut queue = Vec::new();
    queue_partition_qual(cat, ctx, parent, def, &not, true, &mut queue)?;
    if check_queued(cat, ctx, parent, &not, &queue, false)?.is_some() {
        let rel = cat.rel(def).unwrap();
        let mut e = error!(
            sqlstate::CHECK_VIOLATION,
            "updated partition constraint for default partition \"%s\" would be violated by some row",
            &rel.relname
        );
        e.schema = cat.namespace(rel.relnamespace).map(|n| n.nspname.clone());
        e.table = Some(rel.relname.clone());
        return Err(e);
    }
    Ok(())
}

/// ALTER INDEX ... ATTACH PARTITION (`ATExecAttachPartitionIdx`).
pub(crate) fn alter_index_attach(
    cx: &Cx,
    ctx: &QueryCtx,
    stmt: &ast::AlterTableStmt,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let pidx = named_rel(cx, cat, &stmt.relation)?;
    let prel = cat.rel(pidx).unwrap();
    // RangeVarCallbackForAlterRelation
    if !matches!(prel.relkind, b'i' | b'I') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not an index", &prel.relname
        ));
    }
    // AlterTableLookupRelation (AlterTableGetLockLevel: AT_AttachPartition)
    use storage::lmgr::{ACCESS_EXCLUSIVE, ACCESS_SHARE, SHARE_UPDATE_EXCLUSIVE};
    crate::lockcmds::lock_rel(ctx, pidx, SHARE_UPDATE_EXCLUSIVE)?;
    if prel.relkind != b'I' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "ALTER action %s cannot be performed on relation \"%s\"",
            "ATTACH PARTITION",
            &prel.relname
        )
        .detail(crate::tablecmds::relkind_detail(prel.relkind), vec![]));
    }
    let mut snap = CatalogSnapshot::new(cat.db, cat.rows.clone());
    let x = ctx.xact;
    for cmd in &stmt.cmds {
        let Some(ast::Node::PartitionCmd(pc)) = &cmd.def else {
            continue;
        };
        let rv = &pc.name;
        let Some(cidx) = snap.range_var_get_relid(
            cx.sp,
            rv.catalogname.as_deref(),
            rv.schemaname.as_deref(),
            &rv.relname,
            false,
        )?
        else {
            unreachable!("missing_ok is false");
        };
        // RangeVarCallbackForAttachIndex: the parent's table, then the
        // index's table, then the index
        let pind = snap.index(pidx).unwrap().clone();
        crate::lockcmds::lock_rel(ctx, pind.indrelid, ACCESS_SHARE)?;
        let crel = snap.rel(cidx).unwrap().clone();
        if !matches!(crel.relkind, b'i' | b'I') {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "\"%s\" is not an index", &rv.relname
            ));
        }
        let cind = snap.index(cidx).unwrap().clone();
        crate::lockcmds::lock_rel(ctx, cind.indrelid, ACCESS_SHARE)?;
        crate::lockcmds::lock_rel(ctx, cidx, ACCESS_EXCLUSIVE)?;
        let (ptbl, ctbl) = (pind.indrelid, cind.indrelid);
        let fail = |detail: &'static str, args: Vec<errors::Arg>, code| {
            error!(
                code,
                "cannot attach index \"%s\" as a partition of index \"%s\"",
                &crel.relname,
                &prel.relname
            )
            .detail(detail, args)
        };
        let cur = snap.inheritance_parents(cidx).first().copied();
        if cur == Some(pidx) {
            snap = validate_partitioned_index(x, snap, pidx)?;
            continue;
        }
        // refuseDupeIndexAttach
        if let Some(other) = snap
            .indexes_of(ctbl)
            .map(|i| i.indexrelid)
            .find(|&i| snap.inheritance_parents(i).first() == Some(&pidx))
        {
            let oname = snap.rel(other).unwrap().relname.clone();
            let tname = snap.rel(ctbl).unwrap().relname.clone();
            return Err(fail(
                "Another index \"%s\" is already attached for partition \"%s\".",
                errors::args![oname, tname],
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            ));
        }
        if cur.is_some() {
            return Err(fail(
                "Index \"%s\" is already attached to another index.",
                errors::args![&crel.relname],
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            ));
        }
        let key = part::part_key(&snap, ptbl)?;
        if !part::part_desc(&snap, &key, ptbl)?.oids.contains(&ctbl) {
            let tname = snap.rel(ptbl).unwrap().relname.clone();
            return Err(fail(
                "Index \"%s\" is not an index on any partition of table \"%s\".",
                errors::args![&crel.relname, tname],
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            ));
        }
        let map = crate::plan::inherit::translation(&snap, ptbl, ctbl)?;
        if !crate::indexcmds::same_index(&snap, &cind, &pind, &map, ptbl, ctbl)? {
            return Err(fail(
                "The index definitions do not match.",
                vec![],
                sqlstate::INVALID_OBJECT_DEFINITION,
            ));
        }
        let con_of = |s: &CatalogSnapshot, i: Oid| {
            s.rows
                .constraint
                .iter()
                .any(|c| c.conindid == i && matches!(c.contype, b'p' | b'u'))
        };
        if con_of(&snap, pidx) && !con_of(&snap, cidx) {
            let tname = snap.rel(ptbl).unwrap().relname.clone();
            return Err(fail(
                "The index \"%s\" belongs to a constraint in table \"%s\" but no constraint exists for index \"%s\".",
                errors::args![&prel.relname, tname, &crel.relname],
                sqlstate::INVALID_OBJECT_DEFINITION,
            ));
        }
        snap = snap.attach_index(x, cidx, pidx, ctbl)?;
        x.command_counter_increment()?;
        snap = validate_partitioned_index(x, snap, pidx)?;
    }
    Ok(Some(snap))
}

/// `validatePartitionedIndex`: a partitioned index is valid once every
/// partition has a valid index attached (then perhaps its parent too).
fn validate_partitioned_index(
    x: &storage::Transaction,
    mut snap: CatalogSnapshot,
    pidx: Oid,
) -> Result<CatalogSnapshot> {
    let tbl = snap.index(pidx).unwrap().indrelid;
    let valid = snap
        .inheritance_children(pidx)
        .iter()
        .filter(|&&c| snap.index(c).is_some_and(|i| i.indisvalid))
        .count();
    let key = part::part_key(&snap, tbl)?;
    let nparts = part::part_desc(&snap, &key, tbl)?.oids.len();
    if valid == nparts && !snap.index(pidx).unwrap().indisvalid {
        snap = snap.set_index_valid(x, pidx, true)?;
        x.command_counter_increment()?;
        if snap.rel(pidx).is_some_and(|r| r.relispartition)
            && let Some(&up) = snap.inheritance_parents(pidx).first()
        {
            return validate_partitioned_index(x, snap, up);
        }
    }
    Ok(snap)
}

/// The table an ATTACH/DETACH names (`table_openrv`).
fn named_rel(cx: &Cx, cat: &CatalogSnapshot, rv: &ast::RangeVar) -> Result<Oid> {
    Ok(cat
        .range_var_get_relid(
            cx.sp,
            rv.catalogname.as_deref(),
            rv.schemaname.as_deref(),
            &rv.relname,
            false,
        )?
        .unwrap())
}

fn violation(cat: &CatalogSnapshot, leaf: Oid, default: bool) -> errors::PgError {
    let r = cat.rel(leaf).unwrap();
    let mut err = if default {
        error!(
            sqlstate::CHECK_VIOLATION,
            "updated partition constraint for default partition \"%s\" would be violated by some row",
            &r.relname
        )
    } else {
        error!(
            sqlstate::CHECK_VIOLATION,
            "partition constraint of relation \"%s\" is violated by some row", &r.relname
        )
    };
    err.schema = cat.namespace(r.relnamespace).map(|n| n.nspname.clone());
    err.table = Some(r.relname.clone());
    err
}

/// ALTER TABLE ... ATTACH PARTITION (`ATExecAttachPartition`).
pub(crate) fn attach_partition(
    cx: &Cx,
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    parent: Oid,
    cmd: &ast::PartitionCmd,
) -> Result<CatalogSnapshot> {
    let pcx = sub_cx(cx, cat);
    let mut ps = ParseState::new(&pcx);
    let key = part::part_key(cat, parent)?;
    let spec = part::transform_bound(&mut ps, ctx, parent, &key, cmd.bound.as_ref().unwrap())?;
    let desc = part::part_desc(cat, &key, parent)?;
    // The default partition (and its partitions, which get scanned) is
    // locked first, then the table being attached.
    let ax = storage::lmgr::ACCESS_EXCLUSIVE;
    if let Some(def) = desc.default_oid() {
        crate::lockcmds::lock_rel(ctx, def, ax)?;
        for l in cat.find_all_inheritors(def) {
            crate::lockcmds::lock_rel(ctx, l, ax)?;
        }
    }
    let child = named_rel(cx, cat, &cmd.name)?;
    crate::lockcmds::lock_rel(ctx, child, ax)?;
    let p = cat.rel(parent).unwrap();
    let c = cat.rel(child).unwrap();
    if !matches!(c.relkind, b'r' | b'p' | b'f') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "ALTER action %s cannot be performed on relation \"%s\"",
            "ATTACH PARTITION",
            &c.relname
        )
        .detail(crate::tablecmds::relkind_detail(c.relkind), vec![]));
    }
    if !crate::aclchk::owns(ctx, c.relowner) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be owner of table %s", &c.relname
        ));
    }
    if c.relispartition {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is already a partition", &c.relname
        ));
    }
    if c.reloftype != 0 {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot attach a typed table as partition"
        ));
    }
    crate::publicationcmds::check_attach_partition(cat, child)?;
    if !cat.inheritance_parents(child).is_empty() {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot attach inheritance child as partition"
        ));
    }
    if c.relkind == b'r' && !cat.inheritance_children(child).is_empty() {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot attach inheritance parent as partition"
        ));
    }
    if cat.find_all_inheritors(child).contains(&parent) {
        return Err(error!(
            sqlstate::DUPLICATE_TABLE,
            "circular inheritance not allowed"
        )
        .detail(
            "\"%s\" is already a child of \"%s\".",
            errors::args![&p.relname, &c.relname],
        ));
    }
    if p.relpersistence != b't' && c.relpersistence == b't' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot attach a temporary relation as partition of permanent relation \"%s\"",
            &p.relname
        ));
    }
    if p.relpersistence == b't' && c.relpersistence != b't' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot attach a permanent relation as partition of temporary relation \"%s\"",
            &p.relname
        ));
    }
    for a in cat.columns(child).iter().filter(|a| !a.attisdropped) {
        if a.attidentity != 0 {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "table \"%s\" being attached contains an identity column \"%s\"",
                &c.relname,
                &a.attname
            )
            .detail(
                "The new partition may not contain an identity column.",
                vec![],
            ));
        }
        if cat.attribute_by_name(parent, &a.attname).is_none() {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "table \"%s\" contains column \"%s\" not found in parent \"%s\"",
                &c.relname,
                &a.attname,
                &p.relname
            )
            .detail(
                "The new partition may contain only the columns present in parent.",
                vec![],
            ));
        }
    }
    if let Some(t) = crate::trigger::incompatible_with_inheritance(cat, child) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "trigger \"%s\" prevents table \"%s\" from becoming a partition", t, &c.relname
        )
        .detail(
            "ROW triggers with transition tables are not supported on partitions.",
            vec![],
        ));
    }
    part::check_new_bound(&ps, ctx, &c.relname, &key, parent, &spec)?;
    crate::inherit::merge_into_existing(cat, child, parent)?;
    let x = ctx.xact;
    let mut snap = cat.attach_partition(
        x,
        child,
        parent,
        &partbound_to_string(&spec),
        spec.is_default,
    )?;
    x.command_counter_increment()?;
    snap = inherit_identity(ctx, snap, parent, child)?;
    // AttachPartitionEnsureIndexes
    let mut idxs: Vec<Oid> = snap.indexes_of(parent).map(|i| i.indexrelid).collect();
    if c.relkind == b'f' {
        // a foreign table gets no indexes, and can't be under a unique one
        if idxs.iter().any(|&i| {
            snap.index(i)
                .is_some_and(|x| x.indisunique || x.indisprimary)
        }) {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "cannot attach foreign table \"%s\" as partition of partitioned table \"%s\"",
                &c.relname,
                &p.relname
            )
            .detail(
                "Partitioned table \"%s\" contains unique indexes.",
                errors::args![&p.relname],
            ));
        }
        idxs.clear();
    }
    for i in idxs {
        snap = crate::indexcmds::attach_or_clone_index(ctx, &snap, i, child, true)?;
    }
    snap = crate::trigger::clone_row_triggers(ctx, snap, parent, child)?;
    let mut verify_fks = Vec::new();
    snap = crate::fkeys::clone_fks(ctx, snap, parent, child, &mut verify_fks)?;
    // The new partition's rows must fit (QueuePartitionConstraintValidation),
    // and the default partition's must not now belong here.
    let bound_qual = part::qual_from_bound(&snap, parent, &key, &spec)?;
    let mut q = bound_qual.clone();
    q.extend(part::partition_qual(&snap, parent)?);
    // all the DEBUG1 verdicts first, then the scans (phase 3)
    let (mut new_q, mut new_scan) = (None, Vec::new());
    if !q.is_empty() {
        let e = part::ands_explicit(q);
        queue_partition_qual(&snap, ctx, parent, child, &e, false, &mut new_scan)?;
        new_q = Some(e);
    }
    let mut def_q = None;
    let mut def_scan = Vec::new();
    if let Some(def) = desc.default_oid() {
        let not = Expr::Bool(BoolExpr {
            boolop: ast::BoolExprType::Not,
            args: vec![part::ands_explicit(bound_qual)],
            location: Loc(-1),
        });
        queue_partition_qual(&snap, ctx, parent, def, &not, true, &mut def_scan)?;
        def_q = Some(not);
    }
    if let Some(e) = &new_q
        && let Some(leaf) = check_queued(&snap, ctx, parent, e, &new_scan, true)?
    {
        return Err(violation(&snap, leaf, false));
    }
    if let Some(not) = &def_q
        && let Some(leaf) = check_queued(&snap, ctx, parent, not, &def_scan, true)?
    {
        return Err(violation(&snap, leaf, true));
    }
    for con in verify_fks {
        x.command_counter_increment()?;
        crate::fkeys::validate(ctx, &snap, con)?;
    }
    Ok(snap)
}

/// ALTER TABLE ... DETACH PARTITION [CONCURRENTLY | FINALIZE]
/// (`ATExecDetachPartition`, `ATExecDetachPartitionFinalize`).
///
/// CONCURRENTLY: a first transaction marks the pg_inherits row detach
/// pending and commits (snapshots taken from then on leave the partition
/// out, [`CatalogSnapshot::for_snapshot`]); a second one waits for every
/// transaction that may still use the parent's old partition list, then
/// finishes as FINALIZE does. A cancel meanwhile leaves the detach
/// pending, for FINALIZE.
// matches src/backend/commands/tablecmds.c ATExecDetachPartition,
// ATExecDetachPartitionFinalize
pub(crate) fn detach_partition(
    cx: &Cx,
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    parent: Oid,
    cmd: &ast::PartitionCmd,
    finalize: bool,
) -> Result<CatalogSnapshot> {
    use storage::lmgr::{ACCESS_EXCLUSIVE, SHARE_UPDATE_EXCLUSIVE};
    let x = ctx.xact;
    let child = named_rel(cx, cat, &cmd.name)?;
    if finalize {
        crate::lockcmds::lock_rel(ctx, child, ACCESS_EXCLUSIVE)?;
        // the second transaction of a canceled DETACH CONCURRENTLY may
        // not have waited: queries with older snapshots go first
        x.wait_for_older_snapshots(ctx.snapshot.xmin)?;
        return detach_finalize(cx, ctx, cat, parent, child, true, true);
    }
    // a concurrent detach needs our own transactions (none embedded)
    let concurrent = cmd.concurrent && ctx.session.xact_end.is_some();
    let key = part::part_key(cat, parent)?;
    if let Some(def) = part::part_desc(cat, &key, parent)?.default_oid() {
        if cmd.concurrent {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot detach partitions concurrently when a default partition exists"
            ));
        }
        crate::lockcmds::lock_rel(ctx, def, ACCESS_EXCLUSIVE)?;
    }
    let mode = match concurrent {
        true => SHARE_UPDATE_EXCLUSIVE,
        false => ACCESS_EXCLUSIVE,
    };
    crate::lockcmds::lock_rel(ctx, child, mode)?;
    if !concurrent {
        return detach_finalize(cx, ctx, cat, parent, child, false, true);
    }
    let marked = cat.mark_inherit_detached(x, child, parent)?;
    x.command_counter_increment()?;
    // ATDetachCheckNoForeignKeyRefs: from the commit on, RI queries leave
    // the partition out, so no new reference can appear
    crate::fkeys::check_no_fk_refs(ctx, &marked, child)?;
    let name = |o: Oid| cat.rel(o).map_or(String::new(), |r| r.relname.clone());
    let (parent_name, child_name) = (name(parent), name(child));
    crate::indexcmds::commit_and_restart(ctx, Some(marked))?;
    // WaitForLockersMultiple: everyone who may have planned with the
    // partition is done (without taking the lock: that would block new
    // queries)
    crate::lockcmds::wait_for_lockers(ctx, parent, ACCESS_EXCLUSIVE, 0)?;
    crate::lockcmds::lock_rel(ctx, parent, SHARE_UPDATE_EXCLUSIVE)?;
    crate::lockcmds::lock_rel(ctx, child, ACCESS_EXCLUSIVE)?;
    let latest = ctx.session.xact_end.as_ref().unwrap().committed()?;
    *ctx.session.catalog.borrow_mut() = Some(latest.clone());
    *ctx.session.catalog_base.borrow_mut() = Some(latest.clone());
    if latest.rel(parent).is_none() {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "partitioned table \"%s\" was removed concurrently", parent_name
        ));
    }
    if latest.rel(child).is_none() {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "partition \"%s\" was removed concurrently", child_name
        ));
    }
    let lcx = sub_cx(cx, &latest);
    let done = detach_finalize(&lcx, ctx, &latest, parent, child, true, false)?;
    // The second transaction ends here too (like VACUUM's last relation):
    // the statement's own commit would put `done` over catalogs newer
    // than `latest`, dropping DDL others committed meanwhile.
    let now = crate::indexcmds::commit_and_restart(ctx, Some(done))?;
    Ok(CatalogSnapshot::new(now.db, now.rows.clone()))
}

/// `DetachPartitionFinalize` (with `RemoveInheritance` first): the
/// partition's pg_inherits row (`pending`: expected to be marked detach
/// pending), bound, identity, attached indexes, cloned triggers and
/// inherited foreign keys stop being its parent's. `check_fks`:
/// `ATDetachCheckNoForeignKeyRefs` too.
fn detach_finalize(
    cx: &Cx,
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    parent: Oid,
    child: Oid,
    pending: bool,
    check_fks: bool,
) -> Result<CatalogSnapshot> {
    if !cat.inheritance_parents(child).contains(&parent) {
        return Err(error!(
            sqlstate::UNDEFINED_TABLE,
            "relation \"%s\" is not a partition of relation \"%s\"",
            cat.rel(child).map_or("", |r| r.relname.as_str()),
            cat.rel(parent).map_or("", |r| r.relname.as_str())
        ));
    }
    let x = ctx.xact;
    let mut snap = cat.detach_partition(x, child, parent, pending)?;
    x.command_counter_increment()?;
    // the partition's identity columns stop being identity, in its own
    // partitions too (the sequence stays the parent's)
    for r in cat.find_all_inheritors(child) {
        let idcols: Vec<i16> = (cat.columns(r).iter())
            .filter(|a| !a.attisdropped && a.attidentity != 0)
            .map(|a| a.attnum)
            .collect();
        for n in idcols {
            snap = snap.set_attidentity(x, r, n, 0)?;
            x.command_counter_increment()?;
        }
    }
    // DetachPartitionFinalize: the partition's indexes are its own again.
    let pidx: Vec<Oid> = cat.indexes_of(parent).map(|i| i.indexrelid).collect();
    let attached: Vec<Oid> = cat
        .indexes_of(child)
        .map(|i| i.indexrelid)
        .filter(|&i| {
            cat.inheritance_parents(i)
                .first()
                .is_some_and(|p| pidx.contains(p))
        })
        .collect();
    for i in attached {
        snap = snap.detach_index(x, i)?;
        x.command_counter_increment()?;
    }
    // The triggers copied from the parent's go (DropClonedTriggersFromPartition).
    let copies: Vec<Oid> = (cat.triggers(child).into_iter())
        .filter(|t| t.tgparentid != 0 && t.tgconstrrelid == 0)
        .map(|t| t.oid)
        .collect();
    if !copies.is_empty() {
        snap = snap.detach_triggers(x, &copies)?;
        x.command_counter_increment()?;
        let roots: Vec<_> = copies
            .iter()
            .map(|&t| (catalog::PG_TRIGGER, t, 0))
            .collect();
        let sub = sub_cx(cx, &snap);
        snap = crate::typecmds::perform_deletion(&sub, ctx, &roots, false, &mut Vec::new())?;
        x.command_counter_increment()?;
    }
    snap = crate::fkeys::detach_fks(ctx, snap, child, check_fks)?;
    Ok(snap)
}
