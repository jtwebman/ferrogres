//! WITH queries: src/backend/parser/parse_cte.c, and the CTE parts of
//! parse_relation.c (`scanNameSpaceForCTE`, `addRangeTableEntryForCTE`).
//! SEARCH and CYCLE are not supported yet.

use super::{NsItem, ParseState};
use crate::exec::typeio::oid::UNKNOWN;
use crate::nodes::*;
use errors::{Result, error, sqlstate};
use parser::ast::{self, Node, SelectStmt, SetOperation, Stmt, TableRef};
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;
use storage::Oid;
use types::typoid::TEXT;

const DEFAULT_COLLATION_OID: Oid = 100;

/// A WITH item during analysis. A reference to it before its query is
/// done (`query` still `None`) is a recursive self-reference.
#[derive(Debug)]
pub(crate) struct CteItem {
    pub name: String,
    aliascolnames: Vec<String>,
    location: i32,
    materialized: CteMaterialize,
    pub recursive: Cell<bool>,
    refcount: Cell<usize>,
    pub query: RefCell<Option<Query>>,
    cols: RefCell<Option<CteCols>>,
    search: Option<CteSearchClause>,
    cycle_raw: Option<ast::CTECycleClause>,
    /// Set before the WITH query is analyzed (it can read the mark column).
    cycle: RefCell<Option<CteCycleClause>>,
}

/// A WITH item's output columns.
#[derive(Clone, Debug)]
struct CteCols {
    names: Vec<String>,
    types: Vec<Oid>,
    typmods: Vec<i32>,
    colls: Vec<Oid>,
}

impl ParseState<'_> {
    /// `transformWithClause`: analyze the items and put them in scope.
    pub fn transform_with_clause(&mut self, w: &ast::WithClause) -> Result<()> {
        for (i, c) in w.ctes.iter().enumerate() {
            if let Some(c2) = w.ctes[i + 1..].iter().find(|c2| c2.ctename == c.ctename) {
                return Err(self.pos(
                    error!(
                        sqlstate::DUPLICATE_ALIAS,
                        "WITH query name \"%s\" specified more than once", &c2.ctename
                    ),
                    c2.location,
                ));
            }
        }
        let mut stmts: Vec<&Stmt> = Vec::new();
        for c in &w.ctes {
            stmts.push(&c.ctequery);
        }
        let items: Vec<Rc<CteItem>> = w
            .ctes
            .iter()
            .map(|c| {
                Rc::new(CteItem {
                    name: c.ctename.clone(),
                    aliascolnames: c.aliascolnames.clone(),
                    location: c.location,
                    materialized: match c.ctematerialized {
                        ast::CTEMaterialize::Default => CteMaterialize::Default,
                        ast::CTEMaterialize::Always => CteMaterialize::Always,
                        ast::CTEMaterialize::Never => CteMaterialize::Never,
                    },
                    recursive: Cell::new(false),
                    refcount: Cell::new(0),
                    query: RefCell::new(None),
                    cols: RefCell::new(None),
                    search: c.search_clause.as_ref().map(|s| CteSearchClause {
                        col_list: s.search_col_list.clone(),
                        breadth_first: s.search_breadth_first,
                        seq_column: s.search_seq_column.clone(),
                        location: Loc(s.location),
                    }),
                    cycle_raw: c.cycle_clause.clone(),
                    cycle: RefCell::new(None),
                })
            })
            .collect();
        if w.recursive {
            let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
            let order = self.dependency_order(&items, &names, &stmts)?;
            for &i in &order {
                if items[i].recursive.get() {
                    let Stmt::Select(sel) = stmts[i] else {
                        return Err(self.pos(
                            error!(
                                sqlstate::INVALID_RECURSION,
                                "recursive query \"%s\" must not contain data-modifying statements",
                                &items[i].name
                            ),
                            items[i].location,
                        ));
                    };
                    self.check_well_formed_recursion(&items[i], sel)?;
                }
            }
            self.ctes.extend(order.iter().map(|&i| items[i].clone()));
            for &i in &order {
                self.analyze_cte(&items[i], stmts[i])?;
            }
        } else {
            self.future_ctes = items.iter().map(|i| i.name.clone()).collect();
            for (item, s) in items.iter().zip(&stmts) {
                self.analyze_cte(item, s)?;
                self.ctes.push(item.clone());
                self.future_ctes.remove(0);
            }
        }
        Ok(())
    }

    /// `makeDependencyGraph` + `TopologicalSort`: an order with no forward
    /// references; marks self-referencing items recursive.
    fn dependency_order(
        &self,
        items: &[Rc<CteItem>],
        names: &[&str],
        stmts: &[&Stmt],
    ) -> Result<Vec<usize>> {
        let mut deps: Vec<BTreeSet<usize>> = Vec::new();
        for (i, s) in stmts.iter().enumerate() {
            let mut v = DepWalk {
                names,
                cur: i,
                deps: BTreeSet::new(),
                self_ref: false,
                inner: Vec::new(),
            };
            walk_stmt(s, &mut v)?;
            items[i].recursive.set(v.self_ref);
            deps.push(v.deps);
        }
        let mut order: Vec<usize> = (0..items.len()).collect();
        for i in 0..order.len() {
            let Some(j) = (i..order.len()).find(|&j| deps[order[j]].is_empty()) else {
                return Err(self.pos(
                    error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "mutual recursion between WITH items is not implemented"
                    ),
                    items[order[i]].location,
                ));
            };
            order.swap(i, j);
            let done = order[i];
            for &k in &order[i + 1..] {
                deps[k].remove(&done);
            }
        }
        Ok(order)
    }

    /// `checkWellFormedRecursion` for one recursive item.
    fn check_well_formed_recursion(&self, item: &CteItem, s: &SelectStmt) -> Result<()> {
        let invalid = |msg: &'static str, loc: i32| {
            let e = errors::PgError::new(
                errors::Severity::Error,
                sqlstate::FEATURE_NOT_SUPPORTED,
                msg,
                vec![],
            );
            self.pos(e, loc)
        };
        if s.op != SetOperation::Union {
            return Err(self.pos(
                error!(
                    sqlstate::INVALID_RECURSION,
                    "recursive query \"%s\" does not have the form non-recursive-term UNION [ALL] recursive-term",
                    &item.name
                ),
                item.location,
            ));
        }
        let mut v = RecWalk {
            ps: self,
            name: &item.name,
            ctx: RecCtx::Sublink,
            count: 0,
            inner: Vec::new(),
        };
        if let Some(w) = &s.with_clause {
            for c in &w.ctes {
                walk_stmt(&c.ctequery, &mut v)?;
            }
        }
        if let Some(sb) = s.sort_clause.first() {
            return Err(invalid(
                "ORDER BY in a recursive query is not implemented",
                sb.node.location(),
            ));
        }
        if let Some(o) = &s.limit_offset {
            return Err(invalid(
                "OFFSET in a recursive query is not implemented",
                o.location(),
            ));
        }
        if let Some(c) = &s.limit_count {
            return Err(invalid(
                "LIMIT in a recursive query is not implemented",
                c.location(),
            ));
        }
        if !s.locking_clause.is_empty() {
            return Err(invalid(
                "FOR UPDATE/SHARE in a recursive query is not implemented",
                -1,
            ));
        }
        v.ctx = RecCtx::NonRecursiveTerm;
        walk_select(s.larg.as_ref().unwrap(), &mut v)?;
        v.ctx = RecCtx::Ok;
        v.count = 0;
        walk_select(s.rarg.as_ref().unwrap(), &mut v)?;
        if v.count != 1 {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "missing recursive reference"
            ));
        }
        Ok(())
    }

    /// `analyzeCTE`.
    fn analyze_cte(&mut self, item: &Rc<CteItem>, s: &Stmt) -> Result<()> {
        // The cycle mark column's type first: the query can refer to it.
        if let Some(cy) = &item.cycle_raw {
            let cc = self.analyze_cycle_clause(cy)?;
            *item.cycle.borrow_mut() = Some(cc);
        }
        let q = match s {
            Stmt::Select(s) => super::parse_sub_analyze(self, s, Some(item.clone()), true)?,
            dml => {
                let mut ps = ParseState::child(self);
                ps.parent_cte = Some(item.clone());
                let q = super::analyze_in(ps, dml)?;
                // (a data-modifying WITH can't be nested)
                if self.parent.is_some() {
                    return Err(self.pos(
                        error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "WITH clause containing a data-modifying statement must be at the top level"
                        ),
                        item.location,
                    ));
                }
                q
            }
        };
        // GetCTETargetList
        let outputs: Vec<&TargetEntry> = match q.command_type {
            CmdType::Select => &q.target_list,
            _ => &q.returning_list,
        }
        .iter()
        .filter(|t| !t.resjunk)
        .collect();
        if !item.recursive.get() {
            let cols = self.analyze_cte_target_list(item, &outputs)?;
            *item.cols.borrow_mut() = Some(cols);
        } else {
            // The non-recursive term set the types; the whole query must
            // agree.
            let cols = item.cols.borrow().clone().unwrap();
            for (i, te) in outputs.iter().enumerate() {
                let (t, m) = (te.expr.typ(), te.expr.typmod());
                if t != cols.types[i] || m != cols.typmods[i] {
                    let f = |t, m| super::format_type_with_typemod(self.cx, t, m);
                    return Err(self.pos(
                        error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "recursive query \"%s\" column %d has type %s in non-recursive term but type %s overall",
                            &item.name,
                            i as i32 + 1,
                            f(cols.types[i], cols.typmods[i]),
                            f(t, m)
                        )
                        .hint(
                            "Cast the output of the non-recursive term to the correct type.",
                            vec![],
                        ),
                        te.expr.location(),
                    ));
                }
                if te.expr.collation() != cols.colls[i] {
                    let name = |o| {
                        self.cx
                            .cat
                            .collation(o)
                            .map_or(String::new(), |c| c.collname.clone())
                    };
                    return Err(self.pos(
                        error!(
                            sqlstate::COLLATION_MISMATCH,
                            "recursive query \"%s\" column %d has collation \"%s\" in non-recursive term but collation \"%s\" overall",
                            &item.name,
                            i as i32 + 1,
                            name(cols.colls[i]),
                            name(te.expr.collation())
                        )
                        .hint(
                            "Use the COLLATE clause to set the collation of the non-recursive term.",
                            vec![],
                        ),
                        te.expr.location(),
                    ));
                }
            }
        }
        if item.search.is_some() || item.cycle_raw.is_some() {
            self.check_search_cycle(item, &q)?;
        }
        *item.query.borrow_mut() = Some(q);
        Ok(())
    }

    /// The CYCLE clause part of `analyzeCTE`: the mark values' common type
    /// and the `<>` operator.
    fn analyze_cycle_clause(&mut self, cy: &ast::CTECycleClause) -> Result<CteCycleClause> {
        let bool_const = |v: bool| {
            Expr::Const(Const {
                consttype: types::typoid::BOOL,
                consttypmod: -1,
                constcollid: 0,
                constlen: 1,
                value: Some(types::Datum::from_bool(v)),
                location: Loc(-1),
            })
        };
        let mut value = match &cy.cycle_mark_value {
            Some(n) => self.with_kind(super::ExprKind::CycleMark, |ps| ps.transform_expr(n))?,
            None => bool_const(true),
        };
        let mut default = match &cy.cycle_mark_default {
            Some(n) => self.with_kind(super::ExprKind::CycleMark, |ps| ps.transform_expr(n))?,
            None => bool_const(false),
        };
        let t = self
            .cx
            .select_common_type(&[&value, &default], Some("CYCLE"))?;
        value = self.cx.coerce_to_common_type(value, t, "CYCLE/SET/TO")?;
        default = self
            .cx
            .coerce_to_common_type(default, t, "CYCLE/SET/DEFAULT")?;
        // select_common_typmod
        let typmod = if value.typmod() == default.typmod() {
            value.typmod()
        } else {
            -1
        };
        let collation = super::collate::common_collation(self.cx.cat, &[&value, &default]);
        let (_, eq, _) = self.sort_group_operators(t, false, false, -1)?;
        let neop = self.cx.cat.oper(eq).map_or(0, |o| o.oprnegate);
        if neop == 0 {
            return Err(error!(
                sqlstate::UNDEFINED_FUNCTION,
                "could not identify an inequality operator for type %s",
                self.cx.format_type(t)
            ));
        }
        Ok(CteCycleClause {
            col_list: cy.cycle_col_list.clone(),
            mark_column: cy.cycle_mark_column.clone(),
            mark_value: value,
            mark_default: default,
            path_column: cy.cycle_path_column.clone(),
            location: Loc(cy.location),
            mark_type: t,
            mark_typmod: typmod,
            mark_collation: collation,
            mark_neop: neop,
        })
    }

    /// The SEARCH and CYCLE checks of `analyzeCTE`, once the query is
    /// analyzed.
    fn check_search_cycle(&self, item: &CteItem, q: &Query) -> Result<()> {
        let at = |e: errors::PgError, loc: i32| self.pos(e, loc);
        let cols = item.cols.borrow();
        let names: &[String] = cols.as_ref().map_or(&[], |c| &c.names);
        let cycle = item.cycle.borrow();
        let (sloc, cloc) = (
            item.search.as_ref().map_or(-1, |s| s.location.0),
            cycle.as_ref().map_or(-1, |c| c.location.0),
        );
        if !item.recursive.get() {
            return Err(at(
                error!(sqlstate::SYNTAX_ERROR, "WITH query is not recursive"),
                item.location,
            ));
        }
        let Some(sos) = &q.set_operations else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "recursive WITH query without a set operation"
            ));
        };
        if !matches!(sos.larg, SetOpChild::Leaf(_)) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "with a SEARCH or CYCLE clause, the left side of the UNION must be a SELECT"
            ));
        }
        if !matches!(sos.rarg, SetOpChild::Leaf(_)) {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "with a SEARCH or CYCLE clause, the right side of the UNION must be a SELECT"
            ));
        }
        if let Some(s) = &item.search {
            let mut seen: Vec<&String> = Vec::new();
            for c in &s.col_list {
                if !names.contains(c) {
                    return Err(at(
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "search column \"%s\" not in WITH query column list", c
                        ),
                        sloc,
                    ));
                }
                if seen.contains(&c) {
                    return Err(at(
                        error!(
                            sqlstate::DUPLICATE_COLUMN,
                            "search column \"%s\" specified more than once", c
                        ),
                        sloc,
                    ));
                }
                seen.push(c);
            }
            if names.contains(&s.seq_column) {
                return Err(at(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "search sequence column name \"%s\" already used in WITH query column list",
                        &s.seq_column
                    ),
                    sloc,
                ));
            }
        }
        if let Some(cy) = cycle.as_ref() {
            let mut seen: Vec<&String> = Vec::new();
            for c in &cy.col_list {
                if !names.contains(c) {
                    return Err(at(
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "cycle column \"%s\" not in WITH query column list", c
                        ),
                        cloc,
                    ));
                }
                if seen.contains(&c) {
                    return Err(at(
                        error!(
                            sqlstate::DUPLICATE_COLUMN,
                            "cycle column \"%s\" specified more than once", c
                        ),
                        cloc,
                    ));
                }
                seen.push(c);
            }
            if names.contains(&cy.mark_column) {
                return Err(at(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "cycle mark column name \"%s\" already used in WITH query column list",
                        &cy.mark_column
                    ),
                    cloc,
                ));
            }
            if names.contains(&cy.path_column) {
                return Err(at(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "cycle path column name \"%s\" already used in WITH query column list",
                        &cy.path_column
                    ),
                    cloc,
                ));
            }
            if cy.mark_column == cy.path_column {
                return Err(at(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "cycle mark column name and cycle path column name are the same"
                    ),
                    cloc,
                ));
            }
        }
        if let (Some(s), Some(cy)) = (&item.search, cycle.as_ref()) {
            if s.seq_column == cy.mark_column {
                return Err(at(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "search sequence column name and cycle mark column name are the same"
                    ),
                    sloc,
                ));
            }
            if s.seq_column == cy.path_column {
                return Err(at(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "search sequence column name and cycle path column name are the same"
                    ),
                    sloc,
                ));
            }
        }
        Ok(())
    }

    /// `analyzeCTETargetList`: column names (aliases first), types and
    /// collations from the query's output columns.
    fn analyze_cte_target_list(&self, item: &CteItem, outputs: &[&TargetEntry]) -> Result<CteCols> {
        let mut c = CteCols {
            names: item.aliascolnames.clone(),
            types: Vec::new(),
            typmods: Vec::new(),
            colls: Vec::new(),
        };
        for (i, te) in outputs.iter().enumerate() {
            if i >= item.aliascolnames.len() {
                c.names.push(te.resname.clone().unwrap_or_default());
            }
            let (mut t, mut m, mut coll) = (te.expr.typ(), te.expr.typmod(), te.expr.collation());
            if item.recursive.get() && t == UNKNOWN {
                (t, m) = (TEXT, -1);
                if coll == 0 {
                    coll = DEFAULT_COLLATION_OID;
                }
            }
            c.types.push(t);
            c.typmods.push(m);
            c.colls.push(coll);
        }
        if outputs.len() < item.aliascolnames.len() {
            return Err(self.pos(
                error!(
                    sqlstate::INVALID_COLUMN_REFERENCE,
                    "WITH query \"%s\" has %d columns available but %d columns specified",
                    &item.name,
                    outputs.len(),
                    item.aliascolnames.len()
                ),
                item.location,
            ));
        }
        Ok(c)
    }

    /// `determineRecursiveColTypes`: the recursive item's columns from its
    /// non-recursive term (`names` from its leftmost SELECT).
    pub(super) fn determine_recursive_col_types(
        &self,
        names: &[String],
        nonrec: &[Expr],
    ) -> Result<()> {
        let item = self.parent_cte.as_ref().unwrap();
        let tes: Vec<TargetEntry> = nonrec
            .iter()
            .zip(names)
            .enumerate()
            .map(|(i, (e, n))| TargetEntry {
                expr: e.clone(),
                resno: i as i16 + 1,
                resname: Some(n.clone()),
                ressortgroupref: 0,
                resorigtbl: 0,
                resorigcol: 0,
                resjunk: false,
            })
            .collect();
        let refs: Vec<&TargetEntry> = tes.iter().collect();
        let cols = self.analyze_cte_target_list(item, &refs)?;
        *item.cols.borrow_mut() = Some(cols);
        Ok(())
    }

    /// A FROM item naming a WITH query in scope (`scanNameSpaceForCTE` +
    /// `addRangeTableEntryForCTE`).
    pub(super) fn cte_reference(&mut self, rv: &ast::RangeVar) -> Result<Option<NsItem>> {
        if rv.schemaname.is_some() {
            return Ok(None);
        }
        let mut found = None;
        let mut ps = Some(&*self);
        let mut up = 0;
        while let Some(p) = ps {
            if let Some(c) = p.ctes.iter().find(|c| c.name == rv.relname) {
                found = Some((up, c.clone()));
                break;
            }
            ps = p.parent;
            up += 1;
        }
        let Some((levelsup, item)) = found else {
            return Ok(None);
        };
        let self_reference = item.query.borrow().is_none();
        if !self_reference {
            item.refcount.set(item.refcount.get() + 1);
        }
        if let Some(q) = item.query.borrow().as_ref()
            && q.command_type != CmdType::Select
            && q.returning_list.is_empty()
        {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "WITH query \"%s\" does not have a RETURNING clause", &item.name
                ),
                rv.location,
            ));
        }
        let Some(cols) = item.cols.borrow().clone() else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "WITH query \"%s\" referenced before its columns are known", &item.name
            ));
        };
        let alias = rv.alias.as_ref().map(|a| Alias {
            aliasname: a.aliasname.clone(),
            colnames: a.colnames.clone().into(),
        });
        let mut eref = alias.clone().unwrap_or(Alias {
            aliasname: item.name.clone(),
            colnames: Default::default(),
        });
        let naliases = eref.colnames.len();
        if cols.names.len() < naliases {
            return Err(error!(
                sqlstate::INVALID_COLUMN_REFERENCE,
                "table \"%s\" has %d columns available but %d columns specified",
                &eref.aliasname,
                cols.names.len(),
                naliases
            ));
        }
        std::sync::Arc::make_mut(&mut eref.colnames).extend(cols.names[naliases..].iter().cloned());
        // The SEARCH and CYCLE columns follow, hidden from `*`.
        let (mut types, mut typmods, mut colls) =
            (cols.types.clone(), cols.typmods.clone(), cols.colls.clone());
        let mut dontexpand = 0;
        if let Some(s) = &item.search {
            std::sync::Arc::make_mut(&mut eref.colnames).push(s.seq_column.clone());
            types.push(if s.breadth_first {
                catalog::pseudo::RECORD
            } else {
                catalog::pseudo::RECORDARRAY
            });
            typmods.push(-1);
            colls.push(0);
            dontexpand += 1;
        }
        if let Some(cy) = item.cycle.borrow().as_ref() {
            std::sync::Arc::make_mut(&mut eref.colnames).push(cy.mark_column.clone());
            types.push(cy.mark_type);
            typmods.push(cy.mark_typmod);
            colls.push(cy.mark_collation);
            std::sync::Arc::make_mut(&mut eref.colnames).push(cy.path_column.clone());
            types.push(catalog::pseudo::RECORDARRAY);
            typmods.push(-1);
            colls.push(0);
            dontexpand += 2;
        }
        let rtindex = self.add_rte(RangeTblEntry {
            kind: RteKind::Cte {
                ctename: item.name.clone(),
                levelsup,
                self_reference,
            },
            alias,
            eref: eref.clone(),
            security_barrier: false,
            security_quals: Vec::new(),
            perm: None,
            tablesample: None,
        });
        let columns = (0..types.len())
            .map(|i| {
                Some(super::var(
                    rtindex,
                    i as i16 + 1,
                    types[i],
                    typmods[i],
                    colls[i],
                ))
            })
            .collect::<Vec<_>>()
            .into();
        Ok(Some(NsItem {
            rtindex,
            names: eref.into(),
            columns,
            rel_visible: true,
            cols_visible: true,
            lateral_only: false,
            lateral_ok: true,
            returning: Default::default(),
            // (only inside the WITH query itself)
            dontexpand: if levelsup > 0 { dontexpand } else { 0 },
        }))
    }

    /// A FROM item naming a registered transition table
    /// (`get_visible_ENR` + `addRangeTableEntryForENR`).
    pub(super) fn enr_reference(&mut self, rv: &ast::RangeVar) -> Option<NsItem> {
        if rv.schemaname.is_some() {
            return None;
        }
        let cols = self.cx.params?.enr(&rv.relname)?;
        let alias = rv.alias.as_ref().map(|a| Alias {
            aliasname: a.aliasname.clone(),
            colnames: a.colnames.clone().into(),
        });
        let mut eref = alias.clone().unwrap_or(Alias {
            aliasname: rv.relname.clone(),
            colnames: Default::default(),
        });
        let naliases = eref.colnames.len().min(cols.len());
        std::sync::Arc::make_mut(&mut eref.colnames)
            .extend(cols[naliases..].iter().map(|c| c.0.clone()));
        let rtindex = self.add_rte(RangeTblEntry {
            kind: RteKind::Enr {
                name: rv.relname.clone(),
                coltypes: cols.iter().map(|c| c.1).collect(),
                coltypmods: cols.iter().map(|c| c.2).collect(),
            },
            alias,
            eref: eref.clone(),
            security_barrier: false,
            security_quals: Vec::new(),
            perm: None,
            tablesample: None,
        });
        let columns = cols
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let coll = self.cx.cat.typ(c.1).map_or(0, |t| t.typcollation);
                Some(super::var(rtindex, i as i16 + 1, c.1, c.2, coll))
            })
            .collect::<Vec<_>>()
            .into();
        Some(NsItem {
            rtindex,
            names: eref.into(),
            columns,
            rel_visible: true,
            cols_visible: true,
            lateral_only: false,
            lateral_ok: true,
            returning: Default::default(),
            dontexpand: 0,
        })
    }

    /// `isFutureCTE`: a WITH item of an enclosing list not yet in scope.
    pub(super) fn is_future_cte(&self, name: &str) -> bool {
        let mut ps = Some(self);
        while let Some(p) = ps {
            if p.future_ctes.iter().any(|c| c == name) {
                return true;
            }
            ps = p.parent;
        }
        false
    }

    /// The analyzed WITH list of this query, for `Query.cte_list`.
    pub(super) fn take_cte_list(&mut self) -> Vec<CommonTableExpr> {
        std::mem::take(&mut self.ctes)
            .into_iter()
            .map(|c| {
                let cols = c.cols.borrow_mut().take().unwrap();
                CommonTableExpr {
                    ctename: c.name.clone(),
                    materialized: c.materialized,
                    recursive: c.recursive.get(),
                    refcount: c.refcount.get(),
                    query: c.query.borrow_mut().take().unwrap(),
                    colnames: cols.names,
                    aliascolnames: c.aliascolnames.clone(),
                    coltypes: cols.types,
                    coltypmods: cols.typmods,
                    colcollations: cols.colls,
                    search_clause: c.search.clone(),
                    cycle_clause: c.cycle.borrow_mut().take(),
                }
            })
            .collect()
    }
}

/// A walk over a raw (unanalyzed) statement (`raw_expression_tree_walker`
/// with a callback); the hooks return whether they handled the node.
trait RawVisitor {
    fn range_var(&mut self, rv: &ast::RangeVar) -> Result<()>;
    fn select(&mut self, _s: &SelectStmt) -> Result<bool> {
        Ok(false)
    }
    fn join(&mut self, _j: &ast::JoinExpr) -> Result<bool> {
        Ok(false)
    }
    fn sublink(&mut self, _s: &ast::SubLink) -> Result<bool> {
        Ok(false)
    }
}

/// A WITH item's raw statement: a SELECT or a data-modifying statement
/// (its target, sources and RETURNING list).
fn walk_stmt(s: &Stmt, v: &mut dyn RawVisitor) -> Result<()> {
    let targets = |l: &[ast::ResTarget], v: &mut dyn RawVisitor| {
        l.iter()
            .filter_map(|t| t.val.as_ref())
            .try_for_each(|n| walk_node(n, v))
    };
    let returning = |r: &Option<ast::ReturningClause>, v: &mut dyn RawVisitor| match r {
        Some(r) => targets(&r.exprs, v),
        None => Ok(()),
    };
    // raw_expression_tree_walker: a DML statement's own WITH list
    let with = |w: &Option<ast::WithClause>, v: &mut dyn RawVisitor| match w {
        Some(w) => w.ctes.iter().try_for_each(|c| walk_stmt(&c.ctequery, v)),
        None => Ok(()),
    };
    match s {
        Stmt::Select(s) => walk_select(s, v),
        Stmt::Insert(i) => {
            with(&i.with_clause, v)?;
            v.range_var(&i.relation)?;
            if let Some(s) = &i.select_stmt {
                walk_select(s, v)?;
            }
            returning(&i.returning_clause, v)
        }
        Stmt::Update(u) => {
            with(&u.with_clause, v)?;
            v.range_var(&u.relation)?;
            targets(&u.target_list, v)?;
            for t in &u.from_clause {
                walk_table_ref(t, v)?;
            }
            if let Some(n) = &u.where_clause {
                walk_node(n, v)?;
            }
            returning(&u.returning_clause, v)
        }
        Stmt::Delete(d) => {
            with(&d.with_clause, v)?;
            v.range_var(&d.relation)?;
            for t in &d.using_clause {
                walk_table_ref(t, v)?;
            }
            if let Some(n) = &d.where_clause {
                walk_node(n, v)?;
            }
            returning(&d.returning_clause, v)
        }
        Stmt::Merge(m) => {
            with(&m.with_clause, v)?;
            v.range_var(&m.relation)?;
            walk_table_ref(&m.source_relation, v)?;
            walk_node(&m.join_condition, v)?;
            for w in &m.merge_when_clauses {
                if let Some(n) = &w.condition {
                    walk_node(n, v)?;
                }
                targets(&w.target_list, v)?;
                walk_nodes(&w.values, v)?;
            }
            returning(&m.returning_clause, v)
        }
        _ => Ok(()),
    }
}

fn walk_select(s: &SelectStmt, v: &mut dyn RawVisitor) -> Result<()> {
    if !v.select(s)? {
        walk_select_children(s, v)?;
    }
    Ok(())
}

/// A SELECT's parts, its WITH clause aside.
fn walk_select_children(s: &SelectStmt, v: &mut dyn RawVisitor) -> Result<()> {
    if let Some(d) = &s.distinct_clause {
        walk_nodes(d, v)?;
    }
    for t in &s.target_list {
        if let Some(n) = &t.val {
            walk_node(n, v)?;
        }
    }
    for t in &s.from_clause {
        walk_table_ref(t, v)?;
    }
    for n in s.where_clause.iter().chain(&s.having_clause) {
        walk_node(n, v)?;
    }
    walk_nodes(&s.group_clause, v)?;
    for l in &s.values_lists {
        walk_nodes(l, v)?;
    }
    for sb in &s.sort_clause {
        walk_node(&sb.node, v)?;
    }
    for n in s.limit_offset.iter().chain(&s.limit_count) {
        walk_node(n, v)?;
    }
    for a in s.larg.iter().chain(&s.rarg) {
        walk_select(a, v)?;
    }
    Ok(())
}

fn walk_table_ref(t: &TableRef, v: &mut dyn RawVisitor) -> Result<()> {
    match t {
        TableRef::RangeVar(rv) => v.range_var(rv),
        TableRef::RangeSubselect(rs) => walk_select(&rs.subquery, v),
        TableRef::RangeFunction(rf) => walk_nodes(&rf.functions, v),
        TableRef::JoinExpr(j) => {
            if !v.join(j)? {
                walk_table_ref(&j.larg, v)?;
                walk_table_ref(&j.rarg, v)?;
                if let Some(q) = &j.quals {
                    walk_node(q, v)?;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn walk_nodes(l: &[Node], v: &mut dyn RawVisitor) -> Result<()> {
    l.iter().try_for_each(|n| walk_node(n, v))
}

fn walk_node(n: &Node, v: &mut dyn RawVisitor) -> Result<()> {
    let opt = |n: &Option<Node>, v: &mut dyn RawVisitor| match n {
        Some(n) => walk_node(n, v),
        None => Ok(()),
    };
    match n {
        Node::SubLink(s) => {
            if !v.sublink(s)? {
                opt(&s.testexpr, v)?;
                walk_select(&s.subselect, v)?;
            }
            Ok(())
        }
        Node::AExpr(a) => {
            opt(&a.lexpr, v)?;
            opt(&a.rexpr, v)
        }
        Node::BoolExpr(b) => walk_nodes(&b.args, v),
        Node::TypeCast(t) => walk_node(&t.arg, v),
        Node::CollateClause(c) => opt(&c.arg, v),
        Node::FuncCall(f) => {
            walk_nodes(&f.args, v)?;
            for sb in &f.agg_order {
                walk_node(&sb.node, v)?;
            }
            opt(&f.agg_filter, v)
        }
        Node::NamedArgExpr(a) => walk_node(&a.arg, v),
        Node::AIndirection(a) => {
            walk_node(&a.arg, v)?;
            for el in &a.indirection {
                if let ast::IndirectionEl::AIndices(i) = el {
                    opt(&i.lidx, v)?;
                    opt(&i.uidx, v)?;
                }
            }
            Ok(())
        }
        Node::AArrayExpr(a) => walk_nodes(&a.elements, v),
        Node::CaseExpr(c) => {
            opt(&c.arg, v)?;
            for w in &c.args {
                walk_node(&w.expr, v)?;
                walk_node(&w.result, v)?;
            }
            opt(&c.defresult, v)
        }
        Node::NullTest(t) => walk_node(&t.arg, v),
        Node::BooleanTest(t) => walk_node(&t.arg, v),
        Node::RowExpr(r) => walk_nodes(&r.args, v),
        Node::CoalesceExpr(c) => walk_nodes(&c.args, v),
        Node::MinMaxExpr(m) => walk_nodes(&m.args, v),
        Node::List(l) => walk_nodes(l, v),
        _ => Ok(()),
    }
}

/// `makeDependencyGraphWalker`: references from item `cur` to the items
/// of the WITH list being analyzed (`names`), unless an inner WITH
/// captures the name.
struct DepWalk<'a> {
    names: &'a [&'a str],
    cur: usize,
    deps: BTreeSet<usize>,
    self_ref: bool,
    /// The inner WITH lists' names in scope (`innerwiths`).
    inner: Vec<Vec<String>>,
}

impl RawVisitor for DepWalk<'_> {
    fn range_var(&mut self, rv: &ast::RangeVar) -> Result<()> {
        if rv.schemaname.is_some() || self.inner.iter().flatten().any(|n| *n == rv.relname) {
            return Ok(());
        }
        if let Some(i) = self.names.iter().position(|n| *n == rv.relname) {
            if i == self.cur {
                self.self_ref = true;
            } else {
                self.deps.insert(i);
            }
        }
        Ok(())
    }

    fn select(&mut self, s: &SelectStmt) -> Result<bool> {
        let Some(w) = &s.with_clause else {
            return Ok(false);
        };
        // WalkInnerWith
        if w.recursive {
            self.inner
                .push(w.ctes.iter().map(|c| c.ctename.clone()).collect());
            for c in &w.ctes {
                walk_stmt(&c.ctequery, self)?;
            }
        } else {
            self.inner.push(Vec::new());
            for c in &w.ctes {
                walk_stmt(&c.ctequery, self)?;
                self.inner.last_mut().unwrap().push(c.ctename.clone());
            }
        }
        walk_select_children(s, self)?;
        self.inner.pop();
        Ok(true)
    }
}

/// `RecursionContext`: where a self-reference sits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RecCtx {
    Ok,
    NonRecursiveTerm,
    Sublink,
    OuterJoin,
    Intersect,
    Except,
}

/// `checkWellFormedRecursionWalker`.
struct RecWalk<'a, 'p> {
    ps: &'a ParseState<'p>,
    name: &'a str,
    ctx: RecCtx,
    count: usize,
    inner: Vec<Vec<String>>,
}

impl RecWalk<'_, '_> {
    /// `checkWellFormedSelectStmt`.
    fn select_stmt(&mut self, s: &SelectStmt) -> Result<()> {
        let saved = self.ctx;
        if saved != RecCtx::Ok {
            return walk_select_children(s, self);
        }
        match s.op {
            SetOperation::None | SetOperation::Union => walk_select_children(s, self),
            SetOperation::Intersect | SetOperation::Except => {
                let except = s.op == SetOperation::Except;
                if s.all {
                    self.ctx = if except {
                        RecCtx::Except
                    } else {
                        RecCtx::Intersect
                    };
                }
                walk_select(s.larg.as_ref().unwrap(), self)?;
                if except {
                    self.ctx = RecCtx::Except;
                }
                walk_select(s.rarg.as_ref().unwrap(), self)?;
                self.ctx = saved;
                for sb in &s.sort_clause {
                    walk_node(&sb.node, self)?;
                }
                for n in s.limit_offset.iter().chain(&s.limit_count) {
                    walk_node(n, self)?;
                }
                Ok(())
            }
        }
    }
}

impl RawVisitor for RecWalk<'_, '_> {
    fn range_var(&mut self, rv: &ast::RangeVar) -> Result<()> {
        if rv.schemaname.is_some()
            || self.inner.iter().flatten().any(|n| *n == rv.relname)
            || rv.relname != self.name
        {
            return Ok(());
        }
        let msg = match self.ctx {
            RecCtx::Ok => None,
            RecCtx::NonRecursiveTerm => Some(error!(
                sqlstate::INVALID_RECURSION,
                "recursive reference to query \"%s\" must not appear within its non-recursive term",
                self.name
            )),
            RecCtx::Sublink => Some(error!(
                sqlstate::INVALID_RECURSION,
                "recursive reference to query \"%s\" must not appear within a subquery", self.name
            )),
            RecCtx::OuterJoin => Some(error!(
                sqlstate::INVALID_RECURSION,
                "recursive reference to query \"%s\" must not appear within an outer join",
                self.name
            )),
            RecCtx::Intersect => Some(error!(
                sqlstate::INVALID_RECURSION,
                "recursive reference to query \"%s\" must not appear within INTERSECT", self.name
            )),
            RecCtx::Except => Some(error!(
                sqlstate::INVALID_RECURSION,
                "recursive reference to query \"%s\" must not appear within EXCEPT", self.name
            )),
        };
        if let Some(e) = msg {
            return Err(self.ps.pos(e, rv.location));
        }
        self.count += 1;
        if self.count > 1 {
            return Err(self.ps.pos(
                error!(
                    sqlstate::INVALID_RECURSION,
                    "recursive reference to query \"%s\" must not appear more than once", self.name
                ),
                rv.location,
            ));
        }
        Ok(())
    }

    fn select(&mut self, s: &SelectStmt) -> Result<bool> {
        if let Some(w) = &s.with_clause {
            if w.recursive {
                self.inner
                    .push(w.ctes.iter().map(|c| c.ctename.clone()).collect());
                for c in &w.ctes {
                    walk_stmt(&c.ctequery, self)?;
                }
            } else {
                self.inner.push(Vec::new());
                for c in &w.ctes {
                    walk_stmt(&c.ctequery, self)?;
                    self.inner.last_mut().unwrap().push(c.ctename.clone());
                }
            }
            self.select_stmt(s)?;
            self.inner.pop();
        } else {
            self.select_stmt(s)?;
        }
        Ok(true)
    }

    fn join(&mut self, j: &ast::JoinExpr) -> Result<bool> {
        use ast::JoinType::*;
        let saved = self.ctx;
        let outer = if saved == RecCtx::Ok {
            RecCtx::OuterJoin
        } else {
            saved
        };
        let (l, r) = match j.jointype {
            Inner => (saved, saved),
            Left => (saved, outer),
            Full => (outer, outer),
            Right => (outer, saved),
            Semi | Anti | RightSemi | RightAnti | UniqueOuter | UniqueInner
            | UniqueInnerPartial => unreachable!("planner-only join type"),
        };
        self.ctx = l;
        walk_table_ref(&j.larg, self)?;
        self.ctx = r;
        walk_table_ref(&j.rarg, self)?;
        self.ctx = saved;
        if let Some(q) = &j.quals {
            walk_node(q, self)?;
        }
        Ok(true)
    }

    fn sublink(&mut self, s: &ast::SubLink) -> Result<bool> {
        let saved = self.ctx;
        self.ctx = RecCtx::Sublink;
        walk_select(&s.subselect, self)?;
        self.ctx = saved;
        if let Some(t) = &s.testexpr {
            walk_node(t, self)?;
        }
        Ok(true)
    }
}
