//! Table inheritance, DDL side: CREATE TABLE ... INHERITS column merging
//! (tablecmds.c `MergeAttributes`, `MergeInheritedAttribute`,
//! `MergeChildAttribute`) and the parents' checks of `DefineRelation`.
//! The pg_inherits rows are written by `catalog::ddl`.
//!
//! Not here: CHECK constraints (we have no CHECK DDL yet), storage and
//! compression clauses, generated and identity columns, partitions.

use crate::QueryCtx;
use crate::analyze::{Cx, format_type_with_typemod};
use crate::nodes::read::string_to_node;
use crate::utility::expr_references;
use catalog::ColumnDef;
use errors::{Result, error, report, sqlstate};
use parser::ast;
use storage::Oid;

/// What MergeAttributes gives `DefineRelation`.
pub(crate) struct Merged {
    pub columns: Vec<ColumnDef>,
    pub parents: Vec<Oid>,
    /// The parents' NOT NULL constraints, `(attnum here, name)`.
    pub not_nulls: Vec<(i16, String)>,
}

/// `DefineRelation`'s parent lookups, then `MergeAttributes`.
pub(crate) fn merge_attributes(
    cx: &Cx,
    ctx: &QueryCtx,
    supers: &[ast::RangeVar],
    columns: Vec<ColumnDef>,
    persistence: u8,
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
    for &parent in &parents {
        let rel = cat.rel(parent).unwrap();
        let name = rel.relname.as_str();
        if rel.relkind == b'p' {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "cannot inherit from partitioned table \"%s\"", name
            ));
        }
        if rel.relispartition {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "cannot inherit from partition \"%s\"", name
            ));
        }
        if rel.relkind != b'r' && rel.relkind != b'f' {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "inherited relation \"%s\" is not a table or foreign table", name
            ));
        }
        if persistence != b't' && rel.relpersistence == b't' {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "cannot inherit from temporary relation \"%s\"", name
            ));
        }
        if rel.relpersistence == b't'
            && ctx.session.temp_namespace(ctx.xact) != Some(rel.relnamespace)
        {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "cannot inherit from temporary relation of another session"
            ));
        }
        if !ctx.superuser && rel.relowner != ctx.role {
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
                        default: None,
                        default_deps: Vec::new(),
                        inhcount: 1,
                        is_local: false,
                    });
                    defaults.push(None);
                    inh.len() - 1
                }
            };
            map[a.attnum as usize - 1] = at as i16 + 1;
            if a.atthasdef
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
        if let Some(Ok(adbin)) = d {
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
        def.not_null |= new.not_null;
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
    Ok(Merged {
        columns: inh,
        parents,
        not_nulls,
    })
}

/// `equal()` of two stored expressions.
fn same_expr(a: &str, b: &str) -> Result<bool> {
    Ok(a == b || string_to_node(a)? == string_to_node(b)?)
}

/// `get_collation_name`.
fn coll_name(cx: &Cx, coll: Oid) -> String {
    cx.cat
        .collation(coll)
        .map_or(String::new(), |c| c.collname.clone())
}
