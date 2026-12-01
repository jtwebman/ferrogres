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
        match item {
            TableRef::RangeVar(rv) => {
                let ns = match self.cte_reference(rv)? {
                    Some(ns) => ns,
                    None => self.add_relation(rv)?,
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
                    colnames: a.colnames.clone(),
                });
                let mut eref = alias.clone().unwrap_or(Alias {
                    aliasname: "unnamed_subquery".into(),
                    colnames: Vec::new(),
                });
                let naliases = eref.colnames.len();
                let outputs: Vec<&TargetEntry> =
                    sub.target_list.iter().filter(|t| !t.resjunk).collect();
                for te in outputs.iter().skip(naliases) {
                    eref.colnames.push(te.resname.clone().unwrap_or_default());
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
                    .collect();
                let visible = alias.is_some();
                self.add_rte(RangeTblEntry {
                    kind: RteKind::Subquery(Box::new(sub)),
                    alias,
                    eref: eref.clone(),
                });
                let ns = NsItem {
                    rtindex,
                    names: eref,
                    columns,
                    rel_visible: visible,
                    cols_visible: true,
                    lateral_only: false,
                    lateral_ok: true,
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
            TableRef::JoinExpr(j) => self.transform_join(j),
            _ => Err(not_supported("this FROM item")),
        }
    }

    fn transform_join(&mut self, j: &ast::JoinExpr) -> Result<(JoinNode, NsItem, Vec<NsItem>)> {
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
                lvars.push(l_ns.columns[li].clone().unwrap());
                rvars.push(r_ns.columns[ri].clone().unwrap());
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
        // extractRemainingColumns
        for (ns, used) in [(&l_ns, &l_used), (&r_ns, &r_used)] {
            for (i, c) in ns.names.colnames.iter().enumerate() {
                if c.is_empty() || used.contains(&i) {
                    continue;
                }
                res_colnames.push(c.clone());
                res_columns.push(ns.columns[i].clone());
            }
        }
        let rtindex = self.add_rte(RangeTblEntry {
            kind: RteKind::Join {
                jointype: j.jointype,
                aliasvars: res_columns.iter().flatten().cloned().collect(),
            },
            alias: j.alias.as_ref().map(|a| Alias {
                aliasname: a.aliasname.clone(),
                colnames: a.colnames.clone(),
            }),
            eref: Alias {
                aliasname: j
                    .alias
                    .as_ref()
                    .map_or("unnamed_join".into(), |a| a.aliasname.clone()),
                colnames: res_colnames.clone(),
            },
        });
        if j.join_using_alias.is_some() {
            return Err(not_supported("JOIN USING aliases"));
        }
        let mut names = Alias {
            aliasname: "unnamed_join".into(),
            colnames: res_colnames,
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
            for (c, n) in names.colnames.iter_mut().zip(&a.colnames) {
                *c = n.clone();
            }
        }
        let ns = NsItem {
            rtindex,
            names,
            columns: res_columns,
            rel_visible: j.alias.is_some(),
            cols_visible: true,
            lateral_only: false,
            lateral_ok: true,
        };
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
            JoinType::Full => {
                let mut e = Expr::Coalesce(CoalesceExpr {
                    coalescetype: outtype,
                    coalescecollid: 0,
                    args: vec![l, r],
                    location: Loc(-1),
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
            _ => ExprKind::Where,
        };
        let e = self.with_kind(kind, |ps| ps.transform_expr(c))?;
        Ok(Some(self.cx.coerce_to_boolean(e, construct)?))
    }

    /// LIMIT and OFFSET (`transformLimitClause`).
    pub fn transform_limits(&mut self, s: &ast::SelectStmt, q: &mut Query) -> Result<()> {
        if s.limit_option == ast::LimitOption::WithTies {
            return Err(not_supported("WITH TIES"));
        }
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
        self.with_kind(ExprKind::OrderBy, |ps| {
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

    /// `transformGroupClause` (no grouping sets: the parser has none).
    pub fn transform_group_clause(
        &mut self,
        items: &[ast::Node],
        tlist: &mut Vec<TargetEntry>,
        sort: &[SortGroupClause],
    ) -> Result<Vec<SortGroupClause>> {
        self.with_kind(ExprKind::GroupBy, |ps| {
            let mut out: Vec<SortGroupClause> = Vec::new();
            let mut seen = Vec::new();
            for g in items {
                if let ast::Node::GroupingSet(s) = g {
                    return Err(ps.pos(not_supported("grouping sets"), s.location));
                }
                // transformGroupClauseExpr
                let i = ps.find_target_list_entry_sql92(g, tlist, "GROUP BY")?;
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
    fn add_target_to_sort_list(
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
            tlist[i].expr.location()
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
        let cat = self.cx.cat;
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
            });
            cols.extend(fcols);
        }
        if rf.ordinality {
            cols.push(("ordinality".into(), INT8, -1, 0));
        }
        let alias = rf.alias.as_ref().map(|a| Alias {
            aliasname: a.aliasname.clone(),
            colnames: a.colnames.clone(),
        });
        let aliasname = alias
            .as_ref()
            .map_or(first_name.unwrap_or_default(), |a| a.aliasname.clone());
        let aliases = alias.as_ref().map_or(&[][..], |a| &a.colnames[..]);
        if aliases.len() > cols.len() {
            return Err(error!(
                sqlstate::INVALID_COLUMN_REFERENCE,
                "table \"%s\" has %d columns available but %d columns specified",
                &aliasname,
                cols.len(),
                aliases.len()
            ));
        }
        let colnames: Vec<String> = cols
            .iter()
            .enumerate()
            .map(|(i, c)| aliases.get(i).unwrap_or(&c.0).clone())
            .collect();
        let eref = Alias {
            aliasname,
            colnames,
        };
        let rtindex = self.rtable.len() + 1;
        let columns = cols
            .iter()
            .enumerate()
            .map(|(i, c)| Some(super::var(rtindex, i as i16 + 1, c.1, c.2, c.3)))
            .collect();
        self.add_rte(RangeTblEntry {
            kind: RteKind::Function {
                functions,
                ordinality: rf.ordinality,
            },
            alias,
            eref: eref.clone(),
        });
        let ns = NsItem {
            rtindex,
            names: eref,
            columns,
            rel_visible: true,
            cols_visible: true,
            lateral_only: false,
            lateral_ok: true,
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
                return Err(self.pos(not_supported("column definition lists"), cdl_loc));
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
                return Err(self.pos(not_supported("polymorphic OUT parameters"), e.location()));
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
            return Err(self.pos(
                not_supported("functions returning composite types in FROM"),
                e.location(),
            ));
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
