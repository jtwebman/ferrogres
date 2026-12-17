//! The extension API's EXPLAIN hooks (`ext::hooks`): the plan as a hook
//! sees it ([`ext::hooks::PlanNode`], [`ext::hooks::PlannedStmt`]), the
//! output ([`ext::hooks::ExplainState`] over [`Out`]) and auto_explain's
//! `ExplainState` of an executed statement.
//!
//! ponytail: what our plans don't carry is approximated or left out:
//! extParam/allParam (nested loop parameters only), Executor Parameter
//! Types (nested loop and special parameters), Subplans Needing Rewind
//! (none), the flat range table's order across query levels (planning
//! order) and its in-from-clause flag (guessed), Lateral (false), Scan RTI
//! of function, CTE and work table scans (not shown).

use super::*;
use crate::plan::{FlatRte, RteName};
use ext::hooks::{self as eh, NodeTag};
use std::rc::Rc;

/// The output and options of an EXPLAIN, as hooks write to it.
pub(super) struct HostEs<'o> {
    pub out: &'o mut Out,
    pub opts: &'o Opts,
    /// The range table entries' relations and names, where known.
    pub rtes: Option<&'o dyn Fn(usize) -> (storage::Oid, String)>,
}

fn ext_format(f: Format) -> eh::ExplainFormat {
    match f {
        Format::Text => eh::ExplainFormat::Text,
        Format::Xml => eh::ExplainFormat::Xml,
        Format::Json => eh::ExplainFormat::Json,
        Format::Yaml => eh::ExplainFormat::Yaml,
    }
}

impl eh::ExplainState for HostEs<'_> {
    fn format(&self) -> eh::ExplainFormat {
        ext_format(self.out.format)
    }
    fn verbose(&self) -> bool {
        self.opts.verbose
    }
    fn costs(&self) -> bool {
        self.opts.costs
    }
    fn option(&self, name: &str) -> bool {
        self.opts.ext_option(name)
    }
    fn rte(&self, rti: usize) -> Option<(storage::Oid, String)> {
        self.rtes.map(|f| f(rti))
    }
    fn property_text(&mut self, label: &str, value: &str) {
        self.out.text(label, value)
    }
    fn property_integer(&mut self, label: &str, unit: Option<&str>, value: i64) {
        self.out.integer(label, unit, value)
    }
    fn property_uinteger(&mut self, label: &str, unit: Option<&str>, value: u64) {
        self.out.uinteger(label, unit, value)
    }
    fn property_float(&mut self, label: &str, unit: Option<&str>, value: f64, ndigits: usize) {
        self.out.float(label, unit, value, ndigits)
    }
    fn property_bool(&mut self, label: &str, value: bool) {
        self.out.boolean(label, value)
    }
    fn open_group(&mut self, objtype: &str, labelname: Option<&str>, labeled: bool) {
        self.out.open_group(objtype, labelname, labeled)
    }
    fn close_group(&mut self, objtype: &str, _labelname: Option<&str>, labeled: bool) {
        self.out.close_group(objtype, labeled)
    }
    fn indent_text(&mut self) {
        self.out.indent_text()
    }
    fn append(&mut self, s: &str) {
        self.out.buf.push_str(s)
    }
    fn indent(&self) -> usize {
        self.out.indent
    }
    fn set_indent(&mut self, indent: usize) {
        self.out.indent = indent
    }
}

/// overexplain_bitmapset's input: sorted members.
fn sorted(mut v: Vec<usize>) -> Vec<usize> {
    v.sort_unstable();
    v.dedup();
    v
}

impl<'a> Ex<'a> {
    /// `ExplainForeignScan` (`modify`: `ExplainForeignModify` of
    /// `fdw_private` `scan.private`). ponytail: its errors are dropped
    /// (EXPLAIN's node output can't fail here).
    pub(super) fn ext_fdw_explain(
        &mut self,
        r: crate::fdw::Routine,
        relid: storage::Oid,
        scan: &crate::nodes::ForeignScan,
        modify: bool,
        rtes: &dyn Fn(usize) -> (storage::Oid, String),
    ) {
        let (io, cat) = (crate::io_cx(self.ctx), self.cat);
        let cx = crate::funccmds::ExtCx::new(Some(&io));
        let mut es = HostEs {
            out: &mut self.out,
            opts: &self.opts,
            rtes: Some(rtes),
        };
        let _ = match modify {
            true => r.explain_modify(&cx, &scan.private, &mut es),
            false => r.explain_scan(&cx, cat, relid, scan, &mut es),
        };
    }

    /// explain_per_node_hook of the loaded libraries: `p` at level `lvl`,
    /// shown for `raw` at level `folded_level`.
    pub(super) fn per_node_hooks(
        &mut self,
        p: &'a Plan,
        lvl: usize,
        raw: &'a Plan,
        folded_level: usize,
    ) {
        if self.hooks.is_empty() {
            return;
        }
        let id = self.plan_node_id.get();
        self.plan_node_id.set(id + 1);
        let mut out = std::mem::replace(&mut self.out, Out::new(self.opts.format));
        let io = crate::io_cx(self.ctx);
        let cx = crate::funccmds::ExtCx::new(Some(&io));
        let view = NodeView {
            ex: self,
            p,
            lvl,
            raw,
            folded_level,
            id,
        };
        let mut es = HostEs {
            out: &mut out,
            opts: &self.opts,
            rtes: None,
        };
        let r = (self.hooks.iter()).try_for_each(|h| h.per_node(&cx, &mut es, &view));
        self.out = out;
        if let Err(e) = r {
            self.hook_error.get_or_insert(ext::host::host_error(e));
        }
    }

    /// The explain_per_plan_hook of `hooks`.
    pub(super) fn per_plan_hooks(
        &mut self,
        hooks: &[&'static dyn eh::ExplainHook],
        prepared: &crate::Prepared,
    ) -> Result<()> {
        if hooks.is_empty() {
            return Ok(());
        }
        let mut out = std::mem::replace(&mut self.out, Out::new(self.opts.format));
        let io = crate::io_cx(self.ctx);
        let cx = crate::funccmds::ExtCx::new(Some(&io));
        let view = StmtView { ex: self, prepared };
        let mut es = HostEs {
            out: &mut out,
            opts: &self.opts,
            rtes: None,
        };
        let r = (hooks.iter()).try_for_each(|h| h.per_plan(&cx, &mut es, &view));
        self.out = out;
        ext::host::host_result(r)
    }

    /// An Append's `apprelids` (its relation, else its members' parents)
    /// and `child_append_relid_sets` (the partitioned tables between them
    /// and the members, whose Appends it absorbed), as level `lvl`'s
    /// entries.
    fn append_rtis(&self, p: &Plan, lvl: usize) -> (Vec<usize>, Vec<usize>) {
        let lev = &self.p.levels[lvl];
        let cat = self.ctx.catalog;
        let relid_of = |r: usize| lev.rtes().get(r - 1).map_or(0, |x| x.relid);
        let Plan::Append {
            children, apprelid, ..
        } = p
        else {
            return Default::default();
        };
        let (mut parents, mut mids) = (Vec::new(), Vec::new());
        if *apprelid > 0 {
            parents.push(*apprelid);
        }
        for c in children {
            let Some(rti) = scan_rti(shown(c, lvl).p) else {
                continue;
            };
            if *apprelid == 0
                && let Some((parent, _, _)) = lev.members.get(&rti)
                && !parents.contains(parent)
            {
                parents.push(*parent);
            }
            // each parent table: its nearest entry before (expanded depth
            // first, after its own parent)
            let (mut relid, mut at) = (relid_of(rti), rti);
            while let Some(up) = cat.partition_parent(relid) {
                let Some(t) = (1..at).rev().find(|&t| relid_of(t) == up) else {
                    break;
                };
                if parents.contains(&t) {
                    break;
                }
                if !mids.contains(&t) {
                    mids.push(t);
                }
                (relid, at) = (up, t);
            }
        }
        parents.sort();
        mids.sort();
        (parents, mids)
    }

    /// Stock's flat range table (setrefs.c `add_rtes_to_flat_rtable`), as
    /// (level, range table index) entries: the statement's own level
    /// first, then the others in planning order; without the partitions
    /// plan-time pruning removed (`expand_partitioned_rtentry` never adds
    /// them), only the relations of subqueries no plan reads; plus the
    /// RTE_RESULT of an INSERT's FROM-less source.
    fn flat_rtable(&self) -> Vec<(usize, usize)> {
        let cat = self.ctx.catalog;
        let top = self.p.levels.len().saturating_sub(1);
        let mut out = Vec::new();
        for l in std::iter::once(top).chain(0..top) {
            let lev = &self.p.levels[l];
            // the leaf partitions left, with their ancestors
            let mut live = HashSet::default();
            for &rti in lev.members.keys() {
                if lev.pruned_rtis.contains(&rti) {
                    continue;
                }
                let mut relid = lev.rtes().get(rti - 1).map_or(0, |r| r.relid);
                while let Some(up) = cat.partition_parent(relid) {
                    live.insert(up);
                    relid = up;
                }
            }
            for (i, r) in lev.rtes().iter().enumerate() {
                let rti = i + 1;
                if lev.pruned_rtis.contains(&rti)
                    || lev.dead && r.relid == 0
                    || is_mid(cat, lev, r) && !live.contains(&r.relid)
                {
                    continue;
                }
                out.push((l, rti));
            }
            if l == top && self.no_rtable {
                out.push((l, lev.rtes().len() + 1));
            }
        }
        out
    }

    /// The entry `rti` of level `lvl`, and whether it is an inheritance
    /// child (its alias is its eref, expand_single_inheritance_child).
    fn flat_entry(&self, lvl: usize, rti: usize) -> (Option<&RteName>, FlatRte, bool) {
        let lev = &self.p.levels[lvl];
        match lev.rtes().get(rti - 1) {
            Some(r) if r.result => (Some(r), FlatRte::result(), false),
            Some(r) => {
                // (a UNION ALL leaf's table is no child, its partitions are)
                let cat = self.ctx.catalog;
                let member = lev.members.get(&rti).is_some_and(|m| {
                    r.flat.kind == "relation"
                        && (lev.rtes().get(m.0 - 1).is_some_and(|p| p.relid != 0)
                            || expanded(cat, lev, r))
                });
                (Some(r), r.flat.clone(), member || is_mid(cat, lev, r))
            }
            None => (None, FlatRte::result(), false),
        }
    }
}

/// A plan node shown by EXPLAIN, as a hook sees it.
struct NodeView<'x, 'a> {
    ex: &'x Ex<'a>,
    p: &'a Plan,
    lvl: usize,
    /// The node as planned and the level of its outermost folded node.
    raw: &'a Plan,
    folded_level: usize,
    id: usize,
}

impl NodeView<'_, '_> {
    fn at(&self, flat: &[(usize, usize)], l: usize, rti: usize) -> usize {
        flat_rti(flat, l, rti)
    }

    /// The parameters set above the plan (sorted by id), and those of them
    /// set at all (a nonzero type or special).
    fn params(&self) -> (Vec<(usize, storage::Oid)>, Vec<usize>) {
        // (a nested loop's parameters are set above the nodes reading
        // them: the paths were safe before createplan made them Params)
        let mut all = Vec::new();
        exec_params(&self.ex.p.plan, &mut all);
        all.sort_by_key(|p| p.0);
        let set = (all.iter()).filter(|p| p.1 != 0).map(|p| p.0).collect();
        (all, set)
    }

    fn safe_in(&self, set: &[usize]) -> bool {
        crate::plan::parallel_plan_safe_in(self.ex.ctx.catalog, self.p, set)
    }

    /// extParam (= allParam, no initplans): the parameters set above that
    /// it reads, numbered as stock's createplan would (the join search
    /// numbers paths it drops too). ponytail: found as those it is
    /// parallel-unsafe without, so none for a parallel-unsafe node.
    fn ext_params(&self) -> Vec<usize> {
        let (all, set) = self.params();
        if !self.safe_in(&set) {
            return Vec::new();
        }
        let v = (set.iter().copied())
            .filter(|&k| {
                let rest: Vec<usize> = set.iter().copied().filter(|&x| x != k).collect();
                !self.safe_in(&rest)
            })
            .filter_map(|k| all.iter().position(|p| p.0 == k))
            .collect();
        sorted(v)
    }
}

impl eh::PlanNode for NodeView<'_, '_> {
    fn tag(&self) -> NodeTag {
        node_tag(self.p)
    }

    fn plan_node_id(&self) -> i32 {
        self.id as i32
    }

    fn disabled_nodes(&self) -> i32 {
        disabled_nodes(self.p, &self.ex.enable) as i32
    }

    fn parallel_safe(&self) -> bool {
        let (_, set) = self.params();
        match self.p {
            // query_planner: a FROM-less Result considers parallelism
            // only under debug_parallel_query
            Plan::Result { child: None, .. } => {
                (self.ex.ctx.guc.guc().get("debug_parallel_query")).is_some_and(|v| v != "off")
                    && self.safe_in(&set)
            }
            _ => self.safe_in(&set),
        }
    }

    fn ext_param(&self) -> Vec<usize> {
        self.ext_params()
    }

    fn all_param(&self) -> Vec<usize> {
        self.ext_params()
    }

    fn scanrelid(&self) -> Option<usize> {
        match self.p {
            Plan::SeqScan { scanrelid, .. }
            | Plan::IndexScan { scanrelid, .. }
            | Plan::BitmapHeapScan { scanrelid, .. }
            | Plan::TidScan { scanrelid, .. }
            | Plan::ValuesScan { scanrelid, .. }
            | Plan::SubqueryScan { scanrelid, .. } => {
                Some(self.at(&self.ex.flat_rtable(), self.lvl, *scanrelid))
            }
            _ => None,
        }
    }

    fn nominal_relation(&self) -> usize {
        let top = self.ex.p.levels.len() - 1;
        self.at(&self.ex.flat_rtable(), top, self.ex.result_relation)
    }

    fn excl_rel_rti(&self) -> usize {
        0
    }

    fn apprelids(&self) -> Vec<usize> {
        let flat = self.ex.flat_rtable();
        let (parents, _) = self.ex.append_rtis(self.p, self.lvl);
        sorted(
            parents
                .into_iter()
                .map(|r| self.at(&flat, self.lvl, r))
                .collect(),
        )
    }

    fn child_append_relid_sets(&self) -> Vec<Vec<usize>> {
        let flat = self.ex.flat_rtable();
        let (_, mids) = self.ex.append_rtis(self.p, self.lvl);
        let mids = sorted(
            mids.into_iter()
                .map(|r| self.at(&flat, self.lvl, r))
                .collect(),
        );
        mids.into_iter().map(|m| vec![m]).collect()
    }

    fn result_relids(&self) -> Option<Vec<usize>> {
        // an empty FROM's RTE_RESULT entry
        let Plan::Result { child: None, .. } = self.p else {
            return None;
        };
        let flat = self.ex.flat_rtable();
        let r = (flat.iter().enumerate())
            .filter(|(_, e)| e.0 == self.lvl && self.ex.flat_entry(e.0, e.1).1.kind == "result")
            .map(|(i, _)| i + 1)
            .collect();
        Some(r)
    }

    fn elided_nodes(&self) -> Vec<eh::ElidedNode> {
        // the nodes setrefs.c removed above this one, innermost first
        let flat = self.ex.flat_rtable();
        let mut elided = Vec::new();
        let mut l = self.folded_level;
        let mut q = self.raw;
        while !std::ptr::eq(q, self.p) {
            q = match q {
                Plan::Result { child: Some(c), .. } | Plan::Project { child: c, .. } => c,
                Plan::SubqueryScan {
                    child,
                    scanrelid,
                    level,
                    ..
                } => {
                    elided.push(eh::ElidedNode {
                        elided_type: NodeTag::SubqueryScan,
                        relids: vec![self.at(&flat, l, *scanrelid)],
                        child_append_relid_sets: Vec::new(),
                    });
                    l = level.unwrap_or(l);
                    child
                }
                Plan::Append {
                    children, apprelid, ..
                } => {
                    let (_, mids) = self.ex.append_rtis(q, l);
                    let mids = sorted(mids.into_iter().map(|r| self.at(&flat, l, r)).collect());
                    elided.push(eh::ElidedNode {
                        elided_type: NodeTag::Append,
                        relids: vec![self.at(&flat, l, *apprelid)],
                        child_append_relid_sets: mids.into_iter().map(|m| vec![m]).collect(),
                    });
                    &children[0]
                }
                _ => break,
            };
        }
        elided.reverse();
        elided
    }
}

/// The statement EXPLAIN shows, as a hook sees it.
struct StmtView<'x, 'a> {
    ex: &'x Ex<'a>,
    prepared: &'x crate::Prepared,
}

impl StmtView<'_, '_> {
    /// The statement's target and its members (UPDATE/DELETE through a
    /// parent).
    fn target(&self, l: usize, rti: usize) -> bool {
        let q = &self.prepared.query;
        let top = self.ex.p.levels.len().saturating_sub(1);
        l == top
            && q.result_relation > 0
            && (rti == q.result_relation
                || (self.ex.p.levels[l].members.get(&rti))
                    .is_some_and(|m| m.0 == q.result_relation))
    }
}

impl eh::PlannedStmt for StmtView<'_, '_> {
    fn command_type(&self) -> eh::CmdType {
        match self.prepared.query.command_type {
            CmdType::Select => eh::CmdType::Select,
            CmdType::Insert => eh::CmdType::Insert,
            CmdType::Update => eh::CmdType::Update,
            CmdType::Delete => eh::CmdType::Delete,
            CmdType::Merge => eh::CmdType::Merge,
        }
    }
    fn has_returning(&self) -> bool {
        !self.prepared.query.returning_list.is_empty()
    }
    fn has_modifying_cte(&self) -> bool {
        false
    }
    fn can_set_tag(&self) -> bool {
        true
    }
    fn transient_plan(&self) -> bool {
        false
    }
    fn depends_on_role(&self) -> bool {
        self.prepared.rls_env.is_some()
    }
    fn parallel_mode_needed(&self) -> bool {
        has_gather(&self.prepared.plan.plan)
    }
    fn rewind_plan_ids(&self) -> Vec<usize> {
        Vec::new()
    }
    fn relation_oids(&self) -> Vec<storage::Oid> {
        self.prepared.perms.relids()
    }
    fn param_exec_types(&self) -> Vec<storage::Oid> {
        let mut params = Vec::new();
        exec_params(&self.prepared.plan.plan, &mut params);
        params.sort_by_key(|p| p.0);
        params.into_iter().map(|p| p.1).collect()
    }
    fn stmt_location(&self) -> (i32, i32) {
        (0, 0)
    }

    // matches contrib/pg_overexplain/pg_overexplain.c overexplain_range_table
    fn rtable(&self) -> Vec<eh::RangeTblEntry> {
        let q = &self.prepared.query;
        let ex = self.ex;
        let cat = ex.ctx.catalog;
        let top = ex.p.levels.len().saturating_sub(1);
        let alias = |a: &Alias| eh::Alias {
            aliasname: a.aliasname.clone(),
            colnames: a.colnames.to_vec(),
        };
        let mut perminfo = 0;
        let mut out = Vec::new();
        for &(l, rti) in &ex.flat_rtable() {
            let (name, e, child) = ex.flat_entry(l, rti);
            let lev = &ex.p.levels[l];
            let relid = name.map_or(0, |n| n.relid);
            // (a sub-partitioned partition or a UNION ALL appendrel parent
            // is expanded too)
            let inh = e.inh
                || name.is_some_and(|n| is_mid(cat, lev, n))
                || e.kind == "subquery" && lev.members.values().any(|m| m.0 == rti);
            // (set operation leaves aren't in FROM: the statement's, with
            // flatten_simple_union_all's copy, and UNION ALL members)
            let setop_leaf = e.kind == "subquery"
                && (l == top && q.set_operations.is_some() && rti <= q.rtable.len() + 1
                    || (lev.members.get(&rti))
                        .is_some_and(|m| lev.rtes().get(m.0 - 1).is_some_and(|p| p.relid == 0)));
            let in_from_cl = !matches!(e.kind, "join" | "group" | "result")
                && !(l == top && rti == q.result_relation)
                && !setop_leaf;
            let rel = (relid != 0).then(|| cat.rel(relid)).flatten();
            // perminfoindex: the parser's RTEPermissionInfo, one per table
            // it added
            let perminfoindex = if relid != 0 && !child {
                perminfo += 1;
                perminfo
            } else {
                0
            };
            out.push(eh::RangeTblEntry {
                rtekind: match e.kind {
                    "relation" => eh::RteKind::Relation,
                    "subquery" => eh::RteKind::Subquery,
                    "join" => eh::RteKind::Join,
                    "function" => eh::RteKind::Function,
                    "tablefunc" => eh::RteKind::TableFunc,
                    "values" => eh::RteKind::Values,
                    "cte" => eh::RteKind::Cte,
                    "namedtuplestore" => eh::RteKind::NamedTuplestore,
                    "group" => eh::RteKind::Group,
                    _ => eh::RteKind::Result,
                },
                inh,
                in_from_cl,
                subplan: (lev.plan_name.as_ref())
                    .filter(|_| l != top)
                    .map(|pn| (pn.clone(), lev.dead)),
                // (an inheritance child's alias is its eref,
                // expand_single_inheritance_child)
                alias: if child {
                    Some(alias(&e.eref))
                } else {
                    e.alias.as_ref().map(alias)
                },
                eref: alias(&e.eref),
                relid,
                relname: rel.map_or(String::new(), |c| c.relname.clone()),
                nspname: (rel.and_then(|c| cat.namespace(c.relnamespace)))
                    // get_namespace_name_or_temp
                    .map_or(String::new(), |n| match n.nspname.starts_with("pg_temp_") {
                        true => "pg_temp".to_string(),
                        false => n.nspname.clone(),
                    }),
                relkind: match relid {
                    0 => 0,
                    _ => rel.map_or(e.relkind, |c| c.relkind),
                },
                rellockmode: match relid {
                    0 => 0,
                    // RowExclusiveLock, AccessShareLock
                    _ if self.target(l, rti) => 3,
                    _ => 1,
                },
                perminfoindex,
                security_barrier: e.security_barrier,
                jointype: e.jointype.map(|j| match j {
                    JoinType::Left => eh::JoinType::Left,
                    JoinType::Full => eh::JoinType::Full,
                    JoinType::Right => eh::JoinType::Right,
                    JoinType::Semi => eh::JoinType::Semi,
                    JoinType::Anti => eh::JoinType::Anti,
                    JoinType::RightSemi => eh::JoinType::RightSemi,
                    JoinType::RightAnti => eh::JoinType::RightAnti,
                    _ => eh::JoinType::Inner,
                }),
                funcordinality: e.ordinality,
                cte: e.cte.clone(),
                lateral: false,
            });
        }
        out
    }

    fn unprunable_relids(&self) -> Vec<usize> {
        let ex = self.ex;
        (ex.flat_rtable().iter().enumerate())
            .filter(|(_, e)| ex.flat_entry(e.0, e.1).0.is_some_and(|n| n.relid != 0))
            .map(|(i, _)| i + 1)
            .collect()
    }

    fn result_relation_relids(&self) -> Vec<usize> {
        let q = &self.prepared.query;
        let top = self.ex.p.levels.len().saturating_sub(1);
        (q.result_relation > 0)
            .then(|| flat_rti(&self.ex.flat_rtable(), top, q.result_relation))
            .into_iter()
            .collect()
    }

    fn extension_state(&self, lib: &str) -> Option<&dyn eh::Planning> {
        (self.prepared.planner_state.iter())
            .find(|(l, _)| *l == lib)
            .map(|(_, p)| &**p)
    }

    fn plan_tree(&self) -> Option<eh::PlanTree> {
        Some(self.ex.stmt_tree().0)
    }
}

impl Ex<'_> {
    /// The statement's plan as planner hooks see it, with its SubPlans;
    /// and the plan nodes by id.
    fn stmt_tree(&self) -> (eh::PlanTree, Vec<*const Plan>) {
        let top = self.p.levels.len().saturating_sub(1);
        let subs = self.all_subplans(&self.p.plan, top);
        let cat = self.ctx.catalog;
        plan_tree(cat, &self.p.levels, Some(top), &self.p.plan, top, &subs)
    }

    /// The nodes of `prepared`'s plan its planner hooks disabled.
    pub(super) fn planner_disabled(&self, prepared: &crate::Prepared) -> HashSet<*const Plan> {
        if prepared.planner_state.is_empty() {
            return HashSet::default();
        }
        let (tree, ptrs) = self.stmt_tree();
        crate::modules::disabled_nodes(&prepared.planner_state, &tree, &ptrs)
    }
}

/// `levels` as planner hooks see them.
fn hook_levels(
    cat: &catalog::CatalogSnapshot,
    levels: &[crate::plan::Level],
) -> Vec<eh::QueryLevel> {
    (levels.iter())
        .map(|lev| {
            let rtable = (lev.rtes().iter().enumerate())
                .map(|(i, r)| {
                    let kind = match r.flat.kind {
                        _ if r.result => eh::RteKind::Result,
                        _ if r.group => eh::RteKind::Group,
                        "relation" => eh::RteKind::Relation,
                        "subquery" => eh::RteKind::Subquery,
                        "join" => eh::RteKind::Join,
                        "tablefunc" => eh::RteKind::TableFunc,
                        "values" => eh::RteKind::Values,
                        "cte" => eh::RteKind::Cte,
                        "namedtuplestore" => eh::RteKind::NamedTuplestore,
                        "group" => eh::RteKind::Group,
                        "result" => eh::RteKind::Result,
                        _ => eh::RteKind::Function,
                    };
                    let mut e = crate::modules::level_rte(cat, kind, r.refname.clone(), r.relid);
                    e.inh = r.flat.inh;
                    e.parent = lev.members.get(&(i + 1)).map(|m| m.0);
                    e.mid = r.mid;
                    e
                })
                .collect();
            eh::QueryLevel {
                plan_name: lev.plan_name.clone(),
                alternative: lev.alternative.clone(),
                rtable,
            }
        })
        .collect()
}

/// Plan `p` (at level `level` of `levels`; `top`: the statement's own,
/// `None` while it is planned) and its SubPlans `subs` as planner hooks
/// see them, and the plan nodes by id.
pub(crate) fn plan_tree(
    cat: &catalog::CatalogSnapshot,
    levels: &[crate::plan::Level],
    top: Option<usize>,
    p: &Plan,
    level: usize,
    subs: &[&SubPlan],
) -> (eh::PlanTree, Vec<*const Plan>) {
    let mut ptrs = Vec::new();
    let plan = hook_node(cat, p, &mut ptrs);
    let subplans = (subs.iter())
        .map(|sp| (hook_node(cat, &sp.plan, &mut ptrs), sp.level))
        .collect();
    let tree = eh::PlanTree {
        levels: hook_levels(cat, levels),
        top,
        plan,
        level,
        subplans,
    };
    (tree, ptrs)
}

/// Plan node `p` and the children at its level (a SubqueryScan's at its
/// subquery's) as planner hooks see them.
fn hook_node(cat: &catalog::CatalogSnapshot, p: &Plan, ptrs: &mut Vec<*const Plan>) -> eh::Plan {
    let mut n = eh::Plan::new(node_tag(p));
    n.id = ptrs.len();
    ptrs.push(p as *const Plan);
    match p {
        Plan::SeqScan {
            scanrelid,
            relid,
            parallel,
            ..
        }
        | Plan::TidScan {
            scanrelid,
            relid,
            parallel,
            ..
        } => {
            (n.scanrelid, n.relid, n.parallel_aware) = (*scanrelid, *relid, *parallel > 0);
        }
        Plan::IndexScan {
            scanrelid,
            relid,
            index,
            ..
        } => {
            (n.scanrelid, n.relid) = (*scanrelid, *relid);
            n.index = crate::modules::rel_index(cat, index.indexid);
        }
        Plan::BitmapHeapScan {
            scanrelid, relid, ..
        } => (n.scanrelid, n.relid) = (*scanrelid, *relid),
        Plan::ValuesScan { scanrelid, .. }
        | Plan::FunctionScan { scanrelid, .. }
        | Plan::TableFuncScan { scanrelid, .. }
        | Plan::CteScan { scanrelid, .. }
        | Plan::WorkTableScan { scanrelid, .. } => n.scanrelid = *scanrelid,
        Plan::NestLoop { jointype, .. }
        | Plan::HashJoin { jointype, .. }
        | Plan::MergeJoin { jointype, .. } => {
            n.jointype = Some(crate::modules::ext_jointype(*jointype));
        }
        Plan::Gather { single_copy, .. } => n.single_copy = *single_copy,
        Plan::Dummy { relids, upper, .. } => {
            n.upper = *upper;
            n.dummy = (!upper).then(|| relids.clone());
        }
        Plan::Append {
            apprelid,
            cols,
            aware,
            ..
        } => {
            n.apprelid = *apprelid;
            if *apprelid == 0 {
                n.joinrelids = cols.iter().map(|&c| c as usize).collect();
            }
            n.first_partial_plan = *aware;
        }
        Plan::Agg { split, .. } => n.simple_agg = *split == crate::nodes::AggSplit::Simple,
        Plan::SubqueryScan {
            scanrelid,
            level,
            child,
            ..
        } => {
            n.scanrelid = *scanrelid;
            n.subquery_level = *level;
            if level.is_some() {
                n.children.push(hook_node(cat, child, ptrs));
            }
        }
        _ => {}
    }
    for c in same_level_children(p) {
        n.children.push(hook_node(cat, c, ptrs));
    }
    n
}

/// The `NodeTag` of the node stock planned for `p`.
fn node_tag(p: &Plan) -> NodeTag {
    match p {
        Plan::Result { .. } | Plan::Project { .. } | Plan::Dummy { .. } => NodeTag::Result,
        Plan::SeqScan { fdw: Some(_), .. } | Plan::ForeignRel { .. } => NodeTag::ForeignScan,
        Plan::SeqScan {
            sample: Some(_), ..
        } => NodeTag::SampleScan,
        Plan::SeqScan { .. } => NodeTag::SeqScan,
        Plan::IndexScan {
            index_only: true, ..
        } => NodeTag::IndexOnlyScan,
        Plan::IndexScan { .. } => NodeTag::IndexScan,
        Plan::BitmapHeapScan { .. } => NodeTag::BitmapHeapScan,
        Plan::TidScan { .. } => NodeTag::TidScan,
        Plan::BitmapIndexScan { .. } => NodeTag::BitmapIndexScan,
        Plan::BitmapAnd { .. } => NodeTag::BitmapAnd,
        Plan::BitmapOr { .. } => NodeTag::BitmapOr,
        Plan::ValuesScan { .. } => NodeTag::ValuesScan,
        Plan::SubqueryScan { .. } => NodeTag::SubqueryScan,
        Plan::NestLoop { .. } => NodeTag::NestLoop,
        Plan::HashJoin { .. } => NodeTag::HashJoin,
        Plan::MergeJoin { .. } => NodeTag::MergeJoin,
        Plan::Hash { .. } => NodeTag::Hash,
        Plan::Material { .. } => NodeTag::Material,
        Plan::Memoize { .. } => NodeTag::Memoize,
        Plan::Unique { .. } => NodeTag::Unique,
        Plan::Append { merge, .. } if !merge.is_empty() => NodeTag::MergeAppend,
        Plan::Append { .. } => NodeTag::Append,
        Plan::SetOp { .. } => NodeTag::SetOp,
        Plan::CteScan { .. } => NodeTag::CteScan,
        Plan::WorkTableScan { .. } => NodeTag::WorkTableScan,
        Plan::RecursiveUnion { .. } => NodeTag::RecursiveUnion,
        Plan::Sort { presorted: 0, .. } => NodeTag::Sort,
        Plan::Sort { .. } => NodeTag::IncrementalSort,
        Plan::Limit { .. } => NodeTag::Limit,
        Plan::LockRows { .. } => NodeTag::LockRows,
        Plan::Agg { .. } => NodeTag::Agg,
        Plan::Gather { merge, .. } if !merge.is_empty() => NodeTag::GatherMerge,
        Plan::Gather { .. } => NodeTag::Gather,
        Plan::WindowAgg { .. } => NodeTag::WindowAgg,
        Plan::ProjectSet { .. } => NodeTag::ProjectSet,
        Plan::FunctionScan { .. } => NodeTag::FunctionScan,
        Plan::TableFuncScan { .. } => NodeTag::TableFuncScan,
        Plan::ModifyTable { .. } => NodeTag::ModifyTable,
    }
}

/// auto_explain's `ExplainState` of an executed statement: `ex` with the
/// statement's options and numbers.
struct Print<'a> {
    ex: Ex<'a>,
    prepared: &'a crate::Prepared,
    triggers: bool,
}

/// A new `ExplainState` for executed statement `prepared` (with `stats`
/// if instrumented) and `o` (`NewExplainState` + the options).
pub(crate) fn query_explain<'a>(
    ctx: &'a QueryCtx<'a>,
    prepared: &'a crate::Prepared,
    ext_params: &[Option<types::Datum>],
    stats: Option<Rc<Instrumentation>>,
    o: &eh::ExplainOptions,
) -> Box<dyn eh::ExplainPrint + 'a> {
    let libs = &ctx.catalog.rows.libraries;
    let mut opts = options("", &[], &ctx.guc.guc(), libs).expect("default EXPLAIN options");
    opts.analyze = o.analyze && stats.is_some();
    opts.verbose = o.verbose;
    opts.costs = o.costs;
    opts.buffers = o.buffers;
    opts.io = o.io;
    opts.wal = o.wal;
    opts.timing = o.timing;
    opts.summary = o.summary;
    opts.settings = o.settings;
    opts.format = match o.format {
        eh::ExplainFormat::Text => Format::Text,
        eh::ExplainFormat::Xml => Format::Xml,
        eh::ExplainFormat::Json => Format::Json,
        eh::ExplainFormat::Yaml => Format::Yaml,
    };
    // ApplyExtensionExplainOption (validated by the caller)
    for (name, v) in &o.extension {
        let on = eh::def_get_boolean(v.as_ref()).unwrap_or(false);
        opts.set_ext_option(name, on);
    }
    let p = &prepared.plan;
    let params = Params::from_guc(&ctx.guc.guc());
    let mut ex = Ex::with_params(ctx, p, &opts, params, ext_params.to_vec());
    ex.enable = crate::plan::indxpath::Env::from_guc(ctx.xact.cluster(), &ctx.guc.guc()).enable;
    ex.result_relation = prepared.query.result_relation;
    ex.no_rtable = no_rtable(&prepared.query);
    ex.hooks_disabled = ex.planner_disabled(prepared);
    let triggers = stats.is_some();
    ex.stats = stats;
    Box::new(Print {
        ex,
        prepared,
        triggers,
    })
}

impl eh::ExplainState for Print<'_> {
    fn format(&self) -> eh::ExplainFormat {
        ext_format(self.ex.out.format)
    }
    fn verbose(&self) -> bool {
        self.ex.opts.verbose
    }
    fn costs(&self) -> bool {
        self.ex.opts.costs
    }
    fn option(&self, name: &str) -> bool {
        self.ex.opts.ext_option(name)
    }
    fn property_text(&mut self, label: &str, value: &str) {
        self.ex.out.text(label, value)
    }
    fn property_integer(&mut self, label: &str, unit: Option<&str>, value: i64) {
        self.ex.out.integer(label, unit, value)
    }
    fn property_uinteger(&mut self, label: &str, unit: Option<&str>, value: u64) {
        self.ex.out.uinteger(label, unit, value)
    }
    fn property_float(&mut self, label: &str, unit: Option<&str>, value: f64, ndigits: usize) {
        self.ex.out.float(label, unit, value, ndigits)
    }
    fn property_bool(&mut self, label: &str, value: bool) {
        self.ex.out.boolean(label, value)
    }
    fn open_group(&mut self, objtype: &str, labelname: Option<&str>, labeled: bool) {
        self.ex.out.open_group(objtype, labelname, labeled)
    }
    fn close_group(&mut self, objtype: &str, _labelname: Option<&str>, labeled: bool) {
        self.ex.out.close_group(objtype, labeled)
    }
    fn indent_text(&mut self) {
        self.ex.out.indent_text()
    }
    fn append(&mut self, s: &str) {
        self.ex.out.buf.push_str(s)
    }
    fn indent(&self) -> usize {
        self.ex.out.indent
    }
    fn set_indent(&mut self, indent: usize) {
        self.ex.out.indent = indent
    }
}

impl eh::ExplainPrint for Print<'_> {
    fn begin_output(&mut self) {
        self.ex.out.begin()
    }
    fn end_output(&mut self) {
        self.ex.out.end()
    }
    fn print_plan(&mut self) -> ext::Result<()> {
        let ex = &mut self.ex;
        let p = ex.p;
        let top = p.levels.len().saturating_sub(1);
        let mut trivial = HashSet::default();
        let root = shown_root(&p.plan);
        ex.junk_trivial(root, top, true, CP_EXACT_TLIST, &mut trivial);
        ex.trivial = trivial;
        ex.node(root, top, None, None, true, CP_EXACT_TLIST);
        if ex.opts.settings {
            print_settings(&mut ex.out, &ex.ctx.guc.guc());
        }
        match ex.hook_error.take() {
            Some(e) => Err(ext::host::error(e)),
            None => Ok(()),
        }
    }
    fn print_triggers(&mut self) {
        if self.triggers {
            self.ex.triggers();
        }
    }
    fn per_plan_hooks(&mut self) -> ext::Result<()> {
        let hooks = self.ex.hooks.clone();
        ext::host::result(self.ex.per_plan_hooks(&hooks, self.prepared))
    }
    fn into_string(mut self: Box<Self>) -> String {
        std::mem::take(&mut self.ex.out.buf)
    }
}

/// `r` is a sub-partitioned partition expanded in level `lev` (its parent
/// table is the level's too).
fn is_mid(cat: &catalog::CatalogSnapshot, lev: &crate::plan::Level, r: &RteName) -> bool {
    r.mid && expanded(cat, lev, r)
}

/// `r` is a partition whose parent table is level `lev`'s too.
fn expanded(cat: &catalog::CatalogSnapshot, lev: &crate::plan::Level, r: &RteName) -> bool {
    (cat.partition_parent(r.relid)).is_some_and(|p| lev.rtes().iter().any(|x| x.relid == p))
}

/// The flat range table index of entry `rti` of level `lvl` (0: none).
fn flat_rti(flat: &[(usize, usize)], lvl: usize, rti: usize) -> usize {
    flat.iter()
        .position(|&e| e == (lvl, rti))
        .map_or(0, |i| i + 1)
}

fn scan_rti(p: &Plan) -> Option<usize> {
    match p {
        Plan::SeqScan { scanrelid, .. }
        | Plan::IndexScan { scanrelid, .. }
        | Plan::BitmapHeapScan { scanrelid, .. }
        | Plan::TidScan { scanrelid, .. } => Some(*scanrelid),
        _ => None,
    }
}

/// `Plan.disabled_nodes`: the disabled nodes at and below `p` (0 for
/// debug_parallel_query's Gather, standard_planner leaves it unset).
fn disabled_nodes(p: &Plan, en: &crate::plan::indxpath::Enable) -> usize {
    if let Plan::Gather {
        single_copy: true, ..
    } = p
    {
        return 0;
    }
    node_disabled(p, en) as usize
        + plan_children(p)
            .into_iter()
            .map(|c| disabled_nodes(c, en))
            .sum::<usize>()
}

/// `paramExecTypes`, as far as our plans have them: the nested loops'
/// parameters (id, type), and the untyped special parameters
/// (`assign_special_exec_param`) of ModifyTable and LockRows (their EPQ
/// parameter, assigned before createplan's: id 0) and of a parallel
/// Gather (its rescan parameter, after its children's: `usize::MAX`).
/// ponytail: ids only approximate the order of the special ones.
fn exec_params(p: &Plan, out: &mut Vec<(usize, storage::Oid)>) {
    match p {
        Plan::NestLoop { params, .. } => out.extend(params.iter().map(|(id, e)| (*id, e.typ()))),
        Plan::ModifyTable { .. } | Plan::LockRows { .. } => out.push((0, 0)),
        Plan::Gather {
            single_copy: false, ..
        } => out.push((usize::MAX, 0)),
        _ => {}
    }
    for c in plan_children(p) {
        exec_params(c, out);
    }
}

fn has_gather(p: &Plan) -> bool {
    matches!(p, Plan::Gather { .. }) || plan_children(p).into_iter().any(has_gather)
}
