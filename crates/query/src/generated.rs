//! Generated columns: cooking the generation expression (heap.c
//! `cookDefault` with `attgenerated`, `check_nested_generated`,
//! `check_virtual_generated_security`), CREATE TABLE's second step that
//! stores them once the table exists (`AddRelationNewConstraints`), and the
//! rewriter's expansion of VIRTUAL columns
//! (rewriteHandler.c `expand_generated_columns_in_query`).
//!
//! STORED columns are computed by the executor (exec/modify.rs,
//! `ExecComputeStoredGenerated`); VIRTUAL ones are NULL in the heap.

use crate::analyze::{Cx, ExprKind, ParseState};
use crate::constraints::rangevar_of;
use crate::nodes::out::node_to_string;
use crate::nodes::read::string_to_node;
use crate::nodes::*;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use parser::ast::{self, ConstrType};
use std::collections::BTreeSet;
use storage::Oid;

/// `FirstUnpinnedObjectId`.
const FIRST_UNPINNED: Oid = 12000;

/// The raw generation expression of a column definition, if it has one.
pub(crate) fn raw_expr(col: &ast::ColumnDef) -> Option<&ast::Node> {
    col.constraints
        .iter()
        .find(|c| c.contype == ConstrType::Generated)
        .and_then(|c| c.raw_expr.as_ref())
}

/// A cooked generation expression.
pub(crate) struct Cooked {
    pub adbin: String,
    pub deps: Vec<(Oid, Oid, i32)>,
    pub expr: Expr,
}

/// `cookDefault` for a generated column `colname` of table `relid` (which
/// `cx.cat` has).
pub(crate) fn cook(
    cx: &Cx,
    relid: Oid,
    colname: &str,
    typid: Oid,
    typmod: i32,
    kind: u8,
    raw: &ast::Node,
) -> Result<Cooked> {
    let cat = cx.cat;
    let mut ps = ParseState::new(cx);
    let ns = ps.add_relation(&rangevar_of(cat, relid))?;
    ps.namespace.push(ns);
    let e = ps.with_kind(ExprKind::GeneratedColumn, |ps| ps.transform_expr(raw))?;
    // check_nested_generated; a whole-row reference arrives as a ROW of
    // the columns
    let reltype = cat.rel(relid).map_or(0, |r| r.reltype);
    let mut whole = None;
    walk_expr(&e, 0, &mut |n, _| {
        if let Expr::Row(r) = n
            && whole.is_none()
            && r.row_typeid == reltype
            && r.args
                .iter()
                .all(|a| matches!(a, Expr::Var(_) | Expr::Const(_)))
        {
            whole = Some(r.location.0);
        }
        whole.is_none()
    });
    if let Some(loc) = whole {
        return Err(ps.pos(
            error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "cannot use whole-row variable in column generation expression"
            )
            .detail(
                "This would cause the generated column to depend on its own value.",
                vec![],
            ),
            loc,
        ));
    }
    for v in e.vars() {
        if v.varlevelsup == 0
            && v.varattno > 0
            && cat
                .attribute(relid, v.varattno)
                .is_some_and(|a| a.attgenerated != 0)
        {
            let name = cat
                .attribute(relid, v.varattno)
                .map_or("", |a| a.attname.as_str())
                .to_string();
            return Err(ps.pos(
                error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "cannot use generated column \"%s\" in column generation expression", name
                )
                .detail(
                    "A generated column cannot reference another generated column.",
                    vec![],
                ),
                v.location.0,
            ));
        }
        if v.varlevelsup == 0 && v.varattno == 0 {
            return Err(ps.pos(
                error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "cannot use whole-row variable in column generation expression"
                )
                .detail(
                    "This would cause the generated column to depend on its own value.",
                    vec![],
                ),
                v.location.0,
            ));
        }
    }
    // contain_mutable_functions_after_planning
    let mut planned = e.clone();
    crate::inline::inline_one(cat, cx.sp, cx.dt, &mut planned)?;
    if crate::indexcmds::is_mutable(cat, &planned) {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "generation expression is not immutable"
        ));
    }
    if kind == b'v' {
        virtual_security(&ps, &e)?;
    }
    let t = e.typ();
    let cooked = cx.coerce_to_target_type(
        e,
        t,
        typid,
        typmod,
        crate::analyze::CoercionContext::Assignment,
        ast::CoercionForm::ImplicitCast,
        -1,
    )?;
    let Some(mut expr) = cooked else {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "column \"%s\" is of type %s but default expression is of type %s",
            colname,
            cx.format_type(typid),
            cx.format_type(t)
        )
        .hint("You will need to rewrite or cast the expression.", vec![]));
    };
    crate::analyze::collate::assign_expr_collations(cat, &mut expr);
    let deps = crate::indexcmds::deps_of(cat, relid, &expr)?;
    Ok(Cooked {
        adbin: node_to_string(&expr),
        deps,
        expr,
    })
}

/// `check_virtual_generated_security`: built-in functions and types only.
fn virtual_security(ps: &ParseState, e: &Expr) -> Result<()> {
    let mut res: Result<()> = Ok(());
    walk_expr(e, 0, &mut |n, _| {
        if res.is_err() {
            return false;
        }
        let func = match n {
            Expr::Func(f) => f.funcid,
            Expr::Op(o) => o.opfuncid,
            Expr::ScalarArrayOp(o) => o.opfuncid,
            _ => 0,
        };
        if func >= FIRST_UNPINNED {
            res = Err(ps.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "generation expression uses user-defined function"
                )
                .detail(
                    "Virtual generated columns that make use of user-defined functions are not yet supported.",
                    vec![],
                ),
                n.location(),
            ));
        } else if n.typ() >= FIRST_UNPINNED {
            res = Err(ps.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "generation expression uses user-defined type"
                )
                .detail(
                    "Virtual generated columns that make use of user-defined types are not yet supported.",
                    vec![],
                ),
                n.location(),
            ));
        }
        true
    });
    res
}

/// `CheckAttributeType`'s extra rules for a VIRTUAL column's type.
pub(crate) fn check_virtual_type(cat: &CatalogSnapshot, name: &str, typid: Oid) -> Result<()> {
    // CheckAttributeType: domains, also inside arrays and ranges
    let mut t = typid;
    while t != 0 {
        if cat.typ(t).is_some_and(|x| x.typtype == b'd') {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "virtual generated column \"%s\" cannot have a domain type", name
            ));
        }
        t = match cat.element_type(t) {
            0 => cat.range(t).map_or(0, |r| r.rngsubtype),
            e => e,
        };
    }
    if typid >= FIRST_UNPINNED {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "virtual generated column \"%s\" cannot have a user-defined type", name
        )
        .detail(
            "Virtual generated columns that make use of user-defined types are not yet supported.",
            vec![],
        ));
    }
    Ok(())
}

/// Store the generation expressions of a freshly created table's columns:
/// `own` are the columns (name, raw expression) to cook, `copied` those
/// LIKE copies as `(name, source table, source's adbin)`.
pub(crate) fn store_new(
    cx: &Cx,
    ctx: &crate::QueryCtx,
    mut snap: CatalogSnapshot,
    relid: Oid,
    own: &[(String, &ast::Node)],
    copied: &[(String, Oid, String)],
    inherited: &[(String, String)],
) -> Result<CatalogSnapshot> {
    let copies = copied
        .iter()
        .map(|(n, src, a)| (n, Some(*src), a))
        .chain(inherited.iter().map(|(n, a)| (n, None, a)));
    for (name, src, adbin) in copies {
        let mut e = string_to_node(adbin)?;
        if let Some(src) = src {
            remap_by_name(cx.cat, src, &snap, relid, &mut e)?;
        }
        let deps = crate::indexcmds::deps_of(&snap, relid, &e)?;
        let a = snap.attribute_by_name(relid, name).unwrap().clone();
        snap = snap.set_default_gen(
            ctx.xact,
            relid,
            a.attnum,
            Some((&node_to_string(&e), &deps)),
            a.attgenerated,
        )?;
        ctx.xact.command_counter_increment()?;
    }
    for (name, raw) in own {
        let a = snap.attribute_by_name(relid, name).unwrap().clone();
        let pcx = Cx {
            cat: &snap,
            sp: cx.sp,
            sql: cx.sql,
            params: None,
            warnings: Default::default(),
            opened: Default::default(),
            dt: cx.dt,
        };
        let c = cook(
            &pcx,
            relid,
            name,
            a.atttypid,
            a.atttypmod,
            a.attgenerated,
            raw,
        )?;
        snap = snap.set_default_gen(
            ctx.xact,
            relid,
            a.attnum,
            Some((&c.adbin, &c.deps)),
            a.attgenerated,
        )?;
        ctx.xact.command_counter_increment()?;
    }
    Ok(snap)
}

/// Renumber the Vars of `e` (columns of `from`) to the same-named columns
/// of `to`.
fn remap_by_name(
    from_cat: &CatalogSnapshot,
    from: Oid,
    to_cat: &CatalogSnapshot,
    to: Oid,
    e: &mut Expr,
) -> Result<()> {
    if let Expr::Var(v) = e
        && v.varattno > 0
    {
        let name = from_cat
            .attribute(from, v.varattno)
            .map(|a| a.attname.clone())
            .unwrap_or_default();
        if let Some(a) = to_cat.attribute_by_name(to, &name) {
            v.varattno = a.attnum;
        }
    }
    for c in e.children_mut() {
        remap_by_name(from_cat, from, to_cat, to, c)?;
    }
    Ok(())
}

/// Per range table entry: the VIRTUAL columns' expressions.
type Virt = Vec<Option<Vec<(i16, Expr)>>>;

fn virt_of(cat: &CatalogSnapshot, q: &Query) -> Virt {
    q.rtable
        .iter()
        .map(|rte| match &rte.kind {
            RteKind::Relation { relid, .. } => virtual_columns(cat, *relid),
            _ => None,
        })
        .collect()
}

/// `get_generated_columns(rel, ..., false)`: attnum and expression.
pub(crate) fn virtual_columns(cat: &CatalogSnapshot, relid: Oid) -> Option<Vec<(i16, Expr)>> {
    let mut out = Vec::new();
    for a in cat.columns(relid) {
        if a.attgenerated == b'v'
            && !a.attisdropped
            && let Some(d) = cat.attrdef(relid, a.attnum)
            && let Ok(e) = string_to_node(&d.adbin)
        {
            out.push((a.attnum, with_collation(e, a.attcollation)));
        }
    }
    (!out.is_empty()).then_some(out)
}

/// `build_generation_expression`'s COLLATE wrapper.
pub(crate) fn with_collation(e: Expr, attcollation: Oid) -> Expr {
    if attcollation != 0 && attcollation != e.collation() {
        Expr::Collate(CollateExpr {
            arg: Box::new(e),
            coll_oid: attcollation,
            location: Loc(-1),
        })
    } else {
        e
    }
}

/// `expand_generated_columns_in_query` over the whole tree of `q`.
///
/// Stock expands in the planner (prepjointree.c
/// `expand_virtual_generated_columns`) and wraps an expansion read above
/// an outer join that nulls its table in a PlaceHolderVar evaluated at the
/// table's scan, unless NULL input makes it NULL anyway
/// (`pullup_replace_vars_callback`). Here such a reference stays a Var of
/// the VIRTUAL column and the planner computes that column at the scan
/// (`Planner::virtual_scan`), so the outer join's NULL row nulls it too.
pub(crate) fn expand_virtual(cat: &CatalogSnapshot, q: &mut Query) {
    if !cat.rows.attribute.iter().any(|a| a.attgenerated == b'v') {
        return;
    }
    expand_query(cat, q, &mut Vec::new());
}

/// One query level: its tables' VIRTUAL columns, and the range table
/// entries nulled by an outer join where the walk is.
struct Level {
    virt: Virt,
    nulled: BTreeSet<usize>,
    /// The query has grouping sets: every expansion is a PlaceHolderVar
    /// (`REPLACE_WRAP_ALL`), so all references are left for the scan.
    gsets: bool,
}

fn expand_query(cat: &CatalogSnapshot, q: &mut Query, stack: &mut Vec<Level>) {
    let mut nulled = BTreeSet::new();
    for n in &q.jointree.fromlist {
        crate::plan::nullable(n, &mut nulled);
    }
    stack.push(Level {
        virt: virt_of(cat, q),
        nulled,
        gsets: false,
    });
    // A join's quals see only the outer joins below it.
    let mut from = std::mem::take(&mut q.jointree.fromlist);
    for n in &mut from {
        expand_join(cat, n, stack);
    }
    q.jointree.fromlist = from;
    // (a PlaceHolderVar in WHERE is evaluated at the scan: plain expansion)
    if let Some(w) = &mut q.jointree.quals {
        expand_expr(cat, w, stack);
    }
    stack.last_mut().expect("pushed").gsets = !q.grouping_sets.is_empty();
    // (a foreign target's `wholerow` row identity column stays its whole
    // row: stock adds it after the expansion, preprocess_targetlist)
    let wholerow = (q.target_list.iter())
        .position(|t| t.resjunk && t.resname.as_deref() == Some("wholerow"))
        .map(|i| (i, q.target_list[i].expr.clone()));
    for e in q.exprs_mut() {
        expand_expr(cat, e, stack);
    }
    if let Some((i, e)) = wholerow {
        q.target_list[i].expr = e;
    }
    if let Some(oc) = &mut q.on_conflict {
        for e in oc
            .set
            .iter_mut()
            .map(|s| &mut s.1)
            .chain(&mut oc.where_clause)
        {
            expand_expr(cat, e, stack);
        }
    }
    for rte in &mut q.rtable {
        if let RteKind::Subquery(sq) = &mut rte.kind {
            expand_query(cat, sq, stack);
        }
    }
    for c in &mut q.cte_list {
        expand_query(cat, &mut c.query, stack);
    }
    stack.pop();
}

fn expand_join(cat: &CatalogSnapshot, n: &mut JoinNode, stack: &mut Vec<Level>) {
    let JoinNode::Join(j) = n else { return };
    expand_join(cat, &mut j.larg, stack);
    expand_join(cat, &mut j.rarg, stack);
    if let Some(e) = &mut j.quals {
        let mut below = BTreeSet::new();
        crate::plan::nullable(&j.larg, &mut below);
        crate::plan::nullable(&j.rarg, &mut below);
        let top = stack.len() - 1;
        let saved = std::mem::replace(&mut stack[top].nulled, below);
        expand_expr(cat, e, stack);
        stack[top].nulled = saved;
    }
}

fn expand_expr(cat: &CatalogSnapshot, e: &mut Expr, stack: &mut Vec<Level>) {
    if let Expr::Var(v) = e
        && v.varattno > 0
        && (v.varlevelsup as usize) < stack.len()
        && let lvl = &stack[stack.len() - 1 - v.varlevelsup as usize]
        && let Some(Some(cols)) = lvl.virt.get(v.varno - 1)
        && let Some((_, t)) = cols.iter().find(|c| c.0 == v.varattno)
    {
        // Nulled, and not strict in the table's columns, or under grouping
        // sets (matches prepjointree.c expand_virtual_generated_columns'
        // REPLACE_WRAP_ALL): left for the scan.
        if lvl.gsets
            || lvl.nulled.contains(&v.varno)
                && (t.vars().is_empty() || crate::inline::has_nonstrict(cat, t))
        {
            return;
        }
        let mut r = t.clone();
        retarget(&mut r, v.varno, v.varlevelsup);
        // (nulled where the Var was: prepjointree.c pullup_replace_vars_callback)
        crate::nodes::nullingrels::add_nulling(&mut r, v.varlevelsup, &v.varnullingrels);
        // RETURNING old.v / new.v: the expression reads the same row, and
        // is NULL when that row doesn't exist
        if v.varreturningtype != ReturningType::Default {
            set_returning(&mut r, v.varreturningtype);
            r = Expr::Returning(Box::new(ReturningExpr {
                retlevelsup: v.varlevelsup,
                retold: v.varreturningtype == ReturningType::Old,
                retexpr: r,
            }));
        }
        *e = r;
        return;
    }
    if let Expr::SubLink(s) = e {
        expand_query(cat, &mut s.subselect, stack);
    }
    for c in e.children_mut() {
        expand_expr(cat, c, stack);
    }
}

fn set_returning(e: &mut Expr, rt: ReturningType) {
    if let Expr::Var(v) = e {
        v.varreturningtype = rt;
    }
    for c in e.children_mut() {
        set_returning(c, rt);
    }
}

pub(crate) fn retarget(e: &mut Expr, varno: usize, levels: u32) {
    if let Expr::Var(v) = e {
        v.varno = varno;
        v.varlevelsup = levels;
    }
    for c in e.children_mut() {
        retarget(c, varno, levels);
    }
}

/// `expand_generated_columns_in_expr`: `e` over table `relid` as range
/// table entry 1.
pub(crate) fn expand_in_expr(cat: &CatalogSnapshot, relid: Oid, e: &mut Expr) {
    expand_in_expr_at(cat, relid, e, 1);
}

/// [`expand_in_expr`] for the table as range table entry `rt_index`.
pub(crate) fn expand_in_expr_at(cat: &CatalogSnapshot, relid: Oid, e: &mut Expr, rt_index: usize) {
    let Some(cols) = virtual_columns(cat, relid) else {
        return;
    };
    let mut virt: Virt = vec![None; rt_index - 1];
    virt.push(Some(cols));
    let level = Level {
        virt,
        nulled: BTreeSet::new(),
        gsets: false,
    };
    expand_expr(cat, e, &mut vec![level]);
}

/// Whether some generated column of `relid` uses column `attnum`.
pub(crate) fn used_by_generated(cat: &CatalogSnapshot, relid: Oid, attnum: i16) -> bool {
    user_of(cat, relid, attnum).is_some()
}

/// The name of a generated column of `relid` that uses column `attnum`.
pub(crate) fn user_of(cat: &CatalogSnapshot, relid: Oid, attnum: i16) -> Option<String> {
    cat.columns(relid)
        .iter()
        .find(|a| {
            a.attgenerated != 0
                && a.attnum != attnum
                && cat
                    .attrdef(relid, a.attnum)
                    .and_then(|d| string_to_node(&d.adbin).ok())
                    .is_some_and(|e| e.vars().iter().any(|v| v.varattno == attnum))
        })
        .map(|a| a.attname.clone())
}
