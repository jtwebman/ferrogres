//! Subqueries in expressions: `transformSubLink` and
//! `make_row_comparison_op` (src/backend/parser/parse_expr.c).

use super::{BTREE_AM_OID, ExprKind, ParseState};
use crate::nodes::*;
use errors::{Result, error, sqlstate};
use parser::ast::{self, BoolExprType, Node};
use storage::Oid;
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
        self.transform_sub_link_as(s, rowcompare, false)
    }

    /// `transformSubLink`; `multi` relabels an EXPR sublink as MULTIEXPR
    /// (the source of an UPDATE multiassignment).
    pub(super) fn transform_sub_link_as(
        &mut self,
        s: &ast::SubLink,
        rowcompare: Option<(&Node, &[String], i32)>,
        multi: bool,
    ) -> Result<Expr> {
        let location = rowcompare.map_or(s.location, |r| r.2);
        if matches!(
            self.expr_kind,
            ExprKind::PartitionBound | ExprKind::PartitionExpression
        ) {
            let m = if self.expr_kind == ExprKind::PartitionBound {
                "cannot use subquery in partition bound"
            } else {
                "cannot use subquery in partition key expression"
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
        if self.expr_kind == ExprKind::StatsExpression {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot use subquery in statistics expression"
                ),
                location,
            ));
        }
        if self.expr_kind == ExprKind::GeneratedColumn {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot use subquery in column generation expression"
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
        if self.expr_kind == ExprKind::TriggerWhen {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot use subquery in trigger WHEN condition"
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
            (None, ast::SubLinkType::Expr) if multi => SubLinkType::MultiExpr,
            (None, ast::SubLinkType::Expr) => SubLinkType::Expr,
            (None, ast::SubLinkType::Array) => SubLinkType::Array,
        };
        let outputs: Vec<&TargetEntry> = q.target_list.iter().filter(|t| !t.resjunk).collect();
        let (mut typ, mut typmod, mut collid, mut testexpr) = (BOOL, -1, 0, None);
        match kind {
            SubLinkType::Exists => {}
            // no restriction on the number of columns
            SubLinkType::MultiExpr => typ = catalog::pseudo::RECORD,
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
                    let t = match self.cx.array_type(typ) {
                        0 if self.cx.cat.element_type(typ) != 0 => typ,
                        t => t,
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
        self.cx.opened.sublinks.set(true);
        Ok(Expr::SubLink(Box::new(SubLink {
            sub_link_type: kind,
            testexpr,
            subselect: Box::new(q),
            sub_link_id: 0,
            out_col: 0,
            volatile_test: false,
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
        let interpretations = |opno| -> Vec<(i16, Oid)> {
            let mut v: Vec<(i16, Oid)> = cat
                .amops_of(opno)
                .filter(|a| a.amopmethod == BTREE_AM_OID)
                .map(|a| (a.amopstrategy, a.amopfamily))
                .collect();
            if v.is_empty()
                && let Some(neg) = cat.oper(opno).map(|o| o.oprnegate)
            {
                v.extend(
                    cat.amops_of(neg)
                        .filter(|a| a.amopmethod == BTREE_AM_OID && a.amopstrategy == BT_EQUAL)
                        .map(|a| (COMPARE_NE, a.amopfamily)),
                );
            }
            v
        };
        let lists: Vec<Vec<(i16, Oid)>> = ops
            .iter()
            .map(|o| {
                let Expr::Op(o) = o else { unreachable!() };
                interpretations(o.opno)
            })
            .collect();
        // The lowest comparison type common to all the operators wins.
        let strategy = lists[0]
            .iter()
            .map(|x| x.0)
            .filter(|s| lists.iter().all(|l| l.iter().any(|x| x.0 == *s)))
            .min();
        let Some(strategy) = strategy else {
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
        };
        let boolop = match strategy {
            BT_EQUAL => BoolExprType::And,
            COMPARE_NE => BoolExprType::Or,
            _ => {
                let mut opnos = Vec::new();
                let mut inputcollids = Vec::new();
                let (mut largs, mut rargs) = (Vec::new(), Vec::new());
                for o in ops {
                    let Expr::Op(mut o) = o else { unreachable!() };
                    opnos.push(o.opno);
                    inputcollids.push(o.inputcollid);
                    rargs.push(o.args.pop().unwrap());
                    largs.push(o.args.pop().unwrap());
                }
                let opfamilies = lists
                    .iter()
                    .map(|l| {
                        l.iter()
                            .filter(|x| x.0 == strategy)
                            .map(|x| x.1)
                            .min()
                            .unwrap()
                    })
                    .collect();
                return Ok(Expr::RowCompare(Box::new(RowCompareExpr {
                    rctype: strategy,
                    opfamilies,
                    opnos,
                    inputcollids,
                    largs,
                    rargs,
                })));
            }
        };
        Ok(Expr::Bool(BoolExpr {
            boolop,
            args: ops,
            location: Loc(location),
        }))
    }
}
