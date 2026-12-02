//! FOREIGN KEY constraints (tablecmds.c `ATExecAddConstraint`'s
//! CONSTR_FOREIGN case, `ATAddForeignKeyConstraint`,
//! `transformColumnNameList`, `transformFkeyGetPrimaryKey`,
//! `transformFkeyCheckAttrs`, `checkFkeyPermissions`,
//! `validateFkOnDeleteSetColumns`, `validateForeignKeyConstraint`). CREATE
//! TABLE's become ADD CONSTRAINTs after the table and its indexes exist
//! (parse_utilcmd.c `transformFKConstraints`). The rows and RI triggers
//! are written by `catalog`; the triggers run [`crate::ri_triggers`].
//!
//! Not here: partitioned tables, PERIOD (temporal) keys, ALTER CONSTRAINT,
//! keeping a constraint across ALTER COLUMN TYPE (`old_check_ok`).

use crate::QueryCtx;
use crate::analyze::{CoercionContext, Cx, format_type_be, not_supported};
use crate::typecmds::describe;
use catalog::{CatalogSnapshot, MaskHow, NewForeignKey};
use errors::{Arg, Msg, PgError, Result, error, report, sqlstate};
use parser::ast;
use storage::Oid;

const PG_CONSTRAINT: Oid = 2606;
const BTREE_AM: Oid = 403;
const HASH_AM: Oid = 405;
const INDEX_MAX_KEYS: usize = 32;

/// `transformColumnNameList`: `(attnum, type, collation)` per name.
fn columns(cat: &CatalogSnapshot, relid: Oid, names: &[String]) -> Result<Vec<(i16, Oid, Oid)>> {
    let mut out = Vec::new();
    for n in names {
        let Some(a) = cat.attribute_by_name(relid, n).filter(|a| !a.attisdropped) else {
            return Err(error!(
                sqlstate::UNDEFINED_COLUMN,
                "column \"%s\" referenced in foreign key constraint does not exist", n
            ));
        };
        if a.attnum < 0 {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "system columns cannot be used in foreign keys"
            ));
        }
        if out.len() >= INDEX_MAX_KEYS {
            return Err(error!(
                sqlstate::TOO_MANY_COLUMNS,
                "cannot have more than %d keys in a foreign key", INDEX_MAX_KEYS as i32
            ));
        }
        out.push((a.attnum, a.atttypid, a.attcollation));
    }
    Ok(out)
}

/// The table's indexes, by OID (`RelationGetIndexList`).
fn indexes(cat: &CatalogSnapshot, relid: Oid) -> Vec<&catalog::PgIndex> {
    let mut v: Vec<_> = cat.indexes_of(relid).collect();
    v.sort_by_key(|i| i.indexrelid);
    v
}

/// `transformFkeyGetPrimaryKey`: the index, its columns' names and
/// opclasses.
fn primary_key(cat: &CatalogSnapshot, pkrel: Oid) -> Result<(Oid, Vec<String>, Vec<Oid>)> {
    let pkname = &cat.rel(pkrel).unwrap().relname;
    let Some(ind) = indexes(cat, pkrel)
        .into_iter()
        .find(|i| i.indisprimary && i.indisvalid)
    else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "there is no primary key for referenced table \"%s\"", pkname
        ));
    };
    if !ind.indimmediate {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot use a deferrable primary key for referenced table \"%s\"", pkname
        ));
    }
    let n = ind.indnkeyatts as usize;
    let names = (ind.indkey[..n].iter())
        .map(|&k| {
            cat.attribute(pkrel, k)
                .map_or(String::new(), |a| a.attname.clone())
        })
        .collect();
    Ok((ind.indexrelid, names, ind.indclass[..n].to_vec()))
}

/// `transformFkeyCheckAttrs`: a unique index on exactly these columns
/// (in any order); the opclass of each.
fn unique_index(cat: &CatalogSnapshot, pkrel: Oid, attnums: &[i16]) -> Result<(Oid, Vec<Oid>)> {
    let pkname = &cat.rel(pkrel).unwrap().relname;
    for (i, a) in attnums.iter().enumerate() {
        if attnums[i + 1..].contains(a) {
            return Err(error!(
                sqlstate::INVALID_FOREIGN_KEY,
                "foreign key referenced-columns list must not contain duplicates"
            ));
        }
    }
    let mut found_deferrable = false;
    for ind in indexes(cat, pkrel) {
        let n = ind.indnkeyatts as usize;
        if n != attnums.len()
            || !ind.indisunique
            || !ind.indisvalid
            || ind.indpred.is_some()
            || ind.indexprs.is_some()
        {
            continue;
        }
        let opc: Option<Vec<Oid>> = attnums
            .iter()
            .map(|a| {
                ind.indkey[..n]
                    .iter()
                    .position(|k| k == a)
                    .map(|j| ind.indclass[j])
            })
            .collect();
        let Some(opc) = opc else { continue };
        if !ind.indimmediate {
            found_deferrable = true;
            continue;
        }
        return Ok((ind.indexrelid, opc));
    }
    Err(if found_deferrable {
        error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot use a deferrable unique constraint for referenced table \"%s\"", pkname
        )
    } else {
        error!(
            sqlstate::INVALID_FOREIGN_KEY,
            "there is no unique constraint matching given keys for referenced table \"%s\"", pkname
        )
    })
}

/// `get_opfamily_member`.
fn opfamily_member(cat: &CatalogSnapshot, fam: Oid, l: Oid, r: Oid, strategy: i16) -> Oid {
    (cat.rows.amop.iter())
        .find(|a| {
            a.amopfamily == fam
                && a.amoplefttype == l
                && a.amoprighttype == r
                && a.amopstrategy == strategy
        })
        .map_or(0, |a| a.amopopr)
}

/// ALTER TABLE ADD CONSTRAINT ... FOREIGN KEY on `relid` (in `cat`):
/// the catalogs after it, and the constraint if the existing rows must
/// be checked (phase 3).
pub(crate) fn add_foreign_key(
    cx: &Cx,
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    c: &ast::Constraint,
) -> Result<(CatalogSnapshot, Option<Oid>)> {
    let rel = cat.rel(relid).unwrap().clone();
    // ATExecAddConstraint: the name.
    let name = match &c.conname {
        Some(n) => {
            if cat
                .constraints_of(relid)
                .any(|k| k.conname == *n && k.contypid == 0)
            {
                return Err(error!(
                    sqlstate::DUPLICATE_OBJECT,
                    "constraint \"%s\" for relation \"%s\" already exists", n, &rel.relname
                ));
            }
            n.clone()
        }
        None => {
            // ChooseForeignKeyConstraintNameAddition
            let mut add = String::new();
            for n in &c.fk_attrs {
                if !add.is_empty() {
                    add.push('_');
                }
                add.push_str(n);
                if add.len() >= 64 {
                    break;
                }
            }
            cat.choose_constraint_name(&rel.relname, &add, "fkey", rel.relnamespace, &[])
        }
    };
    let pt = c.pktable.as_ref().unwrap();
    let pkrel = cat
        .range_var_get_relid(
            cx.sp,
            pt.catalogname.as_deref(),
            pt.schemaname.as_deref(),
            &pt.relname,
            false,
        )?
        .unwrap();
    let pk = cat.rel(pkrel).unwrap().clone();
    // table_openrv
    if matches!(pk.relkind, b'i' | b'I' | b'c') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot open relation \"%s\"", &pk.relname
        )
        .detail(crate::tablecmds::relkind_detail(pk.relkind), vec![]));
    }
    if !matches!(pk.relkind, b'r' | b'p') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "referenced relation \"%s\" is not a table", &pk.relname
        ));
    }
    if crate::tablecmds::is_system_class(cat, pkrel) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied: \"%s\" is a system catalog", &pk.relname
        ));
    }
    if pk.relkind == b'p' || rel.relkind == b'p' {
        return Err(not_supported("foreign keys on partitioned tables"));
    }
    let bad = |m: &'static str| {
        PgError::new(
            errors::Severity::Error,
            sqlstate::INVALID_TABLE_DEFINITION,
            m,
            Vec::new(),
        )
    };
    match rel.relpersistence {
        b'p' if pk.relpersistence != b'p' => {
            return Err(bad(
                "constraints on permanent tables may reference only permanent tables",
            ));
        }
        b'u' if !matches!(pk.relpersistence, b'p' | b'u') => {
            return Err(bad(
                "constraints on unlogged tables may reference only permanent or unlogged tables",
            ));
        }
        b't' => {
            if pk.relpersistence != b't' {
                return Err(bad(
                    "constraints on temporary tables may reference only temporary tables",
                ));
            }
            if crate::tablecmds::others_temp(cat, ctx, pkrel)
                || crate::tablecmds::others_temp(cat, ctx, relid)
            {
                return Err(bad(
                    "constraints on temporary tables must involve temporary tables of this session",
                ));
            }
        }
        _ => {}
    }
    let fks = columns(cat, relid, &c.fk_attrs)?;
    if c.fk_with_period || c.pk_with_period {
        return Err(not_supported("foreign keys with PERIOD"));
    }
    let mut del_set: Vec<i16> = Vec::new();
    for (k, (a, _, _)) in columns(cat, relid, &c.fk_del_set_cols)?
        .into_iter()
        .enumerate()
    {
        if !fks.iter().any(|f| f.0 == a) {
            return Err(error!(
                sqlstate::INVALID_COLUMN_REFERENCE,
                "column \"%s\" referenced in ON DELETE SET action must be part of foreign key",
                &c.fk_del_set_cols[k]
            ));
        }
        if !del_set.contains(&a) {
            del_set.push(a);
        }
    }
    let (index, pk_names, pks, opclasses) = if c.pk_attrs.is_empty() {
        let (ix, names, opc) = primary_key(cat, pkrel)?;
        let pks = columns(cat, pkrel, &names)?;
        (ix, names, pks, opc)
    } else {
        let pks = columns(cat, pkrel, &c.pk_attrs)?;
        let attnums: Vec<i16> = pks.iter().map(|p| p.0).collect();
        let (ix, opc) = unique_index(cat, pkrel, &attnums)?;
        (ix, c.pk_attrs.clone(), pks, opc)
    };
    // checkFkeyPermissions: REFERENCES on the table or each column.
    if !ctx.superuser
        && cat.pg_class_aclmask(pkrel, ctx.role, catalog::ACL_REFERENCES, MaskHow::Any) == 0
    {
        for p in &pks {
            if !cat.pg_attribute_aclcheck(pkrel, p.0, ctx.role, catalog::ACL_REFERENCES) {
                return Err(crate::aclchk::aclcheck_error(
                    crate::aclchk::relkind_objtype(pk.relkind),
                    &pk.relname,
                ));
            }
        }
    }
    for &(a, _, _) in &fks {
        let g = cat.attribute(relid, a).map_or(0, |a| a.attgenerated);
        if g == 0 {
            continue;
        }
        let gen_err = |what: &str| {
            error!(
                sqlstate::SYNTAX_ERROR,
                "invalid %s action for foreign key constraint containing generated column",
                what.to_string()
            )
        };
        if matches!(c.fk_upd_action, b'n' | b'd' | b'c') {
            return Err(gen_err("ON UPDATE"));
        }
        if matches!(c.fk_del_action, b'n' | b'd') {
            return Err(gen_err("ON DELETE"));
        }
        if g == b'v' {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "foreign key constraints on virtual generated columns are not supported"
            ));
        }
    }
    if fks.len() != pks.len() {
        return Err(error!(
            sqlstate::INVALID_FOREIGN_KEY,
            "number of referencing and referenced columns for foreign key disagree"
        ));
    }
    let (mut pf, mut pp, mut ff) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..pks.len() {
        let (pktype, pkcoll) = (pks[i].1, pks[i].2);
        let (fktype, fkcoll) = (fks[i].1, fks[i].2);
        let opc = cat.opclass(opclasses[i]).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for opclass %u", opclasses[i]
            )
        })?;
        let (fam, intype) = (opc.opcfamily, opc.opcintype);
        let strategy = match opc.opcmethod {
            BTREE_AM => 3,
            HASH_AM => 1,
            _ => {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "could not identify an equality operator for foreign key"
                ));
            }
        };
        let ppeq = opfamily_member(cat, fam, intype, intype, strategy);
        if ppeq == 0 {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "missing operator %d(%u,%u) in opfamily %u", strategy as i32, intype, intype, fam
            ));
        }
        let fktyped = cat.base_type(fktype);
        let mut pfeq = opfamily_member(cat, fam, intype, fktyped, strategy);
        let mut ffeq = match pfeq {
            0 => 0,
            _ => opfamily_member(cat, fam, fktyped, fktyped, strategy),
        };
        if (pfeq == 0 || ffeq == 0)
            && cx.can_coerce_type(
                &[pktype, fktype],
                &[intype, intype],
                CoercionContext::Implicit,
            )
        {
            (pfeq, ffeq) = (ppeq, ppeq);
        }
        if pfeq == 0 || ffeq == 0 {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "foreign key constraint \"%s\" cannot be implemented", &name
            )
            .detail(
                "Key columns \"%s\" of the referencing table and \"%s\" of the referenced table are of incompatible types: %s and %s.",
                errors::args![
                    &c.fk_attrs[i],
                    &pk_names[i],
                    format_type_be(cat, cx.sp, fktype),
                    format_type_be(cat, cx.sp, pktype)
                ],
            ));
        }
        if pkcoll != 0 && fkcoll != 0 && pkcoll != fkcoll {
            let det = |o: Oid| cat.collation(o).is_none_or(|c| c.collisdeterministic);
            if !det(pkcoll) || !det(fkcoll) {
                let cname = |o: Oid| {
                    cat.collation(o)
                        .map_or(String::new(), |c| c.collname.clone())
                };
                return Err(error!(
                    sqlstate::COLLATION_MISMATCH,
                    "foreign key constraint \"%s\" cannot be implemented", &name
                )
                .detail(
                    "Key columns \"%s\" of the referencing table and \"%s\" of the referenced table have incompatible collations: \"%s\" and \"%s\".  If either collation is nondeterministic, then both collations have to be the same.",
                    errors::args![&c.fk_attrs[i], &pk_names[i], cname(fkcoll), cname(pkcoll)],
                ));
            }
        }
        pf.push(pfeq);
        pp.push(ppeq);
        ff.push(ffeq);
    }
    let fk = NewForeignKey {
        name,
        relid,
        fkattnum: fks.iter().map(|f| f.0).collect(),
        pkrel,
        index,
        pkattnum: pks.iter().map(|p| p.0).collect(),
        pfeqop: pf,
        ppeqop: pp,
        ffeqop: ff,
        upd_action: c.fk_upd_action,
        del_action: c.fk_del_action,
        match_type: c.fk_matchtype,
        del_set_cols: del_set,
        deferrable: c.deferrable,
        initdeferred: c.initdeferred,
        enforced: c.is_enforced,
        validated: c.initially_valid,
    };
    let (con, snap) = cat.add_foreign_key(ctx.xact, &fk)?;
    ctx.xact.command_counter_increment()?;
    let verify = (!c.skip_validation && c.is_enforced).then_some(con);
    Ok((snap, verify))
}

/// CREATE TABLE's FOREIGN KEYs, after the table and its indexes: valid
/// (if enforced) without a check, the table being empty.
pub(crate) fn add_create_table_fks(
    cx: &Cx,
    ctx: &QueryCtx,
    mut cat: CatalogSnapshot,
    relid: Oid,
    fks: &[ast::Constraint],
) -> Result<CatalogSnapshot> {
    // The session's first temp table makes its temp schema in this very
    // statement: the search path (for a self-reference) has to see it.
    let mut sp = cx.sp.clone();
    if let Some(r) = cat.rel(relid)
        && r.relpersistence == b't'
        && !sp.path.contains(&r.relnamespace)
    {
        sp.path.insert(0, r.relnamespace);
        sp.temp = Some(r.relnamespace);
        sp.temp_creation_pending = false;
    }
    for c in fks {
        let mut c = c.clone();
        c.skip_validation = true;
        c.initially_valid = c.is_enforced;
        let mut inner = cx.with_cat(&cat);
        inner.sp = &sp;
        cat = add_foreign_key(&inner, ctx, &cat, relid, &c)?.0;
    }
    Ok(cat)
}

/// `validateForeignKeyConstraint`: the existing rows against constraint
/// `con` (in `cat`).
pub(crate) fn validate(ctx: &QueryCtx, cat: &CatalogSnapshot, con: Oid) -> Result<()> {
    let mut ecx = crate::copy::bare_cx(ctx);
    ecx.io.cat = cat;
    crate::ri_triggers::initial_check(&ecx, con)
}

/// A column-level REFERENCES clause as a table-level constraint.
pub(crate) fn column_fk(col: &str, c: &ast::Constraint) -> ast::Constraint {
    let mut c = c.clone();
    c.fk_attrs = vec![col.to_string()];
    c
}

/// Foreign keys on other tables that a drop of `what` takes along (or is
/// blocked by): those `pred` picks.
pub(crate) fn dependent_fks(
    cat: &CatalogSnapshot,
    pred: impl Fn(&catalog::PgConstraint) -> bool,
) -> Vec<Oid> {
    let mut v: Vec<Oid> = (cat.rows.constraint.iter())
        .filter(|c| c.contype == b'f' && pred(c))
        .map(|c| c.oid)
        .collect();
    v.sort_unstable();
    v
}

/// A drop of `root` that takes foreign keys `fks` along, which depend on
/// `via`: the RESTRICT error, or (CASCADE) the NOTICE and the catalogs
/// without them.
pub(crate) fn drop_dependent_fks(
    cx: &Cx,
    ctx: &QueryCtx,
    root: catalog::ObjAddr,
    via: catalog::ObjAddr,
    fks: &[Oid],
    cascade: bool,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    if fks.is_empty() {
        return Ok(None);
    }
    let lines: Vec<Arg> = fks
        .iter()
        .map(|&f| {
            Arg::Msg(if cascade {
                Msg {
                    id: "drop cascades to %s",
                    args: vec![Arg::Msg(describe(cx, (PG_CONSTRAINT, f, 0)))],
                }
            } else {
                Msg {
                    id: "%s depends on %s",
                    args: vec![
                        Arg::Msg(describe(cx, (PG_CONSTRAINT, f, 0))),
                        Arg::Msg(describe(cx, via)),
                    ],
                }
            })
        })
        .collect();
    let mut detail = lines[0].clone();
    for l in &lines[1..] {
        detail = Arg::Msg(Msg {
            id: "%s\n%s",
            args: vec![detail, l.clone()],
        });
    }
    if !cascade {
        return Err(error!(
            sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
            "cannot drop %s because other objects depend on it",
            Arg::Msg(describe(cx, root))
        )
        .detail("%s", vec![detail])
        .hint(
            "Use DROP ... CASCADE to drop the dependent objects too.",
            vec![],
        ));
    }
    notices.push(match fks.len() {
        1 => report!(
            Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            "drop cascades to %s",
            Arg::Msg(describe(cx, (PG_CONSTRAINT, fks[0], 0)))
        ),
        n => report!(
            Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            "drop cascades to %d other objects",
            n as i32
        )
        .detail("%s", vec![detail]),
    });
    let mut cur = CatalogSnapshot::new(cx.cat.db, cx.cat.rows.clone());
    for &f in fks {
        cur = cur.drop_constraint(ctx.xact, f)?;
        ctx.xact.command_counter_increment()?;
    }
    Ok(Some(cur))
}
