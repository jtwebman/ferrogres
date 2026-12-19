//! Range table and name lookup: src/backend/parser/parse_relation.c.

use super::{NsItem, ParseState, var};
use crate::nodes::*;
use errors::{Result, error, sqlstate};
use parser::ast;
use storage::Oid;

/// `MAX_FUZZY_DISTANCE`.
const MAX_FUZZY_DISTANCE: usize = 3;

/// `specialAttNum`: a system column's attnum.
fn special_att_num(name: &str) -> Option<i16> {
    Some(match name {
        "ctid" => -1,
        "xmin" => -2,
        "cmin" => -3,
        "xmax" => -4,
        "cmax" => -5,
        "tableoid" => -6,
        _ => return None,
    })
}

/// Levenshtein distance over characters (`varstr_levenshtein` with unit
/// costs; the `_less_equal` bound only saves work, so it isn't needed).
fn levenshtein(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, &cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != cb);
            cur.push(sub.min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// `FuzzyAttrMatchState`.
struct Fuzzy {
    distance: usize,
    first: Option<(usize, usize)>,
    second: Option<(usize, usize)>,
    exact1: Option<usize>,
    exact2: Option<usize>,
}

impl ParseState<'_> {
    /// `parserOpenTable`: a FROM item or INSERT target, errors pointing at it.
    pub fn range_var_relid(&self, rv: &ast::RangeVar) -> Result<Oid> {
        let r = self.cx.cat.range_var_get_relid(
            self.cx.sp,
            rv.catalogname.as_deref(),
            rv.schemaname.as_deref(),
            &rv.relname,
            true,
        );
        let e = match r {
            Ok(Some(o)) => {
                self.cx.opened.rels.borrow_mut().push((o, rv.location));
                return Ok(o);
            }
            Err(e) => e,
            Ok(None) => match &rv.schemaname {
                Some(s) => error!(
                    sqlstate::UNDEFINED_TABLE,
                    "relation \"%s.%s\" does not exist", s, &rv.relname
                ),
                None if self.is_future_cte(&rv.relname) => error!(
                    sqlstate::UNDEFINED_TABLE,
                    "relation \"%s\" does not exist", &rv.relname
                )
                .detail(
                    "There is a WITH item named \"%s\", but it cannot be referenced from this part of the query.",
                    errors::args![&rv.relname],
                )
                .hint(
                    "Use WITH RECURSIVE, or re-order the WITH items to remove forward references.",
                    vec![],
                ),
                None => error!(
                    sqlstate::UNDEFINED_TABLE,
                    "relation \"%s\" does not exist", &rv.relname
                ),
            },
        };
        Err(self.pos(e, rv.location))
    }

    /// `addRangeTableEntry` + `buildNSItemFromTupleDesc`.
    pub fn add_relation(&mut self, rv: &ast::RangeVar) -> Result<NsItem> {
        let relid = self.range_var_relid(rv)?;
        let rel = self.cx.cat.rel(relid).unwrap();
        let relkind = rel.relkind;
        let attrs = self.cx.cat.columns(relid);
        // the relation's own column names, kept per catalog snapshot
        // (relcache's rd_att)
        struct ColNames(std::sync::Arc<Vec<String>>);
        let mut colnames = (self.cx.cat)
            .rel_derived(relid, || {
                let names = attrs.iter().map(|a| match a.attisdropped {
                    true => String::new(),
                    false => a.attname.clone(),
                });
                Ok(ColNames(std::sync::Arc::new(names.collect())))
            })?
            .0
            .clone();
        let alias = rv.alias.as_ref().map(|a| Alias {
            aliasname: a.aliasname.clone(),
            colnames: a.colnames.clone().into(),
        });
        let aliasname = alias
            .as_ref()
            .map_or(rv.relname.clone(), |a| a.aliasname.clone());
        if let Some(a) = &alias {
            // buildRelationAliases: dropped columns take no alias
            let live = attrs.iter().filter(|a| !a.attisdropped).count();
            if a.colnames.len() > live {
                return Err(error!(
                    sqlstate::INVALID_COLUMN_REFERENCE,
                    "table \"%s\" has %d columns available but %d columns specified",
                    &aliasname,
                    live,
                    a.colnames.len()
                ));
            }
            let live = (std::sync::Arc::make_mut(&mut colnames).iter_mut())
                .zip(attrs.iter())
                .filter(|(_, a)| !a.attisdropped);
            for ((c, _), n) in live.zip(a.colnames.iter()) {
                *c = n.clone();
            }
        }
        let rtindex = self.rtable.len() + 1;
        let columns = attrs
            .iter()
            .map(|a| {
                (!a.attisdropped)
                    .then(|| var(rtindex, a.attnum, a.atttypid, a.atttypmod, a.attcollation))
            })
            .collect::<Vec<_>>()
            .into();
        let eref = Alias {
            aliasname,
            colnames,
        };
        self.add_rte(RangeTblEntry {
            kind: RteKind::Relation {
                relid,
                relkind,
                inh: rv.inh,
            },
            alias,
            eref: eref.clone(),
            security_barrier: false,
            security_quals: Vec::new(),
            perm: None,
            tablesample: None,
        });
        Ok(NsItem {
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

    /// `scanRTEForColumn` over an item's names; system columns of plain
    /// relations too. Returns the attnum.
    fn scan_rte_for_column(
        &self,
        ns: &NsItem,
        colname: &str,
        location: i32,
    ) -> Result<Option<i16>> {
        let mut result = None;
        for (i, c) in ns.names.colnames.iter().enumerate() {
            if c == colname {
                if result.is_some() {
                    return Err(self.pos(
                        error!(
                            sqlstate::AMBIGUOUS_COLUMN,
                            "column reference \"%s\" is ambiguous", colname
                        ),
                        location,
                    ));
                }
                result = Some(i as i16 + 1);
            }
        }
        if result.is_some() {
            return Ok(result);
        }
        if let RteKind::Relation { relid, relkind, .. } = &self.rtable[ns.rtindex - 1].kind
            && *relkind != b'c'
            && let Some(att) = special_att_num(colname)
            && self.cx.cat.attribute(*relid, att).is_some()
        {
            return Ok(Some(att));
        }
        Ok(None)
    }

    /// `scanNSItemForColumn`.
    pub fn scan_nsitem_for_column(
        &self,
        ns: &NsItem,
        colname: &str,
        location: i32,
    ) -> Result<Option<Expr>> {
        let Some(attnum) = self.scan_rte_for_column(ns, colname, location)? else {
            return Ok(None);
        };
        // matches parse_relation.c scanNSItemForColumn: no system column
        // but tableoid in a MERGE WHEN condition
        if self.expr_kind == super::ExprKind::MergeWhen && attnum < 0 && attnum != -6 {
            return Err(self.pos(
                error!(
                    sqlstate::INVALID_COLUMN_REFERENCE,
                    "cannot use system column \"%s\" in MERGE WHEN condition", colname
                ),
                location,
            ));
        }
        if self.expr_kind == super::ExprKind::GeneratedColumn && attnum < 0 && attnum != -6 {
            return Err(self.pos(
                error!(
                    sqlstate::INVALID_COLUMN_REFERENCE,
                    "cannot use system column \"%s\" in column generation expression", colname
                ),
                location,
            ));
        }
        let mut e = if attnum > 0 {
            match &ns.columns[attnum as usize - 1] {
                Some(e) => e.clone(),
                None => {
                    return Err(error!(
                        sqlstate::UNDEFINED_COLUMN,
                        "column \"%s\" of relation \"%s\" does not exist",
                        colname,
                        &ns.names.aliasname
                    ));
                }
            }
        } else {
            let RteKind::Relation { relid, .. } = self.rtable[ns.rtindex - 1].kind else {
                unreachable!()
            };
            let a = self.cx.cat.attribute(relid, attnum).unwrap();
            let mut v = var(ns.rtindex, attnum, a.atttypid, a.atttypmod, a.attcollation);
            if let Expr::Var(x) = &mut v {
                x.varreturningtype = ns.returning;
            }
            v
        };
        match &mut e {
            Expr::Var(v) => v.location = Loc(location),
            Expr::Coalesce(c) => c.location = Loc(location),
            _ => {}
        }
        self.mark_nullable(&mut e);
        Ok(Some(e))
    }

    /// `colNameToVar`: an unqualified column through the namespace, then
    /// (unless `local_only`) the outer query levels'.
    pub fn col_name_to_var(
        &self,
        colname: &str,
        local_only: bool,
        location: i32,
    ) -> Result<Option<Expr>> {
        let mut ps = Some(self);
        let mut up = 0;
        while let Some(p) = ps {
            let mut result = None;
            for ns in p.namespace.iter().filter(|n| n.cols_visible) {
                if ns.lateral_only && !p.lateral_active {
                    continue;
                }
                if let Some(e) = p.scan_nsitem_for_column(ns, colname, location)? {
                    if result.is_some() {
                        return Err(self.pos(
                            error!(
                                sqlstate::AMBIGUOUS_COLUMN,
                                "column reference \"%s\" is ambiguous", colname
                            ),
                            location,
                        ));
                    }
                    p.check_lateral_ref_ok(ns, location)?;
                    result = Some(e);
                }
            }
            if let Some(mut e) = result {
                increment_levels_up(&mut e, up);
                return Ok(Some(e));
            }
            if local_only {
                break;
            }
            ps = p.parent;
            up += 1;
        }
        Ok(None)
    }

    /// `check_lateral_ref_ok`.
    fn check_lateral_ref_ok(&self, ns: &NsItem, location: i32) -> Result<()> {
        if ns.lateral_only && !ns.lateral_ok {
            let refname = &ns.names.aliasname;
            let e = error!(
                sqlstate::INVALID_COLUMN_REFERENCE,
                "invalid reference to FROM-clause entry for table \"%s\"", refname
            );
            let e = if self.target_rti == Some(ns.rtindex) {
                e.hint(
                    "There is an entry for table \"%s\", but it cannot be referenced from this part of the query.",
                    errors::args![refname],
                )
            } else {
                e.detail(
                    "The combining JOIN type must be INNER or LEFT for a LATERAL reference.",
                    vec![],
                )
            };
            return Err(self.pos(e, location));
        }
        Ok(())
    }

    /// `refnameNamespaceItem`: the visible FROM item `[schema.]name`, here
    /// or at an outer level: (levels up, namespace index there).
    pub fn refname_nsitem(
        &self,
        schema: Option<&str>,
        name: &str,
        location: i32,
    ) -> Result<Option<(u32, usize)>> {
        let relid = match schema {
            Some(s) => {
                let relid = self
                    .cx
                    .cat
                    .range_var_get_relid(self.cx.sp, None, Some(s), name, true)
                    .map_err(|e| self.pos(e, location))?;
                match relid {
                    Some(r) => Some(r),
                    None => return Ok(None),
                }
            }
            None => None,
        };
        let mut ps = Some(self);
        let mut up = 0;
        while let Some(p) = ps {
            let mut result = None;
            for (i, ns) in p.namespace.iter().enumerate() {
                if !ns.rel_visible || (ns.lateral_only && !p.lateral_active) {
                    continue;
                }
                let rte = &p.rtable[ns.rtindex - 1];
                let hit = match relid {
                    Some(relid) => {
                        rte.alias.is_none()
                            && ns.returning == ReturningType::Default
                            && matches!(rte.kind, RteKind::Relation { relid: r, .. } if r == relid)
                    }
                    None => ns.names.aliasname == name,
                };
                if !hit {
                    continue;
                }
                if result.is_some() {
                    let e = match relid {
                        Some(r) => error!(
                            sqlstate::AMBIGUOUS_ALIAS,
                            "table reference %u is ambiguous", r
                        ),
                        None => error!(
                            sqlstate::AMBIGUOUS_ALIAS,
                            "table reference \"%s\" is ambiguous", name
                        ),
                    };
                    return Err(self.pos(e, location));
                }
                p.check_lateral_ref_ok(ns, location)?;
                result = Some(i);
            }
            if let Some(i) = result {
                return Ok(Some((up, i)));
            }
            ps = p.parent;
            up += 1;
        }
        Ok(None)
    }

    /// The range tables of this level and the outer ones, innermost first:
    /// (levels up, range table index - 1, entry).
    fn all_rtes(&self) -> Vec<(u32, usize, &RangeTblEntry)> {
        let mut out = Vec::new();
        let mut ps = Some(self);
        let mut up = 0;
        while let Some(p) = ps {
            out.extend(p.rtable.iter().enumerate().map(|(i, r)| (up, i, r)));
            ps = p.parent;
            up += 1;
        }
        out
    }

    /// `errorMissingRTE`.
    pub fn error_missing_rte(
        &self,
        schema: Option<&str>,
        relname: &str,
        location: i32,
    ) -> errors::PgError {
        // searchRangeTableForRel
        let relid = self
            .cx
            .cat
            .range_var_get_relid(self.cx.sp, None, schema, relname, true)
            .ok()
            .flatten();
        let found = self.all_rtes().into_iter().find(|(_, _, rte)| {
            matches!(rte.kind, RteKind::Relation { relid: r, .. } if Some(r) == relid)
                || matches!(&rte.kind, RteKind::Cte { ctename, .. }
                    if schema.is_none() && ctename == relname)
                || rte.eref.aliasname == relname
        });
        let e = match found {
            Some((up, i, rte)) => {
                let bad_alias = rte.alias.is_some()
                    && rte.eref.aliasname != relname
                    && self
                        .refname_nsitem(None, &rte.eref.aliasname, location)
                        .ok()
                        .flatten()
                        .is_some_and(|(u, n)| u == up && self.up(u).namespace[n].rtindex == i + 1);
                let e = error!(
                    sqlstate::UNDEFINED_TABLE,
                    "invalid reference to FROM-clause entry for table \"%s\"", relname
                );
                if bad_alias {
                    e.hint(
                        "Perhaps you meant to reference the table alias \"%s\".",
                        errors::args![&rte.eref.aliasname],
                    )
                } else {
                    let e = e.detail(
                        "There is an entry for table \"%s\", but it cannot be referenced from this part of the query.",
                        errors::args![&rte.eref.aliasname],
                    );
                    if self.rte_visible_if_lateral(up, i) {
                        e.hint(
                            "To reference that table, you must mark this subquery with LATERAL.",
                            vec![],
                        )
                    } else {
                        e
                    }
                }
            }
            None => error!(
                sqlstate::UNDEFINED_TABLE,
                "missing FROM-clause entry for table \"%s\"", relname
            ),
        };
        self.pos(e, location)
    }

    /// The namespace item of range table entry `ri` (0-based) `up` levels out.
    fn nsitem_for_rte(&self, up: u32, ri: usize) -> Option<&NsItem> {
        self.up(up).namespace.iter().find(|n| n.rtindex == ri + 1)
    }

    /// `rte_visible_if_lateral`.
    fn rte_visible_if_lateral(&self, up: u32, ri: usize) -> bool {
        !self.lateral_active
            && self
                .nsitem_for_rte(up, ri)
                .is_some_and(|n| n.lateral_only && n.lateral_ok)
    }

    /// `rte_visible_if_qualified`.
    fn rte_visible_if_qualified(&self, up: u32, ri: usize) -> bool {
        self.nsitem_for_rte(up, ri)
            .is_some_and(|n| n.rel_visible && !n.cols_visible)
    }

    /// `errorMissingColumn`, with the fuzzy-match hints.
    pub fn error_missing_column(
        &self,
        relname: Option<&str>,
        colname: &str,
        location: i32,
    ) -> errors::PgError {
        let mut st = Fuzzy {
            distance: MAX_FUZZY_DISTANCE + 1,
            first: None,
            second: None,
            exact1: None,
            exact2: None,
        };
        // searchRangeTableForCol
        let rtes = self.all_rtes();
        for (i, &(_, _, rte)) in rtes.iter().enumerate() {
            if matches!(rte.kind, RteKind::Join { .. }) {
                continue;
            }
            let penalty = relname.map_or(0, |a| levenshtein(a, &rte.eref.aliasname));
            let mut exact = false;
            for (j, actual) in rte.eref.colnames.iter().enumerate() {
                if actual == colname {
                    exact = true;
                }
                // updateFuzzyAttrMatchState
                if penalty > st.distance || actual.is_empty() {
                    continue;
                }
                let d = levenshtein(actual, colname);
                if d > colname.chars().count() / 2 {
                    continue;
                }
                let d = d + penalty;
                if d < st.distance {
                    st.distance = d;
                    st.first = Some((i, j));
                    st.second = None;
                } else if d == st.distance {
                    if st.second.is_some() {
                        st.first = None;
                        st.second = None;
                    } else if st.first.is_some() {
                        st.second = Some((i, j));
                    }
                }
            }
            if !exact
                && let RteKind::Relation { relid, relkind, .. } = rte.kind
                && relkind != b'c'
                && special_att_num(colname)
                    .is_some_and(|a| self.cx.cat.attribute(relid, a).is_some())
            {
                exact = true;
            }
            if exact && penalty == 0 {
                if st.exact1.is_none() {
                    st.exact1 = Some(i);
                } else {
                    st.exact2 = Some(i);
                }
            }
        }
        let msg = || match relname {
            Some(r) => error!(
                sqlstate::UNDEFINED_COLUMN,
                "column %s.%s does not exist", r, colname
            ),
            None => error!(
                sqlstate::UNDEFINED_COLUMN,
                "column \"%s\" does not exist", colname
            ),
        };
        let name = |(i, j): (usize, usize)| {
            let rte = rtes[i].2;
            (rte.eref.aliasname.clone(), rte.eref.colnames[j].clone())
        };
        let e = if let Some(x1) = st.exact1 {
            if st.exact2.is_some() {
                let e = msg().detail(
                    "There are columns named \"%s\", but they are in tables that cannot be referenced from this part of the query.",
                    errors::args![colname],
                );
                if relname.is_none() {
                    e.hint("Try using a table-qualified name.", vec![])
                } else {
                    e
                }
            } else {
                let e = msg().detail(
                    "There is a column named \"%s\" in table \"%s\", but it cannot be referenced from this part of the query.",
                    errors::args![colname, &rtes[x1].2.eref.aliasname],
                );
                let (up, ri, _) = rtes[x1];
                if self.rte_visible_if_lateral(up, ri) {
                    e.hint(
                        "To reference that column, you must mark this subquery with LATERAL.",
                        vec![],
                    )
                } else if relname.is_none() && self.rte_visible_if_qualified(up, ri) {
                    e.hint(
                        "To reference that column, you must use a table-qualified name.",
                        vec![],
                    )
                } else {
                    e
                }
            }
        } else {
            match (st.first, st.second) {
                (None, _) => msg(),
                (Some(f), None) => {
                    let (a, c) = name(f);
                    msg().hint(
                        "Perhaps you meant to reference the column \"%s.%s\".",
                        errors::args![a, c],
                    )
                }
                (Some(f), Some(s)) => {
                    let (a1, c1) = name(f);
                    let (a2, c2) = name(s);
                    msg().hint(
                        "Perhaps you meant to reference the column \"%s.%s\" or the column \"%s.%s\".",
                        errors::args![a1, c1, a2, c2],
                    )
                }
            }
        };
        self.pos(e, location)
    }

    /// A whole-row reference to namespace item `n` of the query `up` levels
    /// out (`makeWholeRowVar`). Stock uses a whole-row Var; this is the
    /// row of its columns (a typed row for a table, `record` otherwise).
    // ponytail: EXPLAIN VERBOSE shows ROW(...) where stock shows `t.*`.
    fn whole_row_expr(&self, up: u32, n: usize, loc: i32) -> Result<Expr> {
        let p = self.up(up);
        let ns = &p.namespace[n];
        // makeWholeRowVar: a function returning a base type is its value
        if let RteKind::Function {
            functions,
            ordinality: false,
        } = &p.rtable[ns.rtindex - 1].kind
            && let [f] = &functions[..]
            && f.colcount == 1
            && f.funcexpr.typ() != catalog::pseudo::RECORD
            && !self.cx.is_complex(f.funcexpr.typ())
            && let Some(Some(e)) = ns.columns.first()
        {
            let mut e = e.clone();
            p.mark_nullable(&mut e);
            increment_levels_up(&mut e, up);
            return Ok(e);
        }
        let mut args = Vec::new();
        let mut colnames = Vec::new();
        for (name, c) in ns.names.colnames.iter().zip(ns.columns.iter()) {
            match c {
                Some(e) => {
                    let mut e = e.clone();
                    p.mark_nullable(&mut e);
                    increment_levels_up(&mut e, up);
                    if let Expr::Var(v) = &mut e {
                        v.location = Loc(loc);
                    }
                    args.push(e);
                    colnames.push(name.clone());
                }
                // a dropped column
                None => args.push(super::null_const(types::typoid::INT4)),
            }
        }
        let reltype = match &p.rtable[ns.rtindex - 1].kind {
            RteKind::Relation { relid, .. } => self.cx.cat.rel(*relid).map_or(0, |c| c.reltype),
            _ => 0,
        };
        let named = reltype != 0;
        let row = Expr::Row(RowExpr {
            args,
            row_typeid: if named {
                reltype
            } else {
                catalog::pseudo::RECORD
            },
            row_format: ast::CoercionForm::ImplicitCast,
            colnames: if named { Vec::new() } else { colnames },
            wholerow: Syn(ns.rtindex, 0, up),
            location: Loc(loc),
        });
        // `old` / `new`: NULL when that row doesn't exist
        Ok(match ns.returning {
            ReturningType::Default => row,
            r => Expr::Returning(Box::new(ReturningExpr {
                retlevelsup: up,
                retold: r == ReturningType::Old,
                retexpr: row,
            })),
        })
    }

    /// `transformColumnRef`.
    pub fn transform_column_ref(&self, cref: &ast::ColumnRef) -> Result<Expr> {
        let loc = cref.location;
        if self.expr_kind == super::ExprKind::ColumnDefault {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot use column reference in DEFAULT expression"
                ),
                loc,
            ));
        }
        if self.expr_kind == super::ExprKind::PartitionBound {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot use column reference in partition bound expression"
                ),
                loc,
            ));
        }
        fn field(f: &ast::ColumnField) -> Option<&str> {
            match f {
                ast::ColumnField::String(s) => Some(s.as_str()),
                ast::ColumnField::AStar => None,
            }
        }
        // (up to 4 names on the stack: one allocation less per column)
        let mut few = [None; 4];
        let many: Vec<Option<&str>>;
        let strs: &[Option<&str>] = if cref.fields.len() <= 4 {
            for (s, f) in few.iter_mut().zip(&cref.fields) {
                *s = field(f);
            }
            &few[..cref.fields.len()]
        } else {
            many = cref.fields.iter().map(field).collect();
            &many
        };
        let whole_row = |up: u32, n: usize| self.whole_row_expr(up, n, loc);
        let qualified = |schema: Option<&str>, rel: &str, col: Option<&str>| -> Result<Expr> {
            let Some((up, n)) = self.refname_nsitem(schema, rel, loc)? else {
                return Err(self.error_missing_rte(schema, rel, loc));
            };
            let Some(col) = col else {
                return whole_row(up, n);
            };
            let p = self.up(up);
            match p.scan_nsitem_for_column(&p.namespace[n], col, loc)? {
                Some(mut e) => {
                    increment_levels_up(&mut e, up);
                    Ok(e)
                }
                // transformColumnRef: `rel.col` also reads as col(rel).
                None => {
                    let fc = ast::FuncCall {
                        funcname: vec![col.to_string()],
                        args: Vec::new(),
                        agg_order: Vec::new(),
                        agg_filter: None,
                        over: None,
                        ignore_nulls: 0,
                        agg_within_group: false,
                        agg_star: false,
                        agg_distinct: false,
                        func_variadic: false,
                        funcformat: ast::CoercionForm::ExplicitCall,
                        location: loc,
                    };
                    match self.cx.parse_func(&fc, vec![whole_row(up, n)?]) {
                        Ok(e) if !matches!(e, Expr::Aggref(_) | Expr::WindowFunc(_)) => Ok(e),
                        _ => Err(self.error_missing_column(Some(rel), col, loc)),
                    }
                }
            }
        };
        match strs {
            [Some(col)] => match self.col_name_to_var(col, false, loc)? {
                Some(e) => Ok(e),
                None => {
                    if let Some((up, n)) = self.refname_nsitem(None, col, loc)? {
                        return whole_row(up, n);
                    }
                    Err(self.error_missing_column(None, col, loc))
                }
            },
            [Some(rel), col] => qualified(None, rel, *col),
            [Some(schema), Some(rel), col] => qualified(Some(schema), rel, *col),
            [Some(db), Some(schema), Some(rel), col] => {
                let ours = self
                    .cx
                    .cat
                    .database(self.cx.cat.db.oid)
                    .map(|d| d.datname.as_str());
                if Some(*db) != ours {
                    return Err(self.pos(
                        error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "cross-database references are not implemented: %s",
                            name_list(strs)
                        ),
                        loc,
                    ));
                }
                qualified(Some(schema), rel, *col)
            }
            _ => Err(self.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "improper qualified name (too many dotted names): %s",
                    name_list(strs)
                ),
                loc,
            )),
        }
    }
}

/// `IncrementVarSublevelsUp` for an expression found `up` levels out:
/// its Vars refer to that level.
pub(crate) fn increment_levels_up(e: &mut Expr, up: u32) {
    if up > 0 {
        crate::nodes::adjust_levels(e, up as i32, 0);
    }
}

/// `NameListToString` of a column reference (`*` for `A_Star`).
fn name_list(fields: &[Option<&str>]) -> String {
    fields
        .iter()
        .map(|f| f.unwrap_or("*"))
        .collect::<Vec<_>>()
        .join(".")
}
