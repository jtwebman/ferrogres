//! ALTER COLUMN TYPE: the indexes and constraints using a changed column
//! are dropped and made again from their definitions (tablecmds.c
//! `RememberAllDependentForRebuilding`, `RememberConstraintForRebuilding`,
//! `RememberIndexForRebuilding`, `ATPostAlterTypeCleanup`,
//! `ATPostAlterTypeParse`, `TryReuseIndex`; indexcmds.c
//! `CheckIndexCompatible`).

use super::*;
use crate::ruleutils::{Pretty, get_constraintdef, get_indexdef_string};
use errors::Arg;
use storage::RelFileLocator;

const PG_CLASS: Oid = 1259;
const PG_CONSTRAINT: Oid = 2606;

/// What ALTER TYPE remembered (`AlteredTableInfo.changedConstraintOids`,
/// `changedIndexOids`, ...): oids with their definitions as of before the
/// first type change.
#[derive(Default)]
pub(super) struct Remembered {
    cons: Vec<(Oid, String)>,
    indexes: Vec<(Oid, String)>,
    replica_identity: Option<String>,
    cluster_on: Option<String>,
}

/// The old index a re-made one may take the file of (`TryReuseIndex`).
pub(super) struct OldIndex {
    index: catalog::PgIndex,
    atttypids: Vec<Oid>,
    attoptions: Vec<Option<Vec<String>>>,
    exclop: Option<Vec<Oid>>,
    locator: RelFileLocator,
}

/// A re-add work item (`AT_ReAddIndex`, `AT_ReAddConstraint`, and the
/// replica identity / CLUSTER ON markings).
pub(super) enum ReAdd {
    Index {
        /// The indexed table.
        relid: Oid,
        stmt: ast::IndexStmt,
        old: Option<OldIndex>,
        comment: Option<String>,
        con_comment: Option<String>,
    },
    Check {
        con: ast::Constraint,
        comment: Option<String>,
    },
    /// A CHECK of a domain over the composite type (`AT_ReAddDomainConstraint`).
    DomainCheck {
        domain: Oid,
        con: ast::Constraint,
        comment: Option<String>,
    },
    ForeignKey {
        relid: Oid,
        con: ast::Constraint,
        comment: Option<String>,
    },
    ReplicaIdentity(String),
    ClusterOn(String),
}

fn plain() -> Pretty {
    Pretty {
        paren: false,
        indent: false,
        schema: false,
    }
}

/// `RememberAllDependentForRebuilding` for ALTER TYPE of `attnum`.
pub(super) fn remember(
    cx: &Cx,
    ctx: &QueryCtx,
    tab: &mut Altered,
    attnum: i16,
    col: &str,
) -> Result<()> {
    let cur = copy(&tab.cur);
    let cx = cx.with_cat(&cur);
    let io = ddl_io(&cur, ctx);
    for (class, objid, _) in cur.column_dependents(ctx.xact, tab.relid, attnum)? {
        // A CHECK of another table using this table's column (through
        // `(col).field` on a stored row type): stock re-adds it in that
        // table's own queue entry; we only get as far as refusing when the
        // row type is stored somewhere.
        // ponytail: rebuilding other tables' CHECKs isn't done (indexes are).
        let owner = match class {
            PG_CONSTRAINT => cur
                .constraint(objid)
                .filter(|c| c.contype != b'f' && c.contypid == 0)
                .map(|c| c.conrelid),
            _ => None,
        };
        if owner.is_some_and(|o| o != tab.relid) {
            let reltype = cur.rel(tab.relid).map_or(0, |r| r.reltype);
            crate::typealter::find_composite_type_dependencies(&cx, ctx, reltype, tab.relid)?;
            return Err(crate::analyze::not_supported(
                "ALTER COLUMN TYPE under a CHECK constraint of another table",
            ));
        }
        let depends = || {
            vec![
                Arg::Msg(crate::typecmds::describe(&cx, (class, objid, 0))),
                Arg::from(col),
            ]
        };
        match class {
            PG_CLASS => match cur.rel(objid).map(|r| r.relkind) {
                Some(b'i' | b'I') => remember_index(&io, &mut tab.rebuild, objid)?,
                Some(b'S') => {}
                _ => {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "unexpected object depending on column: %s",
                        Arg::Msg(crate::typecmds::describe(&cx, (class, objid, 0)))
                    ));
                }
            },
            PG_CONSTRAINT => remember_constraint(&io, &mut tab.rebuild, objid)?,
            1255 => {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot alter type of a column used by a function or procedure"
                )
                .detail("%s depends on column \"%s\".", depends()));
            }
            2618 => {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot alter type of a column used by a view or rule"
                )
                .detail("%s depends on column \"%s\".", depends()));
            }
            2620 => {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot alter type of a column used in a trigger definition"
                )
                .detail("%s depends on column \"%s\".", depends()));
            }
            3256 => {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot alter type of a column used in a policy definition"
                )
                .detail("%s depends on column \"%s\".", depends()));
            }
            // the default, generated columns, statistics objects and
            // publication WHERE clauses are the caller's
            _ => {}
        }
    }
    Ok(())
}

/// `RememberConstraintForRebuilding` (NOT NULL constraints are re-added by
/// name by the caller).
fn remember_constraint(io: &IoCx, rem: &mut Remembered, conoid: Oid) -> Result<()> {
    let cat = io.cat;
    if rem.cons.iter().any(|c| c.0 == conoid) {
        return Ok(());
    }
    let Some(con) = cat.constraint(conoid) else {
        return Ok(());
    };
    if con.contype == b'n' {
        return Ok(());
    }
    // a domain's constraint is re-made from its bare definition
    let def = get_constraintdef(io, conoid, con.contypid == 0, plain())?.unwrap_or_default();
    rem.cons.push((conoid, def));
    if matches!(con.contype, b'p' | b'u' | b'x') && con.conindid != 0 {
        remember_markings(cat, rem, con.conindid);
    }
    Ok(())
}

/// `RememberIndexForRebuilding`: an index of a constraint is the
/// constraint's.
fn remember_index(io: &IoCx, rem: &mut Remembered, indoid: Oid) -> Result<()> {
    let cat = io.cat;
    if rem.indexes.iter().any(|i| i.0 == indoid) {
        return Ok(());
    }
    if let Some(c) = (cat.rows.constraint.iter())
        .find(|c| c.conindid == indoid && matches!(c.contype, b'p' | b'u' | b'x'))
    {
        return remember_constraint(io, rem, c.oid);
    }
    let def = get_indexdef_string(io, indoid)?.unwrap_or_default();
    rem.indexes.push((indoid, def));
    remember_markings(cat, rem, indoid);
    Ok(())
}

/// `RememberReplicaIdentityForRebuilding`, `RememberClusterOnForRebuilding`.
fn remember_markings(cat: &CatalogSnapshot, rem: &mut Remembered, indoid: Oid) {
    let (Some(i), Some(r)) = (cat.index(indoid), cat.rel(indoid)) else {
        return;
    };
    if i.indisreplident {
        rem.replica_identity = Some(r.relname.clone());
    }
    if i.indisclustered {
        rem.cluster_on = Some(r.relname.clone());
    }
}

fn old_index(cat: &CatalogSnapshot, ctx: &QueryCtx, indoid: Oid) -> Result<Option<OldIndex>> {
    let (Some(index), Some(rel)) = (cat.index(indoid), cat.rel(indoid)) else {
        return Ok(None);
    };
    if rel.relkind != b'i' {
        return Ok(None);
    }
    let cols = cat.columns(indoid);
    Ok(Some(OldIndex {
        index: index.clone(),
        atttypids: cols.iter().map(|a| a.atttypid).collect(),
        attoptions: cols.iter().map(|a| a.attoptions.clone()).collect(),
        exclop: (cat.rows.constraint.iter())
            .find(|c| c.conindid == indoid && c.contype == b'x')
            .and_then(|c| c.conexclop.clone()),
        locator: cat.locator(ctx.xact.cluster(), indoid)?,
    }))
}

/// The TABLESPACE clause `pg_get_indexdef_string` and
/// `pg_get_constraintdef_command` print (none for the database default).
fn index_tablespace(cat: &CatalogSnapshot, ctx: &QueryCtx, ix: Oid) -> Result<Option<String>> {
    match cat.rel(ix).map_or(0, |r| r.reltablespace) {
        0 => Ok(None),
        spc => cat.tablespace_name(ctx.xact, spc),
    }
}

fn parse_one(def: &str) -> Result<Stmt> {
    let raws = parser::raw_parser(def, Default::default(), &mut Vec::new())?;
    raws.into_iter()
        .next()
        .map(|r| r.stmt)
        .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "unexpected statement type"))
}

/// `ATPostAlterTypeCleanup`: re-parse the remembered definitions, drop the
/// objects, and return the re-adds for the OLD_INDEX and OLD_CONSTR passes.
pub(super) fn cleanup(
    cx: &Cx,
    ctx: &QueryCtx,
    tab: &mut Altered,
) -> Result<(Vec<ReAdd>, Vec<ReAdd>)> {
    let rem = std::mem::take(&mut tab.rebuild);
    let (mut old_index_pass, mut old_constr_pass) = (Vec::new(), Vec::new());
    if rem.cons.is_empty() && rem.indexes.is_empty() {
        return Ok((old_index_pass, old_constr_pass));
    }
    let x = ctx.xact;
    let cat = copy(&tab.cur);
    let pcx = cx.with_cat(&cat);
    for (oid, def) in &rem.cons {
        let con = cat.constraint(*oid).unwrap().clone();
        // an inherited one comes back with its parent's
        if !con.conislocal {
            continue;
        }
        let comment = cat.get_comment(x, PG_CONSTRAINT, *oid, 0)?;
        if con.contypid != 0 {
            // ATPostAlterTypeParse: ALTER DOMAIN ... ADD CONSTRAINT
            let Stmt::AlterDomain(a) = parse_one(&format!("ALTER DOMAIN d ADD {def}"))? else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unexpected statement type"
                ));
            };
            let Some(Node::Constraint(mut c)) = a.def else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unexpected statement subtype"
                ));
            };
            c.conname = Some(con.conname.clone());
            old_constr_pass.push(ReAdd::DomainCheck {
                domain: con.contypid,
                con: *c,
                comment,
            });
            continue;
        }
        let Stmt::AlterTable(a) = parse_one(def)? else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "unexpected statement type"
            ));
        };
        let Some(Node::Constraint(c)) = a.cmds.into_iter().next().and_then(|c| c.def) else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "unexpected statement subtype"
            ));
        };
        match c.contype {
            ConstrType::Primary | ConstrType::Unique | ConstrType::Exclusion => {
                // ALTER TABLE without ONLY: the partitions get it too
                let rv = ast::RangeVar {
                    inh: true,
                    ..crate::constraints::rangevar_of(&cat, con.conrelid)
                };
                let mut stmt = crate::constraints::index_stmt(&pcx, &c, &rv, None)?;
                stmt.reset_default_tblspc = true;
                stmt.table_space = index_tablespace(&cat, ctx, con.conindid)?;
                old_index_pass.push(ReAdd::Index {
                    relid: con.conrelid,
                    stmt,
                    old: if tab.rewrite {
                        None
                    } else {
                        old_index(&cat, ctx, con.conindid)?
                    },
                    comment: cat.get_comment(x, PG_CLASS, con.conindid, 0)?,
                    con_comment: comment,
                });
            }
            ConstrType::Check => old_constr_pass.push(ReAdd::Check { con: *c, comment }),
            ConstrType::Foreign => old_constr_pass.push(ReAdd::ForeignKey {
                relid: con.conrelid,
                con: *c,
                comment,
            }),
            _ => {}
        }
    }
    for (oid, def) in &rem.indexes {
        // a partition's index comes back with its parent's
        if cat.rel(*oid).is_some_and(|r| r.relispartition) {
            continue;
        }
        let Stmt::Index(mut stmt) = parse_one(def)? else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "unexpected statement type"
            ));
        };
        stmt.reset_default_tblspc = true;
        stmt.table_space = index_tablespace(&cat, ctx, *oid)?;
        let irel = cat.index(*oid).map_or(tab.relid, |i| i.indrelid);
        old_index_pass.push(ReAdd::Index {
            relid: irel,
            stmt: *stmt,
            old: if tab.rewrite || irel != tab.relid {
                None
            } else {
                old_index(&cat, ctx, *oid)?
            },
            comment: cat.get_comment(x, PG_CLASS, *oid, 0)?,
            con_comment: None,
        });
    }
    if let Some(n) = rem.replica_identity {
        old_constr_pass.push(ReAdd::ReplicaIdentity(n));
    }
    if let Some(n) = rem.cluster_on {
        old_constr_pass.push(ReAdd::ClusterOn(n));
    }
    // performMultipleDeletions(DROP_RESTRICT, PERFORM_DELETION_INTERNAL):
    // foreign keys first (they use a unique index), then the others with
    // their indexes, then the plain indexes
    let mut cons: Vec<Oid> = rem.cons.iter().map(|c| c.0).collect();
    cons.sort_by_key(|c| cat.constraint(*c).is_none_or(|k| k.contype != b'f'));
    let mut cur = cat;
    for c in cons {
        if cur.constraint(c).is_some() {
            cur = cur.drop_constraint(x, c)?;
            x.command_counter_increment()?;
        }
    }
    for (ix, _) in &rem.indexes {
        if cur.rel(*ix).is_some() {
            cur = cur.drop_index(x, *ix)?;
            x.command_counter_increment()?;
        }
    }
    tab.cur = cur;
    Ok((old_index_pass, old_constr_pass))
}

/// `CheckIndexCompatible`, comparing the re-made index `new` with what the
/// old one was.
fn compatible(cat: &CatalogSnapshot, new: Oid, old: &OldIndex) -> bool {
    let Some(n) = cat.index(new) else {
        return false;
    };
    let o = &old.index;
    let nk = o.indnkeyatts as usize;
    if o.indexprs.is_some()
        || o.indpred.is_some()
        || !o.indisvalid
        || n.indnkeyatts != o.indnkeyatts
    {
        return false;
    }
    if n.indclass[..nk] != o.indclass[..nk] || n.indcollation[..nk] != o.indcollation[..nk] {
        return false;
    }
    let cols = cat.columns(new);
    for i in 0..nk {
        let poly = cat
            .opclass(n.indclass[i])
            .is_some_and(|c| crate::analyze::is_polymorphic(c.opcintype));
        if poly && cols.get(i).map(|a| a.atttypid) != old.atttypids.get(i).copied() {
            return false;
        }
        if cols.get(i).map(|a| &a.attoptions) != old.attoptions.get(i) {
            return false;
        }
    }
    let exclop = (cat.rows.constraint.iter())
        .find(|c| c.conindid == new && c.contype == b'x')
        .and_then(|c| c.conexclop.clone());
    if exclop != old.exclop {
        return false;
    }
    // ponytail: no polymorphic exclusion operator check (an exact input
    // type match for them).
    true
}

/// One re-add (`ATExecAddIndex` with `is_rebuild`, `ATExecAddConstraint`
/// with `is_readd`).
pub(super) fn exec(
    cx: &Cx,
    ctx: &QueryCtx,
    tab: &mut Altered,
    r: ReAdd,
    notices: &mut Vec<PgError>,
) -> Result<()> {
    let x = ctx.xact;
    let relid = tab.relid;
    match r {
        ReAdd::Index {
            relid: irel,
            stmt,
            old,
            comment,
            con_comment,
        } => {
            let cur = copy(&tab.cur);
            let pcx = cx.with_cat(&cur);
            // skip_build: phase 3 builds it after the rewrite, or it takes
            // the old index's file
            let Some(mut next) = crate::indexcmds::define_index_with(
                &pcx, &stmt, ctx, notices, true, None, false, false,
            )?
            else {
                return Ok(());
            };
            x.command_counter_increment()?;
            let heap = next.rel(irel).unwrap().clone();
            let name = stmt.idxname.as_deref().unwrap_or_default();
            let ix = next
                .rel_by_name(name, heap.relnamespace)
                .map_or(0, |r| r.oid);
            if heap.relkind != b'p' && (!tab.rewrite || irel != relid) {
                next = match &old {
                    Some(o) if compatible(&next, ix, o) => {
                        next.adopt_index_file(x, ix, o.locator)?
                    }
                    _ => crate::indexcmds::build_index(ctx, &next, ix, false, false)?,
                };
                x.command_counter_increment()?;
            }
            if comment.is_some() {
                next.set_comment(x, PG_CLASS, ix, 0, comment.as_deref())?;
            }
            if con_comment.is_some()
                && let Some(c) = next.rows.constraint.iter().find(|c| c.conindid == ix)
            {
                next.set_comment(x, PG_CONSTRAINT, c.oid, 0, con_comment.as_deref())?;
            }
            tab.cur = next;
        }
        ReAdd::Check { con, comment } => {
            let cur = copy(&tab.cur);
            let pcx = cx.with_cat(&cur);
            let mut verify = Vec::new();
            tab.cur = crate::constraints::add_check_rec(
                &pcx,
                ctx,
                &cur,
                relid,
                &con,
                (true, false),
                true,
                &mut verify,
            )?;
            tab.verify.extend(verify);
            set_constraint_comment(ctx, tab, relid, &con, comment)?;
        }
        ReAdd::DomainCheck {
            domain,
            con,
            comment,
        } => {
            let cat = copy(&tab.cur);
            let pcx = cx.with_cat(&cat);
            let t = cat.typ(domain).unwrap().clone();
            let (conbin, next) = crate::domaincmds::add_check(
                &pcx,
                ctx,
                &cat,
                domain,
                (t.typbasetype, t.typtypmod),
                &con,
                &t.typname,
                true,
            )?;
            x.command_counter_increment()?;
            crate::domaincmds::validate_domain(&pcx, &next, ctx, domain, Some(&conbin))?;
            tab.cur = next;
            if let (Some(text), Some(name)) = (comment, &con.conname)
                && let Some(c) = (tab.cur.rows.constraint.iter())
                    .find(|c| c.contypid == domain && &c.conname == name)
            {
                tab.cur
                    .set_comment(x, PG_CONSTRAINT, c.oid, 0, Some(&text))?;
            }
        }
        ReAdd::ForeignKey {
            relid: fkrel,
            con,
            comment,
        } => {
            let cur = copy(&tab.cur);
            let pcx = cx.with_cat(&cur);
            // ponytail: no TryReuseForeignKey, so the rows are always checked
            // again (same outcome, a scan stock skips when neither side is
            // rewritten and the equality operators stay).
            let (next, verify) = crate::fkeys::add_foreign_key(&pcx, ctx, &cur, fkrel, &con, true)?;
            tab.cur = next;
            tab.verify_fks.extend(verify);
            set_constraint_comment(ctx, tab, fkrel, &con, comment)?;
        }
        ReAdd::ReplicaIdentity(name) => {
            let stmt = ast::ReplicaIdentityStmt {
                identity_type: ast::REPLICA_IDENTITY_INDEX,
                name: Some(name),
            };
            altertable::replica_identity(ctx, tab, &stmt)?;
        }
        ReAdd::ClusterOn(name) => altertable::cluster_on(ctx, tab, Some(&name))?,
    }
    Ok(())
}

/// `RebuildConstraintComment`.
fn set_constraint_comment(
    ctx: &QueryCtx,
    tab: &Altered,
    relid: Oid,
    con: &ast::Constraint,
    comment: Option<String>,
) -> Result<()> {
    let (Some(text), Some(name)) = (comment, &con.conname) else {
        return Ok(());
    };
    if let Some(c) = (tab.cur.constraints_of(relid)).find(|c| &c.conname == name && c.contypid == 0)
    {
        tab.cur
            .set_comment(ctx.xact, PG_CONSTRAINT, c.oid, 0, Some(&text))?;
    }
    Ok(())
}
