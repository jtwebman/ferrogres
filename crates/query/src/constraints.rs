//! CHECK, PRIMARY KEY and UNIQUE constraints in CREATE TABLE and ALTER TABLE
//! (heap.c `AddRelationNewConstraints`, `cookConstraint`,
//! `MergeWithExistingConstraint`; parse_utilcmd.c `transformConstraintAttrs`,
//! `transformIndexConstraint(s)`; tablecmds.c `ATAddCheckNNConstraint`,
//! `ATExecAddIndexConstraint`, `ATExecDropConstraint`,
//! `ATExecValidateConstraint`). The rows are written by `catalog`'s
//! constraint module and the indexes by [`crate::indexcmds`].
//!
//! FOREIGN KEYs are [`crate::fkeys`]. Not here: NOT ENFORCED CHECKs' effects beyond
//! the catalog flag. DEFERRABLE UNIQUE/PRIMARY KEY/EXCLUDE are checked by
//! their `unique_key_recheck` triggers ([`crate::indexcmds::unique_recheck`]).

use crate::QueryCtx;
use crate::analyze::collate::try_assign_expr_collations;
use crate::analyze::{Cx, ExprKind, ParseState, not_supported};
use crate::nodes::out::node_to_string;
use crate::nodes::read::string_to_node;
use crate::nodes::{Expr, Plan};
use catalog::{CatalogSnapshot, IndexConstraint, NewCheck};
use errors::{PgError, Result, error, report, sqlstate};
use parser::ast::{self, ConstrType};
use storage::Oid;

const PG_TYPE: Oid = 1247;
const BOOL: Oid = 16;
const SYSTEM_COLUMNS: [&str; 6] = ["ctid", "xmin", "cmin", "xmax", "cmax", "tableoid"];

/// `transformConstraintAttrs`: the DEFERRABLE, INITIALLY and ENFORCED
/// clauses folded into the constraints they follow.
pub(crate) fn constraint_attrs(cx: &Cx, list: &[ast::Constraint]) -> Result<Vec<ast::Constraint>> {
    let mut out: Vec<ast::Constraint> = Vec::new();
    let mut last: Option<usize> = None;
    let (mut saw_def, mut saw_init, mut saw_enf) = (false, false, false);
    let syntax = |m: &'static str, c: &ast::Constraint| {
        cx.pos(
            PgError::new(
                errors::Severity::Error,
                sqlstate::SYNTAX_ERROR,
                m,
                Vec::new(),
            ),
            c.location,
        )
    };
    let supports = |o: &[ast::Constraint], l: Option<usize>| {
        l.is_some_and(|i| {
            matches!(
                o[i].contype,
                ConstrType::Primary
                    | ConstrType::Unique
                    | ConstrType::Exclusion
                    | ConstrType::Foreign
            )
        })
    };
    let checkable = |o: &[ast::Constraint], l: Option<usize>| {
        l.is_some_and(|i| matches!(o[i].contype, ConstrType::Check | ConstrType::Foreign))
    };
    for con in list {
        match con.contype {
            ConstrType::AttrDeferrable | ConstrType::AttrNotDeferrable => {
                let yes = con.contype == ConstrType::AttrDeferrable;
                if !supports(&out, last) {
                    return Err(syntax(
                        if yes {
                            "misplaced DEFERRABLE clause"
                        } else {
                            "misplaced NOT DEFERRABLE clause"
                        },
                        con,
                    ));
                }
                if saw_def {
                    return Err(syntax(
                        "multiple DEFERRABLE/NOT DEFERRABLE clauses not allowed",
                        con,
                    ));
                }
                saw_def = true;
                let l = &mut out[last.unwrap()];
                l.deferrable = yes;
                if !yes && saw_init && l.initdeferred {
                    return Err(syntax(
                        "constraint declared INITIALLY DEFERRED must be DEFERRABLE",
                        con,
                    ));
                }
            }
            ConstrType::AttrDeferred | ConstrType::AttrImmediate => {
                let deferred = con.contype == ConstrType::AttrDeferred;
                if !supports(&out, last) {
                    return Err(syntax(
                        if deferred {
                            "misplaced INITIALLY DEFERRED clause"
                        } else {
                            "misplaced INITIALLY IMMEDIATE clause"
                        },
                        con,
                    ));
                }
                if saw_init {
                    return Err(syntax(
                        "multiple INITIALLY IMMEDIATE/DEFERRED clauses not allowed",
                        con,
                    ));
                }
                saw_init = true;
                let l = &mut out[last.unwrap()];
                l.initdeferred = deferred;
                if deferred {
                    if !saw_def {
                        l.deferrable = true;
                    } else if !l.deferrable {
                        return Err(syntax(
                            "constraint declared INITIALLY DEFERRED must be DEFERRABLE",
                            con,
                        ));
                    }
                }
            }
            ConstrType::AttrEnforced | ConstrType::AttrNotEnforced => {
                let yes = con.contype == ConstrType::AttrEnforced;
                if !checkable(&out, last) {
                    return Err(syntax(
                        if yes {
                            "misplaced ENFORCED clause"
                        } else {
                            "misplaced NOT ENFORCED clause"
                        },
                        con,
                    ));
                }
                if saw_enf {
                    return Err(syntax(
                        "multiple ENFORCED/NOT ENFORCED clauses not allowed",
                        con,
                    ));
                }
                saw_enf = true;
                let l = &mut out[last.unwrap()];
                l.is_enforced = yes;
                if !yes {
                    l.skip_validation = true;
                    l.initially_valid = false;
                }
            }
            _ => {
                out.push(con.clone());
                last = Some(out.len() - 1);
                (saw_def, saw_init, saw_enf) = (false, false, false);
            }
        }
    }
    Ok(out)
}

/// The range variable naming table `relid` exactly.
pub(crate) fn rangevar_of(cat: &CatalogSnapshot, relid: Oid) -> ast::RangeVar {
    let rel = cat.rel(relid).unwrap();
    ast::RangeVar {
        catalogname: None,
        schemaname: cat.namespace(rel.relnamespace).map(|n| n.nspname.clone()),
        relname: rel.relname.clone(),
        inh: false,
        relpersistence: rel.relpersistence,
        alias: None,
        location: -1,
    }
}

/// A CHECK expression, cooked.
pub(crate) struct Cooked {
    pub expr: Expr,
    pub conbin: String,
    pub conkey: Vec<i16>,
    pub deps: Vec<(Oid, Oid, i32)>,
}

/// What `StoreRelCheck` works out of a cooked expression.
pub(crate) fn describe(cat: &CatalogSnapshot, relid: Oid, expr: Expr) -> Result<Cooked> {
    let mut conkey: Vec<i16> = Vec::new();
    for v in expr.vars() {
        if !conkey.contains(&v.varattno) {
            conkey.push(v.varattno);
        }
    }
    let mut deps = crate::indexcmds::deps_of(cat, relid, &expr)?;
    deps.push((PG_TYPE, BOOL, 0));
    Ok(Cooked {
        conbin: node_to_string(&expr),
        expr,
        conkey,
        deps,
    })
}

/// `cookConstraint`: `raw` over table `relid` (which `cx.cat` has), as a
/// boolean expression.
pub(crate) fn cook_check(cx: &Cx, relid: Oid, raw: &ast::Node) -> Result<Cooked> {
    let cat = cx.cat;
    let mut ps = ParseState::new(cx);
    let ns = ps.add_relation(&rangevar_of(cat, relid))?;
    ps.namespace.push(ns);
    let e = ps.with_kind(ExprKind::CheckConstraint, |ps| ps.transform_expr(raw))?;
    let mut e = cx.coerce_to_boolean(e, "CHECK")?;
    try_assign_expr_collations(cx, &mut e)?;
    for v in e.vars() {
        if v.varattno < 0 && v.varattno != -6 {
            let name = cat
                .attribute(relid, v.varattno)
                .map_or("", |a| a.attname.as_str());
            return Err(ps.pos(
                error!(
                    sqlstate::INVALID_COLUMN_REFERENCE,
                    "system column \"%s\" reference in check constraint is invalid", name
                ),
                v.location.0,
            ));
        }
    }
    describe(cat, relid, e)
}

/// `equal()` of two stored or cooked expressions.
fn same_expr(a: &str, b: &Expr) -> Result<bool> {
    Ok(a == node_to_string(b) || string_to_node(a)? == *b)
}

/// `MergeWithExistingConstraint`: `Some(snapshot)` if `name` is taken on
/// the table and the new definition merged into it, `None` if the name is
/// free.
#[allow(clippy::too_many_arguments)]
pub(crate) fn merge_existing(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    name: &str,
    cooked: &Cooked,
    (allow_merge, is_local): (bool, bool),
    c: &ast::Constraint,
) -> Result<Option<CatalogSnapshot>> {
    let Some(con) = cat
        .constraints_of(relid)
        .find(|k| k.conname == name && k.contypid == 0)
    else {
        return Ok(None);
    };
    let relname = cat.rel(relid).map_or("", |r| r.relname.as_str());
    let found =
        con.contype == b'c' && same_expr(con.conbin.as_deref().unwrap_or_default(), &cooked.expr)?;
    let allow_merge = allow_merge || (is_local && !con.conislocal);
    if !found || !allow_merge {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "constraint \"%s\" for relation \"%s\" already exists", name, relname
        ));
    }
    if con.connoinherit {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "constraint \"%s\" conflicts with non-inherited constraint on relation \"%s\"",
            name,
            relname
        ));
    }
    if con.coninhcount > 0 && c.is_no_inherit {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "constraint \"%s\" conflicts with inherited constraint on relation \"%s\"",
            name,
            relname
        ));
    }
    if c.initially_valid && con.conenforced && !con.convalidated {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "constraint \"%s\" conflicts with NOT VALID constraint on relation \"%s\"",
            name,
            relname
        ));
    }
    if (!is_local && c.is_enforced && !con.conenforced)
        || (is_local && !c.is_enforced && con.conenforced)
    {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "constraint \"%s\" conflicts with NOT ENFORCED constraint on relation \"%s\"",
            name,
            relname
        ));
    }
    // Sent also if the statement fails later.
    ctx.session.notices.borrow_mut().push(report!(
        Notice,
        sqlstate::SUCCESSFUL_COMPLETION,
        "merging constraint \"%s\" with inherited definition",
        name
    ));
    let (mut local, mut inh) = (con.conislocal, con.coninhcount);
    if is_local {
        local = true;
    } else {
        inh += 1;
    }
    let mut noinherit = con.connoinherit;
    if c.is_no_inherit {
        noinherit = true;
    }
    // A partition's inherited constraint has one parent and is never local.
    if cat.rel(relid).is_some_and(|r| r.relispartition) {
        (local, inh) = (false, 1);
    }
    let enforce = c.is_enforced && !con.conenforced;
    let next = cat.set_constraint_state(ctx.xact, con.oid, (local, inh, noinherit), enforce)?;
    ctx.xact.command_counter_increment()?;
    Ok(Some(next))
}

/// `AddRelationNewConstraints` for CHECK constraints on `relid` (which
/// `cat` has): the catalogs after them, and the new constraints a scan of
/// the table must verify (`(name, expression)`; merged and NOT VALID ones
/// aren't).
pub(crate) fn add_new_checks(
    cx: &Cx,
    ctx: &QueryCtx,
    relid: Oid,
    cons: &[&ast::Constraint],
    (allow_merge, is_local): (bool, bool),
    // a constraint re-added by ALTER COLUMN TYPE: no USAGE checks
    internal: bool,
) -> Result<(CatalogSnapshot, Vec<(String, Expr)>)> {
    let mut cat = CatalogSnapshot::new(cx.cat.db, cx.cat.rows.clone());
    let rel = cat.rel(relid).unwrap().clone();
    let mut names: Vec<String> = Vec::new();
    let mut verify = Vec::new();
    for c in cons {
        let Some(raw) = &c.raw_expr else { continue };
        let inner = Cx {
            cat: &cat,
            sp: cx.sp,
            sql: cx.sql,
            params: None,
            warnings: Default::default(),
            opened: Default::default(),
            dt: cx.dt,
        };
        let cooked = cook_check(&inner, relid, raw)?;
        // matches src/backend/catalog/heap.c AddRelationNewConstraints
        if !internal {
            crate::aclchk::check_usage_on_types(ctx, &cat, &cooked.deps)?;
        }
        let name = match &c.conname {
            Some(n) => {
                if names.contains(n) {
                    return Err(error!(
                        sqlstate::DUPLICATE_OBJECT,
                        "check constraint \"%s\" already exists", n
                    ));
                }
                names.push(n.clone());
                if let Some(next) =
                    merge_existing(ctx, &cat, relid, n, &cooked, (allow_merge, is_local), c)?
                {
                    cat = next;
                    continue;
                }
                n.clone()
            }
            None => {
                let mut vars: Vec<i16> = Vec::new();
                // a whole-row reference (stock: Var 0) is a RowExpr here and
                // contributes no column name
                let reltype = rel.reltype;
                crate::nodes::walk_expr(&cooked.expr, 0, &mut |e, d| {
                    let a = match e {
                        Expr::Var(v) if d == 0 => v.varattno,
                        Expr::Row(r)
                            if r.row_typeid == reltype
                                && r.row_format == ast::CoercionForm::ImplicitCast =>
                        {
                            0
                        }
                        _ => return true,
                    };
                    if !vars.contains(&a) {
                        vars.push(a);
                    }
                    false
                });
                let col = match vars[..] {
                    [a] => cat.attribute(relid, a).map_or("", |a| a.attname.as_str()),
                    _ => "",
                };
                let n = cat.choose_constraint_name(
                    &rel.relname,
                    col,
                    "check",
                    rel.relnamespace,
                    &names,
                );
                names.push(n.clone());
                n
            }
        };
        if cat.rel(relid).is_some_and(|r| r.relchecks == i16::MAX) {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "too many check constraints on relation \"%s\"", &rel.relname
            ));
        }
        let new = NewCheck {
            name: name.clone(),
            conbin: cooked.conbin.clone(),
            conkey: cooked.conkey.clone(),
            deps: cooked.deps.clone(),
            is_local,
            inhcount: i16::from(!is_local),
            no_inherit: c.is_no_inherit,
            enforced: c.is_enforced,
            validated: c.initially_valid,
        };
        if c.is_no_inherit && rel.relkind == b'p' {
            return Err(error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "cannot add NO INHERIT constraint to partitioned table \"%s\"", &rel.relname
            ));
        }
        cat = cat.add_check(ctx.xact, relid, &new)?;
        ctx.xact.command_counter_increment()?;
        if !c.skip_validation && c.is_enforced {
            // ATRewriteTable's ExecPrepareExpr checks EXECUTE even for an empty table
            crate::aclchk::check_expr_funcs(&cat, ctx.role, ctx.superuser, &cooked.expr)?;
            verify.push((name, cooked.expr));
        }
    }
    Ok((cat, verify))
}

/// The CHECK constraints a new table inherits, stored as it is made
/// (`StoreConstraints` of `heap_create_with_catalog`).
pub(crate) fn add_inherited_checks(
    ctx: &QueryCtx,
    mut cat: CatalogSnapshot,
    relid: Oid,
    checks: Vec<crate::inherit::InhCheck>,
) -> Result<CatalogSnapshot> {
    for k in checks {
        let c = describe(&cat, relid, k.expr)?;
        let new = NewCheck {
            name: k.name,
            conbin: c.conbin,
            conkey: c.conkey,
            deps: c.deps,
            is_local: false,
            inhcount: k.inhcount,
            no_inherit: false,
            enforced: k.enforced,
            validated: k.enforced,
        };
        cat = cat.add_check(ctx.xact, relid, &new)?;
        ctx.xact.command_counter_increment()?;
    }
    Ok(cat)
}

/// The phase 3 failure of a new CHECK constraint (`errtableconstraint`).
pub(crate) fn violated(cat: &CatalogSnapshot, relid: Oid, name: &str) -> PgError {
    let rel = cat.rel(relid);
    let relname = rel.map_or("", |r| r.relname.as_str());
    let mut e = error!(
        sqlstate::CHECK_VIOLATION,
        "check constraint \"%s\" of relation \"%s\" is violated by some row", name, relname
    );
    e.schema = rel
        .and_then(|r| cat.namespace(r.relnamespace))
        .map(|n| n.nspname.clone());
    e.table = Some(relname.to_string());
    e.constraint = Some(name.to_string());
    e
}

/// ATRewriteTable's check of `quals` over the rows of table `relid`.
pub(crate) fn verify_checks(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    relid: Oid,
    quals: &[(String, Expr)],
) -> Result<()> {
    // A partitioned table has no rows of its own.
    if quals.is_empty() || cat.rel(relid).is_some_and(|r| r.relkind == b'p') {
        return Ok(());
    }
    let cols = (cat.columns(relid).iter())
        .filter(|a| !a.attisdropped)
        .map(|a| a.attnum)
        .collect();
    let plan = Plan::Result {
        tlist: quals
            .iter()
            .map(|q| {
                let mut e = q.1.clone();
                crate::generated::expand_in_expr(cat, relid, &mut e);
                e
            })
            .collect(),
        qual: Vec::new(),
        child: Some(Box::new(Plan::SeqScan {
            parallel: 0,
            scanrelid: 1,
            relid,
            cols,
            qual_only: 0,
            qual: Vec::new(),
            sample: None,
            fdw: None,
        })),
    };
    for row in crate::tablecmds::run_plan(cat, ctx, plan)? {
        for (v, (name, _)) in row.iter().zip(quals) {
            if v.as_ref().is_some_and(|d| !d.as_bool()) {
                return Err(violated(cat, relid, name));
            }
        }
    }
    Ok(())
}

/// `transformIndexConstraint` for a PRIMARY KEY or UNIQUE constraint with
/// a column list: the CREATE INDEX that makes it. `known`: the columns
/// the table has or will have (`None` for ALTER TABLE, where DefineIndex
/// complains about unknown ones).
pub(crate) fn index_stmt(
    cx: &Cx,
    c: &ast::Constraint,
    rv: &ast::RangeVar,
    known: Option<&[String]>,
) -> Result<ast::IndexStmt> {
    if c.contype == ConstrType::Exclusion {
        return Ok(ast::IndexStmt {
            idxname: c.conname.clone(),
            relation: Some(rv.clone()),
            access_method: Some(c.access_method.clone().unwrap_or_else(|| "btree".into())),
            table_space: c.indexspace.clone(),
            index_params: c.exclusions.iter().map(|(e, _)| e.clone()).collect(),
            index_including_params: c
                .including
                .iter()
                .map(|n| ast::IndexElem {
                    name: Some(n.clone()),
                    location: -1,
                    ..Default::default()
                })
                .collect(),
            exclude_op_names: c.exclusions.iter().map(|(_, o)| o.clone()).collect(),
            options: c.options.clone(),
            where_clause: c.where_clause.clone(),
            isconstraint: true,
            deferrable: c.deferrable,
            initdeferred: c.initdeferred,
            ..Default::default()
        });
    }
    let primary = c.contype == ConstrType::Primary;
    let elem = |n: &str| ast::IndexElem {
        name: Some(n.to_string()),
        location: -1,
        ..Default::default()
    };
    let mut params: Vec<ast::IndexElem> = Vec::new();
    for key in &c.keys {
        let exists = known.is_none_or(|k| k.contains(key));
        if !exists && !SYSTEM_COLUMNS.contains(&key.as_str()) {
            return Err(cx.pos(
                error!(
                    sqlstate::UNDEFINED_COLUMN,
                    "column \"%s\" named in key does not exist", key
                ),
                c.location,
            ));
        }
        if params.iter().any(|p| p.name.as_deref() == Some(key)) {
            let m = if primary {
                error!(
                    sqlstate::DUPLICATE_COLUMN,
                    "column \"%s\" appears twice in primary key constraint", key
                )
            } else {
                error!(
                    sqlstate::DUPLICATE_COLUMN,
                    "column \"%s\" appears twice in unique constraint", key
                )
            };
            return Err(cx.pos(m, c.location));
        }
        params.push(elem(key));
    }
    if c.without_overlaps {
        if c.keys.len() < 2 {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "constraint using WITHOUT OVERLAPS needs at least two columns"
            ));
        }
        // DefineIndex checks the type, at the constraint
        if let Some(p) = params.last_mut() {
            p.location = c.location;
        }
    }
    let mut including = Vec::new();
    for key in &c.including {
        let exists = known.is_none_or(|k| k.contains(key));
        if !exists && !SYSTEM_COLUMNS.contains(&key.as_str()) {
            return Err(cx.pos(
                error!(
                    sqlstate::UNDEFINED_COLUMN,
                    "column \"%s\" named in key does not exist", key
                ),
                c.location,
            ));
        }
        including.push(elem(key));
    }
    Ok(ast::IndexStmt {
        idxname: c.conname.clone(),
        relation: Some(rv.clone()),
        table_space: c.indexspace.clone(),
        index_params: params,
        index_including_params: including,
        options: c.options.clone(),
        access_method: if c.without_overlaps {
            Some("gist".into())
        } else {
            c.access_method.clone()
        },
        iswithoutoverlaps: c.without_overlaps,
        unique: true,
        nulls_not_distinct: c.nulls_not_distinct,
        primary,
        isconstraint: true,
        deferrable: c.deferrable,
        initdeferred: c.initdeferred,
        ..Default::default()
    })
}

/// `transformIndexConstraints`' tail: the PRIMARY KEY first, redundant
/// definitions dropped (a name moves to the one kept).
pub(crate) fn dedup_index_stmts(stmts: Vec<ast::IndexStmt>) -> Vec<ast::IndexStmt> {
    let names = |s: &ast::IndexStmt| -> Vec<Option<String>> {
        s.index_params.iter().map(|p| p.name.clone()).collect()
    };
    let incl = |s: &ast::IndexStmt| -> Vec<Option<String>> {
        s.index_including_params
            .iter()
            .map(|p| p.name.clone())
            .collect()
    };
    let mut out: Vec<ast::IndexStmt> = Vec::new();
    let (pk, rest): (Vec<_>, Vec<_>) = stmts.into_iter().partition(|s| s.primary);
    out.extend(pk);
    for s in rest {
        match out.iter_mut().find(|p| {
            names(p) == names(&s)
                && incl(p) == incl(&s)
                && p.access_method == s.access_method
                && p.nulls_not_distinct == s.nulls_not_distinct
                && p.exclude_op_names.is_empty()
                && s.exclude_op_names.is_empty()
                && p.iswithoutoverlaps == s.iswithoutoverlaps
                && p.deferrable == s.deferrable
                && p.initdeferred == s.initdeferred
        }) {
            Some(p) => {
                if p.idxname.is_none() {
                    p.idxname = s.idxname;
                }
            }
            None => out.push(s),
        }
    }
    out
}

/// A table's CREATE TABLE constraints, sorted out.
/// Add a table-level constraint to `out`.
pub(crate) fn collect_table(
    cx: &Cx,
    c: &ast::Constraint,
    out: &mut TableConstraints,
) -> Result<()> {
    match c.contype {
        ConstrType::Check => out.checks.push(c.clone()),
        ConstrType::Primary | ConstrType::Unique | ConstrType::Exclusion => {
            out.index_cons.push(c.clone())
        }
        ConstrType::Foreign => out.fkeys.push(c.clone()),
        ConstrType::NotNull => out.not_nulls.push(c.clone()),
        _ => return Err(cx.pos(not_supported("table constraints"), c.location)),
    }
    Ok(())
}

/// A table's CREATE TABLE constraints, sorted out.
#[derive(Default)]
pub(crate) struct TableConstraints {
    pub checks: Vec<ast::Constraint>,
    pub index_cons: Vec<ast::Constraint>,
    pub fkeys: Vec<ast::Constraint>,
    /// Table-level `NOT NULL col`.
    pub not_nulls: Vec<ast::Constraint>,
}

/// Sort a column's (attribute-folded) constraints into `out`.
pub(crate) fn collect_column(
    _cx: &Cx,
    col: &str,
    cons: &[ast::Constraint],
    out: &mut TableConstraints,
) -> Result<()> {
    for c in cons {
        match c.contype {
            ConstrType::Check => out.checks.push(c.clone()),
            ConstrType::Primary | ConstrType::Unique => {
                let mut c = c.clone();
                c.keys = vec![col.to_string()];
                out.index_cons.push(c);
            }
            ConstrType::Foreign => out.fkeys.push(crate::fkeys::column_fk(col, c)),
            _ => {}
        }
    }
    Ok(())
}

/// `transformIndexConstraints` for CREATE TABLE: the index statements, and
/// the columns of a PRIMARY KEY (which become NOT NULL).
pub(crate) fn create_index_stmts(
    cx: &Cx,
    cons: &[ast::Constraint],
    rv: &ast::RangeVar,
    columns: &[String],
) -> Result<(Vec<ast::IndexStmt>, Vec<String>)> {
    let mut stmts = Vec::new();
    let mut pk_cols = Vec::new();
    let mut have_pk = false;
    for c in cons {
        if c.contype == ConstrType::Primary {
            if have_pk {
                return Err(cx.pos(
                    error!(
                        sqlstate::INVALID_TABLE_DEFINITION,
                        "multiple primary keys for table \"%s\" are not allowed", &rv.relname
                    ),
                    c.location,
                ));
            }
            have_pk = true;
        }
        let s = index_stmt(cx, c, rv, Some(columns))?;
        if c.contype == ConstrType::Primary {
            pk_cols = c.keys.clone();
        }
        stmts.push(s);
    }
    Ok((dedup_index_stmts(stmts), pk_cols))
}

/// What `ADD CONSTRAINT ... USING INDEX` needs from the index
/// (`transformIndexConstraint`'s checks).
pub(crate) fn check_using_index(
    cx: &Cx,
    c: &ast::Constraint,
    relid: Oid,
    index_name: &str,
) -> Result<Oid> {
    let cat = cx.cat;
    let rel = cat.rel(relid).unwrap();
    let at = |e: PgError| cx.pos(e, c.location);
    let Some(ix) = cat.rel_by_name(index_name, rel.relnamespace) else {
        return Err(at(error!(
            sqlstate::UNDEFINED_OBJECT,
            "index \"%s\" does not exist", index_name
        )));
    };
    let ixoid = ix.oid;
    if !matches!(ix.relkind, b'i' | b'I') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not an index", index_name
        ));
    }
    let ind = cat.index(ixoid).unwrap();
    if cat
        .constraints_of(ind.indrelid)
        // (initdb's catalog constraints have no pg_depend row on their
        // index, so stock finds none: they have bootstrap-range OIDs)
        .any(|k| {
            k.conindid == ixoid
                && matches!(k.contype, b'p' | b'u' | b'x')
                && k.oid >= storage::xact::FIRST_NORMAL_OBJECT_ID
        })
    {
        return Err(at(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "index \"%s\" is already associated with a constraint", index_name
        )));
    }
    if ind.indrelid != relid {
        return Err(at(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "index \"%s\" does not belong to table \"%s\"", index_name, &rel.relname
        )));
    }
    if !ind.indisvalid {
        return Err(at(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "index \"%s\" is not valid", index_name
        )));
    }
    let detail = "Cannot create a primary key or unique constraint using such an index.";
    if !ind.indisunique {
        return Err(at(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not a unique index", index_name
        )
        .detail(detail, vec![])));
    }
    if ind.indexprs.is_some() {
        return Err(at(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "index \"%s\" contains expressions", index_name
        )
        .detail(detail, vec![])));
    }
    if ind.indpred.is_some() {
        return Err(at(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is a partial index", index_name
        )
        .detail(detail, vec![])));
    }
    if !ind.indimmediate && !c.deferrable {
        return Err(at(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is a deferrable index", index_name
        )
        .detail(
            "Cannot create a non-deferrable constraint using a deferrable index.",
            vec![],
        )));
    }
    if cat.am_kind(ix.relam) != 403 {
        return Err(at(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "index \"%s\" is not a btree", index_name
        )));
    }
    for i in 0..ind.indnkeyatts as usize {
        let att = cat.attribute(relid, ind.indkey[i]).unwrap();
        let defopc = cat.default_opclass(att.atttypid, 403)?.unwrap_or(0);
        if ind.indclass[i] != defopc
            || att.attcollation != ind.indcollation[i]
            || ind.indoption[i] != 0
        {
            return Err(at(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "index \"%s\" column number %d does not have default sorting behavior",
                index_name,
                i as i32 + 1
            )
            .detail(detail, vec![])));
        }
    }
    Ok(ixoid)
}

/// ADD CONSTRAINT ... USING INDEX: the constraint on index `ixoid`.
pub(crate) fn constraint_using_index(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    ixoid: Oid,
    c: &ast::Constraint,
) -> Result<CatalogSnapshot> {
    let primary = c.contype == ConstrType::Primary;
    let ixname = cat
        .rel(ixoid)
        .map_or("", |r| r.relname.as_str())
        .to_string();
    let name = match &c.conname {
        Some(n) => n.clone(),
        None => ixname.clone(),
    };
    let ind = cat.index(ixoid).unwrap().clone();
    let mut cur = CatalogSnapshot::new(cat.db, cat.rows.clone());
    if name != ixname {
        ctx.session.notices.borrow_mut().push(report!(
            Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            "ALTER TABLE / ADD CONSTRAINT USING INDEX will rename index \"%s\" to \"%s\"",
            &ixname,
            &name
        ));
        cur = cur.rename_relation(ctx.xact, ixoid, &name)?;
        ctx.xact.command_counter_increment()?;
    }
    if primary {
        if cat.indexes_of(relid).any(|i| i.indisprimary) {
            return Err(error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "multiple primary keys for table \"%s\" are not allowed",
                cat.rel(relid).map_or("", |r| r.relname.as_str())
            ));
        }
        if ind.indnullsnotdistinct {
            return Err(error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "primary keys cannot use NULLS NOT DISTINCT indexes"
            ));
        }
        for &k in &ind.indkey[..ind.indnkeyatts as usize] {
            let a = cat.attribute(relid, k).unwrap();
            if !a.attnotnull {
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "primary key column \"%s\" is not marked NOT NULL", &a.attname
                ));
            }
        }
    }
    let ic = IndexConstraint {
        name: name.clone(),
        primary,
        deferrable: c.deferrable,
        initdeferred: c.initdeferred,
        ..Default::default()
    };
    // The rename already happened; the constraint takes the new name.
    let snap = cur.constraint_using_index(ctx.xact, ixoid, &ic)?;
    ctx.xact.command_counter_increment()?;
    Ok(snap)
}

/// ADD CONSTRAINT CHECK on `relid` and, one level at a time, its children
/// (`ATAddCheckNNConstraint`). `verify` collects `(table, name,
/// expression)` for the rows to be checked.
#[allow(clippy::too_many_arguments)]
pub(crate) fn add_check_rec(
    cx: &Cx,
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    c: &ast::Constraint,
    (recurse, recursing): (bool, bool),
    internal: bool,
    verify: &mut Vec<(Oid, String, Expr)>,
) -> Result<CatalogSnapshot> {
    let inner = Cx {
        cat,
        sp: cx.sp,
        // ALTER TABLE ADD CONSTRAINT: AddRelationNewConstraints gets no query string
        sql: "",
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
        dt: cx.dt,
    };
    let rows_before = cat.constraints_of(relid).count();
    let (mut cat, v) = add_new_checks(&inner, ctx, relid, &[c], (recursing, !recursing), internal)
        .map_err(|mut e| {
            if recursing {
                e.position = None;
            }
            e
        })?;
    for (n, e) in v {
        verify.push((relid, n, e));
    }
    // Merged into an existing constraint: nothing to propagate.
    if cat.constraints_of(relid).count() == rows_before || c.is_no_inherit {
        return Ok(cat);
    }
    let children = cat.inheritance_children(relid);
    if !recurse && !children.is_empty() {
        return Err(error!(
            sqlstate::INVALID_TABLE_DEFINITION,
            "constraint must be added to child tables too"
        ));
    }
    // The name chosen here is the children's too.
    let mut named = c.clone();
    if named.conname.is_none() {
        named.conname = cat
            .constraints_of(relid)
            .filter(|k| k.contype == b'c')
            .max_by_key(|k| k.oid)
            .map(|k| k.conname.clone());
    }
    for child in children {
        cat = add_check_rec(
            cx,
            ctx,
            &cat,
            child,
            &named,
            (recurse, true),
            internal,
            verify,
        )?;
    }
    Ok(cat)
}

/// ALTER TABLE DROP CONSTRAINT (`ATExecDropConstraint`): the constraint
/// on `relid` and, with `recurse`, the children's copies. `Ok(None)`:
/// not there and `missing_ok` (the caller reports).
pub(crate) fn drop_constraint_rec(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    name: &str,
    (recurse, recursing): (bool, bool),
    missing_ok: bool,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let mut cat = CatalogSnapshot::new(cat.db, cat.rows.clone());
    let relname = cat
        .rel(relid)
        .map_or("", |r| r.relname.as_str())
        .to_string();
    let Some(con) = cat
        .constraints_of(relid)
        .find(|k| k.conname == name && k.contypid == 0)
        .cloned()
    else {
        if missing_ok {
            notices.push(report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "constraint \"%s\" of relation \"%s\" does not exist, skipping",
                name,
                &relname
            ));
            return Ok(cat);
        }
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "constraint \"%s\" of relation \"%s\" does not exist", name, &relname
        ));
    };
    // dropconstraint_internal: when recursing, ATSimplePermissions
    if recursing
        && let Some(r) = cat.rel(relid)
        && !crate::aclchk::owns(ctx, r.relowner)
    {
        return Err(crate::tablecmds::not_owner(r.relkind, &relname));
    }
    if con.coninhcount > 0 && !recursing {
        return Err(error!(
            sqlstate::INVALID_TABLE_DEFINITION,
            "cannot drop inherited constraint \"%s\" of relation \"%s\"", name, &relname
        ));
    }
    // dropconstraint_internal: a not-null constraint a primary key or the
    // replica identity index needs stays
    if con.contype == b'n'
        && let Some(&attnum) = con.conkey.as_ref().and_then(|k| k.first())
    {
        let col = cat
            .attribute(relid, attnum)
            .map_or(String::new(), |a| a.attname.clone());
        let in_index = |f: fn(&catalog::PgIndex) -> bool| {
            cat.indexes_of(relid)
                .any(|i| f(i) && i.indkey[..i.indnkeyatts as usize].contains(&attnum))
        };
        if in_index(|i| i.indisprimary) {
            return Err(error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "column \"%s\" is in a primary key", &col
            ));
        }
        if in_index(|i| i.indisreplident) {
            return Err(error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "column \"%s\" is in index used as replica identity", &col
            ));
        }
    }
    // Children first: their copies lose a parent or go.
    let children = if matches!(con.contype, b'c' | b'n') && !con.connoinherit {
        cat.inheritance_children(relid)
    } else {
        Vec::new()
    };
    // a not-null constraint is the child's own, found by column
    let nn_col = (con.contype == b'n')
        .then(|| con.conkey.as_ref().and_then(|k| k.first()).copied())
        .flatten()
        .and_then(|a| cat.attribute(relid, a).map(|a| a.attname.clone()));
    for child in children {
        let found = match &nn_col {
            Some(col) => cat
                .attribute_by_name(child, col)
                .and_then(|a| cat.not_null_constraint(child, a.attnum))
                .cloned(),
            None => cat
                .constraints_of(child)
                .find(|k| k.conname == name && k.contypid == 0)
                .cloned(),
        };
        let Some(cc) = found else {
            continue;
        };
        if cc.coninhcount <= 0 {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "relation %u has non-inherited constraint \"%s\"", child, name
            ));
        }
        if recurse {
            if cc.coninhcount == 1 && !cc.conislocal {
                cat = drop_constraint_rec(
                    ctx,
                    &cat,
                    child,
                    &cc.conname,
                    (true, true),
                    false,
                    notices,
                )?;
            } else {
                cat = cat.set_constraint_state(
                    ctx.xact,
                    cc.oid,
                    (cc.conislocal, cc.coninhcount - 1, cc.connoinherit),
                    false,
                )?;
                ctx.xact.command_counter_increment()?;
            }
        } else {
            cat = cat.set_constraint_state(
                ctx.xact,
                cc.oid,
                (true, cc.coninhcount - 1, cc.connoinherit),
                false,
            )?;
            ctx.xact.command_counter_increment()?;
        }
    }
    cat = match con.contype {
        b'n' => {
            let attnum = con
                .conkey
                .as_ref()
                .and_then(|k| k.first())
                .copied()
                .unwrap_or(0);
            cat.drop_not_null(ctx.xact, relid, attnum, false)?
        }
        _ => cat.drop_constraint(ctx.xact, con.oid)?,
    };
    ctx.xact.command_counter_increment()?;
    Ok(cat)
}

/// ALTER TABLE VALIDATE CONSTRAINT (`ATExecValidateConstraint`).
pub(crate) fn validate_constraint(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    name: &str,
    (recurse, recursing): (bool, bool),
    (verify, verify_fks): (&mut Vec<(Oid, String, Expr)>, &mut Vec<Oid>),
) -> Result<CatalogSnapshot> {
    let mut cat = CatalogSnapshot::new(cat.db, cat.rows.clone());
    let relname = cat
        .rel(relid)
        .map_or("", |r| r.relname.as_str())
        .to_string();
    let Some(con) = cat
        .constraints_of(relid)
        .find(|k| k.conname == name && k.contypid == 0)
        .cloned()
    else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "constraint \"%s\" of relation \"%s\" does not exist", name, &relname
        ));
    };
    if !matches!(con.contype, b'c' | b'f' | b'n') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot validate constraint \"%s\" of relation \"%s\"", name, &relname
        )
        .detail(
            "This operation is not supported for this type of constraint.",
            vec![],
        ));
    }
    if !con.conenforced {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot validate NOT ENFORCED constraint"
        ));
    }
    if con.convalidated {
        return Ok(cat);
    }
    if con.contype == b'f' {
        let pk = con.confrelid;
        return crate::fkeys::validate_rec(ctx, cat, &con, pk, verify_fks);
    }
    if con.contype == b'n' {
        return validate_not_null(
            ctx,
            cat,
            relid,
            &con,
            (recurse, recursing),
            (verify, verify_fks),
        );
    }
    if con.contype != b'c' {
        return Err(not_supported(
            "VALIDATE CONSTRAINT of this type of constraint",
        ));
    }
    // The parent's rows are scanned first: ATController queued its work
    // entry before the children's (phase 3 follows the queue).
    let expr = string_to_node(con.conbin.as_deref().unwrap_or_default())?;
    // a foreign table has no rows to check
    if cat.rel(relid).is_some_and(|r| r.relkind != b'f') {
        // queued for phase 3: after any rewrite of the table
        verify.push((relid, name.to_string(), expr));
    }
    if !recursing && !con.connoinherit {
        for child in cat.find_all_inheritors(relid) {
            if child == relid {
                continue;
            }
            if !recurse {
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "constraint must be validated on child tables too"
                ));
            }
            // find_all_inheritors(..., lockmode)
            crate::lockcmds::lock_rel(ctx, child, storage::lmgr::SHARE_UPDATE_EXCLUSIVE)?;
            cat = validate_constraint(ctx, &cat, child, name, (false, true), (verify, verify_fks))?;
        }
    }
    let next = cat.validate_constraint(ctx.xact, con.oid)?;
    ctx.xact.command_counter_increment()?;
    Ok(next)
}

/// VALIDATE CONSTRAINT of a not-null constraint: the children's first
/// (found by column name), then a scan of this table's rows.
// matches commands/tablecmds.c QueueNNConstraintValidation
fn validate_not_null(
    ctx: &QueryCtx,
    mut cat: CatalogSnapshot,
    relid: Oid,
    con: &catalog::PgConstraint,
    (recurse, recursing): (bool, bool),
    (verify, verify_fks): (&mut Vec<(Oid, String, Expr)>, &mut Vec<Oid>),
) -> Result<CatalogSnapshot> {
    let attnum = (con.conkey.as_deref())
        .and_then(|k| k.first())
        .copied()
        .unwrap_or(0);
    let colname = (cat.attribute(relid, attnum))
        .map(|a| a.attname.clone())
        .unwrap_or_default();
    if !recursing && !con.connoinherit {
        for child in cat.find_all_inheritors(relid) {
            if child == relid {
                continue;
            }
            if !recurse {
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "constraint must be validated on child tables too"
                ));
            }
            crate::lockcmds::lock_rel(ctx, child, storage::lmgr::SHARE_UPDATE_EXCLUSIVE)?;
            let cc = (cat.attribute_by_name(child, &colname))
                .and_then(|a| cat.not_null_constraint(child, a.attnum))
                .filter(|c| !c.convalidated)
                .map(|c| c.conname.clone());
            if let Some(n) = cc {
                cat =
                    validate_constraint(ctx, &cat, child, &n, (false, true), (verify, verify_fks))?;
            }
        }
    }
    crate::tablecmds::verify_column_not_null(&cat, ctx, relid, attnum)?;
    let next = cat.validate_constraint(ctx.xact, con.oid)?;
    ctx.xact.command_counter_increment()?;
    Ok(next)
}
