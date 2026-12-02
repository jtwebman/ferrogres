//! INSERT ... ON CONFLICT: analyze.c `transformOnConflictClause`,
//! parse_clause.c `transformOnConflictArbiter` and
//! `resolve_unique_index_expr`. The arbiter indexes are inferred by the
//! planner (`crate::plan`, plancat.c `infer_arbiter_indexes`).
//!
//! Not here: `excluded.*` as a whole row.

use super::{ExprKind, NsItem, ParseState};
use crate::nodes::{Expr, InferenceElem, OnConflictExpr, OnConflictKind};
use catalog::PgAttribute;
use errors::{Result, error, sqlstate};
use parser::ast::{self, OnConflictAction, SortByDir, SortByNulls};
use storage::Oid;

impl ParseState<'_> {
    /// `transformOnConflictClause` for INSERT into `relid` (`target` is its
    /// namespace item). The namespace afterwards is `target` alone again.
    pub(super) fn transform_on_conflict(
        &mut self,
        oc: &ast::OnConflictClause,
        rel: &ast::RangeVar,
        relid: Oid,
        target: &NsItem,
        attrs: &[PgAttribute],
    ) -> Result<OnConflictExpr> {
        let action = match oc.action {
            OnConflictAction::Nothing => OnConflictKind::Nothing,
            OnConflictAction::Update => OnConflictKind::Update,
            OnConflictAction::Select => OnConflictKind::Select,
            OnConflictAction::None => unreachable!("ON CONFLICT without an action"),
        };
        // The EXCLUDED pseudo relation: another range table entry for the
        // table, under that name.
        let mut excl: Option<NsItem> = None;
        if action != OnConflictKind::Nothing {
            let mut rv = rel.clone();
            rv.alias = Some(ast::Alias {
                aliasname: "excluded".into(),
                colnames: Vec::new(),
            });
            rv.inh = false;
            let ns = self.add_relation(&rv)?;
            if let crate::nodes::RteKind::Relation { inh, .. } =
                &mut self.rtable[ns.rtindex - 1].kind
            {
                *inh = false;
            }
            excl = Some(ns);
        }
        // transformOnConflictArbiter
        if action != OnConflictKind::Nothing && oc.infer.is_none() {
            return Err(self.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "ON CONFLICT DO %s requires inference specification or constraint name",
                    if action == OnConflictKind::Update {
                        "UPDATE"
                    } else {
                        "SELECT"
                    }
                )
                .hint("For example, ON CONFLICT (column_name).", vec![]),
                oc.location,
            ));
        }
        if relid < storage::xact::FIRST_NORMAL_OBJECT_ID {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "ON CONFLICT is not supported with system catalog tables"
                ),
                oc.location,
            ));
        }
        let mut arbiter_elems = Vec::new();
        let mut arbiter_where = None;
        let mut constraint = 0;
        if let Some(infer) = &oc.infer {
            for e in &infer.index_elems {
                arbiter_elems.push(self.resolve_unique_index_expr(e, infer.location, target)?);
            }
            if let Some(w) = &infer.where_clause {
                let mut e = self.with_kind(ExprKind::IndexPredicate, |ps| ps.transform_expr(w))?;
                super::collate::assign_expr_collations(self.cx.cat, &mut e);
                arbiter_where = Some(e);
            }
            if let Some(name) = &infer.conname {
                let found = self
                    .cx
                    .cat
                    .constraints_of(relid)
                    .find(|c| &c.conname == name && c.contypid == 0);
                match found {
                    Some(c) => constraint = c.oid,
                    None => {
                        return Err(error!(
                            sqlstate::UNDEFINED_OBJECT,
                            "constraint \"%s\" for table \"%s\" does not exist", name, &rel.relname
                        ));
                    }
                }
            }
        }
        let mut set = Vec::new();
        let mut where_clause = None;
        if let Some(excl) = &excl {
            self.namespace.push(excl.clone());
            let r = (|| -> Result<()> {
                if action == OnConflictKind::Update {
                    let (s, junk) = self.transform_update_set(
                        &oc.target_list,
                        target.rtindex,
                        &rel.relname,
                        &target.names.aliasname,
                        attrs,
                    )?;
                    set = s;
                    for (_, e) in &mut set {
                        super::multiexpr_to_sublinks(e, &junk);
                    }
                }
                where_clause = self.transform_where_clause(oc.where_clause.as_ref(), "WHERE")?;
                Ok(())
            })();
            self.namespace.pop();
            r?;
            for (_, e) in &mut set {
                super::collate::assign_expr_collations(self.cx.cat, e);
            }
            if let Some(w) = &mut where_clause {
                super::collate::assign_expr_collations(self.cx.cat, w);
            }
            // EXCLUDED isn't a stored row: no system columns.
            for e in set.iter().map(|s| &s.1).chain(where_clause.iter()) {
                if let Some(v) = e
                    .vars()
                    .into_iter()
                    .find(|v| v.varno == excl.rtindex && v.varattno < 0)
                {
                    let col = self
                        .cx
                        .cat
                        .attribute(relid, v.varattno)
                        .map_or("", |a| a.attname.as_str());
                    return Err(self.pos(
                        error!(
                            sqlstate::UNDEFINED_COLUMN,
                            "column excluded.%s does not exist", col
                        ),
                        v.location.0,
                    ));
                }
            }
        }
        Ok(OnConflictExpr {
            action,
            arbiter_elems,
            arbiter_where,
            constraint,
            set,
            where_clause,
            excl_rel_index: excl.map_or(0, |e| e.rtindex),
            lock_strength: match oc.lock_strength {
                ast::LockClauseStrength::None => 0,
                ast::LockClauseStrength::ForKeyShare => 1,
                ast::LockClauseStrength::ForShare => 2,
                ast::LockClauseStrength::ForNoKeyUpdate => 3,
                ast::LockClauseStrength::ForUpdate => 4,
            },
        })
    }

    /// `resolve_unique_index_expr` for one element.
    fn resolve_unique_index_expr(
        &mut self,
        ielem: &ast::IndexElem,
        infer_location: i32,
        target: &NsItem,
    ) -> Result<InferenceElem> {
        let bad = |ps: &Self, what: &'static str| {
            ps.pos(
                error!(
                    sqlstate::INVALID_COLUMN_REFERENCE,
                    "%s is not allowed in ON CONFLICT clause", what
                ),
                ielem.location,
            )
        };
        if ielem.ordering != SortByDir::Default {
            return Err(bad(self, "ASC/DESC"));
        }
        if ielem.nulls_ordering != SortByNulls::Default {
            return Err(bad(self, "NULLS FIRST/LAST"));
        }
        if !ielem.opclassopts.is_empty() {
            return Err(self.pos(
                error!(
                    sqlstate::INVALID_COLUMN_REFERENCE,
                    "operator class options are not allowed in ON CONFLICT clause"
                ),
                ielem.location,
            ));
        }
        let expr = match (&ielem.expr, &ielem.name) {
            (Some(raw), _) => {
                let mut e =
                    self.with_kind(ExprKind::IndexExpression, |ps| ps.transform_expr(raw))?;
                super::collate::assign_expr_collations(self.cx.cat, &mut e);
                e
            }
            (None, Some(name)) => {
                let cref = ast::Node::ColumnRef(ast::ColumnRef {
                    fields: vec![ast::ColumnField::String(name.clone())],
                    location: infer_location,
                });
                let _ = target;
                self.with_kind(ExprKind::IndexExpression, |ps| ps.transform_expr(&cref))?
            }
            _ => unreachable!("index element without a column or expression"),
        };
        let cat = self.cx.cat;
        let infercollid = if ielem.collation.is_empty() {
            0
        } else {
            crate::indexcmds::collation_oid(cat, self.cx.sp, &ielem.collation)?
        };
        let inferopclass = if ielem.opclass.is_empty() {
            0
        } else {
            let n = ielem.opclass.last().unwrap();
            cat.rows
                .opclass
                .iter()
                .find(|o| o.opcmethod == 403 && &o.opcname == n)
                .map(|o| o.oid)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "operator class \"%s\" does not exist for access method \"%s\"", n, "btree"
                    )
                })?
        };
        Ok(InferenceElem {
            expr,
            infercollid,
            inferopclass,
        })
    }
}

#[allow(dead_code)]
fn _unused(_: Expr) {}
