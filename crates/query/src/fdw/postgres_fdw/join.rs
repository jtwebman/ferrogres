//! Join pushdown: a join of foreign tables of one server done by the
//! remote server (postgres_fdw.c `postgresGetForeignJoinPaths`,
//! `foreign_join_ok`, `estimate_path_cost_size` of a join; deparse.c
//! `deparseSelectStmtForRel`, `deparseFromExprForRel`,
//! `deparseRangeTblRef`, `deparseLockingClause`).
//!
//! ponytail: no parameterized foreign joins, no EvalPlanQual path, the
//! remote estimates (`use_remote_estimate`) are not asked for.

use super::RelOptions;
use super::deparse::{self, Ctx, Expr2Sql, Subq};
use crate::fdw::{BaseRel, ForeignPath, JoinRel, RelPrivate};
use crate::nodes::Expr;
use crate::plan::cost::clamp_row_est;
use catalog::CatalogSnapshot;
use parser::ast::JoinType;
use std::collections::BTreeSet;
use std::rc::Rc;
use storage::Oid;

/// `PgFdwRelationInfo` of a base or join relation the remote server can
/// do.
#[derive(Clone)]
pub(super) struct RelInfo {
    server: Oid,
    relids: BTreeSet<usize>,
    kind: Kind,
    remote_conds: Vec<Expr>,
    pub(super) local_conds: Vec<Expr>,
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
        relid: Oid,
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

/// `postgresGetForeignRelSize`'s `fdw_private` of a base relation.
pub(super) fn base(b: &BaseRel) -> RelPrivate {
    let rel = &b.rel;
    let cat = rel.cat;
    let size = crate::fdw::FdwRoutine::get_rel_size(&super::PostgresFdw, rel);
    let cp = b.cp;
    // estimate_path_cost_size of a base relation
    let startup = b.restrict.startup;
    let run =
        cp.seq_page_cost * size.pages + (cp.cpu_tuple_cost + b.restrict.per_tuple) * size.tuples;
    // (the scan's own locking clause: deparseLockingClause)
    let sql = b.scan.private.first().map_or("", |s| s.as_str());
    let locks = match [" FOR UPDATE", " FOR SHARE"]
        .into_iter()
        .find(|l| sql.ends_with(l))
    {
        Some(l) => vec![(b.rti, l)],
        None => Vec::new(),
    };
    Rc::new(RelInfo {
        server: cat.foreign_table(rel.relid).map_or(0, |f| f.ftserver),
        relids: BTreeSet::from([b.rti]),
        kind: Kind::Base { relid: rel.relid },
        remote_conds: b.remote.to_vec(),
        local_conds: b.local.to_vec(),
        rows: b.rows,
        rel_startup: startup,
        rel_total: startup + run,
        name: b.rti.to_string(),
        index: b.rti,
        lower_subquery_rels: BTreeSet::new(),
        hidden_subquery_rels: BTreeSet::new(),
        locks,
        o: super::rel_options(cat, rel.relid),
        retrieved: b.rows,
        order: Vec::new(),
    })
}

/// The base relations of `info` (range table index, table), in order.
fn base_rels(info: &RelInfo, out: &mut Vec<(usize, Oid)>) {
    match &info.kind {
        Kind::Base { relid } => out.push((*info.relids.first().unwrap_or(&0), *relid)),
        Kind::Join { outer, inner, .. } => {
            base_rels(outer, out);
            base_rels(inner, out);
        }
    }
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

/// `postgresGetForeignJoinPaths` and `foreign_join_ok`.
// matches contrib/postgres_fdw/postgres_fdw.c foreign_join_ok
pub(super) fn join_paths(j: &JoinRel) -> Option<(RelPrivate, ForeignPath)> {
    let jt = j.jointype;
    if !matches!(
        jt,
        JoinType::Inner | JoinType::Left | JoinType::Right | JoinType::Full | JoinType::Semi
    ) {
        return None;
    }
    let o: &RelInfo = j.outer.downcast_ref()?;
    let i: &RelInfo = j.inner.downcast_ref()?;
    if o.server != i.server || !o.local_conds.is_empty() || !i.local_conds.is_empty() {
        return None;
    }
    if j.phv_inside {
        return None;
    }
    // semijoin_target_ok: a semi join deparses as EXISTS, so its target
    // can't read the inner side
    if jt == JoinType::Semi {
        let all: BTreeSet<usize> = o.relids.union(&i.relids).copied().collect();
        let target = (j.target)(&all);
        if target
            .iter()
            .flat_map(|e| e.vars())
            .any(|v| i.relids.contains(&v.varno))
        {
            return None;
        }
    }
    let mut rels = Vec::new();
    base_rels(o, &mut rels);
    base_rels(i, &mut rels);
    let mut opts = o.o.clone();
    opts.fetch_size = opts.fetch_size.max(i.o.fetch_size);
    let cx = Ctx {
        cat: j.cat,
        xact: None,
        relid: 0,
        exts: &opts.extensions,
        qualify: 0,
        rels: &rels,
        subqs: &[],
        upper: false,
    };
    let outer_join = matches!(jt, JoinType::Left | JoinType::Right | JoinType::Full);
    let mut joinclauses = Vec::new();
    let mut remote_conds = Vec::new();
    let mut local_conds = Vec::new();
    for &(c, pushed) in &j.restrict {
        let remote = deparse::is_foreign_expr(&cx, c);
        if outer_join && !pushed {
            if !remote {
                return None;
            }
            joinclauses.push(c.clone());
        } else if remote {
            remote_conds.push(c.clone());
        } else {
            local_conds.push(c.clone());
        }
    }
    let mut lower: BTreeSet<usize> = o
        .lower_subquery_rels
        .union(&i.lower_subquery_rels)
        .copied()
        .collect();
    let mut hidden: BTreeSet<usize> = o
        .hidden_subquery_rels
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
    let est = j.est;
    let cp = j.cp;
    let local_sel = est.selectivity(&local_conds.iter().collect::<Vec<_>>(), j.lvl);
    let joinclause_sel = est.selectivity(&joinclauses.iter().collect::<Vec<_>>(), j.lvl);
    let rows = j.rows;
    let mut nrows = i.rows * o.rows;
    let retrieved = clamp_row_est(rows / local_sel).min(nrows);
    // (ponytail: subplans cost nothing here)
    let qc = |l: &[Expr]| cp.qual_cost(j.cat, l, &|_| Default::default());
    let (join_cost, remote_cost) = (qc(&joinclauses), qc(&remote_conds));
    let local_cost = qc(&local_conds);
    let startup = i.rel_startup
        + o.rel_startup
        + join_cost.startup
        + remote_cost.startup
        + local_cost.startup;
    let mut run = (i.rel_total - i.rel_startup) + (o.rel_total - o.rel_startup);
    run += nrows * join_cost.per_tuple;
    nrows = clamp_row_est(nrows * joinclause_sel);
    run += nrows * remote_cost.per_tuple;
    run += local_cost.per_tuple * retrieved;
    let total = startup + run;
    let mut path = super::add_transfer(&opts, cp, retrieved, startup, total);
    // merge_fdw_options
    opts.use_remote_estimate |= i.o.use_remote_estimate;
    let mut locks = o.locks.clone();
    locks.extend(i.locks.iter().copied());
    let mut info = RelInfo {
        server: o.server,
        relids: o.relids.union(&i.relids).copied().collect(),
        name: format!("({}) {} JOIN ({})", o.name, jointype_name(jt), i.name),
        kind: Kind::Join {
            jointype: jt,
            outer: Rc::downcast(j.outer.clone()).ok()?,
            inner: Rc::downcast(j.inner.clone()).ok()?,
            joinclauses,
            outer_sub,
            inner_sub,
        },
        remote_conds,
        local_conds,
        rows,
        rel_startup: startup,
        rel_total: total,
        index: j.index,
        lower_subquery_rels: lower,
        hidden_subquery_rels: hidden,
        locks,
        o: opts,
        retrieved,
        order: Vec::new(),
    };
    // use_remote_estimate: the remote server's EXPLAIN of the join
    if let Some(pcx) = (j.est.fdw.as_deref()).filter(|_| info.o.use_remote_estimate) {
        let sql = select_sql(j.cat, &info, j.target, None).sql;
        let r = super::remote_estimate(pcx, rels[0].1, &sql)?;
        let startup = r.startup + local_cost.startup;
        let total = r.total + local_cost.per_tuple * r.rows;
        (info.rel_startup, info.rel_total, info.retrieved) = (startup, total, r.rows);
        path = super::add_transfer(&info.o, cp, r.rows, startup, total);
        path.rows = Some((clamp_row_est(r.rows * local_sel), r.width));
    }
    Some((Rc::new(info), path))
}

/// `add_paths_with_pathkeys_for_rel` of a join relation: its path sorted
/// on `keys` (`estimate_path_cost_size` with pathkeys).
pub(super) fn sorted_join(
    j: &JoinRel,
    private: &RelPrivate,
    keys: &[(Vec<&Expr>, Oid, bool)],
) -> Option<(RelPrivate, ForeignPath)> {
    let info: &RelInfo = private.downcast_ref()?;
    let mut rels = Vec::new();
    base_rels(info, &mut rels);
    let cx = Ctx {
        cat: j.cat,
        xact: None,
        relid: 0,
        exts: &info.o.extensions,
        qualify: 0,
        rels: &rels,
        subqs: &[],
        upper: false,
    };
    // is_foreign_pathkey: a shippable member outside the semi joins'
    // inner sides (find_em_for_rel), a built-in sort operator
    let mut sorted = info.clone();
    for (ems, sortop, nulls_first) in keys {
        let em = ems.iter().find(|e| {
            (e.vars().iter()).all(|v| !info.hidden_subquery_rels.contains(&v.varno))
                && deparse::is_foreign_expr(&cx, e)
        })?;
        if *sortop >= 10000 {
            return None;
        }
        sorted.order.push(((*em).clone(), *sortop, *nulls_first));
    }
    let path = match j.est.fdw.as_deref().filter(|_| info.o.use_remote_estimate) {
        Some(pcx) => {
            let sql = select_sql(j.cat, &sorted, j.target, None).sql;
            let r = super::remote_estimate(pcx, rels[0].1, &sql)?;
            let local =
                j.cp.qual_cost(j.cat, &info.local_conds, &|_| Default::default());
            let mut p = super::add_transfer(
                &info.o,
                j.cp,
                r.rows,
                r.startup + local.startup,
                r.total + local.per_tuple * r.rows,
            );
            let sel = (j.est).selectivity(&info.local_conds.iter().collect::<Vec<_>>(), j.lvl);
            p.rows = Some((clamp_row_est(r.rows * sel), r.width));
            p
        }
        None => {
            let m = super::upper::SORT_MULTIPLIER;
            let startup = info.rel_startup * m;
            let total = startup + (info.rel_total - info.rel_startup) * m;
            super::add_transfer(&info.o, j.cp, info.retrieved, startup, total)
        }
    };
    Some((Rc::new(sorted), path))
}

/// What deparsing a statement collects: parameters and their `$n` marks.
struct Out<'p> {
    cat: &'p CatalogSnapshot,
    exts: &'p [Oid],
    /// `None`: placeholders for the parameters (an EXPLAIN's).
    params: Option<&'p mut Vec<Expr>>,
    marks: Vec<(usize, usize)>,
    target: &'p dyn Fn(&BTreeSet<usize>) -> Vec<Expr>,
}

impl Out<'_> {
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
                        cols: (self.target)(&r.relids)
                            .iter()
                            .filter_map(|e| match e {
                                Expr::Var(v) => Some((v.varno, v.varattno)),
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
        let mut rels = Vec::new();
        base_rels(info, &mut rels);
        let single = rels.len() == 1;
        let mut subqs = Vec::new();
        self.subqs(info, &mut subqs);
        let cx = Ctx {
            cat: self.cat,
            xact: None,
            relid: rels.first().map_or(0, |r| r.1),
            exts: self.exts,
            qualify: 0,
            rels: if single { &[] } else { &rels },
            subqs: &subqs,
            upper: false,
        };
        let mut d = Expr2Sql {
            cx: &cx,
            buf: std::mem::take(buf),
            params: self.params.as_deref_mut(),
            marks: std::mem::take(&mut self.marks),
        };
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

    /// `deparseSelectStmtForRel` of a join or base relation (`tlist`: its
    /// explicit target list; `None`: a subquery's, its relation's
    /// columns).
    fn select(&mut self, buf: &mut String, info: &RelInfo, tlist: &[Expr]) {
        buf.push_str("SELECT ");
        self.exprs(buf, info, tlist, false);
        buf.push_str(" FROM ");
        let mut additional = Vec::new();
        self.from(buf, info, info.relids.len() > 1, &mut additional);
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

    /// `deparseFromExprForRel`.
    fn from(
        &mut self,
        buf: &mut String,
        info: &RelInfo,
        alias: bool,
        additional: &mut Vec<String>,
    ) {
        let Kind::Join {
            jointype,
            outer,
            inner,
            joinclauses,
            outer_sub,
            inner_sub,
        } = &info.kind
        else {
            let Kind::Base { relid } = info.kind else {
                unreachable!()
            };
            buf.push_str(&deparse::relation(self.cat, relid));
            if alias {
                buf.push_str(&format!(" r{}", info.relids.first().unwrap_or(&0)));
            }
            return;
        };
        let mut add_o = Vec::new();
        let mut add_i = Vec::new();
        let mut o_sql = String::new();
        self.range_tbl_ref(&mut o_sql, outer, *outer_sub, &mut add_o);
        let mut i_sql = String::new();
        self.range_tbl_ref(&mut i_sql, inner, *inner_sub, &mut add_i);
        if *jointype == JoinType::Semi {
            let mut s = format!("EXISTS (SELECT NULL FROM {i_sql}");
            if !joinclauses.is_empty() || !add_i.is_empty() {
                s.push_str(" WHERE ");
                self.exprs(&mut s, info, joinclauses, true);
                for (k, c) in add_i.drain(..).enumerate() {
                    if k > 0 || !joinclauses.is_empty() {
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
                jointype_name(*jointype)
            ));
            if joinclauses.is_empty() {
                buf.push_str("(TRUE)");
            } else {
                buf.push('(');
                self.exprs(buf, info, joinclauses, true);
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
    ) {
        if !sub {
            return self.from(buf, info, true, add);
        }
        let cols = (self.target)(&info.relids);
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

/// `postgresGetForeignPlan` of a join relation: `fdw_private` is (SQL,
/// retrieved attnums (none), fetch_size, "", `$n` marks, relations, the
/// output columns' types).
pub(super) fn plan(
    cat: &CatalogSnapshot,
    private: &RelPrivate,
    target: &dyn Fn(&BTreeSet<usize>) -> Vec<Expr>,
) -> (Vec<Expr>, Vec<String>, Vec<Expr>) {
    let info: &RelInfo = private.downcast_ref().expect("postgres_fdw join");
    let mut params = Vec::new();
    let d = select_sql(cat, info, target, Some(&mut params));
    let marks: Vec<String> = (d.marks.iter()).map(|(o, n)| format!("{o}:{n}")).collect();
    let types: Vec<String> = (d.tlist.iter())
        .map(|e| format!("{}:{}", e.typ(), e.typmod()))
        .collect();
    let private = vec![
        d.sql,
        String::new(),
        info.o.fetch_size.to_string(),
        String::new(),
        marks.join(","),
        info.name.clone(),
        types.join(","),
        d.lock_len.to_string(),
        encode_subqs(&d.subqs),
    ];
    (info.local_conds.clone(), private, params)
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
    cat: &CatalogSnapshot,
    info: &RelInfo,
    target: &dyn Fn(&BTreeSet<usize>) -> Vec<Expr>,
    params: Option<&mut Vec<Expr>>,
) -> Deparsed {
    // build_tlist_to_deparse: the columns returned, then the ones the
    // local conditions read
    let mut tlist = target(&info.relids);
    for c in &info.local_conds {
        for v in c.vars() {
            let e = Expr::Var(v.clone());
            if v.varlevelsup == 0 && !tlist.contains(&e) {
                tlist.push(e);
            }
        }
    }
    let mut out = Out {
        cat,
        exts: &info.o.extensions,
        params,
        marks: Vec::new(),
        target,
    };
    let mut sql = String::new();
    out.select(&mut sql, info, &tlist);
    // appendOrderByClause
    for (k, (e, sortop, nulls_first)) in info.order.iter().enumerate() {
        sql.push_str(if k == 0 { " ORDER BY " } else { ", " });
        out.exprs(&mut sql, info, std::slice::from_ref(e), false);
        let cx = Ctx {
            cat,
            xact: None,
            relid: 0,
            exts: &[],
            qualify: 0,
            rels: &[],
            subqs: &[],
            upper: false,
        };
        let mut d = Expr2Sql {
            cx: &cx,
            buf: std::mem::take(&mut sql),
            params: None,
            marks: Vec::new(),
        };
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
pub(super) fn relations(
    cat: &CatalogSnapshot,
    raw: &str,
    verbose: bool,
    names: &dyn Fn(usize) -> (Oid, String),
) -> String {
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
        let (relid, refname) = names(rti);
        let rel = cat.rel(relid);
        let relname = rel.map_or("", |r| r.relname.as_str());
        if verbose {
            let nsp = rel
                .and_then(|r| cat.namespace(r.relnamespace))
                .map_or("", |n| n.nspname.as_str());
            out.push_str(&format!(
                "{}.{}",
                deparse::quote_ident(nsp),
                deparse::quote_ident(relname)
            ));
        } else {
            out.push_str(&deparse::quote_ident(relname));
        }
        if refname != relname {
            out.push_str(&format!(" {}", deparse::quote_ident(&refname)));
        }
    }
    out
}
