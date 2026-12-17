//! UNION / INTERSECT / EXCEPT: `transformSetOperationStmt` and
//! `transformSetOperationTree` (src/backend/parser/analyze.c).

use super::{NsItem, ParseState};
use crate::exec::typeio::oid::UNKNOWN;
use crate::nodes::*;
use errors::{Result, error, sqlstate};
use parser::ast::{self, SetOperation};

/// One output column of a set operation child: the expression (a leaf's
/// target entry, or a stand-in carrying a nested operation's type, typmod,
/// collation and location) and, for a leaf, where its target entry is.
struct Col {
    expr: Expr,
    leaf: Option<(usize, usize)>,
}

/// `LCS_asString`.
pub(crate) fn lcs_as_string(s: ast::LockClauseStrength) -> &'static str {
    use ast::LockClauseStrength::*;
    match s {
        None => "FOR some",
        ForKeyShare => "FOR KEY SHARE",
        ForShare => "FOR SHARE",
        ForNoKeyUpdate => "FOR NO KEY UPDATE",
        ForUpdate => "FOR UPDATE",
    }
}

/// FOR UPDATE and friends can't go with set operations.
fn locking_not_allowed(l: &[ast::LockingClause]) -> Result<()> {
    let Some(c) = l.first() else {
        return Ok(());
    };
    let s = lcs_as_string(c.strength);
    Err(error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "%s is not allowed with UNION/INTERSECT/EXCEPT", s
    ))
}

/// `transformSetOperationStmt`.
pub(super) fn transform_set_operation_stmt(
    mut ps: ParseState,
    stmt: &ast::SelectStmt,
) -> Result<Query> {
    let cx = ps.cx;
    let mut q = super::empty_query(CmdType::Select);
    locking_not_allowed(&stmt.locking_clause)?;
    if let Some(w) = &stmt.with_clause {
        ps.transform_with_clause(w)?;
    }
    // matches src/backend/parser/analyze.c transformSetOperationStmt
    if let Some(i) = crate::tablecmds::leftmost_into(stmt) {
        let e = error!(
            sqlstate::SYNTAX_ERROR,
            "SELECT ... INTO is not allowed here"
        );
        return Err(cx.pos(e, i.rel.location));
    }
    // The top node: ORDER BY, LIMIT and WITH belong to the whole query.
    // (not a clone of `stmt` without them: a chain of 100000 UNIONs is
    // as deep a tree, and cloning it overflowed the stack)
    let (tree, _) = ps.transform_set_operation_tree(stmt, true)?;
    let SetOpChild::Op(op) = tree else {
        unreachable!("set operation tree without an operation")
    };
    let mut node = &op.larg;
    let leftmost = loop {
        match node {
            SetOpChild::Leaf(rti) => break *rti,
            SetOpChild::Op(o) => node = &o.larg,
        }
    };
    let RteKind::Subquery(lq) = &ps.rtable[leftmost - 1].kind else {
        unreachable!()
    };
    let mut names = Vec::new();
    let mut vars = Vec::new();
    for (i, lte) in lq.target_list.iter().filter(|t| !t.resjunk).enumerate() {
        let mut v = super::var(
            leftmost,
            lte.resno,
            op.col_types[i],
            op.col_typmods[i],
            op.col_collations[i],
        );
        if let Expr::Var(v) = &mut v {
            v.location = Loc(lte.expr.location());
        }
        names.push(lte.resname.clone().unwrap_or_default());
        q.target_list.push(TargetEntry {
            expr: v.clone(),
            resno: i as i16 + 1,
            resname: lte.resname.clone(),
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: false,
        });
        vars.push(v);
    }
    // ORDER BY sees the output columns by name (through a join-like
    // entry that is removed again), but may only name or number them.
    let sv_rtable = ps.rtable.len();
    let jrti = ps.add_rte(RangeTblEntry {
        kind: RteKind::Join {
            jointype: ast::JoinType::Inner,
            aliasvars: vars.clone(),
        },
        alias: None,
        eref: Alias {
            aliasname: "unnamed_join".into(),
            colnames: names.clone().into(),
        },
        security_barrier: false,
        security_quals: Vec::new(),
        perm: None,
        tablesample: None,
    });
    let sv_namespace = std::mem::replace(
        &mut ps.namespace,
        vec![NsItem {
            rtindex: jrti,
            names: Alias {
                aliasname: "unnamed_join".into(),
                colnames: names.into(),
            }
            .into(),
            columns: std::rc::Rc::new(vars.into_iter().map(Some).collect()),
            rel_visible: false,
            cols_visible: true,
            lateral_only: false,
            lateral_ok: true,
            returning: Default::default(),
            dontexpand: 0,
        }],
    );
    let tllen = q.target_list.len();
    let sort = ps.transform_sort_clause(&stmt.sort_clause, &mut q.target_list, false);
    ps.namespace = sv_namespace;
    ps.rtable.truncate(sv_rtable);
    q.sort_clause = sort?;
    if q.target_list.len() != tllen {
        return Err(ps.pos(
            error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "invalid UNION/INTERSECT/EXCEPT ORDER BY clause"
            )
            .detail(
                "Only result column names can be used, not expressions or functions.",
                vec![],
            )
            .hint(
                "Add the expression/function to every SELECT, or move the UNION into a FROM clause.",
                vec![],
            ),
            q.target_list[tllen].expr.location(),
        ));
    }
    ps.transform_limits(stmt, &mut q)?;
    q.set_operations = Some(op);
    q.has_aggs = ps.has_aggs.get();
    q.cte_list = ps.take_cte_list();
    q.lateral = ps.lateral;
    q.rtable = ps.rtable;
    q.jointree = FromExpr {
        fromlist: ps.joinlist,
        quals: None,
    };
    super::collate::try_assign_query_collations(cx, &mut q)?;
    Ok(q)
}

impl ParseState<'_> {
    /// `transformSetOperationTree`: a leaf becomes a subquery range table
    /// entry; an operation gets its column types. Returns the node and its
    /// output columns.
    fn transform_set_operation_tree(
        &mut self,
        stmt: &ast::SelectStmt,
        top: bool,
    ) -> Result<(SetOpChild, Vec<Col>)> {
        errors::check_stack_depth()?;
        // matches src/backend/parser/analyze.c transformSetOperationTree
        if let Some(i) = &stmt.into_clause {
            let e = error!(
                sqlstate::SYNTAX_ERROR,
                "INTO is only allowed on first SELECT of UNION/INTERSECT/EXCEPT"
            );
            return Err(self.cx.pos(e, i.rel.location));
        }
        locking_not_allowed(&stmt.locking_clause)?;
        let leaf = stmt.op == SetOperation::None
            || (!top
                && (!stmt.sort_clause.is_empty()
                    || stmt.limit_offset.is_some()
                    || stmt.limit_count.is_some()
                    || stmt.with_clause.is_some()));
        if leaf {
            // Unknown-type outputs stay unknown so select_common_type can
            // resolve them.
            let sub = super::parse_sub_analyze(self, stmt, None, false)?;
            let rti = self.rtable.len() + 1;
            let cols = sub
                .target_list
                .iter()
                .enumerate()
                .filter(|(_, t)| !t.resjunk)
                .map(|(i, t)| Col {
                    expr: t.expr.clone(),
                    leaf: Some((rti, i)),
                })
                .collect();
            let colnames = sub
                .target_list
                .iter()
                .filter(|t| !t.resjunk)
                .map(|t| t.resname.clone().unwrap_or_default())
                .collect::<Vec<_>>()
                .into();
            self.add_rte(RangeTblEntry {
                kind: RteKind::Subquery(Box::new(sub)),
                alias: None,
                eref: Alias {
                    aliasname: "unnamed_subquery".into(),
                    colnames,
                },
                security_barrier: false,
                security_quals: Vec::new(),
                perm: None,
                tablesample: None,
            });
            return Ok((SetOpChild::Leaf(rti), cols));
        }
        let (kind, context) = match stmt.op {
            SetOperation::Union => (SetOpKind::Union, "UNION"),
            SetOperation::Intersect => (SetOpKind::Intersect, "INTERSECT"),
            _ => (SetOpKind::Except, "EXCEPT"),
        };
        let recursive = self.parent_cte.as_ref().is_some_and(|c| c.recursive.get());
        let (larg, lcols) =
            self.transform_set_operation_tree(stmt.larg.as_ref().unwrap(), false)?;
        if top && recursive {
            // determineRecursiveColTypes: names from the leftmost SELECT.
            let mut node = &larg;
            let leftmost = loop {
                match node {
                    SetOpChild::Leaf(rti) => break *rti,
                    SetOpChild::Op(o) => node = &o.larg,
                }
            };
            let RteKind::Subquery(lq) = &self.rtable[leftmost - 1].kind else {
                unreachable!()
            };
            let names: Vec<String> = lq
                .target_list
                .iter()
                .filter(|t| !t.resjunk)
                .map(|t| t.resname.clone().unwrap_or_default())
                .collect();
            let exprs: Vec<Expr> = lcols.iter().map(|c| c.expr.clone()).collect();
            self.determine_recursive_col_types(&names, &exprs)?;
        }
        let (rarg, rcols) =
            self.transform_set_operation_tree(stmt.rarg.as_ref().unwrap(), false)?;
        let mut op = SetOperationStmt {
            op: kind,
            all: stmt.all,
            larg,
            rarg,
            col_types: Vec::new(),
            col_typmods: Vec::new(),
            col_collations: Vec::new(),
            group_clauses: Vec::new(),
            larg_tlist: Vec::new(),
            rarg_tlist: Vec::new(),
        };
        let out = self.construct_set_op_target_list(&mut op, lcols, rcols, context)?;
        Ok((SetOpChild::Op(Box::new(op)), out))
    }

    /// `constructSetOpTargetlist`.
    fn construct_set_op_target_list(
        &mut self,
        op: &mut SetOperationStmt,
        lcols: Vec<Col>,
        rcols: Vec<Col>,
        context: &str,
    ) -> Result<Vec<Col>> {
        if lcols.len() != rcols.len() {
            let loc = rcols
                .iter()
                .map(|c| c.expr.location())
                .filter(|&l| l >= 0)
                .min()
                .unwrap_or(-1);
            return Err(self.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "each %s query must have the same number of columns", context
                ),
                loc,
            ));
        }
        let mut out = Vec::new();
        for (i, (l, r)) in lcols.into_iter().zip(rcols).enumerate() {
            let t = self
                .cx
                .select_common_type(&[&l.expr, &r.expr], Some(context))?;
            // The expression that decided the type (select_common_type's
            // which_expr), for error positions.
            let best = if l.expr.typ() == UNKNOWN && r.expr.typ() != UNKNOWN
                || (self.cx.cat.base_type(r.expr.typ()) == t
                    && self.cx.cat.base_type(l.expr.typ()) != t)
            {
                &r.expr
            } else {
                &l.expr
            };
            let bestloc = best.location();
            let mut coerced = Vec::new();
            for c in [&l, &r] {
                let e = if c.expr.typ() != UNKNOWN {
                    self.cx.coerce_to_common_type(c.expr.clone(), t, context)?
                } else if matches!(c.expr, Expr::Const(_) | Expr::Param(_)) {
                    let e = self.cx.coerce_to_common_type(c.expr.clone(), t, context)?;
                    // An unknown literal of a leaf takes the type in place.
                    if let Some((rti, ti)) = c.leaf
                        && let RteKind::Subquery(sq) = &mut self.rtable[rti - 1].kind
                    {
                        sq.target_list[ti].expr = e.clone();
                    }
                    e
                } else {
                    c.expr.clone()
                };
                coerced.push(e);
            }
            // select_common_typmod: compares the inputs as they were, before
            // coercion (an unknown literal leaf was coerced in place).
            let inputs: Vec<&Expr> = [&l, &r]
                .iter()
                .zip(&coerced)
                .map(|(c, e)| if c.expr.typ() == UNKNOWN { e } else { &c.expr })
                .collect();
            let typmod = if inputs.iter().all(|e| e.typ() == t)
                && inputs[0].typmod() == inputs[1].typmod()
            {
                inputs[0].typmod()
            } else {
                -1
            };
            let coll = super::collate::select_common_collation(
                self.cx,
                &[&coerced[0], &coerced[1]],
                op.op == SetOpKind::Union && op.all,
            )?;
            op.col_types.push(t);
            op.col_typmods.push(typmod);
            op.col_collations.push(coll);
            if op.op != SetOpKind::Union || !op.all {
                // makeSortGroupClauseForSetOp
                let (lt, eq, _) = self.sort_group_operators(t, false, false, bestloc)?;
                op.group_clauses.push(SortGroupClause {
                    tle_sort_group_ref: 0,
                    eqop: eq,
                    sortop: lt,
                    nulls_first: false,
                });
            }
            // The planner's generate_setop_tlist: each child's column in
            // the common type.
            for (side, c) in [(0, &l), (1, &r)] {
                let actual = if c.leaf.is_some()
                    && c.expr.typ() == UNKNOWN
                    && matches!(c.expr, Expr::Const(_) | Expr::Param(_))
                {
                    &coerced[side]
                } else {
                    &c.expr
                };
                let v = super::var(
                    SETOP_VARNO,
                    i as i16 + 1,
                    actual.typ(),
                    actual.typmod(),
                    actual.collation(),
                );
                let e = if actual.typ() == t {
                    v
                } else {
                    self.cx
                        .coerce_to_common_type(v, t, "UNION/INTERSECT/EXCEPT")?
                };
                if side == 0 {
                    op.larg_tlist.push(e);
                } else {
                    op.rarg_tlist.push(e);
                }
            }
            out.push(Col {
                expr: Expr::Const(Const {
                    consttype: t,
                    consttypmod: typmod,
                    constcollid: coll,
                    constlen: self.cx.typlen(t),
                    value: None,
                    location: Loc(bestloc),
                }),
                leaf: None,
            });
        }
        Ok(out)
    }
}
