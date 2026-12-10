//! contrib/pg_overexplain: EXPLAIN (DEBUG) and (RANGE_TABLE).
//!
//! ponytail: the range table leaves out `JOIN USING Columns` and the ENR
//! fields (the server's view has no `joinmergedcols`/`enrname`).

use ext::hooks::{
    Alias, CmdType, ExplainFormat, ExplainHook, ExplainState, JoinType, NodeTag, PlanNode,
    PlannedStmt, RteKind, quote_identifier,
};
use ext::{Cx, Library, Result};

pub const LIBRARY: Library = Library {
    name: "pg_overexplain",
    register: |r| {
        r.explain_option("debug");
        r.explain_option("range_table");
        r.explain_hook(&OVEREXPLAIN);
    },
};

struct Overexplain;
static OVEREXPLAIN: Overexplain = Overexplain;

fn text(es: &dyn ExplainState) -> bool {
    es.format() == ExplainFormat::Text
}

/// overexplain_bitmapset: the members, or "none".
fn bitmapset(es: &mut dyn ExplainState, label: &str, v: &[usize]) {
    let mut v = v.to_vec();
    v.sort_unstable();
    v.dedup();
    let s = if v.is_empty() {
        "none".to_string()
    } else {
        v.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ")
    };
    es.property_text(label, &s);
}

/// overexplain_bitmapset_list: singletons bare, other sets parenthesized.
fn bitmapset_list(es: &mut dyn ExplainState, label: &str, sets: &[Vec<usize>]) {
    let parts: Vec<String> = (sets.iter())
        .map(|s| match s.as_slice() {
            [x] => x.to_string(),
            _ => {
                let m: Vec<String> = s.iter().map(ToString::to_string).collect();
                format!("({})", m.join(" "))
            }
        })
        .collect();
    let s = if parts.is_empty() {
        "none".to_string()
    } else {
        parts.join(" ")
    };
    es.property_text(label, &s);
}

/// overexplain_intlist.
fn intlist(es: &mut dyn ExplainState, label: &str, v: &[u32]) {
    let s = if v.is_empty() {
        "none".to_string()
    } else {
        v.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ")
    };
    es.property_text(label, &s);
}

/// overexplain_alias.
fn alias(es: &mut dyn ExplainState, label: &str, a: &Alias) {
    let cols: Vec<String> = a.colnames.iter().map(|c| quote_identifier(c)).collect();
    let s = format!("{} ({})", quote_identifier(&a.aliasname), cols.join(", "));
    es.property_text(label, &s);
}

fn tag_name(t: NodeTag) -> String {
    match t {
        NodeTag::Append => "Append".into(),
        NodeTag::MergeAppend => "MergeAppend".into(),
        NodeTag::SubqueryScan => "SubqueryScan".into(),
        t => format!("{t:?}"),
    }
}

impl ExplainHook for Overexplain {
    // matches contrib/pg_overexplain/pg_overexplain.c overexplain_per_node_hook
    fn per_node(&self, _: &dyn Cx, es: &mut dyn ExplainState, node: &dyn PlanNode) -> Result<()> {
        if es.option("debug") {
            es.property_integer("Disabled Nodes", None, node.disabled_nodes() as i64);
            es.property_bool("Parallel Safe", node.parallel_safe());
            es.property_integer("Plan Node ID", None, node.plan_node_id() as i64);
            let ext = node.ext_param();
            if !text(es) || !ext.is_empty() {
                bitmapset(es, "extParam", &ext);
            }
            let all = node.all_param();
            if !text(es) || !all.is_empty() {
                bitmapset(es, "allParam", &all);
            }
        }
        if es.option("range_table") {
            match node.tag() {
                NodeTag::ModifyTable => {
                    es.property_integer("Nominal RTI", None, node.nominal_relation() as i64);
                    es.property_integer("Exclude Relation RTI", None, node.excl_rel_rti() as i64);
                }
                NodeTag::Append | NodeTag::MergeAppend => {
                    bitmapset(es, "Append RTIs", &node.apprelids());
                    bitmapset_list(es, "Child Append RTIs", &node.child_append_relid_sets());
                }
                NodeTag::Result => {
                    if let Some(r) = node.result_relids() {
                        bitmapset(es, "RTIs", &r);
                    }
                }
                _ => {
                    if let Some(rti) = node.scanrelid() {
                        es.property_integer("Scan RTI", None, rti as i64);
                    }
                }
            }
            let elided = node.elided_nodes();
            if !elided.is_empty() {
                es.open_group("Elided Nodes", Some("Elided Nodes"), false);
                for n in elided {
                    es.open_group("Elided Node", None, true);
                    es.property_text("Elided Node Type", &tag_name(n.elided_type));
                    bitmapset(es, "Elided Node RTIs", &n.relids);
                    if matches!(n.elided_type, NodeTag::Append | NodeTag::MergeAppend) {
                        bitmapset_list(
                            es,
                            "Elided Node Child Append RTIs",
                            &n.child_append_relid_sets,
                        );
                    }
                    es.close_group("Elided Node", None, true);
                }
                es.close_group("Elided Nodes", Some("Elided Nodes"), false);
            }
        }
        Ok(())
    }

    // matches contrib/pg_overexplain/pg_overexplain.c overexplain_per_plan_hook
    fn per_plan(
        &self,
        _: &dyn Cx,
        es: &mut dyn ExplainState,
        stmt: &dyn PlannedStmt,
    ) -> Result<()> {
        if es.option("debug") {
            debug(es, stmt);
        }
        if es.option("range_table") {
            range_table(es, stmt);
        }
        Ok(())
    }
}

/// overexplain_debug.
fn debug(es: &mut dyn ExplainState, stmt: &dyn PlannedStmt) {
    es.open_group("PlannedStmt", Some("PlannedStmt"), true);
    if text(es) {
        es.indent_text();
        es.append("PlannedStmt:\n");
        es.set_indent(es.indent() + 1);
    }
    let cmd = match stmt.command_type() {
        CmdType::Select => "select",
        CmdType::Insert => "insert",
        CmdType::Update => "update",
        CmdType::Delete => "delete",
        CmdType::Merge => "merge",
        CmdType::Utility => "utility",
        CmdType::Nothing => "nothing",
    };
    es.property_text("Command Type", cmd);
    let flags: Vec<&str> = [
        (stmt.has_returning(), "hasReturning"),
        (stmt.has_modifying_cte(), "hasModifyingCTE"),
        (stmt.can_set_tag(), "canSetTag"),
        (stmt.transient_plan(), "transientPlan"),
        (stmt.depends_on_role(), "dependsOnRole"),
        (stmt.parallel_mode_needed(), "parallelModeNeeded"),
    ]
    .into_iter()
    .filter_map(|(on, f)| on.then_some(f))
    .collect();
    let flags = if flags.is_empty() {
        "none".to_string()
    } else {
        flags.join(", ")
    };
    es.property_text("Flags", &flags);
    bitmapset(es, "Subplans Needing Rewind", &stmt.rewind_plan_ids());
    intlist(es, "Relation OIDs", &stmt.relation_oids());
    intlist(es, "Executor Parameter Types", &stmt.param_exec_types());
    let loc = match stmt.stmt_location() {
        (-1, _) => "Unknown".to_string(),
        (l, 0) => format!("{l} to end"),
        (l, n) => format!("{l} for {n} bytes"),
    };
    es.property_text("Parse Location", &loc);
    if text(es) {
        es.set_indent(es.indent() - 1);
    }
    es.close_group("PlannedStmt", Some("PlannedStmt"), true);
}

/// GetLockmodeName.
fn lock_mode_name(m: i32) -> &'static str {
    [
        "INVALID",
        "AccessShareLock",
        "RowShareLock",
        "RowExclusiveLock",
        "ShareUpdateExclusiveLock",
        "ShareLock",
        "ShareRowExclusiveLock",
        "ExclusiveLock",
        "AccessExclusiveLock",
    ]
    .get(m as usize)
    .copied()
    .unwrap_or("INVALID")
}

/// overexplain_range_table.
fn range_table(es: &mut dyn ExplainState, stmt: &dyn PlannedStmt) {
    let text = text(es);
    es.open_group("Range Table", Some("Range Table"), false);
    for (i, rte) in stmt.rtable().iter().enumerate() {
        let rti = i + 1;
        let kind = match rte.rtekind {
            RteKind::Relation => "relation",
            RteKind::Subquery => "subquery",
            RteKind::Join => "join",
            RteKind::Function => "function",
            RteKind::TableFunc => "tablefunc",
            RteKind::Values => "values",
            RteKind::Cte => "cte",
            RteKind::NamedTuplestore => "namedtuplestore",
            RteKind::Result => "result",
            RteKind::Group => "group",
        };
        es.open_group("Range Table Entry", None, true);
        if text {
            es.indent_text();
            let inh = if rte.inh { ", inherited" } else { "" };
            let from = if rte.in_from_cl {
                ", in-from-clause"
            } else {
                ""
            };
            es.append(&format!("RTI {rti} ({kind}{inh}{from}):\n"));
            es.set_indent(es.indent() + 1);
        } else {
            es.property_uinteger("RTI", None, rti as u64);
            es.property_text("Kind", kind);
            es.property_bool("Inherited", rte.inh);
            es.property_bool("In From Clause", rte.in_from_cl);
        }
        if let Some((name, dummy)) = &rte.subplan {
            if !text {
                es.property_text("Subplan", name);
                es.property_bool("Subplan Is Dummy", *dummy);
            } else if *dummy {
                es.property_text("Subplan", &format!("{name} (dummy)"));
            } else {
                es.property_text("Subplan", name);
            }
        }
        if let Some(a) = &rte.alias {
            alias(es, "Alias", a);
        }
        alias(es, "Eref", &rte.eref);
        if rte.relid != 0 {
            let rel = quote_identifier(&rte.relname);
            let qual = if es.verbose() {
                format!("{}.{rel}", quote_identifier(&rte.nspname))
            } else {
                rel
            };
            es.property_text("Relation", &qual);
        }
        let relkind = match rte.relkind {
            0 => None,
            b'r' => Some("relation".to_string()),
            b'i' => Some("index".into()),
            b'S' => Some("sequence".into()),
            b't' => Some("toastvalue".into()),
            b'v' => Some("view".into()),
            b'm' => Some("matview".into()),
            b'c' => Some("composite_type".into()),
            b'f' => Some("foreign_table".into()),
            b'p' => Some("partitioned_table".into()),
            b'I' => Some("partitioned_index".into()),
            k => Some((k as char).to_string()),
        };
        if let Some(k) = relkind {
            es.property_text("Relation Kind", &k);
        }
        if rte.rellockmode != 0 {
            es.property_text("Relation Lock Mode", lock_mode_name(rte.rellockmode));
        }
        if rte.perminfoindex != 0 {
            es.property_integer("Permission Info Index", None, rte.perminfoindex as i64);
        }
        if !text || rte.security_barrier {
            es.property_bool("Security Barrier", rte.security_barrier);
        }
        if let Some(jt) = rte.jointype {
            let s = match jt {
                JoinType::Inner => "Inner",
                JoinType::Left => "Left",
                JoinType::Full => "Full",
                JoinType::Right => "Right",
                JoinType::Semi => "Semi",
                JoinType::Anti => "Anti",
                JoinType::RightSemi => "Right Semi",
                JoinType::RightAnti => "Right Anti",
                // (planner-only, never a range table entry's)
                JoinType::UniqueOuter | JoinType::UniqueInner => "Inner",
            };
            es.property_text("Join Type", s);
        }
        if rte.rtekind == RteKind::Function {
            es.property_bool("WITH ORDINALITY", rte.funcordinality);
        }
        if let Some((name, levelsup, self_ref)) = &rte.cte {
            es.property_text("CTE Name", name);
            es.property_uinteger("CTE Levels Up", None, *levelsup as u64);
            es.property_bool("CTE Self-Reference", *self_ref);
        }
        if !text || rte.lateral {
            es.property_bool("Lateral", rte.lateral);
        }
        if text {
            es.set_indent(es.indent() - 1);
        }
        es.close_group("Range Table Entry", None, true);
    }
    es.close_group("Range Table", Some("Range Table"), false);
    let unprunable = stmt.unprunable_relids();
    if !text || !unprunable.is_empty() {
        bitmapset(es, "Unprunable RTIs", &unprunable);
    }
    let results = stmt.result_relation_relids();
    if !text || !results.is_empty() {
        bitmapset(es, "Result RTIs", &results);
    }
}
