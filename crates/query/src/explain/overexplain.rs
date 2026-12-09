//! contrib/pg_overexplain: EXPLAIN (DEBUG) and (RANGE_TABLE).
//!
//! ponytail: what our plans don't carry is approximated or left out:
//! extParam/allParam (never shown in text format, "none" otherwise),
//! Executor Parameter Types (nested loop and special parameters), Subplans
//! Needing Rewind ("none"), elided nodes, and the flat range table (only the
//! statement's own entries, numbered as in its query, plus inheritance
//! members after them; no in-from-clause flag, so it is guessed).

use super::*;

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
    pub(super) fn overexplain_node(&mut self, p: &Plan, lvl: usize) {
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
            let off = self.rt_offset(lvl);
            match p {
                Plan::SeqScan { scanrelid, .. }
                | Plan::IndexScan { scanrelid, .. }
                | Plan::BitmapHeapScan { scanrelid, .. }
                | Plan::TidScan { scanrelid, .. }
                | Plan::ValuesScan { scanrelid, .. }
                | Plan::SubqueryScan { scanrelid, .. } => {
                    self.out.integer("Scan RTI", None, (off + scanrelid) as i64)
                }
                Plan::FunctionScan { .. } | Plan::CteScan { .. } | Plan::WorkTableScan { .. } => {}
                Plan::ModifyTable { .. } => {
                    self.out
                        .integer("Nominal RTI", None, self.result_relation as i64);
                    self.out.integer("Exclude Relation RTI", None, 0);
                }
                Plan::Append { .. } => {
                    let mut parents: Vec<usize> = Vec::new();
                    for c in same_level_children(p) {
                        if let Some(rti) = scan_rti(c)
                            && let Some((parent, _, _)) = self.p.levels[lvl].members.get(&rti)
                            && !parents.contains(&(off + parent))
                        {
                            parents.push(off + parent);
                        }
                    }
                    parents.sort();
                    bitmapset(&mut self.out, "Append RTIs", &parents);
                    self.out.text("Child Append RTIs", "none");
                }
                // an empty FROM's RTE_RESULT entry
                Plan::Result { child: None, .. } => {
                    let r: &[usize] = if self.no_rtable { &[1] } else { &[] };
                    bitmapset(&mut self.out, "RTIs", r)
                }
                _ => {}
            }
        }
    }

    /// The flat range table index of query level `lvl`'s first entry,
    /// less one: the statement's own level comes first, then the others
    /// in planning order.
    fn rt_offset(&self, lvl: usize) -> usize {
        let top = self.p.levels.len().saturating_sub(1);
        if lvl == top {
            return 0;
        }
        self.p.levels[top].rtes.len()
            + self.p.levels[..lvl]
                .iter()
                .map(|l| l.rtes.len())
                .sum::<usize>()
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
        let members = &self.p.levels[top].members;
        self.out
            .open_group("Range Table", Some("Range Table"), false);
        let mut unprunable = Vec::new();
        let mut perminfo = 0;
        let n = q.rtable.len();
        let mut entries: Vec<(usize, &RangeTblEntry, Option<storage::Oid>)> = q
            .rtable
            .iter()
            .enumerate()
            .map(|(i, r)| (i + 1, r, None))
            .collect();
        let mut kids: Vec<_> = members.iter().filter(|(k, _)| **k > n).collect();
        kids.sort_by_key(|(k, _)| **k);
        for (rti, (parent, _, _)) in kids {
            let relid = self.p.levels[top].rtes.get(rti - 1).map_or(0, |r| r.relid);
            if let Some(r) = q.rtable.get(parent - 1) {
                entries.push((*rti, r, Some(relid)));
            }
        }
        let result = RangeTblEntry::new(
            RteKind::Group { exprs: Vec::new() },
            None,
            Alias {
                aliasname: "*RESULT*".into(),
                colnames: Vec::new(),
            },
        );
        if entries.is_empty() {
            entries.push((1, &result, None));
        }
        for (rti, rte, child) in entries {
            let (kind, relid, relkind, inh) = match &rte.kind {
                &RteKind::Relation {
                    relid,
                    relkind,
                    inh,
                } => (
                    "relation",
                    child.unwrap_or(relid),
                    Some(relkind),
                    inh && child.is_none(),
                ),
                RteKind::Subquery(_) => ("subquery", 0, None, false),
                RteKind::Join { .. } => ("join", 0, None, false),
                RteKind::Function { .. } => ("function", 0, None, false),
                RteKind::TableFunc(_) => ("tablefunc", 0, None, false),
                RteKind::Values { .. } => ("values", 0, None, false),
                RteKind::Cte { .. } => ("cte", 0, None, false),
                RteKind::Enr { .. } => ("namedtuplestore", 0, None, false),
                RteKind::Group { .. } => ("group", 0, None, false),
            };
            let kind = if std::ptr::eq(rte, &result) {
                "result"
            } else {
                kind
            };
            let from = !matches!(kind, "join" | "group" | "result") && rti != q.result_relation;
            let relkind = relid
                .ne(&0)
                .then(|| self.ctx.catalog.rel(relid).map(|c| c.relkind).or(relkind))
                .flatten();
            self.out.open_group("Range Table Entry", None, true);
            if text {
                self.out.indent_text();
                let i = if inh { ", inherited" } else { "" };
                let f = if from { ", in-from-clause" } else { "" };
                self.out
                    .buf
                    .push_str(&format!("RTI {rti} ({kind}{i}{f}):\n"));
                self.out.indent += 1;
            } else {
                self.out.integer("RTI", None, rti as i64);
                self.out.text("Kind", kind);
                self.out.boolean("Inherited", inh);
                self.out.boolean("In From Clause", from);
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
            if child.is_some() {
                self.out.text("Alias", &alias(&rte.eref));
            } else if let Some(a) = &rte.alias {
                self.out.text("Alias", &alias(a));
            }
            self.out.text("Eref", &alias(&rte.eref));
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
                let mode = if rti == q.result_relation {
                    "RowExclusiveLock"
                } else {
                    "AccessShareLock"
                };
                self.out.text("Relation Lock Mode", mode);
                unprunable.push(rti);
                // perminfoindex: the parser's RTEPermissionInfo, one per
                // table it added
                if child.is_none() {
                    perminfo += 1;
                    self.out.integer("Permission Info Index", None, perminfo);
                }
            }
            if !text || rte.security_barrier {
                self.out.boolean("Security Barrier", rte.security_barrier);
            }
            if let RteKind::Join { jointype, .. } = &rte.kind {
                let jt = match jointype {
                    JoinType::Inner => "Inner",
                    JoinType::Left => "Left",
                    JoinType::Full => "Full",
                    JoinType::Right => "Right",
                    _ => "???",
                };
                self.out.text("Join Type", jt);
            }
            if let RteKind::Function { ordinality, .. } = &rte.kind {
                self.out.boolean("WITH ORDINALITY", *ordinality);
            }
            if let RteKind::Cte {
                ctename,
                levelsup,
                self_reference,
            } = &rte.kind
            {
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
            .then_some(q.result_relation)
            .into_iter()
            .collect();
        if !text || !results.is_empty() {
            bitmapset(&mut self.out, "Result RTIs", &results);
        }
    }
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
            single_copy: false,
            ..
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
