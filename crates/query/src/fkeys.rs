//! FOREIGN KEY constraints (tablecmds.c `ATExecAddConstraint`'s
//! CONSTR_FOREIGN case, `ATAddForeignKeyConstraint`,
//! `transformColumnNameList`, `transformFkeyGetPrimaryKey`,
//! `transformFkeyCheckAttrs`, `checkFkeyPermissions`,
//! `validateFkOnDeleteSetColumns`, `validateForeignKeyConstraint`). CREATE
//! TABLE's become ADD CONSTRAINTs after the table and its indexes exist
//! (parse_utilcmd.c `transformFKConstraints`). The rows and RI triggers
//! are written by `catalog`; the triggers run [`crate::ri_triggers`].
//!
//! Partitioned tables on either side get a pg_constraint row and RI
//! triggers per partition (`addFkRecurseReferenced`,
//! `addFkRecurseReferencing`, `CloneForeignKeyConstraints`,
//! `DetachPartitionFinalize`).
//!
//! Not here: keeping a constraint across ALTER COLUMN TYPE (`old_check_ok`).

use crate::QueryCtx;
use crate::analyze::{CoercionContext, Cx, format_type_be};
use crate::typecmds::describe;
use catalog::{CatalogSnapshot, FkSide, MaskHow, NewForeignKey, PgConstraint};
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
/// opclasses, whether it is WITHOUT OVERLAPS.
fn primary_key(cat: &CatalogSnapshot, pkrel: Oid) -> Result<(Oid, Vec<String>, Vec<Oid>, bool)> {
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
    let opc = ind.indclass[..n].to_vec();
    Ok((ind.indexrelid, names, opc, ind.indisexclusion))
}

/// `transformFkeyCheckAttrs`: a unique index (`with_period`: a WITHOUT
/// OVERLAPS one, the period last) on exactly these columns (in any
/// order); the opclass of each, whether it is WITHOUT OVERLAPS.
fn unique_index(
    cat: &CatalogSnapshot,
    pkrel: Oid,
    attnums: &[i16],
    with_period: bool,
) -> Result<(Oid, Vec<Oid>, bool)> {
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
        let kind_ok = match with_period {
            true => ind.indisexclusion,
            false => ind.indisunique,
        };
        if n != attnums.len()
            || !kind_ok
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
        // The last column must be the PERIOD part.
        if with_period && attnums.last() != ind.indkey.get(n - 1) {
            continue;
        }
        if !ind.indimmediate {
            found_deferrable = true;
            continue;
        }
        return Ok((ind.indexrelid, opc, ind.indisexclusion));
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

/// `IndexAmTranslateCompareType`: the strategy of compare type `cmptype`
/// (3 COMPARE_EQ, 7 COMPARE_OVERLAP, 8 COMPARE_CONTAINED_BY) in opfamily
/// `fam` of access method `am`, or 0.
fn translate_cmptype(cat: &CatalogSnapshot, am: Oid, fam: Oid, cmptype: i16) -> i16 {
    const GIST_AM: Oid = 783;
    match (am, cmptype) {
        (BTREE_AM, 3) => 3,
        (HASH_AM, 3) => 1,
        (GIST_AM, _) => gist_translate_cmptype(cat, fam, cmptype),
        _ => 0,
    }
}

/// GiST support function 12 of opfamily `fam`: `gist_translate_cmptype_common`
/// (the geometric strategies) or contrib/btree_gist's
/// `gist_translate_cmptype_btree` (btree strategies); 0 if it has none.
pub(crate) fn gist_translate_cmptype(cat: &CatalogSnapshot, fam: Oid, cmptype: i16) -> i16 {
    let Some(p) = cat
        .amproc(fam, 2276, 2276, 12)
        .and_then(|p| cat.proc(p.amproc))
    else {
        return 0;
    };
    if p.prosrc == "gist_translate_cmptype_btree" {
        // COMPARE_LT 1, LE 2, EQ 3, GE 4, GT 5
        return match cmptype {
            1..=5 => cmptype,
            _ => 0,
        };
    }
    match cmptype {
        3 => 18,
        7 => 3,
        8 => 8,
        _ => 0,
    }
}

/// `FindFKPeriodOpers` (pg_constraint.c): for the PERIOD part's opclass,
/// its `<@` operator, the `<@` with a multirange on the right (for
/// `range_agg`), and the intersection operator.
pub(crate) fn find_period_opers(cat: &CatalogSnapshot, opclass: Oid) -> Result<(Oid, Oid, Oid)> {
    const ANYRANGE: Oid = 3831;
    const ANYMULTIRANGE: Oid = 4537;
    let opc = cat.opclass(opclass).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for opclass %u", opclass
        )
    })?;
    let t = opc.opcintype;
    let intersect = match t {
        ANYRANGE => 3900,
        ANYMULTIRANGE => 4394,
        _ => {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "invalid type for PERIOD part of foreign key"
            )
            .detail("Only range and multirange are supported.", vec![]));
        }
    };
    // GetOperatorFromCompareType(COMPARE_CONTAINED_BY)
    let strat = translate_cmptype(cat, opc.opcmethod, opc.opcfamily, 8);
    let op = |r: Oid| {
        cat.amop(opc.opcfamily, t, r, strat)
            .map(|a| a.amopopr)
            .ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "could not identify a contained-by operator for type %s",
                    if t == ANYRANGE {
                        "anyrange"
                    } else {
                        "anymultirange"
                    }
                )
            })
    };
    Ok((op(t)?, op(ANYMULTIRANGE)?, intersect))
}

/// ALTER TABLE [ONLY] ADD CONSTRAINT ... FOREIGN KEY on `relid` (in
/// `cat`): the catalogs after it, and the constraints whose rows must be
/// checked (phase 3).
pub(crate) fn add_foreign_key(
    cx: &Cx,
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    c: &ast::Constraint,
    recurse: bool,
) -> Result<(CatalogSnapshot, Vec<Oid>)> {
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
    // table_openrv(pktable, ShareRowExclusiveLock)
    crate::lockcmds::lock_rel(ctx, pkrel, storage::lmgr::SHARE_ROW_EXCLUSIVE)?;
    let pk = cat.rel(pkrel).unwrap().clone();
    if matches!(pk.relkind, b'i' | b'I' | b'c') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot open relation \"%s\"", &pk.relname
        )
        .detail(crate::tablecmds::relkind_detail(pk.relkind), vec![]));
    }
    if !recurse && rel.relkind == b'p' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot use ONLY for foreign key on partitioned table \"%s\" referencing relation \"%s\"",
            &rel.relname,
            &pk.relname
        ));
    }
    if !matches!(pk.relkind, b'r' | b'p') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "referenced relation \"%s\" is not a table", &pk.relname
        ));
    }
    if crate::tablecmds::is_system_class(cat, pkrel)
        && !ctx.guc.guc().bool("allow_system_table_mods")
    {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied: \"%s\" is a system catalog", &pk.relname
        ));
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
    let with_period = c.fk_with_period || c.pk_with_period;
    let period_err = |m: &'static str| {
        PgError::new(
            errors::Severity::Error,
            sqlstate::INVALID_FOREIGN_KEY,
            m,
            Vec::new(),
        )
    };
    const PERIOD_ON_PK_ONLY: &str =
        "foreign key uses PERIOD on the referenced table but not the referencing table";
    if with_period && !c.fk_with_period {
        return Err(period_err(PERIOD_ON_PK_ONLY));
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
    let (index, pk_names, pks, opclasses, pk_period) = if c.pk_attrs.is_empty() {
        let (ix, names, opc, wo) = primary_key(cat, pkrel)?;
        let pks = columns(cat, pkrel, &names)?;
        if wo && !c.fk_with_period {
            return Err(period_err(PERIOD_ON_PK_ONLY));
        }
        (ix, names, pks, opc, wo)
    } else {
        let pks = columns(cat, pkrel, &c.pk_attrs)?;
        if with_period && !c.pk_with_period {
            return Err(period_err(
                "foreign key uses PERIOD on the referencing table but not the referenced table",
            ));
        }
        let attnums: Vec<i16> = pks.iter().map(|p| p.0).collect();
        let (ix, opc, wo) = unique_index(cat, pkrel, &attnums, with_period)?;
        (ix, c.pk_attrs.clone(), pks, opc, wo)
    };
    if pk_period && !with_period {
        return Err(period_err(
            "foreign key must use PERIOD when referencing a primary key using WITHOUT OVERLAPS",
        ));
    }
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
    // Some actions are unsupported for foreign keys using PERIOD.
    if c.fk_with_period {
        for (a, what) in [
            (c.fk_upd_action, "ON UPDATE"),
            (c.fk_del_action, "ON DELETE"),
        ] {
            if matches!(a, b'r' | b'c' | b'n' | b'd') {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "unsupported %s action for foreign key constraint using PERIOD", what
                ));
            }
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
        // IndexAmTranslateCompareType: COMPARE_EQ, or the period's COMPARE_OVERLAP
        let for_overlaps = with_period && i == pks.len() - 1;
        let strategy = translate_cmptype(cat, opc.opcmethod, fam, if for_overlaps { 7 } else { 3 });
        if strategy == 0 {
            let am = cat
                .am(opc.opcmethod)
                .map_or(String::new(), |a| a.amname.clone());
            let famname = cat
                .opfamily(fam)
                .map_or(String::new(), |f| f.opfname.clone());
            return Err(match for_overlaps {
                true => error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "could not identify an overlaps operator for foreign key"
                ),
                false => error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "could not identify an equality operator for foreign key"
                ),
            }
            .detail(
                "Could not translate compare type %d for operator family \"%s\" of access method \"%s\".",
                errors::args![if for_overlaps { 7 } else { 3 }, famname, am],
            ));
        }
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
    // The period operators the RI checks look up later must exist.
    if with_period {
        find_period_opers(cat, opclasses[pks.len() - 1])?;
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
        period: with_period,
        ..Default::default()
    };
    let x = ctx.xact;
    let (con, snap) = cat.add_foreign_key(x, &fk)?;
    x.command_counter_increment()?;
    let snap = recurse_referenced(ctx, snap, &fk, &fk.name, con, (0, 0))?;
    let mut verify = Vec::new();
    let check = !c.skip_validation && c.is_enforced;
    let snap = recurse_referencing(ctx, snap, &fk, &fk.name, con, (0, 0), check, &mut verify)?;
    Ok((snap, verify))
}

/// A partitioned table's partitions, in bound order (`RelationGetPartitionDesc`).
fn partitions(cat: &CatalogSnapshot, relid: Oid) -> Result<Vec<Oid>> {
    let key = crate::partition::part_key(cat, relid)?;
    Ok(crate::partition::part_desc(cat, &key, relid)?.oids)
}

/// `attnums` of `from` as `to`'s (`build_attrmap_by_name`).
fn map_attnums(cat: &CatalogSnapshot, from: Oid, to: Oid, attnums: &[i16]) -> Vec<i16> {
    (attnums.iter())
        .map(|&a| {
            cat.attribute(from, a)
                .and_then(|a| cat.attribute_by_name(to, &a.attname))
                .map_or(0, |a| a.attnum)
        })
        .collect()
}

/// `addFkConstraint`'s name for a copy on `rel`: the parent's, unless
/// `rel` has a constraint by that name already.
fn copy_name(cat: &CatalogSnapshot, rel: Oid, name: &str) -> String {
    if !cat
        .constraints_of(rel)
        .any(|k| k.conname == name && k.contypid == 0)
    {
        return name.to_string();
    }
    let nsp = cat.rel(rel).map_or(0, |r| r.relnamespace);
    cat.choose_constraint_name(name, "", "", nsp, &[])
}

/// The RI triggers `con` has on `on`, by the other table: (INSERT or
/// DELETE, UPDATE) (`GetForeignKeyCheckTriggers` / `GetForeignKeyActionTriggers`).
fn fk_triggers_of(cat: &CatalogSnapshot, con: Oid, on: Oid, other: Oid, check: bool) -> (Oid, Oid) {
    let mut out = (0, 0);
    for t in cat
        .rows
        .trigger
        .iter()
        .filter(|t| t.tgconstraint == con && t.tgrelid == on && t.tgconstrrelid == other)
    {
        let is_check = matches!(
            crate::ri_triggers::RiFn::of(cat, t.tgfoid),
            Some(crate::ri_triggers::RiFn::CheckIns | crate::ri_triggers::RiFn::CheckUpd)
        );
        if is_check != check {
            continue;
        }
        // trigger.h TRIGGER_TYPE_UPDATE
        if t.tgtype & 16 != 0 {
            out.1 = t.oid;
        } else {
            out.0 = t.oid;
        }
    }
    out
}

/// `addFkRecurseReferenced`: the action triggers on `fk.pkrel`, then a
/// copy of constraint `con` for each of its partitions (on their unique
/// index), recursively. `base`: the name the copies' names come from.
fn recurse_referenced(
    ctx: &QueryCtx,
    mut cat: CatalogSnapshot,
    fk: &NewForeignKey,
    base: &str,
    con: Oid,
    parents: (Oid, Oid),
) -> Result<CatalogSnapshot> {
    let x = ctx.xact;
    let mut trigs = (0, 0);
    if fk.enforced {
        (trigs, cat) = cat.create_fk_action_triggers(x, fk, con, parents)?;
    }
    if cat.rel(fk.pkrel).is_none_or(|r| r.relkind != b'p') {
        return Ok(cat);
    }
    for part in partitions(&cat, fk.pkrel)? {
        crate::lockcmds::lock_rel(ctx, part, storage::lmgr::SHARE_ROW_EXCLUSIVE)?;
        let index = (cat.indexes_of(part))
            .find(|i| cat.inheritance_parents(i.indexrelid).first() == Some(&fk.index))
            .map(|i| i.indexrelid)
            .ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "index for %u not found in partition %s",
                    fk.index,
                    cat.rel(part).map_or(String::new(), |r| r.relname.clone())
                )
            })?;
        let child = NewForeignKey {
            name: copy_name(&cat, fk.relid, base),
            pkrel: part,
            index,
            pkattnum: map_attnums(&cat, fk.pkrel, part, &fk.pkattnum),
            parent: con,
            side: FkSide::Referenced,
            ..fk.clone()
        };
        let (c, next) = cat.add_foreign_key(x, &child)?;
        x.command_counter_increment()?;
        cat = recurse_referenced(ctx, next, &child, base, c, trigs)?;
    }
    Ok(cat)
}

/// `addFkRecurseReferencing`: the check triggers on `fk.relid`; a leaf's
/// rows to check go to `verify` (if `check`), a partitioned table's
/// partitions get a copy of constraint `con` (or have an equal one of
/// their own attached to it), recursively.
#[allow(clippy::too_many_arguments)]
fn recurse_referencing(
    ctx: &QueryCtx,
    mut cat: CatalogSnapshot,
    fk: &NewForeignKey,
    base: &str,
    con: Oid,
    parents: (Oid, Oid),
    check: bool,
    verify: &mut Vec<Oid>,
) -> Result<CatalogSnapshot> {
    let x = ctx.xact;
    let kind = cat.rel(fk.relid).map_or(0, |r| r.relkind);
    if kind == b'f' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "foreign key constraints are not supported on foreign tables"
        ));
    }
    let mut trigs = (0, 0);
    if fk.enforced {
        (trigs, cat) = cat.create_fk_check_triggers(x, fk, con, parents)?;
    }
    if kind == b'r' {
        if check && fk.enforced {
            verify.push(con);
        }
        return Ok(cat);
    }
    if kind != b'p' {
        return Ok(cat);
    }
    for part in partitions(&cat, fk.relid)? {
        // addFkRecurseReferencing: table_open(partitionId, lockmode)
        crate::lockcmds::lock_rel(ctx, part, storage::lmgr::SHARE_ROW_EXCLUSIVE)?;
        crate::trigger::check_not_in_use(ctx, part, "ALTER TABLE")?;
        // the referenced table is open here (refcount 2 for its own partition)
        if part == fk.pkrel {
            return Err(error!(
                sqlstate::OBJECT_IN_USE,
                "cannot %s \"%s\" because it is being used by active queries in this session",
                "ALTER TABLE",
                cat.rel(part).map_or("", |r| r.relname.as_str())
            ));
        }
        let fkattnum = map_attnums(&cat, fk.relid, part, &fk.fkattnum);
        let mut attached = None;
        for pf in fks_of(&cat, part) {
            if let Some(next) = try_attach(
                ctx,
                &cat,
                &pf,
                part,
                con,
                &fkattnum,
                &fk.pkattnum,
                &fk.pfeqop,
                trigs,
                verify,
            )? {
                attached = Some(next);
                break;
            }
        }
        if let Some(next) = attached {
            cat = next;
            continue;
        }
        let child = NewForeignKey {
            name: copy_name(&cat, part, base),
            relid: part,
            fkattnum,
            parent: con,
            side: FkSide::Referencing,
            ..fk.clone()
        };
        let (c, next) = cat.add_foreign_key(x, &child)?;
        x.command_counter_increment()?;
        cat = recurse_referencing(ctx, next, &child, base, c, trigs, check, verify)?;
    }
    Ok(cat)
}

/// `RelationGetFKeyList`: a table's foreign keys, by name.
fn fks_of(cat: &CatalogSnapshot, relid: Oid) -> Vec<PgConstraint> {
    let mut v: Vec<PgConstraint> = (cat.constraints_of(relid))
        .filter(|k| k.contype == b'f' && k.contypid == 0)
        .cloned()
        .collect();
    v.sort_by(|a, b| a.conname.as_bytes().cmp(b.conname.as_bytes()));
    v
}

/// `tryAttachPartitionForeignKey` + `AttachPartitionForeignKey`: if
/// partition `part`'s foreign key `pf` is the same as `parent`, it
/// becomes `parent`'s copy (its action triggers and referenced-side
/// copies go: the parent's do that now).
#[allow(clippy::too_many_arguments)]
fn try_attach(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    pf: &PgConstraint,
    part: Oid,
    parent: Oid,
    conkey: &[i16],
    confkey: &[i16],
    pfeqop: &[Oid],
    trigs: (Oid, Oid),
    verify: &mut Vec<Oid>,
) -> Result<Option<CatalogSnapshot>> {
    let x = ctx.xact;
    let p = cat.constraint(parent).unwrap().clone();
    if pf.confrelid != p.confrelid
        || pf.conkey.as_deref() != Some(conkey)
        || pf.confkey.as_deref() != Some(confkey)
        || pf.conpfeqop.as_deref() != Some(pfeqop)
    {
        return Ok(None);
    }
    if pf.conenforced != p.conenforced {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "constraint \"%s\" enforceability conflicts with constraint \"%s\" on relation \"%s\"",
            &p.conname,
            &pf.conname,
            cat.rel(part).map_or(String::new(), |r| r.relname.clone())
        ));
    }
    if pf.conparentid != 0
        || pf.condeferrable != p.condeferrable
        || pf.condeferred != p.condeferred
        || pf.confupdtype != p.confupdtype
        || pf.confdeltype != p.confdeltype
        || pf.confmatchtype != p.confmatchtype
    {
        return Ok(None);
    }
    let mut cur = CatalogSnapshot::new(cat.db, cat.rows.clone());
    // RemoveInheritedConstraint: its referenced-side copies
    if cat.rel(pf.confrelid).is_some_and(|r| r.relkind == b'p') {
        let copies: Vec<Oid> = (cat.constraints_of(part))
            .filter(|k| k.conparentid == pf.oid)
            .map(|k| k.oid)
            .collect();
        for k in copies {
            cur = cur.drop_constraint(x, k)?;
        }
        x.command_counter_increment()?;
    }
    // DropForeignKeyConstraintTriggers: its action triggers
    let (d, u) = fk_triggers_of(&cur, pf.oid, pf.confrelid, part, false);
    let gone: Vec<Oid> = [d, u].into_iter().filter(|&t| t != 0).collect();
    cur = cur.drop_triggers(x, &gone)?;
    x.command_counter_increment()?;
    cur = cur.set_fk_parent(x, pf.oid, parent, part)?;
    if p.conenforced {
        let (i, u) = fk_triggers_of(&cur, pf.oid, part, pf.confrelid, true);
        cur = cur.set_trigger_parent(x, i, trigs.0, part)?;
        cur = cur.set_trigger_parent(x, u, trigs.1, part)?;
    }
    x.command_counter_increment()?;
    if p.convalidated && !pf.convalidated {
        // QueueFKConstraintValidation
        cur = cur.validate_constraint(x, pf.oid)?;
        x.command_counter_increment()?;
        if cur.rel(part).is_some_and(|r| r.relkind == b'r') {
            verify.push(pf.oid);
        }
    }
    Ok(Some(cur))
}

/// `CloneForeignKeyConstraints`: partition `part` (new, or being
/// attached) of `parent` gets copies of the foreign keys of `parent`
/// and of those referencing it. `verify`: the copies whose rows to check
/// (none for a new table).
pub(crate) fn clone_fks(
    ctx: &QueryCtx,
    mut cat: CatalogSnapshot,
    parent: Oid,
    part: Oid,
    verify: &mut Vec<Oid>,
) -> Result<CatalogSnapshot> {
    let x = ctx.xact;
    // CloneFkReferencing
    let clone = fks_of(&cat, parent);
    if let Some(f) = clone.iter().find(|f| f.confrelid == part) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot attach table \"%s\" as a partition because it is referenced by foreign key \"%s\"",
            cat.rel(part).map_or(String::new(), |r| r.relname.clone()),
            &f.conname
        ));
    }
    if !clone.is_empty() && cat.rel(part).is_some_and(|r| r.relkind == b'f') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "foreign key constraints are not supported on foreign tables"
        ));
    }
    let ids: Vec<Oid> = clone.iter().map(|c| c.oid).collect();
    let part_fks = fks_of(&cat, part);
    for pc in &clone {
        if ids.contains(&pc.conparentid) {
            continue;
        }
        let pc = cat.constraint(pc.oid).unwrap().clone();
        // Need to prevent concurrent deletions: lock the referenced table,
        // all its partitions if partitioned.
        let share_row_x = storage::lmgr::SHARE_ROW_EXCLUSIVE;
        crate::lockcmds::lock_rel(ctx, pc.confrelid, share_row_x)?;
        if cat.rel(pc.confrelid).is_some_and(|r| r.relkind == b'p') {
            for c in cat.find_all_inheritors(pc.confrelid) {
                crate::lockcmds::lock_rel(ctx, c, share_row_x)?;
            }
        }
        let base = NewForeignKey::from_row(&pc);
        let conkey = map_attnums(&cat, parent, part, &base.fkattnum);
        let trigs = match pc.conenforced {
            true => fk_triggers_of(&cat, pc.oid, parent, pc.confrelid, true),
            false => (0, 0),
        };
        let mut attached = None;
        for pf in &part_fks {
            let Some(pf) = cat.constraint(pf.oid).cloned() else {
                continue;
            };
            if let Some(next) = try_attach(
                ctx,
                &cat,
                &pf,
                part,
                pc.oid,
                &conkey,
                &base.pkattnum,
                &base.pfeqop,
                trigs,
                verify,
            )? {
                attached = Some(next);
                break;
            }
        }
        if let Some(next) = attached {
            cat = next;
            continue;
        }
        let child = NewForeignKey {
            name: copy_name(&cat, part, &pc.conname),
            relid: part,
            fkattnum: conkey,
            parent: pc.oid,
            side: FkSide::Referencing,
            ..base
        };
        let (c, next) = cat.add_foreign_key(x, &child)?;
        x.command_counter_increment()?;
        cat = recurse_referencing(ctx, next, &child, &pc.conname, c, trigs, true, verify)?;
    }
    // CloneFkReferenced
    let refs: Vec<Oid> = (cat.rows.constraint.iter())
        .filter(|c| c.confrelid == parent && c.contype == b'f')
        .map(|c| c.oid)
        .collect();
    for &r in &refs {
        let rc = cat.constraint(r).unwrap().clone();
        if refs.contains(&rc.conparentid) {
            continue;
        }
        let base = NewForeignKey::from_row(&rc);
        let index = (cat.indexes_of(part))
            .find(|i| cat.inheritance_parents(i.indexrelid).first() == Some(&rc.conindid))
            .map(|i| i.indexrelid)
            .ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "index for %u not found in partition %s",
                    rc.conindid,
                    cat.rel(part).map_or(String::new(), |r| r.relname.clone())
                )
            })?;
        let trigs = match rc.conenforced {
            true => fk_triggers_of(&cat, rc.oid, parent, rc.conrelid, false),
            false => (0, 0),
        };
        let child = NewForeignKey {
            name: copy_name(&cat, rc.conrelid, &rc.conname),
            pkrel: part,
            index,
            pkattnum: map_attnums(&cat, parent, part, &base.pkattnum),
            parent: rc.oid,
            side: FkSide::Referenced,
            ..base
        };
        let (c, next) = cat.add_foreign_key(x, &child)?;
        x.command_counter_increment()?;
        cat = recurse_referenced(ctx, next, &child, &rc.conname, c, trigs)?;
    }
    Ok(cat)
}

/// DETACH PARTITION's foreign key part (`ATDetachCheckNoForeignKeyRefs`,
/// `DetachPartitionFinalize`): the partition's copies of its parent's
/// foreign keys become its own (with their own action triggers and
/// referenced-side copies); the copies referencing it go, if no row
/// references it.
pub(crate) fn detach_fks(
    ctx: &QueryCtx,
    mut cat: CatalogSnapshot,
    part: Oid,
    check: bool,
) -> Result<CatalogSnapshot> {
    let x = ctx.xact;
    let refs = parented_fk_refs(&cat, part);
    if check {
        check_no_fk_refs(ctx, &cat, part)?;
    }
    let fks = fks_of(&cat, part);
    let ids: Vec<Oid> = fks.iter().map(|f| f.oid).collect();
    for f in &fks {
        if f.conparentid == 0 || ids.contains(&f.conparentid) {
            continue;
        }
        cat = cat.set_fk_parent(x, f.oid, 0, 0)?;
        if f.conenforced {
            let (i, u) = fk_triggers_of(&cat, f.oid, part, f.confrelid, true);
            cat = cat.detach_triggers(x, &[i, u])?;
        }
        x.command_counter_increment()?;
        // DetachPartitionFinalize: table_open(confrelid, ShareRowExclusiveLock)
        crate::lockcmds::lock_rel(ctx, f.confrelid, storage::lmgr::SHARE_ROW_EXCLUSIVE)?;
        let base = NewForeignKey::from_row(cat.constraint(f.oid).unwrap());
        cat = recurse_referenced(ctx, cat, &base, &f.conname, f.oid, (0, 0))?;
    }
    for r in &refs {
        // RemoveConstraintById locks the referencing table
        crate::lockcmds::lock_rel(ctx, r.conrelid, storage::lmgr::ACCESS_EXCLUSIVE)?;
        cat = cat.drop_constraint(x, r.oid)?;
        x.command_counter_increment()?;
    }
    Ok(cat)
}

/// `GetParentedForeignKeyRefs`: the inherited foreign keys referencing
/// partition `part`.
fn parented_fk_refs(cat: &CatalogSnapshot, part: Oid) -> Vec<PgConstraint> {
    (cat.rows.constraint.iter())
        .filter(|c| c.confrelid == part && c.contype == b'f' && c.conparentid != 0)
        .cloned()
        .collect()
}

/// `ATDetachCheckNoForeignKeyRefs`: no row references partition `part`
/// through an inherited foreign key; the referencing tables stay
/// ShareLocked (no new references) until commit.
pub(crate) fn check_no_fk_refs(ctx: &QueryCtx, cat: &CatalogSnapshot, part: Oid) -> Result<()> {
    for r in parented_fk_refs(cat, part) {
        crate::lockcmds::lock_rel(ctx, r.conrelid, storage::lmgr::SHARE)?;
        let mut ecx = crate::copy::bare_cx(ctx);
        ecx.io.cat = cat;
        crate::ri_triggers::partition_remove_check(&ecx, r.oid)?;
    }
    Ok(())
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
        cat = add_foreign_key(&inner, ctx, &cat, relid, &c, true)?.0;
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

/// VALIDATE CONSTRAINT of foreign key `con` (`QueueFKConstraintValidation`):
/// the constraint of each referencing leaf is queued in `verify` for phase 3
/// (checked after any rewrite rebuilt the indexes), the copies not yet
/// valid are validated too.
pub(crate) fn validate_rec(
    ctx: &QueryCtx,
    mut cat: CatalogSnapshot,
    con: &PgConstraint,
    pkrel: Oid,
    verify: &mut Vec<Oid>,
) -> Result<CatalogSnapshot> {
    let kind = |cat: &CatalogSnapshot, r: Oid| cat.rel(r).map_or(0, |r| r.relkind);
    // QueueFKConstraintValidation opens each referencing table in the
    // ALTER's mode; ATRewriteTables the referenced one in RowShareLock.
    crate::lockcmds::lock_rel(ctx, con.conrelid, storage::lmgr::SHARE_UPDATE_EXCLUSIVE)?;
    crate::lockcmds::lock_rel(ctx, con.confrelid, storage::lmgr::ROW_SHARE)?;
    if kind(&cat, con.conrelid) == b'r' && con.confrelid == pkrel {
        verify.push(con.oid);
    }
    if kind(&cat, con.conrelid) == b'p' || kind(&cat, con.confrelid) == b'p' {
        let kids: Vec<PgConstraint> = (cat.rows.constraint.iter())
            .filter(|k| k.conparentid == con.oid && !k.convalidated)
            .cloned()
            .collect();
        for k in &kids {
            cat = validate_rec(ctx, cat, k, pkrel, verify)?;
        }
    }
    let next = cat.validate_constraint(ctx.xact, con.oid)?;
    ctx.xact.command_counter_increment()?;
    Ok(next)
}
