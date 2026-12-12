//! Join pushdown: a join of foreign tables of one server done by the
//! remote server (postgres_fdw.c `postgresGetForeignJoinPaths`,
//! `foreign_join_ok`, `estimate_path_cost_size` of a join; deparse.c
//! `deparseSelectStmtForRel`, `deparseFromExprForRel`,
//! `deparseRangeTblRef`, `deparseLockingClause`).
//!
//! ponytail: no parameterized foreign joins, no EvalPlanQual path.

use super::deparse::{self, Ctx, Expr2Sql, Subq};
use super::{RelOptions, add_transfer, lock_clause, remote_estimate, sort_order};
use ext::fdw::{self, Expr, ForeignTable, Planner};
use ext::hooks::{ExplainState, JoinType};
use ext::{Cx, Oid, Result};
use std::any::Any;
use std::collections::BTreeSet;
use std::rc::Rc;

/// `PgFdwRelationInfo` of a base or join relation the remote server can
/// do (a path's [`fdw::PathState`]).
#[derive(Clone)]
pub(super) struct RelInfo {
    server: Oid,
    /// `fpinfo->user`'s user (0: the current user).
    user: Oid,
    relids: BTreeSet<usize>,
    kind: Kind,
    remote_conds: Vec<Expr>,
    local_conds: Vec<Expr>,
    rows: f64,
    /// The relation's costs before the transfer costs
    /// (`rel_startup_cost`, `rel_total_cost`).
    rel_startup: f64,
    rel_total: f64,
    /// `relation_name`: range table indexes, EXPLAIN puts in the names.
    name: String,
    /// `relation_index`.
    index: usize,
    lower_subquery_rels: BTreeSet<usize>,
    hidden_subquery_rels: BTreeSet<usize>,
    /// The locking clause of each base relation (`deparseLockingClause`).
    locks: Vec<(usize, &'static str)>,
    o: RelOptions,
    /// The rows fetched before the local conditions (`retrieved_rows`).
    retrieved: f64,
    /// A sorted path's ORDER BY: expression, sort operator, NULLS FIRST.
    order: Vec<(Expr, Oid, bool)>,
}

#[derive(Clone)]
enum Kind {
    Base {
        table: Box<ForeignTable>,
    },
    Join {
        jointype: JoinType,
        outer: Rc<RelInfo>,
        inner: Rc<RelInfo>,
        joinclauses: Vec<Expr>,
        outer_sub: bool,
        inner_sub: bool,
    },
}

/// `postgresGetForeignRelSize`'s `fdw_private` of a base relation:
/// `estimate_path_cost_size` before the transfer costs.
pub(super) fn base(
    rel: &fdw::ForeignRel,
    o: &RelOptions,
    remote: Vec<Expr>,
    local: Vec<Expr>,
    p: &fdw::PathCx,
) -> Rc<dyn Any> {
    let startup = p.restrict_cost.startup;
    let run = p.costs.seq_page_cost * p.size.pages
        + (p.costs.cpu_tuple_cost + p.restrict_cost.per_tuple) * p.size.tuples;
    let locks = match lock_clause(rel.lock) {
        "" => Vec::new(),
        l => vec![(rel.rti, l)],
    };
    Rc::new(RelInfo {
        server: rel.table.server.oid,
        user: rel.user,
        relids: BTreeSet::from([rel.rti]),
        kind: Kind::Base {
            table: Box::new(rel.table.clone()),
        },
        remote_conds: remote,
        local_conds: local,
        rows: p.rows,
        rel_startup: startup,
        rel_total: startup + run,
        name: rel.rti.to_string(),
        index: rel.rti,
        lower_subquery_rels: BTreeSet::new(),
        hidden_subquery_rels: BTreeSet::new(),
        locks,
        o: o.clone(),
        retrieved: p.rows,
        order: Vec::new(),
    })
}

/// The base relations of `info` (range table index, table), in order.
fn base_rels(info: &RelInfo, out: &mut Vec<(usize, ForeignTable)>) {
    match &info.kind {
        Kind::Base { table } => out.push((*info.relids.first().unwrap_or(&0), (**table).clone())),
        Kind::Join { outer, inner, .. } => {
            base_rels(outer, out);
            base_rels(inner, out);
        }
    }
}

fn rels_of(info: &RelInfo) -> Vec<(usize, ForeignTable)> {
    let mut rels = Vec::new();
    base_rels(info, &mut rels);
    rels
}

fn jointype_name(jt: JoinType) -> &'static str {
    match jt {
        JoinType::Inner => "INNER",
        JoinType::Left => "LEFT",
        JoinType::Right => "RIGHT",
        JoinType::Full => "FULL",
        _ => "SEMI",
    }
}

fn info_of(p: &fdw::ForeignPath) -> Option<Rc<RelInfo>> {
    Rc::downcast::<RelInfo>(p.state.as_ref()?.0.clone()).ok()
}

fn path_of(info: RelInfo, mut path: fdw::ForeignPath) -> fdw::ForeignPath {
    path.state = Some(fdw::PathState(Rc::new(info)));
    path
}

/// `postgresGetForeignJoinPaths` and `foreign_join_ok`, with
/// `add_paths_with_pathkeys_for_rel`'s sorted paths.
// matches contrib/postgres_fdw/postgres_fdw.c foreign_join_ok
pub(super) fn join_paths(cx: &dyn Cx, j: &fdw::JoinRel) -> Result<Vec<fdw::ForeignPath>> {
    let jt = j.jointype;
    if !matches!(
        jt,
        JoinType::Inner | JoinType::Left | JoinType::Right | JoinType::Full | JoinType::Semi
    ) {
        return Ok(Vec::new());
    }
    let (Some(o), Some(i)) = (info_of(j.outer), info_of(j.inner)) else {
        return Ok(Vec::new());
    };
    if o.server != i.server || !o.local_conds.is_empty() || !i.local_conds.is_empty() {
        return Ok(Vec::new());
    }
    if j.phv_inside {
        return Ok(Vec::new());
    }
    let all: Vec<usize> = o.relids.union(&i.relids).copied().collect();
    // semijoin_target_ok: a semi join deparses as EXISTS, so its target
    // can't read the inner side
    if jt == JoinType::Semi
        && (j.planner.target(&all).iter())
            .flat_map(|e| e.vars())
            .any(|v| i.relids.contains(&v.rti))
    {
        return Ok(Vec::new());
    }
    let mut rels = rels_of(&o);
    base_rels(&i, &mut rels);
    let mut opts = o.o.clone();
    opts.fetch_size = opts.fetch_size.max(i.o.fetch_size);
    let dcx = Ctx {
        rels: &rels,
        ..Ctx::new(cx, &rels[0].1, &opts.extensions)
    };
    let outer_join = matches!(jt, JoinType::Left | JoinType::Right | JoinType::Full);
    let mut joinclauses = Vec::new();
    let mut remote_conds = Vec::new();
    let mut local_conds = Vec::new();
    for (c, pushed) in j.clauses {
        let remote = deparse::is_foreign_expr(&dcx, c);
        if outer_join && !pushed {
            if !remote {
                return Ok(Vec::new());
            }
            joinclauses.push(c.clone());
        } else if remote {
            remote_conds.push(c.clone());
        } else {
            local_conds.push(c.clone());
        }
    }
    let mut lower: BTreeSet<usize> = (o.lower_subquery_rels)
        .union(&i.lower_subquery_rels)
        .copied()
        .collect();
    let mut hidden: BTreeSet<usize> = (o.hidden_subquery_rels)
        .union(&i.hidden_subquery_rels)
        .copied()
        .collect();
    let (mut outer_sub, mut inner_sub) = (false, false);
    match jt {
        JoinType::Inner => {
            remote_conds.extend(i.remote_conds.iter().cloned());
            remote_conds.extend(o.remote_conds.iter().cloned());
        }
        JoinType::Left => {
            if i.hidden_subquery_rels.is_empty() {
                joinclauses.extend(i.remote_conds.iter().cloned());
            }
            if o.hidden_subquery_rels.is_empty() {
                remote_conds.extend(o.remote_conds.iter().cloned());
            }
        }
        JoinType::Right => {
            if o.hidden_subquery_rels.is_empty() {
                joinclauses.extend(o.remote_conds.iter().cloned());
            }
            if i.hidden_subquery_rels.is_empty() {
                remote_conds.extend(i.remote_conds.iter().cloned());
            }
        }
        JoinType::Semi => {
            joinclauses.extend(i.remote_conds.iter().cloned());
            joinclauses.append(&mut remote_conds);
            remote_conds = o.remote_conds.clone();
            hidden.extend(i.relids.iter().copied());
        }
        _ => {
            if !o.remote_conds.is_empty() {
                outer_sub = true;
                lower.extend(o.relids.iter().copied());
            }
            if !i.remote_conds.is_empty() {
                inner_sub = true;
                lower.extend(i.relids.iter().copied());
            }
        }
    }
    if jt == JoinType::Inner {
        joinclauses = std::mem::take(&mut remote_conds);
    } else if outer_join {
        if !o.hidden_subquery_rels.is_empty() {
            outer_sub = true;
            lower.extend(o.relids.iter().copied());
        }
        if !i.hidden_subquery_rels.is_empty() {
            inner_sub = true;
            lower.extend(i.relids.iter().copied());
        }
    }
    // estimate_path_cost_size of a join relation
    let planner = j.planner;
    let cp = &j.costs;
    let local_sel = planner.selectivity(&local_conds);
    let joinclause_sel = planner.selectivity(&joinclauses);
    let rows = j.rows;
    let mut nrows = i.rows * o.rows;
    let retrieved = fdw::clamp_row_est(rows / local_sel).min(nrows);
    // (ponytail: subplans cost nothing here)
    let join_cost = planner.qual_cost(&joinclauses);
    let remote_cost = planner.qual_cost(&remote_conds);
    let local_cost = planner.qual_cost(&local_conds);
    let startup = i.rel_startup
        + o.rel_startup
        + join_cost.startup
        + remote_cost.startup
        + local_cost.startup;
    let mut run = (i.rel_total - i.rel_startup) + (o.rel_total - o.rel_startup);
    run += nrows * join_cost.per_tuple;
    nrows = fdw::clamp_row_est(nrows * joinclause_sel);
    run += nrows * remote_cost.per_tuple;
    run += local_cost.per_tuple * retrieved;
    let total = startup + run;
    let mut path = add_transfer(&opts, cp, retrieved, startup, total);
    // merge_fdw_options
    opts.use_remote_estimate |= i.o.use_remote_estimate;
    let mut locks = o.locks.clone();
    locks.extend(i.locks.iter().copied());
    let mut info = RelInfo {
        server: o.server,
        // (the planner joins only sides read as the same user, or one as
        // the current user explicitly)
        user: if o.user != 0 { o.user } else { i.user },
        relids: all.iter().copied().collect(),
        name: format!("({}) {} JOIN ({})", o.name, jointype_name(jt), i.name),
        kind: Kind::Join {
            jointype: jt,
            outer: o.clone(),
            inner: i.clone(),
            joinclauses,
            outer_sub,
            inner_sub,
        },
        remote_conds,
        local_conds,
        rows,
        rel_startup: startup,
        rel_total: total,
        index: j.alias_index,
        lower_subquery_rels: lower,
        hidden_subquery_rels: hidden,
        locks,
        o: opts,
        retrieved,
        order: Vec::new(),
    };
    // use_remote_estimate: the remote server's EXPLAIN of the join
    if info.o.use_remote_estimate {
        let sql = select_sql(cx, &info, planner, None).sql;
        let Some(r) = remote_estimate(cx, planner, &rels[0].1, info.user, &sql)? else {
            return Ok(Vec::new());
        };
        let startup = r.startup + local_cost.startup;
        let total = r.total + local_cost.per_tuple * r.rows;
        (info.rel_startup, info.rel_total, info.retrieved) = (startup, total, r.rows);
        path = add_transfer(&info.o, cp, r.rows, startup, total);
        path.rows = Some(fdw::clamp_row_est(r.rows * local_sel));
        path.width = Some(r.width);
    }
    let mut out = Vec::new();
    for keys in j.useful_pathkeys {
        if let Some(p) = sorted_join(cx, j, &info, keys, &rels)? {
            out.push(p);
        }
    }
    out.insert(0, path_of(info, path));
    Ok(out)
}

/// `add_paths_with_pathkeys_for_rel` of a join relation: its path sorted
/// on `keys` (`estimate_path_cost_size` with pathkeys).
fn sorted_join(
    cx: &dyn Cx,
    j: &fdw::JoinRel,
    info: &RelInfo,
    keys: &[fdw::PathKey],
    rels: &[(usize, ForeignTable)],
) -> Result<Option<fdw::ForeignPath>> {
    let dcx = Ctx {
        rels,
        ..Ctx::new(cx, &rels[0].1, &info.o.extensions)
    };
    // is_foreign_pathkey: a shippable member outside the semi joins'
    // inner sides (find_em_for_rel), a built-in sort operator
    let hidden: Vec<usize> = info.hidden_subquery_rels.iter().copied().collect();
    let Some(order) = sort_order(&dcx, keys, &hidden) else {
        return Ok(None);
    };
    let mut sorted = info.clone();
    sorted.order = order;
    let mut path = match info.o.use_remote_estimate {
        true => {
            let sql = select_sql(cx, &sorted, j.planner, None).sql;
            let Some(r) = remote_estimate(cx, j.planner, &rels[0].1, info.user, &sql)? else {
                return Ok(None);
            };
            let local = j.planner.qual_cost(&info.local_conds);
            let mut p = add_transfer(
                &info.o,
                &j.costs,
                r.rows,
                r.startup + local.startup,
                r.total + local.per_tuple * r.rows,
            );
            let sel = j.planner.selectivity(&info.local_conds);
            p.rows = Some(fdw::clamp_row_est(r.rows * sel));
            p.width = Some(r.width);
            p
        }
        false => {
            let m = super::SORT_MULTIPLIER;
            let startup = info.rel_startup * m;
            let total = startup + (info.rel_total - info.rel_startup) * m;
            add_transfer(&info.o, &j.costs, info.retrieved, startup, total)
        }
    };
    path.pathkeys = keys.to_vec();
    Ok(Some(path_of(sorted, path)))
}

/// What deparsing a statement collects: parameters and their `$n` marks.
struct Out<'p> {
    cx: &'p dyn Cx,
    exts: &'p [Oid],
    /// `None`: placeholders for the parameters (an EXPLAIN's).
    params: Option<&'p mut Vec<Expr>>,
    marks: Vec<(usize, usize)>,
    planner: &'p dyn Planner,
}

impl Out<'_> {
    fn target(&self, s: &BTreeSet<usize>) -> Vec<Expr> {
        self.planner.target(&s.iter().copied().collect::<Vec<_>>())
    }

    /// The subqueries visible in `info`'s FROM clause, outermost first.
    fn subqs(&self, info: &RelInfo, out: &mut Vec<Subq>) {
        if let Kind::Join {
            outer,
            inner,
            outer_sub,
            inner_sub,
            ..
        } = &info.kind
        {
            for (r, sub) in [(outer, *outer_sub), (inner, *inner_sub)] {
                if sub {
                    out.push(Subq {
                        relids: r.relids.iter().copied().collect(),
                        index: r.index,
                        cols: (self.target(&r.relids).iter())
                            .filter_map(|e| match e {
                                Expr::Var(v) => Some((v.rti, v.attno)),
                                _ => None,
                            })
                            .collect(),
                    });
                } else {
                    self.subqs(r, out);
                }
            }
        }
    }

    /// Deparse `exprs` (ANDed or a comma list) in `info`'s context.
    fn exprs(&mut self, buf: &mut String, info: &RelInfo, exprs: &[Expr], conds: bool) {
        let rels = rels_of(info);
        let single = rels.len() == 1;
        let mut subqs = Vec::new();
        self.subqs(info, &mut subqs);
        let dcx = Ctx {
            rels: if single { &[] } else { &rels },
            subqs: &subqs,
            ..Ctx::new(self.cx, &rels[0].1, self.exts)
        };
        let mut d = Expr2Sql::new(&dcx, std::mem::take(buf), self.params.as_deref_mut());
        d.marks = std::mem::take(&mut self.marks);
        if conds {
            d.conditions(exprs);
        } else {
            for (k, e) in exprs.iter().enumerate() {
                if k > 0 {
                    d.buf.push_str(", ");
                }
                d.expr(e);
            }
            if exprs.is_empty() {
                d.buf.push_str("NULL");
            }
        }
        *buf = d.buf;
        self.marks = d.marks;
    }

    /// `deparseSelectStmtForRel` of a join or base relation, `tlist` its
    /// target list.
    fn select(&mut self, buf: &mut String, info: &RelInfo, tlist: &[Expr]) {
        buf.push_str("SELECT ");
        self.exprs(buf, info, tlist, false);
        buf.push_str(" FROM ");
        let mut additional = Vec::new();
        self.from(buf, info, info.relids.len() > 1, &mut additional, None);
        if !info.remote_conds.is_empty() || !additional.is_empty() {
            buf.push_str(" WHERE ");
            self.exprs(buf, info, &info.remote_conds, true);
            for (k, c) in additional.iter().enumerate() {
                if k > 0 || !info.remote_conds.is_empty() {
                    buf.push_str(" AND ");
                }
                buf.push_str(c);
            }
        }
    }

    /// `deparseFromExprForRel`; `ig`: the target of a direct UPDATE or
    /// DELETE (`ignore_rel`), left out with its join conditions.
    fn from(
        &mut self,
        buf: &mut String,
        info: &RelInfo,
        alias: bool,
        additional: &mut Vec<String>,
        mut ig: Option<&mut Ignore>,
    ) {
        let (jointype, outer, inner, joinclauses, outer_sub, inner_sub) = match &info.kind {
            Kind::Base { table } => {
                buf.push_str(&deparse::relation(table));
                if alias {
                    buf.push_str(&format!(" r{}", info.relids.first().unwrap_or(&0)));
                }
                return;
            }
            Kind::Join {
                jointype,
                outer,
                inner,
                joinclauses,
                outer_sub,
                inner_sub,
            } => (*jointype, outer, inner, joinclauses, *outer_sub, *inner_sub),
        };
        let mut clauses: &[Expr] = joinclauses;
        let (mut o_target, mut i_target) = (false, false);
        if let Some(g) = ig.as_deref_mut()
            && info.relids.contains(&g.rti)
        {
            // the target's inner joins' conditions go to the WHERE clause;
            // an outer join's non-nullable side it may be in (it can be
            // swapped with the inner join below)
            let is = |r: &RelInfo| matches!(r.kind, Kind::Base { .. }) && r.relids.contains(&g.rti);
            o_target = is(outer);
            i_target = is(inner);
            let in_outer = outer.relids.contains(&g.rti);
            match jointype {
                JoinType::Inner => {
                    g.conds.extend(clauses.iter().cloned());
                    clauses = &[];
                }
                JoinType::Left | JoinType::Semi if in_outer && !o_target => {}
                JoinType::Right if !in_outer && !i_target => {}
                _ => g.ok = false,
            }
        }
        let mut add_o = Vec::new();
        let mut add_i = Vec::new();
        let mut o_sql = String::new();
        if !o_target {
            self.range_tbl_ref(&mut o_sql, outer, outer_sub, &mut add_o, ig.as_deref_mut());
            if i_target {
                buf.push_str(&o_sql);
                additional.append(&mut add_o);
                return;
            }
        }
        let mut i_sql = String::new();
        self.range_tbl_ref(&mut i_sql, inner, inner_sub, &mut add_i, ig);
        if o_target {
            buf.push_str(&i_sql);
            additional.append(&mut add_i);
            return;
        }
        if jointype == JoinType::Semi {
            let mut s = format!("EXISTS (SELECT NULL FROM {i_sql}");
            if !clauses.is_empty() || !add_i.is_empty() {
                s.push_str(" WHERE ");
                self.exprs(&mut s, info, clauses, true);
                for (k, c) in add_i.drain(..).enumerate() {
                    if k > 0 || !clauses.is_empty() {
                        s.push_str(" AND ");
                    }
                    s.push_str(&c);
                }
            }
            s.push(')');
            additional.push(s);
            buf.push_str(&o_sql);
        } else {
            buf.push_str(&format!(
                "({o_sql} {} JOIN {i_sql} ON ",
                jointype_name(jointype)
            ));
            if clauses.is_empty() {
                buf.push_str("(TRUE)");
            } else {
                buf.push('(');
                self.exprs(buf, info, clauses, true);
                buf.push(')');
            }
            buf.push(')');
        }
        additional.append(&mut add_o);
        additional.append(&mut add_i);
    }

    /// `deparseRangeTblRef`.
    fn range_tbl_ref(
        &mut self,
        buf: &mut String,
        info: &RelInfo,
        sub: bool,
        add: &mut Vec<String>,
        ig: Option<&mut Ignore>,
    ) {
        if !sub {
            return self.from(buf, info, true, add, ig);
        }
        if let Some(g) = ig
            && info.relids.contains(&g.rti)
        {
            g.ok = false;
        }
        let cols = self.target(&info.relids);
        buf.push('(');
        self.select(buf, info, &cols);
        buf.push(')');
        buf.push_str(&format!(" s{}", info.index));
        if !cols.is_empty() {
            let names: Vec<String> = (1..=cols.len()).map(|k| format!("c{k}")).collect();
            buf.push_str(&format!("({})", names.join(", ")));
        }
    }
}

/// The target of a direct UPDATE or DELETE over a join, as
/// `deparseFromExprForRel` leaves it out: its range table index, the join
/// conditions it moves to the WHERE clause (`ignore_conds`), and whether
/// the join can be deparsed so (the target only inner-joined, not in a
/// subquery).
struct Ignore {
    rti: usize,
    conds: Vec<Expr>,
    ok: bool,
}

/// `deparseDirectUpdateSql`/`deparseDirectDeleteSql`'s FROM (USING) list
/// and WHERE clause of a direct modify of `rti` over join `info`; `None`
/// if it can't be done so. ponytail: not with `$n` parameters.
fn direct_from_where(
    cx: &dyn Cx,
    info: &RelInfo,
    planner: &dyn Planner,
    rti: usize,
) -> Option<(String, String)> {
    let mut params = Vec::new();
    let mut out = Out {
        cx,
        exts: &info.o.extensions,
        params: Some(&mut params),
        marks: Vec::new(),
        planner,
    };
    let mut g = Ignore {
        rti,
        conds: Vec::new(),
        ok: true,
    };
    let mut from = String::new();
    let mut additional = Vec::new();
    out.from(&mut from, info, true, &mut additional, Some(&mut g));
    if !g.ok {
        return None;
    }
    let mut conds = info.remote_conds.clone();
    conds.extend(g.conds);
    let mut wh = String::new();
    if !conds.is_empty() || !additional.is_empty() {
        wh.push_str(" WHERE ");
        out.exprs(&mut wh, info, &conds, true);
        for (k, c) in additional.iter().enumerate() {
            if k > 0 || !conds.is_empty() {
                wh.push_str(" AND ");
            }
            wh.push_str(c);
        }
    }
    params.is_empty().then_some((from, wh))
}

/// `postgresGetForeignPlan` of a join relation: `fdw_private` is (SQL,
/// retrieved attnums (none), fetch_size, "", `$n` marks, relations, the
/// output columns' types, the locking clause's length, subqueries), then
/// for a direct modify of the join's UPDATE/DELETE target: its range
/// table index, FROM list and WHERE clause ([`direct_from_where`]).
pub(super) fn plan(cx: &dyn Cx, info: &RelInfo, planner: &dyn Planner) -> fdw::RelPlan {
    let mut params = Vec::new();
    let d = select_sql(cx, info, planner, Some(&mut params));
    let types: Vec<String> = (d.tlist.iter())
        .map(|e| format!("{}:{}", e.typ(), e.typmod()))
        .collect();
    let mut private = vec![
        d.sql,
        String::new(),
        info.o.fetch_size.to_string(),
        String::new(),
        super::marks_text(&d.marks),
        info.name.clone(),
        types.join(","),
        d.lock_len.to_string(),
        encode_subqs(&d.subqs),
    ];
    // the target of an UPDATE or DELETE (locked FOR UPDATE): what a direct
    // modify over this join sends (`postgresPlanDirectModify`)
    let target = (info.locks.iter()).find(|l| l.1 == lock_clause(fdw::RowLock::Update));
    if let Some(&(rti, _)) = target.filter(|_| info.relids.len() > 1 && params.is_empty())
        && let Some((from, wh)) = direct_from_where(cx, info, planner, rti)
    {
        private.extend([rti.to_string(), from, wh]);
    }
    fdw::RelPlan {
        local_quals: info.local_conds.clone(),
        private,
        exprs: params,
        tlist: d.tlist,
    }
}

/// A join's remote query ([`select_sql`]).
struct Deparsed {
    sql: String,
    /// The locking clause's length (at the end of `sql`).
    lock_len: usize,
    /// Where each `$n` in `sql` is: (byte offset, n).
    marks: Vec<(usize, usize)>,
    subqs: Vec<Subq>,
    /// What it returns (`fdw_scan_tlist`).
    tlist: Vec<Expr>,
}

/// `deparseSelectStmtForRel` of a join relation, its locking clause
/// included; `params`: `None` for placeholders (a remote EXPLAIN's).
fn select_sql(
    cx: &dyn Cx,
    info: &RelInfo,
    planner: &dyn Planner,
    params: Option<&mut Vec<Expr>>,
) -> Deparsed {
    let mut out = Out {
        cx,
        exts: &info.o.extensions,
        params,
        marks: Vec::new(),
        planner,
    };
    // build_tlist_to_deparse: the columns returned, then the ones the
    // local conditions read
    let mut tlist = out.target(&info.relids);
    for v in info.local_conds.iter().flat_map(|c| c.vars()) {
        let e = Expr::Var(v.clone());
        if v.levelsup == 0 && !tlist.contains(&e) {
            tlist.push(e);
        }
    }
    let mut sql = String::new();
    out.select(&mut sql, info, &tlist);
    // appendOrderByClause
    for (k, (e, sortop, nulls_first)) in info.order.iter().enumerate() {
        sql.push_str(if k == 0 { " ORDER BY " } else { ", " });
        out.exprs(&mut sql, info, std::slice::from_ref(e), false);
        let rels = rels_of(info);
        let dcx = Ctx::new(cx, &rels[0].1, &[]);
        let mut d = Expr2Sql::new(&dcx, std::mem::take(&mut sql), None);
        d.order_suffix(*sortop, e.typ(), *nulls_first);
        sql = d.buf;
    }
    // deparseLockingClause
    let lock_at = sql.len();
    let multiple = info.relids.len() > 1;
    for &(rti, lock) in &info.locks {
        if info.lower_subquery_rels.contains(&rti) {
            continue;
        }
        sql.push_str(lock);
        if multiple {
            sql.push_str(&format!(" OF r{rti}"));
        }
    }
    let mut subqs = Vec::new();
    out.subqs(info, &mut subqs);
    Deparsed {
        lock_len: sql.len() - lock_at,
        sql,
        marks: out.marks,
        subqs,
        tlist,
    }
}

/// `fdw_private`'s form of the join's subqueries: `index/rti.attno,...`
/// each, `;` between.
fn encode_subqs(subqs: &[Subq]) -> String {
    let one = |s: &Subq| {
        let cols: Vec<String> = s.cols.iter().map(|(r, a)| format!("{r}.{a}")).collect();
        format!("{}/{}", s.index, cols.join(","))
    };
    subqs.iter().map(one).collect::<Vec<_>>().join(";")
}

/// [`encode_subqs`] undone.
pub(super) fn decode_subqs(s: &str) -> Vec<Subq> {
    (s.split(';').filter(|s| !s.is_empty()))
        .filter_map(|s| {
            let (index, cols) = s.split_once('/')?;
            let cols: Vec<(usize, i16)> = (cols.split(',').filter(|c| !c.is_empty()))
                .filter_map(|c| {
                    let (r, a) = c.split_once('.')?;
                    Some((r.parse().ok()?, a.parse().ok()?))
                })
                .collect();
            let mut relids: Vec<usize> = cols.iter().map(|c| c.0).collect();
            relids.dedup();
            Some(Subq {
                relids,
                index: index.parse().ok()?,
                cols,
            })
        })
        .collect()
}

/// `postgresExplainForeignScan`'s `Relations`: the range table indexes in
/// `raw` replaced by the relations' names.
pub(super) fn relations(cx: &dyn Cx, raw: &str, es: &dyn ExplainState) -> String {
    let mut out = String::new();
    let mut chars = raw.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if !c.is_ascii_digit() {
            out.push(c);
            continue;
        }
        let mut end = at + 1;
        while let Some(&(k, d)) = chars.peek() {
            if !d.is_ascii_digit() {
                break;
            }
            end = k + 1;
            chars.next();
        }
        let rti: usize = raw[at..end].parse().unwrap_or(0);
        let (relid, refname) = es.rte(rti).unwrap_or_default();
        let (nsp, relname) = cx
            .foreign_table(relid)
            .map_or_else(|_| (String::new(), String::new()), |t| (t.schema, t.name));
        if es.verbose() {
            out.push_str(&format!(
                "{}.{}",
                deparse::quote_ident(&nsp),
                deparse::quote_ident(&relname)
            ));
        } else {
            out.push_str(&deparse::quote_ident(&relname));
        }
        if refname != relname {
            out.push_str(&format!(" {}", deparse::quote_ident(&refname)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subqs_round_trip() {
        let s = vec![Subq {
            relids: vec![1, 2],
            index: 4,
            cols: vec![(1, 1), (2, 3)],
        }];
        let back = decode_subqs(&encode_subqs(&s));
        assert_eq!(back.len(), 1);
        assert_eq!((back[0].index, &back[0].cols), (4, &s[0].cols));
        assert_eq!(back[0].relids, vec![1, 2]);
    }
}
