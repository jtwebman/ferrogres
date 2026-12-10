//! Outer-join-aware Vars (PG16+ `varnullingrels` / `phnullingrels`).
//!
//! Design: every [`Var`] carries [`NullingRels`], the range table indexes
//! of the outer joins (their JOIN entries' `rtindex`, upstream's `ojrelid`)
//! that can null the value at the place the Var is read. A PlaceHolderVar
//! is a Var of attno >= [`PHV_ATTNO`] here, so its field is
//! `phnullingrels`; the [`PlaceHolder`] expression's own Vars carry the
//! nulling at its evaluation point. Grouping sets add the GROUP entry's
//! rtindex to the grouping columns they null (parse_agg.c
//! `buildGroupedVar`).
//!
//! Set by the analyzer exactly like parse_relation.c
//! `markNullableIfNeeded` (`ParseState::nullingrels` is `p_nullingrels`,
//! filled by `markRelsAsNulledBy` as each outer join is finished), read
//! and written in stored trees (`:varnullingrels`), and kept through the
//! planner's preprocessing (pull-up, sublink pull-up, outer-join
//! reduction, join and RESULT removal, rule renumbering). Vars the planner
//! makes with no upstream counterpart (whole-row placeholders, MERGE's
//! join) get their marks from [`mark_positional`].
//! Upstream's `equal()` compares the field;
//! ours ignores it for now (like [`Syn`]), so adding it changed no plan:
//! the planner spots that must start comparing it are listed in P1-365.
//!
//! [`check`] recomputes the marks from where each Var sits in the join
//! tree (the outer joins between its relation and the expression, the
//! FROM item for LATERAL references) and reports a mismatch, like
//! setrefs.c's nullingrels cross-check; debug builds run it on each
//! query level before and after preprocessing (`plan_level`).

use super::*;
use std::collections::BTreeSet;

/// A set of outer-join range table indexes (`Relids`). Compares equal to
/// every other set (see the module note).
#[derive(Clone, Debug, Default)]
pub struct NullingRels(pub BTreeSet<usize>);

impl PartialEq for NullingRels {
    fn eq(&self, _: &NullingRels) -> bool {
        true
    }
}

impl std::ops::Deref for NullingRels {
    type Target = BTreeSet<usize>;
    fn deref(&self) -> &BTreeSet<usize> {
        &self.0
    }
}

impl std::ops::DerefMut for NullingRels {
    fn deref_mut(&mut self) -> &mut BTreeSet<usize> {
        &mut self.0
    }
}

impl NullingRels {
    /// `OffsetVarNodes`' renumbering of the set.
    pub fn offset(&self, off: usize) -> NullingRels {
        NullingRels(self.0.iter().map(|r| r + off).collect())
    }
}

/// `equal()` of two expressions with their Vars' marks compared (the
/// derived `==` ignores them).
pub fn equal(a: &Expr, b: &Expr) -> bool {
    a == b
        && (a.vars().iter())
            .zip(b.vars())
            .all(|(x, y)| x.varnullingrels.0 == y.varnullingrels.0)
}

/// Whether a Var of `e` reading the current query level is marked nulled.
pub fn nulled(e: &Expr) -> bool {
    (e.vars().iter()).any(|v| v.varlevelsup == 0 && !v.varnullingrels.is_empty())
}

/// Per range table index of `q`, the outer joins nulling it above the
/// join tree (prepjointree.c `get_nullingrels`).
pub fn top_nulling(q: &Query) -> Vec<BTreeSet<usize>> {
    let mut top = vec![BTreeSet::new(); q.rtable.len() + 1];
    for n in &q.jointree.fromlist {
        output(n, &mut top);
    }
    top
}

/// `add_nulling_relids` (rewriteManip.c) with no target restriction:
/// `rels` added to the Vars of `e` that read query level `depth`
/// (relative to `e`), sublink subqueries included.
pub fn add_nulling(e: &mut Expr, depth: u32, rels: &BTreeSet<usize>) {
    if rels.is_empty() {
        return;
    }
    read::map_exprs(e, depth, &mut |e, d| {
        if let Expr::Var(v) = e
            && v.varlevelsup == d
        {
            v.varnullingrels.extend(rels);
        }
        true
    });
}

/// `remove_nulling_relids` (rewriteManip.c): `rels` removed from the
/// marks of `q`'s Vars (sublink subqueries included), but those of the
/// entries in `except`.
pub fn remove_nulling(q: &mut Query, rels: &BTreeSet<usize>, except: &BTreeSet<usize>) {
    read::map_query_exprs(q, 0, &mut |e, d| {
        if let Expr::Var(v) = e
            && v.varlevelsup == d
            && !except.contains(&v.varno)
        {
            v.varnullingrels.retain(|r| !rels.contains(r));
        }
        true
    });
}

/// Per range table index, the outer joins nulling it as seen at some
/// point of a query.
type Seen = Vec<BTreeSet<usize>>;

/// Whether join `j` nulls its left / right input (an anti join keeps the
/// marks of the left join it was, like upstream's `ojrelid`).
fn nulls(j: &JoinTree) -> (bool, bool) {
    use parser::ast::JoinType as T;
    match j.jointype {
        T::Left | T::Anti => (false, true),
        T::Right => (true, false),
        T::Full => (true, true),
        _ => (false, false),
    }
}

/// The range table indexes under `n`, joins included.
fn under(n: &JoinNode, out: &mut Vec<usize>) {
    match n {
        JoinNode::Rel(r) => out.push(*r),
        JoinNode::Join(j) => {
            under(&j.larg, out);
            under(&j.rarg, out);
            out.push(j.rtindex);
        }
    }
}

/// Adds the nulling at `n`'s output of the entries under it.
fn output(n: &JoinNode, seen: &mut Seen) {
    if let JoinNode::Join(j) = n {
        output(&j.larg, seen);
        output(&j.rarg, seen);
        let (l, r) = nulls(j);
        for (side, null) in [(&j.larg, l), (&j.rarg, r)] {
            if null {
                let mut rels = Vec::new();
                under(side, &mut rels);
                for r in rels {
                    seen[r].insert(j.rtindex);
                }
            }
        }
    }
}

/// `seen` with the entries under `n` as seen at `n`'s output
/// (`inside`: below the join itself).
fn at_node(n: &JoinNode, seen: &mut Seen, inside: bool) {
    let mut rels = Vec::new();
    under(n, &mut rels);
    let mut out = vec![BTreeSet::new(); seen.len()];
    match n {
        JoinNode::Join(j) if inside => {
            output(&j.larg, &mut out);
            output(&j.rarg, &mut out);
        }
        _ => output(n, &mut out),
    }
    for r in rels {
        seen[r] = std::mem::take(&mut out[r]);
    }
}

/// The lowest join tree node under `n` covering `rels`.
fn covering<'a>(n: &'a JoinNode, rels: &BTreeSet<usize>, at: &mut Option<&'a JoinNode>) {
    let mut u = Vec::new();
    under(n, &mut u);
    if !rels.iter().all(|r| u.contains(r)) {
        return;
    }
    *at = Some(n);
    if let JoinNode::Join(j) = n {
        covering(&j.larg, rels, at);
        covering(&j.rarg, rels, at);
    }
}

/// A query level being checked.
struct Level {
    /// The nulling where the current expression is.
    seen: Seen,
    /// The GROUP entry (grouping-set nulling isn't positional).
    group: Option<usize>,
    /// The join PlaceHolderVars: where the join tree computes them (the
    /// node's rtindex; 0: above it).
    phvs: Vec<((usize, i16), usize)>,
}

struct Checker<'a> {
    /// Per query level, outermost first.
    levels: Vec<Level>,
    /// Which Vars to set to their positional marks (none: check them).
    fix: Option<&'a dyn Fn(&Var) -> bool>,
    err: Option<errors::PgError>,
}

impl Checker<'_> {
    fn expr(&mut self, e: &mut Expr) {
        if self.err.is_some() {
            return;
        }
        match e {
            Expr::Var(v) => {
                let Some(l) = (self.levels.len())
                    .checked_sub(1 + v.varlevelsup as usize)
                    .map(|l| &self.levels[l])
                else {
                    return;
                };
                let mut have = v.varnullingrels.0.clone();
                if let Some(g) = l.group {
                    if v.varno == g {
                        return;
                    }
                    have.remove(&g);
                }
                let at = match l.phvs.iter().find(|p| p.0 == (v.varno, v.varattno)) {
                    Some(p) => p.1,
                    None => v.varno,
                };
                let mut want = l.seen.get(at).cloned().unwrap_or_default();
                if let Some(f) = self.fix {
                    if f(v) {
                        // (keeping the grouping sets' nulling)
                        want.extend(l.group.filter(|g| v.varnullingrels.contains(g)));
                        v.varnullingrels.0 = want;
                    }
                } else if have != want && v.varattno > 0 {
                    // (system columns and whole-row Vars may be row identity
                    // Vars, made without marks: setrefs.c skips them too)
                    let b = |s: &BTreeSet<usize>| {
                        let mut t = String::from("(b");
                        s.iter().for_each(|r| t.push_str(&format!(" {r}")));
                        t + ")"
                    };
                    // matches src/backend/optimizer/plan/setrefs.c search_indexed_tlist_for_var
                    self.err = Some(errors::error!(
                        errors::sqlstate::INTERNAL_ERROR,
                        "wrong varnullingrels %s (expected %s) for Var %d/%d",
                        b(&have),
                        b(&want),
                        v.varno as i32,
                        v.varattno as i32
                    ));
                }
            }
            Expr::SubLink(s) => self.query(&mut s.subselect),
            _ => {}
        }
        for c in e.children_mut() {
            self.expr(c);
        }
    }

    fn set(&mut self, seen: Seen) {
        self.levels.last_mut().unwrap().seen = seen;
    }

    fn query(&mut self, q: &mut Query) {
        let n = q.rtable.len() + 1;
        let top = top_nulling(q);
        let cover = |eval_at: &BTreeSet<usize>| {
            let mut at = None;
            if !eval_at.is_empty() {
                for i in &q.jointree.fromlist {
                    covering(i, eval_at, &mut at);
                }
            }
            at
        };
        let phvs = (q.placeholders.iter())
            .filter(|p| !p.eval_at.is_empty())
            .map(|p| {
                let at = match cover(&p.eval_at) {
                    Some(JoinNode::Rel(r)) => *r,
                    Some(JoinNode::Join(j)) => j.rtindex,
                    None => 0,
                };
                ((p.rti, p.attno), at)
            })
            .collect();
        // where the placeholders are evaluated: at a scan, or at the
        // output of the join tree node covering their relations
        let ph_at: Vec<usize> = (q.placeholders.iter())
            .map(|p| match cover(&p.eval_at) {
                Some(JoinNode::Rel(r)) => *r,
                Some(JoinNode::Join(j)) => j.rtindex,
                None => p.rti,
            })
            .collect();
        let mut outs: Vec<Option<Seen>> = vec![None; n];
        for &a in &ph_at {
            if let Some(o) = outs.get_mut(a) {
                *o = Some(Vec::new());
            }
        }
        self.levels.push(Level {
            seen: top.clone(),
            group: q.group_rte().map(|g| g.0),
            phvs,
        });
        // what is computed above the join tree
        let mut tops: Vec<&mut Expr> = q.target_list.iter_mut().map(|t| &mut t.expr).collect();
        tops.extend(q.with_check_options.iter_mut().flat_map(|w| &mut w.qual));
        tops.extend(q.returning_list.iter_mut().map(|t| &mut t.expr));
        tops.extend(&mut q.jointree.quals);
        // (MERGE's copy of its join condition is read above the join)
        tops.extend(&mut q.merge_join_condition);
        for a in &mut q.merge_action_list {
            tops.extend(a.target_list.iter_mut().map(|t| &mut t.expr));
            tops.extend(&mut a.qual);
        }
        tops.extend(&mut q.having_qual);
        if let Some(oc) = &mut q.on_conflict {
            tops.extend(oc.arbiter_elems.iter_mut().map(|e| &mut e.expr));
            tops.extend(&mut oc.arbiter_where);
            tops.extend(oc.set.iter_mut().map(|s| &mut s.1));
            tops.extend(&mut oc.where_clause);
        }
        tops.extend(&mut q.limit_offset);
        tops.extend(&mut q.limit_count);
        for w in &mut q.window_clause {
            tops.extend(w.start_offset.iter_mut().chain(&mut w.end_offset));
        }
        for e in tops {
            self.set(top.clone());
            self.expr(e);
        }
        // the join tree: each join's quals see its inputs' nulling, each
        // FROM item (LATERAL references) the nulling of the items beside it
        let mut in_tree = vec![false; n];
        for i in &mut q.jointree.fromlist {
            self.node(&mut q.rtable, i, &top, &mut in_tree, &mut outs);
        }
        for (i, rte) in q.rtable.iter_mut().enumerate() {
            if !in_tree[i + 1] {
                // (GROUP BY expressions are computed above the join tree)
                self.set(top.clone());
                self.rte(rte);
            }
        }
        for (p, at) in q.placeholders.iter_mut().zip(ph_at) {
            let seen = outs.get(at).cloned().flatten().unwrap_or_else(|| {
                let mut seen = top.clone();
                if let Some(s) = seen.get_mut(at) {
                    s.clear();
                }
                seen
            });
            self.set(seen);
            self.expr(&mut p.expr);
        }
        for c in &mut q.cte_list {
            self.query(&mut c.query);
        }
        self.levels.pop();
    }

    /// Join tree node `n`, with `parent` the nulling at its parent.
    fn node(
        &mut self,
        rtable: &mut [RangeTblEntry],
        n: &mut JoinNode,
        parent: &Seen,
        in_tree: &mut [bool],
        outs: &mut [Option<Seen>],
    ) {
        let mut seen = parent.clone();
        at_node(n, &mut seen, true);
        let id = match n {
            JoinNode::Rel(r) => *r,
            JoinNode::Join(j) => j.rtindex,
        };
        if let Some(o @ Some(_)) = outs.get_mut(id) {
            let mut out = parent.clone();
            at_node(n, &mut out, false);
            *o = Some(out);
        }
        match n {
            JoinNode::Rel(r) => {
                in_tree[*r] = true;
                self.set(seen);
                self.rte(&mut rtable[*r - 1]);
            }
            JoinNode::Join(j) => {
                in_tree[j.rtindex] = true;
                if let Some(e) = &mut j.quals {
                    self.set(seen.clone());
                    self.expr(e);
                }
                self.node(rtable, &mut j.larg, &seen, in_tree, outs);
                self.node(rtable, &mut j.rarg, &seen, in_tree, outs);
            }
        }
    }

    /// The expressions of a range table entry, the current nulling that
    /// of where it is.
    fn rte(&mut self, rte: &mut RangeTblEntry) {
        let saved = self.levels.last().unwrap().seen.clone();
        let mut exprs: Vec<&mut Expr> = rte.security_quals.iter_mut().collect();
        exprs.extend(rte.tablesample.iter_mut().flat_map(|t| t.exprs_mut()));
        match &mut rte.kind {
            RteKind::Function { functions, .. } => {
                exprs.extend(functions.iter_mut().map(|f| &mut f.funcexpr))
            }
            RteKind::Values { lists, .. } => exprs.extend(lists.iter_mut().flatten()),
            RteKind::TableFunc(tf) => exprs.extend(tf.exprs_mut()),
            RteKind::Group { exprs: g } => exprs.extend(g),
            RteKind::Subquery(sq) => self.query(sq),
            _ => {}
        }
        for e in exprs {
            self.set(saved.clone());
            self.expr(e);
        }
    }
}

/// The nullingrels cross-check (what setrefs.c's
/// `search_indexed_tlist_for_var` `nrm_match` checks catch, done
/// positionally): every Var of `q` and of the queries in it must be
/// marked with the outer joins between its relation and where it is read.
pub fn check(q: &Query) -> errors::Result<()> {
    let mut c = Checker {
        levels: Vec::new(),
        fix: None,
        err: None,
    };
    c.query(&mut q.clone());
    c.err.map_or(Ok(()), Err)
}

/// The Vars of `q` that `which` picks (at any level) marked with the outer
/// joins between their relation and where they are read, as [`check`]
/// wants them: for what the planner makes that stock has no node for
/// (whole-row placeholders, `CASE WHEN <present>` rows).
pub fn mark_positional(q: &mut Query, which: &dyn Fn(&Var) -> bool) {
    let mut c = Checker {
        levels: Vec::new(),
        fix: Some(which),
        err: None,
    };
    c.query(q);
}
