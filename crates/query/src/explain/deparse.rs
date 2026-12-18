//! Expressions of a plan as EXPLAIN prints them: ruleutils.c's
//! `deparse_expression` over a plan's deparse context
//! (`set_deparse_context_plan`), without pretty-printing.
//!
//! Vars are resolved through the plan: a table column prints as
//! `alias.column`; a column of a node's input (an aggregate's result, a
//! group key, a subquery's output column whose Subquery Scan EXPLAIN
//! leaves out) prints as the expression that computes it.

use super::Ex;
use crate::nodes::*;
use parser::ast::{BoolExprType, BoolTestType, CoercionForm, MinMaxOp, NullTestType};
use std::borrow::Cow;
use std::fmt::Write;

fn quote(s: &str) -> String {
    guc::quote_identifier(s, false)
}

/// `simple_quote_literal`.
fn quote_literal(buf: &mut String, s: &str) {
    buf.push('\'');
    for c in s.chars() {
        // ponytail: assumes standard_conforming_strings (backslash not doubled)
        if c == '\'' {
            buf.push(c);
        }
        buf.push(c);
    }
    buf.push('\'');
}

/// A plan's output column as an expression and the node (and query
/// level) it is evaluated over.
pub(super) struct Col<'a> {
    pub expr: Cow<'a, Expr>,
    pub ctx: &'a Plan,
    pub lvl: usize,
}

/// How a Var resolves.
enum Def<'a> {
    /// A range table entry's column.
    Rte(usize, usize),
    Expr(Col<'a>),
    Aggref(&'a Aggref, &'a Plan, usize),
    /// A Partial Agg's state of an aggregate (`PARTIAL agg(...)`).
    Partial(&'a Aggref, &'a Plan, usize),
    Window(&'a WindowFunc, &'a Plan, usize),
    /// An Agg's GROUPING(): its arguments' columns of the Agg's input.
    Grouping(&'a [(usize, Option<Expr>)], &'a Plan, usize),
}

/// The plan's children at the same query level (an iterator: no allocation
/// per node walked).
pub(crate) fn same_level_children(p: &Plan) -> impl Iterator<Item = &Plan> {
    let (one, two, many): (Option<&Plan>, Option<&Plan>, &[Plan]) = match p {
        Plan::Result { child, .. }
        | Plan::ProjectSet { child, .. }
        | Plan::FunctionScan { child, .. }
        | Plan::TableFuncScan { child, .. }
        | Plan::ForeignRel { outer: child, .. } => (child.as_deref(), None, &[]),
        Plan::Project { child, .. }
        | Plan::Hash { child, .. }
        | Plan::Material { child, .. }
        | Plan::Memoize { child, .. }
        | Plan::Gather { child, .. }
        | Plan::Unique { child, .. }
        | Plan::Sort { child, .. }
        | Plan::Limit { child, .. }
        | Plan::LockRows { child, .. }
        | Plan::Agg { child, .. }
        | Plan::WindowAgg { child, .. }
        | Plan::ModifyTable { child, .. }
        | Plan::SubqueryScan {
            child, level: None, ..
        }
        | Plan::BitmapHeapScan { bitmap: child, .. } => (Some(&**child), None, &[]),
        Plan::NestLoop { outer, inner, .. }
        | Plan::HashJoin { outer, inner, .. }
        | Plan::MergeJoin { outer, inner, .. }
        | Plan::SetOp {
            left: outer,
            right: inner,
            ..
        }
        | Plan::RecursiveUnion {
            nonrec: outer,
            rec: inner,
            ..
        } => (Some(&**outer), Some(&**inner), &[]),
        Plan::Append { children, .. }
        | Plan::BitmapAnd { children, .. }
        | Plan::BitmapOr { children, .. } => (None, None, children),
        _ => (None, None, &[]),
    };
    one.into_iter().chain(two).chain(many)
}

/// The first node in `p`'s subtree (this level) that `f` accepts.
fn find<'a>(p: &'a Plan, f: &dyn Fn(&Plan) -> bool) -> Option<&'a Plan> {
    if f(p) {
        return Some(p);
    }
    same_level_children(p).find_map(|c| find(c, f))
}

/// The range table entry of the first scan under `p` (an Append member's
/// table).
pub(crate) fn member_rti(p: &Plan) -> Option<usize> {
    find(p, &|p| scanrelid(p).is_some()).and_then(scanrelid)
}

pub(super) fn scanrelid(p: &Plan) -> Option<usize> {
    match p {
        Plan::SeqScan { scanrelid, .. }
        | Plan::IndexScan { scanrelid, .. }
        | Plan::BitmapHeapScan { scanrelid, .. }
        | Plan::TidScan { scanrelid, .. }
        | Plan::ValuesScan { scanrelid, .. }
        | Plan::SubqueryScan { scanrelid, .. }
        | Plan::CteScan { scanrelid, .. }
        | Plan::WorkTableScan { scanrelid, .. }
        | Plan::FunctionScan { scanrelid, .. }
        | Plan::TableFuncScan { scanrelid, .. } => Some(*scanrelid),
        _ => None,
    }
}

/// The sort-input column a Var `(RESULT_VARNO, attno)` over `ctx` reads
/// (under the final projection's ProjectSets).
pub(super) fn result_col(mut ctx: &Plan, attno: i16, lvl: usize) -> Option<Col<'_>> {
    // Down to the Result whose columns RESULT_VARNO names. Starting at a
    // pass-through node instead recursed forever: out_col's fallback
    // returns the node's own RESULT_VARNO layout Var with ctx = itself.
    loop {
        ctx = match ctx {
            Plan::ProjectSet { child: Some(c), .. } => c,
            Plan::Sort { child, .. }
            | Plan::Limit { child, .. }
            | Plan::LockRows { child, .. }
            | Plan::Unique { child, .. }
            | Plan::Material { child, .. }
            | Plan::Hash { child, .. }
            | Plan::Memoize { child, .. }
            | Plan::Gather { child, .. } => child,
            // a partitionwise grouping's Append: its first child's
            // (set_deparse_plan's outer_plan of an Append)
            Plan::Append {
                apprelid: 0,
                children,
                ..
            } if !children.is_empty() => &children[0],
            Plan::Result { .. } => break,
            // a partitioned table's Append with the target pushed into its
            // members: the target is its `exprs` (out_col)
            Plan::Append {
                apprelid: 1..,
                relid,
                exprs,
                ..
            } if *relid != 0 && !exprs.is_empty() => break,
            _ => return None,
        };
    }
    out_col(ctx, usize::try_from(attno).ok()?.checked_sub(1)?, lvl)
}

/// Output column `i` (0-based) of `p`.
pub(super) fn out_col(p: &Plan, i: usize, lvl: usize) -> Option<Col<'_>> {
    errors::check_stack_depth_unwind();
    match p {
        Plan::Result { tlist, child, .. } => Some(Col {
            expr: Cow::Borrowed(tlist.get(i)?),
            ctx: child.as_deref().unwrap_or(p),
            lvl,
        }),
        Plan::Project { tlist, child, .. } => Some(Col {
            expr: Cow::Borrowed(tlist.get(i)?),
            ctx: child,
            lvl,
        }),
        // a merge join's Sort computing a key: its resjunk column
        Plan::Sort { exprs, child, .. } if i >= child.layout().len() && !exprs.is_empty() => {
            let e = exprs.get(i - child.layout().len())?;
            // (over a plain table's scan computing PlaceHolderVars: the
            // scan computes the key, its PlaceHolderVars as expressions)
            if let Plan::Append { apprelid, cols, .. } = &**child
                && let Some(Plan::Result {
                    tlist,
                    child: Some(scan),
                    ..
                }) = super::virtual_member(child)
            {
                let mut e = e.clone();
                crate::nodes::read::map_vars(&mut e, 0, &mut |v, d| {
                    let j = cols.iter().position(|&a| a == v.varattno)?;
                    let t = tlist.get(j).filter(|_| v.varno == *apprelid && v.varlevelsup == d)?;
                    Some(crate::nodes::read::level_copy(t, d))
                });
                return Some(Col {
                    expr: Cow::Owned(e),
                    ctx: scan,
                    lvl,
                });
            }
            // (likewise over a join computing them)
            if let Plan::Project {
                tlist,
                layout,
                child: join,
            } = &**child
            {
                let mut e = e.clone();
                crate::nodes::read::map_vars(&mut e, 0, &mut |v, d| {
                    let j = (layout.iter()).position(|&l| l == (v.varno, v.varattno))?;
                    let t = (tlist.get(j))
                        .filter(|_| v.varattno >= PHV_ATTNO && v.varlevelsup == d)?;
                    Some(crate::nodes::read::level_copy(t, d))
                });
                return Some(Col {
                    expr: Cow::Owned(e),
                    ctx: join,
                    lvl,
                });
            }
            Some(Col {
                expr: Cow::Borrowed(e),
                ctx: child,
                lvl,
            })
        }
        Plan::Sort { child, .. }
        | Plan::Limit { child, .. }
        | Plan::LockRows { child, .. }
        | Plan::Material { child, .. }
        | Plan::Gather { child, .. }
        | Plan::Unique { child, .. } => out_col(child, i, lvl),
        // hashed DISTINCT
        Plan::Agg { layout, child, .. } if layout.is_empty() => out_col(child, i, lvl),
        // a partitionwise join's Append computing the target in its child
        // joins: the target, over the parent join
        Plan::Append {
            apprelid: 0,
            exprs,
            children,
            ..
        } if super::pw_join_append(p) && matches!(children.first(), Some(Plan::Result { .. })) => {
            Some(Col {
                expr: Cow::Borrowed(exprs.get(i)?),
                ctx: p,
                lvl,
            })
        }
        // a partitionwise join's Merge Append's computed sort key
        Plan::Append {
            apprelid: 0,
            exprs,
            ..
        } if !exprs.is_empty() && i >= p.layout().len() => Some(Col {
            expr: Cow::Borrowed(exprs.get(i - p.layout().len())?),
            ctx: p,
            lvl,
        }),
        // A partitionwise join's Append (each child projected to the same
        // parent join columns) returns the parent join's Vars.
        Plan::Append {
            children,
            apprelid: 0,
            ..
        } if children.len() > 1
            && children.iter().all(|c| {
                matches!((c, &children[0]), (Plan::Project { layout, .. }, Plan::Project { layout: l0, .. }) if layout == l0)
            }) =>
        {
            let (varno, attno) = *p.layout().get(i)?;
            Some(Col {
                expr: Cow::Owned(crate::analyze::var(varno, attno, 0, -1, 0)),
                ctx: p,
                lvl,
            })
        }
        // a Merge Append's computed sort key (its resjunk column); a
        // partitioned table's Append with the target pushed into its
        // members (`cols` empty): the target, over the parent (a UNION
        // ALL appendrel's: its first member's, below)
        Plan::Append {
            apprelid,
            relid,
            cols,
            exprs,
            ..
        } if *apprelid > 0 && *relid != 0 && i >= cols.len() && !exprs.is_empty() => Some(Col {
            expr: Cow::Borrowed(exprs.get(i - cols.len())?),
            ctx: p,
            lvl,
        }),
        // An inheritance parent's Append returns the parent's columns
        // (set_dummy_tlist_references keeps them as the parent's Vars).
        Plan::Append {
            children,
            apprelid,
            relid,
            cols,
            ..
        } if *apprelid == 0 || cols.is_empty() || *relid == 0 && i >= cols.len() => {
            out_col(children.first()?, i, lvl)
        }
        Plan::SetOp { left, .. } => out_col(left, i, lvl),
        Plan::RecursiveUnion { nonrec, .. } => out_col(nonrec, i, lvl),
        _ => {
            let (varno, attno) = *p.layout().get(i)?;
            Some(Col {
                expr: Cow::Owned(crate::analyze::var(varno, attno, 0, -1, 0)),
                ctx: p,
                lvl,
            })
        }
    }
}

impl<'a> Ex<'a> {
    /// ruleutils.c `get_name_for_var_field`: the name of field `fieldno`
    /// (1-based) of composite `e` evaluated over `ctx`: a named type's
    /// column, a ROW()'s or blessed record constant's column name, a
    /// function's OUT parameter; a Var is followed to what it reads (a
    /// WITH query's column to the WITH query's plan output).
    fn field_name(&self, e: &Expr, fieldno: usize, ctx: &'a Plan, lvl: usize) -> Option<String> {
        errors::check_stack_depth_unwind();
        let t = e.typ();
        if t != 2249 {
            let relid = self.cat.typ(self.cat.base_type(t))?.typrelid;
            return Some(self.cat.attribute(relid, fieldno as i16)?.attname.clone());
        }
        match e {
            Expr::Row(r) => r.colnames.get(fieldno - 1).cloned(),
            Expr::Const(k) => {
                let (_, typmod) = catalog::record::type_and_typmod(k.value.as_ref()?)?;
                let d = catalog::record::lookup_record(&self.cat.rows.record_types, typmod).ok()?;
                Some(d.attrs.get(fieldno - 1)?.name.clone())
            }
            Expr::Func(f) => {
                let p = self.cat.proc(f.funcid)?;
                let modes = p.proargmodes.as_ref()?;
                let i = (0..modes.len())
                    .filter(|&i| matches!(modes[i], b'o' | b'b' | b't'))
                    .nth(fieldno - 1)?;
                Some(match p.proargnames.as_ref().and_then(|n| n.get(i)) {
                    Some(n) if !n.is_empty() => n.clone(),
                    _ => format!("column{fieldno}"),
                })
            }
            Expr::Param(p) => {
                let (e, ctx, lvl) = self.param_refs.borrow().get(&p.paramid)?.clone();
                self.field_name(&e, fieldno, ctx, lvl)
            }
            Expr::Var(v) => match self.resolve(v.varno, v.varattno, ctx, lvl) {
                Def::Expr(c) => self.field_name(&c.expr, fieldno, c.ctx, c.lvl),
                Def::Rte(l, n) => {
                    let attno = usize::try_from(v.varattno).ok()?.checked_sub(1)?;
                    // a subquery's column: its plan's output
                    if let Some(Plan::SubqueryScan { child, level, .. }) = find(ctx, &|p| {
                        matches!(p, Plan::SubqueryScan { .. }) && scanrelid(p) == Some(n)
                    }) {
                        let c = out_col(child, attno, level.unwrap_or(l))?;
                        return self.field_name(&c.expr, fieldno, c.ctx, c.lvl);
                    }
                    let name = self
                        .p
                        .levels
                        .get(l)?
                        .rtes()
                        .get(n.wrapping_sub(1))?
                        .ctename
                        .as_ref()?;
                    // the innermost WITH query of that name at or above level l;
                    // a recursive one's self-reference is planned inside it
                    // (levels are numbered as they finish): the nearest after l
                    let named =
                        || (self.p.cte_info.iter().enumerate()).filter(|(_, (cn, _))| cn == name);
                    let id = (named().filter(|(_, (_, cl))| *cl <= l))
                        .max_by_key(|(_, (_, cl))| *cl)
                        .or_else(|| named().min_by_key(|(_, (_, cl))| *cl))?
                        .0;
                    let cl = self.p.cte_info[id].1;
                    let c = out_col(&self.p.ctes[id], attno, cl)?;
                    self.field_name(&c.expr, fieldno, c.ctx, c.lvl)
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// The whole-row Var (attno 0) a ROW of a relation's columns stands
    /// for: the analyzer's expansion, or a child table's columns in its
    /// parent's order (adjust_appendrel_attrs' ConvertRowtypeExpr).
    fn whole_row_var(&self, r: &RowExpr, ctx: &'a Plan, lvl: usize) -> Option<Var> {
        let whole = |v: &Var| Var {
            varattno: 0,
            ..v.clone()
        };
        // Only a table has inheritors to convert from: a view's whole row
        // over the table its query pulled up is a plain ROW (stock's
        // pullup_replace_vars_callback RowExpr of the view's row type).
        let parent = (r.row_typeid != 2249)
            .then(|| self.cat.typ(r.row_typeid).map(|t| t.typrelid))
            .flatten();
        let table_type = parent.is_none_or(|p| {
            self.cat
                .rel(p)
                .is_some_and(|c| matches!(c.relkind, b'r' | b'p' | b'f'))
        });
        if let Some(v) = r.table_whole_row() {
            let own_type = || match self.resolve(v.varno, 0, ctx, lvl) {
                Def::Rte(l, vn) => (self.p.levels.get(l))
                    .and_then(|l| l.rtes().get(vn.wrapping_sub(1)))
                    .and_then(|e| self.cat.rel(e.relid))
                    .is_none_or(|c| c.reltype == r.row_typeid),
                _ => true,
            };
            return (table_type || own_type()).then(|| whole(v));
        }
        let Some(Expr::Var(v)) = r.args.iter().find(|a| !matches!(a, Expr::Const(_))) else {
            return None;
        };
        if r.row_format != CoercionForm::ImplicitCast || r.row_typeid == 2249 || !table_type {
            return None;
        }
        let parent = parent?;
        let Def::Rte(l, vn) = self.resolve(v.varno, 0, ctx, lvl) else {
            return None;
        };
        let child = self.p.levels.get(l)?.rtes().get(vn.wrapping_sub(1))?.relid;
        let ok = r.args.iter().enumerate().all(|(i, a)| match a {
            Expr::Var(w) => {
                w.varno == v.varno
                    && w.varlevelsup == v.varlevelsup
                    && w.varattno > 0
                    && self.cat.attribute(child, w.varattno).map(|c| &c.attname)
                        == self.cat.attribute(parent, i as i16 + 1).map(|c| &c.attname)
            }
            Expr::Const(c) => c.value.is_none(),
            _ => false,
        });
        ok.then(|| whole(v))
    }

    /// What Var `(varno, attno)` evaluated over `ctx` is.
    fn resolve(&self, varno: usize, attno: i16, ctx: &'a Plan, lvl: usize) -> Def<'a> {
        errors::check_stack_depth_unwind();
        let a = attno as usize;
        // The target of UPDATE/DELETE/MERGE with a single member (setrefs.c
        // removed the Append): its Vars are the member's.
        if let Plan::ModifyTable {
            rti,
            children,
            operation: CmdType::Update | CmdType::Delete | CmdType::Merge,
            ..
        } = &self.p.plan
            && *rti == varno
            && lvl == self.p.levels.len() - 1
            && let [c] = children.as_slice()
        {
            return Def::Rte(lvl, c.rti);
        }
        if varno == AGG_VARNO {
            if let Some(Plan::Agg {
                group,
                aggs,
                grouping,
                child,
                ..
            }) = find(ctx, &|p| matches!(p, Plan::Agg { .. }))
            {
                if attno < 0 {
                    if let Some(g) = grouping.get((-1 - attno) as usize) {
                        return Def::Grouping(g, child, lvl);
                    }
                } else if a <= group.len() {
                    if let Some(c) = out_col(child, a - 1, lvl) {
                        return Def::Expr(c);
                    }
                } else if let Some(ag) = aggs.get(a - group.len() - 1) {
                    return Def::Aggref(ag, child, lvl);
                }
            }
        } else if varno == GSET_PHV_VARNO {
            if let Some(Plan::Agg { layout, child, .. }) = find(
                ctx,
                &|p| matches!(p, Plan::Agg { layout, .. } if layout.contains(&(varno, attno))),
            ) && let Some(i) = layout.iter().position(|&l| l == (varno, attno))
                && let Some(c) = out_col(child, i, lvl)
            {
                return Def::Expr(c);
            }
        } else if varno == PARTIAL_VARNO {
            if let Some(Plan::Agg { aggs, child, .. }) = find(ctx, &|p| {
                matches!(p, Plan::Agg { split: AggSplit::Initial, layout, .. }
                    if layout.contains(&(varno, attno)))
            }) && let Some(ag) = aggs.get(a.wrapping_sub(1))
            {
                return Def::Partial(ag, child, lvl);
            }
        } else if varno == WINDOW_VARNO {
            if let Some(Plan::WindowAgg {
                funcs, ids, child, ..
            }) = find(
                ctx,
                &|p| matches!(p, Plan::WindowAgg { ids, .. } if ids.contains(&attno)),
            ) {
                let k = ids.iter().position(|&i| i == attno).unwrap_or(0);
                return Def::Window(&funcs[k], child, lvl);
            }
        } else if varno == WINKEY_VARNO {
            if let Some(Plan::WindowAgg { child, .. }) =
                find(ctx, &|p| matches!(p, Plan::WindowAgg { .. }))
                && let Some(c) = out_col(child, a - 1, lvl)
            {
                return Def::Expr(c);
            }
        } else if varno == RESULT_VARNO {
            if let Some(c) = result_col(ctx, attno, lvl) {
                return Def::Expr(c);
            }
        } else if varno == FDW_VARNO {
            // a foreign upper relation's fdw_scan_tlist entry
            if let Some(fr @ Plan::ForeignRel { tlist, .. }) = find(
                ctx,
                &|p| matches!(p, Plan::ForeignRel { tlist, .. } if !tlist.is_empty()),
            ) && let Some(e) = tlist.get(a.wrapping_sub(1))
            {
                return Def::Expr(Col {
                    expr: Cow::Borrowed(e),
                    ctx: fr,
                    lvl,
                });
            }
        } else if attno >= PHV_ATTNO
            && let Some(p @ Plan::Project { layout, .. }) = find(
                ctx,
                &|p| matches!(p, Plan::Project { layout, .. } if layout.contains(&(varno, attno))),
            )
            && let Some(i) = layout.iter().position(|&l| l == (varno, attno))
            && let Some(c) = out_col(p, i, lvl)
        {
            // a PlaceHolderVar a join computes
            return Def::Expr(c);
        } else if varno > WINDOW_VARNO && varno <= PROJSET_VARNO {
            if let Some(Plan::ProjectSet { srfs, child, .. }) = find(
                ctx,
                &|p| matches!(p, Plan::ProjectSet { varno: v, .. } if *v == varno),
            ) && let Some(e) = srfs.get(a - 1)
            {
                let ctx = child.as_deref().unwrap_or(ctx);
                return Def::Expr(Col {
                    expr: Cow::Borrowed(e),
                    ctx,
                    lvl,
                });
            }
        } else if let Some(
            scan @ Plan::SubqueryScan {
                qual,
                child,
                level,
                projects,
                ..
            },
        ) = find(ctx, &|p| scanrelid(p) == Some(varno))
            && ((qual.is_empty() && !projects)
                || varno == SETOP_VARNO
                || self.trivial.contains(&(scan as *const Plan)))
            && a > 0
            && let Some(c) = out_col(child, a - 1, level.unwrap_or(lvl))
        {
            return Def::Expr(c);
        } else if let Some(Plan::Append { children, cols, .. }) = find(
            ctx,
            &|p| matches!(p, Plan::Append { apprelid, cols, .. } if *apprelid == varno && cols.contains(&attno)),
        ) && let [child] = children.as_slice()
            && let Some(i) = cols.iter().position(|&c| c == attno)
            && let Some(c) = out_col(child, i, lvl)
            && !matches!(&*c.expr, Expr::Var(_))
        {
            // A VIRTUAL column computed at its scan (`virtual_scan`):
            // stock's PlaceHolderVar, shown as its expression.
            return Def::Expr(c);
        } else if let Some(Plan::Append { children, cols, .. }) = find(ctx, &|p| {
            let mid = |rti: usize| {
                (self.p.levels.get(lvl))
                    .and_then(|l| l.rtes().get(rti.wrapping_sub(1)))
                    .is_some_and(|r| r.mid)
            };
            matches!(p, Plan::Append { apprelid, relid, cols, children, prune, .. }
                if *apprelid == varno && cols.contains(&attno)
                    && (*relid == 0 || mid(varno)
                        || (prune.is_empty() && matches!(children.as_slice(),
                            [Plan::Append { apprelid: a, .. }] if mid(*a)))))
        }) && let Some(i) = cols.iter().position(|&c| c == attno)
            && let Some(c) = children.first().and_then(|ch| out_col(ch, i, lvl))
        {
            // A UNION ALL appendrel's column, or a sub-partitioned
            // partition's: its first member's (set_dummy_tlist_references,
            // the Append's outer plan; get_variable maps a member's Var up
            // only to a top parent among the Append's apprelids); also
            // through an Append of just a sub-partitioned partition
            // (setrefs.c removes it)
            return Def::Expr(c);
        } else if attno >= PHV_ATTNO
            && let Some(app @ Plan::Append { children, cols, .. }) = find(
                ctx,
                &|p| matches!(p, Plan::Append { apprelid, cols, .. } if *apprelid == varno && cols.contains(&attno)),
            )
            && let Some(i) = cols.iter().position(|&c| c == attno)
            && let Some(c) = children.first().and_then(|ch| out_col(ch, i, lvl))
            && matches!(&*c.expr, Expr::Row(r) if self.whole_row_var(r, c.ctx, c.lvl).is_some())
        {
            // The parent's whole-row Var its members compute: shown as the
            // parent's, a partitioned one's converted to its row type
            // (adjust_appendrel_attrs' ConvertRowtypeExpr, which get_variable
            // shows with its cast; not an UPDATE/DELETE target's `wholerow`,
            // a record)
            let whole = crate::analyze::var(varno, 0, 0, -1, 0);
            let record = matches!(&*c.expr, Expr::Row(r) if r.row_typeid == 2249);
            let rel = (self.p.levels.get(lvl))
                .and_then(|l| l.rtes().get(varno.wrapping_sub(1)))
                .and_then(|r| self.cat.rel(r.relid));
            let expr = match rel {
                Some(r) if r.relkind == b'p' && !record => {
                    Expr::ConvertRowtype(Box::new(ConvertRowtypeExpr {
                        arg: whole,
                        resulttype: r.reltype,
                        convertformat: CoercionForm::ExplicitCast,
                        location: Loc(-1),
                    }))
                }
                _ => whole,
            };
            return Def::Expr(Col {
                expr: Cow::Owned(expr),
                ctx: app,
                lvl,
            });
        } else if attno >= PHV_ATTNO
            && let Some(Plan::Append { children, cols, .. }) = find(
                ctx,
                &|p| matches!(p, Plan::Append { apprelid, cols, .. } if *apprelid == varno && cols.contains(&attno)),
            )
            && let Some(i) = cols.iter().position(|&c| c == attno)
            && let Some(c) = children.first().and_then(|ch| out_col(ch, i, lvl))
            && !matches!(&*c.expr, Expr::Var(_))
        {
            // a PlaceHolderVar the members' scans compute: its expression
            return Def::Expr(c);
        } else if attno >= PHV_ATTNO
            && let Some(rel) = (self.p.levels.get(lvl))
                .and_then(|l| l.rtes().get(varno.wrapping_sub(1)))
                .and_then(|r| self.cat.rel(r.relid))
                .filter(|r| r.relkind == b'p')
            && find(ctx, &|p| {
                matches!(p, Plan::Project { tlist, layout, .. }
                    if layout.iter().zip(tlist).any(|(&(_, a), e)| a == attno
                        && matches!(e, Expr::Row(r)
                            if r.row_typeid == rel.reltype && r.table_whole_row().is_some())))
            })
            .is_some()
        {
            // the parent's whole-row Var the partitions' groupings read
            // (a Finalize Agg's input): converted to its row type
            return Def::Expr(Col {
                expr: Cow::Owned(Expr::ConvertRowtype(Box::new(ConvertRowtypeExpr {
                    arg: crate::analyze::var(varno, 0, 0, -1, 0),
                    resulttype: rel.reltype,
                    convertformat: CoercionForm::ExplicitCast,
                    location: Loc(-1),
                }))),
                ctx,
                lvl,
            });
        }
        Def::Rte(lvl, varno)
    }

    /// A projection's plain Var reading a column that `own`, the node
    /// shown, computes itself (a childless Result under a folded Subquery
    /// Scan): the expression, unparenthesized (setrefs.c puts a trivial
    /// SubqueryScan's subplan in its place).
    pub(super) fn own_column(
        &self,
        e: &Expr,
        ctx: &'a Plan,
        lvl: usize,
        own: &'a Plan,
        prefix: bool,
    ) -> Option<String> {
        let Expr::Var(v) = e else { return None };
        // (or the projection of a join computing PlaceHolderVars folded
        // into it: the join's own target list computes them)
        if !matches!(own, Plan::Result { child: None, .. })
            && !matches!(ctx, Plan::Project { child, .. } if std::ptr::eq(&**child, own))
        {
            return None;
        }
        match self.resolve(v.varno, v.varattno, ctx, lvl) {
            Def::Expr(c) if std::ptr::eq(c.ctx, own) => {
                Some(self.deparse(&c.expr, c.ctx, c.lvl, prefix, false))
            }
            _ => None,
        }
    }

    /// A child's output column as an upper node's tlist refers to it
    /// (parenthesized unless it is a plain column).
    /// Whole row `r` (of Var `v`) is a child's whole-row Var converted to
    /// its parent's type (stock: ConvertRowtypeExpr over the Var of the
    /// child's type).
    fn converted_row(&self, r: &RowExpr, v: &Var, ctx: &'a Plan, lvl: usize) -> bool {
        match self.resolve(v.varno, 0, ctx, lvl) {
            Def::Rte(l, vn) => (self.p.levels.get(l))
                .and_then(|l| l.rtes().get(vn.wrapping_sub(1)))
                .and_then(|e| self.cat.rel(e.relid))
                .is_some_and(|c| {
                    c.reltype != r.row_typeid
                        // a partitioned parent's row its partitions'
                        // scans compute (the members' projection)
                        || (c.relkind == b'p'
                            && find(ctx, &|p| {
                                matches!(p, Plan::Append { apprelid, children, .. }
                                    if *apprelid == vn && !children.is_empty())
                            })
                            .is_some())
                }),
            _ => false,
        }
    }

    pub(super) fn deparse_ref(&self, c: &Col<'a>, prefix: bool, showimplicit: bool) -> String {
        let s = self.deparse(&c.expr, c.ctx, c.lvl, prefix, showimplicit);
        let paren = match &*c.expr {
            Expr::Var(v) => match self.resolve(v.varno, v.varattno, c.ctx, c.lvl) {
                Def::Aggref(..) | Def::Grouping(..) => true,
                // the column is the stripped PlaceHolderVar's constant
                Def::Expr(k) => self.phv_const(c.lvl, c.ctx, &k),
                _ => false,
            },
            // a whole-row Var computed at the scan (plan::wholerow); a
            // child's converted one is stock's ConvertRowtypeExpr
            Expr::Row(r) => self
                .whole_row_var(r, c.ctx, c.lvl)
                .is_none_or(|v| self.converted_row(r, &v, c.ctx, c.lvl)),
            _ => true,
        };
        if paren { format!("({s})") } else { s }
    }

    /// `c` is a FROM-less subquery's constant read by `ctx` (level `lvl`),
    /// the trivial SubqueryScan shown as a Result, in a grouping sets
    /// query: a PlaceHolderVar there.
    /// The Const a child's output column `c` is when it is a set operation
    /// leaf's output, through the Vars that pass it up (a leaf's constant
    /// stays a Const in stock; one of a subquery pulled up under an outer
    /// join or a grouping-set key is a PlaceHolderVar there).
    pub(super) fn setop_const(&self, c: &Col<'a>) -> Option<Col<'a>> {
        let mut c = Col {
            expr: c.expr.clone(),
            ctx: c.ctx,
            lvl: c.lvl,
        };
        let mut setop = false;
        loop {
            match &*c.expr {
                Expr::Const(_) if setop => return Some(c),
                Expr::Var(v) => {
                    setop |= v.varno == SETOP_VARNO;
                    match self.resolve(v.varno, v.varattno, c.ctx, c.lvl) {
                        Def::Expr(k) => c = k,
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }
    }

    /// The Const a window key column `c` passes up from the projection
    /// below the windows (a WindowAgg's input tlist holds the Const itself,
    /// which setrefs.c set_dummy_tlist_references keeps above it).
    pub(super) fn winkey_const(&self, c: &Col<'a>) -> Option<Col<'a>> {
        let mut c = Col {
            expr: c.expr.clone(),
            ctx: c.ctx,
            lvl: c.lvl,
        };
        loop {
            match &*c.expr {
                Expr::Const(_) => return Some(c),
                Expr::Var(v) if v.varno == WINKEY_VARNO => {
                    match self.resolve(v.varno, v.varattno, c.ctx, c.lvl) {
                        Def::Expr(k) => c = k,
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }
    }

    /// The expression a Var output column `c` resolves to when the shown
    /// node `at` evaluates it (its Vars are those of a node folded into `at`).
    pub(super) fn computed_at(&self, c: &Col<'a>, at: &Plan) -> Option<Col<'a>> {
        let Expr::Var(v) = &*c.expr else { return None };
        match self.resolve(v.varno, v.varattno, c.ctx, c.lvl) {
            Def::Expr(k) if std::ptr::eq(super::shown(k.ctx, k.lvl).p, at) => Some(k),
            Def::Expr(k) => self.computed_at(&k, at),
            _ => None,
        }
    }

    fn phv_const(&self, lvl: usize, ctx: &Plan, c: &Col) -> bool {
        matches!(ctx, Plan::SubqueryScan { .. })
            && matches!(&*c.expr, Expr::Const(_))
            && matches!(c.ctx, Plan::Result { child: None, .. })
            // (the sole relation: the Result is the scan itself, not a join input)
            && self.p.levels.get(lvl).is_some_and(|l| l.grouping_sets && l.rtes().iter().filter(|r| !r.group).count() == 1)
    }

    /// A top-level tlist entry: a bare ProjectSet result is the SRF call
    /// itself (stock puts the final tlist on the ProjectSet), no parens.
    /// A result of a lower ProjectSet is a reference, `(call)`.
    pub(super) fn deparse_top(&self, e: &Expr, ctx: &'a Plan, lvl: usize, prefix: bool) -> String {
        if let Expr::Var(v) = e
            && v.varno > WINDOW_VARNO
            && v.varno <= PROJSET_VARNO
            && !matches!(ctx, Plan::ProjectSet { varno, .. } if *varno != v.varno)
            && let Def::Expr(c) = self.resolve(v.varno, v.varattno, ctx, lvl)
        {
            return self.deparse(&c.expr, c.ctx, c.lvl, prefix, false);
        }
        // a trivial subquery scan folded away: its field selection is this
        // node's own tlist entry (not a FROM-less one's, which stock keeps
        // as a Result below: a reference to it)
        if let Expr::Var(v) = e
            && let Def::Expr(c) = self.resolve(v.varno, v.varattno, ctx, lvl)
            && matches!(&*c.expr, Expr::FieldSelect(_))
            && !matches!(c.ctx, Plan::Result { child: None, .. })
        {
            return self.deparse(&c.expr, c.ctx, c.lvl, prefix, false);
        }
        self.deparse(e, ctx, lvl, prefix, false)
    }

    /// `deparse_expression(expr, context, useprefix, showimplicit)`.
    pub(super) fn deparse(
        &self,
        e: &Expr,
        ctx: &'a Plan,
        lvl: usize,
        prefix: bool,
        showimplicit: bool,
    ) -> String {
        let mut buf = String::new();
        self.expr(&mut buf, e, ctx, lvl, prefix, showimplicit);
        buf
    }

    /// `printSubscripts`.
    fn subscripts(
        &self,
        buf: &mut String,
        s: &SubscriptingRef,
        ctx: &'a Plan,
        lvl: usize,
        prefix: bool,
    ) {
        for (i, u) in s.refupperindexpr.iter().enumerate() {
            buf.push('[');
            if let Some(Some(l)) = s.reflowerindexpr.get(i) {
                self.expr(buf, l, ctx, lvl, prefix, false);
            }
            if !s.reflowerindexpr.is_empty() {
                buf.push(':');
            }
            if let Some(u) = u {
                self.expr(buf, u, ctx, lvl, prefix, false);
            }
            buf.push(']');
        }
    }

    /// `processIndirection`: the `[i]` and `.field` of an assignment;
    /// returns the assigned value.
    fn process_indirection<'e>(
        &self,
        buf: &mut String,
        mut e: &'e Expr,
        ctx: &'a Plan,
        lvl: usize,
        prefix: bool,
    ) -> &'e Expr {
        loop {
            match e {
                Expr::FieldStore(f) => {
                    let relid = self.cat.typ(f.resulttype).map_or(0, |t| t.typrelid);
                    let name = (self.cat.attribute(relid, f.fieldnums[0]))
                        .map_or(String::new(), |a| a.attname.clone());
                    let _ = write!(buf, ".{}", quote(&name));
                    e = &f.newvals[0];
                }
                Expr::SubscriptingRef(s) if s.refassgnexpr.is_some() => {
                    self.subscripts(buf, s, ctx, lvl, prefix);
                    e = s.refassgnexpr.as_ref().unwrap();
                }
                Expr::CoerceToDomain(d)
                    if d.coercionformat == CoercionForm::ImplicitCast
                        && matches!(*d.arg, Expr::FieldStore(_) | Expr::SubscriptingRef(_)) =>
                {
                    e = &d.arg;
                }
                _ => return e,
            }
        }
    }

    fn list(&self, buf: &mut String, es: &[Expr], ctx: &'a Plan, lvl: usize, prefix: bool) {
        for (i, e) in es.iter().enumerate() {
            if i > 0 {
                buf.push_str(", ");
            }
            self.expr(buf, e, ctx, lvl, prefix, true);
        }
    }

    /// `generate_collation_name`.
    pub(super) fn collation_name(&self, c: storage::Oid) -> String {
        crate::ruleutils::generate_collation_name(self.cat, self.sp, c)
    }

    /// ruleutils.c `generate_function_name`: schema-qualified when its
    /// schema isn't searched.
    fn func_name(&self, f: storage::Oid) -> String {
        let Some(p) = self.cat.proc(f) else {
            return "???".into();
        };
        // (functions in the temp schema are never found without its name)
        if p.pronamespace == 11
            || (self.sp.path.contains(&p.pronamespace) && Some(p.pronamespace) != self.sp.temp)
        {
            return quote(&p.proname);
        }
        // get_namespace_name_or_temp
        let nsp = if Some(p.pronamespace) == self.sp.temp {
            "pg_temp"
        } else {
            self.cat
                .namespace(p.pronamespace)
                .map_or("???", |n| n.nspname.as_str())
        };
        format!("{}.{}", quote(nsp), quote(&p.proname))
    }

    /// The type, typmod and collation of the table column a scan-output Var names.
    pub(super) fn scan_col(
        &self,
        v: &Var,
        ctx: &'a Plan,
        lvl: usize,
    ) -> Option<(storage::Oid, i32, storage::Oid)> {
        let Def::Rte(l, vn) = self.resolve(v.varno, v.varattno, ctx, lvl) else {
            return None;
        };
        let rte = self.p.levels.get(l)?.rtes().get(vn.wrapping_sub(1))?;
        let a = self
            .cat
            .attributes(rte.relid)
            .iter()
            .find(|a| a.attnum == v.varattno)?;
        Some((a.atttypid, a.atttypmod, a.attcollation))
    }

    pub(super) fn type_name(&self, t: storage::Oid, typmod: i32) -> String {
        let cx = crate::analyze::Cx {
            cat: self.cat,
            sp: self.sp,
            dt: self.io.dt,
            sql: "",
            params: None,
            warnings: Default::default(),
            opened: Default::default(),
        };
        crate::analyze::format_type_with_typemod(&cx, t, typmod)
    }

    /// `get_coercion_expr`.
    #[allow(clippy::too_many_arguments)]
    fn coercion(
        &self,
        buf: &mut String,
        arg: &Expr,
        t: storage::Oid,
        typmod: i32,
        ctx: &'a Plan,
        lvl: usize,
        prefix: bool,
    ) {
        match arg {
            Expr::Const(c) if c.consttype == t && c.consttypmod == -1 => self.constant(buf, c, -1),
            _ => {
                buf.push('(');
                self.expr(buf, arg, ctx, lvl, prefix, false);
                buf.push(')');
            }
        }
        let _ = write!(buf, "::{}", self.type_name(t, typmod));
    }

    /// `get_const_expr`.
    fn constant(&self, buf: &mut String, c: &Const, showtype: i32) {
        let Some(d) = &c.value else {
            buf.push_str("NULL");
            if showtype >= 0 {
                let _ = write!(buf, "::{}", self.type_name(c.consttype, c.consttypmod));
                self.const_collation(buf, c);
            }
            return;
        };
        let ext = if c.consttype == crate::exec::typeio::oid::UNKNOWN {
            String::from_utf8_lossy(d.as_bytes())
                .trim_end_matches('\0')
                .to_string()
        } else {
            crate::exec::typeio::output(&self.io, c.consttype, d).unwrap_or_default()
        };
        let mut needlabel = false;
        match c.consttype {
            types::typoid::INT4 => {
                if ext.starts_with('-') {
                    let _ = write!(buf, "'{ext}'");
                    needlabel = true;
                } else {
                    buf.push_str(&ext);
                }
            }
            1700 => {
                if ext.starts_with(|ch: char| ch.is_ascii_digit()) && ext.contains(['e', 'E', '.'])
                {
                    buf.push_str(&ext);
                } else {
                    let _ = write!(buf, "'{ext}'");
                    needlabel = true;
                }
            }
            types::typoid::BOOL => buf.push_str(if ext == "t" { "true" } else { "false" }),
            _ => quote_literal(buf, &ext),
        }
        if showtype < 0 {
            return;
        }
        match c.consttype {
            types::typoid::BOOL | crate::exec::typeio::oid::UNKNOWN => needlabel = false,
            types::typoid::INT4 => {}
            1700 => needlabel |= c.consttypmod >= 0,
            _ => needlabel = true,
        }
        if needlabel || showtype > 0 {
            let _ = write!(buf, "::{}", self.type_name(c.consttype, c.consttypmod));
        }
        self.const_collation(buf, c);
    }

    /// `get_const_collation`: a constant's non-default collation.
    fn const_collation(&self, buf: &mut String, c: &Const) {
        if c.constcollid != 0
            && c.constcollid != self.cat.typ(c.consttype).map_or(0, |t| t.typcollation)
        {
            let _ = write!(buf, " COLLATE {}", self.collation_name(c.constcollid));
        }
    }

    fn var(&self, buf: &mut String, v: &Var, ctx: &'a Plan, lvl: usize, prefix: bool) {
        let (varno, attno) = (v.varno, v.varattno);
        // RETURNING old.col / new.col: the target's column, by the alias
        // (a WITH query's ModifyTable has its own)
        let own = match ctx {
            Plan::ModifyTable {
                returning_aliases, ..
            } => Some(returning_aliases),
            _ => None,
        };
        let pick = |i: usize, dflt: &'static str| match own {
            Some(a) => a[i].clone().unwrap_or_else(|| dflt.into()),
            None => self.ret_alias[i].clone(),
        };
        let alias = match v.varreturningtype {
            ReturningType::Default => None,
            ReturningType::Old => Some(pick(0, "old")),
            ReturningType::New => Some(pick(1, "new")),
        };
        let def = match alias {
            Some(_) => Def::Rte(lvl, varno),
            None => self.resolve(varno, attno, ctx, lvl),
        };
        match def {
            // a FROM-less subquery's constant read by the Result above it
            // is a PlaceHolderVar there (grouping sets keep it unpulled);
            // setrefs.c fix_scan_expr strips it
            Def::Expr(c) if self.phv_const(lvl, ctx, &c) => {
                buf.push_str(&self.deparse(&c.expr, c.ctx, c.lvl, prefix, false))
            }
            // a PlaceHolderVar an empty join relation's Result computes
            // (setrefs.c fix_scan_expr: its expression, a childless
            // Result's own)
            Def::Expr(c)
                if attno >= PHV_ATTNO
                    && matches!(c.ctx, Plan::Dummy { .. })
                    && matches!(ctx, Plan::Project { child, .. } if std::ptr::eq(&**child, c.ctx)) =>
            {
                buf.push_str(&self.deparse(&c.expr, c.ctx, c.lvl, prefix, true))
            }
            // get_variable: a reference to a child's computed output
            // column is parenthesized.
            Def::Expr(c) => buf.push_str(&self.deparse_ref(&c, prefix, true)),
            Def::Aggref(a, ctx, lvl) => {
                let paren = self.win_args.replace(false);
                if paren {
                    buf.push('(');
                }
                self.aggref(buf, a, ctx, lvl, prefix);
                if paren {
                    buf.push(')');
                }
                self.win_args.set(paren);
            }
            // (a reference: a Partial Agg's own output strips the parens)
            Def::Partial(a, ctx, lvl) => {
                buf.push_str("(PARTIAL ");
                self.aggref(buf, a, ctx, lvl, prefix);
                buf.push(')');
            }
            Def::Window(w, wctx, wlvl) => {
                // computed by the node shown, or below it (parenthesized)
                let own = std::ptr::eq(self.cur_window.get(), wctx);
                if !own {
                    buf.push('(');
                }
                self.window_func(buf, w, wctx, wlvl, prefix);
                if !own {
                    buf.push(')');
                }
            }
            Def::Grouping(cols, ctx, lvl) => {
                let paren = self.win_args.replace(false);
                if paren {
                    buf.push('(');
                }
                buf.push_str("GROUPING(");
                for (i, (c, arg)) in cols.iter().enumerate() {
                    if i > 0 {
                        buf.push_str(", ");
                    }
                    if let Some(a) = arg {
                        self.expr(buf, a, ctx, lvl, prefix, true);
                    } else if let Some(c) = out_col(ctx, *c, lvl) {
                        self.expr(buf, &c.expr, c.ctx, c.lvl, prefix, true);
                    }
                }
                buf.push(')');
                if paren {
                    buf.push(')');
                }
                self.win_args.set(paren);
            }
            Def::Rte(lvl, varno) => {
                let rte = self
                    .p
                    .levels
                    .get(lvl)
                    .and_then(|l| l.rtes().get(varno.wrapping_sub(1)));
                // a subquery's resjunk column (a physical target list's):
                // its subplan's expression (ruleutils.c get_variable)
                if let Plan::SubqueryScan {
                    scanrelid,
                    child,
                    level,
                    ..
                } = ctx
                    && *scanrelid == varno
                    && alias.is_none()
                    && rte.is_some_and(|r| attno as usize > r.colnames.len())
                    && let Some(c) = out_col(child, attno as usize - 1, level.unwrap_or(lvl))
                    && !matches!(&*c.expr, Expr::Row(_))
                {
                    let paren = !matches!(&*c.expr, Expr::Var(_));
                    if paren {
                        buf.push('(');
                    }
                    buf.push_str(&self.deparse(&c.expr, c.ctx, c.lvl, prefix, false));
                    if paren {
                        buf.push(')');
                    }
                    return;
                }
                let refname = match &alias {
                    Some(a) => Some(a.clone()),
                    // (a scan initial pruning removed has no name:
                    // ExplainPreScanNode doesn't reach it)
                    None => self.names.get(&(lvl, varno)).cloned().or_else(|| {
                        (!self.pruned_rtis.contains(&(lvl, varno)))
                            .then(|| rte.and_then(|r| r.refname.clone()))
                            .flatten()
                    }),
                };
                let attname = match attno {
                    0 => None,
                    a if a < 0 => Some(
                        match a {
                            -1 => "ctid",
                            -2 => "xmin",
                            -3 => "cmin",
                            -4 => "xmax",
                            -5 => "cmax",
                            _ => "tableoid",
                        }
                        .to_string(),
                    ),
                    // past a subquery's named columns: the whole row the
                    // planner added (plan::wholerow)
                    a => match rte {
                        Some(r)
                            if a as usize > r.colnames.len()
                                && r.relid == 0
                                && r.ctename.is_none() =>
                        {
                            None
                        }
                        _ => Some(
                            rte.and_then(|r| r.colnames.get(a as usize - 1))
                                .cloned()
                                .unwrap_or_else(|| "?column?".into()),
                        ),
                    },
                };
                if let Some(r) = &refname
                    && (prefix || attname.is_none() || alias.is_some())
                {
                    buf.push_str(&quote(r));
                    buf.push('.');
                }
                match attname {
                    Some(a) => buf.push_str(&quote(&a)),
                    None => buf.push('*'),
                }
            }
        }
    }

    /// `get_agg_expr`.
    fn aggref(&self, buf: &mut String, a: &Aggref, ctx: &'a Plan, lvl: usize, prefix: bool) {
        self.aggref_opts(buf, a, ctx, lvl, prefix, None, "", false);
    }

    #[allow(clippy::too_many_arguments)]
    fn aggref_opts(
        &self,
        buf: &mut String,
        a: &Aggref,
        ctx: &'a Plan,
        lvl: usize,
        prefix: bool,
        funcname: Option<&str>,
        options: &str,
        is_json_objectagg: bool,
    ) {
        let fname = funcname.map_or_else(|| self.func_name(a.aggfnoid), str::to_string);
        let _ = write!(buf, "{fname}(");
        if !a.aggdistinct.is_empty() {
            buf.push_str("DISTINCT ");
        }
        if a.aggkind != b'n' {
            self.list(buf, &a.aggdirectargs, ctx, lvl, prefix);
            buf.push_str(") WITHIN GROUP (ORDER BY ");
            self.orderby(buf, &a.aggorder, &a.args, ctx, lvl, prefix);
        } else if a.aggstar {
            buf.push('*');
        } else {
            let nargs = a.args.iter().filter(|t| !t.resjunk).count();
            for (i, t) in a.args.iter().filter(|t| !t.resjunk).enumerate() {
                if i > 0 {
                    if is_json_objectagg {
                        if i > 1 {
                            break;
                        }
                        buf.push_str(" : ");
                    } else {
                        buf.push_str(", ");
                    }
                }
                if a.aggvariadic && i + 1 == nargs {
                    buf.push_str("VARIADIC ");
                }
                self.expr(buf, &t.expr, ctx, lvl, prefix, true);
            }
        }
        if !a.aggorder.is_empty() && a.aggkind == b'n' {
            buf.push_str(" ORDER BY ");
            self.orderby(buf, &a.aggorder, &a.args, ctx, lvl, prefix);
        }
        buf.push_str(options);
        buf.push(')');
        if let Some(f) = &a.aggfilter {
            buf.push_str(" FILTER (WHERE ");
            self.expr(buf, f, ctx, lvl, prefix, false);
            buf.push(')');
        }
    }

    /// `get_rule_orderby` (`force_colno` false).
    fn orderby(
        &self,
        buf: &mut String,
        list: &[SortGroupClause],
        tlist: &[TargetEntry],
        ctx: &'a Plan,
        lvl: usize,
        prefix: bool,
    ) {
        for (i, s) in list.iter().enumerate() {
            if i > 0 {
                buf.push_str(", ");
            }
            let Some(t) = tlist
                .iter()
                .find(|t| t.ressortgroupref == s.tle_sort_group_ref)
            else {
                continue;
            };
            let need = matches!(
                t.expr,
                Expr::Func(_) | Expr::Aggref(_) | Expr::WindowFunc(_)
            );
            if need {
                buf.push('(');
            }
            self.expr(buf, &t.expr, ctx, lvl, prefix, true);
            if need {
                buf.push(')');
            }
            // The type's default btree `<` and `>` (`lookup_type_cache`).
            let (lt, gt) = self
                .cat
                .default_opclass(t.expr.typ(), 403)
                .ok()
                .flatten()
                .and_then(|o| self.cat.opclass(o))
                .map_or((0, 0), |o| {
                    let get = |n| {
                        self.cat
                            .amop(o.opcfamily, o.opcintype, o.opcintype, n)
                            .map_or(0, |a| a.amopopr)
                    };
                    (get(1), get(5))
                });
            if s.sortop == lt {
                if s.nulls_first {
                    buf.push_str(" NULLS FIRST");
                }
            } else if s.sortop == gt {
                buf.push_str(" DESC");
                if !s.nulls_first {
                    buf.push_str(" NULLS LAST");
                }
            } else {
                let _ = write!(buf, " USING {}", self.opname(s.sortop));
                buf.push_str(if s.nulls_first {
                    " NULLS FIRST"
                } else {
                    " NULLS LAST"
                });
            }
        }
    }

    /// `get_json_constructor`.
    fn json_constructor(
        &self,
        buf: &mut String,
        c: &JsonConstructorExpr,
        ctx: &'a Plan,
        lvl: usize,
        prefix: bool,
    ) {
        use crate::jsondeparse as jd;
        let tn = self.type_name(c.returning.typid, c.returning.typmod);
        let opts = jd::ctor_options(c, &tn);
        if matches!(c.ctype, JsonCtorType::ObjectAgg | JsonCtorType::ArrayAgg) {
            let name = jd::ctor_name(c.ctype);
            let obj = c.ctype == JsonCtorType::ObjectAgg;
            // setrefs replaced the aggregate by a reference to the node computing it.
            let mut f = c.func.as_ref();
            let mut def = None;
            if let Some(Expr::Var(v)) = f {
                let mut d = self.resolve(v.varno, v.varattno, ctx, lvl);
                // Through pass-through columns (a Sort's) to the aggregate.
                while let Def::Expr(c) = &d
                    && let Expr::Var(v) = c.expr.as_ref()
                {
                    d = self.resolve(v.varno, v.varattno, c.ctx, c.lvl);
                }
                def = Some(d);
                f = None;
            }
            match (f, def) {
                (Some(Expr::Aggref(a)), _) => {
                    self.aggref_opts(buf, a, ctx, lvl, prefix, Some(name), &opts, obj)
                }
                (Some(Expr::WindowFunc(w)), _) => {
                    self.window_func_opts(buf, w, ctx, lvl, prefix, Some(name), &opts, obj)
                }
                (_, Some(Def::Aggref(a, ctx, lvl))) => {
                    self.aggref_opts(buf, a, ctx, lvl, prefix, Some(name), &opts, obj)
                }
                (_, Some(Def::Window(w, ctx, lvl))) => {
                    self.window_func_opts(buf, w, ctx, lvl, prefix, Some(name), &opts, obj)
                }
                _ => buf.push_str("(json aggregate)"),
            }
            return;
        }
        let _ = write!(buf, "{}(", jd::ctor_name(c.ctype));
        if c.ctype == JsonCtorType::ArrayQuery
            && let Some(f) = &c.func
        {
            self.expr(buf, f, ctx, lvl, prefix, true);
        }
        for (i, a) in c.args.iter().enumerate() {
            if i > 0 {
                buf.push_str(if c.ctype == JsonCtorType::Object && i % 2 == 1 {
                    " : "
                } else {
                    ", "
                });
            }
            self.expr(buf, a, ctx, lvl, prefix, true);
        }
        buf.push_str(&opts);
        buf.push(')');
    }

    /// `get_windowfunc_expr`.
    fn window_func(
        &self,
        buf: &mut String,
        w: &WindowFunc,
        ctx: &'a Plan,
        lvl: usize,
        prefix: bool,
    ) {
        self.window_func_opts(buf, w, ctx, lvl, prefix, None, "", false);
    }

    #[allow(clippy::too_many_arguments)]
    fn window_func_opts(
        &self,
        buf: &mut String,
        w: &WindowFunc,
        ctx: &'a Plan,
        lvl: usize,
        prefix: bool,
        funcname: Option<&str>,
        options: &str,
        is_json_objectagg: bool,
    ) {
        let fname = funcname.map_or_else(|| self.func_name(w.winfnoid), str::to_string);
        let _ = write!(buf, "{fname}(");
        let saved = self.win_args.replace(true);
        if w.winstar {
            buf.push('*');
        } else if is_json_objectagg {
            self.expr(buf, &w.args[0], ctx, lvl, prefix, true);
            buf.push_str(" : ");
            self.expr(buf, &w.args[1], ctx, lvl, prefix, true);
        } else {
            self.list(buf, &w.args, ctx, lvl, prefix);
        }
        buf.push_str(options);
        buf.push(')');
        if let Some(f) = &w.aggfilter {
            buf.push_str(" FILTER (WHERE ");
            self.expr(buf, f, ctx, lvl, prefix, false);
            buf.push(')');
        }
        self.win_args.set(saved);
        let _ = write!(buf, " OVER {}", quote(&self.window_name(w.winref)));
    }

    /// `get_func_sql_syntax` (the same forms as ruleutils/query.rs; no pretty parens).
    fn func_sql_syntax(
        &self,
        buf: &mut String,
        f: &FuncExpr,
        ctx: &'a Plan,
        lvl: usize,
        prefix: bool,
    ) -> bool {
        let Some(p) = self.cat.proc(f.funcid) else {
            return false;
        };
        let a = &f.args;
        let n = a.len();
        let const_text = |x: &Expr| match x {
            Expr::Const(Const { value: Some(d), .. }) => {
                Some(String::from_utf8_lossy(d.as_bytes()).into_owned())
            }
            _ => None,
        };
        let sub = |buf: &mut String, i: usize| self.expr(buf, &a[i], ctx, lvl, prefix, false);
        match (p.proname.as_str(), n) {
            ("timezone", 2) => {
                buf.push('(');
                sub(buf, 1);
                buf.push_str(" AT TIME ZONE ");
                sub(buf, 0);
                buf.push(')');
            }
            ("timezone", 1) => {
                buf.push('(');
                sub(buf, 0);
                buf.push_str(" AT LOCAL)");
            }
            ("overlaps", 4) => {
                buf.push_str("((");
                sub(buf, 0);
                buf.push_str(", ");
                sub(buf, 1);
                buf.push_str(") OVERLAPS (");
                sub(buf, 2);
                buf.push_str(", ");
                sub(buf, 3);
                buf.push_str("))");
            }
            ("extract", 2) if const_text(&a[0]).is_some() => {
                let _ = write!(buf, "EXTRACT({} FROM ", quote(&const_text(&a[0]).unwrap()));
                sub(buf, 1);
                buf.push(')');
            }
            ("system_user", 0) => buf.push_str("SYSTEM_USER"),
            ("pg_collation_for", 1) => {
                buf.push_str("COLLATION FOR (");
                sub(buf, 0);
                buf.push(')');
            }
            ("overlay", 3 | 4) => {
                buf.push_str("OVERLAY(");
                sub(buf, 0);
                buf.push_str(" PLACING ");
                sub(buf, 1);
                buf.push_str(" FROM ");
                sub(buf, 2);
                if n == 4 {
                    buf.push_str(" FOR ");
                    sub(buf, 3);
                }
                buf.push(')');
            }
            ("position", 2) => {
                buf.push_str("POSITION((");
                sub(buf, 1);
                buf.push_str(") IN (");
                sub(buf, 0);
                buf.push_str("))");
            }
            ("substring", 2 | 3) if !(n == 3 && a[1].typ() == types::typoid::TEXT) => {
                buf.push_str("SUBSTRING(");
                sub(buf, 0);
                buf.push_str(" FROM ");
                sub(buf, 1);
                if n == 3 {
                    buf.push_str(" FOR ");
                    sub(buf, 2);
                }
                buf.push(')');
            }
            (k @ ("btrim" | "ltrim" | "rtrim"), 1 | 2) => {
                buf.push_str(match k {
                    "btrim" => "TRIM(BOTH",
                    "ltrim" => "TRIM(LEADING",
                    _ => "TRIM(TRAILING",
                });
                if n == 2 {
                    buf.push(' ');
                    sub(buf, 1);
                }
                buf.push_str(" FROM ");
                sub(buf, 0);
                buf.push(')');
            }
            _ => return false,
        }
        true
    }

    fn opname(&self, opno: storage::Oid) -> String {
        self.cat
            .oper(opno)
            .map_or_else(|| "???".into(), |o| o.oprname.clone())
    }

    /// `get_rule_expr`.
    fn expr(
        &self,
        buf: &mut String,
        e: &Expr,
        ctx: &'a Plan,
        lvl: usize,
        prefix: bool,
        showimplicit: bool,
    ) {
        // an index-only scan's INDEX_VAR over an index expression
        if self.index_exprs.borrow().contains(&(e as *const Expr)) {
            if let Expr::Relabel(_) = e
                && let v @ Expr::Var(_) = crate::plan::cost::strip(e)
            {
                return self.expr_node(buf, v, ctx, lvl, prefix, showimplicit);
            }
            buf.push('(');
            self.expr_node(buf, e, ctx, lvl, prefix, showimplicit);
            buf.push(')');
        } else {
            self.expr_node(buf, e, ctx, lvl, prefix, showimplicit);
        }
    }

    fn expr_node(
        &self,
        buf: &mut String,
        e: &Expr,
        ctx: &'a Plan,
        lvl: usize,
        prefix: bool,
        showimplicit: bool,
    ) {
        errors::check_stack_depth_unwind();
        match e {
            Expr::Var(v) => self.var(buf, v, ctx, lvl, prefix),
            Expr::Const(c) => self.constant(buf, c, 0),
            Expr::Param(p) => {
                if p.paramkind == ParamKind::Exec
                    && let Some(s) = self.params.borrow().get(&p.paramid)
                {
                    buf.push_str(s);
                } else {
                    let _ = write!(buf, "${}", p.paramid);
                }
            }
            Expr::Aggref(a) => self.aggref(buf, a, ctx, lvl, prefix),
            Expr::GroupingFunc(g) => {
                buf.push_str("GROUPING(");
                self.list(buf, &g.args, ctx, lvl, prefix);
                buf.push(')');
            }
            Expr::WindowFunc(w) => self.window_func(buf, w, ctx, lvl, prefix),
            Expr::Func(f) => match f.funcformat {
                CoercionForm::ImplicitCast if !showimplicit => {
                    self.expr(buf, &f.args[0], ctx, lvl, prefix, false)
                }
                CoercionForm::ExplicitCast | CoercionForm::ImplicitCast => {
                    let typmod = e.typmod();
                    self.coercion(buf, &f.args[0], f.funcresulttype, typmod, ctx, lvl, prefix)
                }
                CoercionForm::SqlSyntax if self.func_sql_syntax(buf, f, ctx, lvl, prefix) => {}
                _ => {
                    let _ = write!(buf, "{}(", self.func_name(f.funcid));
                    if f.funcvariadic {
                        let (last, rest) = f.args.split_last().expect("variadic arg");
                        self.list(buf, rest, ctx, lvl, prefix);
                        if !rest.is_empty() {
                            buf.push_str(", ");
                        }
                        buf.push_str("VARIADIC ");
                        self.expr(buf, last, ctx, lvl, prefix, true);
                    } else {
                        self.list(buf, &f.args, ctx, lvl, prefix);
                    }
                    buf.push(')');
                }
            },
            Expr::NamedArg(n) => {
                let _ = write!(buf, "{} => ", quote(&n.name));
                self.expr(buf, &n.arg, ctx, lvl, prefix, showimplicit);
            }
            Expr::Op(o) => match o.kind {
                OpKind::Op => {
                    buf.push('(');
                    if let [a, b] = o.args.as_slice() {
                        self.expr(buf, a, ctx, lvl, prefix, true);
                        let _ = write!(buf, " {} ", self.opname(o.opno));
                        self.expr(buf, b, ctx, lvl, prefix, true);
                    } else {
                        let _ = write!(buf, "{} ", self.opname(o.opno));
                        self.expr(buf, &o.args[0], ctx, lvl, prefix, true);
                    }
                    buf.push(')');
                }
                OpKind::Distinct => {
                    buf.push('(');
                    self.expr(buf, &o.args[0], ctx, lvl, prefix, true);
                    buf.push_str(" IS DISTINCT FROM ");
                    self.expr(buf, &o.args[1], ctx, lvl, prefix, true);
                    buf.push(')');
                }
                OpKind::NullIf => {
                    buf.push_str("NULLIF(");
                    self.list(buf, &o.args, ctx, lvl, prefix);
                    buf.push(')');
                }
            },
            Expr::ScalarArrayOp(s) => {
                buf.push('(');
                self.expr(buf, &s.args[0], ctx, lvl, prefix, true);
                let _ = write!(
                    buf,
                    " {} {} (",
                    self.opname(s.opno),
                    if s.use_or { "ANY" } else { "ALL" }
                );
                self.expr(buf, &s.args[1], ctx, lvl, prefix, true);
                buf.push_str("))");
            }
            Expr::Bool(b) => {
                buf.push('(');
                if b.boolop == BoolExprType::Not {
                    buf.push_str("NOT ");
                    self.expr(buf, &b.args[0], ctx, lvl, prefix, false);
                } else {
                    let sep = if b.boolop == BoolExprType::And {
                        " AND "
                    } else {
                        " OR "
                    };
                    for (i, a) in b.args.iter().enumerate() {
                        if i > 0 {
                            buf.push_str(sep);
                        }
                        self.expr(buf, a, ctx, lvl, prefix, false);
                    }
                }
                buf.push(')');
            }
            Expr::Relabel(r) => {
                if r.relabelformat == CoercionForm::ImplicitCast && !showimplicit {
                    self.expr(buf, &r.arg, ctx, lvl, prefix, false);
                } else {
                    self.coercion(buf, &r.arg, r.resulttype, r.resulttypmod, ctx, lvl, prefix);
                }
            }
            // `old.*` / `new.*`
            Expr::Returning(r)
                if let Expr::Row(row) = &r.retexpr
                    && let Some(Expr::Var(v)) = row.args.first()
                    && v.varreturningtype != ReturningType::Default =>
            {
                let v = Var {
                    varattno: 0,
                    ..v.clone()
                };
                self.var(buf, &v, ctx, lvl, prefix);
            }
            Expr::Returning(r) => self.expr(buf, &r.retexpr, ctx, lvl, prefix, showimplicit),
            Expr::Collate(c) => {
                buf.push('(');
                self.expr(buf, &c.arg, ctx, lvl, prefix, showimplicit);
                let _ = write!(buf, " COLLATE {}", self.collation_name(c.coll_oid));
                buf.push(')');
            }
            Expr::CoerceViaIO(c) => {
                if c.coerceformat == CoercionForm::ImplicitCast && !showimplicit {
                    self.expr(buf, &c.arg, ctx, lvl, prefix, false);
                } else {
                    self.coercion(buf, &c.arg, c.resulttype, -1, ctx, lvl, prefix);
                }
            }
            Expr::ConvertRowtype(c) => {
                if c.convertformat == CoercionForm::ImplicitCast && !showimplicit {
                    self.expr(buf, &c.arg, ctx, lvl, prefix, false);
                } else {
                    self.coercion(buf, &c.arg, c.resulttype, -1, ctx, lvl, prefix);
                }
            }
            // matches ruleutils.c get_rule_expr T_ArrayCoerceExpr
            Expr::ArrayCoerce(c) => {
                if c.coerceformat == CoercionForm::ImplicitCast && !showimplicit {
                    self.expr(buf, &c.arg, ctx, lvl, prefix, false);
                } else {
                    self.coercion(buf, &c.arg, c.resulttype, c.resulttypmod, ctx, lvl, prefix);
                }
            }
            Expr::CoerceToDomain(c) => {
                if c.coercionformat == CoercionForm::ImplicitCast && !showimplicit {
                    self.expr(buf, &c.arg, ctx, lvl, prefix, false);
                } else {
                    self.coercion(buf, &c.arg, c.resulttype, c.resulttypmod, ctx, lvl, prefix);
                }
            }
            Expr::Case(c) => {
                buf.push_str("CASE");
                if let Some(a) = &c.arg {
                    buf.push(' ');
                    self.expr(buf, a, ctx, lvl, prefix, true);
                }
                for w in &c.args {
                    let mut test = &w.expr;
                    if c.arg.is_some()
                        && let Expr::Op(o) = test
                        && o.args.len() == 2
                        && matches!(strip_implicit(&o.args[0]), Expr::CaseTest(_))
                    {
                        test = &o.args[1];
                    }
                    buf.push_str(" WHEN ");
                    self.expr(buf, test, ctx, lvl, prefix, false);
                    buf.push_str(" THEN ");
                    self.expr(buf, &w.result, ctx, lvl, prefix, true);
                }
                buf.push_str(" ELSE ");
                self.expr(buf, &c.defresult, ctx, lvl, prefix, true);
                buf.push_str(" END");
            }
            Expr::CaseTest(_) => buf.push_str("CASE_TEST_EXPR"),
            Expr::Coalesce(c) => {
                buf.push_str("COALESCE(");
                self.list(buf, &c.args, ctx, lvl, prefix);
                buf.push(')');
            }
            Expr::MinMax(m) => {
                buf.push_str(if m.op == MinMaxOp::IsGreatest {
                    "GREATEST("
                } else {
                    "LEAST("
                });
                self.list(buf, &m.args, ctx, lvl, prefix);
                buf.push(')');
            }
            Expr::Array(a) => {
                buf.push_str("ARRAY[");
                self.list(buf, &a.elements, ctx, lvl, prefix);
                buf.push(']');
                if a.elements.is_empty() {
                    let _ = write!(buf, "::{}", self.type_name(a.array_typeid, -1));
                }
            }
            // ruleutils.c T_FieldStore: only the new values
            Expr::FieldStore(f) => {
                let many = f.newvals.len() != 1;
                if many {
                    buf.push_str("ROW(");
                }
                self.list(buf, &f.newvals, ctx, lvl, prefix);
                if many {
                    buf.push(')');
                }
            }
            // `t.*` (the analyzer makes a whole-row Var a typed ROW of its columns)
            Expr::Row(r) if let Some(v) = self.whole_row_var(r, ctx, lvl) => {
                // (implicit: shown as a cast only where showimplicit)
                let child = showimplicit && self.converted_row(r, &v, ctx, lvl);
                if child {
                    buf.push('(');
                }
                self.var(buf, &v, ctx, lvl, prefix);
                if child {
                    let _ = write!(buf, ")::{}", self.type_name(r.row_typeid, -1));
                }
            }
            Expr::Row(r) => {
                buf.push_str("ROW(");
                self.list(buf, &r.args, ctx, lvl, prefix);
                buf.push(')');
                if r.row_format == CoercionForm::ExplicitCast && r.row_typeid != 2249 {
                    let _ = write!(buf, "::{}", self.type_name(r.row_typeid, -1));
                }
            }
            Expr::FieldSelect(f) => {
                let parens = !matches!(f.arg, Expr::SubscriptingRef(_) | Expr::FieldSelect(_));
                if parens {
                    buf.push('(');
                }
                self.expr(buf, &f.arg, ctx, lvl, prefix, showimplicit);
                if parens {
                    buf.push(')');
                }
                // (get_name_for_var_field's dummy name when nothing resolves)
                let name = self.field_name(&f.arg, f.fieldnum as usize, ctx, lvl);
                let name = name.unwrap_or_else(|| format!("f{}", f.fieldnum));
                let _ = write!(buf, ".{}", quote(&name));
            }
            Expr::RowCompare(r) => {
                buf.push_str("(ROW(");
                self.list(buf, &r.largs, ctx, lvl, prefix);
                let _ = write!(buf, ") {} ROW(", self.opname(r.opnos[0]));
                self.list(buf, &r.rargs, ctx, lvl, prefix);
                buf.push_str("))");
            }
            Expr::SubscriptingRef(s) => {
                // an inner assignment level: just the value
                if let (Expr::CaseTest(_), Some(v)) = (&s.refexpr, &s.refassgnexpr) {
                    self.expr(buf, v, ctx, lvl, prefix, showimplicit);
                    return;
                }
                let simple = matches!(s.refexpr, Expr::Var(_) | Expr::FieldSelect(_));
                if !simple {
                    buf.push('(');
                }
                self.expr(buf, &s.refexpr, ctx, lvl, prefix, showimplicit);
                if !simple {
                    buf.push(')');
                }
                if s.refassgnexpr.is_some() {
                    let v = self.process_indirection(buf, e, ctx, lvl, prefix);
                    buf.push_str(" := ");
                    self.expr(buf, v, ctx, lvl, prefix, showimplicit);
                } else {
                    self.subscripts(buf, s, ctx, lvl, prefix);
                }
            }
            Expr::NullTest(n) => {
                buf.push('(');
                self.expr(buf, &n.arg, ctx, lvl, prefix, true);
                // ruleutils.c T_NullTest: a scalar test of a composite
                let t = n.arg.typ();
                let rowtype = t == 2249
                    || (self.cat.typ(self.cat.base_type(t))).is_some_and(|t| t.typrelid != 0);
                buf.push_str(match (n.nulltesttype, n.argisrow || !rowtype) {
                    (NullTestType::IsNull, true) => " IS NULL",
                    (NullTestType::IsNotNull, true) => " IS NOT NULL",
                    (NullTestType::IsNull, false) => " IS NOT DISTINCT FROM NULL",
                    (NullTestType::IsNotNull, false) => " IS DISTINCT FROM NULL",
                });
                buf.push(')');
            }
            Expr::BooleanTest(b) => {
                buf.push('(');
                self.expr(buf, &b.arg, ctx, lvl, prefix, false);
                buf.push_str(match b.booltesttype {
                    BoolTestType::IsTrue => " IS TRUE",
                    BoolTestType::IsNotTrue => " IS NOT TRUE",
                    BoolTestType::IsFalse => " IS FALSE",
                    BoolTestType::IsNotFalse => " IS NOT FALSE",
                    BoolTestType::IsUnknown => " IS UNKNOWN",
                    BoolTestType::IsNotUnknown => " IS NOT UNKNOWN",
                });
                buf.push(')');
            }
            Expr::CoerceToDomainValue(_) => buf.push_str("VALUE"),
            Expr::SqlValueFunction(s) => {
                use parser::ast::SqlValueFunctionOp as S;
                let m = s.typmod;
                let _ = match s.op {
                    S::CurrentDate => write!(buf, "CURRENT_DATE"),
                    S::CurrentTime => write!(buf, "CURRENT_TIME"),
                    S::CurrentTimeN => write!(buf, "CURRENT_TIME({m})"),
                    S::CurrentTimestamp => write!(buf, "CURRENT_TIMESTAMP"),
                    S::CurrentTimestampN => write!(buf, "CURRENT_TIMESTAMP({m})"),
                    S::Localtime => write!(buf, "LOCALTIME"),
                    S::LocaltimeN => write!(buf, "LOCALTIME({m})"),
                    S::Localtimestamp => write!(buf, "LOCALTIMESTAMP"),
                    S::LocaltimestampN => write!(buf, "LOCALTIMESTAMP({m})"),
                    S::CurrentRole => write!(buf, "CURRENT_ROLE"),
                    S::CurrentUser => write!(buf, "CURRENT_USER"),
                    S::User => write!(buf, "USER"),
                    S::SessionUser => write!(buf, "SESSION_USER"),
                    S::CurrentCatalog => write!(buf, "CURRENT_CATALOG"),
                    _ => write!(buf, "CURRENT_SCHEMA"),
                };
            }
            Expr::NextValue(n) => {
                let _ = write!(buf, "nextval({})", n.seqid);
            }
            Expr::SubLink(_) => buf.push_str("(SubLink)"),
            Expr::MergeSupportFunc(_) => buf.push_str("MERGE_ACTION()"),
            Expr::CurrentOf(c) if c.cursor_param > 0 => {
                buf.push_str(&format!("CURRENT OF ${}", c.cursor_param));
            }
            Expr::CurrentOf(c) => {
                buf.push_str("CURRENT OF ");
                buf.push_str(&quote(&c.cursor_name));
            }
            Expr::JsonValueExpr(j) => {
                self.expr(buf, &j.raw_expr, ctx, lvl, prefix, false);
                buf.push_str(&crate::jsondeparse::format(&j.format));
            }
            Expr::JsonConstructor(c) => self.json_constructor(buf, c, ctx, lvl, prefix),
            Expr::JsonExpr(j) => {
                use crate::jsondeparse as jd;
                use parser::ast::{JsonBehaviorType as B, JsonExprOp as Op};
                buf.push_str(jd::op_name(j.op));
                self.expr(buf, &j.formatted_expr, ctx, lvl, prefix, showimplicit);
                buf.push_str(", ");
                match &j.path_spec {
                    Expr::Const(c) => self.constant(buf, c, -1),
                    e => self.expr(buf, e, ctx, lvl, prefix, showimplicit),
                }
                if !j.passing_values.is_empty() {
                    buf.push_str(" PASSING ");
                    for (i, (n, v)) in j.passing_names.iter().zip(&j.passing_values).enumerate() {
                        if i > 0 {
                            buf.push_str(", ");
                        }
                        self.expr(buf, v, ctx, lvl, prefix, showimplicit);
                        let _ = write!(buf, " AS {}", quote(n));
                    }
                }
                if j.op != Op::Exists || j.returning.typid != types::typoid::BOOL {
                    let tn = self.type_name(j.returning.typid, j.returning.typmod);
                    buf.push_str(&jd::returning(&j.returning, &tn, j.op == Op::Query));
                }
                buf.push_str(&jd::expr_options(j));
                let default = if j.op != Op::Exists {
                    B::Null
                } else {
                    B::False
                };
                for (b, on) in [(&j.on_empty, "EMPTY"), (&j.on_error, "ERROR")] {
                    if let Some(b) = b
                        && b.btype != default
                    {
                        buf.push_str(jd::behavior_name(b.btype));
                        if b.btype == B::Default
                            && let Some(e) = &b.expr
                        {
                            self.expr(buf, e, ctx, lvl, prefix, false);
                        }
                        let _ = write!(buf, " ON {on}");
                    }
                }
                buf.push(')');
            }
            Expr::JsonIsPredicate(p) => {
                buf.push('(');
                self.expr(buf, &p.expr, ctx, lvl, prefix, true);
                buf.push_str(&crate::jsondeparse::is_json_suffix(
                    p.item_type,
                    p.unique_keys,
                ));
                buf.push(')');
            }
            Expr::XmlExpr(x) => {
                let t = self.type_name(x.typ, x.typmod);
                crate::ruleutils::deparse_xml_expr(buf, x, false, &t, &mut |buf, a, how| {
                    let show = matches!(how, crate::ruleutils::XmlArg::Expr(true));
                    self.expr(buf, a, ctx, lvl, prefix, show)
                });
            }
            Expr::SubPlan(sp) => self.subplan_ref(buf, sp, ctx, lvl, prefix),
        }
    }

    /// `get_json_behavior`.
    fn json_behavior(
        &self,
        buf: &mut String,
        b: &JsonBehavior,
        on: &str,
        ctx: &'a Plan,
        lvl: usize,
        prefix: bool,
    ) {
        buf.push_str(crate::jsondeparse::behavior_name(b.btype));
        if b.btype == parser::ast::JsonBehaviorType::Default
            && let Some(e) = &b.expr
        {
            self.expr(buf, e, ctx, lvl, prefix, false);
        }
        let _ = write!(buf, " ON {on}");
    }

    /// `get_json_table` (no pretty-printing).
    pub(super) fn json_table(
        &self,
        buf: &mut String,
        tf: &'a TableFunc,
        ctx: &'a Plan,
        lvl: usize,
    ) {
        use parser::ast::JsonBehaviorType as B;
        let prefix = self.opts.verbose;
        if let TableFuncPlan::Xml(x) = &tf.plan {
            return self.xmltable(buf, tf, x, ctx, lvl);
        }
        let Expr::JsonExpr(j) = &tf.docexpr else {
            return;
        };
        let TableFuncPlan::Json(JsonTablePlan::PathScan(root)) = &tf.plan else {
            return;
        };
        buf.push_str("JSON_TABLE(");
        self.expr(buf, &j.formatted_expr, ctx, lvl, prefix, true);
        buf.push_str(", ");
        self.constant(buf, &root.path, -1);
        let _ = write!(buf, " AS {}", quote(&root.name));
        if !j.passing_values.is_empty() {
            buf.push_str(" PASSING ");
            for (i, (n, v)) in j.passing_names.iter().zip(&j.passing_values).enumerate() {
                if i > 0 {
                    buf.push_str(", ");
                }
                self.expr(buf, v, ctx, lvl, prefix, false);
                let _ = write!(buf, " AS {}", quote(n));
            }
        }
        self.json_table_columns(buf, tf, root, ctx, lvl);
        if let Some(b) = &j.on_error
            && b.btype != B::EmptyArray
        {
            self.json_behavior(buf, b, "ERROR", ctx, lvl, prefix);
        }
        buf.push(')');
    }

    /// `get_xmltable` (showimplicit off, as show_expression deparses it).
    fn xmltable(
        &self,
        buf: &mut String,
        tf: &'a TableFunc,
        x: &'a XmlTable,
        ctx: &'a Plan,
        lvl: usize,
    ) {
        let prefix = self.opts.verbose;
        buf.push_str("XMLTABLE(");
        if !x.ns_uris.is_empty() {
            buf.push_str("XMLNAMESPACES (");
            for (i, (e, n)) in x.ns_uris.iter().zip(&x.ns_names).enumerate() {
                if i > 0 {
                    buf.push_str(", ");
                }
                match n {
                    Some(n) => {
                        self.expr(buf, e, ctx, lvl, prefix, false);
                        let _ = write!(buf, " AS {}", quote(n));
                    }
                    None => {
                        buf.push_str("DEFAULT ");
                        self.expr(buf, e, ctx, lvl, prefix, false);
                    }
                }
            }
            buf.push_str("), ");
        }
        buf.push('(');
        self.expr(buf, &x.rowexpr, ctx, lvl, prefix, false);
        buf.push_str(") PASSING (");
        self.expr(buf, &tf.docexpr, ctx, lvl, prefix, false);
        buf.push(')');
        if !x.colexprs.is_empty() {
            buf.push_str(" COLUMNS ");
            for i in 0..tf.colnames.len() {
                if i > 0 {
                    buf.push_str(", ");
                }
                let name = quote(&tf.colnames[i]);
                if i as i32 == x.ordinalitycol {
                    let _ = write!(buf, "{name} FOR ORDINALITY");
                    continue;
                }
                let tn = self.type_name(tf.coltypes[i], tf.coltypmods[i]);
                let _ = write!(buf, "{name} {tn}");
                if let Some(d) = &x.coldefexprs[i] {
                    buf.push_str(" DEFAULT (");
                    self.expr(buf, d, ctx, lvl, prefix, false);
                    buf.push(')');
                }
                if let Some(p) = &x.colexprs[i] {
                    buf.push_str(" PATH (");
                    self.expr(buf, p, ctx, lvl, prefix, false);
                    buf.push(')');
                }
                if x.notnulls[i] {
                    buf.push_str(" NOT NULL");
                }
            }
        }
        buf.push(')');
    }

    fn json_table_columns(
        &self,
        buf: &mut String,
        tf: &'a TableFunc,
        scan: &'a JsonTablePathScan,
        ctx: &'a Plan,
        lvl: usize,
    ) {
        use parser::ast::{JsonBehaviorType as B, JsonExprOp as Op, JsonFormatType as Ft};
        let prefix = self.opts.verbose;
        buf.push_str(" COLUMNS (");
        for colnum in 0..tf.colnames.len() as i32 {
            if scan.col_min < 0 || colnum < scan.col_min {
                continue;
            }
            if colnum > scan.col_max {
                break;
            }
            if colnum > scan.col_min {
                buf.push_str(", ");
            }
            let i = colnum as usize;
            let name = quote(&tf.colnames[i]);
            let Some(Expr::JsonExpr(c)) = tf.colvalexprs[i].as_ref() else {
                let _ = write!(buf, "{name} FOR ORDINALITY");
                continue;
            };
            let _ = write!(
                buf,
                "{name} {}",
                self.type_name(tf.coltypes[i], tf.coltypmods[i])
            );
            let default = if c.op == Op::Exists {
                buf.push_str(" EXISTS");
                B::False
            } else {
                if c.op == Op::Query
                    && self
                        .cat
                        .typ(tf.coltypes[i])
                        .is_some_and(|t| t.typcategory == b'S')
                {
                    buf.push_str(if c.format.format_type == Ft::Jsonb {
                        " FORMAT JSONB"
                    } else {
                        " FORMAT JSON"
                    });
                }
                B::Null
            };
            buf.push_str(" PATH ");
            match &c.path_spec {
                Expr::Const(k) => self.constant(buf, k, -1),
                e => self.expr(buf, e, ctx, lvl, prefix, true),
            }
            buf.push_str(&crate::jsondeparse::expr_options(c));
            if let Some(b) = &c.on_empty
                && b.btype != default
            {
                self.json_behavior(buf, b, "EMPTY", ctx, lvl, prefix);
            }
            if let Some(b) = &c.on_error
                && b.btype != default
            {
                self.json_behavior(buf, b, "ERROR", ctx, lvl, prefix);
            }
        }
        if let Some(child) = &scan.child {
            self.json_table_nested(buf, tf, child, scan.col_min >= 0, ctx, lvl);
        }
        buf.push(')');
    }

    fn json_table_nested(
        &self,
        buf: &mut String,
        tf: &'a TableFunc,
        plan: &'a JsonTablePlan,
        needcomma: bool,
        ctx: &'a Plan,
        lvl: usize,
    ) {
        match plan {
            JsonTablePlan::PathScan(scan) => {
                if needcomma {
                    buf.push(',');
                }
                buf.push_str(" NESTED PATH ");
                self.constant(buf, &scan.path, -1);
                let _ = write!(buf, " AS {}", quote(&scan.name));
                self.json_table_columns(buf, tf, scan, ctx, lvl);
            }
            JsonTablePlan::SiblingJoin(l, r) => {
                self.json_table_nested(buf, tf, l, needcomma, ctx, lvl);
                self.json_table_nested(buf, tf, r, true, ctx, lvl);
            }
        }
    }

    /// The SubPlan case of `get_rule_expr`, or the Param an InitPlan's
    /// result becomes.
    fn subplan_ref(&self, buf: &mut String, sp: &SubPlan, ctx: &'a Plan, lvl: usize, prefix: bool) {
        let init = super::is_init_plan(sp);
        if sp.sub_link_type == SubLinkType::MultiExpr {
            let kind = if init { "InitPlan" } else { "SubPlan" };
            match (sp.out_col, init) {
                (0, true) => buf.push_str("NULL::record"),
                (0, false) => {
                    let _ = write!(buf, "(rescan SubPlan {})", sp.plan_name);
                }
                (c, _) => {
                    let _ = write!(buf, "({kind} {}).col{c}", sp.plan_name);
                }
            }
            return;
        }
        if init && sp.testexpr.is_none() {
            let _ = write!(buf, "(InitPlan {}).col1", sp.plan_name);
            return;
        }
        if init {
            self.expr(
                buf,
                sp.testexpr.as_ref().expect("testexpr"),
                ctx,
                lvl,
                prefix,
                false,
            );
            return;
        }
        buf.push_str(match sp.sub_link_type {
            SubLinkType::Exists => "EXISTS(",
            SubLinkType::All => "(ALL ",
            SubLinkType::Any => "(ANY ",
            SubLinkType::Array => "ARRAY(",
            _ => "(",
        });
        match &sp.testexpr {
            Some(t) => self.expr(buf, t, ctx, lvl, prefix, false),
            None => {
                let _ = write!(buf, "SubPlan {}", sp.plan_name);
            }
        }
        buf.push(')');
    }
}

fn strip_implicit(e: &Expr) -> &Expr {
    match e {
        Expr::Relabel(r) if r.relabelformat == CoercionForm::ImplicitCast => strip_implicit(&r.arg),
        Expr::CoerceViaIO(c) if c.coerceformat == CoercionForm::ImplicitCast => {
            strip_implicit(&c.arg)
        }
        Expr::Func(f) if f.funcformat == CoercionForm::ImplicitCast => strip_implicit(&f.args[0]),
        _ => e,
    }
}
