//! contrib/pg_overexplain: EXPLAIN (DEBUG) and (RANGE_TABLE).
//!
//! ponytail: what our plans don't carry is approximated or left out:
//! extParam/allParam (nested loop parameters only), Executor Parameter
//! Types (nested loop and special parameters), Subplans Needing Rewind
//! ("none"), the flat range table's order across query levels (planning
//! order) and its in-from-clause flag (guessed), Lateral (false).

use super::*;
use crate::plan::{FlatRte, RteName};

/// overexplain_bitmapset: the members, or "none".
fn bitmapset(out: &mut Out, label: &str, v: &[usize]) {
    let s = if v.is_empty() {
        "none".to_string()
    } else {
        v.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ")
    };
    out.text(label, &s);
}

impl Ex<'_> {
    /// overexplain_per_node_hook.
    /// `p` at level `lvl` is shown for `raw` at level `folded_level`.
    pub(super) fn overexplain_node(
        &mut self,
        p: &Plan,
        lvl: usize,
        raw: &Plan,
        folded_level: usize,
    ) {
        if self.opts.debug {
            let disabled = disabled_nodes(p, &self.enable);
            self.out.integer("Disabled Nodes", None, disabled as i64);
            // (a nested loop's parameters are set above the nodes reading
            // them: the paths were safe before createplan made them Params)
            let mut all = Vec::new();
            exec_params(&self.p.plan, &mut all);
            all.sort_by_key(|p| p.0);
            let set: Vec<usize> = (all.iter()).filter(|p| p.1 != 0).map(|p| p.0).collect();
            let cat = self.ctx.catalog;
            let safe_in = |set: &[usize]| crate::plan::parallel_plan_safe_in(cat, p, set);
            // query_planner: a FROM-less Result considers parallelism
            // only under debug_parallel_query
            let safe = match p {
                Plan::Result { child: None, .. } => {
                    self.ctx
                        .guc
                        .guc()
                        .get("debug_parallel_query")
                        .is_some_and(|v| v != "off")
                        && safe_in(&set)
                }
                _ => safe_in(&set),
            };
            self.out.boolean("Parallel Safe", safe);
            let id = self.plan_node_id.get();
            self.plan_node_id.set(id + 1);
            self.out.integer("Plan Node ID", None, id as i64);
            // extParam (= allParam, no initplans): the parameters set above
            // that it reads, numbered as stock's createplan would (the join
            // search numbers paths it drops too). ponytail: found as those
            // it is parallel-unsafe without, so none for a parallel-unsafe
            // node
            let ext: Vec<usize> = match safe_in(&set) {
                true => (set.iter().copied())
                    .filter(|&k| {
                        let rest: Vec<usize> = set.iter().copied().filter(|&x| x != k).collect();
                        !safe_in(&rest)
                    })
                    .filter_map(|k| all.iter().position(|p| p.0 == k))
                    .collect(),
                false => Vec::new(),
            };
            if self.out.format != Format::Text || !ext.is_empty() {
                bitmapset(&mut self.out, "extParam", &ext);
                bitmapset(&mut self.out, "allParam", &ext);
            }
        }
        if self.opts.range_table {
            let flat = self.flat_rtable();
            let at = |l: usize, rti: usize| flat_rti(&flat, l, rti);
            match p {
                Plan::SeqScan { scanrelid, .. }
                | Plan::IndexScan { scanrelid, .. }
                | Plan::BitmapHeapScan { scanrelid, .. }
                | Plan::TidScan { scanrelid, .. }
                | Plan::ValuesScan { scanrelid, .. }
                | Plan::SubqueryScan { scanrelid, .. } => {
                    self.out
                        .integer("Scan RTI", None, at(lvl, *scanrelid) as i64)
                }
                Plan::FunctionScan { .. } | Plan::CteScan { .. } | Plan::WorkTableScan { .. } => {}
                Plan::ModifyTable { .. } => {
                    let top = self.p.levels.len() - 1;
                    let nominal = at(top, self.result_relation);
                    self.out.integer("Nominal RTI", None, nominal as i64);
                    self.out.integer("Exclude Relation RTI", None, 0);
                }
                Plan::Append { .. } => {
                    let (parents, mids) = self.append_rtis(p, lvl);
                    let f = |v: Vec<usize>| v.into_iter().map(|r| at(lvl, r)).collect::<Vec<_>>();
                    bitmapset(&mut self.out, "Append RTIs", &f(parents));
                    bitmapset(&mut self.out, "Child Append RTIs", &f(mids));
                }
                // an empty FROM's RTE_RESULT entry
                Plan::Result { child: None, .. } => {
                    let r: Vec<usize> = (flat.iter().enumerate())
                        .filter(|(_, e)| e.0 == lvl && self.flat_entry(e.0, e.1).1.kind == "result")
                        .map(|(i, _)| i + 1)
                        .collect();
                    bitmapset(&mut self.out, "RTIs", &r)
                }
                _ => {}
            }
            // the nodes setrefs.c removed above this one, innermost first
            // (ElidedNode)
            let mut elided = Vec::new();
            let mut l = folded_level;
            let mut q = raw;
            while !std::ptr::eq(q, p) {
                q = match q {
                    Plan::Result { child: Some(c), .. } | Plan::Project { child: c, .. } => c,
                    Plan::SubqueryScan {
                        child,
                        scanrelid,
                        level,
                        ..
                    } => {
                        elided.push(("SubqueryScan", vec![at(l, *scanrelid)], None));
                        l = level.unwrap_or(l);
                        child
                    }
                    Plan::Append {
                        children, apprelid, ..
                    } => {
                        let (_, mids) = self.append_rtis(q, l);
                        let mids: Vec<usize> = mids.into_iter().map(|r| at(l, r)).collect();
                        elided.push(("Append", vec![at(l, *apprelid)], Some(mids)));
                        &children[0]
                    }
                    _ => break,
                };
            }
            for (tag, rtis, mids) in elided.into_iter().rev() {
                self.out.text("Elided Node Type", tag);
                bitmapset(&mut self.out, "Elided Node RTIs", &rtis);
                if let Some(m) = mids {
                    bitmapset(&mut self.out, "Elided Node Child Append RTIs", &m);
                }
            }
        }
    }

    /// An Append's `apprelids` (its relation, else its members' parents)
    /// and `child_append_relid_sets` (the partitioned tables between them
    /// and the members, whose Appends it absorbed), as level `lvl`'s
    /// entries.
    fn append_rtis(&self, p: &Plan, lvl: usize) -> (Vec<usize>, Vec<usize>) {
        let lev = &self.p.levels[lvl];
        let cat = self.ctx.catalog;
        let relid_of = |r: usize| lev.rtes.get(r - 1).map_or(0, |x| x.relid);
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
            let mut live = HashSet::new();
            for &rti in lev.members.keys() {
                if lev.pruned_rtis.contains(&rti) {
                    continue;
                }
                let mut relid = lev.rtes.get(rti - 1).map_or(0, |r| r.relid);
                while let Some(up) = cat.partition_parent(relid) {
                    live.insert(up);
                    relid = up;
                }
            }
            for (i, r) in lev.rtes.iter().enumerate() {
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
                out.push((l, lev.rtes.len() + 1));
            }
        }
        out
    }

    /// The entry `rti` of level `lvl`, and whether it is an inheritance
    /// child (its alias is its eref, expand_single_inheritance_child).
    fn flat_entry(&self, lvl: usize, rti: usize) -> (Option<&RteName>, FlatRte, bool) {
        let lev = &self.p.levels[lvl];
        match lev.rtes.get(rti - 1) {
            Some(r) if r.result => (Some(r), FlatRte::result(), false),
            Some(r) => {
                // (a UNION ALL leaf's table is no child, its partitions are)
                let cat = self.ctx.catalog;
                let member = lev.members.get(&rti).is_some_and(|m| {
                    r.flat.kind == "relation"
                        && (lev.rtes.get(m.0 - 1).is_some_and(|p| p.relid != 0)
                            || expanded(cat, lev, r))
                });
                (Some(r), r.flat.clone(), member || is_mid(cat, lev, r))
            }
            None => (None, FlatRte::result(), false),
        }
    }

    /// overexplain_per_plan_hook.
    pub(super) fn overexplain_plan(&mut self, prepared: &crate::Prepared, _sql: &str) {
        let q = &prepared.query;
        if self.opts.debug {
            let text = self.out.format == Format::Text;
            self.out
                .open_group("PlannedStmt", Some("PlannedStmt"), true);
            if text {
                self.out.indent_text();
                self.out.buf.push_str("PlannedStmt:\n");
                self.out.indent += 1;
            }
            let cmd = match q.command_type {
                CmdType::Select => "select",
                CmdType::Insert => "insert",
                CmdType::Update => "update",
                CmdType::Delete => "delete",
                CmdType::Merge => "merge",
            };
            self.out.text("Command Type", cmd);
            let mut flags = Vec::new();
            if !q.returning_list.is_empty() {
                flags.push("hasReturning");
            }
            flags.push("canSetTag");
            if prepared.rls_env.is_some() {
                flags.push("dependsOnRole");
            }
            if has_gather(&prepared.plan.plan) {
                flags.push("parallelModeNeeded");
            }
            self.out.text("Flags", &flags.join(", "));
            bitmapset(&mut self.out, "Subplans Needing Rewind", &[]);
            let oids = prepared.perms.relids();
            let s = if oids.is_empty() {
                "none".to_string()
            } else {
                oids.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            self.out.text("Relation OIDs", &s);
            let mut params = Vec::new();
            exec_params(&prepared.plan.plan, &mut params);
            params.sort_by_key(|p| p.0);
            let s = if params.is_empty() {
                "none".to_string()
            } else {
                params
                    .iter()
                    .map(|p| p.1.to_string())
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            self.out.text("Executor Parameter Types", &s);
            self.out.text("Parse Location", "0 to end");
            if text {
                self.out.indent -= 1;
            }
            self.out.close_group("PlannedStmt", true);
        }
        if self.opts.range_table {
            self.range_table(prepared);
        }
    }

    /// overexplain_range_table.
    fn range_table(&mut self, prepared: &crate::Prepared) {
        let q = &prepared.query;
        let text = self.out.format == Format::Text;
        let top = self.p.levels.len().saturating_sub(1);
        let flat = self.flat_rtable();
        // the statement's target and its members (UPDATE/DELETE through a
        // parent)
        let target = |l: usize, rti: usize| {
            l == top
                && q.result_relation > 0
                && (rti == q.result_relation
                    || (self.p.levels[l].members.get(&rti))
                        .is_some_and(|m| m.0 == q.result_relation))
        };
        self.out
            .open_group("Range Table", Some("Range Table"), false);
        let mut unprunable = Vec::new();
        let mut perminfo = 0;
        for (i, &(l, rti)) in flat.iter().enumerate() {
            let (name, e, child) = self.flat_entry(l, rti);
            let lev = &self.p.levels[l];
            let relid = name.map_or(0, |n| n.relid);
            let flat_rti = i + 1;
            // (a sub-partitioned partition or a UNION ALL appendrel parent
            // is expanded too)
            let inh = e.inh
                || name.is_some_and(|n| is_mid(self.ctx.catalog, lev, n))
                || e.kind == "subquery" && lev.members.values().any(|m| m.0 == rti);
            // (set operation leaves aren't in FROM: the statement's, with
            // flatten_simple_union_all's copy, and UNION ALL members)
            let setop_leaf = e.kind == "subquery"
                && (l == top && q.set_operations.is_some() && rti <= q.rtable.len() + 1
                    || (lev.members.get(&rti))
                        .is_some_and(|m| lev.rtes.get(m.0 - 1).is_some_and(|p| p.relid == 0)));
            let from = !matches!(e.kind, "join" | "group" | "result")
                && !(l == top && rti == q.result_relation)
                && !setop_leaf;
            self.out.open_group("Range Table Entry", None, true);
            if text {
                self.out.indent_text();
                let i = if inh { ", inherited" } else { "" };
                let f = if from { ", in-from-clause" } else { "" };
                let kind = e.kind;
                self.out
                    .buf
                    .push_str(&format!("RTI {flat_rti} ({kind}{i}{f}):\n"));
                self.out.indent += 1;
            } else {
                self.out.integer("RTI", None, flat_rti as i64);
                self.out.text("Kind", e.kind);
                self.out.boolean("Inherited", inh);
                self.out.boolean("In From Clause", from);
            }
            if l != top
                && let Some(pn) = &lev.plan_name
            {
                if text {
                    let s = if lev.dead {
                        format!("{pn} (dummy)")
                    } else {
                        pn.clone()
                    };
                    self.out.text("Subplan", &s);
                } else {
                    self.out.text("Subplan", pn);
                    self.out.boolean("Subplan Is Dummy", lev.dead);
                }
            }
            let alias = |a: &Alias| {
                let cols: Vec<String> = a
                    .colnames
                    .iter()
                    .map(|c| guc::quote_identifier(c, false))
                    .collect();
                format!(
                    "{} ({})",
                    guc::quote_identifier(&a.aliasname, false),
                    cols.join(", ")
                )
            };
            // (an inheritance child's alias is its eref,
            // expand_single_inheritance_child)
            if child {
                self.out.text("Alias", &alias(&e.eref));
            } else if let Some(a) = &e.alias {
                self.out.text("Alias", &alias(a));
            }
            self.out.text("Eref", &alias(&e.eref));
            let relkind = (relid != 0)
                .then(|| (self.ctx.catalog.rel(relid)).map_or(e.relkind, |c| c.relkind));
            if relid != 0 {
                let name = self
                    .ctx
                    .catalog
                    .rel(relid)
                    .map_or(String::new(), |c| c.relname.clone());
                self.out
                    .text("Relation", &guc::quote_identifier(&name, false));
            }
            if let Some(k) = relkind {
                let s = match k {
                    b'r' => "relation",
                    b'i' => "index",
                    b'S' => "sequence",
                    b't' => "toastvalue",
                    b'v' => "view",
                    b'm' => "matview",
                    b'c' => "composite_type",
                    b'f' => "foreign_table",
                    b'p' => "partitioned_table",
                    b'I' => "partitioned_index",
                    _ => "?",
                };
                self.out.text("Relation Kind", s);
            }
            if relid != 0 {
                let mode = if target(l, rti) {
                    "RowExclusiveLock"
                } else {
                    "AccessShareLock"
                };
                self.out.text("Relation Lock Mode", mode);
                unprunable.push(flat_rti);
                // perminfoindex: the parser's RTEPermissionInfo, one per
                // table it added
                if !child {
                    perminfo += 1;
                    self.out.integer("Permission Info Index", None, perminfo);
                }
            }
            if !text || e.security_barrier {
                self.out.boolean("Security Barrier", e.security_barrier);
            }
            if let Some(jointype) = e.jointype {
                let jt = match jointype {
                    JoinType::Inner => "Inner",
                    JoinType::Left => "Left",
                    JoinType::Full => "Full",
                    JoinType::Right => "Right",
                    _ => "???",
                };
                self.out.text("Join Type", jt);
            }
            if e.kind == "function" {
                self.out.boolean("WITH ORDINALITY", e.ordinality);
            }
            if let Some((ctename, levelsup, self_reference)) = &e.cte {
                self.out.text("CTE Name", ctename);
                self.out.integer("CTE Levels Up", None, *levelsup as i64);
                self.out.boolean("CTE Self-Reference", *self_reference);
            }
            if !text {
                self.out.boolean("Lateral", false);
            }
            if text {
                self.out.indent -= 1;
            }
            self.out.close_group("Range Table Entry", true);
        }
        self.out.close_group("Range Table", false);
        if !text || !unprunable.is_empty() {
            bitmapset(&mut self.out, "Unprunable RTIs", &unprunable);
        }
        let results: Vec<usize> = (q.result_relation > 0)
            .then(|| flat_rti(&flat, top, q.result_relation))
            .into_iter()
            .collect();
        if !text || !results.is_empty() {
            bitmapset(&mut self.out, "Result RTIs", &results);
        }
    }
}

/// `r` is a sub-partitioned partition expanded in level `lev` (its parent
/// table is the level's too).
fn is_mid(cat: &catalog::CatalogSnapshot, lev: &crate::plan::Level, r: &RteName) -> bool {
    r.mid && expanded(cat, lev, r)
}

/// `r` is a partition whose parent table is level `lev`'s too.
fn expanded(cat: &catalog::CatalogSnapshot, lev: &crate::plan::Level, r: &RteName) -> bool {
    (cat.partition_parent(r.relid)).is_some_and(|p| lev.rtes.iter().any(|x| x.relid == p))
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
