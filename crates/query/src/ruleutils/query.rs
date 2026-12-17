//! The query-level half of ruleutils.c: `get_query_def` and what it calls
//! (SELECT only), `pg_get_viewdef` and `pg_get_ruledef` for view rules.
//!
//! Not here: INSERT/UPDATE/DELETE/MERGE (rule actions), USING/NATURAL
//! joins and join aliases, grouping sets, FOR UPDATE, TABLESAMPLE, table
//! functions, function column definition lists, CTE column alias lists
//! and SEARCH/CYCLE, ordered-set aggregate direct arguments — the node
//! reader doesn't keep these.

use super::*;
use errors::{error, sqlstate};
use std::collections::HashMap;

const PRETTYINDENT_JOIN: i32 = 4;

impl<'a, 'b> Dp<'a, 'b> {
    fn rel_name(&self, relid: Oid) -> String {
        self.cat()
            .rel(relid)
            .map_or_else(|| "???".into(), |r| r.relname.clone())
    }

    /// `generate_relation_name`.
    fn relation_name(&self, relid: Oid) -> String {
        let Some(r) = self.cat().rel(relid) else {
            return "???".into();
        };
        let need_qual = self.ns.iter().any(|n| n.ctes.contains(&r.relname))
            || !self.cat().relation_is_visible(self.io.sp, relid);
        let nsp = need_qual.then(|| self.temp_nsp_name(r.relnamespace));
        quote_qualified(nsp.as_deref(), &r.relname)
    }

    /// `get_namespace_name_or_temp`.
    fn temp_nsp_name(&self, nsp: Oid) -> String {
        let n = self.nsp_name(nsp);
        if n.starts_with("pg_temp_") {
            "pg_temp".into()
        } else {
            n.into()
        }
    }

    fn indent(&self) -> bool {
        self.pretty.indent
    }

    /// `set_rtable_names` and `set_relation_column_names` for `q`.
    pub(super) fn query_ns(&self, q: &Query) -> Ns {
        let mut used: HashMap<String, u32> = HashMap::new();
        for p in &self.ns {
            for n in p.names.iter().flatten() {
                used.insert(n.clone(), 0);
            }
        }
        let mut names = Vec::new();
        for rte in &q.rtable {
            let refname = match (&rte.alias, &rte.kind) {
                (Some(a), _) => Some(a.aliasname.clone()),
                (None, RteKind::Relation { relid, .. }) => Some(self.rel_name(*relid)),
                (None, RteKind::Join { .. }) => None,
                _ => Some(rte.eref.aliasname.clone()),
            };
            names.push(refname.map(|r| match used.get(&r).copied() {
                None => {
                    used.insert(r.clone(), 0);
                    r
                }
                Some(mut cnt) => {
                    let m = loop {
                        cnt += 1;
                        let m = super::names::suffixed(&r, cnt);
                        if !used.contains_key(&m) {
                            break m;
                        }
                    };
                    used.insert(r, cnt);
                    used.insert(m.clone(), 0);
                    m
                }
            }));
        }
        let cols = self.column_names(q);
        Ns {
            names,
            cols,
            ctes: q.cte_list.iter().map(|c| c.ctename.clone()).collect(),
            cte_queries: q.cte_list.iter().map(|c| c.query.clone()).collect(),
            subq: q
                .rtable
                .iter()
                .map(|r| match &r.kind {
                    RteKind::Subquery(s) => Some(super::Sub::Query(s.clone())),
                    RteKind::Cte {
                        ctename, levelsup, ..
                    } => Some(super::Sub::Cte(ctename.clone(), *levelsup)),
                    _ => None,
                })
                .collect(),
            ret_old: q.returning_old_alias.clone(),
            ret_new: q.returning_new_alias.clone(),
            reltypes: q
                .rtable
                .iter()
                .map(|r| match &r.kind {
                    RteKind::Relation { relid, .. } => {
                        self.cat().rel(*relid).map_or(0, |r| r.reltype)
                    }
                    _ => 0,
                })
                .collect(),
        }
    }

    /// A merged FULL JOIN USING column (a COALESCE flattened from the join's
    /// alias var): the join's name for it. `false`: not resolvable here.
    pub(super) fn join_column(&mut self, syn: Syn) -> Option<String> {
        let n = self.ns.len();
        let lev = n.checked_sub(1 + syn.2 as usize)?;
        let ns = &self.ns[lev];
        let (j, a) = (syn.0, syn.1 as usize);
        if j == 0 || j > ns.names.len() || !ns.cols[j - 1].is_join || a == 0 {
            return None;
        }
        let col = ns.cols[j - 1].colnames.get(a - 1).cloned().flatten()?;
        if let Some(r) = &ns.names[j - 1]
            && self.varprefix
        {
            self.buf.push_str(&quote(r));
            self.buf.push('.');
        }
        self.buf.push_str(&quote(&col));
        Some(col)
    }

    /// `get_variable`; returns the column name (`None`: whole-row).
    pub(super) fn variable(&mut self, v: &Var, istoplevel: bool) -> Option<String> {
        let n = self.ns.len();
        let lev = v.varlevelsup as usize;
        if lev >= n || v.varno < 1 || v.varno > self.ns[n - 1 - lev].names.len() {
            self.buf.push_str("???");
            return None;
        }
        let ns = &self.ns[n - 1 - lev];
        // a column of an aliased join is printed as the join's
        let (varno, varattno) = match v.varsyn {
            Syn(j, a, _) if j > 0 && j <= ns.names.len() && ns.cols[j - 1].is_join => (j, a),
            _ => (v.varno, v.varattno),
        };
        // might be returning old/new column value
        let refname = match v.varreturningtype {
            ReturningType::Old => ns.ret_old.clone(),
            ReturningType::New => ns.ret_new.clone(),
            ReturningType::Default => ns.names[varno - 1].clone(),
        };
        let attname: Option<String> = match varattno {
            0 => None,
            a if a > 0 => Some(
                ns.cols[varno - 1]
                    .colnames
                    .get(a as usize - 1)
                    .cloned()
                    .flatten()
                    .unwrap_or_else(|| "?dropped?column?".into()),
            ),
            a => Some(
                ["ctid", "xmin", "cmin", "xmax", "cmax", "tableoid"]
                    .get((-a) as usize - 1)
                    .map_or("???", |s| s)
                    .to_string(),
            ),
        };
        let mut need_prefix =
            self.varprefix || attname.is_none() || v.varreturningtype != ReturningType::Default;
        if self.var_in_order_by
            && !self.in_group_by
            && !need_prefix
            && let Some(an) = &attname
        {
            let mut colno = 0;
            for tle in &self.target_list {
                if tle.resjunk {
                    continue;
                }
                colno += 1;
                let colname = match &self.result_desc {
                    Some(d) if colno <= d.len() => Some(&d[colno - 1]),
                    _ => tle.resname.as_ref(),
                };
                if colname == Some(an) && !matches!(&tle.expr, Expr::Var(t) if t == v) {
                    need_prefix = true;
                    break;
                }
            }
        }
        if let Some(r) = refname
            && need_prefix
        {
            self.buf.push_str(&quote(&r));
            self.buf.push('.');
        }
        match &attname {
            Some(a) => self.buf.push_str(&quote(a)),
            None => {
                self.buf.push('*');
                if istoplevel {
                    let t = self.type_name(v.vartype, v.vartypmod);
                    let _ = write!(self.buf, "::{t}");
                }
            }
        }
        attname
    }

    /// `get_query_def`: `result_desc` are the view's column names.
    pub(super) fn query_def(
        &mut self,
        q: &Query,
        result_desc: Option<Vec<String>>,
        col_names_visible: bool,
        start_indent: i32,
    ) {
        // The GROUP entry's Vars stand for the grouping expressions, and
        // the entry itself isn't shown.
        let flat;
        let q = if q.group_rte().is_some() {
            let mut f = q.clone();
            f.flatten_group_vars();
            f.rtable.pop();
            flat = f;
            &flat
        } else {
            q
        };
        let saved = (
            self.varprefix,
            self.in_group_by,
            self.var_in_order_by,
            self.col_names_visible,
            self.indent_level,
            std::mem::take(&mut self.target_list),
            std::mem::take(&mut self.window_clause),
            std::mem::replace(&mut self.result_desc, result_desc),
        );
        let ns = self.query_ns(q);
        self.varprefix = !self.ns.is_empty() || q.rtable.len() != 1 || self.funcargs.is_some();
        self.in_group_by = false;
        self.var_in_order_by = false;
        self.col_names_visible = col_names_visible;
        self.indent_level = start_indent;
        self.ns.push(ns);
        match q.command_type {
            // get_utility_query_def
            CmdType::Select if q.utility.is_some() => {
                let n = q.utility.as_ref().unwrap();
                self.keyword("", 0, PRETTYINDENT_STD, 1);
                self.buf.push_str("NOTIFY ");
                self.buf.push_str(&quote(&n.conditionname));
                if let Some(p) = &n.payload {
                    self.buf.push_str(", ");
                    self.constant_text(p);
                }
            }
            CmdType::Select => self.select_query_def(q),
            CmdType::Insert => {
                self.result_desc = None;
                self.insert_query_def(q)
            }
            CmdType::Update => {
                self.result_desc = None;
                self.update_query_def(q)
            }
            CmdType::Delete => {
                self.result_desc = None;
                self.delete_query_def(q)
            }
            CmdType::Merge => {
                self.result_desc = None;
                self.merge_query_def(q)
            }
        }
        self.ns.pop();
        (
            self.varprefix,
            self.in_group_by,
            self.var_in_order_by,
            self.col_names_visible,
            self.indent_level,
            self.target_list,
            self.window_clause,
            self.result_desc,
        ) = saved;
    }

    /// `get_rte_alias` with `use_as` for the target of INSERT/UPDATE/DELETE.
    fn target_alias(&mut self, q: &Query) {
        let at = self.buf.len();
        self.rte_alias(&q.rtable[q.result_relation - 1], q.result_relation);
        if self.buf.len() > at {
            self.buf.insert_str(at + 1, "AS ");
        }
    }

    /// `get_returning_clause`.
    fn returning_clause(&mut self, q: &Query) {
        if q.returning_list.is_empty() {
            return;
        }
        self.keyword(" RETURNING", -PRETTYINDENT_STD, PRETTYINDENT_STD, 1);
        // WITH (OLD/NEW) options, if they're not the defaults
        let mut with = Vec::new();
        for (what, alias, default) in [
            ("OLD", &q.returning_old_alias, "old"),
            ("NEW", &q.returning_new_alias, "new"),
        ] {
            if let Some(a) = alias
                && a != default
            {
                with.push(format!("{what} AS {}", quote(a)));
            }
        }
        if !with.is_empty() {
            let _ = write!(self.buf, " WITH ({})", with.join(", "));
        }
        let tl = q.returning_list.clone();
        self.target_list_def(&tl);
    }

    /// `get_insert_query_def`.
    fn insert_query_def(&mut self, q: &Query) {
        self.with_clause(q);
        let mut select = None;
        let mut values = None;
        for rte in &q.rtable {
            match &rte.kind {
                RteKind::Subquery(sq) => select = Some(sq),
                RteKind::Values { lists, .. } => values = Some(lists),
                _ => {}
            }
        }
        let RteKind::Relation { relid, .. } = q.rtable[q.result_relation - 1].kind else {
            return;
        };
        if self.indent() {
            self.indent_level += PRETTYINDENT_STD;
            self.buf.push(' ');
        }
        let name = self.relation_name(relid);
        let _ = write!(self.buf, "INSERT INTO {name}");
        self.target_alias(q);
        self.buf.push(' ');
        let tl: Vec<&TargetEntry> = q.target_list.iter().filter(|t| !t.resjunk).collect();
        if !q.target_list.is_empty() {
            self.buf.push('(');
        }
        let mut stripped = Vec::new();
        for (i, t) in tl.iter().enumerate() {
            if i > 0 {
                self.buf.push_str(", ");
            }
            let col = self
                .io
                .cat
                .attribute(relid, t.resno)
                .map_or(String::new(), |a| a.attname.clone());
            self.buf.push_str(&quote(&col));
            stripped.push(self.process_indirection(&t.expr));
        }
        if !q.target_list.is_empty() {
            self.buf.push_str(") ");
        }
        match q.override_ {
            parser::ast::OverridingKind::SystemValue => {
                self.buf.push_str("OVERRIDING SYSTEM VALUE ")
            }
            parser::ast::OverridingKind::UserValue => self.buf.push_str("OVERRIDING USER VALUE "),
            _ => {}
        }
        if let Some(sq) = select {
            self.query_def(sq, None, false, self.indent_level);
        } else if let Some(lists) = values {
            self.values_def(lists);
        } else if !tl.is_empty() {
            self.keyword("VALUES (", -PRETTYINDENT_STD, PRETTYINDENT_STD, 2);
            for (i, e) in stripped.iter().enumerate() {
                if i > 0 {
                    self.buf.push_str(", ");
                }
                self.expr_toplevel(e, false);
            }
            self.buf.push(')');
        } else {
            self.buf.push_str("DEFAULT VALUES");
        }
        if let Some(oc) = &q.on_conflict {
            self.on_conflict(oc, relid);
        }
        self.returning_clause(q);
    }

    /// `get_insert_query_def`'s ON CONFLICT.
    fn on_conflict(&mut self, oc: &OnConflictExpr, relid: Oid) {
        self.buf.push_str(" ON CONFLICT");
        if !oc.arbiter_elems.is_empty() {
            self.buf.push('(');
            // InferenceElem: only the target's columns, unprefixed
            let save = std::mem::replace(&mut self.varprefix, false);
            for (i, e) in oc.arbiter_elems.iter().enumerate() {
                if i > 0 {
                    self.buf.push_str(", ");
                }
                let parens = !matches!(&e.expr, Expr::Var(_))
                    && !matches!(&e.expr, Expr::Func(f) if f.funcformat == CoercionForm::ExplicitCall);
                if parens {
                    self.buf.push('(');
                }
                self.expr(&e.expr, false);
                if parens {
                    self.buf.push(')');
                }
                if e.infercollid != 0 {
                    let n = super::generate_collation_name(self.io.cat, self.io.sp, e.infercollid);
                    let _ = write!(self.buf, " COLLATE {n}");
                }
                if e.inferopclass != 0 {
                    let typ = self
                        .io
                        .cat
                        .opclass(e.inferopclass)
                        .map_or(0, |o| o.opcintype);
                    let _ = super::opclass_name(self.io, e.inferopclass, typ, &mut self.buf);
                }
            }
            self.buf.push(')');
            if let Some(w) = &oc.arbiter_where {
                self.keyword(" WHERE ", -PRETTYINDENT_STD, PRETTYINDENT_STD, 1);
                self.expr(w, false);
            }
            self.varprefix = save;
        } else if oc.constraint != 0 {
            let n = self
                .io
                .cat
                .constraint(oc.constraint)
                .map_or("", |c| c.conname.as_str());
            let _ = write!(self.buf, " ON CONSTRAINT {}", quote(n));
        }
        match oc.action {
            OnConflictKind::Nothing => self.buf.push_str(" DO NOTHING"),
            OnConflictKind::Update => {
                // get_update_query_targetlist_def
                // ponytail: no multiple-column (MULTIEXPR) SET form here.
                self.buf.push_str(" DO UPDATE SET ");
                for (i, (attnum, e)) in oc.set.iter().enumerate() {
                    if i > 0 {
                        self.buf.push_str(", ");
                    }
                    let col = (self.io.cat.attribute(relid, *attnum))
                        .map_or(String::new(), |a| a.attname.clone());
                    self.buf.push_str(&quote(&col));
                    self.buf.push_str(" = ");
                    self.expr(e, false);
                }
            }
            OnConflictKind::Select => {
                self.buf.push_str(" DO SELECT");
                self.buf.push_str(match oc.lock_strength {
                    1 => " FOR KEY SHARE",
                    2 => " FOR SHARE",
                    3 => " FOR NO KEY UPDATE",
                    4 => " FOR UPDATE",
                    _ => "",
                });
            }
        }
        if oc.action != OnConflictKind::Nothing
            && let Some(w) = &oc.where_clause
        {
            self.keyword(" WHERE ", -PRETTYINDENT_STD, PRETTYINDENT_STD, 1);
            self.expr(w, false);
        }
    }

    /// `get_update_query_def`.
    fn update_query_def(&mut self, q: &Query) {
        self.with_clause(q);
        let RteKind::Relation { relid, inh, .. } = q.rtable[q.result_relation - 1].kind else {
            return;
        };
        if self.indent() {
            self.buf.push(' ');
            self.indent_level += PRETTYINDENT_STD;
        }
        let only = if inh { "" } else { "ONLY " };
        let name = self.relation_name(relid);
        let _ = write!(self.buf, "UPDATE {only}{name}");
        self.target_alias(q);
        self.buf.push_str(" SET ");
        self.update_targetlist(&q.target_list, relid, q.result_relation);
        self.clause_from(q, " FROM ");
        if let Some(w) = &q.jointree.quals {
            self.keyword(" WHERE ", -PRETTYINDENT_STD, PRETTYINDENT_STD, 1);
            self.expr(w, false);
        }
        self.returning_clause(q);
    }

    /// `get_update_query_targetlist_def`: `tl` (an UPDATE's or a MERGE
    /// action's) of target `relid`.
    fn update_targetlist(&mut self, tl: &[TargetEntry], relid: Oid, rti: usize) {
        let mut sep = "";
        // MULTIEXPR sublinks, in ID order, from the resjunk entries
        let mut ma: Vec<&SubLink> = tl
            .iter()
            .filter(|t| t.resjunk)
            .filter_map(|t| match &t.expr {
                Expr::SubLink(s) if s.sub_link_type == SubLinkType::MultiExpr => Some(&**s),
                _ => None,
            })
            .collect();
        ma.reverse();
        let mut cur: Option<(&SubLink, usize)> = None;
        // (not the unchanged and dropped columns the analyzer adds for a
        // whole new row: stock stores only the SET columns)
        let added = |t: &TargetEntry| match &t.expr {
            Expr::Var(v) => {
                v.varno == rti && v.varattno == t.resno && v.varlevelsup == 0 && v.location.0 < 0
            }
            Expr::Const(c) => {
                c.value.is_none()
                    && self
                        .io
                        .cat
                        .attribute(relid, t.resno)
                        .is_some_and(|a| a.attisdropped)
            }
            _ => false,
        };
        for t in tl.iter().filter(|t| !t.resjunk && !added(t)) {
            self.buf.push_str(sep);
            sep = ", ";
            // the Param may sit under FieldStore / SubscriptingRef /
            // implicit CoerceToDomain (processIndirection's nodes)
            let mut inner = &t.expr;
            loop {
                match inner {
                    Expr::FieldStore(f) if !f.newvals.is_empty() => inner = &f.newvals[0],
                    Expr::SubscriptingRef(r) if r.refassgnexpr.is_some() => {
                        inner = r.refassgnexpr.as_ref().unwrap()
                    }
                    Expr::CoerceToDomain(d) if d.coercionformat == CoercionForm::ImplicitCast => {
                        inner = &d.arg
                    }
                    _ => break,
                }
            }
            if cur.is_none()
                && let Expr::Param(p) = super::strip_implicit(inner)
                && p.paramkind == ParamKind::MultiExpr
                && let Some(s) = ma.pop()
            {
                let n = s
                    .subselect
                    .target_list
                    .iter()
                    .filter(|t| !t.resjunk)
                    .count();
                cur = Some((s, n));
                self.buf.push('(');
            }
            let col = (self.io.cat.attribute(relid, t.resno))
                .map_or(String::new(), |a| a.attname.clone());
            self.buf.push_str(&quote(&col));
            let e = self.process_indirection(&t.expr);
            if let Some((s, n)) = &mut cur {
                *n -= 1;
                if *n > 0 {
                    continue;
                }
                self.buf.push_str(") = ");
                let s = *s;
                cur = None;
                self.sublink(&Expr::SubLink(Box::new(s.clone())), s);
                continue;
            }
            self.buf.push_str(" = ");
            self.expr(e, false);
        }
    }

    /// `get_merge_query_def`.
    fn merge_query_def(&mut self, q: &Query) {
        use parser::ast::{CmdType as C, MergeMatchKind as M};
        self.with_clause(q);
        let RteKind::Relation { relid, inh, .. } = q.rtable[q.result_relation - 1].kind else {
            return;
        };
        if self.indent() {
            self.buf.push(' ');
            self.indent_level += PRETTYINDENT_STD;
        }
        let only = if inh { "" } else { "ONLY " };
        let name = self.relation_name(relid);
        let _ = write!(self.buf, "MERGE INTO {only}{name}");
        self.target_alias(q);
        self.clause_from(q, " USING ");
        self.keyword(" ON ", -PRETTYINDENT_STD, PRETTYINDENT_STD, 2);
        if let Some(c) = &q.merge_join_condition {
            self.expr(c, false);
        }
        // "WHEN NOT MATCHED" unless a NOT MATCHED BY SOURCE action exists
        let by_source = q
            .merge_action_list
            .iter()
            .any(|a| a.match_kind == M::NotMatchedBySource);
        for a in &q.merge_action_list {
            self.keyword(" WHEN ", -PRETTYINDENT_STD, PRETTYINDENT_STD, 2);
            self.buf.push_str(match a.match_kind {
                M::Matched => "MATCHED",
                M::NotMatchedBySource => "NOT MATCHED BY SOURCE",
                M::NotMatchedByTarget if by_source => "NOT MATCHED BY TARGET",
                M::NotMatchedByTarget => "NOT MATCHED",
            });
            if let Some(c) = &a.qual {
                self.keyword(" AND ", -PRETTYINDENT_STD, PRETTYINDENT_STD, 3);
                self.expr(c, false);
            }
            self.keyword(" THEN ", -PRETTYINDENT_STD, PRETTYINDENT_STD, 3);
            match a.command {
                C::Insert => {
                    self.buf.push_str("INSERT");
                    if !a.target_list.is_empty() {
                        self.buf.push_str(" (");
                    }
                    let mut stripped = Vec::new();
                    for (i, t) in a.target_list.iter().enumerate() {
                        if i > 0 {
                            self.buf.push_str(", ");
                        }
                        let col = (self.io.cat.attribute(relid, t.resno))
                            .map_or(String::new(), |a| a.attname.clone());
                        self.buf.push_str(&quote(&col));
                        stripped.push(self.process_indirection(&t.expr));
                    }
                    if !a.target_list.is_empty() {
                        self.buf.push(')');
                    }
                    match a.override_ {
                        parser::ast::OverridingKind::SystemValue => {
                            self.buf.push_str(" OVERRIDING SYSTEM VALUE")
                        }
                        parser::ast::OverridingKind::UserValue => {
                            self.buf.push_str(" OVERRIDING USER VALUE")
                        }
                        _ => {}
                    }
                    if stripped.is_empty() {
                        self.buf.push_str(" DEFAULT VALUES");
                    } else {
                        self.keyword(" VALUES (", -PRETTYINDENT_STD, PRETTYINDENT_STD, 4);
                        for (i, e) in stripped.iter().enumerate() {
                            if i > 0 {
                                self.buf.push_str(", ");
                            }
                            self.expr_toplevel(e, false);
                        }
                        self.buf.push(')');
                    }
                }
                C::Update => {
                    self.buf.push_str("UPDATE SET ");
                    self.update_targetlist(&a.target_list, relid, q.merge_target());
                }
                C::Delete => self.buf.push_str("DELETE"),
                _ => self.buf.push_str("DO NOTHING"),
            }
        }
        self.returning_clause(q);
    }

    /// `get_delete_query_def`.
    fn delete_query_def(&mut self, q: &Query) {
        self.with_clause(q);
        let RteKind::Relation { relid, inh, .. } = q.rtable[q.result_relation - 1].kind else {
            return;
        };
        if self.indent() {
            self.buf.push(' ');
            self.indent_level += PRETTYINDENT_STD;
        }
        let only = if inh { "" } else { "ONLY " };
        let name = self.relation_name(relid);
        let _ = write!(self.buf, "DELETE FROM {only}{name}");
        self.target_alias(q);
        self.clause_from(q, " USING ");
        if let Some(w) = &q.jointree.quals {
            self.keyword(" WHERE ", -PRETTYINDENT_STD, PRETTYINDENT_STD, 1);
            self.expr(w, false);
        }
        self.returning_clause(q);
    }

    fn values_def(&mut self, lists: &[Vec<Expr>]) {
        self.buf.push_str("VALUES ");
        for (i, l) in lists.iter().enumerate() {
            if i > 0 {
                self.buf.push_str(", ");
            }
            self.buf.push('(');
            for (j, c) in l.iter().enumerate() {
                if j > 0 {
                    self.buf.push(',');
                }
                self.expr_toplevel(c, false);
            }
            self.buf.push(')');
        }
    }

    fn with_clause(&mut self, q: &Query) {
        if q.cte_list.is_empty() {
            return;
        }
        if self.indent() {
            self.indent_level += PRETTYINDENT_STD;
            self.buf.push(' ');
        }
        let mut sep = if q.cte_list.iter().any(|c| c.recursive) {
            "WITH RECURSIVE "
        } else {
            "WITH "
        };
        for cte in &q.cte_list {
            self.buf.push_str(sep);
            self.buf.push_str(&quote(&cte.ctename));
            if !cte.aliascolnames.is_empty() {
                let l: Vec<String> = cte.aliascolnames.iter().map(|n| quote(n)).collect();
                let _ = write!(self.buf, "({})", l.join(", "));
            }
            self.buf.push_str(" AS ");
            match cte.materialized {
                CteMaterialize::Default => {}
                CteMaterialize::Always => self.buf.push_str("MATERIALIZED "),
                CteMaterialize::Never => self.buf.push_str("NOT MATERIALIZED "),
            }
            self.buf.push('(');
            if self.indent() {
                self.keyword("", 0, 0, 0);
            }
            self.query_def(&cte.query, None, true, self.indent_level);
            if self.indent() {
                self.keyword("", 0, 0, 0);
            }
            self.buf.push(')');
            let list =
                |cols: &[String]| cols.iter().map(|c| quote(c)).collect::<Vec<_>>().join(", ");
            if let Some(sc) = &cte.search_clause {
                let _ = write!(
                    self.buf,
                    " SEARCH {} FIRST BY {} SET {}",
                    if sc.breadth_first { "BREADTH" } else { "DEPTH" },
                    list(&sc.col_list),
                    quote(&sc.seq_column)
                );
            }
            if let Some(cc) = &cte.cycle_clause {
                let _ = write!(
                    self.buf,
                    " CYCLE {} SET {}",
                    list(&cc.col_list),
                    quote(&cc.mark_column)
                );
                let is_bool = |e: &Expr, v: bool| {
                    matches!(e, Expr::Const(k) if k.consttype == types::typoid::BOOL
                        && k.value.as_ref().is_some_and(|d| d.as_bool() == v))
                };
                if !(is_bool(&cc.mark_value, true) && is_bool(&cc.mark_default, false)) {
                    self.buf.push_str(" TO ");
                    self.expr(&cc.mark_value, false);
                    self.buf.push_str(" DEFAULT ");
                    self.expr(&cc.mark_default, false);
                }
                let _ = write!(self.buf, " USING {}", quote(&cc.path_column));
            }
            sep = ", ";
        }
        if self.indent() {
            self.indent_level -= PRETTYINDENT_STD;
            self.keyword("", 0, 0, 0);
        } else {
            self.buf.push(' ');
        }
    }

    /// `get_select_query_def`.
    fn select_query_def(&mut self, q: &Query) {
        self.with_clause(q);
        self.target_list = q.target_list.clone();
        self.window_clause = q.window_clause.clone();
        let force_colno = if let Some(op) = &q.set_operations {
            self.setop_stmt(op, q);
            true
        } else {
            self.basic_select(q);
            false
        };
        if !q.sort_clause.is_empty() {
            self.keyword(" ORDER BY ", -PRETTYINDENT_STD, PRETTYINDENT_STD, 1);
            self.orderby(&q.sort_clause, &q.target_list, force_colno);
        }
        if let Some(o) = &q.limit_offset {
            self.keyword(" OFFSET ", -PRETTYINDENT_STD, PRETTYINDENT_STD, 0);
            self.expr(o, false);
        }
        if let Some(c) = &q.limit_count {
            if q.limit_with_ties {
                self.keyword(" FETCH FIRST ", -PRETTYINDENT_STD, PRETTYINDENT_STD, 0);
                // matches ruleutils.c get_rule_expr_paren
                self.buf.push('(');
                self.expr(c, false);
                self.buf.push_str(") ROWS WITH TIES");
                return;
            }
            self.keyword(" LIMIT ", -PRETTYINDENT_STD, PRETTYINDENT_STD, 0);
            if matches!(c, Expr::Const(k) if k.value.is_none()) {
                self.buf.push_str("ALL");
            } else {
                self.expr(c, false);
            }
        }
        // FOR [KEY] UPDATE/SHARE clauses (matches ruleutils.c
        // get_select_query_def, get_lock_clause_strength)
        for m in q.row_marks.iter().filter(|m| !m.pushed) {
            use parser::ast::{LockClauseStrength as S, LockWaitPolicy as W};
            let kw = match m.strength {
                S::None => "",
                S::ForKeyShare => " FOR KEY SHARE",
                S::ForShare => " FOR SHARE",
                S::ForNoKeyUpdate => " FOR NO KEY UPDATE",
                S::ForUpdate => " FOR UPDATE",
            };
            self.keyword(kw, -PRETTYINDENT_STD, PRETTYINDENT_STD, 0);
            let name = (self.ns.last())
                .and_then(|n| n.names[m.rti - 1].clone())
                .unwrap_or_default();
            let _ = write!(self.buf, " OF {}", quote(&name));
            self.buf.push_str(match m.wait {
                W::Block => "",
                W::Skip => " SKIP LOCKED",
                W::Error => " NOWAIT",
            });
        }
    }

    /// `get_simple_values_rte`: the VALUES entry of `SELECT * FROM (VALUES ...)`.
    fn simple_values_rte<'q>(&self, q: &'q Query) -> Option<&'q [Vec<Expr>]> {
        fn walk(n: &JoinNode, out: &mut Vec<usize>) {
            match n {
                JoinNode::Rel(i) => out.push(*i),
                JoinNode::Join(j) => {
                    walk(&j.larg, out);
                    walk(&j.rarg, out);
                }
            }
        }
        let mut in_from = Vec::new();
        q.jointree
            .fromlist
            .iter()
            .for_each(|n| walk(n, &mut in_from));
        let mut result = None;
        let mut result_rte = None;
        for (i, rte) in q.rtable.iter().enumerate() {
            let from = in_from.contains(&(i + 1));
            match &rte.kind {
                RteKind::Values { lists, .. } if from => {
                    if result.is_some() {
                        return None;
                    }
                    result = Some(lists.as_slice());
                    result_rte = Some(rte);
                }
                RteKind::Relation { .. }
                    if !from || crate::nodes::out::rule_placeholder(q, i + 1) => {}
                _ => return None,
            }
        }
        let rte = result_rte?;
        if q.target_list.len() != rte.eref.colnames.len() {
            return None;
        }
        for (i, (tle, cname)) in q
            .target_list
            .iter()
            .zip(rte.eref.colnames.iter())
            .enumerate()
        {
            if tle.resjunk {
                return None;
            }
            let colname = match &self.result_desc {
                Some(d) if i < d.len() => Some(&d[i]),
                _ => tle.resname.as_ref(),
            };
            if colname != Some(cname) {
                return None;
            }
        }
        result
    }

    /// `get_basic_select_query`.
    fn basic_select(&mut self, q: &Query) {
        if self.indent() {
            self.indent_level += PRETTYINDENT_STD;
            self.buf.push(' ');
        }
        if let Some(lists) = self.simple_values_rte(q) {
            self.values_def(lists);
            return;
        }
        self.buf
            .push_str(if q.is_return { "RETURN" } else { "SELECT" });
        if !q.distinct_clause.is_empty() {
            if q.has_distinct_on {
                self.buf.push_str(" DISTINCT ON (");
                for (i, s) in q.distinct_clause.iter().enumerate() {
                    if i > 0 {
                        self.buf.push_str(", ");
                    }
                    self.sortgroupclause(s.tle_sort_group_ref, &q.target_list, false);
                }
                self.buf.push(')');
            } else {
                self.buf.push_str(" DISTINCT");
            }
        }
        self.target_list_def(&q.target_list);
        self.clause_from(q, " FROM ");
        if let Some(w) = &q.jointree.quals {
            self.keyword(" WHERE ", -PRETTYINDENT_STD, PRETTYINDENT_STD, 1);
            self.expr(w, false);
        }
        if !q.group_clause.is_empty() || !q.grouping_sets.is_empty() {
            self.keyword(" GROUP BY ", -PRETTYINDENT_STD, PRETTYINDENT_STD, 1);
            if q.group_distinct {
                self.buf.push_str("DISTINCT ");
            }
            let save = std::mem::replace(&mut self.in_group_by, true);
            if q.grouping_sets.is_empty() {
                for (i, g) in q.group_clause.iter().enumerate() {
                    if i > 0 {
                        self.buf.push_str(", ");
                    }
                    self.sortgroupclause(g.tle_sort_group_ref, &q.target_list, false);
                }
            } else {
                for (i, g) in q.grouping_sets.iter().enumerate() {
                    if i > 0 {
                        self.buf.push_str(", ");
                    }
                    self.grouping_set(g, &q.target_list, true);
                }
            }
            self.in_group_by = save;
        }
        if let Some(h) = &q.having_qual {
            self.keyword(" HAVING ", -PRETTYINDENT_STD, PRETTYINDENT_STD, 0);
            self.expr(h, false);
        }
        if q.window_clause.iter().any(|w| w.name.is_some()) {
            let mut sep = None;
            for wc in &q.window_clause {
                let Some(name) = &wc.name else { continue };
                match sep {
                    None => self.keyword(" WINDOW ", -PRETTYINDENT_STD, PRETTYINDENT_STD, 1),
                    Some(s) => self.buf.push_str(s),
                }
                let _ = write!(self.buf, "{} AS ", quote(name));
                self.windowspec(wc, &q.target_list);
                sep = Some(", ");
            }
        }
    }

    /// `get_target_list`.
    fn target_list_def(&mut self, tl: &[TargetEntry]) {
        let mut last_multiline = false;
        let mut sep = " ";
        let mut colno = 0;
        for tle in tl {
            if tle.resjunk {
                continue;
            }
            self.buf.push_str(sep);
            sep = ", ";
            colno += 1;
            let outer = std::mem::take(&mut self.buf);
            let attname = if let Expr::Var(v) = &tle.expr {
                self.variable(v, true)
            } else if let Some(v) = super::top_whole_row(&tle.expr)
                && !matches!(&tle.expr, Expr::Row(r) if self.whole_row_child(&v, r.row_typeid).is_some())
            {
                // a whole-row Var (expanded by our analyzer): `t.*::t`
                self.variable(&v, true)
            } else if let Expr::Coalesce(c) = &tle.expr
                && c.syn.0 > 0
                && let Some(n) = self.join_column(c.syn)
            {
                Some(n)
            } else if let Expr::Func(f) = &tle.expr
                && f.syn.0 > 0
                && let Some(n) = self.join_column(f.syn)
            {
                Some(n)
            } else {
                self.expr(&tle.expr, true);
                (!self.col_names_visible).then(|| "?column?".to_string())
            };
            let colname = match &self.result_desc {
                Some(d) if colno <= d.len() => Some(d[colno - 1].clone()),
                _ => tle.resname.clone(),
            };
            if let Some(c) = colname
                && attname.as_deref() != Some(c.as_str())
            {
                let _ = write!(self.buf, " AS {}", quote(&c));
            }
            let targetbuf = std::mem::replace(&mut self.buf, outer);
            if self.indent() && self.wrap_column >= 0 {
                let leading_nl = targetbuf.starts_with('\n');
                if leading_nl {
                    while self.buf.ends_with(' ') {
                        self.buf.pop();
                    }
                } else {
                    let line = self.buf.rfind('\n').map_or(0, |i| i + 1);
                    if colno > 1
                        && ((self.buf.len() - line + targetbuf.len()) as i32 > self.wrap_column
                            || last_multiline)
                    {
                        self.keyword("", -PRETTYINDENT_STD, PRETTYINDENT_STD, PRETTYINDENT_VAR);
                    }
                }
                last_multiline = targetbuf[usize::from(leading_nl)..].contains('\n');
            }
            self.buf.push_str(&targetbuf);
        }
    }

    /// `get_setop_query` for a leaf or an operation.
    fn setop_child(&mut self, c: &SetOpChild, q: &Query) {
        match c {
            SetOpChild::Leaf(i) => {
                let RteKind::Subquery(sq) = &q.rtable[*i - 1].kind else {
                    self.buf.push_str("???");
                    return;
                };
                let need_paren = !sq.cte_list.is_empty()
                    || !sq.sort_clause.is_empty()
                    || sq.limit_offset.is_some()
                    || sq.limit_count.is_some()
                    || sq.set_operations.is_some();
                if need_paren {
                    self.buf.push('(');
                }
                let rd = self.result_desc.clone();
                self.query_def(sq, rd, self.col_names_visible, self.indent_level);
                if need_paren {
                    self.buf.push(')');
                }
            }
            SetOpChild::Op(op) => self.setop_stmt(op, q),
        }
    }

    fn setop_stmt(&mut self, op: &SetOperationStmt, q: &Query) {
        let (mut need_paren, mut subindent);
        need_paren = match &op.larg {
            SetOpChild::Op(l) => !(op.op == l.op && op.all == l.all),
            _ => false,
        };
        if need_paren {
            self.buf.push('(');
            subindent = PRETTYINDENT_STD;
            self.keyword("", subindent, 0, 0);
        } else {
            subindent = 0;
        }
        self.setop_child(&op.larg, q);
        if need_paren {
            self.keyword(") ", -subindent, 0, 0);
        } else if self.indent() {
            self.keyword("", -subindent, 0, 0);
        } else {
            self.buf.push(' ');
        }
        self.buf.push_str(match op.op {
            SetOpKind::Union => "UNION ",
            SetOpKind::Intersect => "INTERSECT ",
            SetOpKind::Except => "EXCEPT ",
        });
        if op.all {
            self.buf.push_str("ALL ");
        }
        need_paren = matches!(op.rarg, SetOpChild::Op(_));
        if need_paren {
            self.buf.push('(');
            subindent = PRETTYINDENT_STD;
        } else {
            subindent = 0;
        }
        self.keyword("", subindent, 0, 0);
        let save = std::mem::replace(&mut self.col_names_visible, false);
        self.setop_child(&op.rarg, q);
        self.col_names_visible = save;
        if self.indent() {
            self.indent_level -= subindent;
        }
        if need_paren {
            self.keyword(")", 0, 0, 0);
        }
    }

    /// `get_rule_groupingset`.
    fn grouping_set(&mut self, g: &GroupingSet, tlist: &[TargetEntry], omit_parens: bool) {
        use parser::ast::GroupingSetKind as K;
        let open = match g.kind {
            K::Empty => {
                self.buf.push_str("()");
                return;
            }
            K::Simple => {
                let parens = !omit_parens || g.refs.len() != 1;
                if parens {
                    self.buf.push('(');
                }
                for (i, &r) in g.refs.iter().enumerate() {
                    if i > 0 {
                        self.buf.push_str(", ");
                    }
                    self.sortgroupclause(r, tlist, false);
                }
                if parens {
                    self.buf.push(')');
                }
                return;
            }
            K::Rollup => "ROLLUP(",
            K::Cube => "CUBE(",
            K::Sets => "GROUPING SETS (",
        };
        self.buf.push_str(open);
        for (i, c) in g.content.iter().enumerate() {
            if i > 0 {
                self.buf.push_str(", ");
            }
            self.grouping_set(c, tlist, g.kind != K::Sets);
        }
        self.buf.push(')');
    }

    /// `get_rule_sortgroupclause`; returns the entry's expression.
    fn sortgroupclause<'t>(
        &mut self,
        r: u32,
        tlist: &'t [TargetEntry],
        force_colno: bool,
    ) -> Option<&'t Expr> {
        let tle = tlist.iter().find(|t| t.ressortgroupref == r)?;
        let expr = &tle.expr;
        if force_colno {
            let _ = write!(self.buf, "{}", tle.resno);
        } else {
            match expr {
                Expr::Const(c) => self.constant(c, 1),
                Expr::Var(v) => {
                    let save = std::mem::replace(&mut self.var_in_order_by, true);
                    self.variable(v, false);
                    self.var_in_order_by = save;
                }
                _ => {
                    // Upstream keeps a coerced USING column as a join alias Var until the
                    // planner; we expand it at parse time to an implicit cast over the
                    // input Var, so print that shape like the Var it stands for.
                    let join_alias = match expr {
                        Expr::Func(f) => {
                            f.funcformat == CoercionForm::ImplicitCast
                                && matches!(f.args.as_slice(), [Expr::Var(_)])
                        }
                        Expr::Relabel(r) => {
                            r.relabelformat == CoercionForm::ImplicitCast
                                && matches!(*r.arg, Expr::Var(_))
                        }
                        _ => false,
                    };
                    let need = !join_alias
                        && (self.pretty.paren
                            || matches!(
                                expr,
                                Expr::Func(_) | Expr::Aggref(_) | Expr::WindowFunc(_)
                            ));
                    if need {
                        self.buf.push('(');
                    }
                    self.expr(expr, true);
                    if need {
                        self.buf.push(')');
                    }
                }
            }
        }
        Some(expr)
    }

    /// The type's default btree `<` and `>` (`lookup_type_cache`).
    fn lt_gt(&self, t: Oid) -> (Oid, Oid) {
        let cat = self.cat();
        cat.default_opclass(t, 403)
            .ok()
            .flatten()
            .and_then(|o| cat.opclass(o))
            .map_or((0, 0), |o| {
                let get = |s| {
                    cat.amop(o.opcfamily, o.opcintype, o.opcintype, s)
                        .map_or(0, |a| a.amopopr)
                };
                (get(1), get(5))
            })
    }

    /// `get_rule_orderby`.
    fn orderby(&mut self, list: &[SortGroupClause], tlist: &[TargetEntry], force_colno: bool) {
        for (i, s) in list.iter().enumerate() {
            if i > 0 {
                self.buf.push_str(", ");
            }
            let Some(e) = self.sortgroupclause(s.tle_sort_group_ref, tlist, force_colno) else {
                continue;
            };
            let t = e.typ();
            let (lt, gt) = self.lt_gt(t);
            if s.sortop == lt {
                if s.nulls_first {
                    self.buf.push_str(" NULLS FIRST");
                }
            } else if s.sortop == gt {
                self.buf.push_str(" DESC");
                if !s.nulls_first {
                    self.buf.push_str(" NULLS LAST");
                }
            } else {
                let _ = write!(self.buf, " USING {}", self.op_name(s.sortop));
                self.buf.push_str(if s.nulls_first {
                    " NULLS FIRST"
                } else {
                    " NULLS LAST"
                });
            }
        }
    }

    /// `get_rule_windowspec`.
    fn windowspec(&mut self, wc: &WindowClause, tlist: &[TargetEntry]) {
        self.buf.push('(');
        let mut needspace = false;
        if let Some(r) = &wc.refname {
            self.buf.push_str(&quote(r));
            needspace = true;
        }
        if !wc.partition_clause.is_empty() && wc.refname.is_none() {
            if needspace {
                self.buf.push(' ');
            }
            self.buf.push_str("PARTITION BY ");
            for (i, g) in wc.partition_clause.iter().enumerate() {
                if i > 0 {
                    self.buf.push_str(", ");
                }
                self.sortgroupclause(g.tle_sort_group_ref, tlist, false);
            }
            needspace = true;
        }
        if !wc.order_clause.is_empty() && !wc.copied_order {
            if needspace {
                self.buf.push(' ');
            }
            self.buf.push_str("ORDER BY ");
            self.orderby(&wc.order_clause, tlist, false);
            needspace = true;
        }
        if wc.frame_options & 0x1 != 0 {
            if needspace {
                self.buf.push(' ');
            }
            self.frame_options(wc);
        }
        self.buf.push(')');
    }

    /// `get_window_frame_options`.
    fn frame_options(&mut self, w: &WindowClause) {
        let o = w.frame_options;
        self.buf.push_str(if o & 0x2 != 0 {
            "RANGE "
        } else if o & 0x4 != 0 {
            "ROWS "
        } else {
            "GROUPS "
        });
        if o & 0x10 != 0 {
            self.buf.push_str("BETWEEN ");
        }
        if o & 0x20 != 0 {
            self.buf.push_str("UNBOUNDED PRECEDING ");
        } else if o & 0x200 != 0 {
            self.buf.push_str("CURRENT ROW ");
        } else if o & (0x800 | 0x2000) != 0 {
            if let Some(e) = &w.start_offset {
                self.expr(e, false);
            }
            self.buf.push_str(if o & 0x800 != 0 {
                " PRECEDING "
            } else {
                " FOLLOWING "
            });
        }
        if o & 0x10 != 0 {
            self.buf.push_str("AND ");
            if o & 0x100 != 0 {
                self.buf.push_str("UNBOUNDED FOLLOWING ");
            } else if o & 0x400 != 0 {
                self.buf.push_str("CURRENT ROW ");
            } else if o & (0x1000 | 0x4000) != 0 {
                if let Some(e) = &w.end_offset {
                    self.expr(e, false);
                }
                self.buf.push_str(if o & 0x1000 != 0 {
                    " PRECEDING "
                } else {
                    " FOLLOWING "
                });
            }
        }
        if o & 0x8000 != 0 {
            self.buf.push_str("EXCLUDE CURRENT ROW ");
        } else if o & 0x10000 != 0 {
            self.buf.push_str("EXCLUDE GROUP ");
        } else if o & 0x20000 != 0 {
            self.buf.push_str("EXCLUDE TIES ");
        }
        self.buf.pop();
    }

    /// `get_from_clause`.
    fn clause_from(&mut self, q: &Query, prefix: &str) {
        let mut first = true;
        for item in &q.jointree.fromlist {
            // not in FROM: the target of UPDATE/DELETE, a rule's OLD
            if let JoinNode::Rel(r) = item
                && ((q.command_type != CmdType::Select && *r == q.result_relation)
                    || crate::nodes::out::rule_placeholder(q, *r))
            {
                continue;
            }
            if first {
                self.keyword(prefix, -PRETTYINDENT_STD, PRETTYINDENT_STD, 2);
                first = false;
                self.item_def(item, q);
            } else {
                self.buf.push_str(", ");
                let outer = std::mem::take(&mut self.buf);
                self.item_def(item, q);
                let itembuf = std::mem::replace(&mut self.buf, outer);
                if self.indent() && self.wrap_column >= 0 {
                    if itembuf.starts_with('\n') {
                        while self.buf.ends_with(' ') {
                            self.buf.pop();
                        }
                    } else {
                        let line = self.buf.rfind('\n').map_or(0, |i| i + 1);
                        if (self.buf.len() - line + itembuf.len()) as i32 > self.wrap_column {
                            self.keyword("", -PRETTYINDENT_STD, PRETTYINDENT_STD, PRETTYINDENT_VAR);
                        }
                    }
                }
                self.buf.push_str(&itembuf);
            }
        }
    }

    /// `get_rule_expr_funccall`.
    fn funccall(&mut self, e: &Expr) {
        if looks_like_function(e) {
            self.expr(e, true);
        } else {
            self.buf.push_str("CAST(");
            self.expr(e, false);
            let t = self.type_name(e.typ(), e.typmod());
            let _ = write!(self.buf, " AS {t})");
        }
    }

    /// `get_from_clause_item`.
    fn item_def(&mut self, n: &JoinNode, q: &Query) {
        match n {
            JoinNode::Rel(varno) => {
                let rte = &q.rtable[*varno - 1];
                if q.lateral.contains(varno)
                    || matches!(&rte.kind, RteKind::TableFunc(tf) if tf.lateral)
                {
                    self.buf.push_str("LATERAL ");
                }
                match &rte.kind {
                    RteKind::Relation { relid, inh, .. } => {
                        let only = if *inh { "" } else { "ONLY " };
                        let name = self.relation_name(*relid);
                        let _ = write!(self.buf, "{only}{name}");
                    }
                    RteKind::Subquery(sq) => {
                        self.buf.push('(');
                        self.query_def(sq, None, true, self.indent_level);
                        self.buf.push(')');
                    }
                    RteKind::Function {
                        functions,
                        ordinality,
                    } => {
                        if functions.len() == 1 {
                            self.funccall(&functions[0].funcexpr);
                        } else {
                            let all_unnest = functions.iter().all(|f| {
                                matches!(&f.funcexpr, Expr::Func(fe)
                                    if self.cat().proc(fe.funcid).is_some_and(|p| p.proname == "unnest" && p.proargtypes.len() == 1 && self.cat().typ(p.proargtypes[0]).is_some_and(|t| t.typname == "anyarray")))
                            });
                            if all_unnest {
                                self.buf.push_str("UNNEST(");
                                let mut firstarg = true;
                                for f in functions {
                                    if let Expr::Func(fe) = &f.funcexpr {
                                        for a in &fe.args {
                                            if !firstarg {
                                                self.buf.push_str(", ");
                                            }
                                            firstarg = false;
                                            self.expr(a, true);
                                        }
                                    }
                                }
                                self.buf.push(')');
                            } else {
                                self.buf.push_str("ROWS FROM(");
                                for (i, f) in functions.iter().enumerate() {
                                    if i > 0 {
                                        self.buf.push_str(", ");
                                    }
                                    self.funccall(&f.funcexpr);
                                    // get_from_clause_item: the column definition list
                                    if !f.coldefs.is_empty() {
                                        self.buf.push_str(" AS (");
                                        for (j, (n, t, m)) in f.coldefs.iter().enumerate() {
                                            if j > 0 {
                                                self.buf.push_str(", ");
                                            }
                                            let t = self.type_name(*t, *m);
                                            let _ = write!(self.buf, "{} {t}", quote(n));
                                        }
                                        self.buf.push(')');
                                    }
                                }
                                self.buf.push(')');
                            }
                        }
                        if *ordinality {
                            self.buf.push_str(" WITH ORDINALITY");
                        }
                    }
                    RteKind::TableFunc(tf) => self.json_table(tf),
                    RteKind::Values { lists, .. } => {
                        self.buf.push('(');
                        self.values_def(lists);
                        self.buf.push(')');
                    }
                    RteKind::Cte { ctename, .. } | RteKind::Enr { name: ctename, .. } => {
                        self.buf.push_str(&quote(ctename))
                    }
                    RteKind::Join { .. } | RteKind::Group { .. } => self.buf.push_str("???"),
                }
                self.rte_alias(rte, *varno);
                self.column_alias_list(*varno);
                // get_tablesample_def (after any alias)
                if let Some(ts) = &rte.tablesample {
                    let name = self.func_name(ts.tsmhandler);
                    let _ = write!(self.buf, " TABLESAMPLE {name} (");
                    for (i, a) in ts.args.iter().enumerate() {
                        if i > 0 {
                            self.buf.push_str(", ");
                        }
                        self.expr(a, false);
                    }
                    self.buf.push(')');
                    if let Some(r) = &ts.repeatable {
                        self.buf.push_str(" REPEATABLE (");
                        self.expr(r, false);
                        self.buf.push(')');
                    }
                }
            }
            JoinNode::Join(j) => {
                let has_alias = |n: &JoinNode| match n {
                    JoinNode::Join(x) => q.rtable[x.rtindex - 1].alias.is_some(),
                    JoinNode::Rel(_) => false,
                };
                let aliased = has_alias(n);
                let need_paren_on_right =
                    self.pretty.paren && !matches!(j.rarg, JoinNode::Rel(_)) && !has_alias(&j.rarg);
                if !self.pretty.paren || aliased {
                    self.buf.push('(');
                }
                self.item_def(&j.larg, q);
                let kw = match j.jointype {
                    parser::ast::JoinType::Inner => {
                        if j.quals.is_some() {
                            " JOIN "
                        } else {
                            " CROSS JOIN "
                        }
                    }
                    parser::ast::JoinType::Left => " LEFT JOIN ",
                    parser::ast::JoinType::Full => " FULL JOIN ",
                    parser::ast::JoinType::Right => " RIGHT JOIN ",
                    _ => unreachable!("planner-only join type"),
                };
                self.keyword(kw, -PRETTYINDENT_STD, PRETTYINDENT_STD, PRETTYINDENT_JOIN);
                if need_paren_on_right {
                    self.buf.push('(');
                }
                self.item_def(&j.rarg, q);
                if need_paren_on_right {
                    self.buf.push(')');
                }
                if !j.info.using.is_empty() {
                    let names = self.ns[self.ns.len() - 1].cols[j.rtindex - 1]
                        .using_names
                        .iter()
                        .map(|n| quote(n))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let _ = write!(self.buf, " USING ({names})");
                    if let Some(a) = &j.info.using_alias {
                        let _ = write!(self.buf, " AS {}", quote(&a.aliasname));
                    }
                } else if let Some(quals) = &j.quals {
                    self.buf.push_str(" ON ");
                    if !self.pretty.paren {
                        self.buf.push('(');
                    }
                    self.expr(quals, false);
                    if !self.pretty.paren {
                        self.buf.push(')');
                    }
                } else if j.jointype != parser::ast::JoinType::Inner {
                    self.buf.push_str(" ON TRUE");
                }
                if !self.pretty.paren || aliased {
                    self.buf.push(')');
                }
                if aliased {
                    let name = self.ns[self.ns.len() - 1].names[j.rtindex - 1].clone();
                    let _ = write!(self.buf, " {}", quote(&name.unwrap_or_default()));
                    self.column_alias_list(j.rtindex);
                }
            }
        }
    }

    /// `get_rte_alias` (without `use_as`).
    fn rte_alias(&mut self, rte: &RangeTblEntry, varno: usize) {
        let ns = &self.ns[self.ns.len() - 1];
        let Some(refname) = ns.names[varno - 1].clone() else {
            return;
        };
        let printalias = if rte.alias.is_some() || ns.cols[varno - 1].printaliases {
            true
        } else {
            match &rte.kind {
                RteKind::Relation { relid, .. } => refname != self.rel_name(*relid),
                RteKind::Function { .. } | RteKind::Subquery(_) | RteKind::Values { .. } => true,
                RteKind::Cte { ctename, .. } | RteKind::Enr { name: ctename, .. } => {
                    refname != *ctename
                }
                RteKind::Join { .. } | RteKind::Group { .. } | RteKind::TableFunc(_) => false,
            }
        };
        if printalias {
            let _ = write!(self.buf, " {}", quote(&refname));
        }
    }

    /// `get_column_alias_list`.
    fn column_alias_list(&mut self, varno: usize) {
        let c = &self.ns[self.ns.len() - 1].cols[varno - 1];
        if !c.printaliases || c.new_colnames.is_empty() {
            return;
        }
        let l = c
            .new_colnames
            .iter()
            .map(|n| quote(n))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = write!(self.buf, "({l})");
    }

    /// `get_agg_expr`.
    pub(super) fn aggref(&mut self, a: &Aggref) {
        self.aggref_opts(a, None, "", false);
    }

    /// `get_agg_expr_helper` (`funcname`, `options` and `is_json_objectagg`
    /// are for JSON_OBJECTAGG and friends).
    pub(super) fn aggref_opts(
        &mut self,
        a: &Aggref,
        funcname: Option<&str>,
        options: &str,
        is_json_objectagg: bool,
    ) {
        let fname = funcname.map_or_else(|| self.func_name(a.aggfnoid), str::to_string);
        let _ = write!(
            self.buf,
            "{}({}",
            fname,
            if a.aggdistinct.is_empty() {
                ""
            } else {
                "DISTINCT "
            }
        );
        if a.aggkind != b'n' {
            self.list(&a.aggdirectargs);
            self.buf.push_str(") WITHIN GROUP (ORDER BY ");
            self.orderby(&a.aggorder, &a.args, false);
        } else if a.aggstar {
            self.buf.push('*');
        } else {
            let nargs = a.args.iter().filter(|t| !t.resjunk).count();
            for (i, tle) in a.args.iter().filter(|t| !t.resjunk).enumerate() {
                if i > 0 {
                    if is_json_objectagg {
                        if i > 1 {
                            break;
                        }
                        self.buf.push_str(" : ");
                    } else {
                        self.buf.push_str(", ");
                    }
                }
                if a.aggvariadic && i + 1 == nargs {
                    self.buf.push_str("VARIADIC ");
                }
                self.expr(&tle.expr, true);
            }
        }
        if !a.aggorder.is_empty() && a.aggkind == b'n' {
            self.buf.push_str(" ORDER BY ");
            self.orderby(&a.aggorder, &a.args, false);
        }
        self.buf.push_str(options);
        if let Some(f) = &a.aggfilter {
            self.buf.push_str(") FILTER (WHERE ");
            self.expr(f, false);
        }
        self.buf.push(')');
    }

    /// `get_windowfunc_expr`.
    pub(super) fn window_func(&mut self, w: &WindowFunc) {
        self.window_func_opts(w, None, "", false);
    }

    pub(super) fn window_func_opts(
        &mut self,
        w: &WindowFunc,
        funcname: Option<&str>,
        options: &str,
        is_json_objectagg: bool,
    ) {
        let fname = funcname.map_or_else(|| self.func_name(w.winfnoid), str::to_string);
        let _ = write!(self.buf, "{fname}(");
        if w.winstar {
            self.buf.push('*');
        } else if is_json_objectagg {
            self.expr(&w.args[0], true);
            self.buf.push_str(" : ");
            self.expr(&w.args[1], true);
        } else {
            self.list(&w.args);
        }
        self.buf.push_str(options);
        if let Some(f) = &w.aggfilter {
            self.buf.push_str(") FILTER (WHERE ");
            self.expr(f, false);
        }
        self.buf.push_str(") ");
        if w.ignore_nulls == 1 {
            self.buf.push_str("IGNORE NULLS ");
        }
        self.buf.push_str("OVER ");
        if let Some(wc) = self
            .window_clause
            .iter()
            .find(|c| c.winref == w.winref)
            .cloned()
        {
            match &wc.name {
                Some(n) => self.buf.push_str(&quote(n)),
                None => {
                    let tl = self.target_list.clone();
                    self.windowspec(&wc, &tl);
                }
            }
        }
    }

    /// `get_sublink_expr`.
    pub(super) fn sublink(&mut self, parent: &Expr, s: &SubLink) {
        self.buf.push_str(if s.sub_link_type == SubLinkType::Array {
            "ARRAY("
        } else {
            "("
        });
        let mut opname = None;
        if let Some(t) = &s.testexpr {
            match t {
                Expr::Op(o) => {
                    self.expr_paren(&o.args[0], true, parent);
                    opname = Some(self.op_name(o.opno));
                }
                Expr::Bool(b) => {
                    self.buf.push('(');
                    for (i, a) in b.args.iter().enumerate() {
                        if let Expr::Op(o) = a {
                            if i > 0 {
                                self.buf.push_str(", ");
                            }
                            self.expr(&o.args[0], true);
                            if opname.is_none() {
                                opname = Some(self.op_name(o.opno));
                            }
                        }
                    }
                    self.buf.push(')');
                }
                Expr::RowCompare(rc) => {
                    self.buf.push('(');
                    for (i, a) in rc.largs.iter().enumerate() {
                        if i > 0 {
                            self.buf.push_str(", ");
                        }
                        self.expr(a, true);
                    }
                    self.buf.push(')');
                    opname = rc.opnos.first().map(|o| self.op_name(*o));
                }
                _ => self.buf.push_str("???"),
            }
        }
        let opname = opname.unwrap_or_default();
        let mut need_paren = true;
        match s.sub_link_type {
            SubLinkType::Exists => self.buf.push_str("EXISTS "),
            SubLinkType::Any => {
                if opname == "=" {
                    self.buf.push_str(" IN ");
                } else {
                    let _ = write!(self.buf, " {opname} ANY ");
                }
            }
            SubLinkType::All => {
                let _ = write!(self.buf, " {opname} ALL ");
            }
            SubLinkType::RowCompare => {
                let _ = write!(self.buf, " {opname} ");
            }
            SubLinkType::Expr | SubLinkType::MultiExpr | SubLinkType::Array => need_paren = false,
        }
        if need_paren {
            self.buf.push('(');
        }
        self.query_def(&s.subselect, None, false, self.indent_level);
        self.buf.push_str(if need_paren { "))" } else { ")" });
    }

    /// `get_func_sql_syntax`; false if `f` has no special form.
    pub(super) fn func_sql_syntax(&mut self, e: &Expr, f: &FuncExpr) -> bool {
        let Some(p) = self.cat().proc(f.funcid) else {
            return false;
        };
        let n = f.args.len();
        let a = &f.args;
        let const_text = |x: &Expr| match x {
            Expr::Const(Const { value: Some(d), .. }) => {
                Some(String::from_utf8_lossy(d.as_bytes()).into_owned())
            }
            _ => None,
        };
        match (p.proname.as_str(), n) {
            ("timezone", 2) => {
                self.buf.push('(');
                self.expr_paren(&a[1], false, e);
                self.buf.push_str(" AT TIME ZONE ");
                self.expr_paren(&a[0], false, e);
                self.buf.push(')');
            }
            ("timezone", 1) => {
                self.buf.push('(');
                self.expr_paren(&a[0], false, e);
                self.buf.push_str(" AT LOCAL)");
            }
            ("overlaps", 4) => {
                self.buf.push_str("((");
                self.expr(&a[0], false);
                self.buf.push_str(", ");
                self.expr(&a[1], false);
                self.buf.push_str(") OVERLAPS (");
                self.expr(&a[2], false);
                self.buf.push_str(", ");
                self.expr(&a[3], false);
                self.buf.push_str("))");
            }
            ("extract", 2) if const_text(&a[0]).is_some() => {
                let f = const_text(&a[0]).unwrap();
                let _ = write!(self.buf, "EXTRACT({} FROM ", quote(&f));
                self.expr(&a[1], false);
                self.buf.push(')');
            }
            ("is_normalized", 1 | 2) => {
                self.buf.push('(');
                self.expr_paren(&a[0], false, e);
                self.buf.push_str(" IS");
                if n == 2 {
                    let _ = write!(self.buf, " {}", const_text(&a[1]).unwrap_or_default());
                }
                self.buf.push_str(" NORMALIZED)");
            }
            ("pg_collation_for", 1) => {
                self.buf.push_str("COLLATION FOR (");
                self.expr(&a[0], false);
                self.buf.push(')');
            }
            ("normalize", 1 | 2) => {
                self.buf.push_str("NORMALIZE(");
                self.expr(&a[0], false);
                if n == 2 {
                    let _ = write!(self.buf, ", {}", const_text(&a[1]).unwrap_or_default());
                }
                self.buf.push(')');
            }
            ("overlay", 3 | 4) => {
                self.buf.push_str("OVERLAY(");
                self.expr(&a[0], false);
                self.buf.push_str(" PLACING ");
                self.expr(&a[1], false);
                self.buf.push_str(" FROM ");
                self.expr(&a[2], false);
                if n == 4 {
                    self.buf.push_str(" FOR ");
                    self.expr(&a[3], false);
                }
                self.buf.push(')');
            }
            ("position", 2) => {
                self.buf.push_str("POSITION((");
                self.expr(&a[1], false);
                self.buf.push_str(") IN (");
                self.expr(&a[0], false);
                self.buf.push_str("))");
            }
            ("substring", 3) if a[1].typ() == types::typoid::TEXT => {
                self.buf.push_str("SUBSTRING(");
                self.expr(&a[0], false);
                self.buf.push_str(" SIMILAR ");
                self.expr(&a[1], false);
                self.buf.push_str(" ESCAPE ");
                self.expr(&a[2], false);
                self.buf.push(')');
            }
            ("substring", 2 | 3) if a[1].typ() == types::typoid::INT4 => {
                self.buf.push_str("SUBSTRING(");
                self.expr(&a[0], false);
                self.buf.push_str(" FROM ");
                self.expr(&a[1], false);
                if n == 3 {
                    self.buf.push_str(" FOR ");
                    self.expr(&a[2], false);
                }
                self.buf.push(')');
            }
            (k @ ("btrim" | "ltrim" | "rtrim"), 1 | 2) => {
                self.buf.push_str(match k {
                    "btrim" => "TRIM(BOTH",
                    "ltrim" => "TRIM(LEADING",
                    _ => "TRIM(TRAILING",
                });
                if n == 2 {
                    self.buf.push(' ');
                    self.expr(&a[1], false);
                }
                self.buf.push_str(" FROM ");
                self.expr(&a[0], false);
                self.buf.push(')');
            }
            ("system_user", 0) => self.buf.push_str("SYSTEM_USER"),
            ("xmlexists", 2) => {
                self.buf.push_str("XMLEXISTS((");
                self.expr(&a[0], false);
                self.buf.push_str(") PASSING (");
                self.expr(&a[1], false);
                self.buf.push_str("))");
            }
            _ => return false,
        }
        true
    }
}

fn view_desc(cat: &CatalogSnapshot, relid: Oid) -> Vec<String> {
    cat.columns(relid)
        .iter()
        .filter(|a| !a.attisdropped)
        .map(|a| a.attname.clone())
        .collect()
}

/// `pg_get_viewdef_worker` (`make_viewdef`).
pub(crate) fn get_viewdef(
    io: &IoCx,
    relid: Oid,
    pretty: Pretty,
    wrap: i32,
) -> Result<Option<String>> {
    let Some(rule) = io
        .cat
        .rules(relid)
        .into_iter()
        .find(|r| r.rulename == "_RETURN")
    else {
        return Ok(None);
    };
    let qs = crate::nodes::read::string_to_queries(&rule.ev_action)?;
    if qs.len() != 1
        || rule.ev_type != b'1'
        || !rule.is_instead
        || &*rule.ev_qual != "<>"
        || qs[0].command_type != CmdType::Select
    {
        return Ok(None);
    }
    let mut d = Dp::new(io, pretty);
    d.wrap_column = wrap;
    d.query_def(&qs[0], Some(view_desc(io.cat, relid)), true, 0);
    d.buf.push(';');
    Ok(Some(d.buf))
}

/// `pg_get_ruledef_worker` (`make_ruledef`).
pub(crate) fn get_ruledef(io: &IoCx, ruleoid: Oid, pretty: Pretty) -> Result<Option<String>> {
    let Some(rule) = io.cat.rows.rewrite.iter().find(|r| r.oid == ruleoid) else {
        return Ok(None);
    };
    let actions = crate::nodes::read::string_to_rule_actions(&rule.ev_action)?;
    let mut d = Dp::new(io, pretty);
    let mut buf = format!("CREATE RULE {} AS", quote(&rule.rulename));
    buf.push_str(if pretty.indent { "\n    ON " } else { " ON " });
    buf.push_str(match rule.ev_type {
        b'1' => "SELECT",
        b'2' => "UPDATE",
        b'3' => "INSERT",
        b'4' => "DELETE",
        _ => {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "rule \"%s\" has unsupported event type %d", &rule.rulename, rule.ev_type as i32
            ));
        }
    });
    buf.push_str(" TO ");
    if let Some(r) = io.cat.rel(rule.ev_class) {
        if pretty.schema {
            d.buf.clear();
            buf.push_str(&d.relation_name(rule.ev_class));
        } else {
            let nsp = d.temp_nsp_name(r.relnamespace);
            buf.push_str(&quote_qualified(Some(&nsp), &r.relname));
        }
    }
    // a NOTHING action: just OLD and NEW
    let mut nothing = crate::analyze::empty_query(CmdType::Select);
    let first = actions.first().and_then(|a| a.as_ref());
    if &*rule.ev_qual != "<>" {
        if pretty.indent {
            buf.push_str("\n  ");
        }
        buf.push_str(" WHERE ");
        let qual = crate::nodes::read::string_to_node(&rule.ev_qual)?;
        let q = match first {
            Some(q) => crate::rulecmds::sub_action(q),
            None => {
                for i in [crate::rulecmds::OLD_VARNO, crate::rulecmds::NEW_VARNO] {
                    let (rte, _) = crate::rulecmds::placeholder(io.cat, rule.ev_class, i);
                    nothing.rtable.push(rte);
                }
                &nothing
            }
        };
        d.buf.clear();
        let ns = d.query_ns(q);
        d.varprefix = q.rtable.len() != 1;
        d.indent_level = PRETTYINDENT_STD;
        d.ns.push(ns);
        d.expr(&qual, false);
        d.ns.pop();
        buf.push_str(&d.buf);
        d.indent_level = 0;
    }
    buf.push_str(" DO ");
    if rule.is_instead {
        buf.push_str("INSTEAD ");
    }
    let desc = (rule.ev_type == b'1').then(|| view_desc(io.cat, rule.ev_class));
    let def = |buf: &mut String, d: &mut Dp, a: &Option<Query>| {
        d.buf.clear();
        // (appendContextKeyword strips the blanks before its newline)
        if pretty.indent && a.as_ref().is_some_and(|q| q.utility.is_some()) {
            let n = buf.trim_end_matches(' ').len();
            buf.truncate(n);
        }
        match a {
            Some(q) => d.query_def(q, desc.clone(), true, 0),
            None => d.buf.push_str("NOTHING"),
        }
        d.buf.clone()
    };
    if actions.len() > 1 {
        buf.push('(');
        for a in &actions {
            let t = def(&mut buf, &mut d, a);
            buf.push_str(&t);
            buf.push_str(if pretty.paren || pretty.indent || pretty.schema {
                ";\n"
            } else {
                "; "
            });
        }
        buf.push_str(");");
    } else if let Some(a) = actions.first() {
        let t = def(&mut buf, &mut d, a);
        buf.push_str(&t);
        buf.push(';');
    }
    Ok(Some(buf))
}

/// `pg_get_triggerdef_worker`.
pub(crate) fn get_triggerdef(io: &IoCx, trigid: Oid, pretty: bool) -> Result<Option<String>> {
    use crate::trigger::{BEFORE, DELETE, INSERT, INSTEAD, ROW, TRUNCATE, UPDATE};
    let cat = io.cat;
    let Some(t) = cat.trigger(trigid) else {
        return Ok(None);
    };
    let mut d = Dp::new(io, Pretty::flags(pretty));
    let mut buf = format!(
        "CREATE {}TRIGGER {} ",
        if t.tgconstraint != 0 {
            "CONSTRAINT "
        } else {
            ""
        },
        quote(&t.tgname)
    );
    let ty = t.tgtype;
    buf.push_str(if ty & BEFORE != 0 {
        "BEFORE"
    } else if ty & INSTEAD != 0 {
        "INSTEAD OF"
    } else {
        "AFTER"
    });
    let mut n = 0;
    for (bit, name) in [
        (INSERT, "INSERT"),
        (DELETE, "DELETE"),
        (UPDATE, "UPDATE"),
        (TRUNCATE, "TRUNCATE"),
    ] {
        if ty & bit == 0 {
            continue;
        }
        buf.push_str(if n > 0 { " OR " } else { " " });
        buf.push_str(name);
        n += 1;
        if bit == UPDATE && !t.tgattr.is_empty() {
            let cols: Vec<String> = (t.tgattr.iter())
                .map(|&a| {
                    quote(
                        cat.attribute(t.tgrelid, a)
                            .map_or("???", |a| a.attname.as_str()),
                    )
                })
                .collect();
            let _ = write!(buf, " OF {}", cols.join(", "));
        }
    }
    let rel = if pretty {
        d.relation_name(t.tgrelid)
    } else {
        let r = cat.rel(t.tgrelid);
        quote_qualified(
            Some(r.map_or("???", |r| d.nsp_name(r.relnamespace))),
            r.map_or("???", |r| r.relname.as_str()),
        )
    };
    let _ = write!(buf, " ON {rel} ");
    if t.tgconstraint != 0 {
        if t.tgconstrrelid != 0 {
            let _ = write!(buf, "FROM {} ", d.relation_name(t.tgconstrrelid));
        }
        if !t.tgdeferrable {
            buf.push_str("NOT ");
        }
        buf.push_str("DEFERRABLE INITIALLY ");
        buf.push_str(if t.tginitdeferred {
            "DEFERRED "
        } else {
            "IMMEDIATE "
        });
    }
    if t.tgoldtable.is_some() || t.tgnewtable.is_some() {
        buf.push_str("REFERENCING ");
        if let Some(o) = &t.tgoldtable {
            let _ = write!(buf, "OLD TABLE AS {} ", quote(o));
        }
        if let Some(o) = &t.tgnewtable {
            let _ = write!(buf, "NEW TABLE AS {} ", quote(o));
        }
    }
    buf.push_str(if ty & ROW != 0 {
        "FOR EACH ROW "
    } else {
        "FOR EACH STATEMENT "
    });
    if let Some(q) = &t.tgqual {
        let qual = crate::nodes::read::string_to_node(q)?;
        // Minimal OLD and NEW entries for the table.
        let mut ns = relation_ns(cat, t.tgrelid);
        ns.names = vec![Some("old".into()), Some("new".into())];
        ns.cols.push(ns.cols[0].clone());
        d.ns = vec![ns];
        d.varprefix = true;
        d.indent_level = PRETTYINDENT_STD;
        d.buf.clear();
        d.expr(&qual, false);
        let _ = write!(buf, "WHEN ({}) ", d.buf);
    }
    let _ = write!(buf, "EXECUTE FUNCTION {}(", d.func_name(t.tgfoid));
    for (i, a) in t.args().iter().enumerate() {
        if i > 0 {
            buf.push_str(", ");
        }
        d.buf.clear();
        d.constant_text(a);
        buf.push_str(&d.buf);
    }
    buf.push(')');
    Ok(Some(buf))
}
