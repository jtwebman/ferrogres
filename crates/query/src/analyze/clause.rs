//! FROM, WHERE, ORDER BY, GROUP BY and LIMIT: src/backend/parser/parse_clause.c.

use super::coerce::{CoercionContext, strip_implicit_coercions};
use super::{BTREE_AM_OID, ExprKind, NsItem, ParseState, not_supported};
use crate::exec::typeio::oid::UNKNOWN;
use crate::nodes::*;
use errors::{Result, error, sqlstate};
use parser::ast::{self, CoercionForm, JoinType, TableRef};
use storage::Oid;
use types::typoid::{INT8, TEXT};

const VOID: Oid = 2278;
const CSTRING: Oid = 2275;

const HASH_AM_OID: Oid = 405;
const BT_LESS: i16 = 1;
const BT_EQUAL: i16 = 3;
const BT_GREATER: i16 = 5;

impl ParseState<'_> {
    /// `transformFromClause`.
    pub fn transform_from_clause(&mut self, from: &[TableRef]) -> Result<()> {
        for item in from {
            let (node, _top, mut ns) = self.transform_from_item(item)?;
            check_namespace_conflicts(self, &self.namespace, &ns)?;
            // Visible only to LATERAL items until the FROM list is done.
            set_lateral_state(&mut ns, true, true);
            self.joinlist.push(node);
            self.namespace.extend(ns);
        }
        set_lateral_state(&mut self.namespace, false, true);
        Ok(())
    }

    /// `transformFromClauseItem`: the join tree node, its own namespace
    /// item, and the items it adds to the namespace.
    fn transform_from_item(&mut self, item: &TableRef) -> Result<(JoinNode, NsItem, Vec<NsItem>)> {
        errors::check_stack_depth()?;
        match item {
            TableRef::RangeVar(rv) => {
                let ns = match self.cte_reference(rv)? {
                    Some(ns) => ns,
                    None => match self.enr_reference(rv) {
                        Some(ns) => ns,
                        None => self.add_relation(rv)?,
                    },
                };
                Ok((JoinNode::Rel(ns.rtindex), ns.clone(), vec![ns]))
            }
            TableRef::RangeSubselect(rs) => {
                // transformRangeSubselect
                let saved = std::mem::replace(&mut self.expr_kind, ExprKind::FromSubselect);
                self.lateral_active = rs.lateral;
                let sub = super::parse_sub_analyze(self, &rs.subquery, None, true);
                self.lateral_active = false;
                self.expr_kind = saved;
                let sub = sub?;
                let alias = rs.alias.as_ref().map(|a| Alias {
                    aliasname: a.aliasname.clone(),
                    colnames: a.colnames.clone().into(),
                });
                let mut eref = alias.clone().unwrap_or(Alias {
                    aliasname: "unnamed_subquery".into(),
                    colnames: Default::default(),
                });
                let naliases = eref.colnames.len();
                let outputs: Vec<&TargetEntry> =
                    sub.target_list.iter().filter(|t| !t.resjunk).collect();
                for te in outputs.iter().skip(naliases) {
                    std::sync::Arc::make_mut(&mut eref.colnames)
                        .push(te.resname.clone().unwrap_or_default());
                }
                if outputs.len() < naliases {
                    return Err(error!(
                        sqlstate::INVALID_COLUMN_REFERENCE,
                        "table \"%s\" has %d columns available but %d columns specified",
                        &eref.aliasname,
                        outputs.len(),
                        naliases
                    ));
                }
                let rtindex = self.rtable.len() + 1;
                let columns = outputs
                    .iter()
                    .enumerate()
                    .map(|(i, te)| {
                        Some(super::var(
                            rtindex,
                            i as i16 + 1,
                            te.expr.typ(),
                            te.expr.typmod(),
                            te.expr.collation(),
                        ))
                    })
                    .collect::<Vec<_>>()
                    .into();
                let visible = alias.is_some();
                if rs.lateral {
                    self.lateral.push(rtindex);
                }
                self.add_rte(RangeTblEntry {
                    kind: RteKind::Subquery(Box::new(sub)),
                    alias,
                    eref: eref.clone(),
                    security_barrier: false,
                    security_quals: Vec::new(),
                    perm: None,
                    tablesample: None,
                });
                let ns = NsItem {
                    rtindex,
                    names: eref.into(),
                    columns,
                    rel_visible: visible,
                    cols_visible: true,
                    lateral_only: false,
                    lateral_ok: true,
                    returning: Default::default(),
                    dontexpand: 0,
                };
                Ok((JoinNode::Rel(rtindex), ns.clone(), vec![ns]))
            }
            TableRef::RangeFunction(rf) => {
                // Functions in FROM may always read the items before them.
                let saved = std::mem::replace(&mut self.lateral_active, true);
                let r = self.transform_range_function(rf);
                self.lateral_active = saved;
                r
            }
            TableRef::JsonTable(jt) => self.transform_json_table(jt),
            TableRef::RangeTableFunc(rtf) => self.transform_range_table_func(rtf),
            TableRef::JoinExpr(j) => self.transform_join(j),
            TableRef::RangeTableSample(rts) => {
                let (node, top, ns) = self.transform_from_item(&rts.relation)?;
                let rte = &self.rtable[top.rtindex - 1];
                if !matches!(
                    rte.kind,
                    RteKind::Relation {
                        relkind: b'r' | b'm' | b'p',
                        ..
                    }
                ) {
                    let loc = match &rts.relation {
                        TableRef::RangeVar(rv) => rv.location,
                        _ => -1,
                    };
                    return Err(self.pos(
                        error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "TABLESAMPLE clause can only be applied to tables and materialized views"
                        ),
                        loc,
                    ));
                }
                let ts = self.transform_range_table_sample(rts)?;
                self.rtable[top.rtindex - 1].tablesample = Some(Box::new(ts));
                Ok((node, top, ns))
            }
        }
    }

    /// `transformRangeTableSample`.
    // matches src/backend/parser/parse_clause.c transformRangeTableSample
    fn transform_range_table_sample(
        &mut self,
        rts: &ast::RangeTableSample,
    ) -> Result<TableSampleClause> {
        const INTERNAL: Oid = 2281;
        const TSM_HANDLER: Oid = 3310;
        let method = super::func::name_list(&rts.method);
        let Some(handler) = crate::typecmds::lookup_func(self.cx, &rts.method, &[INTERNAL]) else {
            return Err(self.pos(
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "tablesample method %s does not exist", &method
                ),
                rts.location,
            ));
        };
        if self.cx.cat.proc(handler).map(|p| p.prorettype) != Some(TSM_HANDLER) {
            return Err(self.pos(
                error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "function %s must return type %s", &method, "tsm_handler"
                ),
                rts.location,
            ));
        }
        // GetTsmRoutine: the built-in methods and contrib's two
        let Some(tsm) = crate::exec::sample::Method::of(self.cx.cat, handler) else {
            return Err(not_supported("this tablesample method"));
        };
        let param_types = tsm.param_types();
        if rts.args.len() != param_types.len() {
            return Err(self.pos(
                error!(
                    sqlstate::INVALID_TABLESAMPLE_ARGUMENT,
                    "tablesample method %s requires %d argument, not %d",
                    &method,
                    param_types.len() as i32,
                    rts.args.len() as i32
                ),
                rts.location,
            ));
        }
        let mut args = Vec::new();
        for (a, &t) in rts.args.iter().zip(param_types) {
            let e = self.with_kind(ExprKind::FromFunction, |ps| ps.transform_expr(a))?;
            let mut e = self.cx.coerce_to_specific_type(e, t, "TABLESAMPLE")?;
            super::collate::assign_expr_collations(self.cx.cat, &mut e);
            args.push(e);
        }
        if rts.repeatable.is_some() && !tsm.repeatable() {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "tablesample method %s does not support REPEATABLE", &method
                ),
                rts.location,
            ));
        }
        let repeatable = match &rts.repeatable {
            Some(r) => {
                let e = self.with_kind(ExprKind::FromFunction, |ps| ps.transform_expr(r))?;
                let mut e =
                    self.cx
                        .coerce_to_specific_type(e, types::typoid::FLOAT8, "REPEATABLE")?;
                super::collate::assign_expr_collations(self.cx.cat, &mut e);
                Some(e)
            }
            None => None,
        };
        Ok(TableSampleClause {
            tsmhandler: handler,
            args,
            repeatable,
            fract: None,
        })
    }

    fn transform_join(&mut self, j: &ast::JoinExpr) -> Result<(JoinNode, NsItem, Vec<NsItem>)> {
        errors::check_stack_depth()?;
        let (larg, l_ns, mut l_namespace) = self.transform_from_item(&j.larg)?;
        // The left side is visible to LATERAL items on the right (an
        // error to reference unless INNER or LEFT).
        let lateral_ok = matches!(j.jointype, JoinType::Inner | JoinType::Left);
        set_lateral_state(&mut l_namespace, true, lateral_ok);
        let sv = self.namespace.len();
        self.namespace.extend(l_namespace.iter().cloned());
        let r = self.transform_from_item(&j.rarg);
        self.namespace.truncate(sv);
        let (rarg, r_ns, r_namespace) = r?;
        check_namespace_conflicts(self, &l_namespace, &r_namespace)?;
        let mut my_namespace: Vec<NsItem> = l_namespace.into_iter().chain(r_namespace).collect();

        let mut using: Vec<String> = j.using_clause.clone();
        if j.is_natural {
            using = l_ns
                .names
                .colnames
                .iter()
                .filter(|c| !c.is_empty() && r_ns.names.colnames.contains(c))
                .cloned()
                .collect();
        }
        let mut res_colnames: Vec<String> = Vec::new();
        let mut res_columns: Vec<Option<Expr>> = Vec::new();
        let (mut l_used, mut r_used) = (Vec::new(), Vec::new());
        let quals = if !using.is_empty() {
            let mut lvars = Vec::new();
            let mut rvars = Vec::new();
            for u in &using {
                if res_colnames.contains(u) {
                    return Err(error!(
                        sqlstate::DUPLICATE_COLUMN,
                        "column name \"%s\" appears more than once in USING clause", u
                    ));
                }
                let find = |ns: &NsItem, side: &str| -> Result<usize> {
                    let mut idx = None;
                    for (i, c) in ns.names.colnames.iter().enumerate() {
                        if c == u {
                            if idx.is_some() {
                                return Err(match side {
                                    "left" => error!(
                                        sqlstate::AMBIGUOUS_COLUMN,
                                        "common column name \"%s\" appears more than once in left table",
                                        u
                                    ),
                                    _ => error!(
                                        sqlstate::AMBIGUOUS_COLUMN,
                                        "common column name \"%s\" appears more than once in right table",
                                        u
                                    ),
                                });
                            }
                            idx = Some(i);
                        }
                    }
                    idx.ok_or_else(|| match side {
                        "left" => error!(
                            sqlstate::UNDEFINED_COLUMN,
                            "column \"%s\" specified in USING clause does not exist in left table",
                            u
                        ),
                        _ => error!(
                            sqlstate::UNDEFINED_COLUMN,
                            "column \"%s\" specified in USING clause does not exist in right table",
                            u
                        ),
                    })
                };
                let li = find(&l_ns, "left")?;
                let ri = find(&r_ns, "right")?;
                l_used.push(li);
                r_used.push(ri);
                for (ns, i, vars) in [(&l_ns, li, &mut lvars), (&r_ns, ri, &mut rvars)] {
                    let mut e = ns.columns[i].clone().unwrap();
                    self.mark_nullable(&mut e);
                    vars.push(e);
                }
                res_colnames.push(u.clone());
            }
            // transformJoinUsingClause: l = r for each pair, ANDed.
            let mut conds = Vec::new();
            for (l, r) in lvars.iter().zip(&rvars) {
                let e = self
                    .cx
                    .make_op(&["=".to_string()], Some(l.clone()), r.clone(), -1)?;
                conds.push(self.cx.coerce_to_boolean(Expr::Op(e), "JOIN/USING")?);
            }
            for (l, r) in lvars.into_iter().zip(rvars) {
                res_columns.push(Some(self.build_merged_join_var(j.jointype, l, r)?));
            }
            Some(if conds.len() == 1 {
                conds.pop().unwrap()
            } else {
                Expr::Bool(BoolExpr {
                    boolop: ast::BoolExprType::And,
                    args: conds,
                    location: Loc(-1),
                })
            })
        } else if let Some(q) = &j.quals {
            // transformJoinOnClause: only this join's items are visible.
            let mut on_ns = my_namespace.clone();
            set_lateral_state(&mut on_ns, false, true);
            let saved = std::mem::replace(&mut self.namespace, on_ns);
            let r = self
                .with_kind(ExprKind::JoinOn, |ps| ps.transform_expr(q))
                .and_then(|e| self.cx.coerce_to_boolean(e, "JOIN/ON"));
            self.namespace = saved;
            Some(r?)
        } else {
            None
        };
        // An outer join nulls its inputs' columns from here on (the join's
        // rtindex is the next one: markRelsAsNulledBy).
        let jindex = self.rtable.len() + 1;
        match j.jointype {
            JoinType::Left => self.mark_rels_as_nulled_by(&rarg, jindex),
            JoinType::Right => self.mark_rels_as_nulled_by(&larg, jindex),
            JoinType::Full => {
                self.mark_rels_as_nulled_by(&larg, jindex);
                self.mark_rels_as_nulled_by(&rarg, jindex);
            }
            _ => {}
        }
        for e in res_columns.iter_mut().flatten() {
            self.mark_nullable(e);
        }
        // extractRemainingColumns
        for (ns, used) in [(&l_ns, &l_used), (&r_ns, &r_used)] {
            for (i, c) in ns.names.colnames.iter().enumerate() {
                if c.is_empty() || used.contains(&i) {
                    continue;
                }
                res_colnames.push(c.clone());
                let mut e = ns.columns[i].clone();
                if let Some(e) = &mut e {
                    self.mark_nullable(e);
                }
                res_columns.push(e);
            }
        }
        // extractRemainingColumns' input column numbers, merged ones first.
        let mut info = JoinInfo {
            using: using.clone(),
            natural: j.is_natural,
            using_alias: j.join_using_alias.as_ref().map(|a| Alias {
                aliasname: a.aliasname.clone(),
                colnames: a.colnames.clone().into(),
            }),
            mergedcols: using.len(),
            leftcols: l_used.iter().map(|i| i + 1).collect(),
            rightcols: r_used.iter().map(|i| i + 1).collect(),
        };
        for (ns, used, cols) in [
            (&l_ns, &l_used, &mut info.leftcols),
            (&r_ns, &r_used, &mut info.rightcols),
        ] {
            for (i, c) in ns.names.colnames.iter().enumerate() {
                if !c.is_empty() && !used.contains(&i) {
                    cols.push(i + 1);
                }
            }
        }
        let rtindex = self.add_rte(RangeTblEntry {
            kind: RteKind::Join {
                jointype: j.jointype,
                aliasvars: res_columns.iter().flatten().cloned().collect(),
            },
            alias: j.alias.as_ref().map(|a| Alias {
                aliasname: a.aliasname.clone(),
                colnames: a.colnames.clone().into(),
            }),
            eref: Alias {
                aliasname: j
                    .alias
                    .as_ref()
                    .map_or("unnamed_join".into(), |a| a.aliasname.clone()),
                colnames: res_colnames.clone().into(),
            },
            security_barrier: false,
            security_quals: Vec::new(),
            perm: None,
            tablesample: None,
        });
        debug_assert_eq!(rtindex, jindex);
        let mut names = Alias {
            aliasname: "unnamed_join".into(),
            colnames: res_colnames.into(),
        };
        if let Some(a) = &j.alias {
            if a.colnames.len() > names.colnames.len() {
                return Err(error!(
                    sqlstate::INVALID_COLUMN_REFERENCE,
                    "join expression \"%s\" has %d columns available but %d columns specified",
                    &a.aliasname,
                    names.colnames.len(),
                    a.colnames.len()
                ));
            }
            names.aliasname = a.aliasname.clone();
            for (c, n) in std::sync::Arc::make_mut(&mut names.colnames)
                .iter_mut()
                .zip(a.colnames.iter())
            {
                *c = n.clone();
            }
        }
        // The columns of an aliased join read as `alias.col` when printed;
        // merged FULL JOIN columns as the join's name for them.
        for (i, c) in res_columns.iter_mut().enumerate() {
            match c {
                Some(Expr::Var(v)) if j.alias.is_some() => {
                    v.varsyn = Syn(rtindex, i as i16 + 1, 0);
                }
                Some(Expr::Coalesce(c)) => c.syn = Syn(rtindex, i as i16 + 1, 0),
                Some(Expr::Func(f)) if f.funcformat == CoercionForm::ImplicitCast => {
                    f.syn = Syn(rtindex, i as i16 + 1, 0)
                }
                _ => {}
            }
        }
        let ns = NsItem {
            rtindex,
            names: names.into(),
            columns: res_columns.into(),
            rel_visible: j.alias.is_some(),
            cols_visible: true,
            lateral_only: false,
            lateral_ok: true,
            returning: Default::default(),
            dontexpand: 0,
        };
        // A USING alias names just the merged columns (the join's first
        // ones), visible like a table name inside the join.
        if let Some(ua) = &j.join_using_alias {
            let jns = vec![NsItem {
                names: Alias {
                    aliasname: ua.aliasname.clone(),
                    colnames: using.clone().into(),
                }
                .into(),
                columns: ns.columns[..using.len()].to_vec().into(),
                rel_visible: true,
                ..ns.clone()
            }];
            check_namespace_conflicts(self, &jns, &my_namespace)?;
            my_namespace.extend(jns);
        }
        if j.alias.is_some() {
            my_namespace.clear();
        } else {
            for n in &mut my_namespace {
                n.cols_visible = false;
            }
        }
        my_namespace.push(ns.clone());
        let node = JoinNode::Join(Box::new(JoinTree {
            jointype: j.jointype,
            larg,
            rarg,
            quals,
            rtindex,
            info,
        }));
        Ok((node, ns, my_namespace))
    }

    /// `buildMergedJoinVar`: the value of a USING column.
    fn build_merged_join_var(&self, jointype: JoinType, l: Expr, r: Expr) -> Result<Expr> {
        let (ltype, rtype) = (l.typ(), r.typ());
        let outtype = if ltype == rtype {
            ltype
        } else {
            self.cx.select_common_type(&[&l, &r], Some("JOIN/USING"))?
        };
        let coerce = |e: Expr, t: Oid| -> Result<Expr> {
            if e.typ() == outtype {
                return Ok(e);
            }
            Ok(self
                .cx
                .coerce_to_target_type(
                    e,
                    t,
                    outtype,
                    -1,
                    CoercionContext::Implicit,
                    CoercionForm::ImplicitCast,
                    -1,
                )?
                .expect("coercion to common type"))
        };
        let l = coerce(l, ltype)?;
        let r = coerce(r, rtype)?;
        Ok(match jointype {
            // Prefer an uncoerced Var.
            JoinType::Inner if !matches!(l, Expr::Var(_)) && matches!(r, Expr::Var(_)) => r,
            JoinType::Inner | JoinType::Left => l,
            JoinType::Right => r,
            _ => {
                let mut e = Expr::Coalesce(CoalesceExpr {
                    coalescetype: outtype,
                    coalescecollid: 0,
                    args: vec![l, r],
                    location: Loc(-1),
                    syn: Default::default(),
                });
                super::collate::assign_expr_collations(self.cx.cat, &mut e);
                e
            }
        })
    }

    /// `transformWhereClause`.
    pub fn transform_where_clause(
        &mut self,
        clause: Option<&ast::Node>,
        construct: &str,
    ) -> Result<Option<Expr>> {
        let Some(c) = clause else {
            return Ok(None);
        };
        let kind = match construct {
            "HAVING" => ExprKind::Having,
            "FILTER" => ExprKind::Filter,
            "COPY FROM WHERE" => ExprKind::CopyWhere,
            "WHEN" => ExprKind::MergeWhen,
            _ => ExprKind::Where,
        };
        let e = self.with_kind(kind, |ps| ps.transform_expr(c))?;
        let construct = if kind == ExprKind::CopyWhere {
            "WHERE"
        } else {
            construct
        };
        Ok(Some(self.cx.coerce_to_boolean(e, construct)?))
    }

    /// LIMIT and OFFSET (`transformLimitClause`).
    pub fn transform_limits(&mut self, s: &ast::SelectStmt, q: &mut Query) -> Result<()> {
        q.limit_with_ties = s.limit_option == ast::LimitOption::WithTies;
        for (clause, name, kind, dst) in [
            (
                &s.limit_offset,
                "OFFSET",
                ExprKind::Offset,
                &mut q.limit_offset,
            ),
            (&s.limit_count, "LIMIT", ExprKind::Limit, &mut q.limit_count),
        ] {
            let Some(c) = clause else { continue };
            let e = self.with_kind(kind, |ps| ps.transform_expr(c))?;
            let e = self.cx.coerce_to_specific_type(e, INT8, name)?;
            if let Some(loc) = locate_var_of_level(&e, 0) {
                return Err(self.pos(
                    error!(
                        sqlstate::INVALID_COLUMN_REFERENCE,
                        "argument of %s must not contain variables", name
                    ),
                    loc,
                ));
            }
            // NULL is not accepted back by the grammar (ruleutils)
            if q.limit_with_ties
                && kind == ExprKind::Limit
                && matches!(c, ast::Node::AConst(k) if k.val.is_none())
            {
                return Err(error!(
                    sqlstate::INVALID_ROW_COUNT_IN_LIMIT_CLAUSE,
                    "row count cannot be null in FETCH FIRST ... WITH TIES clause"
                ));
            }
            *dst = Some(e);
        }
        Ok(())
    }

    /// `transformSortClause`: SQL92 rules (output names and positions,
    /// as for SELECT) unless `sql99` (inside an aggregate call).
    pub fn transform_sort_clause(
        &mut self,
        order: &[ast::SortBy],
        tlist: &mut Vec<TargetEntry>,
        sql99: bool,
    ) -> Result<Vec<SortGroupClause>> {
        self.transform_sort_clause_kind(order, tlist, sql99, ExprKind::OrderBy)
    }

    /// [`transform_sort_clause`](Self::transform_sort_clause) as
    /// expression kind `kind` (a window's ORDER BY).
    pub fn transform_sort_clause_kind(
        &mut self,
        order: &[ast::SortBy],
        tlist: &mut Vec<TargetEntry>,
        sql99: bool,
        kind: ExprKind,
    ) -> Result<Vec<SortGroupClause>> {
        self.with_kind(kind, |ps| {
            let mut out = Vec::new();
            for sb in order {
                let i = if sql99 {
                    ps.find_target_list_entry_sql99(&sb.node, tlist)?
                } else {
                    ps.find_target_list_entry_sql92(&sb.node, tlist, "ORDER BY")?
                };
                ps.add_target_to_sort_list(i, &mut out, tlist, sb)?;
            }
            Ok(out)
        })
    }

    /// `transformGroupClause`: the flat list of grouped expressions and
    /// the grouping sets tree (empty without GROUPING SETS / ROLLUP /
    /// CUBE / `()`).
    pub fn transform_group_clause(
        &mut self,
        items: &[ast::Node],
        tlist: &mut Vec<TargetEntry>,
        sort: &[SortGroupClause],
    ) -> Result<(Vec<SortGroupClause>, Vec<GroupingSet>)> {
        self.with_kind(ExprKind::GroupBy, |ps| {
            let mut has_sets = false;
            let mut flat = flatten_list(items, true, &mut has_sets);
            if flat.is_empty() && has_sets {
                flat.push(Flat::Set(
                    ast::GroupingSetKind::Empty,
                    Vec::new(),
                    items.first().map_or(-1, |n| n.location()),
                ));
            }
            let mut out = Vec::new();
            let mut gsets = Vec::new();
            let mut seen = Vec::new();
            for f in &flat {
                match f {
                    Flat::Set(ast::GroupingSetKind::Empty, _, loc) => gsets.push(GroupingSet {
                        kind: ast::GroupingSetKind::Empty,
                        content: Vec::new(),
                        refs: Vec::new(),
                        location: Loc(*loc),
                    }),
                    Flat::Set(..) => {
                        gsets.push(ps.transform_grouping_set(f, &mut out, tlist, sort)?);
                    }
                    Flat::Expr(e) => {
                        let r =
                            ps.group_clause_expr(e, Some(&seen), &mut out, tlist, sort, true)?;
                        if r > 0 {
                            seen.push(r);
                            if has_sets {
                                gsets.push(simple_set(vec![r], e.location()));
                            }
                        }
                    }
                    Flat::List(_) => unreachable!("lists are flattened at the top level"),
                }
            }
            Ok((out, gsets))
        })
    }

    /// `transformGroupingSet`: SIMPLE sets of sortgrouprefs.
    fn transform_grouping_set(
        &mut self,
        f: &Flat,
        out: &mut Vec<SortGroupClause>,
        tlist: &mut Vec<TargetEntry>,
        sort: &[SortGroupClause],
    ) -> Result<GroupingSet> {
        let Flat::Set(kind, items, loc) = f else {
            unreachable!()
        };
        let mut content = Vec::new();
        for n in items {
            content.push(match n {
                Flat::List(l) => {
                    // transformGroupClauseList: duplicates dropped locally
                    let mut refs = Vec::new();
                    for e in l {
                        let Flat::Expr(e) = e else { unreachable!() };
                        let r = self.group_clause_expr(e, Some(&refs), out, tlist, sort, false)?;
                        if r > 0 {
                            refs.push(r);
                        }
                    }
                    let loc = l.iter().find_map(|e| match e {
                        Flat::Expr(e) if e.location() >= 0 => Some(e.location()),
                        _ => None,
                    });
                    simple_set(refs, loc.unwrap_or(-1))
                }
                Flat::Set(..) => self.transform_grouping_set(n, out, tlist, sort)?,
                Flat::Expr(e) => {
                    let r = self.group_clause_expr(e, None, out, tlist, sort, false)?;
                    simple_set(vec![r], e.location())
                }
            });
        }
        if *kind == ast::GroupingSetKind::Cube && content.len() > 12 {
            return Err(self.pos(
                error!(sqlstate::TOO_MANY_COLUMNS, "CUBE is limited to 12 elements"),
                *loc,
            ));
        }
        Ok(GroupingSet {
            kind: *kind,
            content,
            refs: Vec::new(),
            location: Loc(*loc),
        })
    }

    /// `transformGroupClauseExpr`: the expression's sortgrouprefs (0 for a
    /// duplicate in `seen`), adding it to the target list and `out`.
    fn group_clause_expr(
        &mut self,
        g: &ast::Node,
        seen: Option<&[u32]>,
        out: &mut Vec<SortGroupClause>,
        tlist: &mut Vec<TargetEntry>,
        sort: &[SortGroupClause],
        toplevel: bool,
    ) -> Result<u32> {
        let i = self.find_target_list_entry_sql92(g, tlist, "GROUP BY")?;
        let r = tlist[i].ressortgroupref;
        if r > 0 {
            if seen.is_some_and(|s| s.contains(&r)) {
                return Ok(0);
            }
            if out.iter().any(|s| s.tle_sort_group_ref == r) {
                return Ok(r);
            }
            if let Some(sc) = sort.iter().find(|s| s.tle_sort_group_ref == r) {
                // Take on the ORDER BY's operators (NULLS LAST in a set).
                let mut sc = sc.clone();
                if !toplevel {
                    sc.nulls_first = false;
                }
                out.push(sc);
                return Ok(r);
            }
        }
        self.add_target_to_group_list(i, out, tlist, g.location())?;
        Ok(tlist[i].ressortgroupref)
    }

    /// [`transform_group_clause`](Self::transform_group_clause) as
    /// expression kind `kind`; a window's PARTITION BY uses SQL99 rules.
    pub fn transform_group_clause_kind(
        &mut self,
        items: &[ast::Node],
        tlist: &mut Vec<TargetEntry>,
        sort: &[SortGroupClause],
        kind: ExprKind,
    ) -> Result<Vec<SortGroupClause>> {
        let sql99 = kind != ExprKind::GroupBy;
        self.with_kind(kind, |ps| {
            let mut out: Vec<SortGroupClause> = Vec::new();
            let mut seen = Vec::new();
            for g in items {
                if let ast::Node::GroupingSet(s) = g {
                    return Err(ps.pos(not_supported("grouping sets"), s.location));
                }
                // transformGroupClauseExpr
                let i = if sql99 {
                    ps.find_target_list_entry_sql99(g, tlist)?
                } else {
                    ps.find_target_list_entry_sql92(g, tlist, "GROUP BY")?
                };
                let r = tlist[i].ressortgroupref;
                if r > 0 && seen.contains(&r) {
                    continue;
                }
                let mut found = false;
                if r > 0 {
                    if out.iter().any(|s| s.tle_sort_group_ref == r) {
                        found = true;
                    } else if let Some(sc) = sort.iter().find(|s| s.tle_sort_group_ref == r) {
                        // Take on the ORDER BY's operators.
                        out.push(sc.clone());
                        found = true;
                    }
                }
                if !found {
                    ps.add_target_to_group_list(i, &mut out, tlist, g.location())?;
                }
                seen.push(tlist[i].ressortgroupref);
            }
            Ok(out)
        })
    }

    /// `checkTargetlistEntrySQL92`: GROUP BY an output column that is an
    /// aggregate.
    fn check_target_list_entry_sql92(&self, te: &TargetEntry, kind: &str) -> Result<()> {
        if kind == "GROUP BY"
            && self.has_aggs.get()
            && let Some(a) = te.expr.first_agg()
        {
            return Err(self.pos(
                error!(
                    sqlstate::GROUPING_ERROR,
                    "aggregate functions are not allowed in %s", kind
                ),
                a.location.0,
            ));
        }
        if kind == "GROUP BY"
            && self.has_window_funcs
            && let Some(l) = super::agg::locate_windowfunc(&te.expr)
        {
            return Err(self.pos(
                error!(
                    sqlstate::WINDOWING_ERROR,
                    "window functions are not allowed in %s", kind
                ),
                l,
            ));
        }
        Ok(())
    }

    /// `findTargetlistEntrySQL92`: an output column name, a position, or
    /// an expression (added as a junk column if not in the list). A GROUP
    /// BY name prefers a FROM column to an output column.
    fn find_target_list_entry_sql92(
        &mut self,
        node: &ast::Node,
        tlist: &mut Vec<TargetEntry>,
        kind: &str,
    ) -> Result<usize> {
        if let ast::Node::ColumnRef(c) = node
            && let [ast::ColumnField::String(name)] = c.fields.as_slice()
            && !(kind == "GROUP BY" && self.col_name_to_var(name, true, c.location)?.is_some())
        {
            let mut found: Option<usize> = None;
            for (i, te) in tlist.iter().enumerate() {
                if !te.resjunk && te.resname.as_deref() == Some(name) {
                    match found {
                        Some(f) if tlist[f].expr != te.expr => {
                            return Err(self.pos(
                                error!(
                                    sqlstate::AMBIGUOUS_COLUMN,
                                    "%s \"%s\" is ambiguous", kind, name
                                ),
                                c.location,
                            ));
                        }
                        Some(_) => {}
                        None => found = Some(i),
                    }
                }
            }
            if let Some(f) = found {
                self.check_target_list_entry_sql92(&tlist[f], kind)?;
                return Ok(f);
            }
        }
        if let ast::Node::AConst(c) = node {
            let Some(ast::Value::Integer(pos)) = c.val else {
                return Err(self.pos(
                    error!(sqlstate::SYNTAX_ERROR, "non-integer constant in %s", kind),
                    c.location,
                ));
            };
            let mut n = 0;
            for (i, te) in tlist.iter().enumerate() {
                if !te.resjunk {
                    n += 1;
                    if n == pos {
                        self.check_target_list_entry_sql92(te, kind)?;
                        return Ok(i);
                    }
                }
            }
            return Err(self.pos(
                error!(
                    sqlstate::INVALID_COLUMN_REFERENCE,
                    "%s position %d is not in select list", kind, pos
                ),
                c.location,
            ));
        }
        self.find_target_list_entry_sql99(node, tlist)
    }

    /// `findTargetlistEntrySQL99`: an expression, matched against the
    /// list ignoring implicit casts, else added as a junk column.
    fn find_target_list_entry_sql99(
        &mut self,
        node: &ast::Node,
        tlist: &mut Vec<TargetEntry>,
    ) -> Result<usize> {
        let expr = self.transform_expr(node)?;
        if let Some(i) = tlist
            .iter()
            .position(|te| *strip_implicit_coercions(&te.expr) == expr)
        {
            return Ok(i);
        }
        tlist.push(TargetEntry {
            expr,
            resno: tlist.len() as i16 + 1,
            resname: None,
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: true,
        });
        Ok(tlist.len() - 1)
    }

    /// An `unknown` literal in the list becomes `text`; the entry's type.
    fn resolve_unknown(&self, te: &mut TargetEntry) -> Result<Oid> {
        let restype = te.expr.typ();
        if restype != UNKNOWN {
            return Ok(restype);
        }
        let e = std::mem::replace(&mut te.expr, super::null_const(UNKNOWN));
        te.expr = self.cx.coerce_type(
            e,
            restype,
            TEXT,
            -1,
            CoercionContext::Implicit,
            CoercionForm::ImplicitCast,
            -1,
        )?;
        Ok(TEXT)
    }

    /// `addTargetToGroupList`: group (or DISTINCT) by entry `i` with its
    /// type's default equality and, if it has one, ordering.
    pub(super) fn add_target_to_group_list(
        &self,
        i: usize,
        grouplist: &mut Vec<SortGroupClause>,
        tlist: &mut [TargetEntry],
        location: i32,
    ) -> Result<()> {
        let restype = self.resolve_unknown(&mut tlist[i])?;
        let r = tlist[i].ressortgroupref;
        if r != 0 && grouplist.iter().any(|s| s.tle_sort_group_ref == r) {
            return Ok(());
        }
        let (lt, eq, _) = self.sort_group_operators(restype, false, false, location)?;
        grouplist.push(SortGroupClause {
            tle_sort_group_ref: assign_sort_group_ref(i, tlist),
            eqop: eq,
            sortop: lt,
            nulls_first: false,
        });
        Ok(())
    }

    /// `addTargetToSortList`.
    pub(super) fn add_target_to_sort_list(
        &self,
        i: usize,
        sortlist: &mut Vec<SortGroupClause>,
        tlist: &mut [TargetEntry],
        sb: &ast::SortBy,
    ) -> Result<()> {
        let restype = self.resolve_unknown(&mut tlist[i])?;
        let location = if sb.location >= 0 {
            sb.location
        } else {
            sb.node.location()
        };
        let (sortop, eqop, reverse) = match sb.sortby_dir {
            ast::SortByDir::Default | ast::SortByDir::Asc => {
                let (lt, eq, _) = self.sort_group_operators(restype, true, false, location)?;
                (lt, eq, false)
            }
            ast::SortByDir::Desc => {
                let (_, eq, gt) = self.sort_group_operators(restype, false, true, location)?;
                (gt, eq, true)
            }
            ast::SortByDir::Using => {
                let op = self
                    .cx
                    .oper(&sb.use_op, Some(restype), restype, sb.location)?;
                let props = self.ordering_op_properties(op.oid);
                let Some((family, intype, strategy)) = props else {
                    return Err(self.pos(
                        error!(
                            sqlstate::WRONG_OBJECT_TYPE,
                            "operator %s is not a valid ordering operator",
                            sb.use_op.last().unwrap()
                        )
                        .hint(
                            "Ordering operators must be \"<\" or \">\" members of btree operator families.",
                            vec![],
                        ),
                        sb.location,
                    ));
                };
                let eq = self
                    .cx
                    .cat
                    .amop(family, intype, intype, BT_EQUAL)
                    .map_or(0, |a| a.amopopr);
                (op.oid, eq, strategy == BT_GREATER)
            }
        };
        let nulls_first = match sb.sortby_nulls {
            ast::SortByNulls::Default => reverse,
            ast::SortByNulls::First => true,
            ast::SortByNulls::Last => false,
        };
        // targetIsInSortList
        let r = tlist[i].ressortgroupref;
        if r != 0
            && sortlist
                .iter()
                .any(|s| s.tle_sort_group_ref == r && s.sortop == sortop)
        {
            return Ok(());
        }
        sortlist.push(SortGroupClause {
            tle_sort_group_ref: assign_sort_group_ref(i, tlist),
            eqop,
            sortop,
            nulls_first,
        });
        Ok(())
    }

    /// `get_sort_group_operators` via the type's default btree (or, for
    /// equality, hash) opclass:
    /// `(lt, eq, gt)`.
    pub(super) fn sort_group_operators(
        &self,
        t: Oid,
        need_lt: bool,
        need_gt: bool,
        location: i32,
    ) -> Result<(Oid, Oid, Oid)> {
        let ops = sort_group_ops(self.cx.cat, t)?;
        if (need_lt && ops.0 == 0) || (need_gt && ops.2 == 0) {
            return Err(self.pos(
                error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "could not identify an ordering operator for type %s",
                    self.cx.format_type(t)
                )
                .hint(
                    "Use an explicit ordering operator or modify the query.",
                    vec![],
                ),
                location,
            ));
        }
        if ops.1 == 0 {
            return Err(self.pos(
                error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "could not identify an equality operator for type %s",
                    self.cx.format_type(t)
                ),
                location,
            ));
        }
        Ok(ops)
    }

    /// `get_ordering_op_properties`: (opfamily, opcintype, strategy) of a
    /// btree `<` or `>` operator.
    pub fn ordering_op_properties(&self, op: Oid) -> Option<(Oid, Oid, i16)> {
        ordering_op_properties(self.cx.cat, op)
    }
}

/// The default btree `<`, `=` and `>` operators of type `t` (0 if none;
/// equality falls back on the hash opclass, as typcache.c does).
pub(crate) fn sort_group_ops(cat: &catalog::CatalogSnapshot, t: Oid) -> Result<(Oid, Oid, Oid)> {
    let ops = cat
        .default_opclass(t, BTREE_AM_OID)?
        .and_then(|o| cat.opclass(o))
        .map(|o| {
            let get = |s| {
                cat.amop(o.opcfamily, o.opcintype, o.opcintype, s)
                    .map_or(0, |a| a.amopopr)
            };
            (get(BT_LESS), get(BT_EQUAL), get(BT_GREATER))
        })
        .unwrap_or((0, 0, 0));
    // typcache.c: equality from the hash opclass if btree has none.
    let mut ops = ops;
    if ops.1 == 0
        && let Some(o) = cat
            .default_opclass(t, HASH_AM_OID)?
            .and_then(|o| cat.opclass(o))
    {
        ops.1 = cat
            .amop(o.opcfamily, o.opcintype, o.opcintype, 1)
            .map_or(0, |a| a.amopopr);
    }
    // typcache.c array_element_has_* / record_fields_have_*: the array and
    // record operators only where the element / every field has them (an
    // anonymous record is assumed to).
    const ARRAY_OPS: (Oid, Oid, Oid) = (1072, 1070, 1073);
    const RECORD_OPS: (Oid, Oid, Oid) = (2990, 2988, 2991);
    let base = cat.base_type(t);
    let parts = if ops.0 == ARRAY_OPS.0 || ops.1 == ARRAY_OPS.1 {
        vec![cat.element_type(base)]
    } else if (ops.0 == RECORD_OPS.0 || ops.1 == RECORD_OPS.1) && base != catalog::pseudo::RECORD {
        let relid = cat.typ(base).map_or(0, |t| t.typrelid);
        (cat.columns(relid).iter())
            .filter(|a| !a.attisdropped)
            .map(|a| a.atttypid)
            .collect()
    } else {
        Vec::new()
    };
    let (mut eq, mut cmp) = (true, true);
    for p in parts.into_iter().filter(|&p| p != 0) {
        let o = sort_group_ops(cat, p)?;
        eq &= o.1 != 0;
        cmp &= o.0 != 0;
    }
    for (op, has, (a, r)) in [
        (&mut ops.0, cmp, (ARRAY_OPS.0, RECORD_OPS.0)),
        (&mut ops.1, eq, (ARRAY_OPS.1, RECORD_OPS.1)),
        (&mut ops.2, cmp, (ARRAY_OPS.2, RECORD_OPS.2)),
    ] {
        if !has && (*op == a || *op == r) {
            *op = 0;
        }
    }
    Ok(ops)
}

/// `setNamespaceLateralState`.
fn set_lateral_state(ns: &mut [NsItem], lateral_only: bool, lateral_ok: bool) {
    for n in ns {
        n.lateral_only = lateral_only;
        n.lateral_ok = lateral_ok;
    }
}

/// `locate_var_of_level`: where the first Var of query level `level`
/// (relative to `e`) is, if any.
pub(crate) fn locate_var_of_level(e: &Expr, level: u32) -> Option<i32> {
    let mut found = None;
    walk_expr(e, 0, &mut |n, depth| {
        if found.is_some() {
            return false;
        }
        if let Expr::Var(v) = n
            && v.varlevelsup == level + depth
        {
            found = Some(v.location.0);
        }
        true
    });
    found
}

impl ParseState<'_> {
    /// `transformDistinctClause` (SELECT DISTINCT): the ORDER BY items,
    /// then every other output column.
    pub fn transform_distinct_clause(
        &self,
        tlist: &mut [TargetEntry],
        sort: &[SortGroupClause],
    ) -> Result<Vec<SortGroupClause>> {
        let mut out = Vec::new();
        for sc in sort {
            let te = &tlist[crate::plan::sort_group_col(tlist, sc)];
            if te.resjunk {
                return Err(self.pos(
                    error!(
                        sqlstate::INVALID_COLUMN_REFERENCE,
                        "for SELECT DISTINCT, ORDER BY expressions must appear in select list"
                    ),
                    te.expr.location(),
                ));
            }
            out.push(sc.clone());
        }
        for i in 0..tlist.len() {
            if !tlist[i].resjunk {
                let loc = tlist[i].expr.location();
                self.add_target_to_group_list(i, &mut out, tlist, loc)?;
            }
        }
        if out.is_empty() {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "SELECT DISTINCT must have at least one column"
            ));
        }
        Ok(out)
    }

    /// `transformDistinctOnClause`: the DISTINCT ON items, taking the
    /// semantics of a matching ORDER BY prefix.
    pub fn transform_distinct_on_clause(
        &mut self,
        items: &[ast::Node],
        tlist: &mut Vec<TargetEntry>,
        sort: &[SortGroupClause],
    ) -> Result<Vec<SortGroupClause>> {
        let mut refs = Vec::new();
        self.with_kind(ExprKind::DistinctOn, |ps| {
            for d in items {
                let i = ps.find_target_list_entry_sql92(d, tlist, "DISTINCT ON")?;
                refs.push(assign_sort_group_ref(i, tlist));
            }
            Ok(())
        })?;
        let mismatch = |ps: &Self, loc: i32| {
            ps.pos(
                error!(
                    sqlstate::INVALID_COLUMN_REFERENCE,
                    "SELECT DISTINCT ON expressions must match initial ORDER BY expressions"
                ),
                loc,
            )
        };
        let mut out: Vec<SortGroupClause> = Vec::new();
        let mut skipped = false;
        for sc in sort {
            if let Some(k) = refs.iter().position(|&r| r == sc.tle_sort_group_ref) {
                if skipped {
                    return Err(mismatch(self, items[k].location()));
                }
                out.push(sc.clone());
            } else {
                skipped = true;
            }
        }
        for (d, &r) in items.iter().zip(&refs) {
            if out.iter().any(|s| s.tle_sort_group_ref == r) {
                continue;
            }
            if skipped {
                return Err(mismatch(self, d.location()));
            }
            let i = tlist.iter().position(|t| t.ressortgroupref == r).unwrap();
            self.add_target_to_group_list(i, &mut out, tlist, d.location())?;
        }
        Ok(out)
    }
}

/// `assignSortGroupRef`: entry `i`'s ressortgroupref, set if it has none.
pub(super) fn assign_sort_group_ref(i: usize, tlist: &mut [TargetEntry]) -> u32 {
    if tlist[i].ressortgroupref == 0 {
        tlist[i].ressortgroupref = tlist.iter().map(|t| t.ressortgroupref).max().unwrap_or(0) + 1;
    }
    tlist[i].ressortgroupref
}

/// `get_ordering_op_properties` (lsyscache.c).
pub(crate) fn ordering_op_properties(
    cat: &catalog::CatalogSnapshot,
    op: Oid,
) -> Option<(Oid, Oid, i16)> {
    cat.amops_of(op)
        .find(|a| {
            a.amopmethod == BTREE_AM_OID
                && (a.amopstrategy == BT_LESS || a.amopstrategy == BT_GREATER)
                && a.amoplefttype == a.amoprighttype
        })
        .map(|a| (a.amopfamily, a.amoplefttype, a.amopstrategy))
}

/// `checkNameSpaceConflicts`.
fn check_namespace_conflicts(ps: &ParseState, ns1: &[NsItem], ns2: &[NsItem]) -> Result<()> {
    for a in ns1.iter().filter(|n| n.rel_visible) {
        for b in ns2.iter().filter(|n| n.rel_visible) {
            if a.names.aliasname != b.names.aliasname {
                continue;
            }
            let (r1, r2) = (&ps.rtable[a.rtindex - 1], &ps.rtable[b.rtindex - 1]);
            if let (RteKind::Relation { relid: x, .. }, RteKind::Relation { relid: y, .. }) =
                (&r1.kind, &r2.kind)
                && r1.alias.is_none()
                && r2.alias.is_none()
                && x != y
            {
                continue;
            }
            return Err(error!(
                sqlstate::DUPLICATE_ALIAS,
                "table name \"%s\" specified more than once", &a.names.aliasname
            ));
        }
    }
    Ok(())
}

impl ParseState<'_> {
    /// `transformRangeFunction` + `addRangeTableEntryForFunction`. Every
    /// FROM function may read the FROM items before it (implicit LATERAL).
    fn transform_range_function(
        &mut self,
        rf: &ast::RangeFunction,
    ) -> Result<(JoinNode, NsItem, Vec<NsItem>)> {
        // `unnest(a, b, ...)` is `ROWS FROM (unnest(a), unnest(b), ...)`.
        let mut items: Vec<(ast::Node, &[ast::ColumnDef])> = Vec::new();
        for (i, f) in rf.functions.iter().enumerate() {
            let cdl = rf.function_coldeflists.get(i).map_or(&[][..], |l| &l[..]);
            match f {
                ast::Node::FuncCall(fc)
                    if fc.funcname.len() == 1
                        && fc.funcname[0] == "unnest"
                        && fc.args.len() > 1
                        && fc.agg_order.is_empty()
                        && fc.agg_filter.is_none()
                        && fc.over.is_none()
                        && !fc.agg_star
                        && !fc.agg_distinct
                        && !fc.func_variadic
                        && cdl.is_empty() =>
                {
                    for a in &fc.args {
                        items.push((
                            ast::Node::FuncCall(Box::new(ast::FuncCall {
                                funcname: vec!["pg_catalog".into(), "unnest".into()],
                                args: vec![a.clone()],
                                agg_order: Vec::new(),
                                agg_filter: None,
                                over: None,
                                ignore_nulls: 0,
                                agg_within_group: false,
                                agg_star: false,
                                agg_distinct: false,
                                func_variadic: false,
                                funcformat: ast::CoercionForm::ExplicitCall,
                                location: fc.location,
                            })),
                            &[],
                        ));
                    }
                }
                _ => items.push((f.clone(), cdl)),
            }
        }
        if !rf.coldeflist.is_empty() && items.len() != 1 && !rf.is_rowsfrom {
            return Err(self.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "UNNEST() with multiple arguments cannot have a column definition list"
                )
                .hint(
                    "Use separate UNNEST() calls inside ROWS FROM(), and attach a column definition list to each one.",
                    vec![],
                ),
                rf.coldeflist[0].location,
            ));
        }
        let nfuncs = items.len();
        let mut functions = Vec::new();
        let mut cols: Vec<(String, Oid, i32, Oid)> = Vec::new();
        let mut first_name = None;
        for (f, item_cdl) in &items {
            let before = self.srf_count;
            let mut e = self.with_kind(ExprKind::FromFunction, |ps| ps.transform_expr(f))?;
            if self.srf_count != before
                && !(self.srf_count == before + 1 && matches!(&e, Expr::Func(x) if x.funcretset))
            {
                return Err(self.pos(
                    error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "set-returning functions must appear at top level of FROM"
                    ),
                    self.last_srf,
                ));
            }
            super::collate::assign_expr_collations(self.cx.cat, &mut e);
            let funcname = super::target::figure_colname(f);
            let coldeflist = match *item_cdl {
                l if !l.is_empty() => {
                    if !rf.coldeflist.is_empty() {
                        return Err(self.pos(
                            error!(
                                sqlstate::SYNTAX_ERROR,
                                "multiple column definition lists are not allowed for the same function"
                            ),
                            rf.coldeflist[0].location,
                        ));
                    }
                    l
                }
                _ => rf.coldeflist.as_slice(),
            };
            let fcols = self.function_columns(&e, &funcname, rf, nfuncs, coldeflist)?;
            first_name.get_or_insert(funcname);
            functions.push(RangeTblFunction {
                funcexpr: e,
                colcount: fcols.len(),
                coldefs: if coldeflist.is_empty() {
                    Vec::new()
                } else {
                    fcols.iter().map(|c| (c.0.clone(), c.1, c.2)).collect()
                },
            });
            cols.extend(fcols);
        }
        if rf.ordinality {
            cols.push(("ordinality".into(), INT8, -1, 0));
        }
        let alias = rf.alias.as_ref().map(|a| Alias {
            aliasname: a.aliasname.clone(),
            colnames: a.colnames.clone().into(),
        });
        let aliasname = alias
            .as_ref()
            .map_or(first_name.unwrap_or_default(), |a| a.aliasname.clone());
        let aliases = alias.as_ref().map_or(&[][..], |a| &a.colnames[..]);
        // buildRelationAliases: dropped columns (type 0) take no alias
        let live = cols.iter().filter(|c| c.1 != 0).count();
        if aliases.len() > live {
            return Err(error!(
                sqlstate::INVALID_COLUMN_REFERENCE,
                "table \"%s\" has %d columns available but %d columns specified",
                &aliasname,
                live,
                aliases.len()
            ));
        }
        let mut next_alias = aliases.iter();
        let colnames: Vec<String> = (cols.iter())
            .map(|c| match c.1 {
                0 => String::new(),
                _ => next_alias.next().unwrap_or(&c.0).clone(),
            })
            .collect();
        let eref = Alias {
            aliasname,
            colnames: colnames.into(),
        };
        let rtindex = self.rtable.len() + 1;
        let columns = cols
            .iter()
            .enumerate()
            .map(|(i, c)| (c.1 != 0).then(|| super::var(rtindex, i as i16 + 1, c.1, c.2, c.3)))
            .collect::<Vec<_>>()
            .into();
        // transformRangeFunction: LATERAL written, or it reads earlier items
        if rf.lateral
            || functions
                .iter()
                .any(|f| f.funcexpr.vars().iter().any(|v| v.varlevelsup == 0))
        {
            self.lateral.push(rtindex);
        }
        self.add_rte(RangeTblEntry {
            kind: RteKind::Function {
                functions,
                ordinality: rf.ordinality,
            },
            alias,
            eref: eref.clone(),
            security_barrier: false,
            security_quals: Vec::new(),
            perm: None,
            tablesample: None,
        });
        let ns = NsItem {
            rtindex,
            names: eref.into(),
            columns,
            rel_visible: true,
            cols_visible: true,
            lateral_only: false,
            lateral_ok: true,
            returning: Default::default(),
            dontexpand: 0,
        };
        Ok((JoinNode::Rel(rtindex), ns.clone(), vec![ns]))
    }

    /// A FROM function's result columns (`get_expr_result_type` and the
    /// coldeflist checks): (name, type, typmod, collation).
    fn function_columns(
        &self,
        e: &Expr,
        funcname: &str,
        rf: &ast::RangeFunction,
        nfuncs: usize,
        coldeflist: &[ast::ColumnDef],
    ) -> Result<Vec<(String, Oid, i32, Oid)>> {
        let cat = self.cx.cat;
        // OUT parameters (build_function_result_tupdesc_t).
        let mut outs: Vec<(String, Oid)> = Vec::new();
        if let Expr::Func(f) = e
            && let Some(p) = cat.proc(f.funcid)
            && let (Some(modes), Some(types)) = (&p.proargmodes, &p.proallargtypes)
        {
            for (i, m) in modes.iter().enumerate() {
                if matches!(m, b'o' | b'b' | b't') {
                    let name = p
                        .proargnames
                        .as_ref()
                        .and_then(|n| n.get(i))
                        .filter(|n| !n.is_empty())
                        .cloned()
                        .unwrap_or_default();
                    outs.push((name, types[i]));
                }
            }
        }
        let rettype = e.typ();
        let composite = outs.len() > 1;
        let record = rettype == catalog::pseudo::RECORD && !composite;
        let cdl_loc = coldeflist.first().map_or(-1, |c| c.location);
        if !coldeflist.is_empty() {
            let msg = if record {
                // TYPEFUNC_RECORD: the column definition list is the row type.
                let mut cols = Vec::new();
                for c in coldeflist {
                    let (t, m) = self.typename_type_id_and_mod(&c.type_name)?;
                    let coll = cat.typ(t).map_or(0, |t| t.typcollation);
                    cols.push((c.colname.clone(), t, m, coll));
                }
                return Ok(cols);
            } else if composite {
                "a column definition list is redundant for a function with OUT parameters"
            } else if self.cx.is_complex(rettype) {
                "a column definition list is redundant for a function returning a named composite type"
            } else {
                "a column definition list is only allowed for functions returning \"record\""
            };
            let e =
                errors::PgError::new(errors::Severity::Error, sqlstate::SYNTAX_ERROR, msg, vec![]);
            return Err(self.pos(e, cdl_loc));
        }
        if record {
            return Err(self.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "a column definition list is required for functions returning \"record\""
                ),
                e.location(),
            ));
        }
        if composite {
            if outs.iter().any(|o| super::coerce::is_polymorphic(o.1)) {
                // resolve_polymorphic_tupdesc: from the actual arguments.
                let Expr::Func(f) = e else {
                    return Err(self.pos(not_supported("polymorphic OUT parameters"), e.location()));
                };
                let args = crate::exec::expr::expand_function_arguments(cat, f)?;
                let actual: Vec<Oid> = args.iter().map(Expr::typ).collect();
                let declared = cat
                    .proc(f.funcid)
                    .map_or(Vec::new(), |p| p.proargtypes.clone());
                for o in &mut outs {
                    if super::coerce::is_polymorphic(o.1) {
                        o.1 = self.cx.enforce_generic_type_consistency(
                            &actual,
                            &mut declared.clone(),
                            o.1,
                        )?;
                    }
                }
            }
            return Ok(outs
                .into_iter()
                .enumerate()
                .map(|(i, (n, t))| {
                    let n = if n.is_empty() {
                        format!("column{}", i + 1)
                    } else {
                        n
                    };
                    let coll = cat.typ(t).map_or(0, |t| t.typcollation);
                    (n, t, -1, coll)
                })
                .collect());
        }
        if self.cx.is_complex(rettype) {
            // a dropped column stays as ("", 0): attnos keep their places
            let relid = cat.typ(cat.base_type(rettype)).map_or(0, |t| t.typrelid);
            return Ok(cat
                .columns(relid)
                .iter()
                .map(|a| match a.attisdropped {
                    true => (String::new(), 0, -1, 0),
                    false => (a.attname.clone(), a.atttypid, a.atttypmod, a.attcollation),
                })
                .collect());
        }
        let pseudo = cat.typ(rettype).is_some_and(|t| t.typtype == b'p');
        if pseudo && rettype != VOID && rettype != CSTRING {
            return Err(self.pos(
                error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "function \"%s\" in FROM has unsupported return type %s",
                    funcname,
                    self.cx.format_type(rettype)
                ),
                e.location(),
            ));
        }
        // chooseScalarFunctionAlias
        let name = match (outs.first(), &rf.alias) {
            (Some((n, _)), _) if !n.is_empty() => n.clone(),
            (_, Some(a)) if nfuncs == 1 => a.aliasname.clone(),
            _ => funcname.to_string(),
        };
        Ok(vec![(name, rettype, e.typmod(), e.collation())])
    }
}

const BTINRANGE_PROC: i16 = 3;

impl ParseState<'_> {
    /// `transformWindowDefinitions`: each WINDOW clause entry and OVER
    /// specification, with the SQL:2008 rules for windows built on a
    /// named one (`refname`).
    pub fn transform_window_definitions(
        &mut self,
        tlist: &mut Vec<TargetEntry>,
    ) -> Result<Vec<WindowClause>> {
        use ast::{
            FRAMEOPTION_DEFAULTS, FRAMEOPTION_END_OFFSET_FOLLOWING,
            FRAMEOPTION_END_OFFSET_PRECEDING, FRAMEOPTION_GROUPS, FRAMEOPTION_RANGE,
            FRAMEOPTION_START_OFFSET_FOLLOWING, FRAMEOPTION_START_OFFSET_PRECEDING,
        };
        let defs = std::mem::take(&mut self.windowdefs);
        let mut out: Vec<WindowClause> = Vec::new();
        for (i, d) in defs.iter().enumerate() {
            let err = |ps: &Self, e: errors::PgError| ps.pos(e, d.location);
            if let Some(name) = &d.name
                && out.iter().any(|w| w.name.as_ref() == Some(name))
            {
                return Err(err(
                    self,
                    error!(
                        sqlstate::WINDOWING_ERROR,
                        "window \"%s\" is already defined", name
                    ),
                ));
            }
            let refwc = match &d.refname {
                Some(r) => match out.iter().find(|w| w.name.as_ref() == Some(r)) {
                    Some(w) => Some(w.clone()),
                    None => {
                        return Err(err(
                            self,
                            error!(
                                sqlstate::UNDEFINED_OBJECT,
                                "window \"%s\" does not exist", r
                            ),
                        ));
                    }
                },
                None => None,
            };
            let order = self.transform_sort_clause_kind(
                &d.order_clause,
                tlist,
                true,
                ExprKind::WindowOrder,
            )?;
            let partition = self.transform_group_clause_kind(
                &d.partition_clause,
                tlist,
                &order,
                ExprKind::WindowPartition,
            )?;
            let refname = d.refname.clone().unwrap_or_default();
            let (partition_clause, order_clause, copied_order) = match &refwc {
                Some(r) => {
                    if !partition.is_empty() {
                        return Err(err(
                            self,
                            error!(
                                sqlstate::WINDOWING_ERROR,
                                "cannot override PARTITION BY clause of window \"%s\"", &refname
                            ),
                        ));
                    }
                    if !order.is_empty() && !r.order_clause.is_empty() {
                        return Err(err(
                            self,
                            error!(
                                sqlstate::WINDOWING_ERROR,
                                "cannot override ORDER BY clause of window \"%s\"", &refname
                            ),
                        ));
                    }
                    if order.is_empty() {
                        (r.partition_clause.clone(), r.order_clause.clone(), true)
                    } else {
                        (r.partition_clause.clone(), order, false)
                    }
                }
                None => (partition, order, false),
            };
            if let Some(r) = &refwc
                && r.frame_options != FRAMEOPTION_DEFAULTS
            {
                let mut e = error!(
                    sqlstate::WINDOWING_ERROR,
                    "cannot copy window \"%s\" because it has a frame clause", &refname
                );
                // Just OVER (w): say how to fix it.
                if d.name.is_none()
                    && d.order_clause.is_empty()
                    && d.frame_options == FRAMEOPTION_DEFAULTS
                {
                    e = e.hint("Omit the parentheses in this OVER clause.", vec![]);
                }
                return Err(err(self, e));
            }
            let opts = d.frame_options;
            let mut wc = WindowClause {
                name: d.name.clone(),
                refname: d.refname.clone(),
                partition_clause,
                order_clause,
                frame_options: opts,
                start_offset: None,
                end_offset: None,
                start_in_range_func: 0,
                end_in_range_func: 0,
                in_range_coll: 0,
                in_range_asc: false,
                in_range_nulls_first: false,
                winref: i as u32 + 1,
                copied_order,
            };
            let offsets = FRAMEOPTION_START_OFFSET_PRECEDING
                | FRAMEOPTION_START_OFFSET_FOLLOWING
                | FRAMEOPTION_END_OFFSET_PRECEDING
                | FRAMEOPTION_END_OFFSET_FOLLOWING;
            let mut range_type = None;
            if opts & FRAMEOPTION_RANGE != 0 && opts & offsets != 0 {
                if wc.order_clause.len() != 1 {
                    return Err(err(
                        self,
                        error!(
                            sqlstate::WINDOWING_ERROR,
                            "RANGE with offset PRECEDING/FOLLOWING requires exactly one ORDER BY column"
                        ),
                    ));
                }
                let sc = &wc.order_clause[0];
                let key = &tlist[crate::plan::sort_group_col(tlist, sc)].expr;
                let (family, intype, strategy) =
                    self.ordering_op_properties(sc.sortop).ok_or_else(|| {
                        error!(
                            sqlstate::INTERNAL_ERROR,
                            "operator %u is not a valid ordering operator", sc.sortop
                        )
                    })?;
                wc.in_range_coll = key.collation();
                wc.in_range_asc = strategy != BT_GREATER;
                wc.in_range_nulls_first = sc.nulls_first;
                range_type = Some((family, intype));
            }
            if opts & FRAMEOPTION_GROUPS != 0 && wc.order_clause.is_empty() {
                return Err(err(
                    self,
                    error!(
                        sqlstate::WINDOWING_ERROR,
                        "GROUPS mode requires an ORDER BY clause"
                    ),
                ));
            }
            if let Some(n) = &d.start_offset {
                let (e, f) = self.transform_frame_offset(opts, range_type, n)?;
                wc.start_offset = Some(e);
                wc.start_in_range_func = f;
            }
            if let Some(n) = &d.end_offset {
                let (e, f) = self.transform_frame_offset(opts, range_type, n)?;
                wc.end_offset = Some(e);
                wc.end_in_range_func = f;
            }
            out.push(wc);
        }
        Ok(out)
    }

    /// `transformFrameOffset`: ROWS and GROUPS offsets are bigint; a RANGE
    /// offset takes the type of the `in_range` function chosen for the
    /// ORDER BY column's opfamily (returned too).
    fn transform_frame_offset(
        &mut self,
        opts: i32,
        range_type: Option<(Oid, Oid)>,
        n: &ast::Node,
    ) -> Result<(Expr, Oid)> {
        let (e, construct, func) = if opts & ast::FRAMEOPTION_ROWS != 0 {
            let e = self.with_kind(ExprKind::WindowFrameRows, |ps| ps.transform_expr(n))?;
            (self.cx.coerce_to_specific_type(e, INT8, "ROWS")?, "ROWS", 0)
        } else if opts & ast::FRAMEOPTION_RANGE != 0 {
            let (family, intype) = range_type.expect("RANGE offset needs its ORDER BY column");
            let e = self.with_kind(ExprKind::WindowFrameRange, |ps| ps.transform_expr(n))?;
            let t = e.typ();
            let preferred = if t != UNKNOWN { t } else { intype };
            let mut procs: Vec<&catalog::PgAmproc> = self
                .cx
                .cat
                .rows
                .amproc
                .iter()
                .filter(|a| {
                    a.amprocfamily == family
                        && a.amproclefttype == intype
                        && a.amprocnum == BTINRANGE_PROC
                })
                .collect();
            procs.sort_by_key(|a| a.amprocrighttype);
            let (mut nmatches, mut selected) = (0, None::<(Oid, Oid)>);
            for a in &procs {
                if !self
                    .cx
                    .can_coerce_type(&[t], &[a.amprocrighttype], CoercionContext::Implicit)
                {
                    continue;
                }
                nmatches += 1;
                if selected.is_none_or(|(st, _)| st != preferred) {
                    selected = Some((a.amprocrighttype, a.amproc));
                }
            }
            let loc = e.location();
            let col = self.cx.format_type(intype);
            if procs.is_empty() {
                return Err(self.pos(
                    error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "RANGE with offset PRECEDING/FOLLOWING is not supported for column type %s",
                        col
                    ),
                    loc,
                ));
            }
            let Some((st, f)) = selected else {
                return Err(self.pos(
                    error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "RANGE with offset PRECEDING/FOLLOWING is not supported for column type %s and offset type %s",
                        col,
                        self.cx.format_type(t)
                    )
                    .hint("Cast the offset value to an appropriate type.", vec![]),
                    loc,
                ));
            };
            if nmatches != 1 && st != preferred {
                return Err(self.pos(
                    error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "RANGE with offset PRECEDING/FOLLOWING has multiple interpretations for column type %s and offset type %s",
                        col,
                        self.cx.format_type(t)
                    )
                    .hint("Cast the offset value to the exact intended type.", vec![]),
                    loc,
                ));
            }
            (self.cx.coerce_to_specific_type(e, st, "RANGE")?, "RANGE", f)
        } else {
            let e = self.with_kind(ExprKind::WindowFrameGroups, |ps| ps.transform_expr(n))?;
            (
                self.cx.coerce_to_specific_type(e, INT8, "GROUPS")?,
                "GROUPS",
                0,
            )
        };
        // checkExprIsVarFree
        if let Some(loc) = locate_var_of_level(&e, 0) {
            return Err(self.pos(
                error!(
                    sqlstate::INVALID_COLUMN_REFERENCE,
                    "argument of %s must not contain variables", construct
                ),
                loc,
            ));
        }
        Ok((e, func))
    }
}

/// A GROUP BY item after `flatten_grouping_sets`.
pub(super) enum Flat<'a> {
    Expr(&'a ast::Node),
    /// An implicit row `(a, b)`: expressions only.
    List(Vec<Flat<'a>>),
    Set(ast::GroupingSetKind, Vec<Flat<'a>>, i32),
}

fn simple_set(refs: Vec<u32>, location: i32) -> GroupingSet {
    GroupingSet {
        kind: ast::GroupingSetKind::Simple,
        content: Vec::new(),
        refs,
        location: Loc(location),
    }
}

/// `flatten_grouping_sets` on a list: nested lists are concatenated,
/// top-level empty sets dropped.
fn flatten_list<'a>(items: &'a [ast::Node], toplevel: bool, has: &mut bool) -> Vec<Flat<'a>> {
    let mut out = Vec::new();
    for n in items {
        match flatten(n, toplevel, has) {
            Some(Flat::List(v)) => out.extend(v),
            Some(f) => out.push(f),
            None => {}
        }
    }
    out
}

/// `flatten_grouping_sets` (parse_clause.c); `None` is NIL.
fn flatten<'a>(n: &'a ast::Node, toplevel: bool, has: &mut bool) -> Option<Flat<'a>> {
    match n {
        ast::Node::RowExpr(r) if r.row_format == CoercionForm::ImplicitCast => {
            Some(Flat::List(flatten_list(&r.args, false, &mut false)))
        }
        ast::Node::GroupingSet(g) => {
            if toplevel {
                *has = true;
            }
            if toplevel && g.kind == ast::GroupingSetKind::Empty {
                return None;
            }
            let mut set = Vec::new();
            for c in &g.content {
                let f = flatten(c, false, &mut false);
                match (c, f) {
                    (
                        ast::Node::GroupingSet(ast::GroupingSet {
                            kind: ast::GroupingSetKind::Sets,
                            ..
                        }),
                        Some(Flat::List(v)),
                    ) => set.extend(v),
                    (_, Some(f)) => set.push(f),
                    (_, None) => {}
                }
            }
            if toplevel || g.kind != ast::GroupingSetKind::Sets {
                Some(Flat::Set(g.kind, set, g.location))
            } else {
                Some(Flat::List(set))
            }
        }
        _ => Some(Flat::Expr(n)),
    }
}
