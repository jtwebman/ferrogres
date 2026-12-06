//! Table inheritance, DDL side: CREATE TABLE ... INHERITS column merging
//! (tablecmds.c `MergeAttributes`, `MergeInheritedAttribute`,
//! `MergeChildAttribute`) and the parents' checks of `DefineRelation`.
//! The pg_inherits rows are written by `catalog::ddl`.
//!
//! Not here: storage and compression clauses, generated and identity
//! columns, partitions.

use crate::QueryCtx;
use crate::analyze::{Cx, format_type_with_typemod};
use crate::nodes::Expr;
use crate::nodes::out::node_to_string;
use crate::nodes::read::string_to_node;
use crate::utility::expr_references;
use catalog::{CatalogSnapshot, ColumnDef};
use errors::{Result, error, report, sqlstate};
use parser::ast;
use storage::Oid;

/// What MergeAttributes gives `DefineRelation`.
pub(crate) struct Merged {
    pub columns: Vec<ColumnDef>,
    pub parents: Vec<Oid>,
    /// The parents' NOT NULL constraints, `(attnum here, name)`.
    pub not_nulls: Vec<(i16, String)>,
    /// The parents' CHECK constraints (`MergeCheckConstraint`).
    pub checks: Vec<InhCheck>,
    /// Inherited generation expressions `(column, adbin)`, numbered as here;
    /// stored once the table exists.
    pub gen_exprs: Vec<(String, String)>,
}

/// An inherited CHECK constraint, its columns numbered as in the child.
pub(crate) struct InhCheck {
    pub name: String,
    pub expr: Expr,
    pub enforced: bool,
    pub inhcount: i16,
}

/// `map_variable_attnos`: renumber the Vars of table 1; `true` if there
/// is a whole-row one.
pub(crate) fn map_attnos(e: &mut Expr, map: &[i16]) -> bool {
    let mut whole = false;
    if let Expr::Var(v) = e {
        if v.varattno == 0 {
            return true;
        }
        if v.varattno > 0 {
            v.varattno = map[v.varattno as usize - 1];
        }
    }
    for c in e.children_mut() {
        whole |= map_attnos(c, map);
    }
    whole
}

/// `DefineRelation`'s parent lookups, then `MergeAttributes`.
pub(crate) fn merge_attributes(
    cx: &Cx,
    ctx: &QueryCtx,
    supers: &[ast::RangeVar],
    columns: Vec<ColumnDef>,
    persistence: u8,
    is_partition: bool,
) -> Result<Merged> {
    let cat = cx.cat;
    // Sent also if the statement fails.
    let mut notices = ctx.session.notices.borrow_mut();
    let mut parents: Vec<Oid> = Vec::new();
    for rv in supers {
        let relid = cat
            .range_var_get_relid(
                cx.sp,
                rv.catalogname.as_deref(),
                rv.schemaname.as_deref(),
                &rv.relname,
                false,
            )?
            .unwrap();
        if parents.contains(&relid) {
            return Err(error!(
                sqlstate::DUPLICATE_TABLE,
                "relation \"%s\" would be inherited from more than once",
                cat.rel(relid).map_or("", |r| r.relname.as_str())
            ));
        }
        parents.push(relid);
    }
    if supers.is_empty() {
        return Ok(Merged {
            columns,
            parents,
            not_nulls: Vec::new(),
            checks: Vec::new(),
            gen_exprs: Vec::new(),
        });
    }
    for (i, c) in columns.iter().enumerate() {
        if columns[i + 1..].iter().any(|r| r.name == c.name) {
            return Err(error!(
                sqlstate::DUPLICATE_COLUMN,
                "column \"%s\" specified more than once", &c.name
            ));
        }
    }
    let mut inh: Vec<ColumnDef> = Vec::new();
    // Per inherited column: its default so far, `Err` if they conflict.
    let mut defaults: Vec<Option<std::result::Result<String, ()>>> = Vec::new();
    let mut not_nulls = Vec::new();
    let mut checks: Vec<InhCheck> = Vec::new();
    for &parent in &parents {
        let rel = cat.rel(parent).unwrap();
        let name = rel.relname.as_str();
        if is_partition {
            crate::trigger::check_not_in_use(ctx, parent, "CREATE TABLE .. PARTITION OF")?;
        }
        if rel.relkind == b'p' && !is_partition {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "cannot inherit from partitioned table \"%s\"", name
            ));
        }
        if rel.relispartition && !is_partition {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "cannot inherit from partition \"%s\"", name
            ));
        }
        if !matches!(rel.relkind, b'r' | b'f' | b'p') {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "inherited relation \"%s\" is not a table or foreign table", name
            ));
        }
        if is_partition && rel.relpersistence != b't' && persistence == b't' {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "cannot create a temporary relation as partition of permanent relation \"%s\"",
                name
            ));
        }
        if persistence != b't' && rel.relpersistence == b't' {
            return Err(if is_partition {
                error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "cannot create a permanent relation as partition of temporary relation \"%s\"",
                    name
                )
            } else {
                error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "cannot inherit from temporary relation \"%s\"", name
                )
            });
        }
        if rel.relpersistence == b't'
            && ctx.session.temp_namespace(ctx.xact) != Some(rel.relnamespace)
        {
            return Err(if is_partition {
                error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "cannot create as partition of temporary relation of another session"
                )
            } else {
                error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "cannot inherit from temporary relation of another session"
                )
            });
        }
        if !crate::aclchk::owns(ctx, rel.relowner) {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be owner of table %s", name
            ));
        }
        // newattmap: parent attnum -> attnum here
        let mut map = vec![0i16; cat.columns(parent).len()];
        for a in cat.columns(parent) {
            if a.attisdropped {
                continue;
            }
            let attname = a.attname.as_str();
            let at = match inh.iter().position(|c| c.name == attname) {
                Some(i) => {
                    // MergeInheritedAttribute
                    notices.push(report!(
                        Notice,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "merging multiple inherited definitions of column \"%s\"",
                        attname
                    ));
                    let prev = &mut inh[i];
                    if prev.typid != a.atttypid || prev.typmod != a.atttypmod {
                        return Err(error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "inherited column \"%s\" has a type conflict", attname
                        )
                        .detail(
                            "%s versus %s",
                            errors::args![
                                format_type_with_typemod(cx, prev.typid, prev.typmod),
                                format_type_with_typemod(cx, a.atttypid, a.atttypmod)
                            ],
                        ));
                    }
                    let prevcoll = prev.collation.unwrap_or(0);
                    if prevcoll != a.attcollation {
                        return Err(error!(
                            sqlstate::COLLATION_MISMATCH,
                            "inherited column \"%s\" has a collation conflict", attname
                        )
                        .detail(
                            "\"%s\" versus \"%s\"",
                            errors::args![coll_name(cx, prevcoll), coll_name(cx, a.attcollation)],
                        ));
                    }
                    merge_storage_compression(
                        &mut prev.storage,
                        &mut prev.compression,
                        a.attstorage,
                        a.attcompression,
                        attname,
                        true,
                    )?;
                    if prev.generated != a.attgenerated {
                        return Err(error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "inherited column \"%s\" has a generation conflict", attname
                        ));
                    }
                    prev.inhcount += 1;
                    i
                }
                None => {
                    inh.push(ColumnDef {
                        name: a.attname.clone(),
                        typid: a.atttypid,
                        typmod: a.atttypmod,
                        ndims: a.attndims,
                        collation: Some(a.attcollation),
                        not_null: false,
                        not_null_name: None,
                        default: None,
                        default_deps: Vec::new(),
                        generated: a.attgenerated,
                        inhcount: 1,
                        is_local: false,
                        compression: a.attcompression,
                        storage: a.attstorage,
                        storage_clause: 0,
                    });
                    defaults.push(None);
                    inh.len() - 1
                }
            };
            map[a.attnum as usize - 1] = at as i16 + 1;
            if a.atthasdef
                && a.attgenerated == 0
                && let Some(d) = cat.attrdef(parent, a.attnum)
            {
                let slot = &mut defaults[at];
                *slot = match slot.take() {
                    None => Some(Ok(d.adbin.clone())),
                    Some(Ok(prev)) if same_expr(&prev, &d.adbin)? => Some(Ok(prev)),
                    Some(_) => Some(Err(())),
                };
            }
        }
        // Generation expressions, renumbered once the whole map is known.
        for a in cat.columns(parent) {
            if a.attisdropped || a.attgenerated == 0 {
                continue;
            }
            let Some(d) = cat.attrdef(parent, a.attnum) else {
                continue;
            };
            let mut e = string_to_node(&d.adbin)?;
            map_attnos(&mut e, &map);
            let adbin = node_to_string(&e);
            let slot = &mut defaults[map[a.attnum as usize - 1] as usize - 1];
            *slot = match slot.take() {
                None => Some(Ok(adbin)),
                Some(Ok(prev)) if same_expr(&prev, &adbin)? => Some(Ok(prev)),
                Some(_) => Some(Err(())),
            };
        }
        // The parent's CHECK constraints, renumbered; identically named
        // ones are merged (MergeCheckConstraint).
        let mut cks: Vec<_> = cat
            .constraints_of(parent)
            .filter(|c| c.contype == b'c' && !c.connoinherit)
            .collect();
        cks.sort_by_key(|c| c.oid);
        for c in cks {
            let mut expr = string_to_node(c.conbin.as_deref().unwrap_or_default())?;
            if map_attnos(&mut expr, &map) {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot convert whole-row table reference"
                )
                .detail(
                    "Constraint \"%s\" contains a whole-row reference to table \"%s\".",
                    errors::args![&c.conname, name],
                ));
            }
            match checks.iter_mut().find(|k| k.name == c.conname) {
                Some(k) if node_to_string(&k.expr) == node_to_string(&expr) => {
                    k.inhcount += 1;
                    if !k.enforced && c.conenforced {
                        k.enforced = true;
                    }
                }
                Some(_) => {
                    return Err(error!(
                        sqlstate::DUPLICATE_OBJECT,
                        "check constraint name \"%s\" appears multiple times but with different expressions",
                        &c.conname
                    ));
                }
                None => checks.push(InhCheck {
                    name: c.conname.clone(),
                    expr,
                    enforced: c.conenforced,
                    inhcount: 1,
                }),
            }
        }
        // RelationGetNotNullConstraints(cooked, no NO INHERIT ones)
        let mut nn: Vec<_> = cat
            .constraints_of(parent)
            .filter(|c| c.contype == b'n' && !c.connoinherit)
            .collect();
        nn.sort_by_key(|c| c.oid);
        for c in nn {
            if let Some(&k) = c.conkey.as_ref().and_then(|k| k.first())
                && map.get(k as usize - 1).is_some_and(|&m| m > 0)
            {
                not_nulls.push((map[k as usize - 1], c.conname.clone()));
            }
        }
    }
    for (c, d) in inh.iter_mut().zip(&defaults) {
        if let Some(Ok(adbin)) = d
            && c.generated == 0
        {
            c.default = Some(adbin.clone());
        }
    }
    // The table's own columns, merged into the inherited ones
    // (MergeChildAttribute) or appended.
    for (n, new) in columns.into_iter().enumerate() {
        let Some(i) = inh.iter().position(|c| c.name == new.name) else {
            inh.push(new);
            defaults.push(None);
            continue;
        };
        let attname = new.name.as_str();
        if i == n {
            notices.push(report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "merging column \"%s\" with inherited definition",
                attname
            ));
        } else {
            notices.push(
                report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "moving and merging column \"%s\" with inherited definition",
                    attname
                )
                .detail(
                    "User-specified column moved to the position of the inherited column.",
                    vec![],
                ),
            );
        }
        let def = &mut inh[i];
        if def.typid != new.typid || def.typmod != new.typmod {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "column \"%s\" has a type conflict", attname
            )
            .detail(
                "%s versus %s",
                errors::args![
                    format_type_with_typemod(cx, def.typid, def.typmod),
                    format_type_with_typemod(cx, new.typid, new.typmod)
                ],
            ));
        }
        let inhcoll = def.collation.unwrap_or(0);
        let newcoll = new
            .collation
            .unwrap_or_else(|| cat.typ(new.typid).map_or(0, |t| t.typcollation));
        if inhcoll != newcoll {
            return Err(error!(
                sqlstate::COLLATION_MISMATCH,
                "column \"%s\" has a collation conflict", attname
            )
            .detail(
                "\"%s\" versus \"%s\"",
                errors::args![coll_name(cx, inhcoll), coll_name(cx, newcoll)],
            ));
        }
        // generated-ness has to match the parent
        if def.generated != 0 {
            if new.default.is_some() && new.generated == 0 {
                return Err(error!(
                    sqlstate::INVALID_COLUMN_DEFINITION,
                    "column \"%s\" inherits from generated column but specifies default", attname
                ));
            }
        } else if new.generated != 0 {
            return Err(error!(
                sqlstate::INVALID_COLUMN_DEFINITION,
                "child column \"%s\" specifies generation expression", attname
            )
            .hint(
                "A child table column cannot be generated unless its parent column is.",
                vec![],
            ));
        }
        if def.generated != 0 && new.generated != 0 && def.generated != new.generated {
            let kind = |g| if g == b's' { "STORED" } else { "VIRTUAL" };
            return Err(error!(
                sqlstate::INVALID_COLUMN_DEFINITION,
                "column \"%s\" inherits from generated column of different kind", attname
            )
            .detail(
                "Parent column is %s, child column is %s.",
                errors::args![kind(def.generated), kind(new.generated)],
            ));
        }
        // The table's own STORAGE clause loses to a parent's (DefineRelation
        // prefers `entry->storage`).
        if def.storage == 0 {
            def.storage_clause = new.storage_clause;
        }
        merge_storage_compression(
            &mut def.storage,
            &mut def.compression,
            new.storage,
            new.compression,
            attname,
            false,
        )?;
        if new.generated != 0 {
            // its own expression replaces the inherited one
            defaults[i] = None;
        }
        def.not_null |= new.not_null;
        if new.not_null_name.is_some() {
            def.not_null_name = new.not_null_name;
        }
        if new.default.is_some() {
            def.default = new.default;
            def.default_deps = new.default_deps;
            defaults[i] = None;
        }
        def.is_local = true;
    }
    if inh.len() > 1600 {
        return Err(error!(
            sqlstate::TOO_MANY_COLUMNS,
            "tables can have at most %d columns", 1600
        ));
    }
    if let Some(i) = defaults.iter().position(|d| matches!(d, Some(Err(())))) {
        if inh[i].generated != 0 {
            return Err(error!(
                sqlstate::INVALID_COLUMN_DEFINITION,
                "column \"%s\" inherits conflicting generation expressions", &inh[i].name
            )
            .hint(
                "To resolve the conflict, specify a generation expression explicitly.",
                vec![],
            ));
        }
        return Err(error!(
            sqlstate::INVALID_COLUMN_DEFINITION,
            "column \"%s\" inherits conflicting default values", &inh[i].name
        )
        .hint(
            "To resolve the conflict, specify a default explicitly.",
            vec![],
        ));
    }
    // What the inherited defaults use (recordDependencyOnSingleRelExpr).
    for (c, d) in inh.iter_mut().zip(&defaults) {
        if let (Some(Ok(_)), Some(adbin)) = (d, &c.default) {
            c.default_deps = expr_references(cat, &string_to_node(adbin)?)?;
        }
    }
    let gen_exprs = inh
        .iter()
        .zip(&defaults)
        .filter_map(|(c, d)| match d {
            Some(Ok(adbin)) if c.generated != 0 => Some((c.name.clone(), adbin.clone())),
            _ => None,
        })
        .collect();
    Ok(Merged {
        columns: inh,
        parents,
        not_nulls,
        checks,
        gen_exprs,
    })
}

/// `equal()` of two stored expressions.
/// The "Copy/check storage parameter" and "compression parameter" steps of
/// MergeInheritedAttribute / MergeChildAttribute (the two differ only in the
/// storage message, and in that a parent's storage is always set).
// matches src/backend/commands/tablecmds.c MergeInheritedAttribute
fn merge_storage_compression(
    storage: &mut u8,
    compression: &mut u8,
    new_storage: u8,
    new_compression: u8,
    attname: &str,
    inherited: bool,
) -> Result<()> {
    let storage_name = |c| match c {
        b'p' => "PLAIN",
        b'e' => "EXTERNAL",
        b'x' => "EXTENDED",
        b'm' => "MAIN",
        _ => "???",
    };
    let method = |c| if c == b'l' { "lz4" } else { "pglz" };
    if *storage == 0 {
        *storage = new_storage;
    } else if new_storage != 0 && *storage != new_storage {
        let e = if inherited {
            error!(
                sqlstate::DATATYPE_MISMATCH,
                "inherited column \"%s\" has a storage parameter conflict", attname
            )
        } else {
            error!(
                sqlstate::DATATYPE_MISMATCH,
                "column \"%s\" has a storage parameter conflict", attname
            )
        };
        return Err(e.detail(
            "%s versus %s",
            errors::args![storage_name(*storage), storage_name(new_storage)],
        ));
    }
    if *compression == 0 {
        *compression = new_compression;
    } else if new_compression != 0 && *compression != new_compression {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "column \"%s\" has a compression method conflict", attname
        )
        .detail(
            "%s versus %s",
            errors::args![method(*compression), method(new_compression)],
        ));
    }
    Ok(())
}

fn same_expr(a: &str, b: &str) -> Result<bool> {
    Ok(a == b || string_to_node(a)? == string_to_node(b)?)
}

/// `get_collation_name`.
fn coll_name(cx: &Cx, coll: Oid) -> String {
    cx.cat
        .collation(coll)
        .map_or(String::new(), |c| c.collname.clone())
}

/// The parent named by ALTER TABLE ... [NO] INHERIT (`table_openrv`).
fn parent_of(cx: &Cx, rv: &ast::RangeVar) -> Result<Oid> {
    Ok(cx
        .cat
        .range_var_get_relid(
            cx.sp,
            rv.catalogname.as_deref(),
            rv.schemaname.as_deref(),
            &rv.relname,
            false,
        )?
        .unwrap())
}

/// `ATPrepChangeInherit`.
fn prep_change_inherit(cat: &CatalogSnapshot, child: Oid) -> Result<()> {
    let c = cat.rel(child).unwrap();
    if c.reloftype != 0 {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot change inheritance of typed table"
        ));
    }
    if c.relispartition {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot change inheritance of a partition"
        ));
    }
    Ok(())
}

/// ALTER TABLE ... INHERIT (`ATExecAddInherit` + `CreateInheritance`'s
/// checks, `MergeAttributesIntoExisting`, `MergeConstraintsIntoExisting`).
pub(crate) fn add_inherit(
    cx: &Cx,
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    child: Oid,
    rv: &ast::RangeVar,
) -> Result<CatalogSnapshot> {
    prep_change_inherit(cat, child)?;
    let parent = parent_of(cx, rv)?;
    let p = cat.rel(parent).unwrap();
    let c = cat.rel(child).unwrap();
    // ATSimplePermissions(AT_AddInherit, parent, table | partitioned | foreign)
    if !matches!(p.relkind, b'r' | b'p' | b'f') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "ALTER action %s cannot be performed on relation \"%s\"", "INHERIT", &p.relname
        )
        .detail(crate::tablecmds::relkind_detail(p.relkind), vec![]));
    }
    if !crate::aclchk::owns(ctx, p.relowner) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be owner of table %s", &p.relname
        ));
    }
    if parent < storage::xact::FIRST_NORMAL_OBJECT_ID
        || p.relnamespace == catalog::PG_CATALOG_NAMESPACE
    {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied: \"%s\" is a system catalog", &p.relname
        ));
    }
    let mine = ctx.session.temp_namespace(ctx.xact);
    if p.relpersistence == b't' && c.relpersistence != b't' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot inherit from temporary relation \"%s\"", &p.relname
        ));
    }
    if p.relpersistence == b't' && mine != Some(p.relnamespace) {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot inherit from temporary relation of another session"
        ));
    }
    if c.relpersistence == b't' && mine != Some(c.relnamespace) {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot inherit to temporary relation of another session"
        ));
    }
    if p.relkind == b'p' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot inherit from partitioned table \"%s\"", &rv.relname
        ));
    }
    if p.relispartition {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot inherit from a partition"
        ));
    }
    if cat.find_all_inheritors(child).contains(&parent) {
        return Err(error!(
            sqlstate::DUPLICATE_TABLE,
            "circular inheritance not allowed"
        )
        .detail(
            "\"%s\" is already a child of \"%s\".",
            errors::args![&rv.relname, &c.relname],
        ));
    }
    if cat.inheritance_parents(child).contains(&parent) {
        return Err(error!(
            sqlstate::DUPLICATE_TABLE,
            "relation \"%s\" would be inherited from more than once", &p.relname
        ));
    }
    // (FindTriggerIncompatibleWithInheritance)
    if let Some(t) = crate::trigger::incompatible_with_inheritance(cat, child) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "trigger \"%s\" prevents table \"%s\" from becoming an inheritance child",
            t,
            &c.relname
        )
        .detail(
            "ROW triggers with transition tables are not supported in inheritance hierarchies.",
            vec![],
        ));
    }

    merge_into_existing(cat, child, parent)?;
    cat.add_inheritance(ctx.xact, child, parent)
}

/// `MergeAttributesIntoExisting` + `MergeConstraintsIntoExisting`: the
/// checks that `child` can become a child of `parent`.
pub(crate) fn merge_into_existing(cat: &CatalogSnapshot, child: Oid, parent: Oid) -> Result<()> {
    let c = cat.rel(child).unwrap();
    // MergeAttributesIntoExisting
    for pa in cat.columns(parent).iter().filter(|a| !a.attisdropped) {
        let name = pa.attname.as_str();
        let Some(ca) = cat.attribute_by_name(child, name).filter(|a| a.attnum > 0) else {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "child table is missing column \"%s\"", name
            ));
        };
        if pa.atttypid != ca.atttypid || pa.atttypmod != ca.atttypmod {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "child table \"%s\" has different type for column \"%s\"", &c.relname, name
            ));
        }
        if pa.attcollation != ca.attcollation {
            return Err(error!(
                sqlstate::COLLATION_MISMATCH,
                "child table \"%s\" has different collation for column \"%s\"", &c.relname, name
            ));
        }
        if pa.attnotnull
            && !ca.attnotnull
            && cat
                .not_null_constraint(parent, pa.attnum)
                .is_some_and(|k| !k.connoinherit)
        {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "column \"%s\" in child table \"%s\" must be marked NOT NULL", name, &c.relname
            ));
        }
        // the child column must be generated if and only if the parent's is
        if pa.attgenerated != 0 && ca.attgenerated == 0 {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "column \"%s\" in child table must be a generated column", name
            ));
        }
        if ca.attgenerated != 0 && pa.attgenerated == 0 {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "column \"%s\" in child table must not be a generated column", name
            ));
        }
        if pa.attgenerated != 0 && ca.attgenerated != pa.attgenerated {
            let kind = |g| if g == b's' { "STORED" } else { "VIRTUAL" };
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "column \"%s\" inherits from generated column of different kind", name
            )
            .detail(
                "Parent column is %s, child column is %s.",
                errors::args![kind(pa.attgenerated), kind(ca.attgenerated)],
            ));
        }
    }
    // MergeConstraintsIntoExisting: CHECK constraints by name
    let mut pchecks: Vec<_> = cat
        .constraints_of(parent)
        .filter(|k| k.contype == b'c' && !k.connoinherit)
        .collect();
    pchecks.sort_by_key(|k| k.oid);
    for pc in pchecks {
        let Some(cc) = cat
            .constraints_of(child)
            .find(|k| k.contype == b'c' && k.conname == pc.conname)
        else {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "child table is missing constraint \"%s\"", &pc.conname
            ));
        };
        // constraints_equivalent compares the decompiled expressions: the
        // child's columns may be in another order
        let mut pe = string_to_node(pc.conbin.as_deref().unwrap_or_default())?;
        let map: Vec<i16> = (cat.columns(parent).iter())
            .map(|a| {
                (cat.attribute_by_name(child, &a.attname))
                    .filter(|_| !a.attisdropped)
                    .map_or(0, |c| c.attnum)
            })
            .collect();
        map_attnos(&mut pe, &map);
        if pe != string_to_node(cc.conbin.as_deref().unwrap_or_default())? {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "child table \"%s\" has different definition for check constraint \"%s\"",
                &c.relname,
                &pc.conname
            ));
        }
        if cc.connoinherit {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "constraint \"%s\" conflicts with non-inherited constraint on child table \"%s\"",
                &cc.conname,
                &c.relname
            ));
        }
        if pc.convalidated && cc.conenforced && !cc.convalidated {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "constraint \"%s\" conflicts with NOT VALID constraint on child table \"%s\"",
                &cc.conname,
                &c.relname
            ));
        }
        if pc.conenforced && !cc.conenforced {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "constraint \"%s\" conflicts with NOT ENFORCED constraint on child table \"%s\"",
                &cc.conname,
                &c.relname
            ));
        }
    }
    let mut pcons: Vec<_> = cat
        .constraints_of(parent)
        .filter(|k| k.contype == b'n' && !k.connoinherit)
        .collect();
    pcons.sort_by_key(|k| k.oid);
    for pc in pcons {
        let Some(&k) = pc.conkey.as_ref().and_then(|k| k.first()) else {
            continue;
        };
        let name = cat.attribute(parent, k).map_or("", |a| a.attname.as_str());
        let cc = cat
            .attribute_by_name(child, name)
            .and_then(|a| cat.not_null_constraint(child, a.attnum));
        let Some(cc) = cc else {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "column \"%s\" in child table \"%s\" must be marked NOT NULL", name, &c.relname
            ));
        };
        if cc.connoinherit {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "constraint \"%s\" conflicts with non-inherited constraint on child table \"%s\"",
                &cc.conname,
                &c.relname
            ));
        }
        if pc.convalidated && !cc.convalidated {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "constraint \"%s\" conflicts with NOT VALID constraint on child table \"%s\"",
                &cc.conname,
                &c.relname
            ));
        }
    }
    Ok(())
}

/// ALTER TABLE ... NO INHERIT (`ATExecDropInherit` + `RemoveInheritance`).
pub(crate) fn drop_inherit(
    cx: &Cx,
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    child: Oid,
    rv: &ast::RangeVar,
) -> Result<CatalogSnapshot> {
    prep_change_inherit(cat, child)?;
    let parent = parent_of(cx, rv)?;
    match cat.remove_inheritance(ctx.xact, child, parent)? {
        Some(s) => Ok(s),
        None => Err(error!(
            sqlstate::UNDEFINED_TABLE,
            "relation \"%s\" is not a parent of relation \"%s\"",
            cat.rel(parent).map_or("", |r| r.relname.as_str()),
            cat.rel(child).map_or("", |r| r.relname.as_str())
        )),
    }
}
