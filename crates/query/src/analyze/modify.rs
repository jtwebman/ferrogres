//! UPDATE, DELETE and RETURNING: src/backend/parser/analyze.c
//! (`transformUpdateStmt`, `transformDeleteStmt`, `transformReturningClause`,
//! `transformUpdateTargetList`), parse_target.c `transformAssignedExpr`, and
//! the bits of rewriteHandler.c that apply (`process_matched_tle`, defaults).
//!
//! The target relation's row is carried whole to the ModifyTable node: the
//! target list has one entry per attribute (SET expression, or the old
//! column, NULL for dropped ones) and then the `ctid` junk column.
//!
//! Not here: SET with subscripts/fields, `SET (a, b) = ...`, RETURNING
//! `old.`/`new.` and columns of other FROM items, identity and generated
//! columns, domain defaults.

use super::coerce::CoercionContext;
use super::{NsItem, ParseState, empty_query, not_supported, null_const, var};
use crate::exec::typeio::oid::{TID, UNKNOWN};
use crate::nodes::*;
use catalog::PgAttribute;
use errors::{Result, error, sqlstate};
use parser::ast::{self, CoercionForm, Node};

/// Identity and generated columns aren't supported yet.
fn default_not_supported(name: &str) -> errors::PgError {
    // Our own msgid: stock computes the value.
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "column \"%s\" is an identity or generated column, which is not supported yet", name
    )
}

impl super::Cx<'_> {
    /// `build_column_default` (rewriteHandler.c): column `a`'s default,
    /// coerced to its type, or `None` if it has none.
    pub(crate) fn column_default(&self, a: &PgAttribute) -> Result<Option<Expr>> {
        if a.attidentity != 0 || a.attgenerated != 0 {
            return Err(default_not_supported(&a.attname));
        }
        if !a.atthasdef {
            return Ok(None);
        }
        let Some(d) = self.cat.attrdef(a.attrelid, a.attnum) else {
            return Ok(None);
        };
        let e = crate::nodes::read::string_to_node(&d.adbin)?;
        let t = e.typ();
        match self.coerce_to_target_type(
            e,
            t,
            a.atttypid,
            a.atttypmod,
            CoercionContext::Assignment,
            CoercionForm::ImplicitCast,
            -1,
        )? {
            Some(e) => Ok(Some(e)),
            None => Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "column \"%s\" is of type %s but default expression is of type %s",
                &a.attname,
                self.format_type(a.atttypid),
                self.format_type(t)
            )
            .hint("You will need to rewrite or cast the expression.", vec![])),
        }
    }
}

impl ParseState<'_> {
    /// `setTargetTable` (with `alsoSource`): the target is the first range
    /// table entry, in the join tree and visible to name lookup.
    fn set_target_table(&mut self, rv: &ast::RangeVar) -> Result<NsItem> {
        let ns = self.add_relation(rv)?;
        self.joinlist.push(JoinNode::Rel(ns.rtindex));
        self.namespace.push(ns.clone());
        Ok(ns)
    }

    /// `transformAssignedExpr`'s coercion to the column type.
    pub(crate) fn transform_assigned_expr(
        &self,
        e: Expr,
        name: &str,
        a: &PgAttribute,
    ) -> Result<Expr> {
        let t = e.typ();
        let loc = e.location();
        match self.cx.coerce_to_target_type(
            e,
            t,
            a.atttypid,
            a.atttypmod,
            CoercionContext::Assignment,
            CoercionForm::ImplicitCast,
            -1,
        )? {
            Some(e) => Ok(e),
            None => Err(self.pos(
                error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "column \"%s\" is of type %s but expression is of type %s",
                    name,
                    self.cx.format_type(a.atttypid),
                    self.cx.format_type(t)
                )
                .hint("You will need to rewrite or cast the expression.", vec![]),
                loc,
            )),
        }
    }

    /// `transformReturningClause`: RETURNING over `ns` (the namespace
    /// items visible to it), reading the target `rti`.
    pub(crate) fn transform_returning(
        &mut self,
        rc: Option<&ast::ReturningClause>,
        rti: usize,
    ) -> Result<Vec<TargetEntry>> {
        let Some(rc) = rc else {
            return Ok(Vec::new());
        };
        let mut list = self.with_kind(super::ExprKind::Returning, |ps| {
            ps.transform_target_list(&rc.exprs)
        })?;
        if list.is_empty() {
            let loc = rc
                .exprs
                .first()
                .and_then(|r| r.val.as_ref())
                .map_or(-1, Node::location);
            return Err(self.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "RETURNING must have at least one column"
                ),
                loc,
            ));
        }
        self.mark_target_list_origins(&mut list);
        self.resolve_target_list_unknowns(&mut list)?;
        for te in &list {
            if let Some(v) = te.expr.vars().into_iter().find(|v| v.varno != rti) {
                return Err(self.pos(
                    not_supported("RETURNING of other tables' columns"),
                    v.location.0,
                ));
            }
            // ctid and tableoid only (no xmin/cmin/... of the new row yet).
            if let Some(v) = te
                .expr
                .vars()
                .into_iter()
                .find(|v| v.varattno <= 0 && v.varattno != -1 && v.varattno != -6)
            {
                return Err(self.pos(not_supported("RETURNING of system columns"), v.location.0));
            }
        }
        Ok(list)
    }

    /// The UPDATE/DELETE target list: every attribute (new value or the
    /// old one) and then `ctid`.
    fn whole_row(
        &self,
        rti: usize,
        attrs: &[PgAttribute],
        set: Vec<(i16, Expr)>,
    ) -> Vec<TargetEntry> {
        let mut tl: Vec<TargetEntry> = attrs
            .iter()
            .map(|a| {
                let expr = if a.attisdropped {
                    null_const(UNKNOWN)
                } else if let Some((_, e)) = set.iter().find(|s| s.0 == a.attnum) {
                    e.clone()
                } else {
                    var(rti, a.attnum, a.atttypid, a.atttypmod, a.attcollation)
                };
                TargetEntry {
                    expr,
                    resno: a.attnum,
                    resname: Some(a.attname.clone()),
                    ressortgroupref: 0,
                    resorigtbl: 0,
                    resorigcol: 0,
                    resjunk: false,
                }
            })
            .collect();
        tl.push(TargetEntry {
            expr: var(rti, -1, TID, -1, 0),
            resno: tl.len() as i16 + 1,
            resname: Some("ctid".into()),
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: true,
        });
        tl
    }
}

/// `transformUpdateStmt`.
pub(crate) fn transform_update_stmt(cx: &super::Cx, stmt: &ast::UpdateStmt) -> Result<Query> {
    let mut ps = ParseState::new(cx);
    let mut q = empty_query(CmdType::Update);
    let target = ps.set_target_table(&stmt.relation)?;
    let rti = target.rtindex;
    let RteKind::Relation { relid, .. } = ps.rtable[rti - 1].kind else {
        unreachable!()
    };
    ps.transform_from_clause(&stmt.from_clause)?;
    let quals = ps.transform_where_clause(stmt.where_clause.as_ref(), "WHERE")?;
    q.returning_list = ps.transform_returning(stmt.returning_clause.as_ref(), rti)?;

    // transformUpdateTargetList: the expressions first, then the columns.
    let attrs = cx.cat.columns(relid).to_vec();
    let relname = cx.cat.rel(relid).map_or("", |r| r.relname.as_str());
    let mut exprs = Vec::new();
    for t in &stmt.target_list {
        exprs.push(match t.val.as_ref().expect("SET without a value") {
            Node::SetToDefault(_) => None,
            n => Some(ps.with_kind(super::ExprKind::UpdateSource, |ps| ps.transform_expr(n))?),
        });
    }
    let mut set: Vec<(i16, Expr)> = Vec::new();
    for (t, e) in stmt.target_list.iter().zip(exprs) {
        let name = t.name.as_deref().unwrap_or("");
        let att = attrs.iter().find(|a| !a.attisdropped && a.attname == name);
        let sys = ["ctid", "xmin", "cmin", "xmax", "cmax", "tableoid"].contains(&name);
        let Some(a) = att else {
            if sys {
                return Err(ps.pos(
                    error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot assign to system column \"%s\"", name
                    ),
                    t.location,
                ));
            }
            let mut e = error!(
                sqlstate::UNDEFINED_COLUMN,
                "column \"%s\" of relation \"%s\" does not exist", name, relname
            );
            if !t.indirection.is_empty() && name == target.names.aliasname {
                e = e.hint(
                    "SET target columns cannot be qualified with the relation name.",
                    vec![],
                );
            }
            return Err(ps.pos(e, t.location));
        };
        if !t.indirection.is_empty() {
            return Err(ps.pos(
                not_supported("assignment to a subfield or array element"),
                t.location,
            ));
        }
        let e = match e {
            Some(e) => e,
            None => cx.column_default(a)?.unwrap_or_else(|| null_const(UNKNOWN)),
        };
        let e = ps.transform_assigned_expr(e, name, a)?;
        set.push((a.attnum, e));
    }
    // process_matched_tle
    for (i, (n, _)) in set.iter().enumerate() {
        if set[..i].iter().any(|s| s.0 == *n) {
            let name = &attrs[*n as usize - 1].attname;
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "multiple assignments to same column \"%s\"", name
            ));
        }
    }
    if let Some(a) = attrs.iter().find(|a| a.attgenerated != 0) {
        // Stored generated columns are recomputed on every update.
        return Err(default_not_supported(&a.attname));
    }
    q.target_list = ps.whole_row(rti, &attrs, set);
    q.result_relation = rti;
    q.rtable = ps.rtable;
    q.jointree = FromExpr {
        fromlist: ps.joinlist,
        quals,
    };
    super::collate::assign_query_collations(cx.cat, &mut q);
    Ok(q)
}

/// `transformDeleteStmt`.
pub(crate) fn transform_delete_stmt(cx: &super::Cx, stmt: &ast::DeleteStmt) -> Result<Query> {
    let mut ps = ParseState::new(cx);
    let mut q = empty_query(CmdType::Delete);
    let rti = ps.set_target_table(&stmt.relation)?.rtindex;
    let RteKind::Relation { relid, .. } = ps.rtable[rti - 1].kind else {
        unreachable!()
    };
    ps.transform_from_clause(&stmt.using_clause)?;
    let quals = ps.transform_where_clause(stmt.where_clause.as_ref(), "WHERE")?;
    q.returning_list = ps.transform_returning(stmt.returning_clause.as_ref(), rti)?;
    let attrs = cx.cat.columns(relid).to_vec();
    q.target_list = ps.whole_row(rti, &attrs, Vec::new());
    q.result_relation = rti;
    q.rtable = ps.rtable;
    q.jointree = FromExpr {
        fromlist: ps.joinlist,
        quals,
    };
    super::collate::assign_query_collations(cx.cat, &mut q);
    Ok(q)
}
