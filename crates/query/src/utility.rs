//! CREATE TABLE and DROP TABLE: the analysis side of parse_utilcmd.c
//! (`transformCreateStmt`, `transformColumnDefinition`), tablecmds.c
//! (`DefineRelation`, `RemoveRelations`, `DropErrorMsgNonExistent`,
//! `DropErrorMsgWrongType`) and heap.c `cookDefault`; the catalog rows are
//! written by `catalog::ddl`.
//!
//! The new catalog snapshot comes back to the caller, who uses it for the
//! rest of the transaction and publishes it at commit.
//!
//! Not here yet: TEMP/UNLOGGED, INHERITS, table constraints, CHECK/UNIQUE/
//! PRIMARY KEY, COLLATE, identity and generated columns, DROP ... CASCADE
//! of dependents (P2-10).

use crate::QueryCtx;
use crate::analyze::collate::assign_expr_collations;
use crate::analyze::{Cx, ParseState, not_supported};
use crate::exec::typeio::oid::UNKNOWN;
use crate::nodes::{Expr, out::node_to_string};
use catalog::CatalogSnapshot;
use catalog::{ColumnDef, CreateTable};
use errors::{PgError, Result, error, report, sqlstate};
use parser::ast::{self, ConstrType, ObjectType, Stmt, TableElt};
use storage::Oid;

/// Result columns and text-format rows.
pub type ResultRows = (Vec<crate::Column>, Vec<Vec<Option<String>>>);

/// A finished utility statement.
pub struct UtilityResult {
    pub tag: String,
    /// The catalogs after this statement, if it changed them.
    pub catalog: Option<CatalogSnapshot>,
    pub notices: Vec<PgError>,
    /// Rows to send (CALL with OUT parameters).
    pub rows: Option<ResultRows>,
}

/// Whether [`utility`] runs `stmt`.
pub fn handles_utility(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Create(_))
        || matches!(stmt, Stmt::Drop(d) if d.remove_type == ObjectType::Table)
        || crate::funccmds::handles(stmt)
}

/// Run CREATE TABLE or DROP TABLE in `ctx.xact`.
pub fn utility(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    if crate::funccmds::handles(stmt) {
        return crate::funccmds::run(sql, stmt, ctx);
    }
    let tag = match stmt {
        Stmt::Create(_) => "CREATE TABLE",
        _ => "DROP TABLE",
    };
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction", tag
        ));
    }
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        sql,
        params: None,
    };
    let mut r = UtilityResult {
        tag: tag.into(),
        catalog: None,
        notices: Vec::new(),
        rows: None,
    };
    match stmt {
        Stmt::Create(c) => r.catalog = create_table(&cx, c, ctx, &mut r.notices)?,
        Stmt::Drop(d) => r.catalog = drop_table(&cx, d, ctx, &mut r.notices)?,
        _ => unreachable!(),
    }
    Ok(r)
}

fn create_table(
    cx: &Cx,
    stmt: &ast::CreateStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let rv = &stmt.relation;
    let ps = ParseState::new(cx);
    match rv.relpersistence {
        b't' => return Err(ps.pos(not_supported("TEMPORARY tables"), rv.location)),
        b'u' => return Err(ps.pos(not_supported("UNLOGGED tables"), rv.location)),
        _ => {}
    }
    // RangeVarGetCreationNamespace
    if let Some(c) = &rv.catalogname
        && Some(c.as_str()) != cx.cat.database(cx.cat.db.oid).map(|d| d.datname.as_str())
    {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cross-database references are not implemented: \"%s.%s.%s\"",
            c,
            rv.schemaname.as_deref().unwrap_or_default(),
            &rv.relname
        ));
    }
    let namespace = match &rv.schemaname {
        Some(s) => cx
            .cat
            .lookup_explicit_namespace(cx.sp, s, false)
            .map_err(|e| ps.pos(e, rv.location))?
            .unwrap(),
        None => cx.sp.creation.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_SCHEMA,
                "no schema has been selected to create in"
            )
        })?,
    };
    if stmt.if_not_exists && cx.cat.rel_by_name(&rv.relname, namespace).is_some() {
        notices.push(report!(
            Notice,
            sqlstate::DUPLICATE_TABLE,
            "relation \"%s\" already exists, skipping",
            &rv.relname
        ));
        return Ok(None);
    }
    if !stmt.inh_relations.is_empty() {
        return Err(not_supported("INHERITS"));
    }
    let mut ps = ps;
    let mut columns = Vec::new();
    for elt in &stmt.table_elts {
        let col = match elt {
            TableElt::ColumnDef(c) => c,
            TableElt::Constraint(c) => {
                return Err(ps.pos(not_supported("table constraints"), c.location));
            }
            TableElt::TableLikeClause(l) => {
                return Err(ps.pos(not_supported("LIKE"), l.relation.location));
            }
        };
        // transformColumnType
        let (typid, typmod) = ps.typename_type_id_and_mod(&col.type_name)?;
        if let Some(c) = &col.coll_clause {
            return Err(ps.pos(not_supported("COLLATE in column definitions"), c.location));
        }
        let (mut not_null, mut nullable, mut saw_default) = (false, false, false);
        for c in &col.constraints {
            let conflict = || {
                ps.pos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "conflicting NULL/NOT NULL declarations for column \"%s\" of table \"%s\"",
                        &col.colname,
                        &rv.relname
                    ),
                    c.location,
                )
            };
            match c.contype {
                ConstrType::Null => {
                    if not_null {
                        return Err(conflict());
                    }
                    nullable = true;
                }
                ConstrType::NotNull => {
                    if nullable {
                        return Err(conflict());
                    }
                    not_null = true;
                }
                ConstrType::Default => {
                    if saw_default {
                        return Err(ps.pos(
                            error!(
                                sqlstate::SYNTAX_ERROR,
                                "multiple default values specified for column \"%s\" of table \"%s\"",
                                &col.colname,
                                &rv.relname
                            ),
                            c.location,
                        ));
                    }
                    saw_default = true;
                }
                _ => return Err(ps.pos(not_supported("this column constraint"), c.location)),
            }
        }
        let mut default = None;
        for c in &col.constraints {
            if c.contype == ConstrType::Default
                && let Some(raw) = &c.raw_expr
            {
                default = cook_default(&mut ps, raw, &col.colname, typid, typmod)?;
            }
        }
        columns.push(ColumnDef {
            name: col.colname.clone(),
            typid,
            typmod,
            ndims: col.type_name.array_bounds.len() as i16,
            collation: None,
            not_null,
            default_deps: match &default {
                Some(e) => expr_references(cx.cat, e)?,
                None => Vec::new(),
            },
            default: default.as_ref().map(node_to_string),
        });
    }
    let def = CreateTable {
        name: rv.relname.clone(),
        namespace,
        owner: ctx.role,
        columns,
    };
    let (_, snap) = cx.cat.create_table(ctx.xact, &def)?;
    Ok(Some(snap))
}

/// `cookDefault`. `None` for a NULL constant, which is no default at all
/// (`AddRelationNewConstraints` skips it).
fn cook_default(
    ps: &mut ParseState,
    raw: &ast::Node,
    col: &str,
    typid: u32,
    typmod: i32,
) -> Result<Option<Expr>> {
    let e = ps.with_kind(crate::analyze::ExprKind::ColumnDefault, |ps| {
        ps.transform_expr(raw)
    })?;
    let t = e.typ();
    let cooked = ps.cx.coerce_to_target_type(
        e,
        t,
        typid,
        typmod,
        crate::analyze::CoercionContext::Assignment,
        ast::CoercionForm::ImplicitCast,
        -1,
    )?;
    match cooked {
        // No position: cookDefault reports it without one.
        None => Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "column \"%s\" is of type %s but default expression is of type %s",
            col,
            ps.cx.format_type(typid),
            ps.cx.format_type(if t == 0 { UNKNOWN } else { t })
        )
        .hint("You will need to rewrite or cast the expression.", vec![])),
        Some(Expr::Const(c)) if c.value.is_none() => Ok(None),
        Some(mut e) => {
            assign_expr_collations(ps.cx.cat, &mut e);
            Ok(Some(e))
        }
    }
}

/// `find_expr_references_walker` + `eliminate_duplicate_dependencies`
/// (dependency.c) for an expression without Vars: the objects it uses,
/// `(classid, objid, objsubid)`, sorted.
pub(crate) fn expr_references(cat: &CatalogSnapshot, e: &Expr) -> Result<Vec<(Oid, Oid, i32)>> {
    const PG_TYPE: Oid = 1247;
    const PG_PROC: Oid = 1255;
    const PG_CLASS: Oid = 1259;
    const PG_NAMESPACE: Oid = 2615;
    const PG_OPERATOR: Oid = 2617;
    const PG_COLLATION: Oid = 3456;
    const DEFAULT_COLLATION_OID: Oid = 100;
    fn walk(cat: &CatalogSnapshot, e: &Expr, out: &mut Vec<(Oid, Oid, i32)>) -> Result<()> {
        let mut add = |class, obj| out.push((class, obj, 0));
        let mut typ_coll = |t: Oid, c: Oid| {
            add(PG_TYPE, t);
            if c != 0 && c != DEFAULT_COLLATION_OID {
                add(PG_COLLATION, c);
            }
        };
        match e {
            Expr::Const(c) => {
                typ_coll(c.consttype, c.constcollid);
                if let Some(types::Datum::ByVal(w)) = &c.value {
                    let o = *w as Oid;
                    let found = match c.consttype {
                        24 | 2202 => cat.proc(o).map(|_| PG_PROC),
                        2203 | 2204 => cat.oper(o).map(|_| PG_OPERATOR),
                        2205 => cat.rel(o).map(|_| PG_CLASS),
                        2206 => cat.typ(o).map(|_| PG_TYPE),
                        4191 => cat.collation(o).map(|_| PG_COLLATION),
                        4089 => cat.namespace(o).map(|_| PG_NAMESPACE),
                        // ponytail: regconfig/regdictionary constants record no
                        // dependency (the text search catalogs aren't loaded).
                        4096 | 6490 => {
                            let t = if c.consttype == 4096 {
                                "regrole"
                            } else {
                                "regdatabase"
                            };
                            return Err(error!(
                                sqlstate::FEATURE_NOT_SUPPORTED,
                                "constant of the type %s cannot be used here", t
                            ));
                        }
                        _ => None,
                    };
                    if let Some(class) = found {
                        out.push((class, o, 0));
                    }
                }
            }
            Expr::Func(f) => add(PG_PROC, f.funcid),
            Expr::Op(o) => add(PG_OPERATOR, o.opno),
            Expr::ScalarArrayOp(o) => add(PG_OPERATOR, o.opno),
            Expr::Relabel(r) => typ_coll(r.resulttype, r.resultcollid),
            Expr::CoerceViaIO(r) => typ_coll(r.resulttype, r.resultcollid),
            Expr::ArrayCoerce(r) => typ_coll(r.resulttype, r.resultcollid),
            Expr::CoerceToDomain(d) => add(PG_TYPE, d.resulttype),
            Expr::NextValue(n) => add(PG_CLASS, n.seqid),
            _ => {}
        }
        for c in e.children() {
            walk(cat, c, out)?;
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(cat, e, &mut out)?;
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// `DropErrorMsgWrongType`'s hints, by the relkind found.
fn wrong_kind_hint(relkind: u8) -> Option<&'static str> {
    Some(match relkind {
        b'S' => "Use DROP SEQUENCE to remove a sequence.",
        b'v' => "Use DROP VIEW to remove a view.",
        b'm' => "Use DROP MATERIALIZED VIEW to remove a materialized view.",
        b'i' | b'I' => "Use DROP INDEX to remove an index.",
        b'c' => "Use DROP TYPE to remove a type.",
        b'f' => "Use DROP FOREIGN TABLE to remove a foreign table.",
        _ => return None,
    })
}

/// `RemoveRelations` for DROP TABLE: look every name up, then drop them.
fn drop_table(
    cx: &Cx,
    stmt: &ast::DropStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let mut relids = Vec::new();
    for obj in &stmt.objects {
        // DROP TABLE objects are name lists (List of String).
        let ast::Node::List(names) = obj else {
            return Err(not_supported("this DROP target"));
        };
        let names: Vec<&str> = names
            .iter()
            .filter_map(|n| match n {
                ast::Node::String(s) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        let (schema, relname) = cat.deconstruct_qualified_name(&names)?;
        let nsp = match schema {
            Some(s) => cat.lookup_explicit_namespace(cx.sp, s, true)?,
            None => None,
        };
        let relid = match (schema, nsp) {
            (Some(_), Some(n)) => cat.rel_by_name(relname, n).map(|r| r.oid),
            (Some(_), None) => None,
            (None, _) => cat.relname_get_relid(cx.sp, relname),
        };
        let Some(relid) = relid else {
            // DropErrorMsgNonExistent
            match (schema, nsp) {
                (Some(s), None) if stmt.missing_ok => notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "schema \"%s\" does not exist, skipping",
                    s
                )),
                (Some(s), None) => {
                    return Err(error!(
                        sqlstate::UNDEFINED_SCHEMA,
                        "schema \"%s\" does not exist", s
                    ));
                }
                _ if stmt.missing_ok => notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "table \"%s\" does not exist, skipping",
                    relname
                )),
                _ => {
                    return Err(error!(
                        sqlstate::UNDEFINED_TABLE,
                        "table \"%s\" does not exist", relname
                    ));
                }
            }
            continue;
        };
        let rel = cat.rel(relid).unwrap();
        // RangeVarCallbackForDropRelation
        if rel.relkind != b'r' && rel.relkind != b'p' {
            let mut e = error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not a table", relname
            );
            if let Some(h) = wrong_kind_hint(rel.relkind) {
                e = e.hint(h, vec![]);
            }
            return Err(e);
        }
        if !ctx.superuser && rel.relowner != ctx.role {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be owner of table %s", relname
            ));
        }
        relids.push(relid);
    }
    let mut snap: Option<CatalogSnapshot> = None;
    for relid in relids {
        let cur = snap.as_ref().unwrap_or(cat);
        let next = cur.drop_table(ctx.xact, relid)?;
        ctx.xact.command_counter_increment()?;
        snap = Some(next);
    }
    Ok(snap)
}
