//! Target lists: src/backend/parser/parse_target.c.

use super::coerce::CoercionContext;
use super::{NsItem, ParseState};
use crate::exec::typeio::oid::UNKNOWN;
use crate::nodes::*;
use errors::{Result, error, sqlstate};
use parser::ast::{self, CoercionForm, Node};
use types::typoid::TEXT;

/// `FigureIndexColname`: the column name for an index expression, if a
/// good one can be picked.
pub(crate) fn figure_index_colname(n: &Node) -> Option<String> {
    figure_colname_internal(n).filter(|r| r.1 > 0).map(|r| r.0)
}

/// `FigureColnameInternal`: (name, strength).
fn figure_colname_internal(n: &Node) -> Option<(String, u8)> {
    use ast::SqlValueFunctionOp::*;
    let s = |x: &str, st| Some((x.to_string(), st));
    match n {
        Node::ColumnRef(c) => c.fields.iter().rev().find_map(|f| match f {
            ast::ColumnField::String(s) => Some((s.clone(), 2)),
            ast::ColumnField::AStar => None,
        }),
        Node::AIndirection(ind) => ind
            .indirection
            .iter()
            .rev()
            .find_map(|i| match i {
                ast::IndirectionEl::String(s) => Some((s.clone(), 2)),
                _ => None,
            })
            .or_else(|| figure_colname_internal(&ind.arg)),
        Node::FuncCall(f) => s(f.funcname.last().unwrap(), 2),
        Node::MergeSupportFunc(_) => s("merge_action", 2),
        Node::GroupingFunc(_) => s("grouping", 2),
        Node::JsonObjectConstructor(_) => s("json_object", 2),
        Node::JsonArrayConstructor(_) | Node::JsonArrayQueryConstructor(_) => s("json_array", 2),
        Node::JsonArrayAgg(_) => s("json_arrayagg", 2),
        Node::JsonObjectAgg(_) => s("json_objectagg", 2),
        Node::JsonParseExpr(_) => s("json", 2),
        Node::JsonScalarExpr(_) => s("json_scalar", 2),
        Node::JsonSerializeExpr(_) => s("json_serialize", 2),
        // SQL/XML functions act like regular functions
        Node::XmlExpr(x) => match x.op {
            ast::XmlExprOp::Concat => s("xmlconcat", 2),
            ast::XmlExprOp::Element => s("xmlelement", 2),
            ast::XmlExprOp::Forest => s("xmlforest", 2),
            ast::XmlExprOp::Parse => s("xmlparse", 2),
            ast::XmlExprOp::Pi => s("xmlpi", 2),
            ast::XmlExprOp::Root => s("xmlroot", 2),
            ast::XmlExprOp::Serialize => s("xmlserialize", 2),
            ast::XmlExprOp::Document => None,
        },
        Node::XmlSerialize(_) => s("xmlserialize", 2),
        Node::JsonFuncExpr(f) => s(
            match f.op {
                ast::JsonExprOp::Exists => "json_exists",
                ast::JsonExprOp::Query => "json_query",
                _ => "json_value",
            },
            2,
        ),
        Node::AExpr(a) if a.kind == ast::AExprKind::Nullif => s("nullif", 2),
        Node::TypeCast(tc) => match figure_colname_internal(&tc.arg) {
            Some(r) if r.1 > 1 => Some(r),
            _ => s(tc.type_name.names.last().unwrap(), 1),
        },
        Node::CollateClause(c) => c.arg.as_ref().and_then(figure_colname_internal),
        Node::SubLink(sl) => match sl.sub_link_type {
            ast::SubLinkType::Exists => s("exists", 2),
            ast::SubLinkType::Array => s("array", 2),
            ast::SubLinkType::Expr => sl
                .subselect
                .target_list
                .first()
                .and_then(|t| {
                    t.name.clone().or_else(|| {
                        t.val
                            .as_ref()
                            .and_then(figure_colname_internal)
                            .map(|x| x.0)
                    })
                })
                .map(|n| (n, 2)),
            _ => None,
        },
        Node::CaseExpr(c) => match c.defresult.as_ref().and_then(figure_colname_internal) {
            Some(r) if r.1 > 1 => Some(r),
            _ => s("case", 1),
        },
        Node::AArrayExpr(_) => s("array", 2),
        Node::RowExpr(_) => s("row", 2),
        Node::CoalesceExpr(_) => s("coalesce", 2),
        Node::MinMaxExpr(m) => match m.op {
            ast::MinMaxOp::IsGreatest => s("greatest", 2),
            ast::MinMaxOp::IsLeast => s("least", 2),
        },
        Node::SqlValueFunction(f) => s(
            match f.op {
                CurrentDate => "current_date",
                CurrentTime | CurrentTimeN => "current_time",
                CurrentTimestamp | CurrentTimestampN => "current_timestamp",
                Localtime | LocaltimeN => "localtime",
                Localtimestamp | LocaltimestampN => "localtimestamp",
                CurrentRole => "current_role",
                CurrentUser => "current_user",
                User => "user",
                SessionUser => "session_user",
                CurrentCatalog => "current_catalog",
                CurrentSchema => "current_schema",
            },
            2,
        ),
        _ => None,
    }
}

/// `FigureColname`: the output column name for an unnamed expression.
pub fn figure_colname(n: &Node) -> String {
    figure_colname_internal(n).map_or("?column?".into(), |r| r.0)
}

impl ParseState<'_> {
    /// `transformTargetList` (SELECT).
    pub fn transform_target_list(
        &mut self,
        targets: &[ast::ResTarget],
    ) -> Result<Vec<TargetEntry>> {
        let mut out: Vec<TargetEntry> = Vec::new();
        for rt in targets {
            let val = rt.val.as_ref().expect("SELECT target without a value");
            if let Node::ColumnRef(c) = val
                && matches!(c.fields.last(), Some(ast::ColumnField::AStar))
            {
                for (name, expr) in self.expand_column_ref_star(c)? {
                    out.push(TargetEntry {
                        expr,
                        resno: out.len() as i16 + 1,
                        resname: Some(name),
                        ressortgroupref: 0,
                        resorigtbl: 0,
                        resorigcol: 0,
                        resjunk: false,
                    });
                }
                continue;
            }
            if let Node::AIndirection(ind) = val
                && matches!(ind.indirection.last(), Some(ast::IndirectionEl::AStar))
            {
                let mut rest = ind.indirection.clone();
                rest.pop();
                let base = if rest.is_empty() {
                    self.transform_expr(&ind.arg)?
                } else {
                    self.transform_expr(&Node::AIndirection(Box::new(ast::AIndirection {
                        arg: ind.arg.clone(),
                        indirection: rest,
                    })))?
                };
                let loc = base.location();
                for (name, expr) in self.expand_row_reference(base, loc)? {
                    out.push(TargetEntry {
                        expr,
                        resno: out.len() as i16 + 1,
                        resname: Some(name),
                        ressortgroupref: 0,
                        resorigtbl: 0,
                        resorigcol: 0,
                        resjunk: false,
                    });
                }
                continue;
            }
            let expr = self.transform_expr(val)?;
            // FigureColname sees the analyzed subquery of a scalar sublink.
            let sub_name = match &expr {
                Expr::SubLink(s) if s.sub_link_type == SubLinkType::Expr => s
                    .subselect
                    .target_list
                    .first()
                    .and_then(|t| t.resname.clone()),
                _ => None,
            };
            out.push(TargetEntry {
                expr,
                resno: out.len() as i16 + 1,
                resname: Some(
                    rt.name
                        .clone()
                        .or(sub_name)
                        .unwrap_or_else(|| figure_colname(val)),
                ),
                ressortgroupref: 0,
                resorigtbl: 0,
                resorigcol: 0,
                resjunk: false,
            });
        }
        Ok(out)
    }

    /// The (name, expr) pairs of an item's live columns.
    /// (`expandNSItemVars`: marked nullable as seen from this level)
    pub(super) fn expand_nsitem(&self, ns: &NsItem) -> Vec<(String, Expr)> {
        let n = ns.columns.len() - ns.dontexpand;
        ns.names
            .colnames
            .iter()
            .zip(ns.columns.iter())
            .take(n)
            .filter_map(|(n, c)| {
                let mut e = c.clone()?;
                self.mark_nullable(&mut e);
                Some((n.clone(), e))
            })
            .collect()
    }

    /// `ExpandColumnRefStar`: `*` or `t.*` in a SELECT list.
    pub(super) fn expand_column_ref_star(&self, c: &ast::ColumnRef) -> Result<Vec<(String, Expr)>> {
        let strs: Vec<&str> = c
            .fields
            .iter()
            .filter_map(|f| match f {
                ast::ColumnField::String(s) => Some(s.as_str()),
                ast::ColumnField::AStar => None,
            })
            .collect();
        let with_loc = |mut v: Vec<(String, Expr)>| {
            for (_, e) in &mut v {
                if let Expr::Var(var) = e {
                    var.location = Loc(c.location);
                }
            }
            v
        };
        match strs.as_slice() {
            [] => {
                let visible: Vec<&NsItem> =
                    self.namespace.iter().filter(|n| n.cols_visible).collect();
                if visible.is_empty() {
                    return Err(self.pos(
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "SELECT * with no tables specified is not valid"
                        ),
                        c.location,
                    ));
                }
                Ok(with_loc(
                    visible
                        .into_iter()
                        .flat_map(|n| self.expand_nsitem(n))
                        .collect(),
                ))
            }
            [rel] | [_, rel] | [_, _, rel] => {
                let schema = (strs.len() >= 2).then(|| strs[strs.len() - 2]);
                if strs.len() == 3 {
                    let ours = self
                        .cx
                        .cat
                        .database(self.cx.cat.db.oid)
                        .map(|d| d.datname.as_str());
                    if Some(strs[0]) != ours {
                        return Err(self.pos(
                            error!(
                                sqlstate::FEATURE_NOT_SUPPORTED,
                                "cross-database references are not implemented: %s",
                                format!("{}.*", strs.join("."))
                            ),
                            c.location,
                        ));
                    }
                }
                match self.refname_nsitem(schema, rel, c.location)? {
                    Some((up, n)) => {
                        let p = self.up(up);
                        let mut v = p.expand_nsitem(&p.namespace[n]);
                        for (_, e) in &mut v {
                            super::relation::increment_levels_up(e, up);
                        }
                        Ok(with_loc(v))
                    }
                    None => {
                        // `x.*` for a variable or composite column `x`
                        // (a PL/pgSQL record, say): its fields.
                        let mut plain = c.clone();
                        plain.fields.pop();
                        match self.transform_column_ref_hooked(&plain) {
                            Ok(e) if self.cx.is_complex(e.typ()) => {
                                self.expand_row_reference(e, c.location)
                            }
                            _ => Err(self.error_missing_rte(schema, rel, c.location)),
                        }
                    }
                }
            }
            _ => Err(self.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "improper qualified name (too many dotted names): %s",
                    format!("{}.*", strs.join("."))
                ),
                c.location,
            )),
        }
    }

    /// `markTargetListOrigins`: where plain column references come from.
    pub fn mark_target_list_origins(&self, tlist: &mut [TargetEntry]) {
        for te in tlist {
            if let Expr::Var(v) = &te.expr
                && let Some((tbl, col)) = self.var_origin(v)
            {
                te.resorigtbl = tbl;
                te.resorigcol = col;
            }
        }
    }

    /// `markTargetListOrigin` for one Var: the table column it shows.
    fn var_origin(&self, v: &Var) -> Option<(storage::Oid, i16)> {
        let ps = self.up(v.varlevelsup);
        let from_tlist = |q: &Query| {
            let tl = match q.command_type {
                CmdType::Select => &q.target_list,
                _ => &q.returning_list,
            };
            let te = tl.iter().find(|t| t.resno == v.varattno)?;
            (te.resorigtbl != 0).then_some((te.resorigtbl, te.resorigcol))
        };
        match &ps.rtable[v.varno - 1].kind {
            RteKind::Relation { relid, .. } => Some((*relid, v.varattno)),
            RteKind::Subquery(q) => from_tlist(q),
            RteKind::Cte {
                ctename,
                levelsup,
                self_reference: false,
            } => {
                let item = ps.up(*levelsup).ctes.iter().find(|c| &c.name == ctename)?;
                let q = item.query.borrow();
                from_tlist(q.as_ref()?)
            }
            _ => None,
        }
    }

    /// `resolveTargetListUnknowns`: unknown-type outputs become text.
    pub fn resolve_target_list_unknowns(&self, tlist: &mut [TargetEntry]) -> Result<()> {
        for te in tlist {
            if te.expr.typ() == UNKNOWN {
                let e = std::mem::replace(&mut te.expr, super::null_const(UNKNOWN));
                te.expr = self.cx.coerce_type(
                    e,
                    UNKNOWN,
                    TEXT,
                    -1,
                    CoercionContext::Implicit,
                    CoercionForm::ImplicitCast,
                    -1,
                )?;
            }
        }
        Ok(())
    }
}
