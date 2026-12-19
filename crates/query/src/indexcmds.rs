//! CREATE INDEX, DROP INDEX and REINDEX (src/backend/commands/
//! indexcmds.c `DefineIndex`, `ComputeIndexAttrs`, `ResolveOpClass`,
//! `ChooseIndexName`, `ChooseIndexColumnNames`, `CheckPredicate`,
//! `ReindexIndex`/`ReindexTable`; parse_utilcmd.c `transformIndexStmt`;
//! catalog/index.c `index_build`, `reindex_index`; tablecmds.c
//! `RemoveRelations` for indexes), and keeping indexes up to date as rows
//! are written (executor/execIndexing.c `ExecOpenIndices`,
//! `ExecInsertIndexTuples`, `FormIndexDatum`; access/index/genam.c
//! `BuildIndexValueDescription`).
//!
//! CREATE INDEX, REINDEX and DROP INDEX CONCURRENTLY run in phases, each
//! committed, blocking no writer (any access method; temporary tables
//! build the plain way). Index expressions in error
//! details show the index column's name, not the deparsed expression.

use crate::QueryCtx;
use crate::analyze::collate::try_assign_expr_collations;
use crate::analyze::{Cx, ExprKind, ParseState, not_supported};
use crate::exec::expr::{ExprState, Layout, Row, compile};
use crate::exec::{ExecCx, typeio};
use crate::nodes::Expr;
use crate::nodes::out::{list_to_string, node_to_string};
use crate::utility::{UtilityResult, reloptions_for};
use catalog::{CatalogSnapshot, CreateIndex, INDOPTION_DESC, INDOPTION_NULLS_FIRST, IndexColumn};
use errors::{Arg, PgError, Result, error, report, sqlstate};
use parser::ast::{self, Node, ObjectType, ReindexObjectType, SortByDir, SortByNulls, Stmt};
use storage::nbtree::{self, BtIndex};
use storage::{Oid, RelFileLocator, Tid};
use types::Datum;

const PG_CLASS: Oid = 1259;
const PG_TYPE: Oid = 1247;
const BOOL: Oid = 16;
const NAMEDATALEN: usize = 64;
const ANYELEMENT: Oid = 2283;
const ANYARRAY: Oid = 2277;

/// Whether [`run`] handles `stmt`.
pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Index(_) | Stmt::Reindex(_) => true,
        Stmt::Drop(d) => d.remove_type == ObjectType::Index,
        _ => false,
    }
}

pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let tag = match stmt {
        Stmt::Index(_) => "CREATE INDEX",
        Stmt::Reindex(_) => "REINDEX",
        _ => "DROP INDEX",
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
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let mut notices = Vec::new();
    let catalog = match stmt {
        Stmt::Index(s) => define_index(&cx, s, ctx, &mut notices, false)?,
        Stmt::Reindex(s) => reindex(&cx, s, ctx, &mut notices)?,
        Stmt::Drop(d) => drop_index(&cx, d, ctx, &mut notices)?,
        _ => unreachable!(),
    };
    Ok(UtilityResult {
        tag: tag.into(),
        catalog,
        notices,
        rows: None,
    })
}

/// Btree reloptions (reloptions.c, `RELOPT_KIND_BTREE`).
pub(crate) fn btree_option(name: &str) -> Option<(u8, f64, f64)> {
    Some(match name {
        "fillfactor" => (b'i', 10.0, 100.0),
        "deduplicate_items" => (b'b', 0.0, 0.0),
        "vacuum_cleanup_index_scale_factor" => (b'r', 0.0, 1e10),
        _ => return None,
    })
}

/// GiST reloptions (reloptions.c, `RELOPT_KIND_GIST`).
pub(crate) fn gist_option(name: &str) -> Option<(u8, f64, f64)> {
    Some(match name {
        "fillfactor" => (b'i', 10.0, 100.0),
        "buffering" => (b'e', 0.0, 0.0),
        _ => return None,
    })
}

/// BRIN reloptions (reloptions.c, `RELOPT_KIND_BRIN`).
pub(crate) fn brin_option(name: &str) -> Option<(u8, f64, f64)> {
    Some(match name {
        "pages_per_range" => (b'i', 1.0, 131072.0),
        "autosummarize" => (b'b', 0.0, 0.0),
        _ => return None,
    })
}

/// Hash reloptions (reloptions.c, `RELOPT_KIND_HASH`).
pub(crate) fn hash_option(name: &str) -> Option<(u8, f64, f64)> {
    (name == "fillfactor").then_some((b'i', 10.0, 100.0))
}

/// GIN reloptions (reloptions.c, `RELOPT_KIND_GIN`).
pub(crate) fn gin_option(name: &str) -> Option<(u8, f64, f64)> {
    Some(match name {
        "fastupdate" => (b'b', 0.0, 0.0),
        "gin_pending_list_limit" => (b'i', 64.0, i32::MAX as f64),
        _ => return None,
    })
}

/// indexcmds.c `makeObjectName`'s cousin `ChooseRelationName`: a name
/// unused in `nsp`, with a number after `label` if needed.
pub(crate) fn choose_relation_name(
    cat: &CatalogSnapshot,
    name1: &str,
    name2: &str,
    label: &str,
    nsp: Oid,
    isconstraint: bool,
) -> String {
    let mut pass = 0;
    let mut modlabel = label.to_string();
    loop {
        let n = catalog::make_object_name(name1, name2, &modlabel, cat.encoding());
        if cat.rel_by_name(&n, nsp).is_none()
            && !(isconstraint
                && cat
                    .rows
                    .constraint
                    .iter()
                    .any(|k| k.conname == n && k.connamespace == nsp))
        {
            return n;
        }
        pass += 1;
        modlabel = format!("{label}{pass}");
    }
}

/// `ChooseIndexNameAddition`.
fn index_name_addition(colnames: &[String], enc: &str) -> String {
    let mut buf = String::new();
    for n in colnames {
        if !buf.is_empty() {
            buf.push('_');
        }
        buf.push_str(types::mb::clip_stored(n, NAMEDATALEN - 1, enc).0);
        if types::mb::stored_len(&buf, enc) >= NAMEDATALEN {
            break;
        }
    }
    buf
}

/// `ChooseIndexColumnNames`.
fn index_column_names(elems: &[&ast::IndexElem], enc: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in elems {
        let orig = e
            .indexcolname
            .clone()
            .or_else(|| e.name.clone())
            .or_else(|| {
                e.expr
                    .as_ref()
                    .and_then(crate::analyze::target::figure_index_colname)
            })
            .unwrap_or_else(|| "expr".into());
        let mut cur = orig.clone();
        let mut i = 1;
        while out.contains(&cur) {
            let nbuf = i.to_string();
            let head = types::mb::clip_stored(&orig, NAMEDATALEN - 1 - nbuf.len(), enc).0;
            cur = format!("{head}{nbuf}");
            i += 1;
        }
        out.push(cur);
    }
    out
}

/// `contain_mutable_functions`.
pub(crate) fn is_mutable(cat: &CatalogSnapshot, e: &Expr) -> bool {
    crate::inline::volatility(cat, e) != b'i'
}

/// A `COLLATE` name's collation (`get_collation_oid`).
pub(crate) fn collation_oid(
    cat: &CatalogSnapshot,
    sp: &catalog::SearchPath,
    names: &[String],
) -> Result<Oid> {
    let enc = cat.database(cat.db.oid).map_or(6, |d| d.encoding);
    let find = |nsp: Oid, n: &str| {
        cat.collation_by_name(n, enc, nsp)
            .or_else(|| cat.collation_by_name(n, -1, nsp))
            .map(|c| c.oid)
    };
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let (schema, n) = cat.deconstruct_qualified_name(&refs)?;
    let found = match schema {
        Some(s) => match cat.lookup_explicit_namespace(sp, s, false)? {
            Some(nsp) => find(nsp, n),
            None => None,
        },
        None => sp.path.iter().find_map(|&nsp| find(nsp, n)),
    };
    found.ok_or_else(|| {
        error!(
            sqlstate::UNDEFINED_OBJECT,
            "collation \"%s\" for encoding \"%s\" does not exist",
            names.join("."),
            catalog::encoding_name(enc)
        )
    })
}

/// `ResolveOpClass` for access method `am` (named `amname`).
pub(crate) fn resolve_opclass_am(
    cx: &Cx,
    names: &[String],
    typ: Oid,
    am: Oid,
    amname: &str,
) -> Result<Oid> {
    let cat = cx.cat;
    if names.is_empty() {
        return cat.default_opclass(typ, am)?.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "data type %s has no default operator class for access method \"%s\"",
                cx.format_type(typ),
                amname
            )
            .hint(
                "You must specify an operator class for the index or define a default operator class for the data type.",
                vec![],
            )
        });
    }
    let strs: Vec<&str> = names.iter().map(String::as_str).collect();
    let (schema, name) = cat.deconstruct_qualified_name(&strs)?;
    let found = match schema {
        Some(s) => {
            let nsp = cat.lookup_explicit_namespace(cx.sp, s, false)?.unwrap();
            cat.opclass_by_name(am, name, nsp)
        }
        None => {
            let o = (cx.sp.path.iter()).find_map(|&n| cat.opclass_by_name(am, name, n));
            if o.is_none() {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "operator class \"%s\" does not exist for access method \"%s\"", name, amname
                ));
            }
            o
        }
    };
    let Some(o) = found else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "operator class \"%s\" does not exist for access method \"%s\"",
            names.join("."),
            amname
        ));
    };
    if !cat.is_binary_coercible(typ, o.opcintype) {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "operator class \"%s\" does not accept data type %s",
            names.join("."),
            cx.format_type(typ)
        ));
    }
    Ok(o.oid)
}

/// What an expression or predicate depends on: the table's columns and
/// the rest (`find_expr_references_walker`).
pub(crate) fn deps_of(cat: &CatalogSnapshot, relid: Oid, e: &Expr) -> Result<Vec<(Oid, Oid, i32)>> {
    let mut out = crate::utility::expr_references(cat, e)?;
    for v in e.vars() {
        out.push((PG_CLASS, relid, v.varattno as i32));
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// `DefineIndex` (no constraint).
/// `alter`: an ALTER TABLE ADD CONSTRAINT (`is_alter_table`).
pub(crate) fn define_index(
    cx: &Cx,
    stmt: &ast::IndexStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
    alter: bool,
) -> Result<Option<CatalogSnapshot>> {
    define_index_with(cx, stmt, ctx, notices, alter, None, true, true)
}

/// Already-cooked index expressions and predicate (a cloned index of
/// CREATE TABLE LIKE: `IndexStmt.transformed`); the statement's own
/// expression nodes are placeholders then.
pub(crate) struct CookedIndex {
    pub exprs: Vec<Expr>,
    pub pred: Option<Expr>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn define_index_with(
    cx: &Cx,
    stmt: &ast::IndexStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
    alter: bool,
    cooked: Option<&CookedIndex>,
    build: bool,
    // false for an index re-made by ALTER TYPE: no CREATE check on its tablespace
    check_rights: bool,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let rv = stmt.relation.as_ref().expect("CREATE INDEX relation");
    let relid = cat
        .range_var_get_relid(
            cx.sp,
            rv.catalogname.as_deref(),
            rv.schemaname.as_deref(),
            &rv.relname,
            false,
        )?
        .unwrap();
    // DefineIndex: ShareLock keeps writers out while the index is built;
    // CONCURRENTLY (not on a temporary table) lets them in and builds in
    // phases ([`build_concurrently`]).
    let concurrent = stmt.concurrent
        && ctx.session.xact_end.is_some()
        && cat.rel(relid).is_some_and(|r| r.relpersistence != b't');
    if stmt.concurrent && !concurrent {
        // (the writers there are go first, so newcomers don't queue
        // behind the ShareLock meanwhile)
        crate::lockcmds::wait_for_lockers(ctx, relid, storage::lmgr::SHARE, 0)?;
    }
    let mode = if concurrent {
        storage::lmgr::SHARE_UPDATE_EXCLUSIVE
    } else {
        storage::lmgr::SHARE
    };
    crate::lockcmds::lock_rel(ctx, relid, mode)?;
    let rel = cat.rel(relid).unwrap().clone();
    if !crate::aclchk::owns(ctx, rel.relowner) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be owner of table %s", &rel.relname
        ));
    }
    // RangeVarCallbackOwnsRelation
    if crate::tablecmds::is_system_class(cat, relid)
        && !ctx.guc.guc().bool("allow_system_table_mods")
    {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied: \"%s\" is a system catalog", &rel.relname
        ));
    }
    let nkey = stmt.index_params.len();
    let all: Vec<&ast::IndexElem> = (stmt.index_params.iter())
        .chain(&stmt.index_including_params)
        .collect();
    if nkey == 0 {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "must specify at least one column"
        ));
    }
    if all.len() > nbtree::INDEX_MAX_KEYS {
        return Err(error!(
            sqlstate::TOO_MANY_COLUMNS,
            "cannot use more than %d columns in an index",
            nbtree::INDEX_MAX_KEYS as i32
        ));
    }
    match rel.relkind {
        b'r' | b'm' => {}
        b'p' => {
            // (stmt.concurrent, so temporary tables get it too)
            if stmt.concurrent {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot create index on partitioned table \"%s\" concurrently", &rel.relname
                ));
            }
            // CREATE INDEX names the table it was given
            if stmt.unique
                && !alter
                && rv.inh
                && let Some(e) = unique_foreign_partition_error(cat, relid, false)
            {
                return Err(e);
            }
        }
        k => {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "cannot create index on relation \"%s\"", &rel.relname
            )
            .detail(crate::tablecmds::relkind_detail(k), vec![]));
        }
    }
    if crate::tablecmds::others_temp(cat, ctx, relid) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot create indexes on temporary tables of other sessions"
        ));
    }
    if !alter {
        crate::trigger::check_not_in_use(ctx, relid, "CREATE INDEX")?;
    }
    let exclusion = !stmt.exclude_op_names.is_empty() || stmt.iswithoutoverlaps;
    let namespace = rel.relnamespace;
    // reset_default_tblspc: as if default_tablespace were empty
    let tablespace = if stmt.reset_default_tblspc && stmt.table_space.is_none() {
        0
    } else {
        crate::utility::relation_tablespace_for(
            cx,
            ctx,
            stmt.table_space.as_deref(),
            rel.relpersistence,
            rel.relkind == b'p',
            None,
            check_rights,
        )?
    };
    let colnames = index_column_names(&all, cat.encoding());
    let name = match &stmt.idxname {
        Some(n) => n.clone(),
        None if stmt.primary => {
            choose_relation_name(cat, &rel.relname, "", "pkey", namespace, true)
        }
        None if !stmt.exclude_op_names.is_empty() => choose_relation_name(
            cat,
            &rel.relname,
            &index_name_addition(&colnames, cat.encoding()),
            "excl",
            namespace,
            true,
        ),
        None if stmt.isconstraint => choose_relation_name(
            cat,
            &rel.relname,
            &index_name_addition(&colnames, cat.encoding()),
            "key",
            namespace,
            true,
        ),
        None => choose_relation_name(
            cat,
            &rel.relname,
            &index_name_addition(&colnames, cat.encoding()),
            "idx",
            namespace,
            false,
        ),
    };
    let mut am = stmt.access_method.as_deref().unwrap_or("btree");
    // matches src/backend/commands/indexcmds.c DefineIndex: RTREE becomes GIST
    if am == "rtree" && cat.am_by_name(am).is_none() {
        notices.push(report!(
            Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            "substituting access method \"gist\" for obsolete method \"rtree\""
        ));
        am = "gist";
    }
    let Some(am_oid) = cat.am_by_name(am).map(|a| a.oid) else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "access method \"%s\" does not exist", am
        ));
    };
    let kind = cat.am_kind(am_oid);
    let gin = kind == crate::ginutil::GIN_AM_OID;
    let gist = kind == crate::gistutil::GIST_AM_OID;
    let hash = kind == storage::hash::HASH_AM_OID;
    let spgist = kind == storage::spgist::SPGIST_AM_OID;
    let brin = kind == crate::brinutil::BRIN_AM_OID;
    // an extension's access method: its IndexAmRoutine
    let ext_am = cat.index_am(am_oid);
    let ext = ext_am.map(|a| a.flags());
    let bloom = ext.is_some();
    if kind != crate::analyze::BTREE_AM_OID && !gin && !gist && !hash && !spgist && !brin && !bloom
    {
        return Err(not_supported(
            "index access methods other than btree, gin, gist, hash, spgist and brin",
        ));
    }
    let no_support = |m: &'static str| {
        PgError::new(
            errors::Severity::Error,
            sqlstate::FEATURE_NOT_SUPPORTED,
            m,
            errors::args![am],
        )
    };
    // DefineIndex: exclusion needs amgettuple
    if exclusion && (gin || bloom) {
        return Err(no_support(
            "access method \"%s\" does not support exclusion constraints",
        ));
    }
    if stmt.iswithoutoverlaps && !gist {
        return Err(no_support(
            "access method \"%s\" does not support WITHOUT OVERLAPS constraints",
        ));
    }
    if gist && stmt.unique && !stmt.iswithoutoverlaps {
        return Err(PgError::new(
            errors::Severity::Error,
            sqlstate::FEATURE_NOT_SUPPORTED,
            "access method \"%s\" does not support unique indexes",
            errors::args![am],
        ));
    }
    if gin || hash || spgist || brin || bloom {
        // DefineIndex: what the AM can't do (amcanunique, amcaninclude,
        // amcanmulticol)
        let no = |m: &'static str| {
            PgError::new(
                errors::Severity::Error,
                sqlstate::FEATURE_NOT_SUPPORTED,
                m,
                errors::args![am],
            )
        };
        if stmt.unique && ext.is_none_or(|f| !f.canunique) {
            return Err(no("access method \"%s\" does not support unique indexes"));
        }
        if !spgist && ext.is_none_or(|f| !f.caninclude) && !stmt.index_including_params.is_empty() {
            return Err(no("access method \"%s\" does not support included columns"));
        }
        if (hash || spgist || ext.is_some_and(|f| !f.canmulticol)) && nkey > 1 {
            return Err(no(
                "access method \"%s\" does not support multicolumn indexes",
            ));
        }
    }
    // transformIndexStmt: the predicate and the expressions, against the
    // table alone.
    let mut ps = ParseState::new(cx);
    let relrv = ast::RangeVar {
        catalogname: None,
        schemaname: cat.namespace(namespace).map(|n| n.nspname.clone()),
        relname: rel.relname.clone(),
        inh: false,
        relpersistence: rel.relpersistence,
        alias: None,
        location: -1,
    };
    let ns = ps.add_relation(&relrv)?;
    ps.namespace.push(ns);
    let mut cooked_exprs = cooked.map(|c| c.exprs.iter());
    let pred = match &stmt.where_clause {
        Some(_) if cooked.is_some() => cooked.and_then(|c| c.pred.clone()),
        Some(w) => {
            let e = ps.with_kind(ExprKind::IndexPredicate, |ps| ps.transform_expr(w))?;
            let mut e = ps.cx.coerce_to_boolean(e, "WHERE")?;
            try_assign_expr_collations(cx, &mut e)?;
            if is_mutable(cat, &e) {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "functions in index predicate must be marked IMMUTABLE"
                ));
            }
            Some(e)
        }
        None => None,
    };
    let ext_option = ext_am.map(crate::extam::option_kind);
    let options = reloptions_for(
        &[],
        &stmt.options,
        false,
        if let Some(o) = &ext_option {
            o
        } else if gin {
            &gin_option
        } else if gist {
            &gist_option
        } else if hash || spgist {
            &hash_option
        } else if brin {
            &brin_option
        } else {
            &btree_option
        },
    )?;
    // ComputeIndexAttrs
    let mut columns = Vec::new();
    let mut exclop: Vec<Oid> = Vec::new();
    let mut attoptions: Vec<String> = Vec::new();
    let mut exprs: Vec<Expr> = Vec::new();
    for (i, elem) in all.iter().enumerate() {
        let iskey = i < nkey;
        let loc = elem.location;
        let (attnum, typid, mut collation, typmod, heap_att) = if let Some(n) = &elem.name {
            let a = cat
                .attributes(relid)
                .iter()
                .find(|a| a.attname == *n && !a.attisdropped)
                .ok_or_else(|| {
                    ps.pos(
                        if stmt.isconstraint {
                            error!(
                                sqlstate::UNDEFINED_COLUMN,
                                "column \"%s\" named in key does not exist", n
                            )
                        } else {
                            error!(
                                sqlstate::UNDEFINED_COLUMN,
                                "column \"%s\" does not exist", n
                            )
                        },
                        loc,
                    )
                })?;
            (
                a.attnum,
                a.atttypid,
                a.attcollation,
                a.atttypmod,
                Some(a.clone()),
            )
        } else {
            let raw = elem.expr.as_ref().unwrap();
            if !iskey {
                return Err(ps.pos(
                    error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "expressions are not supported in included columns"
                    ),
                    loc,
                ));
            }
            let mut e = match cooked_exprs.as_mut() {
                Some(it) => it.next().cloned().expect("cooked index expression"),
                None => {
                    let mut e =
                        ps.with_kind(ExprKind::IndexExpression, |ps| ps.transform_expr(raw))?;
                    try_assign_expr_collations(cx, &mut e)?;
                    e
                }
            };
            let (t, c, m) = (e.typ(), e.collation(), e.typmod());
            // Strip any top-level COLLATE: "x COLLATE y" and "(x COLLATE y)"
            // are alike, and a bare column stays a plain column.
            while let Expr::Collate(k) = e {
                e = *k.arg;
            }
            match &e {
                Expr::Var(v) if v.varattno != 0 => {
                    let a = cat.attribute(relid, v.varattno).unwrap().clone();
                    (v.varattno, t, c, m, Some(a))
                }
                _ => {
                    if is_mutable(cat, &e) {
                        return Err(ps.pos(
                            error!(
                                sqlstate::INVALID_OBJECT_DEFINITION,
                                "functions in index expression must be marked IMMUTABLE"
                            ),
                            loc,
                        ));
                    }
                    exprs.push(e);
                    (0, t, c, m, None)
                }
            }
        };
        if attnum < 0 {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "index creation on system columns is not supported"
            ));
        }
        if heap_att.as_ref().is_some_and(|a| a.attgenerated == b'v') {
            return Err(if stmt.primary {
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "primary keys on virtual generated columns are not supported"
                )
            } else if stmt.isconstraint {
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "unique constraints on virtual generated columns are not supported"
                )
            } else {
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "indexes on virtual generated columns are not supported"
                )
            });
        }
        let ty = cat.typ(typid).unwrap();
        // ConstructTupleDescriptor: CheckAttributeType of an expression column
        if attnum == 0 && ty.typtype == b'p' {
            let name = (elem.indexcolname.clone())
                .or_else(|| {
                    (elem.expr.as_ref()).and_then(crate::analyze::target::figure_index_colname)
                })
                .unwrap_or_else(|| "expr".into());
            return Err(error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "column \"%s\" has pseudo-type %s",
                name,
                cx.format_type(typid)
            ));
        }
        let (mut opclass, mut option) = (0, 0i16);
        if !iskey {
            let bad = |m: &'static str| {
                ps.pos(
                    PgError::new(
                        errors::Severity::Error,
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        m,
                        vec![],
                    ),
                    loc,
                )
            };
            if !elem.collation.is_empty() {
                return Err(bad("including column does not support a collation"));
            }
            if !elem.opclass.is_empty() {
                return Err(bad("including column does not support an operator class"));
            }
            if elem.ordering != SortByDir::Default {
                return Err(bad("including column does not support ASC/DESC options"));
            }
            if elem.nulls_ordering != SortByNulls::Default {
                return Err(bad(
                    "including column does not support NULLS FIRST/LAST options",
                ));
            }
            collation = 0;
        } else {
            if !elem.collation.is_empty() {
                collation = collation_oid(cat, cx.sp, &elem.collation)?;
            }
            if ty.typcollation != 0 {
                if collation == 0 {
                    return Err(ps.pos(
                        error!(
                            sqlstate::INDETERMINATE_COLLATION,
                            "could not determine which collation to use for index expression"
                        )
                        .hint(
                            "Use the COLLATE clause to set the collation explicitly.",
                            vec![],
                        ),
                        loc,
                    ));
                }
            } else if collation != 0 {
                return Err(ps.pos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "collations are not supported by type %s",
                        cx.format_type(typid)
                    ),
                    loc,
                ));
            }
            if stmt.iswithoutoverlaps
                && i + 1 == nkey
                && !matches!(
                    cat.typ(cat.base_type(typid)).map(|t| t.typtype),
                    Some(b'r' | b'm')
                )
            {
                return Err(ps.pos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "column \"%s\" in WITHOUT OVERLAPS is not a range or multirange type",
                        elem.name.as_deref().unwrap_or("")
                    ),
                    loc,
                ));
            }
            opclass = resolve_opclass_am(cx, &elem.opclass, typid, am_oid, am)?;
            // index.c index_create: the btree pattern opclasses' texteq would
            // disagree with a nondeterministic collation
            if let Some(o) = cat.opclass(opclass).filter(|o| {
                o.opcmethod == crate::analyze::BTREE_AM_OID
                    && matches!(
                        o.opcname.as_str(),
                        "text_pattern_ops" | "varchar_pattern_ops" | "bpchar_pattern_ops"
                    )
                    && cat.icu_locale(collation).is_some_and(|l| !l.2)
            }) {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "nondeterministic collations are not supported for operator class \"%s\"",
                    o.opcname.as_str()
                ));
            }
            if gin || gist || hash || spgist || brin || ext.is_some_and(|f| !f.canorder) {
                let no = |m: &'static str| {
                    let e = PgError::new(
                        errors::Severity::Error,
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        m,
                        errors::args![am],
                    );
                    ps.pos(e, loc)
                };
                if elem.ordering != SortByDir::Default {
                    return Err(no("access method \"%s\" does not support ASC/DESC options"));
                }
                if elem.nulls_ordering != SortByNulls::Default {
                    return Err(no(
                        "access method \"%s\" does not support NULLS FIRST/LAST options",
                    ));
                }
            }
            if exclusion {
                exclop.push(exclusion_op(cx, &ps, stmt, i, nkey, opclass, typid, loc)?);
            }
            if elem.ordering == SortByDir::Using {
                return Err(not_supported("USING in index columns"));
            }
            if elem.ordering == SortByDir::Desc {
                option |= INDOPTION_DESC;
            }
            match elem.nulls_ordering {
                SortByNulls::Default if elem.ordering == SortByDir::Desc => {
                    option |= INDOPTION_NULLS_FIRST
                }
                SortByNulls::First => option |= INDOPTION_NULLS_FIRST,
                _ => {}
            }
            if !elem.opclassopts.is_empty() {
                attoptions = opclass_options(cx, opclass, &elem.opclassopts, brin)?;
            }
        }
        // ConstructTupleDescriptor
        let attoptions = std::mem::take(&mut attoptions);
        let mut col = match &heap_att {
            Some(a) => IndexColumn {
                attnum,
                name: colnames[i].clone(),
                typid,
                typmod,
                ndims: a.attndims,
                len: a.attlen,
                byval: a.attbyval,
                align: a.attalign,
                storage: a.attstorage,
                collation,
                opclass,
                option,
                attoptions: attoptions.clone(),
            },
            None => IndexColumn {
                attnum: 0,
                name: colnames[i].clone(),
                typid,
                typmod,
                ndims: 0,
                len: ty.typlen,
                byval: ty.typbyval,
                align: ty.typalign,
                storage: ty.typstorage,
                collation,
                opclass,
                option,
                attoptions,
            },
        };
        // keytype ANYELEMENT of an ANYARRAY opclass: the element type
        let keytype = cat.opclass(opclass).map_or(0, |o| {
            if o.opckeytype == ANYELEMENT && o.opcintype == ANYARRAY {
                cat.element_type(cat.base_type(col.typid))
            } else {
                o.opckeytype
            }
        });
        // amkeytype: hash index tuples hold an int4 hash code
        let keytype = if keytype == 0 && hash && i < nkey {
            types::typoid::INT4
        } else {
            keytype
        };
        if keytype != 0
            && keytype != col.typid
            && let Some(kt) = cat.typ(keytype)
        {
            col.typid = kt.oid;
            col.typmod = -1;
            col.len = kt.typlen;
            col.byval = kt.typbyval;
            col.align = kt.typalign;
            col.storage = kt.typstorage;
        }
        columns.push(col);
    }
    // DefineIndex: nor in expressions or the predicate
    if (exprs.iter().chain(&pred)).any(|e| e.vars().iter().any(|v| v.varattno < 0)) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "index creation on system columns is not supported"
        ));
    }
    if stmt.primary {
        // index_check_primary_key
        if (alter || rel.relispartition) && cat.indexes_of(relid).any(|i| i.indisprimary) {
            return Err(error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "multiple primary keys for table \"%s\" are not allowed", &rel.relname
            ));
        }
        if stmt.nulls_not_distinct {
            return Err(error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "primary keys cannot use NULLS NOT DISTINCT indexes"
            ));
        }
        for c in &columns[..nkey] {
            if c.attnum == 0 {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "primary keys cannot be expressions"
                ));
            }
            if let Some(a) = cat.attribute(relid, c.attnum)
                && c.attnum > 0
                && !a.attnotnull
            {
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "primary key column \"%s\" is not marked NOT NULL", &a.attname
                ));
            }
        }
    }
    // index_create: the name must be free.
    if cat.rel_by_name(&name, namespace).is_some() {
        if stmt.if_not_exists {
            notices.push(report!(
                Notice,
                sqlstate::DUPLICATE_TABLE,
                "relation \"%s\" already exists, skipping",
                &name
            ));
            return Ok(None);
        }
        return Err(error!(
            sqlstate::DUPLICATE_TABLE,
            "relation \"%s\" already exists", &name
        ));
    }
    let mut expr_deps = Vec::new();
    for e in &exprs {
        expr_deps.extend(deps_of(cat, relid, e)?);
        expr_deps.push((PG_TYPE, e.typ(), 0));
    }
    let pred_deps = match &pred {
        Some(p) => {
            let mut d = deps_of(cat, relid, p)?;
            d.push((PG_TYPE, BOOL, 0));
            d
        }
        None => Vec::new(),
    };
    // matches src/backend/commands/indexcmds.c DefineIndex: USAGE on the
    // types (as the user, named under ComputeIndexAttrs' restricted path)
    if check_rights && (!exprs.is_empty() || pred.is_some()) {
        let temp = ctx.session.temp_namespace(ctx.xact);
        let sp = cat.search_path("pg_catalog, pg_temp", ctx.role, temp)?;
        crate::aclchk::check_usage_on_types_in(ctx, cat, &sp, &expr_deps)?;
        crate::aclchk::check_usage_on_types_in(ctx, cat, &sp, &pred_deps)?;
    }
    let def = CreateIndex {
        name: name.clone(),
        heap: relid,
        am: am_oid,
        columns,
        nkeyatts: nkey,
        unique: stmt.unique,
        nulls_not_distinct: stmt.nulls_not_distinct,
        exprs: (!exprs.is_empty()).then(|| list_to_string(&exprs)),
        pred: pred.as_ref().map(node_to_string),
        expr_deps,
        pred_deps,
        options,
        tablespace,
        constraint: stmt.isconstraint.then(|| catalog::IndexConstraint {
            name: name.clone(),
            primary: stmt.primary,
            deferrable: stmt.deferrable,
            initdeferred: stmt.initdeferred,
            exclop: exclusion.then_some(exclop),
            period: stmt.iswithoutoverlaps,
        }),
        partitioned: rel.relkind == b'p',
        parent: None,
        concurrent,
    };
    if concurrent {
        let (snap, index) = create_index_tree(ctx, cat, def, false, false)?;
        // index_create: the table has an index now
        let snap = snap.index_update_stats(ctx.xact, relid, true, -1.0, false)?;
        build_concurrently(ctx, snap, relid, index)?;
        return Ok(None);
    }
    let (snap, _) = create_index_tree(ctx, cat, def, rv.inh, build)?;
    Ok(Some(snap))
}

/// DefineIndex's concurrent path, after the catalog entry: `snap` has
/// index `index` of table `heap`, neither ready nor valid. Each phase is
/// a transaction of its own; a failure leaves the index invalid.
// matches src/backend/commands/indexcmds.c DefineIndex (phases 2 and 3)
fn build_concurrently(ctx: &QueryCtx, snap: CatalogSnapshot, heap: Oid, index: Oid) -> Result<()> {
    let x = ctx.xact;
    // LockRelationIdForSession: neither table nor index goes away meanwhile
    // (released when this returns, also on error)
    let session = storage::lmgr::SessionLocks::new(x.cluster(), ctx.session.backend_pid);
    let tag = (crate::lockcmds::lock_db(ctx, heap), heap, 0, 0);
    session.lock(x, tag, storage::lmgr::SHARE_UPDATE_EXCLUSIVE, true)?;
    let peer = session.owner();
    let cat = commit_and_restart(ctx, Some(snap))?;
    // Phase 2: wait out the writers that may not know the index, then
    // build it from what a new snapshot sees; writers insert from now on.
    crate::lockcmds::wait_for_lockers(ctx, heap, storage::lmgr::SHARE, peer)?;
    let built = build_index(ctx, &cat, index, false, true)?;
    let built = built.set_index_ready(x, index)?;
    let cat = commit_and_restart(ctx, Some(built))?;
    // Phase 3: wait out the writers that may not know it's ready, then add
    // what the reference snapshot sees and the index lacks.
    crate::lockcmds::wait_for_lockers(ctx, heap, storage::lmgr::SHARE, peer)?;
    let limit = validate_index(ctx, &cat, index)?;
    // (no snapshot of ours left while waiting for older ones)
    let cat = commit_and_restart(ctx, None)?;
    x.wait_for_older_snapshots(limit)?;
    let done = cat.set_index_valid(x, index, true)?;
    commit_and_restart(ctx, Some(done))?;
    Ok(())
}

/// `CommitTransactionCommand` + `StartTransactionCommand` inside the
/// statement: commit `x` with catalogs `ours` (if changed) and go on in a
/// new transaction. Returns the committed catalogs.
pub(crate) fn commit_and_restart(
    ctx: &QueryCtx,
    ours: Option<CatalogSnapshot>,
) -> Result<std::sync::Arc<CatalogSnapshot>> {
    let s = ctx.session;
    let end = s.xact_end.as_ref().expect("checked by the caller");
    let base = s.catalog_base.borrow().clone();
    // (procedural code, as an index expression's, may have changed them)
    let ours = ours
        .map(std::sync::Arc::new)
        .or_else(|| s.take_changed_catalog());
    let ddl = base.zip(ours);
    let latest = end.end(ctx.xact, true, ddl, types::datetime::current_timestamp());
    s.stats.borrow_mut().at_eoxact(latest.is_ok());
    let latest = latest?;
    *s.catalog.borrow_mut() = Some(latest.clone());
    *s.catalog_base.borrow_mut() = Some(latest.clone());
    s.catalog_changed.set(false);
    s.xact_gen.set(s.xact_gen.get() + 1);
    s.xact_restarts.set(s.xact_restarts.get() + 1);
    Ok(latest)
}

/// `validate_index`: index the rows a new (reference) snapshot sees that
/// index `index` lacks: rows of writers that didn't insert into it yet
/// (committed after the build's snapshot). Returns the snapshot's xmin
/// (`limitXmin` for WaitForOlderSnapshots).
// matches src/backend/catalog/index.c validate_index, validate_index_callback;
// src/backend/access/heap/heapam_handler.c heapam_index_validate_scan
fn validate_index(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    index: Oid,
) -> Result<storage::TransactionId> {
    let heap = cat.index(index).unwrap().indrelid;
    let (ctx, _restricted) = ctx.restricted_as(cat.rel(heap).map_or(ctx.role, |r| r.relowner));
    let ctx = &ctx;
    let x = ctx.xact;
    let c = x.cluster();
    let layout = heap_layout(cat, heap);
    let mut info = index_info(cat, c, index, &layout)?;
    let mut ecx = crate::copy::bare_cx(ctx);
    ecx.io.cat = cat;
    if let Some(p) = &cat.index(index).unwrap().indpred {
        let folded = crate::plan::clauses::fold_expr(&ecx, crate::nodes::read::string_to_node(p)?)?;
        info.pred = Some(compile(cat, &folded, &layout)?);
    }
    let snap = x.snapshot();
    let have = index_heap_tids(ctx, cat, index, &info)?;
    let desc = cat.tuple_desc(heap);
    let heap_loc = cat.locator(c, heap)?;
    let heap_name = cat.rel(heap).map_or(String::new(), |r| r.relname.clone());
    nbtree::build::heap_scan(x, heap_loc, &heap_name, Some(&snap), |tid, t, _| {
        ctx_check_cancel(ctx)?;
        if have.contains(&tid) {
            return Ok(());
        }
        let row: Row = (t.deform(c, cat, &desc)?.into_iter().enumerate())
            .map(|(i, v)| match v {
                None if i >= t.natts() => cat.columns(heap)[i].missing_value(),
                v => v,
            })
            .collect();
        insert_entries(&ecx, heap_loc, std::slice::from_ref(&info), &row, tid)
    })?;
    Ok(snap.xmin)
}

/// The heap TIDs index `index` has entries for, as `validate_index`'s
/// `index_bulk_delete` with `validate_index_callback` (which keeps them
/// all) collects them, for any access method. BRIN's `brinbulkdelete`
/// never calls back: every row the reference snapshot sees goes to
/// `brininsert` again (a no-op for what its summaries cover).
// matches src/backend/catalog/index.c validate_index, validate_index_callback
fn index_heap_tids(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    index: Oid,
    info: &IndexInfo,
) -> Result<std::collections::HashSet<Tid>> {
    let x = ctx.xact;
    let c = x.cluster();
    if info.brin.is_none()
        && info.gin.is_none()
        && info.gist.is_none()
        && info.hash.is_none()
        && info.spgist.is_none()
        && info.ext.is_none()
    {
        return nbtree::vacuum::all_heap_tids(x, &info.bt);
    }
    let have = std::cell::RefCell::new(std::collections::HashSet::new());
    let keep = |t: Tid| {
        have.borrow_mut().insert(t);
        false
    };
    if let Some(g) = &info.gin {
        let mwm = ctx.guc.guc().int("maintenance_work_mem").max(64) as usize;
        storage::gin::vacuum::bulk_delete_by(c, &g.ix, &keep, mwm)?;
    } else if let Some(g) = &info.gist {
        storage::gist::vacuum::vacuum_scan_by(c, g, Some(&keep))?;
    } else if let Some(h) = &info.hash {
        storage::hash::vacuum::bulk_delete_by(x, &h.ix, &keep)?;
    } else if let Some(s) = &info.spgist {
        storage::spgist::vacuum::bulk_delete_by(x, s, &keep)?;
    } else if let Some(am) = info.ext {
        crate::extam::bulk_delete(cat, x, am, index, None, &mut |t| keep(t))?;
    }
    Ok(have.into_inner())
}

/// `index_opclass_options`: operator class options checked against the
/// opclass's options proc (support 10), as `attoptions`.
fn opclass_options(
    cx: &Cx,
    opclass: Oid,
    defs: &[ast::DefElem],
    brin: bool,
) -> Result<Vec<String>> {
    let cat = cx.cat;
    let o = cat.opclass(opclass).unwrap();
    let (f, t) = (o.opcfamily, o.opcintype);
    let proc = cat
        // GIST_OPTIONS_PROC 10, BRIN_PROCNUM_OPTIONS 5
        .amproc(f, t, t, if brin { 5 } else { 10 })
        .and_then(|p| cat.proc(p.amproc))
        .map(|p| p.prosrc.clone());
    let Some(proc) = proc else {
        // generate_opclass_name
        let name = if o.opcnamespace == catalog::PG_CATALOG_NAMESPACE
            || cx.sp.path.contains(&o.opcnamespace)
        {
            guc::quote_identifier(&o.opcname, false)
        } else {
            let n = cat
                .namespace(o.opcnamespace)
                .map_or("", |n| n.nspname.as_str());
            format!(
                "{}.{}",
                guc::quote_identifier(n, false),
                guc::quote_identifier(&o.opcname, false)
            )
        };
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "operator class %s has no options", name
        ));
    };
    // gtsvector_options, gtrgm_options: siglen up to GISTMaxIndexKeySize
    let kind = match proc.as_str() {
        "gtsvector_options" | "gtrgm_options" | "ghstore_options" => {
            |n: &str| (n == "siglen").then_some((b'i', 1.0, 2024.0))
        }
        "g_int_options" => |n: &str| (n == "numranges").then_some((b'i', 1.0, 252.0)),
        "g_intbig_options" | "_ltree_gist_options" => {
            |n: &str| (n == "siglen").then_some((b'i', 1.0, 2024.0))
        }
        "ltree_gist_options" => |n: &str| (n == "siglen").then_some((b'i', 4.0, 2024.0)),
        // brin_bloom_options, brin_minmax_multi_options
        "brin_bloom_options" => |n: &str| match n {
            "n_distinct_per_range" => Some((b'r', -1.0, i32::MAX as f64)),
            "false_positive_rate" => Some((b'r', 0.0001, 0.25)),
            _ => None,
        },
        "brin_minmax_multi_options" => {
            |n: &str| (n == "values_per_range").then_some((b'i', 8.0, 256.0))
        }
        _ => |_: &str| None,
    };
    for (i, d) in defs.iter().enumerate() {
        if kind(&d.defname).is_some() && defs[..i].iter().any(|p| p.defname == d.defname) {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "parameter \"%s\" specified more than once", &d.defname
            ));
        }
    }
    let out = crate::utility::reloptions_for(&[], defs, false, &kind)?;
    if proc == "ltree_gist_options" {
        // ltree_gist_relopts_validator
        let bad = out.iter().any(|o| {
            o.strip_prefix("siglen=")
                .and_then(|v| v.trim().parse::<f64>().ok())
                .is_some_and(|v| (v.round_ties_even() as i64) % 4 != 0)
        });
        if bad {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "siglen value must be a multiple of %d", 4
            ));
        }
    }
    Ok(out)
}

/// ComputeIndexAttrs' exclusion operator of key column `i` (of `nkey`):
/// the one named, or for WITHOUT OVERLAPS the opclass's equality (or, on
/// the last column, overlaps) operator (`GetOperatorFromCompareType`).
#[allow(clippy::too_many_arguments)]
fn exclusion_op(
    cx: &Cx,
    ps: &ParseState,
    stmt: &ast::IndexStmt,
    i: usize,
    nkey: usize,
    opclass: Oid,
    typid: Oid,
    loc: i32,
) -> Result<Oid> {
    let cat = cx.cat;
    let oc = cat.opclass(opclass).unwrap();
    let fam = oc.opcfamily;
    let famname = || {
        cat.opfamily(fam)
            .map_or(String::new(), |f| f.opfname.clone())
    };
    if let Some(opname) = stmt.exclude_op_names.get(i) {
        let op = cx.oper(opname, Some(typid), typid, loc)?;
        let opid = op.oid;
        if op.oprcom != opid {
            return Err(ps.pos(
                error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "operator %s is not commutative",
                    crate::opcmds::format_operator(cx, opid)
                )
                .detail(
                    "Only commutative operators can be used in exclusion constraints.",
                    vec![],
                ),
                loc,
            ));
        }
        if !cat
            .amops_of(opid)
            .any(|a| a.amopfamily == fam && a.amoppurpose == b's')
        {
            return Err(ps.pos(
                error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "operator %s is not a member of operator family \"%s\"",
                    crate::opcmds::format_operator(cx, opid),
                    famname()
                )
                .detail(
                    "The exclusion operator must be related to the index operator class for the constraint.",
                    vec![],
                ),
                loc,
            ));
        }
        return Ok(opid);
    }
    // gist_translate_cmptype_common: COMPARE_EQ = RTEqual, COMPARE_OVERLAP = RTOverlap
    let (cmptype, what) = if i + 1 == nkey {
        (7, "overlaps")
    } else {
        (3, "equality")
    };
    let strat = match crate::fkeys::gist_translate_cmptype(cat, fam, cmptype) {
        0 if cat.amproc(fam, 2276, 2276, 12).is_none() => {
            if cmptype == 7 {
                3
            } else {
                18
            }
        }
        s => s,
    };
    let t = oc.opcintype;
    let tname = cx.format_type(t);
    let msg = |e: errors::PgError| e;
    match cat.amop(fam, t, t, strat) {
        Some(a) => Ok(a.amopopr),
        None if cat.amproc(fam, 2276, 2276, 12).is_none() => Err(msg(
            if what == "equality" {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "could not identify an equality operator for type %s", tname
                )
            } else {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "could not identify an overlaps operator for type %s", tname
                )
            }
            .detail(
                "Could not translate compare type %d for operator family \"%s\" of access method \"%s\".",
                errors::args![cmptype, famname(), "gist"],
            ),
        )),
        None => Err(if what == "equality" {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "could not identify an equality operator for type %s", tname
            )
        } else {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "could not identify an overlaps operator for type %s", tname
            )
        }
        .detail(
            "There is no suitable operator in operator family \"%s\" for access method \"%s\".",
            errors::args![famname(), "gist"],
        )),
    }
}

/// `DefineIndex`'s check that a unique index on a partitioned table has
/// every partition key column, with the key's collation and equality.
fn check_unique_partition_key(
    cat: &CatalogSnapshot,
    relid: Oid,
    def: &CreateIndex,
    primary: bool,
) -> Result<()> {
    let ctype = if primary {
        "PRIMARY KEY"
    } else if def.constraint.as_ref().is_some_and(|c| c.exclop.is_some()) {
        "EXCLUDE"
    } else {
        "UNIQUE"
    };
    let key = crate::partition::part_key(cat, relid)?;
    for k in &key.cols {
        if k.attnum == 0 {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "unsupported %s constraint with partition key definition", ctype
            )
            .detail(
                "%s constraints cannot be used when partition keys include expressions.",
                errors::args![ctype],
            ));
        }
        // Same notion of equality: the partition key's = against the
        // index's (WITHOUT OVERLAPS / EXCLUDE: the column's operator).
        let strat = if key.strategy == b'h' { 1 } else { 3 };
        let ptkey_eqop = cat
            .amop(k.opfamily, k.opcintype, k.opcintype, strat)
            .map_or(0, |a| a.amopopr);
        let con = def.constraint.as_ref();
        let excl = con.and_then(|c| c.exclop.as_ref());
        let period = con.is_some_and(|c| c.period);
        let mut found = false;
        for (j, c) in def.columns[..def.nkeyatts].iter().enumerate() {
            if c.attnum != k.attnum || c.collation != k.collation {
                continue;
            }
            let idx_eqop = match (def.unique && !period, excl) {
                (true, _) => cat
                    .opclass(c.opclass)
                    .and_then(|o| cat.amop(o.opcfamily, o.opcintype, o.opcintype, 3))
                    .map_or(0, |a| a.amopopr),
                (false, Some(ex)) => ex.get(j).copied().unwrap_or(0),
                _ => 0,
            };
            if idx_eqop == ptkey_eqop {
                found = true;
                break;
            }
            if excl.is_some() {
                let att = cat.attribute(relid, k.attnum).unwrap();
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot match partition key to index on column \"%s\" using non-equal operator \"%s\"",
                    &att.attname,
                    cat.oper(idx_eqop)
                        .map_or(String::new(), |o| o.oprname.clone())
                ));
            }
        }
        if !found {
            let rel = cat.rel(relid).unwrap();
            let att = cat.attribute(relid, k.attnum).unwrap();
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "%s constraint on partitioned table must include all partitioning columns", ctype
            )
            .detail(
                "%s constraint on table \"%s\" lacks column \"%s\" which is part of the partition key.",
                errors::args![ctype, &rel.relname, &att.attname],
            ));
        }
    }
    Ok(())
}

/// `index_create` + the build, or for a partitioned table its partitioned
/// index and (unless ONLY) each partition's: an equivalent index it has
/// already is attached, else one is made (`DefineIndex`'s recursion).
/// `build` false: a plain index is left empty (`skip_build`: ALTER TABLE
/// builds it after rewriting the table, or reuses the old index's file).
pub(crate) fn create_index_tree(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    def: CreateIndex,
    recurse: bool,
    build: bool,
) -> Result<(CatalogSnapshot, Oid)> {
    let x = ctx.xact;
    if def.partitioned
        && (def.unique || def.constraint.as_ref().is_some_and(|c| c.exclop.is_some()))
    {
        let primary = def.constraint.as_ref().is_some_and(|c| c.primary);
        check_unique_partition_key(cat, def.heap, &def, primary)?;
    }
    let (index, snap) = cat.create_index(x, &def)?;
    x.command_counter_increment()?;
    if !def.partitioned {
        if !build {
            return Ok((snap, index));
        }
        return Ok((build_index(ctx, &snap, index, false, false)?, index));
    }
    let mut snap = snap.index_update_stats(x, def.heap, true, -1.0, false)?;
    x.command_counter_increment()?;
    let key = crate::partition::part_key(&snap, def.heap)?;
    let parts = crate::partition::part_desc(&snap, &key, def.heap)?.oids;
    if !recurse {
        if !parts.is_empty() {
            snap = snap.set_index_valid(x, index, false)?;
            x.command_counter_increment()?;
        }
        return Ok((snap, index));
    }
    for child in parts {
        // No indexes on foreign tables: skip, or fail for a unique one.
        if snap.rel(child).is_some_and(|r| r.relkind == b'f') {
            if def.unique {
                return Err(foreign_partition_error(&snap, def.heap));
            }
            continue;
        }
        snap = attach_or_clone_index(ctx, &snap, index, child, false)?;
    }
    // an invalid index partition (attached, or invalidated further down)
    // makes this one invalid too
    if (snap.inheritance_children(index).into_iter())
        .any(|c| snap.index(c).is_some_and(|i| !i.indisvalid))
    {
        snap = snap.set_index_valid(x, index, false)?;
        x.command_counter_increment()?;
    }
    Ok((snap, index))
}

/// DefineIndex's error for a unique index on partitioned table `rel`
/// with a foreign partition.
fn foreign_partition_error(cat: &CatalogSnapshot, rel: Oid) -> PgError {
    let name = cat.rel(rel).map_or("", |r| r.relname.as_str());
    error!(
        sqlstate::WRONG_OBJECT_TYPE,
        "cannot create unique index on partitioned table \"%s\"", name
    )
    .detail(
        "Table \"%s\" contains partitions that are foreign tables.",
        errors::args![name],
    )
}

/// Whether a unique index on partitioned table `rel` fails for a foreign
/// partition below it: the error naming the table (the innermost one when
/// `inner`) whose partitions include it.
pub(crate) fn unique_foreign_partition_error(
    cat: &CatalogSnapshot,
    rel: Oid,
    inner: bool,
) -> Option<PgError> {
    fn find(cat: &CatalogSnapshot, rel: Oid) -> Option<Oid> {
        for c in cat.inheritance_children(rel) {
            match cat.rel(c).map(|r| r.relkind) {
                Some(b'f') => return Some(rel),
                Some(b'p') => {
                    if let Some(t) = find(cat, c) {
                        return Some(t);
                    }
                }
                _ => {}
            }
        }
        None
    }
    let t = find(cat, rel)?;
    Some(foreign_partition_error(cat, if inner { t } else { rel }))
}

/// `AttachPartitionEnsureIndexes` for one parent index: partition `child`
/// gets an index partition of `parent_index`.
pub(crate) fn attach_or_clone_index(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    parent_index: Oid,
    child: Oid,
    // ATTACH PARTITION ignores invalid indexes; DefineIndex attaches them
    // (and invalidates the parent)
    skip_invalid: bool,
) -> Result<CatalogSnapshot> {
    let x = ctx.xact;
    let pind = cat.index(parent_index).unwrap();
    let parent = pind.indrelid;
    let map = crate::plan::inherit::translation(cat, parent, child)?;
    let has_con = cat
        .rows
        .constraint
        .iter()
        .any(|c| c.conindid == parent_index && matches!(c.contype, b'p' | b'u'));
    let mut found = None;
    for ci in cat.indexes_of(child) {
        if cat.rel(ci.indexrelid).is_some_and(|r| r.relispartition)
            || (skip_invalid && !ci.indisvalid)
            || !same_index(cat, ci, pind, &map, parent, child)?
        {
            continue;
        }
        let ccon = cat
            .rows
            .constraint
            .iter()
            .any(|c| c.conindid == ci.indexrelid && matches!(c.contype, b'p' | b'u'));
        if has_con && !ccon {
            continue;
        }
        found = Some(ci.indexrelid);
        break;
    }
    if let Some(ci) = found {
        let snap = cat.attach_index(x, ci, parent_index, child)?;
        x.command_counter_increment()?;
        return Ok(snap);
    }
    // index_check_primary_key: a partition may not get a second primary key
    if pind.indisprimary && cat.indexes_of(child).any(|i| i.indisprimary) {
        return Err(error!(
            sqlstate::INVALID_TABLE_DEFINITION,
            "multiple primary keys for table \"%s\" are not allowed",
            &cat.rel(child).unwrap().relname
        ));
    }
    let def = clone_index(cat, parent_index, child, &map)?;
    Ok(create_index_tree(ctx, cat, def, true, true)?.0)
}

/// `CompareIndexInfo`: index `c` of `child` is `p` of `parent`.
pub(crate) fn same_index(
    cat: &CatalogSnapshot,
    c: &catalog::PgIndex,
    p: &catalog::PgIndex,
    map: &[i16],
    parent: Oid,
    child: Oid,
) -> Result<bool> {
    if c.indnatts != p.indnatts
        || c.indnkeyatts != p.indnkeyatts
        || c.indisunique != p.indisunique
        || c.indnullsnotdistinct != p.indnullsnotdistinct
        || c.indclass != p.indclass
        || c.indcollation != p.indcollation
        || c.indoption != p.indoption
        || cat.rel(c.indexrelid).map(|r| r.relam) != cat.rel(p.indexrelid).map(|r| r.relam)
    {
        return Ok(false);
    }
    for (a, b) in c.indkey.iter().zip(&p.indkey) {
        let m = if *b > 0 { map[*b as usize - 1] } else { 0 };
        if *a != m {
            return Ok(false);
        }
    }
    let mapped = |s: &Option<String>| -> Result<Option<Vec<Expr>>> {
        match s {
            None => Ok(None),
            Some(s) => {
                let mut l = crate::nodes::read::string_to_list(s)
                    .or_else(|_| crate::nodes::read::string_to_node(s).map(|e| vec![e]))?;
                for e in &mut l {
                    crate::partition::map_vars(cat, e, parent, child)?;
                }
                Ok(Some(l))
            }
        }
    };
    let parse = |s: &Option<String>| -> Result<Option<Vec<Expr>>> {
        match s {
            None => Ok(None),
            Some(s) => Ok(Some(crate::nodes::read::string_to_list(s).or_else(
                |_| crate::nodes::read::string_to_node(s).map(|e| vec![e]),
            )?)),
        }
    };
    // exclusion operators (ii_ExclusionOps)
    let excl = |i: Oid| {
        (cat.rows.constraint.iter())
            .find(|k| k.conindid == i && k.contype == b'x')
            .map(|k| k.conexclop.clone())
    };
    if excl(c.indexrelid) != excl(p.indexrelid) {
        return Ok(false);
    }
    Ok(mapped(&p.indexprs)? == parse(&c.indexprs)? && mapped(&p.indpred)? == parse(&c.indpred)?)
}

/// `generateClonedIndexStmt` + `DefineIndex` for partition `child`: the
/// parent index's definition over the child's columns, named for the
/// child.
fn clone_index(
    cat: &CatalogSnapshot,
    parent_index: Oid,
    child: Oid,
    map: &[i16],
) -> Result<CreateIndex> {
    let pind = cat.index(parent_index).unwrap();
    let parent = pind.indrelid;
    let crel = cat.rel(child).unwrap();
    let mut exprs = match &pind.indexprs {
        Some(s) => crate::nodes::read::string_to_list(s)?,
        None => Vec::new(),
    };
    for e in &mut exprs {
        crate::partition::map_vars(cat, e, parent, child)?;
    }
    let mut pred = match &pind.indpred {
        Some(s) => Some(crate::nodes::read::string_to_node(s)?),
        None => None,
    };
    if let Some(p) = &mut pred {
        crate::partition::map_vars(cat, p, parent, child)?;
    }
    let pcols = cat.columns(parent_index);
    let mut columns = Vec::new();
    for (i, pa) in pcols.iter().enumerate() {
        let k = pind.indkey[i];
        let attnum = if k > 0 { map[k as usize - 1] } else { 0 };
        let key = i < pind.indnkeyatts as usize;
        columns.push(IndexColumn {
            attnum,
            name: pa.attname.clone(),
            typid: pa.atttypid,
            typmod: pa.atttypmod,
            ndims: pa.attndims,
            len: pa.attlen,
            byval: pa.attbyval,
            align: pa.attalign,
            storage: pa.attstorage,
            collation: if key { pind.indcollation[i] } else { 0 },
            opclass: if key { pind.indclass[i] } else { 0 },
            option: if key { pind.indoption[i] } else { 0 },
            attoptions: pa.attoptions.clone().unwrap_or_default(),
        });
    }
    let pcon = cat
        .rows
        .constraint
        .iter()
        .find(|c| c.conindid == parent_index && matches!(c.contype, b'p' | b'u' | b'x'));
    let colnames: Vec<String> = pcols.iter().map(|a| a.attname.clone()).collect();
    let nsp = crel.relnamespace;
    let name = match pcon {
        Some(c) if c.contype == b'p' => {
            choose_relation_name(cat, &crel.relname, "", "pkey", nsp, true)
        }
        Some(c) => choose_relation_name(
            cat,
            &crel.relname,
            &index_name_addition(&colnames, cat.encoding()),
            if c.contype == b'x' { "excl" } else { "key" },
            nsp,
            true,
        ),
        None => choose_relation_name(
            cat,
            &crel.relname,
            &index_name_addition(&colnames, cat.encoding()),
            "idx",
            nsp,
            false,
        ),
    };
    let mut expr_deps = Vec::new();
    for e in &exprs {
        expr_deps.extend(deps_of(cat, child, e)?);
        expr_deps.push((PG_TYPE, e.typ(), 0));
    }
    let pred_deps = match &pred {
        Some(p) => {
            let mut d = deps_of(cat, child, p)?;
            d.push((PG_TYPE, BOOL, 0));
            d
        }
        None => Vec::new(),
    };
    let prel = cat.rel(parent_index).unwrap();
    Ok(CreateIndex {
        name: name.clone(),
        heap: child,
        am: prel.relam,
        columns,
        nkeyatts: pind.indnkeyatts as usize,
        unique: pind.indisunique,
        nulls_not_distinct: pind.indnullsnotdistinct,
        exprs: (!exprs.is_empty()).then(|| list_to_string(&exprs)),
        pred: pred.as_ref().map(node_to_string),
        expr_deps,
        pred_deps,
        options: prel.reloptions.clone().unwrap_or_default(),
        tablespace: prel.reltablespace,
        constraint: pcon.map(|c| catalog::IndexConstraint {
            name,
            primary: c.contype == b'p',
            deferrable: c.condeferrable,
            initdeferred: c.condeferred,
            exclop: c.conexclop.clone(),
            period: c.conperiod,
        }),
        partitioned: crel.relkind == b'p',
        parent: Some((parent_index, pcon.map(|c| c.oid))),
        concurrent: false,
    })
}

/// One index of a table being written (`IndexInfo` + its relation): the
/// catalog-derived part, shared, and the expressions compiled for this
/// statement.
pub(crate) struct IndexInfo {
    d: std::sync::Arc<IndexDesc>,
    pub(crate) exprs: Vec<ExprState>,
    pred: Option<ExprState>,
    /// A BRIN index's state (`bt` then only names the index; per
    /// statement: it caches compiled expressions).
    pub brin: Option<crate::brinutil::BrinDesc>,
}

impl std::ops::Deref for IndexInfo {
    type Target = IndexDesc;
    fn deref(&self) -> &IndexDesc {
        &self.d
    }
}

/// What an [`IndexInfo`] derives from the catalogs alone (its relcache
/// entry, `RelationGetIndexList` + `BuildIndexInfo`): kept per catalog
/// snapshot for a user table's btree indexes ([`open_indexes`]).
pub(crate) struct IndexDesc {
    pub bt: BtIndex,
    /// A GIN index's state (`bt` then only names the index).
    pub gin: Option<crate::ginutil::GinInfo>,
    /// A GiST index's state (`bt` then only names the index).
    pub gist: Option<storage::gist::GistIndex>,
    /// A hash index's state (`bt` then only names the index).
    pub hash: Option<crate::hashutil::HashInfo>,
    /// An SP-GiST index's state (`bt` then only names the index).
    pub spgist: Option<storage::spgist::SpgIndex>,
    /// An extension access method's index (`bt` then only names the index).
    pub ext: Option<&'static dyn ext::indexam::IndexAm>,
    /// An exclusion constraint's operators (`ii_ExclusionOps`).
    excl: Option<Excl>,
    /// The index's pg_class OID.
    pub oid: Oid,
    /// Per index column: the heap column, or 0 for the next expression.
    attnums: Vec<i16>,
    /// `indexprs` and `indpred`, parsed.
    expr_nodes: Vec<Expr>,
    pred_node: Option<Expr>,
    /// `indnkeyatts`.
    nkey: usize,
    /// Could a foreign key reference it (relcache.c `isKey`: unique, no
    /// expressions or predicate; WITHOUT OVERLAPS keys too)?
    fk_key: bool,
    /// `(a, b)` of the error detail.
    key_cols: String,
    /// Output types of the key columns (`rd_opcintype`).
    key_types: Vec<Oid>,
    schema: Option<String>,
    /// A DEFERRABLE constraint's index (`!indimmediate`): conflicts are
    /// checked by its `unique_key_recheck` trigger.
    deferred: bool,
    /// The heap columns the index reads (key and INCLUDE columns, those
    /// of its expressions and predicate; 0: the whole row).
    cols: Vec<i16>,
    /// Key, INCLUDE and expression columns (not the predicate's): an
    /// UPDATE setting none of them hints `indexUnchanged`.
    hint_cols: Vec<i16>,
}

/// `ii_ExclusionOps` / `ii_ExclusionStrats` / `ii_WithoutOverlaps`.
struct Excl {
    ops: Vec<Oid>,
    strats: Vec<u16>,
    /// WITHOUT OVERLAPS: the last key column's name and base `typtype`.
    period: Option<(String, u8)>,
    heap: Oid,
    /// The key columns' heap-side types (for rechecking operators).
    vtypes: Vec<Oid>,
}

/// The layout of a heap row: the table's columns, in order, as range
/// table entry 1.
pub(crate) fn heap_layout(cat: &CatalogSnapshot, relid: Oid) -> Layout {
    (cat.columns(relid).iter().enumerate())
        .map(|(i, a)| ((1, a.attnum), i))
        .collect()
}

/// `ExecOpenIndices`: the table's ready indexes, by OID.
pub(crate) fn open_indexes(
    cat: &CatalogSnapshot,
    c: &storage::Cluster,
    relid: Oid,
) -> Result<Vec<IndexInfo>> {
    let rel = cat.rel(relid);
    if !rel.is_some_and(|r| r.relhasindex) {
        return Ok(Vec::new());
    }
    // A user table's btree indexes read nothing but the snapshot (a
    // catalog's locators move with the relation map, other access methods
    // read their metapages): kept for the next statement, as the relcache
    // keeps rd_indexlist and each index's entry.
    // (BRIN states, built now only: such a list is never kept)
    let mut brins = Vec::new();
    let descs = match relid >= storage::xact::FIRST_NORMAL_OBJECT_ID {
        true => cat.rel_derived_if(relid, || index_descs(cat, c, relid, &mut brins))?,
        false => std::sync::Arc::new(index_descs(cat, c, relid, &mut brins)?.0),
    };
    let layout = (descs.iter())
        .any(|d| !d.expr_nodes.is_empty() || d.pred_node.is_some())
        .then(|| heap_layout(cat, relid));
    let mut brins = brins.into_iter();
    (descs.iter())
        .map(|d| compile_info(cat, d.clone(), brins.next().flatten(), layout.as_ref()))
        .collect()
}

/// The ready indexes' [`IndexDesc`]s of table `relid`, and whether they
/// may be kept with the snapshot.
fn index_descs(
    cat: &CatalogSnapshot,
    c: &storage::Cluster,
    relid: Oid,
    brins: &mut Vec<Option<crate::brinutil::BrinDesc>>,
) -> Result<(Vec<std::sync::Arc<IndexDesc>>, bool)> {
    let mut keep = true;
    let mut out = Vec::new();
    for ind in cat.indexes_of(relid) {
        if !ind.indisready || !ind.indislive {
            continue;
        }
        let (d, brin, k) = index_desc(cat, c, ind.indexrelid)?;
        keep &= k;
        out.push(std::sync::Arc::new(d));
        brins.push(brin);
    }
    Ok((out, keep))
}

/// [`IndexInfo`] of `d`, its expressions and predicate compiled over the
/// heap row (`layout`, needed only when it has them).
fn compile_info(
    cat: &CatalogSnapshot,
    d: std::sync::Arc<IndexDesc>,
    brin: Option<crate::brinutil::BrinDesc>,
    layout: Option<&Layout>,
) -> Result<IndexInfo> {
    let (exprs, pred) = match layout {
        Some(l) => (
            (d.expr_nodes.iter())
                .map(|e| compile(cat, e, l))
                .collect::<Result<_>>()?,
            d.pred_node
                .as_ref()
                .map(|n| compile(cat, n, l))
                .transpose()?,
        ),
        None => (Vec::new(), None),
    };
    Ok(IndexInfo {
        d,
        exprs,
        pred,
        brin,
    })
}

/// [`open_indexes`] for writing rows as the current user: an index
/// expression or predicate calling a function without EXECUTE fails at the
/// first row (`FormIndexDatum`/`ExecInsertIndexTuples` compile them then,
/// `ExecInitFunc`).
pub(crate) fn open_indexes_as(cx: &crate::exec::ExecCx, relid: Oid) -> Result<Vec<IndexInfo>> {
    let cat = cx.io.cat;
    let mut out = open_indexes(cat, cx.cluster, relid)?;
    let Some(env) = cx.io.env.filter(|e| !e.superuser) else {
        return Ok(out);
    };
    let check = |e: &Expr| crate::aclchk::check_expr_funcs(cat, env.role, false, e);
    let deny = |err| ExprState::Denied(Box::new(err));
    for info in &mut out {
        let ind = cat.index(info.oid).unwrap();
        if let Some(s) = &ind.indexprs {
            for (i, e) in crate::nodes::read::string_to_list(s)?.iter().enumerate() {
                if let (Err(err), Some(st)) = (check(e), info.exprs.get_mut(i)) {
                    *st = deny(err);
                }
            }
        }
        if let Some(s) = &ind.indpred
            && let Err(err) = check(&crate::nodes::read::string_to_node(s)?)
            && info.pred.is_some()
        {
            info.pred = Some(deny(err));
        }
    }
    Ok(out)
}

fn index_info(
    cat: &CatalogSnapshot,
    c: &storage::Cluster,
    index: Oid,
    layout: &Layout,
) -> Result<IndexInfo> {
    let (d, brin, _) = index_desc(cat, c, index)?;
    compile_info(cat, std::sync::Arc::new(d), brin, Some(layout))
}

/// The [`IndexDesc`] of `index`, and whether it reads only the snapshot
/// (a btree index whose comparisons are built in); a BRIN index's state.
fn index_desc(
    cat: &CatalogSnapshot,
    c: &storage::Cluster,
    index: Oid,
) -> Result<(IndexDesc, Option<crate::brinutil::BrinDesc>, bool)> {
    let ind = cat.index(index).unwrap();
    let is_gin = cat.rel_am(index) == crate::ginutil::GIN_AM_OID;
    let gist = if cat.rel_am(index) == crate::gistutil::GIST_AM_OID {
        Some(crate::gistutil::gist_index(cat, c, index)?)
    } else {
        None
    };
    let hash = if cat.rel_am(index) == storage::hash::HASH_AM_OID {
        Some(crate::hashutil::hash_index(cat, c, index)?)
    } else {
        None
    };
    let spgist = if cat.rel_am(index) == storage::spgist::SPGIST_AM_OID {
        Some(crate::spgistutil::spgist_index(cat, c, index)?)
    } else {
        None
    };
    let brin = if cat.rel_am(index) == crate::brinutil::BRIN_AM_OID {
        Some(crate::brinutil::brin_index(cat, c, index)?)
    } else {
        None
    };
    let ext = crate::extam::am_of(cat, index);
    let ext_named = match ext {
        Some(_) => Some((
            cat.locator(c, index)?,
            cat.rel(index).map_or(String::new(), |r| r.relname.clone()),
        )),
        None => None,
    };
    let named = gist
        .as_ref()
        .map(|g| (g.loc, g.name.clone()))
        .or(ext_named)
        .or_else(|| brin.as_ref().map(|b| (b.ix.loc, b.ix.name.clone())))
        .or_else(|| hash.as_ref().map(|h| (h.ix.loc, h.ix.name.clone())))
        .or_else(|| spgist.as_ref().map(|s| (s.loc, s.name.clone())));
    let mut keep = false;
    let (bt, gin) = if let Some((loc, name)) = named {
        let bt = BtIndex {
            loc,
            name,
            heap_name: cat
                .rel(ind.indrelid)
                .map_or(String::new(), |r| r.relname.clone()),
            atts: cat.columns(index).iter().map(|a| a.attr()).collect(),
            keys: Vec::new(),
            unique: false,
            nulls_not_distinct: false,
            fillfactor: nbtree::BTREE_DEFAULT_FILLFACTOR,
            deduplicate: true,
            enc: "UTF8",
            shapes: None,
        };
        (bt, None)
    } else if is_gin {
        let g = crate::ginutil::gin_info(cat, c, index, &crate::funccmds::ExtCx::new(None))?;
        let bt = BtIndex {
            loc: g.ix.loc,
            name: g.ix.name.clone(),
            heap_name: cat
                .rel(ind.indrelid)
                .map_or(String::new(), |r| r.relname.clone()),
            atts: cat.columns(index).iter().map(|a| a.attr()).collect(),
            keys: Vec::new(),
            unique: false,
            nulls_not_distinct: false,
            fillfactor: nbtree::BTREE_DEFAULT_FILLFACTOR,
            deduplicate: true,
            enc: "UTF8",
            shapes: None,
        };
        (bt, Some(g))
    } else {
        let asked = std::cell::Cell::new(false);
        let bt = cat.btree_shared(c, index, &|p| {
            asked.set(true);
            crate::partsupport::sql_support(cat, p)
        })?;
        keep = !asked.get();
        ((*bt).clone(), None)
    };
    let exprs = match &ind.indexprs {
        Some(s) => crate::nodes::read::string_to_list(s)?,
        None => Vec::new(),
    };
    let pred_node = match &ind.indpred {
        Some(s) => Some(crate::nodes::read::string_to_node(s)?),
        None => None,
    };
    let mut ix_cols: Vec<i16> = ind.indkey.iter().copied().filter(|&a| a != 0).collect();
    for e in &exprs {
        var_attnos(e, &mut ix_cols);
    }
    let hint_cols = ix_cols.clone();
    if let Some(e) = &pred_node {
        var_attnos(e, &mut ix_cols);
    }
    let heap = ind.indrelid;
    let nkey = ind.indnkeyatts as usize;
    let cols: Vec<String> = (0..nkey)
        .map(|i| match ind.indkey[i] {
            0 => bt.atts[i].name.clone(),
            n => {
                let name = cat.attribute(heap, n).map_or("", |a| a.attname.as_str());
                guc::quote_identifier(name, false)
            }
        })
        .collect();
    let key_types = (0..nkey)
        .map(|i| {
            cat.opclass(ind.indclass[i])
                .map_or(bt.atts[i].typid, |o| o.opcintype)
        })
        .map(|t| {
            if cat.typ(t).is_some_and(|t| t.typtype == b'p') {
                0
            } else {
                t
            }
        })
        .zip(&bt.atts)
        .enumerate()
        .map(|(i, (t, a))| match (t, ind.indkey[i]) {
            // a pseudotype's output is the value's own (e.g. anymultirange
            // over a column whose index key type is anyrange)
            (0, k) if k > 0 && cat.typ(a.typid).is_some_and(|t| t.typtype == b'p') => {
                cat.attribute(heap, k).map_or(a.typid, |h| h.atttypid)
            }
            (0, _) => a.typid,
            (t, _) => t,
        })
        .collect();
    let schema = cat
        .rel(heap)
        .and_then(|r| cat.namespace(r.relnamespace))
        .map(|n| n.nspname.clone());
    let excl = cat
        .constraints_of(heap)
        .find(|c| c.conindid == index && c.conexclop.is_some())
        .map(|c| {
            let ops = c.conexclop.clone().unwrap();
            let strats = ops
                .iter()
                .enumerate()
                .map(|(i, &op)| {
                    let fam = cat.opclass(ind.indclass[i]).map_or(0, |o| o.opcfamily);
                    cat.amops_of(op)
                        .find(|a| a.amopfamily == fam && a.amoppurpose == b's')
                        .map_or(0, |a| a.amopstrategy as u16)
                })
                .collect();
            let period = c.conperiod.then(|| {
                let a = cat.attribute(heap, ind.indkey[nkey - 1]);
                (
                    a.map_or(String::new(), |a| a.attname.clone()),
                    a.and_then(|a| cat.typ(cat.base_type(a.atttypid)))
                        .map_or(0, |t| t.typtype),
                )
            });
            let mut ex = exprs.iter();
            let vtypes = (0..nkey)
                .map(|i| match ind.indkey[i] {
                    0 => ex.next().map_or(0, |e| e.typ()),
                    n => cat.attribute(heap, n).map_or(0, |a| a.atttypid),
                })
                .collect();
            Excl {
                ops,
                strats,
                period,
                heap,
                vtypes,
            }
        });
    let d = IndexDesc {
        excl,
        oid: index,
        attnums: ind.indkey.clone(),
        expr_nodes: exprs,
        pred_node,
        fk_key: ind.indisunique && ind.indexprs.is_none() && ind.indpred.is_none(),
        nkey,
        key_cols: cols.join(", "),
        key_types,
        bt,
        gin,
        gist,
        hash,
        spgist,
        ext,
        schema,
        deferred: !ind.indimmediate,
        cols: ix_cols,
        hint_cols,
    };
    Ok((d, brin, keep))
}

/// The attnums of the Vars in `e` (`pull_varattnos`).
fn var_attnos(e: &Expr, out: &mut Vec<i16>) {
    if let Expr::Var(v) = e {
        out.push(v.varattno);
    }
    for c in e.children() {
        var_attnos(c, out);
    }
}

/// How an update from `old` to `new` meets the indexes (heapam.c
/// `HeapDetermineColumnsInfo` with relcache.c `RelationGetIndexAttrBitmap`'s
/// `INDEX_ATTR_BITMAP_HOT_BLOCKING` / `_SUMMARIZED`): whether no column a
/// non-summarizing index reads changes (HOT is possible), and whether a
/// column of a summarizing (BRIN) index does. `unready`: the columns of
/// indexes not ready yet ([`unready_cols`]), which block HOT too.
pub(crate) fn hot_update(
    indexes: &[IndexInfo],
    unready: &[i16],
    old: &[Option<Datum>],
    new: &[Option<Datum>],
) -> (bool, bool) {
    let changed = |cols: &[i16]| {
        cols.iter().any(|&a| match a {
            0 => old != new,
            a if a > 0 => old.get(a as usize - 1) != new.get(a as usize - 1),
            _ => false,
        })
    };
    let hot = !changed(unready)
        && !indexes
            .iter()
            .any(|ix| ix.brin.is_none() && changed(&ix.cols));
    let summarized = indexes
        .iter()
        .any(|ix| ix.brin.is_some() && changed(&ix.cols));
    (hot, summarized)
}

/// The heap columns read by the table's live non-summarizing indexes
/// that writers don't insert into yet (CREATE INDEX CONCURRENTLY before
/// its build): no HOT update may change them, or the build would index
/// a HOT chain under a key its newer versions don't have (relcache.c
/// `RelationGetIndexAttrBitmap` counts every listed index).
pub(crate) fn unready_cols(cat: &CatalogSnapshot, relid: Oid) -> Result<Vec<i16>> {
    let mut out = Vec::new();
    for ind in cat.indexes_of(relid) {
        if ind.indisready
            || !ind.indislive
            || cat.rel_am(ind.indexrelid) == crate::brinutil::BRIN_AM_OID
        {
            continue;
        }
        out.extend(ind.indkey.iter().copied().filter(|&a| a != 0));
        if let Some(s) = &ind.indexprs {
            for e in crate::nodes::read::string_to_list(s)? {
                var_attnos(&e, &mut out);
            }
        }
        if let Some(s) = &ind.indpred {
            var_attnos(&crate::nodes::read::string_to_node(s)?, &mut out);
        }
    }
    Ok(out)
}

impl IndexInfo {
    /// `FormIndexDatum`; `None` if the row is outside a partial index.
    pub(crate) fn values(&self, cx: &ExecCx, row: &Row) -> Result<Option<Vec<Option<Datum>>>> {
        if let Some(p) = &self.pred
            && !p.eval(row, cx, None)?.is_some_and(|v| v.as_bool())
        {
            return Ok(None);
        }
        let mut exprs = self.exprs.iter();
        let mut out = Vec::with_capacity(self.attnums.len());
        for &a in &self.attnums {
            out.push(match a {
                0 => exprs.next().unwrap().eval(row, cx, None)?,
                n => row[n as usize - 1].clone(),
            });
        }
        Ok(Some(out))
    }

    /// `BuildIndexValueDescription`: `(a, b)=(1, 2)`.
    fn describe(&self, cx: &ExecCx, values: &[Option<Datum>]) -> Result<String> {
        let mut vals = Vec::new();
        for (v, &t) in values.iter().zip(&self.key_types) {
            vals.push(match v {
                None => "null".to_string(),
                Some(d) => typeio::output(&cx.io, t, d)?,
            });
        }
        // pg_get_indexdef_columns for an expression key (`(c2::circle)`)
        let mut cols = self.key_cols.clone();
        if self.attnums[..self.key_types.len()].contains(&0) {
            let mut v = Vec::new();
            for i in 0..self.key_types.len() {
                let p = crate::ruleutils::Pretty::flags(true);
                v.extend(crate::ruleutils::get_indexdef(
                    &cx.io,
                    self.oid,
                    i as i32 + 1,
                    true,
                    p,
                )?);
            }
            // (an index being built isn't in the executor's catalog)
            if v.len() == self.key_types.len() {
                cols = v.join(", ");
            }
        }
        Ok(format!("({})=({})", cols, vals.join(", ")))
    }

    /// The unique violation error of `values` (`_bt_check_unique`'s).
    fn dup_error(&self, cx: &ExecCx, values: &[Option<Datum>]) -> PgError {
        let detail = self.describe(cx, &values[..self.bt.keys.len()]);
        let mut e = error!(
            sqlstate::UNIQUE_VIOLATION,
            "duplicate key value violates unique constraint \"%s\"", &self.bt.name
        );
        // BuildIndexValueDescription: nothing when row-level security
        // hides the table's rows
        let rls = (cx.io.cat.index(self.oid))
            .is_some_and(|i| crate::rowsecurity::hides(&cx.io, i.indrelid));
        // BuildIndexValueDescription: SELECT on the table, or on every key
        // column (an expression column: no detail)
        let allowed = match (
            cx.io.env.filter(|e| !e.superuser),
            cx.io.cat.index(self.oid),
        ) {
            (Some(env), Some(i)) => {
                let cat = cx.io.cat;
                cat.pg_class_aclmask(
                    i.indrelid,
                    env.role,
                    catalog::ACL_SELECT,
                    catalog::MaskHow::Any,
                ) != 0
                    || i.indkey[..i.indnkeyatts as usize].iter().all(|&k| {
                        k != 0
                            && cat.pg_attribute_aclcheck(
                                i.indrelid,
                                k,
                                env.role,
                                catalog::ACL_SELECT,
                            )
                    })
            }
            _ => true,
        };
        if let Ok(d) = detail
            && !rls
            && allowed
        {
            e = e.detail("Key %s already exists.", errors::args![d]);
        }
        self.constraint_error(e)
    }

    /// `errtableconstraint`.
    fn constraint_error(&self, mut e: PgError) -> PgError {
        e.schema = self.schema.clone();
        e.table = Some(self.bt.heap_name.clone());
        e.constraint = Some(self.bt.name.clone());
        e
    }
}

/// `ExecCheckIndexConstraints` for one index: the heap tuple `row` would
/// conflict with, if any.
pub(crate) fn find_conflict(
    cx: &ExecCx,
    heap: RelFileLocator,
    ix: &IndexInfo,
    row: &Row,
) -> Result<Option<Tid>> {
    if ix.deferred && ix.checks_conflicts() {
        return Err(ix.constraint_error(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "ON CONFLICT does not support deferrable unique constraints/exclusion constraints as arbiters"
        )));
    }
    if ix.excl.is_some() {
        let Some(values) = ix.values(cx, row)? else {
            return Ok(None);
        };
        let hit = exclusion_conflict(cx, heap, ix, &values, None, Conflict::Report)?;
        return ssi_read_conflict(cx, heap, hit);
    }
    if !ix.bt.unique {
        return Ok(None);
    }
    let Some(values) = ix.values(cx, row)? else {
        return Ok(None);
    };
    let w = cx.wait(&ix.bt.heap_name);
    // check_exclusion_or_unique_constraint: FormIndexDatum of each row
    // found (an expression index runs its expressions on it again)
    let relid = cx.io.cat.index(ix.oid).map(|i| i.indrelid);
    let mut found = |tid: Tid| -> Result<()> {
        if let (false, Some(relid)) = (ix.exprs.is_empty(), relid)
            && let Some(t) = storage::heapam::read_tuple(cx.cluster, heap, tid)?
        {
            let row = heap_row(cx, relid, &t)?;
            for e in &ix.exprs {
                e.eval(&row, cx, None)?;
            }
        }
        Ok(())
    };
    let hit = nbtree::insert::find_conflict(cx.xact, Some(&w), &ix.bt, heap, &values, &mut found)?;
    ssi_read_conflict(cx, heap, hit)
}

/// Heap tuple `t` of table `relid` as a row (missing columns filled in).
fn heap_row(cx: &ExecCx, relid: Oid, t: &storage::HeapTuple) -> Result<Row> {
    let cat = cx.io.cat;
    let (desc, cols) = (cat.tuple_desc(relid), cat.columns(relid));
    Ok((t.deform(cx.cluster, cat, &desc)?.into_iter().enumerate())
        .map(|(i, v)| match v {
            None if i >= t.natts() => cols[i].missing_value(),
            v => v,
        })
        .collect())
}

/// check_exclusion_or_unique_constraint: the conflicting row decides what
/// INSERT ... ON CONFLICT does, so under SSI it has been read (the dirty
/// probe isn't an MVCC read): read it again with the statement's snapshot.
fn ssi_read_conflict(cx: &ExecCx, heap: RelFileLocator, hit: Option<Tid>) -> Result<Option<Tid>> {
    if let Some(tid) = hit
        && cx.xact.is_serializable()
    {
        storage::injection_point!(cx.xact, "check-exclusion-or-unique-constraint-conflict")?;
        cx.xact.fetch(heap, tid, cx.snapshot)?;
    }
    Ok(hit)
}

/// The deferred uniqueness check of DEFERRABLE constraint index `index`
/// for row `row` of table `relid`, stored at `tid`. `check` false: the
/// `UNIQUE_CHECK_PARTIAL` verdict when the row is written (could another
/// row conflict? then its `unique_key_recheck` event is queued); true: the
/// check itself (commands/constraint.c `unique_key_recheck`), a conflict
/// is the error.
// ponytail: builds the index's IndexInfo per row; cache it per statement
// if bulk loads into deferrable-constraint tables get slow.
pub(crate) fn unique_recheck(
    cx: &ExecCx,
    relid: Oid,
    index: Oid,
    row: &Row,
    tid: Tid,
    check: bool,
) -> Result<bool> {
    let cat = cx.io.cat;
    let heap = cat.locator(cx.cluster, relid)?;
    let ix = index_info(cat, cx.cluster, index, &heap_layout(cat, relid))?;
    if check {
        // deleted (or updated) since: nothing to check
        let live = match storage::heapam::read_tuple(cx.cluster, heap, tid)? {
            Some(t) => storage::heap::satisfies_dirty(&t, cx.xact)?.is_some(),
            None => false,
        };
        if !live {
            return Ok(false);
        }
    }
    let Some(values) = ix.values(cx, row)? else {
        return Ok(false);
    };
    if ix.excl.is_some() {
        let mode = if check {
            Conflict::Error
        } else {
            Conflict::Report
        };
        return Ok(exclusion_conflict(cx, heap, &ix, &values, Some(tid), mode)?.is_some());
    }
    // the check waits for a concurrent transaction's equal key; the
    // verdict at write time queues the check instead
    let w = cx.wait(&ix.bt.heap_name);
    let w = check.then_some(&w);
    match nbtree::insert::find_other(cx.xact, w, &ix.bt, heap, &values, Some(tid)) {
        Ok(None) => Ok(false),
        Ok(Some(_)) if check => Err(ix.dup_error(cx, &values)),
        Ok(Some(_)) => Ok(true),
        // a concurrent transaction's equal key: check again later
        Err(_) if !check => Ok(true),
        Err(e) => Err(e),
    }
}

/// `ExecInsertIndexTuples`: index the new heap tuple at `tid` in every
/// index of the table (unique ones checked right away).
pub(crate) fn insert_entries(
    cx: &ExecCx,
    heap: RelFileLocator,
    indexes: &[IndexInfo],
    row: &Row,
    tid: Tid,
) -> Result<()> {
    insert_entries_of(cx, heap, indexes.iter(), row, tid, None, None).map(drop)
}

/// `ExecInsertIndexTuples` with `EIIT_NO_DUPE_ERROR` (a speculative
/// insertion): the `arbiters` (index OIDs) report a possible conflict
/// instead of waiting or failing; true if one did (`specConflict`).
pub(crate) fn insert_entries_spec(
    cx: &ExecCx,
    heap: RelFileLocator,
    indexes: &[IndexInfo],
    row: &Row,
    tid: Tid,
    arbiters: &[Oid],
) -> Result<bool> {
    insert_entries_of(cx, heap, indexes.iter(), row, tid, Some(arbiters), None)
}

/// The index entries of an updated row's new version `tid`: none if the
/// update was HOT, but in the summarizing indexes if `summarized` (their
/// columns changed); else all (`TU_UpdateIndexes`). `updated`: the
/// columns the UPDATE sets, by attno - 1 (`ExecGetAllUpdatedCols`);
/// empty for an INSERT (no `indexUnchanged` hint).
pub(crate) fn update_entries(
    cx: &ExecCx,
    heap: RelFileLocator,
    indexes: &[IndexInfo],
    row: &Row,
    tid: Tid,
    (hot, summarized): (bool, bool),
    updated: &[bool],
) -> Result<()> {
    let all = !hot;
    let ixs = indexes
        .iter()
        .filter(|ix| all || summarized && ix.brin.is_some());
    let updated = (!updated.is_empty()).then_some(updated);
    insert_entries_of(cx, heap, ixs, row, tid, None, updated).map(drop)
}

/// `index_unchanged_by_update`: the UPDATE sets none of the columns the
/// index's keys, INCLUDE columns or expressions read.
fn index_unchanged_by_update(ix: &IndexInfo, updated: &[bool]) -> bool {
    !(ix.hint_cols.iter()).any(|&a| a > 0 && updated.get(a as usize - 1) == Some(&true))
}

fn insert_entries_of<'i>(
    cx: &ExecCx,
    heap: RelFileLocator,
    indexes: impl Iterator<Item = &'i IndexInfo>,
    row: &Row,
    tid: Tid,
    arbiters: Option<&[Oid]>,
    updated: Option<&[bool]>,
) -> Result<bool> {
    let mut spec_conflict = false;
    for ix in indexes {
        let Some(values) = ix.values(cx, row)? else {
            continue;
        };
        let no_dup = arbiters.is_some_and(|a| a.contains(&ix.oid));
        // ponytail: an exclusion arbiter reports what it sees, without
        // CEOUC_LIVELOCK_PREVENTING_WAIT's wait for an older inserter.
        let excl_mode = if no_dup {
            Conflict::Report
        } else {
            Conflict::Error
        };
        if let Some(g) = &ix.gin {
            let e = crate::ginutil::entries(g, &values)?;
            crate::ginutil::insert(cx, g, &e, tid)?;
            continue;
        }
        // index_insert: an AM without ampredlocks conflicts on the index
        if let Some(s) = &ix.spgist {
            storage::predicate::check_conflict_in(cx.xact, &s.loc, None, None)?;
            storage::spgist::insert::insert(cx.xact, s, &values, tid)?;
            continue;
        }
        if let Some(b) = &ix.brin {
            storage::predicate::check_conflict_in(cx.xact, &b.ix.loc, None, None)?;
            b.insert(cx, &values, tid)?;
            continue;
        }
        if let Some(am) = ix.ext {
            crate::extam::insert(cx, am, ix.oid, &values, tid)?;
            continue;
        }
        if let Some(h) = &ix.hash {
            // hashinsert: NULLs aren't indexed
            if let Some(Some(v)) = values.first() {
                let key = crate::hashutil::hashkey(&h.hash, v)?;
                storage::hash::insert::insert(cx.xact, &h.ix, key, tid)?;
            }
            continue;
        }
        if let Some(g) = &ix.gist {
            storage::gist::insert::insert(cx.xact, g, &values, tid)?;
            if !ix.deferred {
                let hit = exclusion_conflict(cx, heap, ix, &values, Some(tid), excl_mode)?;
                spec_conflict |= hit.is_some();
            }
            continue;
        }
        let dup = || ix.dup_error(cx, &values);
        // (only a unique check waits: no lock_timeout lookup per entry otherwise)
        let w = ix.bt.unique.then(|| cx.wait(""));
        if no_dup && ix.bt.unique {
            // UNIQUE_CHECK_PARTIAL
            spec_conflict |= !nbtree::insert::insert_partial(cx.xact, &ix.bt, heap, &values, tid)?;
        } else {
            // UNIQUE_CHECK_PARTIAL: a DEFERRABLE constraint is checked by
            // its unique_key_recheck trigger
            nbtree::insert::insert_wait(
                cx.xact,
                w.as_ref(),
                &ix.bt,
                heap,
                &values,
                tid,
                ix.bt.unique && !ix.deferred,
                updated.is_some_and(|u| index_unchanged_by_update(ix, u)),
                &dup,
            )?;
        }
        if ix.excl.is_some() && !ix.deferred {
            let hit = exclusion_conflict(cx, heap, ix, &values, Some(tid), excl_mode)?;
            spec_conflict |= hit.is_some();
        }
    }
    Ok(spec_conflict)
}

/// `check_exclusion_or_unique_constraint` for an exclusion constraint:
/// fail if a row the dirty snapshot sees conflicts with `values` (the
/// row at `tid`, if any, is the one being checked). `new_index`: the
/// errors of `IndexCheckExclusion`.
fn exclusion_conflict(
    cx: &ExecCx,
    heap: RelFileLocator,
    ix: &IndexInfo,
    values: &[Option<Datum>],
    tid: Option<Tid>,
    mode: Conflict,
) -> Result<Option<Tid>> {
    use storage::gist::scan::{KeyTest, Mode, ScanKey, search};
    let Some(ex) = &ix.excl else {
        return Ok(None);
    };
    let new_index = mode == Conflict::NewIndex;
    let nkey = ex.ops.len();
    if let Some((attname, typtype)) = &ex.period
        && let Some(v) = &values[nkey - 1]
    {
        let empty = match typtype {
            b'm' => types::multirange::range_count(v.as_bytes()) == 0,
            _ => types::range::range_flags(v.as_bytes()) & types::range::RANGE_EMPTY != 0,
        };
        if empty {
            return Err(error!(
                sqlstate::CHECK_VIOLATION,
                "empty WITHOUT OVERLAPS value found in column \"%s\" in relation \"%s\"",
                attname,
                &ix.bt.heap_name
            ));
        }
    }
    if values[..nkey].iter().any(Option::is_none) {
        return Ok(None);
    }
    // (index entry, heap tuple, recheck)
    let hits: Vec<(Tid, Tid, bool)> = match &ix.gist {
        Some(g) => {
            let keys: Vec<ScanKey> = (0..nkey)
                .map(|i| ScanKey {
                    attno: i + 1,
                    test: KeyTest::Op {
                        strategy: ex.strats[i],
                        subtype: 0,
                        arg: values[i].clone().unwrap(),
                    },
                })
                .collect();
            // a dirty snapshot: no SIREAD locks (SerializationNeededForRead)
            search(
                cx.cluster,
                g,
                &keys,
                &[],
                Mode::Tuples { want_itup: false },
                None,
            )?
            .into_iter()
            .map(|h| (h.tid, h.tid, h.recheck))
            .collect()
        }
        // ponytail: a btree exclusion constraint checks every heap tuple
        // per row (O(n) each); scan the btree with the = keys if it matters.
        None => {
            let mut v = Vec::new();
            nbtree::build::heap_scan(cx.xact, heap, &ix.bt.heap_name, None, |root, t, _| {
                v.push((root, t.tid, true));
                Ok(())
            })?;
            v
        }
    };
    for (root, at, recheck) in hits {
        if Some(root) == tid || Some(at) == tid {
            continue;
        }
        // an index entry: the live member of its HOT chain
        let dirty =
            |t: &storage::HeapTuple| Ok(storage::heap::satisfies_dirty(t, cx.xact)?.is_some());
        let t = if root == at {
            storage::heapam::hot_search(cx.cluster, heap, at, dirty)?
        } else {
            match storage::heapam::read_tuple(cx.cluster, heap, at)? {
                Some(t) if dirty(&t)? => Some(t),
                _ => None,
            }
        };
        let Some(t) = t else {
            continue;
        };
        let at = t.tid;
        if Some(at) == tid {
            continue;
        }
        let row = heap_row(cx, ex.heap, &t)?;
        let Some(existing) = ix.values(cx, &row)? else {
            continue;
        };
        if recheck {
            // index_recheck_constraint
            let mut conflict = true;
            for i in 0..nkey {
                let Some(e) = &existing[i] else {
                    conflict = false;
                    break;
                };
                if !op_holds(cx, ex.ops[i], ex.vtypes[i], e, values[i].as_ref().unwrap())? {
                    conflict = false;
                    break;
                }
            }
            if !conflict {
                continue;
            }
        }
        if mode == Conflict::Report {
            return Ok(Some(at));
        }
        let new = ix.describe(cx, &values[..ix.key_types.len()]);
        let old = ix.describe(cx, &existing[..ix.key_types.len()]);
        let mut e = if new_index {
            error!(
                sqlstate::EXCLUSION_VIOLATION,
                "could not create exclusion constraint \"%s\"", &ix.bt.name
            )
        } else {
            error!(
                sqlstate::EXCLUSION_VIOLATION,
                "conflicting key value violates exclusion constraint \"%s\"", &ix.bt.name
            )
        };
        e = match (new, old) {
            (Ok(n), Ok(o)) if new_index => {
                e.detail("Key %s conflicts with key %s.", errors::args![n, o])
            }
            (Ok(n), Ok(o)) => e.detail(
                "Key %s conflicts with existing key %s.",
                errors::args![n, o],
            ),
            _ if new_index => e.detail("Key conflicts exist.", vec![]),
            _ => e.detail("Key conflicts with existing key.", vec![]),
        };
        return Err(ix.constraint_error(e));
    }
    Ok(None)
}

/// What [`exclusion_conflict`] does on a conflict.
#[derive(Clone, Copy, PartialEq)]
enum Conflict {
    /// Report it (ON CONFLICT arbitration).
    Report,
    /// Fail (an insert).
    Error,
    /// Fail as `IndexCheckExclusion` does.
    NewIndex,
}

impl IndexInfo {
    /// Can a new row conflict here (`ii_Unique || ii_ExclusionOps`)?
    pub(crate) fn checks_conflicts(&self) -> bool {
        self.bt.unique || self.excl.is_some()
    }
}

/// Whether an update from `old` to `new` changes a column a foreign key
/// could reference: a key column of a unique index without expressions or
/// a predicate (relcache.c `RelationGetIndexAttrBitmap`'s
/// `INDEX_ATTR_BITMAP_KEY`, heapam.c `HeapDetermineColumnsInfo`'s binary
/// comparison).
pub(crate) fn keys_updated(
    indexes: &[IndexInfo],
    old: &[Option<Datum>],
    new: &[Option<Datum>],
) -> bool {
    indexes.iter().any(|ix| {
        ix.is_fk_key()
            && ix.attnums[..ix.nkey.min(ix.attnums.len())]
                .iter()
                .any(|&a| old.get(a as usize - 1) != new.get(a as usize - 1))
    })
}

/// `ExecUpdateLockMode`: whether the columns flagged in `cols` include a
/// key column (one a foreign key could reference).
pub(crate) fn key_cols_in(indexes: &[IndexInfo], cols: &[bool]) -> bool {
    (indexes.iter().filter(|ix| ix.is_fk_key())).any(|ix| {
        (ix.attnums[..ix.nkey.min(ix.attnums.len())].iter())
            .any(|&a| a > 0 && cols.get(a as usize - 1) == Some(&true))
    })
}

impl IndexInfo {
    /// Could a foreign key reference this index (`isKey`)?
    pub(crate) fn is_fk_key(&self) -> bool {
        self.fk_key
    }
}

/// `a op b` for an exclusion operator.
fn op_holds(cx: &ExecCx, opno: Oid, typ: Oid, a: &Datum, b: &Datum) -> Result<bool> {
    let cat = cx.io.cat;
    let o = cat.oper(opno).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for operator %u", opno
        )
    })?;
    let len = cat.typ(typ).map_or(-1, |t| t.typlen);
    let k = |d: &Datum| {
        Expr::Const(crate::nodes::Const {
            consttype: typ,
            consttypmod: -1,
            constcollid: 0,
            constlen: len,
            value: Some(d.clone()),
            location: crate::nodes::Loc(-1),
        })
    };
    let e = Expr::Op(crate::nodes::OpExpr {
        kind: crate::nodes::OpKind::Op,
        opno,
        opfuncid: o.oprcode,
        opresulttype: types::typoid::BOOL,
        opretset: false,
        opcollid: 0,
        // ponytail: the type's collation, not the index column's
        inputcollid: cat.typ(typ).map_or(0, |t| t.typcollation),
        args: vec![k(a), k(b)],
        location: crate::nodes::Loc(-1),
    });
    let st = compile(cat, &e, &Layout::new())?;
    Ok(st.eval(&[], cx, None)?.is_some_and(|d| d.as_bool()))
}

/// `index_build`: fill index `index` (empty, or a new file of REINDEX)
/// from its table and update both relations' stats. Returns the catalogs.
pub(crate) fn build_index(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    index: Oid,
    reindex: bool,
    concurrent: bool,
) -> Result<CatalogSnapshot> {
    let ind = cat.index(index).unwrap().clone();
    let heap = ind.indrelid;
    let on_session =
        (ctx.session.catalog.borrow().as_deref()).is_some_and(|s| std::ptr::eq(s, cat));
    // index_build and friends: index expressions run as the table's owner
    // in a security-restricted operation.
    // matches src/backend/catalog/index.c index_build, index_create
    let (ctx, _restricted) = ctx.restricted_as(cat.rel(heap).map_or(ctx.role, |r| r.relowner));
    let ctx = &ctx;
    let x = ctx.xact;
    let c = x.cluster();
    let layout = heap_layout(cat, heap);
    let mut info = index_info(cat, c, index, &layout)?;
    let mut ecx = crate::copy::bare_cx(ctx);
    // the new index is in `cat` (error details name its columns)
    ecx.io.cat = cat;
    // relcache.c RelationGetIndexPredicate: the predicate is folded once,
    // so a constant call in it runs even on an empty table
    if let Some(p) = &ind.indpred {
        let folded = crate::plan::clauses::fold_expr(&ecx, crate::nodes::read::string_to_node(p)?)?;
        info.pred = Some(compile(cat, &folded, &layout)?);
    }
    let desc = cat.tuple_desc(heap);
    let heap_loc = cat.locator(c, heap)?;
    let heap_name = cat.rel(heap).map_or(String::new(), |r| r.relname.clone());
    let mut tuples = Vec::new();
    let mut gin_rows = Vec::new();
    let mut gist_rows = Vec::new();
    let mut hash_rows = Vec::new();
    let mut ext_rows = Vec::new();
    let mut spgist_rows = Vec::new();
    let mut brin_rows = Vec::new();
    let mut live = Vec::new();
    // heapam_index_build_range_scan's heap scan counts as a seq scan
    ctx.session.stats.borrow_mut().count_scan(heap, 1);
    // a concurrent build sees what a new MVCC snapshot sees, not every row
    // not dead to all (heapam_index_build_range_scan, ii_Concurrent)
    let snap = concurrent.then(|| x.snapshot());
    let stats =
        nbtree::build::heap_scan(x, heap_loc, &heap_name, snap.as_ref(), |tid, t, alive| {
            ctx_check_cancel(ctx)?;
            ctx.session.stats.borrow_mut().count_returned(heap, 1);
            let row = t.deform(c, cat, &desc)?;
            let row: Row = (row.into_iter().enumerate())
                .map(|(i, v)| match v {
                    None if i >= t.natts() => cat.columns(heap)[i].missing_value(),
                    v => v,
                })
                .collect();
            if let Some(values) = info.values(&ecx, &row)? {
                match &info.gin {
                    Some(g) => gin_rows.push(storage::gin::build::BuildRow {
                        tid,
                        entries: crate::ginutil::entries(g, &values)?,
                    }),
                    None if info.spgist.is_some() => spgist_rows.push((tid, values)),
                    None if info.brin.is_some() => brin_rows.push((tid, values)),
                    None if info.ext.is_some() => ext_rows.push((tid, values)),
                    None if info.hash.is_some() => {
                        if let Some(Some(v)) = values.first() {
                            let h = &info.hash.as_ref().unwrap().hash;
                            hash_rows.push((crate::hashutil::hashkey(h, v)?, tid));
                        }
                    }
                    None if info.gist.is_some() => {
                        if alive {
                            live.push((tid, values.clone()));
                        }
                        gist_rows.push(storage::gist::build::BuildRow { tid, values })
                    }
                    None => {
                        if alive && info.excl.is_some() {
                            live.push((tid, values.clone()));
                        }
                        tuples.push(nbtree::build::BuildTuple { tid, values, alive })
                    }
                }
            }
            Ok(())
        })?;
    let allequalimage = cat.index_allequalimage(index);
    let dup = |values: &[Option<Datum>]| {
        let detail = info.describe(&ecx, &values[..info.bt.keys.len()]);
        let mut e = error!(
            sqlstate::UNIQUE_VIOLATION,
            "could not create unique index \"%s\"", &info.bt.name
        );
        e = match detail {
            Ok(d) => e.detail("Key %s is duplicated.", errors::args![d]),
            Err(_) => e.detail("Duplicate keys exist.", vec![]),
        };
        info.constraint_error(e)
    };
    let ntuples = match (&info.gin, &info.gist) {
        _ if info.brin.is_some() => {
            let n = c.nblocks(heap_loc)?;
            info.brin.as_ref().unwrap().build(&ecx, brin_rows, n)?
        }
        _ if info.ext.is_some() => crate::extam::build(cat, x, info.ext.unwrap(), index, ext_rows)?,
        _ if info.spgist.is_some() => {
            storage::spgist::insert::build(x, info.spgist.as_ref().unwrap(), spgist_rows)?
        }
        _ if info.hash.is_some() => {
            // hashbuild: buckets for estimate_rel_size's tuple count; sorted
            // when there are more than fit in memory or the buffers
            let n = c.nblocks(heap_loc)?;
            let (_, est) = crate::plan::cost::rel_size(cat, heap, n);
            let g = ctx.guc.guc();
            let mut threshold =
                g.int("maintenance_work_mem") as u64 * 1024 / storage::BLCKSZ as u64;
            let temp = cat.rel(index).is_some_and(|r| r.relpersistence == b't');
            let bufs = g.int(if temp {
                "temp_buffers"
            } else {
                "shared_buffers"
            });
            threshold = threshold.min(bufs as u64);
            let h = info.hash.as_ref().unwrap();
            storage::hash::insert::build(x, &h.ix, hash_rows, est, threshold)?
        }
        (Some(g), _) => storage::gin::build::build(c, &g.ix, gin_rows)?,
        (_, Some(g)) => {
            storage::gist::build::build(c, g, gist_rows, crate::gistutil::options(cat, index))?
        }
        _ => nbtree::build::build(c, &info.bt, allequalimage, tuples, &dup)?,
    };
    // IndexCheckExclusion
    if info.excl.is_some() {
        let heap_loc = cat.locator(c, heap)?;
        for (tid, values) in &live {
            ctx_check_cancel(ctx)?;
            exclusion_conflict(
                &ecx,
                heap_loc,
                &info,
                values,
                Some(*tid),
                Conflict::NewIndex,
            )?;
        }
    }

    let autovacuum = ctx
        .guc
        .guc()
        .get("autovacuum")
        .and_then(|v| crate::utility::guc_bool(&v))
        .unwrap_or(true);
    // procedural code in the index expressions changed the catalogs the
    // build ran on (the session's, as in a concurrent build's own
    // transaction): the stats go on top
    let changed = on_session
        .then(|| ctx.session.take_changed_catalog())
        .flatten();
    let base = changed.as_deref().unwrap_or(cat);
    let mut snap = base.index_update_stats(x, heap, true, stats.heap_tuples, autovacuum)?;
    snap = snap.index_update_stats(x, index, false, ntuples, autovacuum)?;
    if stats.broken_hot_chain && !reindex {
        snap = snap.set_index_checkxmin(x, index)?;
    }
    x.command_counter_increment()?;
    Ok(snap)
}

/// The index columns of every row of index `index`'s table, as a build
/// scan sees them (`table_index_build_scan`), in heap order; with `snap`
/// only the rows it sees (`ext::storage::Storage::index_build_scan`).
pub(crate) fn index_rows(
    cx: &ExecCx,
    index: Oid,
    snap: Option<&storage::Snapshot>,
) -> Result<Vec<(Tid, Vec<Option<Datum>>)>> {
    let cat = cx.io.cat;
    let c = cx.cluster;
    let heap = cat.index(index).map_or(0, |i| i.indrelid);
    let layout = heap_layout(cat, heap);
    let info = index_info(cat, c, index, &layout)?;
    let desc = cat.tuple_desc(heap);
    let heap_loc = cat.locator(c, heap)?;
    let heap_name = cat.rel(heap).map_or(String::new(), |r| r.relname.clone());
    let mut out = Vec::new();
    nbtree::build::heap_scan(cx.xact, heap_loc, &heap_name, snap, |tid, t, _| {
        cx.check_cancel()?;
        let row = t.deform(c, cat, &desc)?;
        let row: Row = (row.into_iter().enumerate())
            .map(|(i, v)| match v {
                None if i >= t.natts() => cat.columns(heap)[i].missing_value(),
                v => v,
            })
            .collect();
        if let Some(values) = info.values(cx, &row)? {
            out.push((tid, values));
        }
        Ok(())
    })?;
    Ok(out)
}

pub(crate) fn ctx_check_cancel(ctx: &QueryCtx) -> Result<()> {
    if ctx.cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(error!(
            sqlstate::QUERY_CANCELED,
            "canceling statement due to user request"
        ));
    }
    Ok(())
}

/// The relation named by a DROP/REINDEX name list.
fn lookup(cx: &Cx, names: &[&str]) -> Result<(Option<String>, String, Option<Oid>)> {
    let cat = cx.cat;
    let (schema, relname) = cat.deconstruct_qualified_name(names)?;
    let relid = match schema {
        Some(s) => match cat.lookup_explicit_namespace(cx.sp, s, true)? {
            Some(n) => cat.rel_by_name(relname, n).map(|r| r.oid),
            None => {
                return Err(error!(
                    sqlstate::UNDEFINED_SCHEMA,
                    "schema \"%s\" does not exist", s
                ));
            }
        },
        None => cat.relname_get_relid(cx.sp, relname),
    };
    Ok((schema.map(String::from), relname.to_string(), relid))
}

/// DROP INDEX (`RemoveRelations` with `OBJECT_INDEX`).
fn drop_index(
    cx: &Cx,
    stmt: &ast::DropStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    if stmt.concurrent {
        if stmt.objects.len() > 1 {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "DROP INDEX CONCURRENTLY does not support dropping multiple objects"
            ));
        }
        if stmt.behavior == ast::DropBehavior::Cascade {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "DROP INDEX CONCURRENTLY does not support CASCADE"
            ));
        }
    }
    let mut targets = Vec::new();
    let mut concurrent = false;
    for obj in &stmt.objects {
        let Node::List(l) = obj else {
            return Err(not_supported("this DROP target"));
        };
        let names: Vec<&str> = l
            .iter()
            .filter_map(|n| match n {
                Node::String(s) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        let schema_missing = |e: &PgError| e.code == sqlstate::UNDEFINED_SCHEMA;
        let (_, relname, relid) = match lookup(cx, &names) {
            Ok(v) => v,
            Err(e) if stmt.missing_ok && schema_missing(&e) => {
                let (schema, _) = cat.deconstruct_qualified_name(&names)?;
                notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "schema \"%s\" does not exist, skipping",
                    schema.unwrap_or_default()
                ));
                continue;
            }
            Err(e) => return Err(e),
        };
        let Some(relid) = relid else {
            if stmt.missing_ok {
                notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "index \"%s\" does not exist, skipping",
                    &relname
                ));
                continue;
            }
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "index \"%s\" does not exist", &relname
            ));
        };
        let rel = cat.rel(relid).unwrap();
        if !matches!(rel.relkind, b'i' | b'I') {
            let mut e = error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not an index", &relname
            );
            if let Some(h) = crate::utility::wrong_kind_hint(rel.relkind) {
                e = e.hint(h, vec![]);
            }
            return Err(e);
        }
        if !crate::aclchk::owns(ctx, rel.relowner) {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be owner of index %s", &relname
            ));
        }
        if relid < storage::xact::FIRST_NORMAL_OBJECT_ID {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied: \"%s\" is a system catalog", &relname
            ));
        }
        // RangeVarCallbackForDropRelation: the table, then the index.
        // CONCURRENTLY (not on a temporary index) takes
        // ShareUpdateExclusiveLock and drops in phases ([`drop_concurrently`]).
        concurrent =
            stmt.concurrent && rel.relpersistence != b't' && ctx.session.xact_end.is_some();
        let mode = if concurrent {
            storage::lmgr::SHARE_UPDATE_EXCLUSIVE
        } else {
            storage::lmgr::ACCESS_EXCLUSIVE
        };
        if let Some(i) = cat.index(relid) {
            crate::lockcmds::lock_rel(ctx, i.indrelid, mode)?;
        }
        crate::lockcmds::lock_rel(ctx, relid, mode)?;
        if stmt.concurrent && rel.relpersistence != b't' && rel.relkind == b'I' {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot drop partitioned index \"%s\" concurrently", &relname
            ));
        }
        // RemoveRelations: every partition of the table before the index
        // partitions (the deletion locks those), the order queries use
        if rel.relkind == b'I'
            && let Some(i) = cat.index(relid)
        {
            for t in cat.find_all_inheritors(i.indrelid) {
                crate::lockcmds::lock_rel(ctx, t, mode)?;
            }
            for x in cat.find_all_inheritors(relid) {
                crate::lockcmds::lock_rel(ctx, x, mode)?;
            }
        }
        // An index partition goes with its parent only (DEPENDENCY_PARTITION_PRI).
        if rel.relispartition
            && let Some(&p) = cat.inheritance_parents(relid).first()
        {
            let pname = cat.rel(p).map_or("", |r| r.relname.as_str());
            let m = |id: &'static str, args: Vec<Arg>| Arg::Msg(errors::Msg { id, args });
            return Err(error!(
                sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                "cannot drop %s because %s requires it",
                m("index %s", errors::args![&relname]),
                m("index %s", errors::args![pname])
            )
            .hint(
                "You can drop %s instead.",
                vec![m("index %s", errors::args![pname])],
            ));
        }
        // An index a constraint owns can't go on its own.
        if let Some(con) = cat
            .constraints_of(cat.index(relid).map_or(0, |i| i.indrelid))
            .find(|c| c.conindid == relid && matches!(c.contype, b'p' | b'u' | b'x'))
        {
            let table = cat.rel(con.conrelid).map_or("", |r| r.relname.as_str());
            let m = |id: &'static str, args: Vec<Arg>| Arg::Msg(errors::Msg { id, args });
            return Err(error!(
                sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                "cannot drop %s because %s requires it",
                m("index %s", errors::args![&relname]),
                m(
                    "constraint %s on table %s",
                    errors::args![&con.conname, table]
                )
            )
            .hint(
                "You can drop %s instead.",
                vec![m(
                    "constraint %s on table %s",
                    errors::args![&con.conname, table],
                )],
            ));
        }
        targets.push(relid);
    }
    let mut snap: Option<CatalogSnapshot> = None;
    for relid in targets {
        // index_drop
        crate::trigger::check_not_in_use(ctx, relid, "DROP INDEX")?;
        // Foreign keys referencing through a plain unique index depend on
        // it (CreateConstraintEntry's dependency on indexRelId).
        let cur = snap.as_ref().unwrap_or(cat);
        let fks = crate::fkeys::dependent_fks(cur, |f| f.conindid == relid);
        let cascade = stmt.behavior == ast::DropBehavior::Cascade;
        let root = (1259, relid, 0);
        let ccx = cx.with_cat(cur);
        if let Some(c) =
            crate::fkeys::drop_dependent_fks(&ccx, ctx, root, root, &fks, cascade, notices)?
        {
            snap = Some(c);
        }
        if concurrent {
            drop_concurrently(ctx, cat, relid)?;
            return Ok(None);
        }
        let cur = snap.as_ref().unwrap_or(cat);
        let next = cur.drop_index(ctx.xact, relid)?;
        ctx.xact.command_counter_increment()?;
        snap = Some(next);
    }
    Ok(snap)
}

/// index_drop's concurrent path: index `index` stops being used by new
/// queries, then by writers, each step committed and waited out, before
/// it goes. A failure leaves it invalid (or dead), for DROP INDEX again.
// matches src/backend/catalog/index.c index_drop (concurrent),
// index_concurrently_set_dead
fn drop_concurrently(ctx: &QueryCtx, cat: &CatalogSnapshot, index: Oid) -> Result<()> {
    let x = ctx.xact;
    let heap = cat.index(index).unwrap().indrelid;
    // LockRelationIdForSession on both
    let session = storage::lmgr::SessionLocks::new(x.cluster(), ctx.session.backend_pid);
    for r in [heap, index] {
        let tag = (crate::lockcmds::lock_db(ctx, r), r, 0, 0);
        session.lock(x, tag, storage::lmgr::SHARE_UPDATE_EXCLUSIVE, true)?;
    }
    let peer = session.owner();
    let cleared = cat.set_index_flags(x, index, &CLEAR_VALID)?;
    let cat = commit_and_restart(ctx, Some(cleared))?;
    // the queries that may use it end; writers still insert into it
    let ae = storage::lmgr::ACCESS_EXCLUSIVE;
    crate::lockcmds::wait_for_lockers(ctx, heap, ae, peer)?;
    let dead = cat.index_set_dead(x, index)?;
    let cat = commit_and_restart(ctx, Some(dead))?;
    // the writers that may insert into it end
    crate::lockcmds::wait_for_lockers(ctx, heap, ae, peer)?;
    let dropped = drop_dead(ctx, &session, &cat, &[index])?;
    commit_and_restart(ctx, dropped)?;
    Ok(())
}

/// `INDEX_DROP_CLEAR_VALID`: no new query uses the index.
const CLEAR_VALID: [(&str, bool); 3] = [
    ("indisvalid", false),
    ("indisclustered", false),
    ("indisreplident", false),
];

/// The last step of DROP INDEX / REINDEX CONCURRENTLY: drop `indexes`,
/// dead and waited out. Nothing should use them now; the
/// AccessExclusiveLock also waits out a statement that read the catalogs
/// before they died and locks only now (stock's relcache invalidation
/// covers that: P2-42).
///
/// `session` holds ShareUpdateExclusiveLock on the tables and indexes; the
/// AccessExclusiveLock is taken by it too (a transaction lock would wait
/// for it), released when it goes, after the commit.
fn drop_dead(
    ctx: &QueryCtx,
    session: &storage::lmgr::SessionLocks,
    cat: &CatalogSnapshot,
    indexes: &[Oid],
) -> Result<Option<CatalogSnapshot>> {
    each_index(ctx, cat, indexes, |snap, index| {
        let tag = (crate::lockcmds::lock_db(ctx, index), index, 0, 0);
        session.lock(ctx.xact, tag, storage::lmgr::ACCESS_EXCLUSIVE, true)?;
        snap.drop_index(ctx.xact, index)
    })
}

/// `f` on each of `ids` in turn, each seeing the catalogs the one before
/// made; the last ones (`None` if `ids` is empty).
fn each_index(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    ids: &[Oid],
    mut f: impl FnMut(&CatalogSnapshot, Oid) -> Result<CatalogSnapshot>,
) -> Result<Option<CatalogSnapshot>> {
    let mut snap: Option<CatalogSnapshot> = None;
    for &id in ids {
        let next = f(snap.as_ref().unwrap_or(cat), id)?;
        ctx.xact.command_counter_increment()?;
        snap = Some(next);
    }
    Ok(snap)
}

/// REINDEX INDEX / TABLE (`ReindexIndex`, `ReindexTable`): each index
/// gets a new file, built from the table; CONCURRENTLY, a copy built in
/// phases replaces it ([`reindex_concurrently`]).
fn reindex(
    cx: &Cx,
    stmt: &ast::ReindexStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    // ExecReindex: option list
    let mut concurrent = false;
    let mut verbose = false;
    let mut tsname = None;
    for p in &stmt.params {
        match p.defname.as_str() {
            "verbose" => verbose = crate::basetype::def_get_boolean(p)?,
            "concurrently" => concurrent = crate::basetype::def_get_boolean(p)?,
            "tablespace" => tsname = Some(crate::basetype::def_get_string(p)?),
            n => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "unrecognized %s option \"%s\"", "REINDEX", n
                ));
            }
        }
    }
    // params.tablespaceOid (0: the database's default); the owner may move there.
    let spc = match tsname {
        None => None,
        Some(n) => {
            let t = cat.tablespace_by_name(ctx.xact, &n)?.ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "tablespace \"%s\" does not exist", &n
                )
            })?;
            if t.oid != cat.db.tablespace && !cat.tablespace_create_ok(&t, ctx.role) {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied for tablespace %s", &t.spcname
                ));
            }
            Some(if t.oid == cat.db.tablespace { 0 } else { t.oid })
        }
    };
    let rv = match (&stmt.kind, &stmt.relation) {
        (ReindexObjectType::Index | ReindexObjectType::Table, Some(rv)) => rv,
        _ => return reindex_multiple(cx, stmt, ctx, notices, spc, concurrent),
    };
    let relid = cat
        .range_var_get_relid(
            cx.sp,
            rv.catalogname.as_deref(),
            rv.schemaname.as_deref(),
            &rv.relname,
            false,
        )?
        .unwrap();
    let rel = cat.rel(relid).unwrap().clone();
    // the tables REINDEX TABLE names (ReindexRelationConcurrently's heapRelationIds)
    let mut tables = Vec::new();
    let indexes: Vec<(Oid, Option<Oid>)> = match stmt.kind {
        // ReindexPartitions: the indexes of the leaf partitions
        ReindexObjectType::Index if rel.relkind == b'I' => {
            if !heap_maintained(ctx, cat, relid) {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied for index %s", &rel.relname
                ));
            }
            prevent_in_block(ctx, "REINDEX INDEX", "index", cat, relid)?;
            (cat.find_all_inheritors(relid).into_iter())
                .filter(|&i| cat.rel(i).is_some_and(|r| r.relkind == b'i'))
                .map(|i| (i, spc))
                .collect()
        }
        ReindexObjectType::Table if rel.relkind == b'p' => {
            if !heap_maintained(ctx, cat, relid) {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied for table %s", &rel.relname
                ));
            }
            let mut v = Vec::new();
            for t in cat.find_all_inheritors(relid) {
                if cat.rel(t).is_some_and(|r| matches!(r.relkind, b'r' | b'm')) {
                    tables.push(t);
                    v.extend(table_indexes(cat, t, spc, concurrent, notices));
                }
            }
            prevent_in_block(ctx, "REINDEX TABLE", "table", cat, relid)?;
            v
        }
        ReindexObjectType::Index => {
            if rel.relkind != b'i' {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not an index", &rv.relname
                ));
            }
            if !heap_maintained(ctx, cat, relid) {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied for index %s", &rel.relname
                ));
            }
            vec![(relid, spc)]
        }
        _ => {
            if !matches!(rel.relkind, b'r' | b'm' | b't') {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not a table or materialized view", &rv.relname
                ));
            }
            if !heap_maintained(ctx, cat, relid) {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied for table %s", &rel.relname
                ));
            }
            let v = table_indexes(cat, relid, spc, concurrent, notices);
            if rel.relkind != b't' {
                tables.push(relid);
            }
            if v.is_empty() {
                let conc = concurrent && rel.relpersistence != b't';
                notices.push(if conc {
                    report!(
                        Notice,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "table \"%s\" has no indexes that can be reindexed concurrently",
                        &rel.relname
                    )
                } else {
                    report!(
                        Notice,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "table \"%s\" has no indexes to reindex",
                        &rel.relname
                    )
                });
                return Ok(None);
            }
            v
        }
    };
    reindex_all(ctx, cat, indexes, &tables, concurrent, verbose)
}

/// `has_privs_of_role(GetUserId(), ROLE_PG_MAINTAIN)`.
fn pg_maintain(ctx: &QueryCtx) -> bool {
    ctx.catalog
        .has_privs_of_role(ctx.role, catalog::ROLE_PG_MAINTAIN)
}

/// MAINTAIN on the table of `relid` (an index: its heap).
fn heap_maintained(ctx: &QueryCtx, cat: &CatalogSnapshot, relid: Oid) -> bool {
    let heap = cat.index(relid).map_or(relid, |i| i.indrelid);
    crate::aclchk::maintains(ctx, cat, heap)
}

/// A table's indexes, then its TOAST table's, which stay where they are
/// (`reindex_relation` clears tablespaceOid for the TOAST table).
///
/// For REINDEX CONCURRENTLY, invalid indexes and (on the table itself)
/// exclusion constraint indexes are skipped with a WARNING
/// (ReindexRelationConcurrently).
fn table_indexes(
    cat: &CatalogSnapshot,
    t: Oid,
    spc: Option<Oid>,
    concurrent: bool,
    notices: &mut Vec<PgError>,
) -> Vec<(Oid, Option<Oid>)> {
    let mut keep = |i: &catalog::PgIndex, exclusion_ok: bool| {
        if !concurrent {
            return true;
        }
        let r = cat.rel(i.indexrelid).unwrap();
        let n = cat
            .namespace(r.relnamespace)
            .map_or("", |n| n.nspname.as_str());
        if !i.indisvalid {
            notices.push(
                report!(
                    Warning,
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "skipping reindex of invalid index \"%s.%s\"",
                    n,
                    &r.relname
                )
                .hint("Use DROP INDEX or REINDEX INDEX.", vec![]),
            );
            false
        } else if i.indisexclusion && !exclusion_ok {
            notices.push(report!(
                Warning,
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot reindex exclusion constraint index \"%s.%s\" concurrently, skipping",
                n,
                &r.relname
            ));
            false
        } else {
            true
        }
    };
    let mut v: Vec<_> = cat
        .indexes_of(t)
        .filter(|i| keep(i, false))
        .map(|i| (i.indexrelid, spc))
        .collect();
    if let Some(toast) = cat.rel(t).map(|r| r.reltoastrelid).filter(|&o| o != 0) {
        v.extend(
            cat.indexes_of(toast)
                .filter(|i| keep(i, true))
                .map(|i| (i.indexrelid, None)),
        );
    }
    v
}

/// `ReindexMultipleTables`: REINDEX SCHEMA / SYSTEM / DATABASE.
fn reindex_multiple(
    cx: &Cx,
    stmt: &ast::ReindexStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
    spc: Option<Oid>,
    concurrent: bool,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let kind = stmt.kind;
    let name = stmt.name.as_deref();
    if kind == ReindexObjectType::System && concurrent {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot reindex system catalogs concurrently"
        ));
    }
    let nsp = if kind == ReindexObjectType::Schema {
        let name = name.unwrap_or_default();
        let Some(nsp) = cat.namespace_by_name(name) else {
            return Err(error!(
                sqlstate::UNDEFINED_SCHEMA,
                "schema \"%s\" does not exist", name
            ));
        };
        if !crate::aclchk::owns(ctx, nsp.nspowner) && !pg_maintain(ctx) {
            return Err(crate::aclchk::not_owner_error(ObjectType::Schema, name));
        }
        Some(nsp.oid)
    } else {
        let db = cat.database(cat.db.oid).unwrap();
        if name.is_some_and(|n| n != db.datname) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "can only reindex the currently open database"
            ));
        }
        if !crate::aclchk::owns(ctx, db.datdba) && !pg_maintain(ctx) {
            return Err(crate::aclchk::not_owner_error(
                ObjectType::Database,
                &db.datname,
            ));
        }
        None
    };
    let catalog_oid = |o: Oid| o < storage::xact::FIRST_NORMAL_OBJECT_ID;
    let mut rels: Vec<Oid> = (cat.rows.class.iter())
        .filter(|c| matches!(c.relkind, b'r' | b'm') && nsp.is_none_or(|n| c.relnamespace == n))
        .map(|c| c.oid)
        .collect();
    rels.sort_unstable();
    // pg_class first: reindexing itself updates it.
    rels.sort_by_key(|&o| o != 1259);
    let mut idxs = Vec::new();
    let mut tables = Vec::new();
    let (mut concurrent_warning, mut tablespace_warning) = (false, false);
    for t in rels {
        let r = cat.rel(t).unwrap();
        if r.relpersistence == b't' && crate::tablecmds::others_temp(cat, ctx, t) {
            continue;
        }
        if (kind == ReindexObjectType::System && !catalog_oid(t))
            || (kind == ReindexObjectType::Database && catalog_oid(t))
        {
            continue;
        }
        // RangeVarCallbackMaintainsTable's check, skipping what fails it
        if !crate::aclchk::maintains(ctx, cat, t) {
            continue;
        }
        if concurrent && catalog_oid(t) {
            if !concurrent_warning {
                notices.push(report!(
                    Warning,
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot reindex system catalogs concurrently, skipping all"
                ));
            }
            concurrent_warning = true;
            continue;
        }
        if spc.is_some() && (r.relfilenode == 0 || crate::tablecmds::is_system_class(cat, t)) {
            if !tablespace_warning {
                notices.push(report!(
                    Warning,
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "cannot move system relations, skipping all"
                ));
            }
            tablespace_warning = true;
            continue;
        }
        tables.push(t);
        idxs.extend(table_indexes(cat, t, spc, concurrent, notices));
    }
    reindex_all(ctx, cat, idxs, &tables, concurrent, false)
}

/// The ordinary tables and materialized views of schema `nsp`, other
/// sessions' temporary ones left out (`ReindexMultipleTables`).
pub(crate) fn schema_tables(cat: &CatalogSnapshot, nsp: Oid) -> Vec<Oid> {
    let mut v: Vec<Oid> = (cat.rows.class.iter())
        .filter(|c| c.relnamespace == nsp && matches!(c.relkind, b'r' | b'm'))
        .map(|c| c.oid)
        .collect();
    v.sort_unstable();
    v
}

/// The `PreventInTransactionBlock` names of the index commands that can't
/// run in a block (utility.c, ExecReindex, ReindexMultipleTables). The
/// partitioned REINDEX TABLE/INDEX check comes later, in the reindex itself.
pub(crate) fn top_level_only(stmt: &Stmt) -> Option<&'static str> {
    match stmt {
        Stmt::Index(i) if i.concurrent => Some("CREATE INDEX CONCURRENTLY"),
        Stmt::Drop(d) if d.concurrent && d.remove_type == ast::ObjectType::Index => {
            Some("DROP INDEX CONCURRENTLY")
        }
        Stmt::Reindex(r) => match r.kind {
            ReindexObjectType::Schema => Some("REINDEX SCHEMA"),
            ReindexObjectType::System => Some("REINDEX SYSTEM"),
            ReindexObjectType::Database => Some("REINDEX DATABASE"),
            _ => None,
        },
        _ => None,
    }
}

/// `PreventInTransactionBlock` inside ReindexPartitions, with the error
/// context `reindex_error_callback` adds.
fn prevent_in_block(
    ctx: &QueryCtx,
    stmt: &'static str,
    what: &'static str,
    cat: &CatalogSnapshot,
    relid: Oid,
) -> Result<()> {
    let msg = match ctx.session.block_state.get() {
        0 => return Ok(()),
        1 => "%s cannot run inside a transaction block",
        3 => "%s cannot be executed from a function",
        _ => "%s cannot run inside a subtransaction",
    };
    let rel = cat.rel(relid).unwrap();
    let nsp = cat
        .namespace(rel.relnamespace)
        .map_or("", |n| n.nspname.as_str());
    let mut e = PgError::new(
        errors::Severity::Error,
        sqlstate::ACTIVE_SQL_TRANSACTION,
        msg,
        errors::args![stmt],
    );
    // (reindex_error_callback)
    let ctxmsg = if what == "table" {
        "while reindexing partitioned table \"%s.%s\""
    } else {
        "while reindexing partitioned index \"%s.%s\""
    };
    e.context = Some(errors::Msg {
        id: ctxmsg,
        args: errors::args![nsp, &rel.relname],
    });
    Err(e)
}

/// Rebuild each of `indexes` in turn. `concurrent`: the tables and
/// indexes stay open throughout (indexcmds.c `ReindexPinRelations`), else
/// each index and its table while it is rebuilt (index.c `reindex_index`).
/// Each index comes with the tablespace to move it to (0: the database's default).
fn reindex_all(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    indexes: Vec<(Oid, Option<Oid>)>,
    tables: &[Oid],
    concurrent: bool,
    verbose: bool,
) -> Result<Option<CatalogSnapshot>> {
    let x = ctx.xact;
    let heap = |i: Oid| cat.index(i).map_or(0, |i| i.indrelid);
    // IsSystemRelation: catalogs and TOAST (pg_toast is namespace 99)
    let system = |o: Oid| {
        o < storage::xact::FIRST_NORMAL_OBJECT_ID
            || cat.rel(o).is_some_and(|r| {
                r.relnamespace == catalog::PG_CATALOG_NAMESPACE || r.relnamespace == 99
            })
    };
    let move_err = |o: Oid| {
        error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot move system relation \"%s\"",
            cat.rel(o).map_or("", |r| r.relname.as_str())
        )
    };
    if concurrent {
        // ReindexRelationConcurrently
        for &(i, spc) in &indexes {
            if heap(i) < storage::xact::FIRST_NORMAL_OBJECT_ID {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot reindex system catalogs concurrently"
                ));
            }
            if spc.is_some() && system(i) {
                return Err(move_err(i));
            }
            // index_concurrently_create_copy
            if cat.index(i).is_some_and(|x| x.indisexclusion) {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "concurrent index creation for exclusion constraints is not supported"
                ));
            }
        }
        if indexes
            .iter()
            .any(|x| x.1 == Some(storage::smgr::GLOBAL_TABLESPACE))
        {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot move non-shared relation to tablespace \"%s\"", "pg_global"
            ));
        }
    }
    // indexes of permanent tables build in phases
    // ([`reindex_concurrently`]); the others the plain way, below.
    let (phased, indexes): (Vec<_>, Vec<_>) = indexes.into_iter().partition(|&(i, _)| {
        concurrent
            && ctx.session.xact_end.is_some()
            && cat.rel(i).is_some_and(|r| r.relpersistence != b't')
    });
    let _pinned = concurrent.then(|| {
        let mut v: Vec<Oid> = indexes.iter().map(|&(i, _)| heap(i)).collect();
        v.sort_unstable();
        v.dedup();
        v.extend(indexes.iter().map(|x| x.0));
        ctx.session.hold_rels(v)
    });
    // ReindexRelationConcurrently's WaitForLockersMultiple: wait out the
    // writers of the tables and the users of the old indexes first, so
    // the plain locks below don't queue in front of newcomers meanwhile
    if concurrent {
        for &(index, _) in &indexes {
            crate::lockcmds::wait_for_lockers(ctx, heap(index), storage::lmgr::SHARE, 0)?;
            crate::lockcmds::wait_for_lockers(ctx, index, storage::lmgr::ACCESS_EXCLUSIVE, 0)?;
        }
    }
    let mut snap: Option<CatalogSnapshot> = None;
    for (index, spc) in indexes {
        // reindex_index: CheckRelationTableSpaceMove
        let mut new_spc = None;
        if let Some(s) = spc {
            if system(index) && !concurrent {
                return Err(move_err(index));
            }
            let r = cat.rel(index).unwrap();
            if s != r.reltablespace {
                if s == storage::smgr::GLOBAL_TABLESPACE {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "only shared relations can be placed in pg_global tablespace"
                    ));
                }
                if crate::tablecmds::others_temp(cat, ctx, index) {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot move temporary tables of other sessions"
                    ));
                }
                new_spc = Some(s);
            }
        }
        // reindex_index: ShareLock on the table keeps writers out of the
        // build, AccessExclusiveLock on the index. CONCURRENTLY here (a
        // temporary table) runs the plain way, so it needs them too (writers
        // opened the old file after it was dropped: P2-20 crashtest).
        crate::lockcmds::lock_rel(ctx, heap(index), storage::lmgr::SHARE)?;
        crate::lockcmds::lock_rel(ctx, index, storage::lmgr::ACCESS_EXCLUSIVE)?;
        if !concurrent {
            crate::trigger::check_not_in_use(ctx, index, "REINDEX INDEX")?;
        }
        let _open = (!concurrent).then(|| ctx.session.hold_rels(vec![heap(index), index]));
        let cur = snap.as_ref().unwrap_or(cat);
        let next = cur.reindex_new_file(x, index, new_spc)?;
        x.command_counter_increment()?;
        let mut built = build_index(ctx, &next, index, true, concurrent)?;
        // reindex_index: a rebuilt invalid index becomes valid
        if cat.index(index).is_some_and(|i| !i.indisvalid) {
            built = built.set_index_valid(x, index, true)?;
            x.command_counter_increment()?;
        }
        snap = Some(built);
        if verbose {
            report_reindexed(ctx, cat, index, concurrent);
        }
    }
    if phased.is_empty() {
        return Ok(snap);
    }
    let news = reindex_concurrently(ctx, cat, snap, &phased, tables)?;
    if verbose {
        let cat = ctx.session.catalog.borrow().clone().unwrap();
        for index in news {
            report_reindexed(ctx, &cat, index, true);
        }
    }
    Ok(None)
}

/// REINDEX (VERBOSE)'s INFO for `index`.
fn report_reindexed(ctx: &QueryCtx, cat: &CatalogSnapshot, index: Oid, concurrent: bool) {
    // (pg_rusage_show: no usage numbers kept)
    let r = cat.rel(index).unwrap();
    let n = cat
        .namespace(r.relnamespace)
        .map_or("", |n| n.nspname.as_str());
    let detail = "CPU: user: 0.00 s, system: 0.00 s, elapsed: 0.00 s";
    let i = if concurrent {
        report!(
            Info,
            sqlstate::SUCCESSFUL_COMPLETION,
            "index \"%s.%s\" was reindexed",
            n,
            &r.relname
        )
    } else {
        report!(
            Info,
            sqlstate::SUCCESSFUL_COMPLETION,
            "index \"%s\" was reindexed",
            &r.relname
        )
        .detail("%s", errors::args![detail])
    };
    ctx.session.notices.borrow_mut().push(i);
}

/// `ReindexRelationConcurrently` for `indexes` (each with the
/// tablespace to move it to): a copy of each is made, built and validated
/// as CREATE INDEX CONCURRENTLY does, swapped in for the old one, which
/// then dies and goes as DROP INDEX CONCURRENTLY's does. Each phase is a
/// transaction of its own; `cat` (the catalogs so far) is committed by
/// the first.
// matches src/backend/commands/indexcmds.c ReindexRelationConcurrently
fn reindex_concurrently(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    ours: Option<CatalogSnapshot>,
    indexes: &[(Oid, Option<Oid>)],
    tables: &[Oid],
) -> Result<Vec<Oid>> {
    let x = ctx.xact;
    let sue = storage::lmgr::SHARE_UPDATE_EXCLUSIVE;
    let session = storage::lmgr::SessionLocks::new(x.cluster(), ctx.session.backend_pid);
    let lock_session = |r: Oid| {
        let tag = (crate::lockcmds::lock_db(ctx, r), r, 0, 0);
        session.lock(x, tag, sue, true)
    };
    // Phase 1: the copies, in the catalogs only (not ready, not valid)
    let mut snap = ours;
    let mut pairs = Vec::new();
    let mut heaps = Vec::new();
    for &(old, spc) in indexes {
        let cur = snap.as_ref().unwrap_or(cat);
        let heap = cur.index(old).unwrap().indrelid;
        // (the table first, as ReindexIndex's / ReindexTable's lookups lock it)
        crate::lockcmds::lock_rel(ctx, heap, sue)?;
        crate::lockcmds::lock_rel(ctx, old, sue)?;
        // idx->safe (set_indexsafe_procflags)
        let ind = cur.index(old).unwrap();
        storage::injection_point!(
            x,
            match ind.indexprs.is_none() && ind.indpred.is_none() {
                true => "reindex-conc-index-safe",
                false => "reindex-conc-index-not-safe",
            }
        )?;
        let oc = cur.rel(old).unwrap();
        let nsp = cur.rel(heap).unwrap().relnamespace;
        let name = choose_relation_name(cur, &oc.relname, "", "ccnew", nsp, false);
        let def = index_copy_def(cur, old, name, spc.unwrap_or(oc.reltablespace))?;
        let (new, mut next) = cur.create_index(x, &def)?;
        x.command_counter_increment()?;
        if !cur.index(old).unwrap().indimmediate {
            // INDEX_CREATE_DEFERRABLE
            next = next.set_index_flags(x, new, &[("indimmediate", false)])?;
            x.command_counter_increment()?;
        }
        snap = Some(next);
        lock_session(heap)?;
        lock_session(old)?;
        lock_session(new)?;
        if !heaps.contains(&heap) {
            heaps.push(heap);
        }
        pairs.push((old, new));
    }
    // heapRelationIds: the REINDEXed tables themselves too (a table with no
    // index of its own is still waited for, ReindexRelationConcurrently)
    for &t in tables {
        if !heaps.contains(&t) {
            crate::lockcmds::lock_rel(ctx, t, sue)?;
            lock_session(t)?;
            heaps.push(t);
        }
    }
    let peer = session.owner();
    // WaitForLockersMultiple: the holders on all the tables at once
    let heap_tags: Vec<(Oid, Oid)> = (heaps.iter())
        .map(|&h| (crate::lockcmds::lock_db(ctx, h), h))
        .collect();
    let wait_all = |mode: i32| x.wait_for_lockers_multiple(&heap_tags, mode, peer);
    let (olds, news): (Vec<Oid>, Vec<Oid>) = pairs.iter().copied().unzip();
    let mut cat = commit_and_restart(ctx, snap)?;
    // Phase 2: wait out the writers that may not know the copies, then
    // build each from what a new snapshot sees; writers insert from now on
    wait_all(storage::lmgr::SHARE)?;
    // ReindexPinRelations: index expressions and predicates run below, so
    // the session-locked relations stay open (CheckTableNotInUse sees
    // them; session locks don't conflict with their own holder)
    let pinned: Vec<Oid> = heaps.iter().chain(&olds).chain(&news).copied().collect();
    for &new in &news {
        let held = ctx.session.hold_rels(pinned.clone());
        let built = build_index(ctx, &cat, new, false, true)?;
        drop(held);
        let ready = built.set_index_ready(x, new)?;
        cat = commit_and_restart(ctx, Some(ready))?;
    }
    storage::injection_point!(x, "reindex-conc-index-built")?;
    // Phase 3: wait out the writers that may not know they're ready, then
    // add what a reference snapshot sees and each lacks
    wait_all(storage::lmgr::SHARE)?;
    for &new in &news {
        let held = ctx.session.hold_rels(pinned.clone());
        let limit = validate_index(ctx, &cat, new)?;
        drop(held);
        cat = commit_and_restart(ctx, None)?;
        x.wait_for_older_snapshots(limit)?;
    }
    // Phase 4: each copy takes its old index's place (the session holds
    // the ShareUpdateExclusiveLock index_concurrently_swap takes on both)
    storage::injection_point!(x, "reindex-relation-concurrently-before-swap")?;
    let swapped = each_index(ctx, &cat, &olds, |snap, old| {
        let new = pairs.iter().find(|p| p.0 == old).unwrap().1;
        let heap = snap.index(old).unwrap().indrelid;
        let nsp = snap.rel(heap).unwrap().relnamespace;
        let oname = &snap.rel(old).unwrap().relname;
        let ccold = choose_relation_name(snap, oname, "", "ccold", nsp, false);
        snap.index_concurrently_swap(x, new, old, &ccold)
    })?;
    let cat = commit_and_restart(ctx, swapped)?;
    let stats_db = ctx.session.stats.borrow().db;
    if let Some(h) = &ctx.session.stats_hub {
        for &(old, new) in &pairs {
            h.copy_tab(stats_db, old, new);
        }
    }
    // Phase 5: the queries that may use the old indexes end; then they die
    wait_all(storage::lmgr::ACCESS_EXCLUSIVE)?;
    let dead = each_index(ctx, &cat, &olds, |snap, old| snap.index_set_dead(x, old))?;
    let cat = commit_and_restart(ctx, dead)?;
    // Phase 6: the writers that may insert into them end; they go
    storage::injection_point!(x, "reindex-relation-concurrently-before-drop")?;
    wait_all(storage::lmgr::ACCESS_EXCLUSIVE)?;
    let dropped = drop_dead(ctx, &session, &cat, &olds)?;
    commit_and_restart(ctx, dropped)?;
    if let Some(h) = &ctx.session.stats_hub {
        h.drop_rels(stats_db, &olds);
        ctx.session.stats.borrow_mut().forget_tabs(&olds);
    }
    Ok(news)
}

/// `index_create_copy`'s definition: index `old` again, named `name`, in
/// tablespace `spc`, without its constraint, to be built concurrently.
// matches src/backend/catalog/index.c index_create_copy
fn index_copy_def(cat: &CatalogSnapshot, old: Oid, name: String, spc: Oid) -> Result<CreateIndex> {
    let ind = cat.index(old).unwrap();
    let natts = ind.indkey.iter().copied().max().unwrap_or(0).max(0);
    let map: Vec<i16> = (1..=natts).collect();
    let mut def = clone_index(cat, old, ind.indrelid, &map)?;
    def.name = name;
    def.tablespace = spc;
    def.constraint = None;
    def.parent = None;
    def.concurrent = true;
    Ok(def)
}
