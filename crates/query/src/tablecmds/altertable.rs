//! The less common ALTER TABLE subcommands (tablecmds.c `ATExecAlterConstraint`,
//! `ATExecReplicaIdentity`, `ATExecSetStatistics`/`SetStorage`/
//! `SetCompression`, `ATExecClusterOn`/`DropCluster`), on top of the
//! catalog rows of `catalog::altertable`.

use super::*;
use catalog::ConstraintChange;
use errors::Arg;

/// `ATSimplePermissions`: the relkinds a subcommand takes, where this
/// module owns the rule (`None`: the generic check applies).
pub(super) fn relkinds(t: T) -> Option<&'static [u8]> {
    Some(match t {
        T::SetStatistics => b"rpmiIf",
        T::SetStorage => b"rpmf",
        T::SetCompression => b"rpm",
        T::ClusterOn | T::DropCluster => b"rm",
        T::ReplicaIdentity => b"rpm",
        T::AlterConstraint => b"rp",
        T::SetRelOptions | T::ResetRelOptions | T::ReplaceRelOptions => b"rpmvi",
        T::AddOf | T::DropOf => b"rp",
        T::SetAccessMethod => b"rpm",
        T::SetTableSpace => b"rpmiI",
        T::EnableRowSecurity
        | T::DisableRowSecurity
        | T::ForceRowSecurity
        | T::NoForceRowSecurity => b"rp",
        _ => return None,
    })
}

fn no_column(col: &str, rel: &str) -> PgError {
    error!(
        sqlstate::UNDEFINED_COLUMN,
        "column \"%s\" of relation \"%s\" does not exist", col, rel
    )
}

/// `TypeIsToastable`.
fn toastable(cat: &CatalogSnapshot, typ: Oid) -> bool {
    cat.typ(typ)
        .is_some_and(|t| t.typlen == -1 && t.typstorage != b'p')
}

/// `GetAttributeStorage`: `attstorage` for `STORAGE name`.
pub(crate) fn attribute_storage(
    cat: &CatalogSnapshot,
    sp: &catalog::SearchPath,
    typid: Oid,
    s: &str,
) -> Result<u8> {
    let c = match s.to_ascii_lowercase().as_str() {
        "plain" => b'p',
        "external" => b'e',
        "extended" => b'x',
        "main" => b'm',
        "default" => cat.typ(typid).map_or(b'p', |t| t.typstorage),
        _ => {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid storage type \"%s\"", s
            ));
        }
    };
    if !(c == b'p' || toastable(cat, typid)) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "column data type %s can only have storage PLAIN",
            crate::analyze::format_type_be(cat, sp, typid)
        ));
    }
    Ok(c)
}

/// `GetAttributeCompression`: `attcompression` for `COMPRESSION method`.
pub(crate) fn attribute_compression(
    cat: &CatalogSnapshot,
    sp: &catalog::SearchPath,
    typ: Oid,
    method: &str,
) -> Result<u8> {
    if method == "default" {
        return Ok(0);
    }
    if !toastable(cat, typ) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "column data type %s does not support compression",
            crate::analyze::format_type_be(cat, sp, typ)
        ));
    }
    match method {
        "pglz" => Ok(b'p'),
        "lz4" => Ok(b'l'),
        _ => Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid compression method \"%s\"", method
        )),
    }
}

/// ALTER COLUMN SET STATISTICS / SET STORAGE / SET COMPRESSION on
/// `relid` and (without ONLY) its inheritors.
pub(super) fn column_options(
    cx: &Cx,
    ctx: &QueryCtx,
    tab: &mut Altered,
    w: ColOpt,
    notices: &mut Vec<PgError>,
) -> Result<()> {
    let x = ctx.xact;
    let relid = tab.relid;
    let rels = match tab.cur.rel(relid).map(|r| r.relkind) {
        Some(b'r' | b'p') if tab.recurse && w.recurses() => tab.cur.find_all_inheritors(relid),
        _ => vec![relid],
    };
    for rel in rels {
        let r = tab.cur.rel(rel).unwrap().clone();
        let relname = r.relname.clone();
        let is_index = matches!(r.relkind, b'i' | b'I');
        let (col, num) = match &w {
            ColOpt::Statistics { col, num, .. } => (*col, *num),
            ColOpt::Storage(col, _) | ColOpt::Compression(col, _) => (Some(*col), 0),
        };
        if matches!(w, ColOpt::Statistics { .. }) && !is_index && col.is_none() {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot refer to non-index column by number"
            ));
        }
        let (stat, storage, compression);
        stat = match &w {
            ColOpt::Statistics { target, .. } => Some(match target {
                Some(t) if *t != -1 => {
                    if *t < 0 {
                        return Err(error!(
                            sqlstate::INVALID_PARAMETER_VALUE,
                            "statistics target %d is too low", *t as i32
                        ));
                    }
                    let mut t = *t;
                    if t > 10000 {
                        t = 10000;
                        notices.push(report!(
                            Warning,
                            sqlstate::INVALID_PARAMETER_VALUE,
                            "lowering statistics target to %d",
                            t as i32
                        ));
                    }
                    Some(t as i16)
                }
                _ => None,
            }),
            _ => None,
        };
        // The column.
        let att = match col {
            Some(c) => (tab.cur.attributes(rel).iter())
                .find(|a| a.attname == c && !a.attisdropped)
                .ok_or_else(|| no_column(c, &relname))?
                .clone(),
            None => (tab.cur.attributes(rel).iter())
                .find(|a| a.attnum == num && !a.attisdropped)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_COLUMN,
                        "column number %d of relation \"%s\" does not exist", num as i32, &relname
                    )
                })?
                .clone(),
        };
        if att.attnum <= 0 {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot alter system column \"%s\"",
                col.unwrap_or_default()
            ));
        }
        if is_index && matches!(w, ColOpt::Statistics { .. }) {
            let ind = tab.cur.index(rel).unwrap();
            if att.attnum > ind.indnkeyatts {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot alter statistics on included column \"%s\" of index \"%s\"",
                    &att.attname,
                    &relname
                ));
            } else if ind.indkey[att.attnum as usize - 1] != 0 {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot alter statistics on non-expression column \"%s\" of index \"%s\"",
                    &att.attname,
                    &relname
                )
                .hint("Alter statistics on table column instead.", vec![]));
            }
        }
        match &w {
            ColOpt::Storage(_, s) => {
                let c = attribute_storage(&tab.cur, cx.sp, att.atttypid, s)?;
                storage = Some(c);
                compression = None;
            }
            ColOpt::Compression(_, m) => {
                let c = attribute_compression(&tab.cur, cx.sp, att.atttypid, m)?;
                compression = Some(c);
                storage = None;
            }
            _ => {
                storage = None;
                compression = None;
            }
        }
        tab.cur = tab
            .cur
            .set_attribute_options(x, rel, att.attnum, stat, storage, compression)?;
        x.command_counter_increment()?;
        // The same for the simple index columns on it.
        if storage.is_some() || compression.is_some() {
            let ixs: Vec<_> = (tab.cur.indexes_of(rel))
                .filter_map(|i| {
                    (i.indkey.iter().position(|&k| k == att.attnum))
                        .map(|p| (i.indexrelid, p as i16 + 1))
                })
                .collect();
            for (ix, ixatt) in ixs {
                tab.cur =
                    tab.cur
                        .set_attribute_options(x, ix, ixatt, None, storage, compression)?;
                x.command_counter_increment()?;
            }
        }
    }
    Ok(())
}

/// A column option subcommand.
pub(super) enum ColOpt<'a> {
    Statistics {
        col: Option<&'a str>,
        num: i16,
        target: Option<i64>,
    },
    Storage(&'a str, &'a str),
    Compression(&'a str, &'a str),
}

impl ColOpt<'_> {
    /// SET COMPRESSION never recurses.
    fn recurses(&self) -> bool {
        !matches!(self, ColOpt::Compression(..))
    }
}

/// `ATExecReplicaIdentity`.
pub(super) fn replica_identity(
    ctx: &QueryCtx,
    tab: &mut Altered,
    stmt: &ast::ReplicaIdentityStmt,
) -> Result<()> {
    let relid = tab.relid;
    let x = ctx.xact;
    let rel = tab.cur.rel(relid).unwrap().clone();
    if stmt.identity_type != ast::REPLICA_IDENTITY_INDEX {
        tab.cur = tab
            .cur
            .set_replica_identity(x, relid, stmt.identity_type, 0)?;
        return Ok(());
    }
    let name = stmt.name.as_deref().unwrap_or_default();
    let Some(ixrel) = tab.cur.rel_by_name(name, rel.relnamespace).cloned() else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "index \"%s\" for table \"%s\" does not exist", name, &rel.relname
        ));
    };
    let ind = match tab.cur.index(ixrel.oid) {
        Some(i) if i.indrelid == relid => i.clone(),
        _ => {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not an index for table \"%s\"", &ixrel.relname, &rel.relname
            ));
        }
    };
    if !ind.indisunique {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot use non-unique index \"%s\" as replica identity", &ixrel.relname
        ));
    }
    if !ind.indimmediate {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot use non-immediate index \"%s\" as replica identity", &ixrel.relname
        ));
    }
    if ind.indexprs.is_some() {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot use expression index \"%s\" as replica identity", &ixrel.relname
        ));
    }
    if ind.indpred.is_some() {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot use partial index \"%s\" as replica identity", &ixrel.relname
        ));
    }
    for &attno in &ind.indkey[..ind.indnkeyatts as usize] {
        if attno <= 0 {
            return Err(error!(
                sqlstate::INVALID_COLUMN_REFERENCE,
                "index \"%s\" cannot be used as replica identity because column %d is a system column",
                &ixrel.relname,
                attno as i32
            ));
        }
        let att = tab.cur.attribute(relid, attno).unwrap();
        if !att.attnotnull {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "index \"%s\" cannot be used as replica identity because column \"%s\" is nullable",
                &ixrel.relname,
                &att.attname
            ));
        }
        let nn = (tab.cur.constraints_of(relid))
            .find(|c| c.contype == b'n' && c.conkey.as_deref().is_some_and(|k| k == [attno]));
        if let Some(c) = nn
            && !c.convalidated
        {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot use index \"%s\" as replica identity", &ixrel.relname
            )
            .detail(
                "The constraint \"%s\" on column \"%s\" is marked %s.",
                vec![
                    Arg::from(&c.conname),
                    Arg::from(&att.attname),
                    Arg::from("NOT VALID"),
                ],
            )
            .hint(
                "You might need to validate it using %s.",
                vec![Arg::from("ALTER TABLE ... VALIDATE CONSTRAINT")],
            ));
        }
    }
    tab.cur = tab
        .cur
        .set_replica_identity(x, relid, stmt.identity_type, ind.indexrelid)?;
    Ok(())
}

/// `ATExecClusterOn` (`name`) / `ATExecDropCluster`.
pub(super) fn cluster_on(ctx: &QueryCtx, tab: &mut Altered, name: Option<&str>) -> Result<()> {
    let relid = tab.relid;
    let rel = tab.cur.rel(relid).unwrap().clone();
    let mut index = 0;
    if let Some(name) = name {
        let Some(ixrel) = tab.cur.rel_by_name(name, rel.relnamespace).cloned() else {
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "index \"%s\" for table \"%s\" does not exist", name, &rel.relname
            ));
        };
        // check_index_is_clusterable
        let ind = match tab.cur.index(ixrel.oid) {
            Some(i) if i.indrelid == relid => i,
            _ => {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not an index for table \"%s\"", &ixrel.relname, &rel.relname
                ));
            }
        };
        if ind.indpred.is_some() {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot cluster on partial index \"%s\"", &ixrel.relname
            ));
        }
        if !ind.indisvalid {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot cluster on invalid index \"%s\"", &ixrel.relname
            ));
        }
        // check_index_is_clusterable's index_open(.., lockmode)
        crate::lockcmds::lock_rel(ctx, ixrel.oid, tab.lockmode)?;
        index = ixrel.oid;
    }
    tab.cur = tab.cur.set_index_clustered(ctx.xact, relid, index)?;
    Ok(())
}

// --- ALTER CONSTRAINT ---

/// The four triggers of a foreign key that follow its deferrability.
const DEFERRABLE_TRIGGERS: [&str; 4] = [
    "RI_FKey_noaction_del",
    "RI_FKey_noaction_upd",
    "RI_FKey_check_ins",
    "RI_FKey_check_upd",
];

/// `ATExecAlterConstraint`.
pub(super) fn alter_constraint(
    cx: &Cx,
    ctx: &QueryCtx,
    tab: &mut Altered,
    c: &ast::ATAlterConstraint,
    notices: &mut Vec<PgError>,
) -> Result<()> {
    let relid = tab.relid;
    let rel = tab.cur.rel(relid).unwrap().clone();
    if rel.relkind == b'p' && !tab.recurse {
        return Err(error!(
            sqlstate::INVALID_TABLE_DEFINITION,
            "constraint must be altered in child tables too"
        )
        .hint("Do not specify the ONLY keyword.", vec![]));
    }
    let Some(con) = (tab.cur.constraints_of(relid))
        .find(|k| k.conname == c.conname && k.contypid == 0)
        .cloned()
    else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "constraint \"%s\" of relation \"%s\" does not exist", &c.conname, &rel.relname
        ));
    };
    if c.alter_deferrability && con.contype != b'f' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "constraint \"%s\" of relation \"%s\" is not a foreign key constraint",
            &c.conname,
            &rel.relname
        ));
    }
    if c.alter_enforceability && !matches!(con.contype, b'f' | b'c') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot alter enforceability of constraint \"%s\" of relation \"%s\"",
            &c.conname,
            &rel.relname
        )
        .hint(
            "Only foreign key and check constraints can change enforceability.",
            vec![],
        ));
    }
    if c.alter_inheritability && con.contype != b'n' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "constraint \"%s\" of relation \"%s\" is not a not-null constraint",
            &c.conname,
            &rel.relname
        ));
    }
    if c.alter_inheritability && c.noinherit && rel.relkind == b'p' {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "not-null constraint \"%s\" on partitioned table \"%s\" cannot be NO INHERIT",
            &c.conname,
            &rel.relname
        ));
    }
    if c.alter_inheritability && c.noinherit && con.coninhcount > 0 {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot alter inherited constraint \"%s\" on relation \"%s\"",
            &con.conname,
            &rel.relname
        ));
    }
    if con.conparentid != 0 {
        // The topmost constraint.
        let mut top = tab.cur.constraint(con.conparentid);
        while let Some(t) = top {
            match tab.cur.constraint(t.conparentid) {
                Some(next) if t.conparentid != 0 => top = Some(next),
                _ => break,
            }
        }
        let mut e = error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot alter constraint \"%s\" on relation \"%s\"", &c.conname, &rel.relname
        );
        if let Some(t) = top
            && let Some(tr) = tab.cur.rel(t.conrelid)
        {
            e = e.detail(
                "Constraint \"%s\" is derived from constraint \"%s\" of relation \"%s\".",
                vec![
                    Arg::from(&c.conname),
                    Arg::from(&t.conname),
                    Arg::from(&tr.relname),
                ],
            );
        }
        return Err(e.hint(
            "You may alter the constraint it derives from instead.",
            vec![],
        ));
    }
    if c.alter_enforceability {
        match con.contype {
            b'f' => fk_enforceability(ctx, tab, &con, c.is_enforced)?,
            _ => check_enforceability(ctx, tab, &con, c.is_enforced, false, &[])?,
        }
    }
    // ATExecAlterConstraint: enforceability and deferrability can change together
    if c.alter_deferrability
        && (con.condeferrable != c.deferrable || con.condeferred != c.initdeferred)
    {
        let x = ctx.xact;
        // AlterConstrDeferrabilityRecurse: the partitions' copies too
        for k in tab.cur.fk_and_copies(con.oid) {
            tab.cur = tab.cur.alter_constraint_entry(
                x,
                k,
                ConstraintChange {
                    deferrable: Some((c.deferrable, c.initdeferred)),
                    ..Default::default()
                },
            )?;
            x.command_counter_increment()?;
            tab.cur = tab.cur.set_fk_triggers_deferrable(
                x,
                k,
                &DEFERRABLE_TRIGGERS,
                c.deferrable,
                c.initdeferred,
            )?;
            x.command_counter_increment()?;
        }
    }
    if c.alter_inheritability {
        constraint_inheritability(cx, ctx, tab, &con, c.noinherit, notices)?;
    }
    Ok(())
}

/// `ATExecAlterFKConstrEnforceability` (no partitioned tables).
fn fk_enforceability(
    ctx: &QueryCtx,
    tab: &mut Altered,
    con: &catalog::PgConstraint,
    enforced: bool,
) -> Result<()> {
    fk_enforceability_rec(
        ctx,
        tab,
        con,
        enforced,
        (con.conrelid, con.confrelid),
        [0; 4],
    )
}

/// `ATExecAlterFKConstrEnforceability` + `AlterFKConstrEnforceabilityRecurse`:
/// `top` is the top constraint's (referencing, referenced) table,
/// `parents` the triggers made for the parent copy (delete, update,
/// insert, update).
fn fk_enforceability_rec(
    ctx: &QueryCtx,
    tab: &mut Altered,
    con: &catalog::PgConstraint,
    enforced: bool,
    top: (Oid, Oid),
    parents: [Oid; 4],
) -> Result<()> {
    let x = ctx.xact;
    let changed = con.conenforced != enforced;
    let part = |r: Oid| tab.cur.rel(r).is_some_and(|r| r.relkind == b'p');
    let recurse = part(con.conrelid) || part(con.confrelid);
    let kids: Vec<catalog::PgConstraint> = (tab.cur.rows.constraint.iter())
        .filter(|k| k.conparentid == con.oid)
        .cloned()
        .collect();
    if changed {
        // the referenced table's triggers come or go: CreateTrigger's
        // ShareRowExclusiveLock (so its writers can't slip past the
        // validation), RemoveTriggerById's AccessExclusiveLock
        let mode = match enforced {
            true => storage::lmgr::SHARE_ROW_EXCLUSIVE,
            false => storage::lmgr::ACCESS_EXCLUSIVE,
        };
        crate::lockcmds::lock_rel(ctx, con.confrelid, mode)?;
        tab.cur = tab.cur.alter_constraint_entry(
            x,
            con.oid,
            ConstraintChange {
                enforced: Some(enforced),
                ..Default::default()
            },
        )?;
        x.command_counter_increment()?;
    }
    if !enforced {
        if recurse {
            for k in &kids {
                fk_enforceability_rec(ctx, tab, k, false, top, [0; 4])?;
            }
        }
        tab.cur = tab.cur.drop_constraint_triggers(x, con.oid)?;
        x.command_counter_increment()?;
    } else if changed {
        let fk = catalog::NewForeignKey {
            enforced: true,
            validated: true,
            ..catalog::NewForeignKey::from_row(con)
        };
        let mut made = [0; 4];
        if con.conrelid == top.0 {
            let ((d, u), next) =
                tab.cur
                    .create_fk_action_triggers(x, &fk, con.oid, (parents[0], parents[1]))?;
            (made[0], made[1], tab.cur) = (d, u, next);
        }
        if con.confrelid == top.1 {
            let ((i, u), next) =
                tab.cur
                    .create_fk_check_triggers(x, &fk, con.oid, (parents[2], parents[3]))?;
            (made[2], made[3], tab.cur) = (i, u, next);
            if tab.cur.rel(con.conrelid).is_some_and(|r| r.relkind == b'r') {
                tab.verify_fks.push(con.oid);
            }
        }
        x.command_counter_increment()?;
        if recurse {
            for k in &kids {
                fk_enforceability_rec(ctx, tab, k, true, top, made)?;
            }
        }
    }
    Ok(())
}

/// `ATCheckCheckConstrHasEnforcedParent`: a parent with a matching
/// enforced constraint that stays enforced (not in `changing`, or itself
/// kept enforced by another such parent).
fn has_enforced_parent(
    cat: &CatalogSnapshot,
    con: &catalog::PgConstraint,
    changing: &[Oid],
) -> Option<Oid> {
    if con.coninhcount <= 0 {
        return None;
    }
    let part = cat.rel(con.conrelid).is_some_and(|r| r.relispartition);
    cat.inheritance_parents(con.conrelid)
        .into_iter()
        .find(|&p| {
            cat.constraints_of(p).any(|k| {
                k.conname == con.conname
                    && k.contypid == 0
                    && k.contype == b'c'
                    && !k.connoinherit
                    && k.conenforced
                    && (part
                        || !changing.contains(&k.oid)
                        || has_enforced_parent(cat, k, changing).is_some())
            })
        })
}

/// `ATExecAlterCheckConstrEnforceability`; `changing`: the constraints
/// this command is changing to NOT ENFORCED (empty when not recursing).
fn check_enforceability(
    ctx: &QueryCtx,
    tab: &mut Altered,
    con: &catalog::PgConstraint,
    enforced: bool,
    recursing: bool,
    changing: &[Oid],
) -> Result<()> {
    let x = ctx.xact;
    let rel = tab.cur.rel(con.conrelid).unwrap().clone();
    let mut target = enforced;
    // A parent that stays ENFORCED keeps the child ENFORCED.
    if !enforced && (!recursing || !rel.relispartition) && con.coninhcount > 0 {
        let parent = has_enforced_parent(&tab.cur, con, changing);
        if let Some(p) = parent {
            if !recursing {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "cannot mark inherited constraint \"%s\" as %s", &con.conname, "NOT ENFORCED"
                )
                .detail(
                    "The matching constraint on parent table \"%s\" is %s.",
                    vec![
                        Arg::from(&tab.cur.rel(p).unwrap().relname),
                        Arg::from("ENFORCED"),
                    ],
                ));
            }
            target = true;
        }
    }
    if recursing && enforced && con.conenforced && !con.convalidated {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "constraint \"%s\" conflicts with NOT VALID constraint on child table \"%s\"",
            &con.conname,
            &rel.relname
        )
        .hint(
            "You may need to use %s on table \"%s\" first.",
            vec![
                Arg::from("ALTER TABLE ... VALIDATE CONSTRAINT"),
                Arg::from(&rel.relname),
            ],
        ));
    }
    let changed = con.conenforced != target;
    if changed {
        tab.cur = tab.cur.alter_constraint_entry(
            x,
            con.oid,
            ConstraintChange {
                enforced: Some(target),
                ..Default::default()
            },
        )?;
        x.command_counter_increment()?;
    }
    if (!enforced || changed) && !recursing && !con.connoinherit {
        let kids: Vec<Oid> = tab.cur.find_all_inheritors(con.conrelid);
        let mut changing = changing.to_vec();
        let mut kid_cons = Vec::new();
        for &k in kids.iter().filter(|&&k| k != con.conrelid) {
            if !tab.recurse {
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "constraint must be altered on child tables too"
                )
                .hint("Do not specify the ONLY keyword.", vec![]));
            }
            let kc = (tab.cur.constraints_of(k))
                .find(|c| c.conname == con.conname && c.contypid == 0)
                .cloned();
            if let Some(kc) = kc {
                if !enforced {
                    changing.push(kc.oid);
                }
                kid_cons.push(kc);
            }
        }
        if !enforced {
            changing.push(con.oid);
        }
        for kc in kid_cons {
            let cur = tab.cur.constraint(kc.oid).unwrap().clone();
            check_enforceability(ctx, tab, &cur, enforced, true, &changing)?;
        }
    }
    // Phase 3 checks the rows against it.
    if rel.relkind == b'r' && !con.conenforced && target {
        let expr = string_to_node(con.conbin.as_deref().unwrap_or_default())?;
        tab.verify.push((con.conrelid, con.conname.clone(), expr));
    }
    Ok(())
}

/// `ATExecAlterConstrInheritability` (a NOT NULL constraint): the
/// children's copies become local (NO INHERIT) or get the constraint
/// (INHERIT, `ATExecSetNotNull` recursing).
fn constraint_inheritability(
    cx: &Cx,
    ctx: &QueryCtx,
    tab: &mut Altered,
    con: &catalog::PgConstraint,
    noinherit: bool,
    notices: &mut Vec<PgError>,
) -> Result<()> {
    if noinherit == con.connoinherit {
        return Ok(());
    }
    let x = ctx.xact;
    tab.cur = tab.cur.alter_constraint_entry(
        x,
        con.oid,
        ConstraintChange {
            noinherit: Some(noinherit),
            ..Default::default()
        },
    )?;
    x.command_counter_increment()?;
    let attnum = con
        .conkey
        .as_ref()
        .and_then(|k| k.first())
        .copied()
        .unwrap_or(0);
    let col = tab
        .cur
        .attribute(con.conrelid, attnum)
        .map_or(String::new(), |a| a.attname.clone());
    for child in tab.cur.inheritance_children(con.conrelid) {
        if noinherit {
            let Some(cc) = (tab.cur.attribute_by_name(child, &col))
                .and_then(|a| tab.cur.not_null_constraint(child, a.attnum))
                .cloned()
            else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for not-null constraint on column \"%s\" of relation %u",
                    &col,
                    child
                ));
            };
            tab.cur = tab.cur.set_constraint_state(
                x,
                cc.oid,
                (true, cc.coninhcount - 1, cc.connoinherit),
                false,
            )?;
        } else {
            let cmd = super::not_null_cmd(&con.conname, &col, true);
            tab.cur = recurse_child(cx, ctx, &tab.cur, child, cmd, notices)?;
        }
        x.command_counter_increment()?;
    }
    Ok(())
}

// --- OF type, NOT OF ---

/// `check_of_type`: `typid` must be a stand-alone composite type.
pub(crate) fn check_of_type(cx: &Cx, cat: &catalog::CatalogSnapshot, typid: Oid) -> Result<()> {
    let typ = cat.typ(typid).unwrap();
    let be = crate::analyze::format_type_be(cat, cx.sp, typid);
    if typ.typtype != b'c' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "type %s is not a composite type", be
        ));
    }
    if cat.rel(typ.typrelid).is_none_or(|r| r.relkind != b'c') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "type %s is the row type of another table", be
        )
        .detail(
            "A typed table must use a stand-alone composite type created with CREATE TYPE.",
            vec![],
        ));
    }
    Ok(())
}

/// `ATExecAddOf`.
pub(super) fn add_of(cx: &Cx, ctx: &QueryCtx, tab: &mut Altered, tn: &ast::TypeName) -> Result<()> {
    let relid = tab.relid;
    let cat = &tab.cur;
    let rel = cat.rel(relid).unwrap().clone();
    let names: Vec<&str> = tn.names.iter().map(String::as_str).collect();
    let typid = cat.typename_type_id(cx.sp, &names, false)?;
    let typ = cat.typ(typid).unwrap().clone();
    let be = |t: Oid| crate::analyze::format_type_be(cat, cx.sp, t);
    check_of_type(cx, cat, typid)?;
    if !ctx.superuser && !cat.object_aclcheck(1247, typid, ctx.role, catalog::ACL_USAGE) {
        return Err(crate::aclchk::aclcheck_error(ObjectType::Type, &be(typid)));
    }
    if !cat.inheritance_parents(relid).is_empty() {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "typed tables cannot inherit"
        ));
    }
    // The columns must match, in order (attnotnull need not).
    let live = |r: Oid| -> Vec<catalog::PgAttribute> {
        (cat.attributes(r).iter())
            .filter(|a| a.attnum > 0 && !a.attisdropped)
            .cloned()
            .collect()
    };
    let (tcols, rcols) = (live(typ.typrelid), live(relid));
    for (i, t) in tcols.iter().enumerate() {
        let Some(c) = rcols.get(i) else {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "table is missing column \"%s\"", &t.attname
            ));
        };
        if c.attname != t.attname {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "table has column \"%s\" where type requires \"%s\"", &c.attname, &t.attname
            ));
        }
        if c.atttypid != t.atttypid
            || c.atttypmod != t.atttypmod
            || c.attcollation != t.attcollation
        {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "table \"%s\" has different type for column \"%s\"", &rel.relname, &t.attname
            ));
        }
    }
    if let Some(c) = rcols.get(tcols.len()) {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "table has extra column \"%s\"", &c.attname
        ));
    }
    tab.cur = tab.cur.set_reloftype(ctx.xact, relid, typid)?;
    Ok(())
}

/// `ATExecDropOf`.
pub(super) fn drop_of(ctx: &QueryCtx, tab: &mut Altered) -> Result<()> {
    let rel = tab.cur.rel(tab.relid).unwrap();
    if rel.reloftype == 0 {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not a typed table", &rel.relname
        ));
    }
    tab.cur = tab.cur.set_reloftype(ctx.xact, tab.relid, 0)?;
    Ok(())
}

// --- SET ACCESS METHOD, SET TABLESPACE, SET LOGGED / UNLOGGED ---

/// `ATPrepSetAccessMethod`: the new `relam` (DEFAULT on a partitioned table: 0).
pub(super) fn prep_access_method(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    rel: &catalog::PgClass,
    amname: Option<&str>,
) -> Result<Oid> {
    match amname {
        Some(n) => crate::utility::table_am_oid(cat, n),
        None if rel.relkind == b'p' => Ok(0),
        None => {
            let d = ctx.guc.guc().str("default_table_access_method").to_string();
            crate::utility::table_am_oid(cat, &d)
        }
    }
}

/// `ATPrepSetTableSpace`: the tablespace (0: the database's default).
pub(super) fn prep_tablespace(cx: &Cx, ctx: &QueryCtx, name: &str) -> Result<Oid> {
    crate::utility::relation_tablespace(cx, ctx, Some(name), b'p')
}

/// `ATExecSetTableSpace` / `ATExecSetTableSpaceNoStorage`
/// (`CheckRelationTableSpaceMove` first).
pub(super) fn set_tablespace(ctx: &QueryCtx, tab: &mut Altered, spc: Oid) -> Result<()> {
    let relid = tab.relid;
    let rel = tab.cur.rel(relid).unwrap().clone();
    if spc == rel.reltablespace {
        return Ok(());
    }
    if rel.relfilenode == 0 && !matches!(rel.relkind, b'p' | b'I') {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot move system relation \"%s\"", &rel.relname
        ));
    }
    if spc == storage::smgr::GLOBAL_TABLESPACE {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "only shared relations can be placed in pg_global tablespace"
        ));
    }
    if others_temp(&tab.cur, ctx, relid) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot move temporary tables of other sessions"
        ));
    }
    tab.cur = tab.cur.set_tablespace(ctx.xact, relid, spc)?;
    Ok(())
}

/// `ATPrepChangePersistence`: `None` when there is nothing to do.
pub(super) fn prep_persistence(
    cat: &CatalogSnapshot,
    rel: &catalog::PgClass,
    relid: Oid,
    to_logged: bool,
) -> Result<Option<u8>> {
    let schema = cat.namespace(rel.relnamespace).map(|n| n.nspname.clone());
    match rel.relpersistence {
        b't' => {
            let mut e = error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "cannot change logged status of table \"%s\" because it is temporary", &rel.relname
            );
            e.schema = schema;
            e.table = Some(rel.relname.clone());
            return Err(e);
        }
        b'p' if to_logged => return Ok(None),
        b'u' if !to_logged => return Ok(None),
        _ => {}
    }
    // Permanent tables cannot reference unlogged ones.
    for con in cat.rows.constraint.iter().filter(|c| {
        c.contype == b'f'
            && if to_logged {
                c.conrelid == relid
            } else {
                c.confrelid == relid
            }
    }) {
        let other = if to_logged {
            con.confrelid
        } else {
            con.conrelid
        };
        if other == relid {
            continue;
        }
        let Some(o) = cat.rel(other) else { continue };
        if (o.relpersistence == b'p') == to_logged {
            continue;
        }
        let mut e = if to_logged {
            error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "could not change table \"%s\" to logged because it references unlogged table \"%s\"",
                &rel.relname,
                &o.relname
            )
        } else {
            error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "could not change table \"%s\" to unlogged because it references logged table \"%s\"",
                &rel.relname,
                &o.relname
            )
        };
        e.schema = schema;
        e.table = Some(rel.relname.clone());
        e.constraint = Some(con.conname.clone());
        return Err(e);
    }
    Ok(Some(if to_logged { b'p' } else { b'u' }))
}

/// The catalog side of SET LOGGED / SET UNLOGGED; phase 3 rewrites the
/// table and its indexes into new files of that persistence.
pub(super) fn set_persistence(ctx: &QueryCtx, tab: &mut Altered, persistence: u8) -> Result<()> {
    // UNLOGGED tables can neither be published nor be named in an EXCEPT clause
    if persistence == b'u'
        && tab
            .cur
            .rows
            .publication_rel
            .iter()
            .any(|r| r.prrelid == tab.relid)
    {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot change table \"%s\" to unlogged because it is referenced by a publication",
            tab.cur.rel(tab.relid).map_or("", |r| r.relname.as_str())
        )
        .detail(
            "Unlogged relations cannot be published or excluded via an EXCEPT clause.",
            vec![],
        )
        .hint(
            "Drop the table from the publication, or remove it from the publication's EXCEPT clause, first.",
            vec![],
        ));
    }
    tab.cur = tab.cur.set_persistence(ctx.xact, tab.relid, persistence)?;
    tab.rewrite = true;
    tab.rewrite_reason |= 1;
    Ok(())
}
