//! Query jumbling (src/backend/nodes/queryjumblefuncs.c and the
//! queryjumblefuncs.funcs.c gen_node_support.pl writes): the query
//! identifier of an analyzed statement and the locations of the constants
//! it ignored, for normalized query texts (pg_stat_statements).
//!
//! The fields jumbled and ignored are upstream's (`query_jumble_ignore`,
//! `query_jumble_location`, `query_jumble_squash`), so the same statements
//! share an identifier; the numbers differ from stock's (our trees aren't
//! byte-for-byte upstream's nodes; DEVIATIONS.md).
//! Utility statements are jumbled from their raw parse tree (its Debug
//! form without locations), like upstream's generated functions over
//! parse nodes; those holding an optimizable statement (EXPLAIN, DECLARE
//! CURSOR, CREATE TABLE AS) jumble its analyzed query.

use crate::nodes::*;
use parser::ast;

/// A constant's place in the query text (`LocationLen`): `length` -1 when
/// unknown or a duplicate; a squashed list's (`squashed`) spans the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocationLen {
    pub location: i32,
    pub length: i32,
    pub squashed: bool,
    pub extern_param: bool,
}

/// `JumbleState`.
#[derive(Debug, Default)]
pub struct JumbleState {
    buf: Vec<u8>,
    pending_nulls: u32,
    pub clocations: Vec<LocationLen>,
    pub highest_extern_param_id: i32,
    pub has_squashed_lists: bool,
}

// node tags (ours, not nodetags.h's numbers)
const T_QUERY: u8 = 1;
const T_LIST: u8 = 2;
const T_RTE: u8 = 3;
const T_FROM: u8 = 4;
const T_JOIN: u8 = 5;
const T_RTREF: u8 = 6;
const T_TLE: u8 = 7;
const T_SORTGROUP: u8 = 8;
const T_CTE: u8 = 9;
const T_SETOP: u8 = 10;
const T_ROWMARK: u8 = 11;
const T_WINDOW: u8 = 12;
const T_GSET: u8 = 13;
const T_ONCONFLICT: u8 = 14;
const T_MERGEACTION: u8 = 15;
const T_RTFUNC: u8 = 16;
const T_SAMPLE: u8 = 17;
const T_UTILITY: u8 = 18;
const T_INFER: u8 = 19;
const T_EXPR: u8 = 64;

impl JumbleState {
    fn bytes(&mut self, b: &[u8]) {
        if self.pending_nulls > 0 {
            let n = std::mem::take(&mut self.pending_nulls);
            self.buf.extend_from_slice(&n.to_ne_bytes());
        }
        self.buf.extend_from_slice(b);
    }
    fn tag(&mut self, t: u8) {
        self.bytes(&[t]);
    }
    fn u32(&mut self, v: u32) {
        self.bytes(&v.to_ne_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.bytes(&v.to_ne_bytes());
    }
    fn bool(&mut self, v: bool) {
        self.bytes(&[v as u8]);
    }
    fn null(&mut self) {
        self.pending_nulls += 1;
    }
    fn str(&mut self, s: Option<&str>) {
        match s {
            Some(s) => {
                self.bytes(s.as_bytes());
                self.bytes(&[0]);
            }
            None => self.null(),
        }
    }
    /// A small enum or other plain field, by its Debug form.
    fn dbg(&mut self, v: &impl std::fmt::Debug) {
        let s = format!("{v:?}");
        self.str(Some(&s));
    }
    // matches src/backend/nodes/queryjumblefuncs.c RecordConstLocation
    fn record(&mut self, extern_param: bool, location: i32, len: i32) {
        if location >= 0 {
            self.clocations.push(LocationLen {
                location,
                length: len,
                squashed: len > -1,
                extern_param,
            });
        }
    }
    fn list<T>(&mut self, items: &[T], mut f: impl FnMut(&mut Self, &T)) {
        if items.is_empty() {
            return self.null();
        }
        self.tag(T_LIST);
        for i in items {
            f(self, i);
        }
    }
    fn opt<T>(&mut self, v: Option<&T>, f: impl FnOnce(&mut Self, &T)) {
        match v {
            Some(v) => f(self, v),
            None => self.null(),
        }
    }
    fn exprs(&mut self, l: &[Expr]) {
        self.list(l, |j, e| j.expr(e));
    }
    fn oexpr(&mut self, e: Option<&Expr>) {
        self.opt(e, |j, e| j.expr(e));
    }
    fn tles(&mut self, l: &[TargetEntry]) {
        self.list(l, |j, t| {
            j.tag(T_TLE);
            j.expr(&t.expr);
            j.i32(t.resno as i32);
            j.u32(t.ressortgroupref);
        });
    }
    fn sortgroups(&mut self, l: &[SortGroupClause]) {
        self.list(l, |j, s| {
            j.tag(T_SORTGROUP);
            j.u32(s.tle_sort_group_ref);
            j.u32(s.eqop);
            j.u32(s.sortop);
            j.bool(s.nulls_first);
        });
    }

    // matches queryjumblefuncs.funcs.c _jumbleQuery
    fn query(&mut self, q: &Query) {
        self.tag(T_QUERY);
        self.dbg(&q.command_type);
        match &q.utility {
            Some(n) => {
                self.tag(T_UTILITY);
                self.dbg(&**n);
            }
            None => self.null(),
        }
        self.list(&q.cte_list, |j, c| {
            j.tag(T_CTE);
            j.str(Some(&c.ctename));
            j.dbg(&c.materialized);
            j.query(&c.query);
        });
        self.list(&q.rtable, |j, r| j.rte(r));
        self.tag(T_FROM);
        self.list(&q.jointree.fromlist, |j, n| j.join_node(n));
        self.oexpr(q.jointree.quals.as_ref());
        self.list(&q.merge_action_list, |j, a| {
            j.tag(T_MERGEACTION);
            j.dbg(&a.match_kind);
            j.dbg(&a.command);
            j.oexpr(a.qual.as_ref());
            j.tles(&a.target_list);
        });
        self.oexpr(q.merge_join_condition.as_ref());
        self.tles(&q.target_list);
        self.opt(q.on_conflict.as_deref(), |j, o| {
            j.tag(T_ONCONFLICT);
            j.dbg(&o.action);
            j.list(&o.arbiter_elems, |j, e| {
                j.tag(T_INFER);
                j.expr(&e.expr);
                j.u32(e.infercollid);
                j.u32(e.inferopclass);
            });
            j.oexpr(o.arbiter_where.as_ref());
            j.u32(o.constraint);
            j.bytes(&[o.lock_strength]);
            j.list(&o.set, |j, (n, e)| {
                j.tag(T_TLE);
                j.expr(e);
                j.i32(*n as i32);
            });
            j.oexpr(o.where_clause.as_ref());
            j.u32(o.excl_rel_index as u32);
        });
        self.tles(&q.returning_list);
        self.sortgroups(&q.group_clause);
        self.bool(q.group_distinct);
        self.list(&q.grouping_sets, |j, g| j.gset(g));
        self.oexpr(q.having_qual.as_ref());
        self.list(&q.window_clause, |j, w| {
            j.tag(T_WINDOW);
            j.sortgroups(&w.partition_clause);
            j.sortgroups(&w.order_clause);
            j.i32(w.frame_options);
            j.oexpr(w.start_offset.as_ref());
            j.oexpr(w.end_offset.as_ref());
            j.u32(w.winref);
        });
        self.sortgroups(&q.distinct_clause);
        self.sortgroups(&q.sort_clause);
        self.oexpr(q.limit_offset.as_ref());
        self.oexpr(q.limit_count.as_ref());
        self.bool(q.limit_with_ties);
        self.list(&q.row_marks, |j, m| {
            j.tag(T_ROWMARK);
            j.u32(m.rti as u32);
            j.dbg(&m.strength);
            j.dbg(&m.wait);
            j.bool(m.pushed);
        });
        self.opt(q.set_operations.as_deref(), |j, s| j.setop(s));
    }

    fn gset(&mut self, g: &GroupingSet) {
        self.tag(T_GSET);
        self.list(&g.content, |j, c| j.gset(c));
        self.list(&g.refs, |j, r| j.u32(*r));
    }

    fn setop(&mut self, s: &SetOperationStmt) {
        self.tag(T_SETOP);
        self.dbg(&s.op);
        self.bool(s.all);
        for c in [&s.larg, &s.rarg] {
            match c {
                SetOpChild::Leaf(i) => {
                    self.tag(T_RTREF);
                    self.u32(*i as u32);
                }
                SetOpChild::Op(o) => self.setop(o),
            }
        }
    }

    fn join_node(&mut self, n: &JoinNode) {
        match n {
            JoinNode::Rel(i) => {
                self.tag(T_RTREF);
                self.u32(*i as u32);
            }
            JoinNode::Join(j) => {
                self.tag(T_JOIN);
                self.dbg(&j.jointype);
                self.bool(j.info.natural);
                self.join_node(&j.larg);
                self.join_node(&j.rarg);
                self.oexpr(j.quals.as_ref());
                self.u32(j.rtindex as u32);
            }
        }
    }

    // _jumbleRangeTblEntry (eref: the name only)
    fn rte(&mut self, r: &RangeTblEntry) {
        self.tag(T_RTE);
        self.str(Some(&r.eref.aliasname));
        match &r.kind {
            RteKind::Relation { inh, .. } => {
                self.tag(0);
                self.bool(*inh);
            }
            RteKind::Subquery(q) => {
                self.tag(1);
                self.query(q);
            }
            RteKind::Join { jointype, .. } => {
                self.tag(2);
                self.dbg(jointype);
            }
            RteKind::Values { lists, .. } => {
                self.tag(3);
                self.list(lists, |j, l| j.exprs(l));
            }
            RteKind::Function {
                functions,
                ordinality,
            } => {
                self.tag(4);
                self.list(functions, |j, f| {
                    j.tag(T_RTFUNC);
                    j.expr(&f.funcexpr);
                });
                self.bool(*ordinality);
            }
            RteKind::TableFunc(t) => {
                self.tag(5);
                for e in t.exprs() {
                    self.expr(e);
                }
            }
            RteKind::Enr { name, .. } => {
                self.tag(6);
                self.str(Some(name));
            }
            RteKind::Cte {
                ctename, levelsup, ..
            } => {
                self.tag(7);
                self.str(Some(ctename));
                self.u32(*levelsup);
            }
            RteKind::Group { exprs } => {
                self.tag(8);
                self.exprs(exprs);
            }
        }
        self.opt(r.tablesample.as_deref(), |j, t| {
            j.tag(T_SAMPLE);
            j.u32(t.tsmhandler);
            j.exprs(&t.args);
            j.oexpr(t.repeatable.as_ref());
        });
    }

    fn expr(&mut self, e: &Expr) {
        let d = std::mem::discriminant(e);
        // a per-variant tag: the discriminant's hash is stable within a build
        let tag = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            d.hash(&mut h);
            h.finish() as u32
        };
        self.tag(T_EXPR);
        self.u32(tag);
        match e {
            Expr::Var(v) => {
                self.u32(v.varno as u32);
                self.i32(v.varattno as i32);
                self.u32(v.varlevelsup);
                self.dbg(&v.varreturningtype);
            }
            Expr::Const(c) => {
                self.u32(c.consttype);
                self.record(false, c.location.0, -1);
            }
            // _jumbleParam
            Expr::Param(p) => {
                self.dbg(&p.paramkind);
                self.u32(p.paramid as u32);
                self.u32(p.paramtype);
                if p.paramkind == ParamKind::Extern {
                    self.record(true, p.location.0, -1);
                    self.highest_extern_param_id =
                        self.highest_extern_param_id.max(p.paramid as i32);
                }
            }
            Expr::Func(f) => {
                self.u32(f.funcid);
                self.exprs(&f.args);
            }
            Expr::Op(o) => {
                self.dbg(&o.kind);
                self.u32(o.opno);
                self.exprs(&o.args);
            }
            Expr::ScalarArrayOp(o) => {
                self.u32(o.opno);
                self.bool(o.use_or);
                self.exprs(&o.args);
            }
            Expr::Bool(b) => {
                self.dbg(&b.boolop);
                self.exprs(&b.args);
            }
            Expr::Relabel(r) => {
                self.expr(&r.arg);
                self.u32(r.resulttype);
            }
            Expr::CoerceViaIO(c) => {
                self.expr(&c.arg);
                self.u32(c.resulttype);
            }
            Expr::ArrayCoerce(c) => {
                self.expr(&c.arg);
                self.expr(&c.elemexpr);
                self.u32(c.resulttype);
            }
            Expr::Collate(c) => {
                self.expr(&c.arg);
                self.u32(c.coll_oid);
            }
            Expr::Case(c) => {
                self.oexpr(c.arg.as_deref());
                self.list(&c.args, |j, w| {
                    j.expr(&w.expr);
                    j.expr(&w.result);
                });
                self.expr(&c.defresult);
            }
            // _jumbleArrayExpr: JUMBLE_ELEMENTS
            Expr::Array(a) => self.elements(a),
            Expr::Aggref(a) => {
                self.u32(a.aggfnoid);
                self.exprs(&a.aggdirectargs);
                self.tles(&a.args);
                self.sortgroups(&a.aggorder);
                self.sortgroups(&a.aggdistinct);
                self.oexpr(a.aggfilter.as_ref());
            }
            Expr::WindowFunc(w) => {
                self.u32(w.winfnoid);
                self.exprs(&w.args);
                self.oexpr(w.aggfilter.as_ref());
                self.u32(w.winref);
                self.i32(w.ignore_nulls);
            }
            Expr::SubLink(s) => {
                self.dbg(&s.sub_link_type);
                self.u32(s.sub_link_id as u32);
                self.oexpr(s.testexpr.as_ref());
                self.query(&s.subselect);
            }
            Expr::NullTest(n) => {
                self.expr(&n.arg);
                self.dbg(&n.nulltesttype);
            }
            Expr::BooleanTest(n) => {
                self.expr(&n.arg);
                self.dbg(&n.booltesttype);
            }
            Expr::CoerceToDomain(c) => {
                self.expr(&c.arg);
                self.u32(c.resulttype);
            }
            Expr::SqlValueFunction(f) => {
                self.dbg(&f.op);
                self.i32(f.typmod);
            }
            Expr::MinMax(m) => {
                self.u32(m.minmaxtype);
                self.dbg(&m.op);
                self.exprs(&m.args);
            }
            Expr::Coalesce(c) => self.exprs(&c.args),
            Expr::Row(r) => self.exprs(&r.args),
            Expr::FieldSelect(f) => {
                self.expr(&f.arg);
                self.i32(f.fieldnum as i32);
            }
            Expr::NextValue(n) => {
                self.u32(n.seqid);
                self.u32(n.type_id);
            }
            Expr::CurrentOf(c) => self.str(Some(&c.cursor_name)),
            // the rest: their sub-expressions
            _ => {
                for c in e.children() {
                    self.expr(c);
                }
            }
        }
    }

    // matches src/backend/nodes/queryjumblefuncs.c _jumbleElements
    fn elements(&mut self, a: &ArrayExpr) {
        if a.elements.len() >= 2
            && a.elements.iter().all(squashable)
            && a.list_start.0 > 0
            && a.list_end.0 > 0
        {
            self.record(
                false,
                a.list_start.0 + 1,
                (a.list_end.0 - a.list_start.0) - 1,
            );
            self.has_squashed_lists = true;
        } else {
            self.exprs(&a.elements);
        }
    }

    fn finish(&mut self, utility: bool) -> i64 {
        if self.pending_nulls > 0 {
            self.bytes(&[]);
        }
        if self.has_squashed_lists {
            self.highest_extern_param_id = 0;
        }
        let id = types::hashfn::hash_bytes_extended(&self.buf, 0) as i64;
        // JumbleQuery: never zero
        match id {
            0 if utility => 2,
            0 => 1,
            id => id,
        }
    }
}

// matches src/backend/nodes/queryjumblefuncs.c IsSquashableConstant
fn squashable(e: &Expr) -> bool {
    match e {
        Expr::Relabel(r) => squashable(&r.arg),
        Expr::CoerceViaIO(c) => squashable(&c.arg),
        Expr::Const(_) => true,
        Expr::Param(p) => p.paramkind == ParamKind::Extern,
        Expr::Func(f) => {
            matches!(
                f.funcformat,
                ast::CoercionForm::ImplicitCast | ast::CoercionForm::ExplicitCast
            ) && f.funcid < 10000
                && f.args.iter().all(squashable)
        }
        _ => false,
    }
}

/// `JumbleQuery`: the identifier of analyzed statement `q` and its
/// constants.
pub fn jumble_query(q: &Query) -> (i64, JumbleState) {
    let mut j = JumbleState::default();
    j.query(q);
    (j.finish(false), j)
}

/// The identifier of utility statement `stmt` (`JumbleQuery` of a
/// `CMD_UTILITY` query); `inner` is the analyzed query of one holding an
/// optimizable statement (EXPLAIN, DECLARE CURSOR, CREATE TABLE AS).
pub fn jumble_utility(stmt: &ast::Stmt, inner: Option<&Query>) -> (i64, JumbleState) {
    let mut j = JumbleState::default();
    j.tag(T_UTILITY);
    match stmt {
        // custom / query_jumble_ignore'd fields
        ast::Stmt::VariableSet(v) => {
            // _jumbleVariableSetStmt
            j.dbg(&v.kind);
            j.str(v.name.as_deref());
            if v.jumble_args {
                j.dbg(&strip_locations(&format!("{:?}", v.args)));
            }
            j.bool(v.is_local);
            j.record(false, v.location, -1);
        }
        ast::Stmt::Fetch(f) => {
            j.str(Some("fetch"));
            j.dbg(&f.direction);
            j.str(Some(&f.portalname));
            j.bool(f.ismove);
            j.dbg(&f.direction_keyword);
            j.record(false, f.location, -1);
        }
        ast::Stmt::Transaction(t) => {
            j.str(Some("transaction"));
            j.dbg(&t.kind);
            j.str(Some(&strip_locations(&format!("{:?}", t.options))));
            j.bool(t.chain);
            j.record(false, t.location, -1);
        }
        ast::Stmt::Deallocate(d) => {
            j.str(Some("deallocate"));
            j.bool(d.isall);
            j.record(false, d.location, -1);
        }
        ast::Stmt::Wait(w) => {
            j.str(Some("wait"));
            j.str(Some(&strip_locations(&format!("{:?}", w.options))));
            j.record(false, w.lsn_location, -1);
        }
        // CallStmt: upstream jumbles the analyzed call (funcexpr) with its
        // constants' locations.
        // ponytail: the raw call; constants told apart only as numbers or
        // strings (stands in for the resolved function).
        ast::Stmt::Call(c) => {
            j.str(Some("call"));
            j.dbg(&c.funccall.funcname);
            for a in &c.funccall.args {
                match a {
                    ast::Node::AConst(k) => {
                        let s = matches!(k.val, Some(ast::Value::String(_)));
                        j.str(Some(if s { "str" } else { "num" }));
                        j.record(false, k.location, -1);
                    }
                    a => j.str(Some(&strip_locations(&format!("{a:?}")))),
                }
            }
        }
        _ => {
            let mut s = format!("{stmt:?}");
            // a SET clause inside (CREATE FUNCTION ... SET): its value's
            // location (_jumbleVariableSetStmt's JUMBLE_LOCATION)
            for l in nested_set_locations(&s) {
                j.record(false, l, -1);
            }
            if let Some(q) = inner {
                // the optimizable statement is jumbled analyzed
                s = match stmt {
                    ast::Stmt::Explain(e) => format!("Explain {:?}", e.options),
                    ast::Stmt::DeclareCursor(d) => {
                        format!("DeclareCursor {} {}", d.portalname, d.options)
                    }
                    ast::Stmt::CreateTableAs(c) => {
                        format!(
                            "CreateTableAs {:?} {:?} {}",
                            c.into, c.objtype, c.if_not_exists
                        )
                    }
                    ast::Stmt::Select(sel) => format!("CreateTableAs {:?}", sel.into_clause),
                    _ => s,
                };
                j.str(Some(&strip_locations(&s)));
                j.query(q);
            } else {
                j.str(Some(&strip_locations(&s)));
            }
        }
    }
    (j.finish(true), j)
}

/// The `location`s of the VariableSetStmts in Debug form `s`.
fn nested_set_locations(s: &str) -> Vec<i32> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(i) = rest.find("VariableSetStmt {") {
        rest = &rest[i + "VariableSetStmt {".len()..];
        let mut depth = 1;
        let b = rest.as_bytes();
        let mut k = 0;
        while k < b.len() && depth > 0 {
            match b[k] {
                b'{' | b'[' | b'(' => depth += 1,
                b'}' | b']' | b')' => depth -= 1,
                b'l' if depth == 1 && rest[k..].starts_with("location: ") => {
                    let n: String = rest[k + 10..]
                        .chars()
                        .take_while(|c| *c == '-' || c.is_ascii_digit())
                        .collect();
                    if let Ok(n) = n.parse() {
                        out.push(n);
                    }
                }
                _ => {}
            }
            k += 1;
        }
    }
    out
}

/// `s` (a parse tree's Debug form) without the values of location fields.
fn strip_locations(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(": ") {
        let (head, tail) = rest.split_at(i);
        out.push_str(head);
        out.push_str(": ");
        let mut tail = &tail[2..];
        let field = head
            .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .next()
            .unwrap_or("");
        if field.ends_with("location")
            || field.ends_with("list_start")
            || field.ends_with("list_end")
            || field == "stmt_len"
        {
            tail = tail.trim_start_matches(|c: char| c == '-' || c.is_ascii_digit());
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// `ComputeConstantLengths`: the lengths of the constants at `locs` in
/// `query` (whose statement starts at byte `query_loc`), sorted by
/// location; duplicates and squashed lists keep their length.
pub fn compute_constant_lengths(query: &str, query_loc: i32, locs: &mut [LocationLen]) {
    locs.sort_by_key(|l| l.location);
    let Some(text) = query.get(query_loc.max(0) as usize..) else {
        return;
    };
    let mut lexer = parser::Lexer::new(text, parser::LexerOptions::default());
    for i in 0..locs.len() {
        if i > 0 && locs[i].location == locs[i - 1].location {
            locs[i].length = -1;
            continue;
        }
        if locs[i].squashed {
            continue;
        }
        let loc = (locs[i].location - query_loc.max(0)) as usize;
        loop {
            let Ok(mut t) = lexer.next_token() else {
                return;
            };
            if t.kind == parser::TokenKind::Eof {
                return;
            }
            if t.start >= loc {
                if text.as_bytes().get(loc) == Some(&b'-') {
                    // a negative number: the minus and the number
                    match lexer.next_token() {
                        Ok(n) if n.kind != parser::TokenKind::Eof => t = n,
                        _ => return,
                    }
                }
                locs[i].length = (t.end - loc) as i32;
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_locations() {
        assert_eq!(
            strip_locations("A { x: 1, location: 12, list_start: -1, y: B { stmt_location: 3 } }"),
            "A { x: 1, location: , list_start: , y: B { stmt_location:  } }"
        );
    }

    #[test]
    fn constant_lengths() {
        let q = "SELECT 1; SELECT 'ab', -12, 3";
        let mut locs: Vec<LocationLen> = [28, 17, 23, 23]
            .into_iter()
            .map(|l| LocationLen {
                location: l,
                length: -1,
                squashed: false,
                extern_param: false,
            })
            .collect();
        compute_constant_lengths(q, 10, &mut locs);
        let got: Vec<_> = locs.iter().map(|l| (l.location, l.length)).collect();
        assert_eq!(got, [(17, 4), (23, 3), (23, -1), (28, 1)]);
    }
}
