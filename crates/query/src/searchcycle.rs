//! `rewriteSearchAndCycle` (src/backend/rewrite/rewriteSearchCycle.c):
//! a recursive WITH item with SEARCH or CYCLE becomes the plain recursive
//! query that computes the extra columns (see the comment there for the
//! shape).

use crate::analyze::{empty_query, var};
use crate::nodes::*;
use catalog::{CatalogSnapshot, pseudo::RECORD, pseudo::RECORDARRAY};
use errors::{Result, error, sqlstate};
use storage::Oid;
use types::typoid::{BOOL, INT8};

const F_ARRAY_CAT: Oid = 383;
const F_INT8INC: Oid = 1219;
const RECORD_EQ_OP: Oid = 2988;
const F_RECORD_EQ: Oid = 2981;

fn tle(expr: Expr, resno: usize, name: &str) -> TargetEntry {
    TargetEntry {
        expr,
        resno: resno as i16,
        resname: Some(name.to_string()),
        ressortgroupref: 0,
        resorigtbl: 0,
        resorigcol: 0,
        resjunk: false,
    }
}

fn subquery_rte(name: &str, colnames: Vec<String>, q: Query) -> RangeTblEntry {
    RangeTblEntry {
        kind: RteKind::Subquery(Box::new(q)),
        alias: None,
        eref: Alias {
            aliasname: name.into(),
            colnames: colnames.into(),
        },
        security_barrier: false,
        security_quals: Vec::new(),
        perm: None,
        tablesample: None,
    }
}

/// `make_path_rowexpr`: ROW of the named CTE columns (as Vars of the
/// subquery in range table entry 1).
fn path_row(cte: &CommonTableExpr, cols: &[String]) -> RowExpr {
    let mut row = RowExpr {
        args: Vec::new(),
        row_typeid: RECORD,
        row_format: parser::ast::CoercionForm::ImplicitCast,
        colnames: Vec::new(),
        wholerow: Default::default(),
        location: Loc(-1),
    };
    for c in cols {
        if let Some(i) = cte.colnames.iter().position(|n| n == c) {
            row.args.push(var(
                1,
                i as i16 + 1,
                cte.coltypes[i],
                cte.coltypmods[i],
                cte.colcollations[i],
            ));
            row.colnames.push(c.clone());
        }
    }
    row
}

fn array_of(row: RowExpr) -> Expr {
    Expr::Array(ArrayExpr {
        array_typeid: RECORDARRAY,
        array_collid: 0,
        element_typeid: RECORD,
        elements: vec![Expr::Row(row)],
        multidims: false,
        location: Loc(-1),
        list_start: Loc(-1),
        list_end: Loc(-1),
    })
}

/// `make_path_cat_expr`: `path || ARRAY[ROW(cols)]`.
fn path_cat(row: RowExpr, path_attno: usize) -> Expr {
    Expr::Func(FuncExpr {
        syn: Default::default(),
        funcid: F_ARRAY_CAT,
        funcresulttype: RECORDARRAY,
        funcretset: false,
        funcvariadic: false,
        funcformat: parser::ast::CoercionForm::ExplicitCall,
        funccollid: 0,
        inputcollid: 0,
        args: vec![var(1, path_attno as i16, RECORDARRAY, -1, 0), array_of(row)],
        location: Loc(-1),
    })
}

/// `makeSortGroupClauseForSetOp`.
fn setop_group(cat: &CatalogSnapshot, t: Oid) -> Result<SortGroupClause> {
    let (lt, eq, _) = crate::analyze::sort_group_ops(cat, t)?;
    Ok(SortGroupClause {
        tle_sort_group_ref: 0,
        eqop: eq,
        sortop: lt,
        nulls_first: false,
    })
}

fn rel_query(rte: RangeTblEntry, quals: Option<Expr>) -> Query {
    let mut q = empty_query(CmdType::Select);
    q.rtable = vec![rte];
    q.jointree = FromExpr {
        fromlist: vec![JoinNode::Rel(1)],
        quals,
    };
    q
}

/// The real work: `cte` with its SEARCH and CYCLE clauses expanded.
pub(crate) fn rewrite_search_and_cycle(
    cat: &CatalogSnapshot,
    cte: &CommonTableExpr,
) -> Result<CommonTableExpr> {
    let mut cte = cte.clone();
    let search = cte.search_clause.clone();
    let cycle = cte.cycle_clause.clone();
    let mut ctequery = cte.query.clone();
    let Some(sos) = ctequery.set_operations.as_mut() else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "SEARCH or CYCLE on a WITH query without UNION"
        ));
    };
    let (SetOpChild::Leaf(rti1), SetOpChild::Leaf(rti2)) = (&sos.larg, &sos.rarg) else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "SEARCH or CYCLE on a WITH query without simple UNION arms"
        ));
    };
    let (rti1, rti2) = (*rti1, *rti2);
    let (RteKind::Subquery(sq1), RteKind::Subquery(sq2)) = (
        &ctequery.rtable[rti1 - 1].kind,
        &ctequery.rtable[rti2 - 1].kind,
    ) else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "SEARCH or CYCLE on a WITH query without subqueries"
        ));
    };
    let (sq1, sq2) = ((**sq1).clone(), (**sq2).clone());

    let search_seq_type = search
        .as_ref()
        .map(|s| if s.breadth_first { RECORD } else { RECORDARRAY });
    let ncols = cte.colnames.len();
    let sqc_attno = ncols + 1;
    let (cmc_attno, cpa_attno) = match (&search, &cycle) {
        (Some(_), Some(_)) => (ncols + 2, ncols + 3),
        (None, Some(_)) => (ncols + 1, ncols + 2),
        _ => (0, 0),
    };

    // the extra column names, in order
    let mut extra = Vec::new();
    if let Some(s) = &search {
        extra.push(s.seq_column.clone());
    }
    if let Some(c) = &cycle {
        extra.push(c.mark_column.clone());
        extra.push(c.path_column.clone());
    }
    let mut ewcl = cte.colnames.clone();
    ewcl.extend(extra.iter().cloned());

    // ---- new left subquery
    let mut inner1 = sq1.clone();
    adjust_query_levels(&mut inner1, 1, 1);
    let mut newq1 = rel_query(subquery_rte("*TLOCRN*", cte.colnames.clone(), inner1), None);
    for i in 0..ncols {
        let mut t = tle(
            var(
                1,
                i as i16 + 1,
                cte.coltypes[i],
                cte.coltypmods[i],
                cte.colcollations[i],
            ),
            i + 1,
            &cte.colnames[i],
        );
        if let Some(o) = sq1.target_list.iter().filter(|t| !t.resjunk).nth(i) {
            t.resorigtbl = o.resorigtbl;
            t.resorigcol = o.resorigcol;
        }
        newq1.target_list.push(t);
    }
    let mut search_row = None;
    if let Some(s) = &search {
        let mut row = path_row(&cte, &s.col_list);
        let texpr = if s.breadth_first {
            row.args.insert(
                0,
                Expr::Const(Const {
                    consttype: INT8,
                    consttypmod: -1,
                    constcollid: 0,
                    constlen: 8,
                    value: Some(types::Datum::from_i64(0)),
                    location: Loc(-1),
                }),
            );
            row.colnames.insert(0, "*DEPTH*".into());
            Expr::Row(row.clone())
        } else {
            array_of(row.clone())
        };
        search_row = Some(row);
        let n = newq1.target_list.len() + 1;
        newq1.target_list.push(tle(texpr, n, &s.seq_column));
    }
    let mut cycle_row = None;
    if let Some(c) = &cycle {
        let n = newq1.target_list.len() + 1;
        newq1
            .target_list
            .push(tle(c.mark_default.clone(), n, &c.mark_column));
        let row = path_row(&cte, &c.col_list);
        newq1
            .target_list
            .push(tle(array_of(row.clone()), n + 1, &c.path_column));
        cycle_row = Some(row);
    }
    ctequery.rtable[rti1 - 1].kind = RteKind::Subquery(Box::new(newq1));
    std::sync::Arc::make_mut(&mut ctequery.rtable[rti1 - 1].eref.colnames)
        .extend(extra.iter().cloned());

    // ---- new right subquery
    let cte_rtindex = sq2
        .rtable
        .iter()
        .position(|e| {
            matches!(&e.kind, RteKind::Cte { ctename, levelsup: 2, .. } if *ctename == cte.ctename)
        })
        .map(|i| i + 1);
    let Some(cte_rtindex) = cte_rtindex else {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "with a SEARCH or CYCLE clause, the recursive reference to WITH query \"%s\" must be at the top level of its right-hand SELECT",
            &cte.ctename
        ));
    };
    let mut inner2 = sq2.clone();
    adjust_query_levels(&mut inner2, 1, 1);
    // the extra columns of the subquery
    if let Some(s) = &search {
        let n = inner2.target_list.len() + 1;
        inner2.target_list.push(tle(
            var(
                cte_rtindex,
                sqc_attno as i16,
                search_seq_type.unwrap(),
                -1,
                0,
            ),
            n,
            &s.seq_column,
        ));
    }
    if let Some(c) = &cycle {
        let n = inner2.target_list.len() + 1;
        inner2.target_list.push(tle(
            var(
                cte_rtindex,
                cmc_attno as i16,
                c.mark_type,
                c.mark_typmod,
                c.mark_collation,
            ),
            n,
            &c.mark_column,
        ));
        inner2.target_list.push(tle(
            var(cte_rtindex, cpa_attno as i16, RECORDARRAY, -1, 0),
            n + 1,
            &c.path_column,
        ));
    }
    // WHERE cmc <> cmv
    let quals = cycle.as_ref().map(|c| {
        Expr::Op(OpExpr {
            kind: OpKind::Op,
            opno: c.mark_neop,
            opfuncid: cat.oper(c.mark_neop).map_or(0, |o| o.oprcode),
            opresulttype: BOOL,
            opretset: false,
            opcollid: 0,
            inputcollid: c.mark_collation,
            args: vec![
                var(
                    1,
                    cmc_attno as i16,
                    c.mark_type,
                    c.mark_typmod,
                    c.mark_collation,
                ),
                c.mark_value.clone(),
            ],
            location: Loc(-1),
        })
    });
    let mut newq2 = rel_query(subquery_rte("*TROCRN*", ewcl.clone(), inner2), quals);
    for i in 0..ncols {
        let mut t = tle(
            var(
                1,
                i as i16 + 1,
                cte.coltypes[i],
                cte.coltypmods[i],
                cte.colcollations[i],
            ),
            i + 1,
            &cte.colnames[i],
        );
        if let Some(o) = sq2.target_list.iter().filter(|t| !t.resjunk).nth(i) {
            t.resorigtbl = o.resorigtbl;
            t.resorigcol = o.resorigcol;
        }
        newq2.target_list.push(t);
    }
    if let Some(s) = &search {
        let texpr = if s.breadth_first {
            // ROW(sqc.depth + 1, cols)
            let mut row = search_row.clone().unwrap();
            let fs = Expr::FieldSelect(Box::new(FieldSelect {
                arg: var(1, sqc_attno as i16, RECORD, -1, 0),
                fieldnum: 1,
                resulttype: INT8,
                resulttypmod: -1,
                resultcollid: 0,
            }));
            row.args[0] = Expr::Func(FuncExpr {
                syn: Default::default(),
                funcid: F_INT8INC,
                funcresulttype: INT8,
                funcretset: false,
                funcvariadic: false,
                funcformat: parser::ast::CoercionForm::ExplicitCall,
                funccollid: 0,
                inputcollid: 0,
                args: vec![fs],
                location: Loc(-1),
            });
            Expr::Row(row)
        } else {
            path_cat(search_row.clone().unwrap(), sqc_attno)
        };
        let n = newq2.target_list.len() + 1;
        newq2.target_list.push(tle(texpr, n, &s.seq_column));
    }
    if let Some(c) = &cycle {
        // CASE WHEN ROW(cols) = ANY (cpa) THEN cmv ELSE cmd END
        let row = cycle_row.clone().unwrap();
        let saoe = Expr::ScalarArrayOp(ScalarArrayOpExpr {
            opno: RECORD_EQ_OP,
            opfuncid: F_RECORD_EQ,
            use_or: true,
            inputcollid: 0,
            args: vec![
                Expr::Row(row.clone()),
                var(1, cpa_attno as i16, RECORDARRAY, -1, 0),
            ],
            location: Loc(-1),
        });
        let case = Expr::Case(CaseExpr {
            casetype: c.mark_type,
            casecollid: c.mark_collation,
            arg: None,
            args: vec![CaseWhen {
                expr: saoe,
                result: c.mark_value.clone(),
                location: Loc(-1),
            }],
            defresult: Box::new(c.mark_default.clone()),
            location: Loc(-1),
        });
        let n = newq2.target_list.len() + 1;
        newq2.target_list.push(tle(case, n, &c.mark_column));
        newq2
            .target_list
            .push(tle(path_cat(row, cpa_attno), n + 1, &c.path_column));
    }
    ctequery.rtable[rti2 - 1].kind = RteKind::Subquery(Box::new(newq2));
    std::sync::Arc::make_mut(&mut ctequery.rtable[rti2 - 1].eref.colnames)
        .extend(extra.iter().cloned());

    // ---- the set operation and the CTE's own columns
    let sos = ctequery.set_operations.as_mut().unwrap();
    let add_col = |sos: &mut SetOperationStmt, t: Oid, typmod: i32, coll: Oid| -> Result<()> {
        sos.col_types.push(t);
        sos.col_typmods.push(typmod);
        sos.col_collations.push(coll);
        let n = sos.col_types.len() as i16;
        // the children's output, in the common type
        sos.larg_tlist.push(var(SETOP_VARNO, n, t, typmod, coll));
        sos.rarg_tlist.push(var(SETOP_VARNO, n, t, typmod, coll));
        if !sos.all {
            sos.group_clauses.push(setop_group(cat, t)?);
        }
        Ok(())
    };
    if let Some(t) = search_seq_type {
        add_col(sos, t, -1, 0)?;
    }
    if let Some(c) = &cycle {
        add_col(sos, c.mark_type, c.mark_typmod, c.mark_collation)?;
        add_col(sos, RECORDARRAY, -1, 0)?;
    }
    if let Some(s) = &search {
        let n = ctequery.target_list.len() + 1;
        ctequery.target_list.push(tle(
            var(rti1, sqc_attno as i16, search_seq_type.unwrap(), -1, 0),
            n,
            &s.seq_column,
        ));
    }
    if let Some(c) = &cycle {
        let n = ctequery.target_list.len() + 1;
        ctequery.target_list.push(tle(
            var(
                rti1,
                cmc_attno as i16,
                c.mark_type,
                c.mark_typmod,
                c.mark_collation,
            ),
            n,
            &c.mark_column,
        ));
        ctequery.target_list.push(tle(
            var(rti1, cpa_attno as i16, RECORDARRAY, -1, 0),
            n + 1,
            &c.path_column,
        ));
    }
    cte.query = ctequery;
    cte.colnames = ewcl;
    if let Some(t) = search_seq_type {
        cte.coltypes.push(t);
        cte.coltypmods.push(-1);
        cte.colcollations.push(0);
    }
    if let Some(c) = &cycle {
        cte.coltypes.push(c.mark_type);
        cte.coltypmods.push(c.mark_typmod);
        cte.colcollations.push(c.mark_collation);
        cte.coltypes.push(RECORDARRAY);
        cte.coltypmods.push(-1);
        cte.colcollations.push(0);
    }
    Ok(cte)
}
