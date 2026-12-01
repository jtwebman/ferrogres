//! Subqueries in expressions: `transformSubLink` and
//! `make_row_comparison_op` (src/backend/parser/parse_expr.c).

use super::{BTREE_AM_OID, ExprKind, ParseState, not_supported};
use crate::nodes::*;
use errors::{Result, error, sqlstate};
use parser::ast::{self, BoolExprType, Node};
use types::typoid::BOOL;

const BT_EQUAL: i16 = 3;
/// `COMPARE_NE`: not a btree strategy, but the negator of one's `=`.
const COMPARE_NE: i16 = 6;

impl ParseState<'_> {
    /// `transformSubLink`. `rowcompare` is `row op (subquery)` (a
    /// ROWCOMPARE sublink made from an `A_Expr`): the row, operator and
    /// location.
    pub(super) fn transform_sub_link(
        &mut self,
        s: &ast::SubLink,
        rowcompare: Option<(&Node, &[String], i32)>,
    ) -> Result<Expr> {
        let location = rowcompare.map_or(s.location, |r| r.2);
        if self.expr_kind == ExprKind::ColumnDefault {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot use subquery in DEFAULT expression"
                ),
                location,
            ));
        }
        if matches!(
            self.expr_kind,
            ExprKind::IndexExpression | ExprKind::IndexPredicate
        ) {
            let m = if self.expr_kind == ExprKind::IndexExpression {
                "cannot use subquery in index expression"
            } else {
                "cannot use subquery in index predicate"
            };
            return Err(self.pos(
                errors::PgError::new(
                    errors::Severity::Error,
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    m,
                    vec![],
                ),
                location,
            ));
        }
        if self.expr_kind == ExprKind::CheckConstraint {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot use subquery in check constraint"
                ),
                location,
            ));
        }
        if self.expr_kind == ExprKind::CopyWhere {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot use subquery in COPY FROM WHERE condition"
                ),
                location,
            ));
        }
        if self.expr_kind == ExprKind::AlterColTransform {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot use subquery in transform expression"
                ),
                location,
            ));
        }
        let q = super::parse_sub_analyze(self, &s.subselect, None, true)?;
        let kind = match (rowcompare, s.sub_link_type) {
            (Some(_), _) => SubLinkType::RowCompare,
            (None, ast::SubLinkType::Exists) => SubLinkType::Exists,
            (None, ast::SubLinkType::All) => SubLinkType::All,
            (None, ast::SubLinkType::Any) => SubLinkType::Any,
            (None, ast::SubLinkType::Expr) => SubLinkType::Expr,
            (None, ast::SubLinkType::Array) => SubLinkType::Array,
        };
        let outputs: Vec<&TargetEntry> = q.target_list.iter().filter(|t| !t.resjunk).collect();
        let (mut typ, mut typmod, mut collid, mut testexpr) = (BOOL, -1, 0, None);
        match kind {
            SubLinkType::Exists => {}
            SubLinkType::Expr | SubLinkType::Array => {
                if outputs.len() != 1 {
                    return Err(self.pos(
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "subquery must return only one column"
                        ),
                        location,
                    ));
                }
                let e = &outputs[0].expr;
                typ = e.typ();
                typmod = e.typmod();
                collid = e.collation();
                if kind == SubLinkType::Array {
                    // get_promoted_array_type
                    let t = if self.cx.cat.element_type(typ) != 0 {
                        typ
                    } else {
                        self.cx.array_type(typ)
                    };
                    if t == 0 {
                        return Err(error!(
                            sqlstate::UNDEFINED_OBJECT,
                            "could not find array type for data type %s",
                            self.cx.format_type(typ)
                        ));
                    }
                    typ = t;
                }
            }
            SubLinkType::Any | SubLinkType::All | SubLinkType::RowCompare => {
                let (lhs, opname): (&Node, Vec<String>) = match rowcompare {
                    Some((l, op, _)) => (l, op.to_vec()),
                    None => (
                        s.testexpr
                            .as_ref()
                            .expect("ANY/ALL sublink without a left side"),
                        if s.oper_name.is_empty() {
                            vec!["=".into()]
                        } else {
                            s.oper_name.clone()
                        },
                    ),
                };
                let left = match lhs {
                    Node::RowExpr(r) => r
                        .args
                        .iter()
                        .map(|a| self.transform_expr(a))
                        .collect::<Result<Vec<_>>>()?,
                    n => vec![self.transform_expr(n)?],
                };
                let right: Vec<Expr> = outputs
                    .iter()
                    .map(|t| {
                        Expr::Param(Param {
                            paramkind: ParamKind::Sublink,
                            paramid: t.resno as usize,
                            paramtype: t.expr.typ(),
                            paramtypmod: t.expr.typmod(),
                            paramcollid: t.expr.collation(),
                            location: Loc(-1),
                        })
                    })
                    .collect();
                if left.len() < right.len() {
                    return Err(self.pos(
                        error!(sqlstate::SYNTAX_ERROR, "subquery has too many columns"),
                        location,
                    ));
                }
                if left.len() > right.len() {
                    return Err(self.pos(
                        error!(sqlstate::SYNTAX_ERROR, "subquery has too few columns"),
                        location,
                    ));
                }
                testexpr = Some(self.make_row_comparison_op(&opname, left, right, location)?);
            }
        }
        Ok(Expr::SubLink(Box::new(SubLink {
            sub_link_type: kind,
            testexpr,
            subselect: Box::new(q),
            typ,
            typmod,
            collid,
            location: Loc(location),
        })))
    }

    /// `make_row_comparison_op`: pairwise operators combined by AND (`=`)
    /// or OR (`<>`).
    pub(super) fn make_row_comparison_op(
        &mut self,
        opname: &[String],
        largs: Vec<Expr>,
        rargs: Vec<Expr>,
        location: i32,
    ) -> Result<Expr> {
        let n = largs.len();
        if n != rargs.len() {
            return Err(self.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "unequal number of entries in row expressions"
                ),
                location,
            ));
        }
        if n == 0 {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot compare rows of zero length"
                ),
                location,
            ));
        }
        let mut ops = Vec::with_capacity(n);
        for (l, r) in largs.into_iter().zip(rargs) {
            let o = self.cx.make_op(opname, Some(l), r, location)?;
            if o.opresulttype != BOOL {
                return Err(self.pos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "row comparison operator must yield type boolean, not type %s",
                        self.cx.format_type(o.opresulttype)
                    ),
                    location,
                ));
            }
            if o.opretset {
                return Err(self.pos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "row comparison operator must not return a set"
                    ),
                    location,
                ));
            }
            ops.push(Expr::Op(o));
        }
        if n == 1 {
            return Ok(ops.pop().unwrap());
        }
        // get_op_index_interpretation, intersected over the operators;
        // the lowest comparison type wins.
        let cat = self.cx.cat;
        let interpretations = |opno| -> Vec<i16> {
            let mut v: Vec<i16> = cat
                .amops_of(opno)
                .filter(|a| a.amopmethod == BTREE_AM_OID)
                .map(|a| a.amopstrategy)
                .collect();
            if v.is_empty()
                && let Some(neg) = cat.oper(opno).map(|o| o.oprnegate)
                && cat
                    .amops_of(neg)
                    .any(|a| a.amopmethod == BTREE_AM_OID && a.amopstrategy == BT_EQUAL)
            {
                v.push(COMPARE_NE);
            }
            v
        };
        let mut common: Option<Vec<i16>> = None;
        for o in &ops {
            let Expr::Op(o) = o else { unreachable!() };
            let mine = interpretations(o.opno);
            common = Some(match common {
                None => mine,
                Some(c) => c.into_iter().filter(|x| mine.contains(x)).collect(),
            });
        }
        let boolop = match common.unwrap_or_default().into_iter().min() {
            None => {
                return Err(self.pos(
                    error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "could not determine interpretation of row comparison operator %s",
                        opname.last().unwrap()
                    )
                    .hint(
                        "Row comparison operators must be associated with btree operator families.",
                        vec![],
                    ),
                    location,
                ));
            }
            Some(BT_EQUAL) => BoolExprType::And,
            Some(COMPARE_NE) => BoolExprType::Or,
            Some(_) => {
                return Err(self.pos(not_supported("row comparisons with < <= > >="), location));
            }
        };
        Ok(Expr::Bool(BoolExpr {
            boolop,
            args: ops,
            location: Loc(location),
        }))
    }
}
