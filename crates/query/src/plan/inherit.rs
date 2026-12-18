//! Inheritance expansion (optimizer/util/inherit.c
//! `expand_inherited_rtentry`, appendinfo.c `make_inh_translation_list`
//! and `adjust_appendrel_attrs`): a scan of a parent without ONLY becomes
//! an `Append` of scans of each member table (the parent first, then its
//! descendants breadth-first), each its own range table entry named like
//! the parent, with the parent's columns translated to the child's by name.

use super::HashMap;
use super::Planner;
use crate::analyze::var;
use crate::nodes::*;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use std::collections::BTreeSet;

const OIDOID: storage::Oid = 26;
const BOOLOID: storage::Oid = 16;
const RECORDOID: storage::Oid = 2249;

/// Each inheritance parent's scanned members, each partitioned
/// table's sub-partitioned partitions (at any depth), and each UNION ALL
/// appendrel's partitioned leaves.
type Expanded = (
    HashMap<usize, Vec<InhChild>>,
    HashMap<usize, Vec<InhChild>>,
    UnionParts,
);

/// Add the member tables of each inheritance parent to `q`'s range table
/// (`expand_inherited_rtentry`; `inh` is only kept if `relhassubclass`,
/// prepjointree.c). UPDATE/DELETE through a parent also read `tableoid`
/// (a junk column after ctid). `flat`: the parent of a flattened UNION ALL
/// (`flatten_simple_union_all`).
pub(super) fn expand_inherited_tables(
    cat: &CatalogSnapshot,
    q: &mut Query,
    env: Option<&super::indxpath::Env>,
    flat: Option<usize>,
) -> Result<Expanded> {
    let temp_nsp = env.map(|e| e.temp_nsp);
    let no_pins = std::collections::HashMap::new();
    let pins = env.map_or(&no_pins, |e| &e.inh_pins);
    let mut out: HashMap<usize, Vec<InhChild>> = HashMap::default();
    let mut mid_out = HashMap::default();
    let unions = match env {
        Some(_) => add_union_leaves(cat, q, flat),
        None => Vec::new(),
    };
    let mut identity = q.command_type == CmdType::Select;
    let own = match env {
        // (only partitioned tables read them)
        Some(e)
            if e.enable.partition_pruning
                && (q.rtable.iter()).any(|r| {
                    matches!(
                        r.kind,
                        RteKind::Relation {
                            relkind: b'p',
                            inh: true,
                            ..
                        }
                    )
                }) =>
        {
            own_quals(q)
        }
        _ => HashMap::default(),
    };
    for rti in 1..=q.rtable.len() {
        // (the target's row identity before the later parents' marks)
        if !identity && rti > q.result_relation {
            identity = true;
            if let Some(kids) = out.get(&q.result_relation) {
                target_identity(cat, q, kids, env);
            }
        }
        let RteKind::Relation {
            relid,
            relkind: relkind @ (b'r' | b'p' | b'f'),
            inh: true,
        } = q.rte(rti).kind
        else {
            continue;
        };
        if !cat.rel(relid).is_some_and(|r| r.relhassubclass) && !pins.contains_key(&relid) {
            continue;
        }
        // (per member: whether it is a sub-partitioned table, which has an
        // entry but isn't scanned)
        let members: Vec<(storage::Oid, bool)> = if relkind == b'p' {
            // expand_partitioned_rtentry: the partitions in bound order,
            // each sub-partitioned one's right after it (depth first)
            let mut tree = partition_tree(cat, relid)?;
            if !tree.iter().any(|m| !m.1) {
                continue;
            }
            // only the partitions pruning with the table's own quals keeps
            // (prune_append_rel_partitions), so the range table numbers
            // match stock's (postgres_fdw's remote aliases); with none
            // left the planner makes it a dummy rel as before
            if let Some(qs) = own.get(&rti) {
                use super::partprune::{Target, prune};
                let p = prune(
                    cat,
                    relid,
                    rti,
                    qs,
                    Target::Planner,
                    &mut |_| Ok(None),
                    None,
                )?;
                if !p.leaves.is_empty() {
                    tree.retain(|(c, mid)| match mid {
                        true => p.mids.contains(c),
                        false => p.leaves.contains(c),
                    });
                }
            }
            tree
        } else {
            // RELATION_IS_OTHER_TEMP children are skipped (inherit.c
            // expand_inherited_rtentry); the parent itself never is.
            // (the children found before a lock wait: lockcmds lock_rel_inh)
            let mut m = crate::lockcmds::inh_members(cat, relid, pins);
            if let Some(mine) = temp_nsp {
                m.retain(|&c| {
                    c == relid
                        || cat.rel(c).is_none_or(|r| {
                            r.relpersistence != b't' || Some(r.relnamespace) == mine
                        })
                });
            }
            m.into_iter().map(|c| (c, false)).collect()
        };
        // (the target of UPDATE/DELETE stays expanded, with itself as the
        // only member)
        let target =
            rti == q.result_relation && matches!(q.command_type, CmdType::Update | CmdType::Delete);
        if relkind != b'p' && members.len() == 1 && !target {
            // No children left: stock's single-member Append is removed
            // (setrefs.c), so this is a plain scan; the unused member
            // entry is kept for EXPLAIN (it qualifies column names when
            // the range table has more than one entry).
            let mut rte = q.rte(rti).clone();
            rte.alias = None;
            if let RteKind::Relation { inh, .. } = &mut rte.kind {
                *inh = false;
            }
            q.rtable.push(rte);
            continue;
        }
        let parent_name = q.rte(rti).eref.aliasname.clone();
        let mut kids = Vec::new();
        let mut mids = Vec::new();
        for (child, mid) in members {
            let crel = cat.rel(child).unwrap();
            let attmap = translation(cat, relid, child)?;
            // The parent's column aliases for inherited columns, so
            // EXPLAIN prints them (expand_single_inheritance_child).
            let parent_cols = &q.rte(rti).eref.colnames;
            let colnames = cat
                .columns(child)
                .iter()
                .map(|a| {
                    if a.attisdropped {
                        return String::new();
                    }
                    attmap
                        .iter()
                        .position(|&c| c == a.attnum)
                        .and_then(|p| parent_cols.get(p))
                        .unwrap_or(&a.attname)
                        .clone()
                })
                .collect::<Vec<_>>()
                .into();
            q.rtable.push(RangeTblEntry {
                kind: RteKind::Relation {
                    relid: child,
                    relkind: crel.relkind,
                    inh: false,
                },
                alias: None,
                eref: Alias {
                    aliasname: parent_name.clone(),
                    colnames,
                },
                security_barrier: false,
                security_quals: Vec::new(),
                perm: None,
                tablesample: None,
            });
            let kid = InhChild {
                rti: q.rtable.len(),
                relid: child,
                attmap,
                exprs: Vec::new(),
            };
            // The parent's securityQuals, over the child (for EXPLAIN's
            // qual order).
            let sec: Vec<Expr> = (q.rte(rti).security_quals.iter())
                .map(|e| {
                    let mut e = e.clone();
                    translate(&mut e, rti, &kid);
                    e
                })
                .collect();
            q.rtable.last_mut().unwrap().security_quals = sec;
            match mid {
                true => mids.push(kid),
                false => kids.push(kid),
            }
        }
        child_mark_columns(cat, q, rti, &kids);
        out.insert(rti, kids);
        if !mids.is_empty() {
            mid_out.insert(rti, mids);
        }
    }
    // a UNION ALL appendrel's members: its leaves' tables, an inheritance
    // parent's members in its place (accumulate_append_subpath flattens
    // the nested Appends)
    let mut parts = UnionParts::default();
    for (rti, kids) in unions {
        let mut members = Vec::new();
        for (lrti, exprs) in kids {
            let partitioned = match q.rte(lrti).kind {
                RteKind::Relation {
                    relid,
                    relkind: b'p',
                    ..
                } => Some(relid),
                _ => None,
            };
            match out.remove(&lrti) {
                // (a partitioned table without partitions has no members)
                None if partitioned.is_some() => {}
                Some(cs) => members.extend(cs.iter().map(|c| {
                    if let Some(relid) = partitioned {
                        let part = UnionPart {
                            leaf: InhChild {
                                rti: lrti,
                                relid,
                                attmap: Vec::new(),
                                exprs: exprs.clone(),
                            },
                            members: Vec::new(),
                        };
                        let ps = parts.entry(rti).or_default();
                        if ps.last().is_none_or(|p| p.leaf.rti != lrti) {
                            ps.push(part);
                        }
                        ps.last_mut().unwrap().members.push(c.rti);
                    }
                    InhChild {
                        rti: c.rti,
                        relid: c.relid,
                        attmap: Vec::new(),
                        exprs: (exprs.iter().cloned())
                            .map(|mut e| {
                                translate(&mut e, lrti, c);
                                e
                            })
                            .collect(),
                    }
                })),
                None => {
                    // (relid 0: a subquery member)
                    let relid = match q.rte(lrti).kind {
                        RteKind::Relation { relid, .. } => relid,
                        _ => 0,
                    };
                    members.push(InhChild {
                        rti: lrti,
                        relid,
                        attmap: Vec::new(),
                        exprs,
                    });
                }
            }
        }
        out.insert(rti, members);
    }
    if !identity && let Some(kids) = out.get(&q.result_relation) {
        target_identity(cat, q, kids, env);
    }
    Ok((out, mid_out, parts))
}

/// Each relation's own quals, those stock has in its `baserestrictinfo` when
/// it expands it (`add_other_rels_to_query`): WHERE and inner-join ON
/// conjuncts over it alone and not nulled, and ON conjuncts of an outer join
/// over a table on its nullable side alone. ponytail: not the ones
/// equivalence classes derive (then more entries than stock; the planner
/// prunes those members again).
fn own_quals(q: &Query) -> HashMap<usize, Vec<Expr>> {
    use parser::ast::JoinType;
    fn add(e: &Option<Expr>, scope: &BTreeSet<usize>, out: &mut HashMap<usize, Vec<Expr>>) {
        let mut cs = Vec::new();
        if let Some(e) = e {
            super::conjuncts(e.clone(), &mut cs);
        }
        for c in cs {
            let vs = c.vars();
            let Some(r) = vs.first().map(|v| v.varno) else {
                continue;
            };
            if scope.contains(&r)
                && !super::has_sublink(&c)
                && vs.iter().all(|v| {
                    v.varno == r
                        && v.varlevelsup == 0
                        && v.varattno < PHV_ATTNO
                        && v.varnullingrels.0.is_empty()
                })
            {
                out.entry(r).or_default().push(c);
            }
        }
    }
    fn walk(n: &JoinNode, out: &mut HashMap<usize, Vec<Expr>>) {
        let JoinNode::Join(j) = n else {
            return;
        };
        let mut scope = BTreeSet::new();
        match j.jointype {
            JoinType::Inner => super::rels_of(n, &mut scope),
            JoinType::Left | JoinType::Semi | JoinType::Anti => super::rels_of(&j.rarg, &mut scope),
            JoinType::Right | JoinType::RightSemi | JoinType::RightAnti => {
                super::rels_of(&j.larg, &mut scope)
            }
            _ => {}
        }
        add(&j.quals, &scope, out);
        walk(&j.larg, out);
        walk(&j.rarg, out);
    }
    let mut out = HashMap::default();
    let mut scope = BTreeSet::new();
    q.jointree
        .fromlist
        .iter()
        .for_each(|n| super::rels_of(n, &mut scope));
    add(&q.jointree.quals, &scope, &mut out);
    q.jointree.fromlist.iter().for_each(|n| walk(n, &mut out));
    out
}

/// A parent target's row identity: its `tableoid` and `ctid`
/// (add_row_identity_columns at its expansion), and `wholerow` when a
/// member reads its old row whole ([`rowid_wholerow`]): a PlaceHolderVar
/// of NULL::record that such a member's scan computes as its whole row
/// instead (`ROWID_VAR`, adjust_appendrel_attrs; `Planner::virtual_scan`).
fn target_identity(
    cat: &CatalogSnapshot,
    q: &mut Query,
    kids: &[InhChild],
    env: Option<&super::indxpath::Env>,
) {
    let cmd = q.command_type;
    let rti = q.result_relation;
    // (of the partitions pruning leaves: stock expands only those,
    // expand_partitioned_rtentry. ponytail: by the WHERE's own conjuncts
    // on the target, not ones equivalence classes derive)
    let mut quals = Vec::new();
    if let Some(w) = &q.jointree.quals {
        super::conjuncts(w.clone(), &mut quals);
    }
    quals.retain(|e| {
        !super::has_sublink(e) && (e.vars().iter()).all(|v| v.varno == rti && v.varlevelsup == 0)
    });
    let live = match q.rte(rti).kind {
        RteKind::Relation {
            relid,
            relkind: b'p',
            ..
        } if !quals.is_empty() && env.is_some_and(|e| e.enable.partition_pruning) => {
            use super::partprune::{Target, prune};
            prune(
                cat,
                relid,
                rti,
                &quals,
                Target::Planner,
                &mut |_| Ok(None),
                None,
            )
            .ok()
            .map(|p| p.leaves)
        }
        _ => None,
    };
    if (kids.iter())
        .filter(|c| live.as_ref().is_none_or(|l| l.contains(&c.relid)))
        .any(|c| rowid_wholerow(cat, cmd, c.relid))
    {
        let at = (q.target_list.iter())
            .position(|t| t.resjunk && t.resname.as_deref() == Some("ctid"))
            .unwrap();
        let row = super::wholerow::placeholder(q, rti, crate::analyze::null_const(RECORDOID));
        q.target_list.insert(
            at + 1,
            TargetEntry {
                expr: row,
                resno: 0,
                resname: Some("wholerow".into()),
                ressortgroupref: 0,
                resorigtbl: 0,
                resorigcol: 0,
                resjunk: true,
            },
        );
    }
    {
        // Before the ctid, as preprocess_targetlist orders the row
        // identity columns.
        let at = (q.target_list.iter())
            .position(|t| {
                t.resjunk
                    && matches!(&t.expr, Expr::Var(v) if v.varno == q.result_relation && v.varattno == -1)
            })
            .unwrap();
        q.target_list.insert(
            at,
            TargetEntry {
                expr: var(q.result_relation, -6, OIDOID, -1, 0),
                resno: at as i16 + 1,
                resname: Some("tableoid".into()),
                ressortgroupref: 0,
                resorigtbl: 0,
                resorigcol: 0,
                resjunk: true,
            },
        );
        // after the other tables' row marks and RETURNING's columns
        // (add_row_identity_columns runs at the expansion, after
        // preprocess_targetlist), among the parents' tableoid marks in range
        // table order (add_other_rels_to_query expands them in that order)
        let n = 2 + usize::from(
            q.target_list
                .get(at + 2)
                .is_some_and(|t| t.resjunk && t.resname.as_deref() == Some("wholerow")),
        );
        let ids: Vec<TargetEntry> = q.target_list.drain(at..at + n).collect();
        let rti = q.result_relation;
        let tail = (q.target_list.iter())
            .position(|t| {
                t.resjunk
                    && t.resname
                        .as_deref()
                        .is_some_and(|n| n.starts_with("tableoid"))
                    && matches!(&t.expr, Expr::Var(v) if v.varno > rti)
            })
            .unwrap_or(q.target_list.len());
        q.target_list.splice(tail..tail, ids);
        super::renumber_junk(&mut q.target_list);
    }
}

/// Target member `relid` reads its old row whole (add_row_identity_columns'
/// `wholerow`): a foreign table in an UPDATE (its unchanged columns), or
/// in a DELETE with row triggers (their OLD).
pub(super) fn rowid_wholerow(cat: &CatalogSnapshot, cmd: CmdType, relid: storage::Oid) -> bool {
    use parser::ast::{TRIGGER_TYPE_INSTEAD, TRIGGER_TYPE_ROW};
    let ev = crate::trigger::event_of(cmd);
    cat.rel(relid).is_some_and(|r| r.relkind == b'f')
        && (cmd == CmdType::Update
            || cmd == CmdType::Delete
                && cat.triggers(relid).iter().any(|t| {
                    t.tgtype & (TRIGGER_TYPE_ROW | TRIGGER_TYPE_INSTEAD | ev)
                        == TRIGGER_TYPE_ROW | ev
                }))
}

/// Target member `c`'s `wholerow`: its whole row, typed record as the
/// ROWID_VAR's Var is (EXPLAIN shows it above the Append as the parent's
/// `x.*`, no conversion).
pub(super) fn rowid_row(cat: &CatalogSnapshot, c: &InhChild) -> Expr {
    let mut row = super::foreign_copy_mark(cat, c.relid, c.rti);
    if let Expr::Row(r) = &mut row {
        r.row_typeid = RECORDOID;
    }
    row
}

/// The attno of a parent target's `wholerow` PlaceHolderVar
/// ([`target_identity`]).
pub(super) fn rowid_attno(q: &Query) -> Option<i16> {
    q.target_list.iter().find_map(|t| match &t.expr {
        Expr::Var(v)
            if t.resjunk
                && t.resname.as_deref() == Some("wholerow")
                && v.varno == q.result_relation
                && v.varattno >= PHV_ATTNO =>
        {
            Some(v.varattno)
        }
        _ => None,
    })
}

/// The row-mark junk columns parent `rti`'s members need beyond its own
/// mark's (expand_inherited_rtentry's allMarkTypes): a foreign member's
/// mark is ROW_MARK_COPY (select_rowmark_type; ext::fdw has no
/// GetForeignRowMarkType), so it adds the parent's whole row, a table
/// member under a foreign parent its ctid; both before the parent's
/// `tableoid<n>` (preprocess_targetlist added that as the mark's).
fn child_mark_columns(cat: &CatalogSnapshot, q: &mut Query, rti: usize, kids: &[InhChild]) {
    let Some(at) = q.target_list.iter().position(|t| {
        t.resjunk
            && matches!(&t.expr, Expr::Var(v) if v.varno == rti && v.varattno == -6 && v.varlevelsup == 0)
            && (t.resname.as_deref())
                .and_then(|n| n.strip_prefix("tableoid"))
                .is_some_and(|n| n.parse::<usize>().is_ok())
    }) else {
        return;
    };
    let id = q.target_list[at].resname.as_deref().unwrap()["tableoid".len()..].to_string();
    let has = |name: &str| {
        (q.target_list.iter()).any(|t| t.resjunk && t.resname.as_deref() == Some(name))
    };
    let foreign = |c: &InhChild| cat.rel(c.relid).is_some_and(|r| r.relkind == b'f');
    let mut add = Vec::new();
    let (ctid, wholerow) = (format!("ctid{id}"), format!("wholerow{id}"));
    if kids.iter().any(|c| !foreign(c)) && !has(&ctid) {
        add.push((var(rti, -1, crate::exec::typeio::oid::TID, -1, 0), ctid));
    }
    if kids.iter().any(foreign) && !has(&wholerow) {
        let RteKind::Relation { relid, .. } = q.rte(rti).kind else {
            return;
        };
        add.push((super::foreign_copy_mark(cat, relid, rti), wholerow.clone()));
    }
    q.target_list.splice(
        at..at,
        add.into_iter().map(|(expr, name)| TargetEntry {
            expr,
            resno: 0,
            resname: Some(name),
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: true,
        }),
    );
    super::renumber_junk(&mut q.target_list);
    // the parent's whole row, where the level joins: computed at its scan
    // (stock's whole-row Var in the parent's reltarget, translated per
    // member), as wholerow.rs scan_whole_rows does for other whole rows
    let mut rels = super::Relids::default();
    (q.jointree.fromlist.iter()).for_each(|n| super::rels_of(n, &mut rels));
    if rels.len() < 2 {
        return;
    }
    if let Some(i) = (q.target_list.iter()).position(|t| {
        t.resjunk
            && t.resname.as_deref() == Some(&wholerow)
            && matches!(&t.expr, Expr::Row(r) if r.wholerow.0 == rti)
    }) {
        let row = std::mem::replace(
            &mut q.target_list[i].expr,
            crate::analyze::null_const(BOOLOID),
        );
        q.target_list[i].expr = super::wholerow::placeholder(q, rti, row);
    }
}

/// A partitioned UNION ALL leaf flattened into its appendrel: `leaf` is
/// its table with the appendrel's columns over it, `members` the range
/// table entries of its partitions among the appendrel's members. It
/// prunes them itself (`prune_append_rel_partitions` of the child
/// appendrel, a `PartitionedRelPruneInfo` of the Append).
pub(super) struct UnionPart {
    pub leaf: InhChild,
    pub members: Vec<usize>,
}

/// Per UNION ALL appendrel: its partitioned leaves.
pub(super) type UnionParts = HashMap<usize, Vec<UnionPart>>;

/// A UNION ALL appendrel parent and its leaves (each a range table index
/// and the parent's columns over it).
type UnionRel = (usize, Vec<(usize, Vec<Expr>)>);

/// The UNION ALL subqueries in `q`'s FROM that pull up into appendrels
/// ([`super::pullup::union_all_leaves`]): their leaves' tables added to the
/// range table, each with the subquery's columns as expressions over it.
/// The subquery members of the flattened UNION ALL `flat` keep their
/// entries (they are this level's already).
fn add_union_leaves(cat: &CatalogSnapshot, q: &mut Query, flat: Option<usize>) -> Vec<UnionRel> {
    let mut rels = super::Relids::default();
    (q.jointree.fromlist.iter()).for_each(|n| super::rels_of(n, &mut rels));
    let mut out = Vec::new();
    for rti in rels {
        let rte = q.rte(rti);
        let RteKind::Subquery(sq) = &rte.kind else {
            continue;
        };
        if rte.security_barrier {
            continue;
        }
        let Some(leaves) = super::pullup::union_all_leaves(cat, sq) else {
            continue;
        };
        // ponytail: a whole-row reference keeps the subquery scan
        let mut whole = false;
        walk_query(q, 0, &mut |e, d| {
            whole |= matches!(e, Expr::Var(v)
                if v.varno == rti && v.varlevelsup == d && v.varattno == 0);
            !whole
        });
        if whole {
            continue;
        }
        // the subquery members' entries first, in the UNION ALL query's
        // range table order (pull_up_simple_union_all appends its range
        // table; flatten_simple_union_all's members keep theirs), then the
        // pulled-up leaves' tables, in leaf order
        let mut order: Vec<usize> = (0..leaves.len()).collect();
        order.sort_by_key(|&i| leaves[i].member.unwrap_or(usize::MAX));
        let mut lrtis = vec![0; leaves.len()];
        for &i in &order {
            // (its permission entry stays: RelOptInfo.userid reads it)
            let mut rte = leaves[i].rte.clone();
            // a subquery member: its outer references come one level
            // closer (pull_up_simple_union_all)
            if let RteKind::Subquery(lq) = &mut rte.kind {
                adjust_query_levels(lq, -1, 1);
            }
            if flat == Some(rti)
                && let Some(m) = leaves[i].member
                && leaves.iter().filter(|l| l.member == Some(m)).count() == 1
            {
                q.rtable[m - 1] = rte;
                lrtis[i] = m;
                continue;
            }
            q.rtable.push(rte);
            lrtis[i] = q.rtable.len();
        }
        let mut kids = Vec::new();
        for (l, lrti) in leaves.into_iter().zip(lrtis) {
            // (LATERAL references are two levels up in the leaf)
            let exprs = (l.exprs.into_iter())
                .map(|mut e| {
                    set_own_varno(&mut e, lrti);
                    adjust_levels(&mut e, -2, 1);
                    super::fold_consts(cat, &mut e);
                    e
                })
                .collect();
            kids.push((lrti, exprs));
        }
        out.push((rti, kids));
    }
    out
}

/// A partitioned table's leaf partitions, in bound order, depth first.
pub(crate) fn partition_leaves(
    cat: &CatalogSnapshot,
    relid: storage::Oid,
) -> Result<Vec<storage::Oid>> {
    let key = crate::partition::part_key(cat, relid)?;
    let desc = crate::partition::part_desc(cat, &key, relid)?;
    let mut out = Vec::new();
    for (&p, &leaf) in desc.oids.iter().zip(&desc.is_leaf) {
        if leaf {
            out.push(p);
        } else {
            out.extend(partition_leaves(cat, p)?);
        }
    }
    Ok(out)
}

/// A partitioned table's partitions, in bound order, each sub-partitioned
/// one followed by its own (depth first), with whether it is one.
fn partition_tree(cat: &CatalogSnapshot, relid: storage::Oid) -> Result<Vec<(storage::Oid, bool)>> {
    let key = crate::partition::part_key(cat, relid)?;
    let desc = crate::partition::part_desc(cat, &key, relid)?;
    let mut out = Vec::new();
    for (&p, &leaf) in desc.oids.iter().zip(&desc.is_leaf) {
        out.push((p, !leaf));
        if !leaf {
            out.extend(partition_tree(cat, p)?);
        }
    }
    Ok(out)
}

/// The level's own Vars of `e` (a pulled-up leaf's) as `rti`'s.
pub(super) fn set_own_varno(e: &mut Expr, rti: usize) {
    if let Expr::Var(v) = e
        && v.varlevelsup == 0
    {
        v.varno = rti;
    }
    e.children_mut().for_each(|c| set_own_varno(c, rti));
}

/// A partition key expression's Vars (varno 1) as `rti`'s.
pub(super) fn set_varno(e: &mut Expr, rti: usize) {
    if let Expr::Var(v) = e {
        v.varno = rti;
    }
    e.children_mut().for_each(|c| set_varno(c, rti));
}

/// `make_inh_translation_list`: per parent column, the child's attnum.
pub(crate) fn translation(
    cat: &CatalogSnapshot,
    parent: storage::Oid,
    child: storage::Oid,
) -> Result<Vec<i16>> {
    let ccols = cat.columns(child);
    let cname = cat.rel(child).map_or("", |r| r.relname.as_str());
    cat.columns(parent)
        .iter()
        .map(|a| {
            if a.attisdropped {
                return Ok(0);
            }
            let same = ccols
                .get(a.attnum as usize - 1)
                .filter(|c| !c.attisdropped && c.attname == a.attname);
            let Some(c) = same.or_else(|| {
                ccols
                    .iter()
                    .find(|c| !c.attisdropped && c.attname == a.attname)
            }) else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "could not find inherited attribute \"%s\" of relation \"%s\"",
                    &a.attname,
                    cname
                ));
            };
            if c.atttypid != a.atttypid || c.atttypmod != a.atttypmod {
                return Err(error!(
                    sqlstate::INVALID_COLUMN_DEFINITION,
                    "attribute \"%s\" of relation \"%s\" does not match parent's type",
                    &a.attname,
                    cname
                ));
            }
            if c.attcollation != a.attcollation {
                return Err(error!(
                    sqlstate::INVALID_COLUMN_DEFINITION,
                    "attribute \"%s\" of relation \"%s\" does not match parent's collation",
                    &a.attname,
                    cname
                ));
            }
            Ok(c.attnum)
        })
        .collect()
}

/// Member `c` of `parent` has the parent's physical layout, dropped
/// columns included, so its row needs no conversion.
// matches src/backend/access/common/attmap.c check_attrmap_match
fn same_layout(cat: &CatalogSnapshot, parent: storage::Oid, c: &InhChild) -> bool {
    let (p, k) = (cat.columns(parent), cat.columns(c.relid));
    p.len() == k.len()
        && p.iter().zip(k).zip(&c.attmap).all(|((p, k), &m)| {
            !k.atthasmissing
                && if p.attisdropped {
                    k.attisdropped && k.attlen == p.attlen && k.attalign == p.attalign
                } else {
                    m == p.attnum
                }
        })
}

/// A parent column's attnum in the child (system columns are the same).
pub(crate) fn child_attno(c: &InhChild, attno: i16) -> i16 {
    // (a PlaceHolderVar its scan computes: the child's)
    if attno > 0 && attno < PHV_ATTNO {
        c.attmap[attno as usize - 1]
    } else {
        attno
    }
}

/// `apply_child_basequals` for a UNION ALL member: the parent's quals
/// over it, const-simplified (TRUE ones dropped, ANDs flattened, NullTests
/// of NOT NULL columns of `level`'s tables no outer join nulls, which a
/// member reads laterally: `expr_is_nonnullable`); None if one is FALSE
/// or NULL (the member is left out).
pub(super) fn union_member_quals(
    cat: &CatalogSnapshot,
    level: &Query,
    rti: usize,
    c: &InhChild,
    quals: &[Expr],
) -> Option<Vec<Expr>> {
    let mut out = Vec::new();
    for q in quals {
        let mut q = q.clone();
        translate(&mut q, rti, c);
        super::fold_consts(cat, &mut q);
        // (a table member's own NOT NULL columns; rti 0: only the AND/OR
        // simplification)
        let mut own = 0;
        match &level.rte(c.rti).kind {
            RteKind::Subquery(sub) => member_nulltests(cat, &mut q, c, level, sub),
            RteKind::Relation {
                relid,
                relkind,
                inh,
                ..
            } if !inh || *relkind == b'p' || !cat.rel(*relid).is_some_and(|r| r.relhassubclass) => {
                own = c.rti
            }
            _ => {}
        }
        super::reduce_nulltests(cat, c.relid, own, &mut q);
        match &q {
            Expr::Const(k) if k.value.as_ref().is_some_and(|d| d.as_bool()) => {}
            Expr::Const(_) => return None,
            _ => super::conjuncts(q, &mut out),
        }
    }
    Some(out)
}

/// `expr_is_nonnullable` of a Var of `q` at level 0: a NOT NULL column of
/// a table without inheritance children (preprocess_relation_rtes) that no
/// outer join of `q` nulls.
fn var_nonnullable(cat: &CatalogSnapshot, q: &Query, v: &Var) -> bool {
    let mut nulls = BTreeSet::new();
    for n in &q.jointree.fromlist {
        super::nullable(n, &mut nulls);
    }
    v.varattno > 0
        && !nulls.contains(&v.varno)
        && match q.rtable.get(v.varno.wrapping_sub(1)).map(|e| &e.kind) {
            Some(&RteKind::Relation {
                relid,
                relkind,
                inh,
                ..
            }) => {
                (!inh || relkind == b'p' || !cat.rel(relid).is_some_and(|r| r.relhassubclass))
                    && cat
                        .attribute(relid, v.varattno)
                        .is_some_and(|a| cat.att_not_null_valid(a))
            }
            _ => false,
        }
}

/// NullTests of member columns (of `sub`) that are NOT NULL columns, of
/// the member's own tables or of `level`'s it reads laterally, are
/// constant (apply_child_basequals' eval_const_expressions).
fn member_nulltests(cat: &CatalogSnapshot, e: &mut Expr, c: &InhChild, level: &Query, sub: &Query) {
    if let Expr::NullTest(n) = e
        && !n.argisrow
        && let Expr::Var(v) = &*n.arg
        && v.varno == c.rti
        && v.varlevelsup == 0
        && let Some(t) = sub.target_list.iter().find(|t| t.resno == v.varattno)
        && let Expr::Var(lv) = &t.expr
        && match lv.varlevelsup {
            0 => var_nonnullable(cat, sub, lv),
            1 => var_nonnullable(cat, level, lv),
            _ => false,
        }
    {
        *e = super::clauses::bool_const(Some(
            n.nulltesttype == parser::ast::NullTestType::IsNotNull,
        ));
        return;
    }
    // (a RESULT member's LATERAL reference)
    if let Expr::NullTest(n) = e
        && !n.argisrow
        && let Expr::Var(v) = &*n.arg
        && v.varno != c.rti
        && v.varlevelsup == 0
        && var_nonnullable(cat, level, v)
    {
        *e = super::clauses::bool_const(Some(
            n.nulltesttype == parser::ast::NullTestType::IsNotNull,
        ));
        return;
    }
    for x in e.children_mut() {
        member_nulltests(cat, x, c, level, sub);
    }
}

/// The member columns parent columns `attnos` read: their attnums, or a
/// UNION ALL member's the columns its expressions for them read.
pub(crate) fn child_attnos(c: &InhChild, attnos: &[i16]) -> Vec<i16> {
    if c.exprs.is_empty() {
        return attnos.iter().map(|&a| child_attno(c, a)).collect();
    }
    let mut out = Vec::new();
    for &a in attnos {
        let Some(e) = (a > 0).then(|| c.exprs.get(a as usize - 1)).flatten() else {
            continue;
        };
        for v in e.vars() {
            if v.varno == c.rti && v.varlevelsup == 0 && !out.contains(&v.varattno) {
                out.push(v.varattno);
            }
        }
    }
    out
}

/// `adjust_appendrel_attrs`: `e` over parent `rti`'s columns, over child
/// `c`'s instead.
/// `restriction_is_always_true` / `restriction_is_always_false` of a
/// member's copy of a qual (`Some(true)` / `Some(false)`): NullTests of
/// its valid NOT NULL columns, and ORs of them.
pub(super) fn member_qual_const(
    cat: &CatalogSnapshot,
    rti: usize,
    c: &InhChild,
    q: &Expr,
) -> Option<bool> {
    let mut q = q.clone();
    translate(&mut q, rti, c);
    fn walk(cat: &CatalogSnapshot, c: &InhChild, q: &Expr) -> Option<bool> {
        match q {
            Expr::NullTest(n) if !n.argisrow => match &*n.arg {
                Expr::Var(v)
                    if v.varno == c.rti
                        && v.varlevelsup == 0
                        && v.varattno > 0
                        && cat
                            .attribute(c.relid, v.varattno)
                            .is_some_and(|a| cat.att_not_null_valid(a)) =>
                {
                    Some(n.nulltesttype == parser::ast::NullTestType::IsNotNull)
                }
                _ => None,
            },
            Expr::Bool(b) if b.boolop == parser::ast::BoolExprType::Or => {
                let arms: Vec<Option<bool>> = b.args.iter().map(|a| walk(cat, c, a)).collect();
                if arms.contains(&Some(true)) {
                    Some(true)
                } else if arms.iter().all(|a| *a == Some(false)) {
                    Some(false)
                } else {
                    None
                }
            }
            _ => None,
        }
    }
    walk(cat, c, &q)
}

pub(crate) fn translate(e: &mut Expr, rti: usize, c: &InhChild) {
    if let Expr::Var(v) = e
        && v.varno == rti
        && v.varlevelsup == 0
        && let Some(x) = (v.varattno > 0)
            .then(|| c.exprs.get(v.varattno as usize - 1))
            .flatten()
    {
        *e = x.clone();
        return;
    }
    if let Expr::Var(v) = e
        && v.varno == rti
        && v.varlevelsup == 0
    {
        v.varno = c.rti;
        v.varattno = child_attno(c, v.varattno);
    }
    for k in e.children_mut() {
        translate(k, rti, c);
    }
}

/// A member table's scan as a parameterized Append needs it: its
/// `ScanRel` parts.
pub(super) struct MemberScan {
    pub c: InhChild,
    pub cols: Vec<i16>,
    pub quals: Vec<Expr>,
    pub reltarget: super::AttSet,
    pub phv_quals: Vec<Expr>,
    pub is_target: bool,
    /// A foreign member's scan (its wrapper's one path): no
    /// parameterized or index paths of `scanrel`.
    pub foreign: Option<Plan>,
}

impl MemberScan {
    pub(super) fn scanrel<'q>(&'q self, p: &'q Planner) -> super::indxpath::ScanRel<'q> {
        super::indxpath::ScanRel {
            rti: self.c.rti,
            relid: self.c.relid,
            cols: self.cols.clone(),
            qual_only: 0,
            quals: self.quals.clone(),
            reltarget: &self.reltarget,
            total_table_pages: p.total_table_pages,
            is_target: self.is_target,
            security: &p.q.rte(self.c.rti).security_quals,
            qual_level: super::qual_level(&p.q.rtable),
            phv_quals: self.phv_quals.clone(),
            advice: None,
        }
    }
}

impl Planner<'_, '_> {
    /// `set_append_rel_size` of the partitioned leaves of UNION ALL
    /// appendrel `rti` with its quals `qual`: plan-time pruning of their
    /// partitions (`prune_append_rel_partitions`), and the run-time
    /// pruning each leaf gives the Append (make_partition_pruneinfo), with
    /// its members' range table entries.
    pub(super) fn prune_union_parts(
        &mut self,
        rti: usize,
        qual: &[Expr],
    ) -> Result<Vec<(AppendPrune, Vec<usize>)>> {
        use super::partprune::{Target, prune};
        let mut out = Vec::new();
        if qual.is_empty() || !self.g.env.is_some_and(|e| e.enable.partition_pruning) {
            return Ok(out);
        }
        let Some(parts) = self.union_parts.get(&rti) else {
            return Ok(out);
        };
        let mut gone = Vec::new();
        for part in parts {
            let leaf = &part.leaf;
            let Some(mq) = union_member_quals(self.cat, self.q, rti, leaf, qual) else {
                continue;
            };
            if mq.is_empty() {
                continue;
            }
            let none = &mut |_: &Expr| unreachable!("the planner prunes with constants only");
            let p = prune(
                self.cat,
                leaf.relid,
                leaf.rti,
                &mq,
                Target::Planner,
                none,
                None,
            )?;
            let kept: Vec<usize> = (self.inh[&rti].iter())
                .filter(|c| part.members.contains(&c.rti) && p.leaves.contains(&c.relid))
                .map(|c| c.rti)
                .collect();
            gone.extend(part.members.iter().filter(|m| !kept.contains(m)));
            let rt = prune(
                self.cat,
                leaf.relid,
                leaf.rti,
                &mq,
                Target::Check,
                none,
                None,
            )?;
            if (rt.mutable || rt.exec_param) && !rt.contradictory {
                let pr = AppendPrune {
                    relid: leaf.relid,
                    rti: leaf.rti,
                    quals: mq,
                    parts: Vec::new(),
                    initial: rt.mutable,
                    exec: rt.exec_param,
                };
                out.push((pr, kept));
            }
        }
        self.inh
            .get_mut(&rti)
            .unwrap()
            .retain(|c| !gone.contains(&c.rti));
        Ok(out)
    }

    /// UNION ALL member `crti` is a RESULT one (a pulled-up FROM-less
    /// leaf): a Result of no input.
    pub(super) fn result_member(&self, crti: usize) -> bool {
        matches!(
            self.union_subs.get(&crti).map(|v| &v[..]),
            Some([(Plan::Result { child: None, .. }, _)])
        )
    }

    /// A member's scan parts: `cols` and `qual` over its columns
    /// (`set_append_rel_size`'s translated `baserestrictinfo`).
    fn member_scan(
        &self,
        rti: usize,
        c: &InhChild,
        cols: Vec<i16>,
        quals: Vec<Expr>,
    ) -> MemberScan {
        // (a PlaceHolderVar computed over the Append: the columns it reads)
        let parent: Vec<i16> = (self.upper_needed.get(&rti).into_iter().flatten())
            .flat_map(|&a| {
                match self
                    .q
                    .placeholders
                    .iter()
                    .find(|p| p.rti == rti && p.attno == a)
                {
                    Some(p) => p
                        .expr
                        .vars()
                        .iter()
                        .filter(|v| v.varno == rti)
                        .map(|v| v.varattno)
                        .collect(),
                    None => vec![a],
                }
            })
            .collect();
        let reltarget = child_attnos(c, &parent).into_iter().collect();
        MemberScan {
            c: c.clone(),
            cols,
            quals,
            reltarget,
            phv_quals: (self.phv_quals.get(&rti).into_iter().flatten())
                .map(|e| {
                    let mut e = e.clone();
                    translate(&mut e, rti, c);
                    e
                })
                .collect(),
            is_target: rti == self.q.result_relation
                || self.q.row_marks.iter().any(|m| m.rti == rti),
            foreign: None,
        }
    }

    /// Column `a` of appendrel `rti` is its whole row (or a placeholder
    /// of it the scan computes).
    fn whole_row_attno(&self, rti: usize, a: i16) -> bool {
        a == 0
            || (self.q.placeholders.iter()).any(|p| {
                (p.rti, p.attno) == (rti, a)
                    && matches!(&p.expr, Expr::Row(r) if r.wholerow.0 == rti)
            })
    }

    /// The member of `rti` that Append member plan `p` scans.
    pub(super) fn member(&self, rti: usize, p: &Plan) -> Option<&InhChild> {
        let r = crate::explain::member_rti(p)?;
        self.inh.get(&rti)?.iter().find(|c| c.rti == r)
    }

    /// The parent's columns the Append outputs, in the order stock's
    /// reltarget has them (`build_base_rel_tlists`: target list first,
    /// then the other expressions), without those only `qual` (pushed
    /// into the scans) reads.
    fn append_cols(&self, rti: usize, qual: &[Expr]) -> Vec<i16> {
        let mut out: Vec<i16> = Vec::new();
        let skip = self.q.result_relation;
        let mut add = |e: &Expr| {
            let ret = self.target_returning(e);
            for v in e.vars() {
                // (PlaceHolderVars: computed over the Append, `virtual_scan`)
                if v.varno == rti
                    && v.varlevelsup == 0
                    && v.varattno < PHV_ATTNO
                    && !(ret && v.varno == skip)
                    && !out.contains(&v.varattno)
                {
                    out.push(v.varattno);
                }
            }
        };
        let whr = self.q.jointree.quals.as_ref();
        let sec = &self.q.rte(rti).security_quals;
        // (find_lateral_references, after the target list: a LATERAL
        // subquery's references are nestloop parameters, needed above the
        // Append even when a pushed qual reads them too)
        let head = self.q.target_list.len()
            + (self.q.with_check_options.iter())
                .map(|w| w.qual.iter().count())
                .sum::<usize>()
            + self.q.returning_list.len();
        for (i, e) in self.q.exprs().into_iter().enumerate() {
            if i == head {
                for r in &self.q.rtable {
                    if let RteKind::Subquery(sq) = &r.kind {
                        super::walk_lateral(sq, &mut |x, d| {
                            if let Expr::Var(v) = x
                                && v.varlevelsup == d
                            {
                                add(&Expr::Var(Var {
                                    varlevelsup: 0,
                                    ..v.clone()
                                }));
                            }
                            true
                        });
                    }
                }
            }
            if sec.iter().any(|s| std::ptr::eq(s, e)) {
                continue;
            }
            if whr.is_some_and(|w| std::ptr::eq(w, e)) {
                let mut cs = Vec::new();
                super::conjuncts(e.clone(), &mut cs);
                // (a lone UNION ALL appendrel's own WHERE quals are all
                // pushed into it, though rewritten: `x = x` as a NOT NULL
                // test)
                let lone = self.union_rel(rti)
                    && matches!(self.q.jointree.fromlist.as_slice(), [JoinNode::Rel(r)] if *r == rti);
                cs.iter()
                    .filter(|c| !qual.contains(c))
                    .filter(|c| !(lone && c.vars().iter().all(|v| v.varno == rti)))
                    .for_each(&mut add);
            } else {
                add(e);
            }
        }
        let in_qual: Vec<i16> = qual
            .iter()
            .flat_map(|q| q.vars())
            .filter(|v| v.varno == rti && v.varlevelsup == 0)
            .map(|v| v.varattno)
            .collect();
        for &a in self.needed.get(&rti).into_iter().flatten() {
            if !out.contains(&a) && !in_qual.contains(&a) {
                out.push(a);
            }
        }
        // the expansion adds the tableoid (and a target's row identity)
        // after the rest
        let late = |a: &i16| *a == -6 || *a == -1 && rti == self.q.result_relation;
        let (early, late): (Vec<i16>, Vec<i16>) = out.into_iter().partition(|a| !late(a));
        early.into_iter().chain(late).collect()
    }

    /// `apply_scanjoin_target_to_paths` for a partitioned table: a
    /// projection over its Append is done by each partition's scan
    /// instead (the Append then returns the projected columns, `cols`
    /// empty).
    pub(super) fn push_target(&self, plan: Plan) -> Plan {
        let Plan::Result {
            tlist,
            qual,
            child: Some(c),
        } = plan
        else {
            return plan;
        };
        // a scan computing PlaceHolderVars (`virtual_scan`): the projection
        // is the scan's
        if let Plan::Append {
            apprelid,
            cols,
            children,
            ..
        } = &*c
            && qual.is_empty()
            && *apprelid > 0
            && !self.inh.contains_key(apprelid)
            && let [
                Plan::Result {
                    tlist: inner,
                    qual: iq,
                    child: Some(scan),
                },
            ] = children.as_slice()
            && iq.is_empty()
        {
            let mut ok = true;
            let tlist: Vec<Expr> = (tlist.iter().cloned())
                .map(|mut e| {
                    crate::nodes::read::map_vars(&mut e, 0, &mut |v, d| {
                        if v.varno != *apprelid || v.varlevelsup != d {
                            return None;
                        }
                        let i = cols.iter().position(|&a| a == v.varattno);
                        ok &= i.is_some();
                        Some(crate::nodes::read::level_copy(&inner[i?], d))
                    });
                    e
                })
                .collect();
            if ok {
                let mut c = (*c).clone();
                if let Plan::Append { children, cols, .. } = &mut c {
                    *cols = Vec::new();
                    *children = vec![Plan::Result {
                        tlist,
                        qual: Vec::new(),
                        child: Some(scan.clone()),
                    }];
                }
                return c;
            }
        }
        // a partitionwise join's Append (its child joins projected to the
        // parent join's columns): each child join computes the target
        // (apply_scanjoin_target_to_paths of a partitioned join relation)
        if let Plan::Append {
            apprelid: 0,
            children,
            merge,
            ..
        } = &*c
            && qual.is_empty()
            && merge.is_empty()
            && let Some(Plan::Project { layout: canon, .. }) = children.first()
            && !(tlist.len() == canon.len()
                && (tlist.iter().zip(canon)).all(|(e, &(r, a))| {
                    matches!(e, Expr::Var(v) if (v.varno, v.varattno, v.varlevelsup) == (r, a, 0))
                }))
        {
            let mut ok = true;
            let kids: Vec<Plan> = (children.iter())
                .map(|ch| {
                    let Plan::Project {
                        tlist: ct,
                        layout,
                        child,
                    } = ch
                    else {
                        ok = false;
                        return ch.clone();
                    };
                    ok &= layout == canon;
                    let tl = (tlist.iter().cloned())
                        .map(|mut e| {
                            crate::nodes::read::map_vars(&mut e, 0, &mut |v, d| {
                                if v.varlevelsup != d {
                                    return None;
                                }
                                let i = layout.iter().position(|&k| k == (v.varno, v.varattno));
                                ok &= i.is_some();
                                Some(crate::nodes::read::level_copy(ct.get(i?)?, d))
                            });
                            e
                        })
                        .collect();
                    Plan::Result {
                        tlist: tl,
                        qual: Vec::new(),
                        child: Some(child.clone()),
                    }
                })
                .collect();
            if ok {
                let mut c = *c;
                // (`exprs`: the target over the parent join, as EXPLAIN
                // shows the Append's columns: ruleutils' appendparents)
                if let Plan::Append {
                    children, exprs, ..
                } = &mut c
                {
                    *children = kids;
                    *exprs = tlist;
                }
                return c;
            }
        }
        let rti = match &*c {
            Plan::Append {
                apprelid,
                cols,
                children,
                ..
            } if *apprelid > 0
                    // (not over a sub-partitioned partition's Merge Append)
                    && !children.iter().any(|c| matches!(c, Plan::Append { .. }))
                    // (not a scan computing PlaceHolderVars)
                    && self.inh.contains_key(apprelid)
                    && qual.is_empty()
                    // a projection that only passes the columns through
                    // isn't one
                    && !(tlist.len() == cols.len()
                        && tlist.iter().zip(cols).all(|(e, &a)| {
                            matches!(e, Expr::Var(v)
                                if v.varno == *apprelid && v.varattno == a && v.varlevelsup == 0)
                        }))
                    && (matches!(
                        self.q.rte(*apprelid).kind,
                        RteKind::Relation { relkind: b'p', .. }
                    )
                    // plain inheritance: whole-row Vars (rows here) are
                    // columns each member computes, not a projection
                    || tlist.iter().all(|e| match e {
                        Expr::Var(v) => v.varno == *apprelid && v.varlevelsup == 0,
                        Expr::Row(r) => r.table_whole_row().is_some_and(|v| {
                            v.varno == *apprelid && v.varlevelsup == 0
                        }),
                        _ => false,
                    })) =>
            {
                *apprelid
            }
            _ => {
                return Plan::Result {
                    tlist,
                    qual,
                    child: Some(c),
                };
            }
        };
        let Plan::Append {
            children,
            prune,
            merge,
            ordered,
            cols,
            exprs,
            ..
        } = *c
        else {
            unreachable!()
        };
        // the Merge Append's keys: the target's columns now
        let moved: Option<Vec<SortKey>> = (merge.iter())
            .map(|k| {
                let col = match cols.get(k.col) {
                    Some(&a) => tlist.iter().position(|t| {
                        matches!(t, Expr::Var(v) if v.varno == rti && v.varattno == a && v.varlevelsup == 0)
                    }),
                    None => {
                        let e = exprs.get(k.col - cols.len())?;
                        tlist.iter().position(|t| t == e)
                    }
                }?;
                Some(SortKey { col, ..k.clone() })
            })
            .collect();
        let Some(moved) = moved else {
            let c = Plan::Append {
                children,
                apprelid: rti,
                relid: self.q.rte_relid(rti),
                cols,
                prune,
                merge,
                exprs,
                ordered,
                parallel: 0,
                aware: None,
            };
            return Plan::Result {
                tlist,
                qual,
                child: Some(Box::new(c)),
            };
        };
        let children = children
            .into_iter()
            .zip(&self.inh[&rti])
            .map(|(scan, ic)| {
                // (a descending ordered Append has them backwards)
                let ic = self.member(rti, &scan).unwrap_or(ic);
                // (a PlaceHolderVar the member's scan computes,
                // `virtual_scan`: its expression there)
                let inner = match &scan {
                    Plan::Result {
                        tlist: inner,
                        child: Some(_),
                        ..
                    } if inner.len() == cols.len() => &inner[..],
                    _ => &[],
                };
                let tlist: Vec<Expr> = (tlist.iter())
                    .map(|e| {
                        let mut e = e.clone();
                        translate(&mut e, rti, ic);
                        crate::nodes::read::map_vars(&mut e, 0, &mut |v, d| {
                            if v.varno != ic.rti || v.varlevelsup != d || v.varattno < PHV_ATTNO {
                                return None;
                            }
                            let i = cols.iter().position(|&a| a == v.varattno)?;
                            Some(crate::nodes::read::level_copy(inner.get(i)?, d))
                        });
                        e
                    })
                    .collect();
                // (a gating Result's quals stay: create_projection_plan
                // gives it the target)
                let (scan, gate) = match scan {
                    s @ Plan::Result { child: Some(_), .. } => strip_results(s),
                    // a member sorted for the Merge Append or ordered
                    // Append: projected below its Sort, which then sorts on
                    // the projected columns (the target is applied to the
                    // member's paths before the Append is built)
                    Plan::Sort {
                        keys,
                        exprs,
                        presorted,
                        child,
                    } => {
                        let layout = child.layout();
                        let pos = |e: &Expr| tlist.iter().position(|t| t == e);
                        let moved: Option<Vec<SortKey>> = (keys.iter())
                            .map(|k| {
                                let col = match layout.get(k.col) {
                                    // (a member's projection below the Sort:
                                    // the expression it sorts on, `(b.a + 1)`
                                    // of a UNION ALL leaf)
                                    Some(_) if let Plan::Result { tlist: ct, .. } = &*child => {
                                        match &ct[k.col] {
                                            Expr::Var(c) => tlist.iter().position(|t| {
                                                matches!(t, Expr::Var(v) if (v.varno, v.varattno, v.varlevelsup) == (c.varno, c.varattno, c.varlevelsup))
                                            }),
                                            e => pos(e),
                                        }
                                    }
                                    Some(&(r, a)) => tlist.iter().position(|t| {
                                        matches!(t, Expr::Var(v) if v.varno == r && v.varattno == a && v.varlevelsup == 0)
                                    }),
                                    None => pos(exprs.get(k.col - layout.len())?),
                                }?;
                                Some(SortKey { col, ..k.clone() })
                            })
                            .collect();
                        let Some(keys) = moved else {
                            return Plan::Result {
                                tlist,
                                qual: Vec::new(),
                                child: Some(Box::new(Plan::Sort {
                                    keys,
                                    exprs,
                                    presorted,
                                    child,
                                })),
                            };
                        };
                        let (child, gate) = strip_results(*child);
                        return Plan::Sort {
                            keys,
                            exprs: Vec::new(),
                            presorted,
                            child: Box::new(Plan::Result {
                                tlist,
                                qual: gate,
                                child: Some(Box::new(child)),
                            }),
                        };
                    }
                    s => (s, Vec::new()),
                };
                Plan::Result {
                    tlist,
                    qual: gate,
                    child: Some(Box::new(scan)),
                }
            })
            .collect();
        Plan::Append {
            children,
            apprelid: rti,
            relid: self.q.rte_relid(rti),
            cols: Vec::new(),
            prune,
            merge: moved,
            exprs: tlist,
            ordered,
            parallel: 0,
            aware: None,
        }
    }

    /// The subquery members of UNION ALL appendrel `rti` planned with
    /// the parent's quals over them (`set_append_rel_size` →
    /// `set_subquery_pathlist` of each member: quals pushed into the
    /// subquery where safe, else the scan's filter), into `union_subs`;
    /// the values a nested loop above must supply (LATERAL references).
    /// A DISTINCT member is also planned sorted on its DISTINCT columns
    /// when the query could use an order (the subquery's sorted path).
    pub(super) fn plan_subquery_members(
        &mut self,
        rti: usize,
        qual: &[Expr],
    ) -> Result<Vec<(usize, Expr)>> {
        let q = self.q;
        // the parent's whole row read above: each member's scan returns
        // its own (use_physical_tlist refuses whole-row Vars)
        let whole = (self.upper_needed.get(&rti).into_iter().flatten())
            .any(|&a| self.whole_row_attno(rti, a));
        let ordered = !q.sort_clause.is_empty()
            || !q.distinct_clause.is_empty()
            || !q.group_clause.is_empty()
            || self.join_wants.contains_key(&rti);
        // set_subquery_pathlist: the parent's tuple_fraction goes down when
        // it has no joining, aggregation or sorting to do
        let limit = (q.limit_count.is_some() || q.limit_offset.is_some())
            .then(|| super::cost::limit_args(q.limit_offset.as_ref(), q.limit_count.as_ref()))
            .filter(|l| {
                l.1.is_some()
                    && !q.has_aggs
                    && q.group_clause.is_empty()
                    && q.grouping_sets.is_empty()
                    && q.having_qual.is_none()
                    && q.distinct_clause.is_empty()
                    && q.sort_clause.is_empty()
                    && matches!(q.jointree.fromlist.as_slice(), [JoinNode::Rel(r)] if *r == rti)
            });
        let mut params: Vec<(usize, Expr)> = Vec::new();
        for (k, mut c) in self.inh[&rti].clone().into_iter().enumerate() {
            let rte = q.rte(c.rti);
            let RteKind::Subquery(sub) = &rte.kind else {
                // a table member's LATERAL references
                let lat = super::lateral_params(self.g, c.exprs.iter_mut(), c.rti);
                if !lat.is_empty() {
                    params.extend(lat);
                    self.inh.get_mut(&rti).expect("appendrel")[k].exprs = c.exprs;
                }
                continue;
            };
            // a RESULT member (a pulled-up FROM-less leaf): a Result
            // computing its columns (its LATERAL references the
            // parameters a nested loop above sets), the quals its One-Time
            // Filter
            if sub.jointree.fromlist.is_empty()
                && sub.jointree.quals.is_none()
                && super::sublinks::is_simple(self.cat, sub)
                && !c.exprs.is_empty()
                && c.exprs
                    .iter()
                    .all(|e| e.vars().iter().all(|v| v.varno != c.rti))
            {
                // (its sublinks become this level's SubPlans:
                // EXPRKIND_APPINFO)
                for e in &mut c.exprs {
                    super::convert_sublinks(self.g, e, false)?;
                }
                self.inh.get_mut(&rti).expect("appendrel")[k].exprs = c.exprs.clone();
                let mut mq = union_member_quals(self.cat, q, rti, &c, qual).unwrap_or_default();
                let lat = super::lateral_params(self.g, c.exprs.iter_mut().chain(&mut mq), c.rti);
                if !lat.is_empty() {
                    params.extend(lat);
                    self.inh.get_mut(&rti).expect("appendrel")[k].exprs = c.exprs.clone();
                }
                // (create_resultscan_plan: the volatile quals are its own
                // resconstantqual, under the others' gating Result)
                let (vol, one): (Vec<Expr>, Vec<Expr>) =
                    (mq.into_iter()).partition(|e| super::cost::func_volatility(self.cat, e, b'v'));
                let plan = match (one.is_empty(), vol.is_empty()) {
                    (false, false) => Plan::Result {
                        tlist: Vec::new(),
                        qual: one,
                        child: Some(Box::new(Plan::Result {
                            tlist: Vec::new(),
                            qual: vol,
                            child: None,
                        })),
                    },
                    _ => Plan::Result {
                        tlist: Vec::new(),
                        qual: if vol.is_empty() { one } else { vol },
                        child: None,
                    },
                };
                self.union_subs.insert(c.rti, vec![(plan, Vec::new())]);
                continue;
            }
            let mq = union_member_quals(self.cat, q, rti, &c, qual).unwrap_or_default();
            // its columns' LATERAL references (a pulled-up leaf's
            // expressions over the subquery)
            let lat = super::lateral_params(self.g, c.exprs.iter_mut(), c.rti);
            if !lat.is_empty() {
                self.inh.get_mut(&rti).expect("appendrel")[k].exprs = c.exprs.clone();
                params.extend(lat.iter().cloned());
            }
            let (sub, mq, run_conds) = super::push_into_subquery(
                self.cat,
                c.rti,
                sub,
                mq,
                false,
                true,
                self.g.level_dead.last_mut().expect("level"),
            );
            let mut sorted = sub.clone();
            sorted.sort_clause = sub.distinct_clause.clone();
            let variants = match ordered
                && !sub.distinct_clause.is_empty()
                && sub.sort_clause.is_empty()
                && sub.limit_count.is_none()
                && sub.limit_offset.is_none()
            {
                true => vec![sub, sorted],
                false => vec![sub],
            };
            let mut paths: Vec<(Plan, Vec<super::indxpath::PathKey>)> = Vec::new();
            for sub in variants {
                self.g.choose_plan_name(&rte.eref.aliasname, false);
                self.g.run_conds = run_conds.clone();
                self.g.limit_hint = limit;
                let (child, pp, level) = super::plan_child(self.g, &sub)?;
                self.g.level_subs.last_mut().expect("level").push(level);
                let mut pp: Vec<(usize, Expr)> = pp.into_iter().map(|(e, id)| (id, e)).collect();
                let mut mq = mq.clone();
                for (id, e) in super::lateral_params(self.g, mq.iter_mut(), c.rti) {
                    match pp.iter().chain(&lat).find(|(_, x)| *x == e) {
                        Some(&(same, _)) => {
                            (mq.iter_mut()).for_each(|q| super::renumber_param(q, id, same))
                        }
                        None => pp.push((id, e)),
                    }
                }
                // its order: the ORDER BY, or a sorted DISTINCT's columns
                let mut keyed = sub.clone();
                if keyed.sort_clause.is_empty() && is_unique(&child) {
                    keyed.sort_clause = keyed.distinct_clause.clone();
                }
                let keys = self.subquery_pathkeys(c.rti, &keyed);
                // (the sorted plan when the cheapest is already sorted)
                if paths.iter().any(|(_, k)| *k == keys) {
                    continue;
                }
                let plan = Plan::SubqueryScan {
                    scanrelid: c.rti,
                    ncols: sub.target_list.iter().filter(|t| !t.resjunk).count(),
                    child: Box::new(child),
                    qual: mq,
                    level: Some(level),
                    projects: whole
                        || sub.target_list.iter().any(|t| t.resjunk)
                        || !sub.row_marks.is_empty(),
                    wholerow: whole,
                };
                if paths.is_empty() {
                    params.extend(pp);
                }
                paths.push((plan, keys));
            }
            self.union_subs.insert(c.rti, paths);
        }
        Ok(params)
    }

    /// An inheritance parent's scan: an Append of its member tables'
    /// scans, each with the pushed-down quals translated
    /// (`set_append_rel_size` + `create_append_plan`). A scan that reads
    /// columns only for its quals projects them away (a `Result`).
    pub(super) fn inherited_scan(&self, rti: usize, qual: Vec<Expr>) -> Result<Plan> {
        Ok(self
            .inherited_scans(rti, qual, None, None)?
            .0
            .swap_remove(0))
    }

    /// [`Planner::inherited_scan`] and, with `order` (the ORDER BY's
    /// pathkeys and sort clauses), its Merge Appends after
    /// (`generate_orderedappend_paths`): each member's cheapest path
    /// sorted on them (the cheapest total, then if different the
    /// cheapest startup), else its cheapest path sorted. ponytail: only
    /// keys that are the parent's columns; no partial (incremental)
    /// orders; no ordered plain Append for ordered partitions.
    pub(super) fn inherited_scans(
        &self,
        rti: usize,
        qual: Vec<Expr>,
        order: Option<(&super::indxpath::Want, &[SortGroupClause])>,
        mut scans: Option<&mut Vec<MemberScan>>,
    ) -> Result<(Vec<Plan>, Option<Plan>)> {
        let cols = self.append_cols(rti, &qual);
        let mut read = cols.clone();
        for &a in self.needed.get(&rti).into_iter().flatten() {
            if !read.contains(&a) {
                read.push(a);
            }
        }
        if read.contains(&0) {
            return Err(crate::analyze::not_supported(
                "whole-row references to an inheritance parent",
            ));
        }
        let qual = super::order_qual_clauses(
            self.cat,
            qual,
            &self.q.rte(rti).security_quals,
            super::qual_level(&self.q.rtable),
        );
        let mut sample = self.q.rte(rti).tablesample.clone();
        if let Some(ts) = &mut sample {
            ts.fract = Some(self.sample_fract(ts));
        }
        // the Merge Append's keys: the ORDER BY's columns among `cols`,
        // or expressions over them each member computes after its columns
        // (prepare_sort_from_pathkeys's resjunk sort columns, the EC
        // members translated per child as add_child_rel_equivalences does)
        let (mut merge, mut mexprs) = (Vec::new(), Vec::<Expr>::new());
        if let Some((w, clauses)) = order
            && w.pathkeys.len() == clauses.len()
        {
            for (pk, sc) in w.pathkeys.iter().zip(clauses) {
                let col = match &pk.expr {
                    Expr::Var(v) if v.varno == rti && v.varlevelsup == 0 => {
                        cols.iter().position(|&a| a == v.varattno)
                    }
                    e if e.has_vars()
                        && (e.vars().iter()).all(|v| {
                            v.varno == rti && v.varlevelsup == 0 && cols.contains(&v.varattno)
                        })
                        && {
                            let mut ok = true;
                            walk_expr(e, 0, &mut |x, _| {
                                ok &= !matches!(
                                    x,
                                    Expr::SubPlan(_)
                                        | Expr::SubLink(_)
                                        | Expr::Aggref(_)
                                        | Expr::WindowFunc(_)
                                ) && !crate::tablecmds::is_volatile(self.cat, x);
                                ok
                            });
                            ok
                        } =>
                    {
                        let i = mexprs.iter().position(|x| x == e).unwrap_or_else(|| {
                            mexprs.push(e.clone());
                            mexprs.len() - 1
                        });
                        Some(cols.len() + i)
                    }
                    _ => None,
                };
                let Some(col) = col else {
                    merge.clear();
                    mexprs.clear();
                    break;
                };
                merge.push(super::sort_key(
                    self.cat,
                    sc,
                    col,
                    Some(pk.expr.collation()),
                )?);
            }
        }
        // generate_orderedappend_paths: partitions in key order make a
        // plain Append ordered (backwards for the descending order)
        let mut want = order.map(|o| o.0).filter(|w| !w.pathkeys.is_empty());
        let (mut asc, mut desc) = (false, false);
        let (mut nested, mut in_order) = (Vec::new(), Vec::new());
        // (asc, desc): partition pathkeys `pk` (cut short: `partial`) give
        // order `wanted` forwards or backwards
        let direction = |pk: &[super::indxpath::PathKey],
                         partial: bool,
                         wanted: &[super::indxpath::PathKey]| {
            let within = |a: &[super::indxpath::PathKey], b: &[super::indxpath::PathKey]| {
                a.len() <= b.len() && a == &b[..a.len()]
            };
            let fits = |pp: &[super::indxpath::PathKey]| {
                within(wanted, pp) || (!partial && within(pp, wanted))
            };
            let flipped: Vec<_> = (pk.iter())
                .map(|k| super::indxpath::PathKey {
                    reverse: !k.reverse,
                    nulls_first: !k.nulls_first,
                    ..k.clone()
                })
                .collect();
            let asc = fits(pk);
            (asc, !asc && fits(&flipped))
        };
        if let Some(w) = want
            && let Some((pk, partial, subs)) = self.partition_pathkeys(rti, &qual, &w.pathkeys)?
            // (a sub-partitioned partition's Merge Append needs keys)
            && (subs.is_empty() || !merge.is_empty())
        {
            (asc, desc) = direction(&pk, partial, &w.pathkeys);
            // a sub-partitioned partition in key order too: its own
            // ordered Append (generate_orderedappend_paths of the child)
            let mids = self.inh_mid.get(&rti).map_or(&[][..], |m| &m[..]);
            for &o in &subs {
                let Some(mid) = mids.iter().find(|m| m.relid == o) else {
                    continue;
                };
                let mut keys = w.pathkeys.clone();
                keys.iter_mut()
                    .for_each(|k| translate(&mut k.expr, rti, mid));
                if let Some((pk2, partial2, subs2)) =
                    self.part_order(o, mid.rti, rti, &[], &keys)?
                    && subs2.is_empty()
                    && direction(&pk2, partial2, &keys) == (asc, desc)
                {
                    in_order.push(o);
                }
            }
            nested = subs;
        }
        // (an ordered Append's members sort on expressions themselves,
        // unless a nested Merge Append needs them)
        if (asc || desc) && !mexprs.is_empty() && nested.iter().all(|o| in_order.contains(o)) {
            merge.clear();
            mexprs.clear();
        }
        if merge.is_empty() && !asc && !desc {
            want = None;
        }
        let members = self.inh[&rti]
            .iter()
            .map(|c| {
                // a subquery member: its planned scan, projected to the
                // parent's columns
                if let Some(subs) = self.union_subs.get(&c.rti) {
                    let tlist: Vec<Expr> = cols
                        .iter()
                        .map(|&a| c.exprs[a as usize - 1].clone())
                        .collect();
                    let project = |sub: &Plan| {
                        let ncols = match sub {
                            Plan::SubqueryScan { ncols, .. } => ncols,
                            Plan::Result { qual, child, .. } => {
                                return Plan::Result {
                                    tlist: tlist.clone(),
                                    qual: qual.clone(),
                                    child: child.clone(),
                                };
                            }
                            _ => unreachable!("subquery member"),
                        };
                        let exact = tlist.len() == *ncols
                            && (tlist.iter().zip(1..)).all(|(e, i)| {
                                matches!(e, Expr::Var(v) if v.varno == c.rti && v.varattno == i)
                            });
                        let mut plan = sub.clone();
                        if !exact {
                            plan = Plan::Result {
                                tlist: tlist.clone(),
                                qual: Vec::new(),
                                child: Some(Box::new(plan)),
                            };
                            super::mark_projecting_scan(&mut plan, false);
                        }
                        plan
                    };
                    let paths: Vec<_> = (subs.iter())
                        .map(|(p, k)| (project(p), k.clone()))
                        .collect();
                    let partial = paths
                        .first()
                        .and_then(|(p, _)| super::parallel::ungather(self.cat, p));
                    return Ok((paths, partial));
                }
                // (the target's `wholerow` a member reads whole: all its
                // columns)
                let rowid = (rti == self.q.result_relation)
                    .then(|| rowid_attno(self.q))
                    .flatten()
                    .filter(|a| self.upper_needed.get(&rti).is_some_and(|s| s.contains(a)))
                    .filter(|_| rowid_wholerow(self.cat, self.q.command_type, c.relid));
                let mut cols0 = child_attnos(c, &read);
                // (the parent's whole row: a member laid out like the
                // parent keeps its dropped columns' values in it, no
                // conversion needed: check_attrmap_match)
                let table_row = |a: &i16| {
                    (self.q.placeholders.iter()).any(|p| {
                        (p.rti, p.attno) == (rti, *a)
                            && matches!(&p.expr, Expr::Row(r)
                                if r.table_whole_row().is_some_and(|v| v.varno == rti))
                    })
                };
                if c.exprs.is_empty()
                    && (self.upper_needed.get(&rti).into_iter().flatten()).any(table_row)
                    && same_layout(self.cat, self.q.rte_relid(rti), c)
                {
                    let cols = self.cat.columns(c.relid);
                    cols0.extend(cols.iter().filter(|a| a.attisdropped).map(|a| a.attnum));
                }
                if rowid.is_some() {
                    for a in self.cat.columns(c.relid).iter().filter(|a| !a.attisdropped) {
                        if !cols0.contains(&a.attnum) {
                            cols0.push(a.attnum);
                        }
                    }
                }
                let qual0 = match c.exprs.is_empty() {
                    true => (qual.iter())
                        .filter(|q| member_qual_const(self.cat, rti, c, q) != Some(true))
                        .map(|q| {
                            let mut q = q.clone();
                            translate(&mut q, rti, c);
                            q
                        })
                        .collect(),
                    false => {
                        union_member_quals(self.cat, self.q, rti, c, &qual).unwrap_or_default()
                    }
                };
                let lock = self.lock_clause(rti);
                // (a foreign member's reltarget: not the columns only its
                // quals read)
                let mut target: Vec<i16> = (read.iter().copied())
                    .filter(|&a| !self.scan_only.contains(&(rti, a)))
                    .collect();
                // (the parent's whole row: the member's, all its columns;
                // adjust_appendrel_attrs of a whole-row Var)
                // (or a placeholder of it the scan computes)
                let whole = |a: &i16| self.whole_row_attno(rti, *a);
                // (not the target's in RETURNING: that reads the row the
                // modify returns)
                let mut row_ref = false;
                let ret = |e: &Expr| {
                    rti == self.q.result_relation
                        && (self.q.returning_list.iter()).any(|t| std::ptr::eq(&t.expr, e))
                };
                for e in self.q.exprs().into_iter().filter(|e| !ret(e)) {
                    walk_expr(e, 0, &mut |e, d| {
                        row_ref |=
                            matches!(e, Expr::Row(r) if r.wholerow.0 == rti && r.wholerow.2 == d);
                        !row_ref
                    });
                }
                if row_ref
                    || self
                        .upper_needed
                        .get(&rti)
                        .is_some_and(|s| s.iter().any(|a| whole(a) || table_row(a)))
                    || rowid.is_some()
                {
                    target.push(0);
                }
                let (qual0, fdw) = super::super::fdw::scan_node(
                    self.cat,
                    self.g.env.and_then(|e| e.fdw.as_deref()),
                    (c.rti, c.relid),
                    &child_attnos(c, &target),
                    qual0,
                    lock,
                    // (a member reads as its parent unless it has its own
                    // permission entry, a UNION ALL leaf's: build_simple_rel)
                    (self.q.rte(c.rti).perm.as_ref())
                        .or(self.q.rte(rti).perm.as_ref())
                        .map_or(0, |p| p.check_as),
                )?;
                let seq = Plan::SeqScan {
                    parallel: 0,
                    scanrelid: c.rti,
                    relid: c.relid,
                    cols: cols0,
                    qual_only: 0,
                    qual: qual0,
                    sample: sample.clone(),
                    fdw,
                };
                if let (
                    Some(out),
                    Plan::SeqScan {
                        cols,
                        qual,
                        sample: None,
                        fdw,
                        ..
                    },
                ) = (scans.as_deref_mut(), &seq)
                {
                    let mut m = self.member_scan(rti, c, cols.clone(), qual.clone());
                    if let Some(f) = fdw {
                        m.quals.extend(f.remote.iter().cloned());
                        m.foreign = Some(seq.clone());
                    }
                    out.push(m);
                }
                let partial = self.member_partial(rti, c, &seq)?;
                let scan_cols = match &seq {
                    Plan::SeqScan { cols, .. } => cols.clone(),
                    _ => Vec::new(),
                };
                let paths = self.member_paths(rti, c, seq, want)?;
                // a UNION ALL member computes the parent's columns
                let computed: Vec<Expr> = (cols.iter())
                    .filter(|_| !c.exprs.is_empty())
                    .map(|&a| c.exprs[a as usize - 1].clone())
                    .collect();
                let passes = computed.len() == scan_cols.len()
                    && (computed.iter().zip(&scan_cols)).all(
                        |(e, &a)| matches!(e, Expr::Var(v) if v.varno == c.rti && v.varattno == a),
                    );
                if c.exprs.is_empty() && read.len() == cols.len() || !c.exprs.is_empty() && passes {
                    return Ok((paths, partial));
                }
                let tlist: Vec<Expr> = match c.exprs.is_empty() {
                    false => computed,
                    true => cols
                        .iter()
                        .map(|&a| {
                            let attno = child_attno(c, a);
                            let att = self.cat.attribute(c.relid, attno);
                            var(
                                c.rti,
                                attno,
                                att.map_or(0, |a| a.atttypid),
                                att.map_or(-1, |a| a.atttypmod),
                                att.map_or(0, |a| a.attcollation),
                            )
                        })
                        .collect(),
                };
                let project = |scan| Plan::Result {
                    tlist: tlist.clone(),
                    qual: Vec::new(),
                    child: Some(Box::new(scan)),
                };
                Ok((
                    (paths.into_iter())
                        .map(|(scan, keys)| (project(scan), keys))
                        .collect(),
                    partial.map(project),
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        // the pseudoconstants: a gating Result over each member's paths
        let gate = self.gates.get(&rti).map_or(&[][..], |g| &g[..]);
        let members: Vec<_> = (members.into_iter().zip(&self.inh[&rti]))
            .map(|((paths, partial), c)| {
                let paths = (paths.into_iter())
                    .map(|(p, k)| (self.gated(c, p, gate), k))
                    .collect::<Vec<_>>();
                (paths, partial.map(|p| self.gated(c, p, gate)))
            })
            .collect();
        let (members, partials): (Vec<_>, Vec<_>) = members.into_iter().unzip();
        // (set_rel_consider_parallel: they're the parent's restrictions)
        let par_qual: Vec<Expr> = qual.iter().chain(gate).cloned().collect();
        let partial = self.partial_append(
            rti,
            &par_qual,
            members.iter().map(|m| &m[0].0).collect(),
            partials,
            &cols,
        );
        let append = |children: Vec<Plan>, merge: Vec<SortKey>, ordered| Plan::Append {
            parallel: 0,
            aware: None,
            children,
            apprelid: rti,
            relid: self.q.rte_relid(rti),
            cols: cols.clone(),
            prune: Vec::new(),
            merge,
            exprs: Vec::new(),
            ordered,
        };
        let mut out = vec![append(
            members.iter().map(|m| m[0].0.clone()).collect(),
            Vec::new(),
            false,
        )];
        let (Some(w), Some(est)) = (want, self.estimator()) else {
            return Ok((out, partial));
        };
        let member_keys = |c| {
            let mut keys = w.pathkeys.clone();
            keys.iter_mut().for_each(|k| translate(&mut k.expr, rti, c));
            keys
        };
        // add_paths_to_append_rel's all_child_pathkeys: only orders some
        // member has a path for are tried (truncate_useless_pathkeys: the
        // order's prefix a path has); a prefix one's Merge Append under an
        // Incremental Sort to the whole order
        let full = w.pathkeys.len();
        let mut lens: Vec<usize> = Vec::new();
        for (c, paths) in self.inh[&rti].iter().zip(&members) {
            let keys = member_keys(c);
            for (_, pk) in paths {
                let n = (keys.iter().zip(pk)).take_while(|(a, b)| a == b).count();
                if n > 0 && !lens.contains(&n) {
                    lens.push(n);
                }
            }
        }
        let en = self.g.env.map(|e| e.enable).unwrap_or_default();
        lens.retain(|&n| n == full || (!merge.is_empty() && en.incremental_sort));
        lens.sort_unstable_by(|a, b| b.cmp(a));
        for len in lens {
            let Some((total, startup)) = self.ordered_members(
                rti,
                &cols,
                &members,
                (w, order, len),
                (&merge, &mexprs, asc || desc),
                &est,
            )?
            else {
                continue;
            };
            let keys = (&merge[..len.min(merge.len())], &mexprs[..]);
            let subs = (&nested[..], &in_order[..], desc);
            let (total, startup) = match nested.is_empty() {
                true => (total, startup),
                false => (
                    self.nest_subpartitions(rti, &cols, subs, total, keys)?,
                    self.nest_subpartitions(rti, &cols, subs, startup, keys)?,
                ),
            };
            let differ = total != startup;
            let keys = if asc || desc {
                Vec::new()
            } else {
                merge[..len].to_vec()
            };
            for mut children in [Some(total), differ.then_some(startup)]
                .into_iter()
                .flatten()
            {
                if desc {
                    children.reverse();
                }
                let mut a = append(children, keys.clone(), asc || desc);
                if let Plan::Append { exprs, .. } = &mut a {
                    exprs.clone_from(&mexprs);
                }
                if len < full {
                    a = Plan::Sort {
                        keys: merge.clone(),
                        exprs: Vec::new(),
                        presorted: len,
                        child: Box::new(a),
                    };
                }
                out.push(a);
            }
        }
        Ok((out, partial))
    }

    /// matches createplan.c create_gating_plan: member plan `p` of `c`
    /// under a Result checking pseudoconstants `gate`, returning `p`'s
    /// columns (a childless Result takes them itself).
    fn gated(&self, c: &InhChild, p: Plan, gate: &[Expr]) -> Plan {
        if gate.is_empty() {
            return p;
        }
        let tlist = match p {
            Plan::Result {
                tlist,
                qual,
                child: None,
            } => {
                // (a RESULT member's own one-time quals stay under it)
                let child = (!qual.is_empty()).then(|| {
                    Box::new(Plan::Result {
                        tlist: Vec::new(),
                        qual,
                        child: None,
                    })
                });
                return Plan::Result {
                    tlist,
                    qual: gate.to_vec(),
                    child,
                };
            }
            // (a projection's columns)
            Plan::Result { ref tlist, .. } => (tlist.iter().zip(1..))
                .map(|(e, a)| var(RESULT_VARNO, a, e.typ(), e.typmod(), e.collation()))
                .collect(),
            _ => (p.layout().into_iter())
                .map(|(r, a)| match &self.q.rte(r).kind {
                    RteKind::Subquery(sub) => {
                        let e = &sub.target_list[a as usize - 1].expr;
                        var(r, a, e.typ(), e.typmod(), e.collation())
                    }
                    _ => {
                        let att = self.cat.attribute(c.relid, a);
                        var(
                            r,
                            a,
                            att.map_or(0, |a| a.atttypid),
                            att.map_or(-1, |a| a.atttypmod),
                            att.map_or(0, |a| a.attcollation),
                        )
                    }
                })
                .collect(),
        };
        Plan::Result {
            tlist,
            qual: gate.to_vec(),
            child: Some(Box::new(p)),
        }
    }

    /// Each member's cheapest total and cheapest startup plan sorted on
    /// the first `len` of the order `w` (`generate_orderedappend_paths`):
    /// a path with that order, else its cheapest sorted (an ordered
    /// Append's: computing expression keys); None if one can't be.
    #[allow(clippy::type_complexity)]
    fn ordered_members(
        &self,
        rti: usize,
        cols: &[i16],
        members: &[Vec<(Plan, Vec<super::indxpath::PathKey>)>],
        (w, order, len): (
            &super::indxpath::Want,
            Option<(&super::indxpath::Want, &[SortGroupClause])>,
            usize,
        ),
        (merge, mexprs, ordered): (&[SortKey], &[Expr], bool),
        est: &crate::explain::Estimator<'_>,
    ) -> Result<Option<(Vec<Plan>, Vec<Plan>)>> {
        let en = self.g.env.map(|e| e.enable).unwrap_or_default();
        let (mut total, mut startup) = (Vec::new(), Vec::new());
        for (c, paths) in self.inh[&rti].iter().zip(members) {
            let mut keys = w.pathkeys[..len].to_vec();
            keys.iter_mut().for_each(|k| translate(&mut k.expr, rti, c));
            let keyed;
            let paths = match mexprs.is_empty() {
                true => paths,
                false => {
                    keyed = (paths.iter())
                        .map(|(p, k)| {
                            (
                                self.with_key_cols(rti, c, cols, mexprs, p.clone()),
                                k.clone(),
                            )
                        })
                        .collect::<Vec<_>>();
                    &keyed
                }
            };
            let sorted: Vec<(&Plan, (u32, f64, f64))> = (paths.iter())
                .filter(|(_, pk)| pk.len() >= keys.len() && pk[..keys.len()] == keys[..])
                .map(|(p, _)| {
                    let e = est.est(p, super::LVL);
                    (p, (super::tree_disabled(p, &en), e.total, e.startup))
                })
                .collect();
            // an ordered Append's member without a sorted path: sorted,
            // computing expression keys (prepare_sort_from_pathkeys)
            let mut expr_sort = None;
            if merge.is_empty()
                && ordered
                && let Some((_, clauses)) = order
                && clauses.len() == keys.len()
            {
                let (mut sk, mut exprs) = (Vec::new(), Vec::new());
                for (pk, sc) in keys.iter().zip(clauses) {
                    let col = match &pk.expr {
                        Expr::Var(v) if v.varno == c.rti && v.varlevelsup == 0 => {
                            cols.iter().position(|&a| child_attno(c, a) == v.varattno)
                        }
                        _ => None,
                    };
                    let col = col.unwrap_or_else(|| {
                        exprs.push(pk.expr.clone());
                        cols.len() + exprs.len() - 1
                    });
                    sk.push(super::sort_key(
                        self.cat,
                        sc,
                        col,
                        Some(pk.expr.collation()),
                    )?);
                }
                expr_sort = Some((sk, exprs));
            }
            let by = |i: usize| {
                let best = (sorted.iter()).min_by(|a, b| {
                    let (x, y) = (a.1, b.1);
                    let (x, y) = if i == 0 {
                        ((x.0, x.1, x.2), (y.0, y.1, y.2))
                    } else {
                        ((x.0, x.2, x.1), (y.0, y.2, y.1))
                    };
                    x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal)
                });
                match best {
                    Some(s) => Some(s.0.clone()),
                    // an ordered Append's member: its Sort computes
                    // expression keys
                    None if merge.is_empty() => {
                        expr_sort.as_ref().map(|(keys, exprs)| Plan::Sort {
                            keys: keys.clone(),
                            exprs: exprs.clone(),
                            presorted: 0,
                            child: Box::new(paths[0].0.clone()),
                        })
                    }
                    // create_merge_append_plan: an incremental sort when
                    // the cheapest path has a prefix of the order
                    None => Some(Plan::Sort {
                        keys: merge[..len].to_vec(),
                        exprs: Vec::new(),
                        presorted: match en.incremental_sort {
                            true => (keys.iter().zip(&paths[0].1))
                                .take_while(|(a, b)| a == b)
                                .count(),
                            false => 0,
                        },
                        child: Box::new(paths[0].0.clone()),
                    }),
                }
            };
            let (Some(t), Some(s)) = (by(0), by(1)) else {
                return Ok(None);
            };
            total.push(t);
            startup.push(s);
        }
        Ok(Some((total, startup)))
    }

    /// Member path `p` of appendrel `rti` returning its columns `cols`
    /// and then the Merge Append's computed keys `keys` translated to the
    /// member (prepare_sort_from_pathkeys adds them to its tlist).
    fn with_key_cols(
        &self,
        rti: usize,
        c: &InhChild,
        cols: &[i16],
        keys: &[Expr],
        p: Plan,
    ) -> Plan {
        let extra = keys.iter().map(|e| {
            let mut e = e.clone();
            translate(&mut e, rti, c);
            e
        });
        match p {
            Plan::Result {
                mut tlist,
                qual,
                child,
            } => {
                tlist.extend(extra);
                Plan::Result { tlist, qual, child }
            }
            p => {
                let mut tlist: Vec<Expr> = cols
                    .iter()
                    .map(|&a| match c.exprs.is_empty() {
                        false => c.exprs[a as usize - 1].clone(),
                        true => {
                            let attno = child_attno(c, a);
                            let att = self.cat.attribute(c.relid, attno);
                            var(
                                c.rti,
                                attno,
                                att.map_or(0, |a| a.atttypid),
                                att.map_or(-1, |a| a.atttypmod),
                                att.map_or(0, |a| a.attcollation),
                            )
                        }
                    })
                    .collect();
                tlist.extend(extra);
                let mut plan = Plan::Result {
                    tlist,
                    qual: Vec::new(),
                    child: Some(Box::new(p)),
                };
                super::mark_projecting_scan(&mut plan, false);
                plan
            }
        }
    }

    /// A member's cheapest partial path (`create_plain_partial_paths` for
    /// an other-member rel: no minimum size), `seq` its plain scan; None
    /// without workers.
    pub(super) fn member_partial(
        &self,
        rti: usize,
        c: &InhChild,
        seq: &Plan,
    ) -> Result<Option<Plan>> {
        let (
            Some(env),
            Plan::SeqScan {
                cols,
                qual,
                sample: None,
                fdw: None,
                ..
            },
        ) = (self.g.env, seq)
        else {
            return Ok(None);
        };
        if !self.g.parallel_ok
            || !super::parallel::rel_consider_parallel(self.cat, self.q.rte(c.rti), qual)
            // (planner hooks: the member's partial paths discarded)
            || self.gather_advice(c.rti, false).1
        {
            return Ok(None);
        }
        let cur = (self.cat.locator(env.cluster, c.relid))
            .and_then(|l| env.cluster.nblocks(l))
            .unwrap_or(0);
        let (pages, _) = super::cost::rel_size(self.cat, c.relid, cur);
        let workers =
            super::parallel::compute_parallel_worker(self.cat, env.par, c.relid, pages, -1.0, true);
        if workers == 0 {
            return Ok(None);
        }
        if !self.cat.rel(c.relid).is_some_and(|r| r.relhasindex) {
            let mut p = seq.clone();
            if let Plan::SeqScan { parallel, .. } = &mut p {
                *parallel = workers;
            }
            return Ok(Some(p));
        }
        let ms = self.member_scan(rti, c, cols.clone(), qual.clone());
        let w = super::indxpath::Want {
            partial_workers: workers,
            parallel: true,
            member: true,
            ..Default::default()
        };
        super::indxpath::cheapest_partial(self.cat, env, &w, &ms.scanrel(self))
    }

    /// `build_partition_pathkeys` when the members are a partitioned
    /// parent's partitions in an order their bounds keep apart
    /// (`partitions_are_ordered`): the partition key's pathkeys forward,
    /// up to the first the query doesn't mention (keys `quals` make
    /// constant skipped), and whether that cut some off (partial).
    fn partition_pathkeys(
        &self,
        rti: usize,
        quals: &[Expr],
        wanted: &[super::indxpath::PathKey],
    ) -> Result<Option<PartitionOrder>> {
        let RteKind::Relation {
            relid,
            relkind: b'p',
            ..
        } = self.q.rte(rti).kind
        else {
            return Ok(None);
        };
        self.part_order(relid, rti, rti, quals, wanted)
    }

    /// [`Self::partition_pathkeys`] of partitioned table `relid`, its key
    /// over entry `krti`, of appendrel `rti`.
    fn part_order(
        &self,
        relid: storage::Oid,
        krti: usize,
        rti: usize,
        quals: &[Expr],
        wanted: &[super::indxpath::PathKey],
    ) -> Result<Option<PartitionOrder>> {
        let key = crate::partition::part_key(self.cat, relid)?;
        let desc = crate::partition::part_desc(self.cat, &key, relid)?;
        let Some(b) = &desc.bounds else {
            return Ok(None);
        };
        // the partitions scanned; a sub-partitioned one scanning one leaf
        // is that leaf (accumulate_append_subpath flattens its Append)
        let scanned = |o: storage::Oid| self.inh[&rti].iter().any(|c| c.relid == o);
        let (mut live, mut nested): (Vec<usize>, Vec<storage::Oid>) = (Vec::new(), Vec::new());
        for (i, (&o, &leaf)) in desc.oids.iter().zip(&desc.is_leaf).enumerate() {
            let n = if leaf {
                scanned(o) as usize
            } else {
                (partition_leaves(self.cat, o)?.into_iter())
                    .filter(|&l| scanned(l))
                    .count()
            };
            match n {
                0 => {}
                1 => live.push(i),
                // a sub-partitioned partition's own Merge Append (or
                // ordered Append) inside the ordered Append
                _ => {
                    live.push(i);
                    nested.push(o);
                }
            }
        }
        let ordered = match key.strategy {
            b'r' => b.default_index < 0 || !live.contains(&(b.default_index as usize)),
            b'l' => {
                // create_list_bounds' interleaved_parts
                let mut inter = Vec::new();
                let nparts = desc.oids.len();
                let nulls = b.null_index >= 0;
                if nparts > 1 {
                    if b.datums.len() + nulls as usize + (b.default_index >= 0) as usize != nparts {
                        let mut last = -1;
                        for &i in &b.indexes {
                            if i < last || (nulls && i == b.null_index) {
                                inter.push(i);
                            }
                            last = i;
                        }
                    }
                    if b.default_index >= 0 {
                        inter.push(b.default_index);
                    }
                }
                !live.iter().any(|&l| inter.contains(&(l as i32)))
            }
            _ => false,
        };
        if !ordered {
            return Ok(None);
        }
        let mut out = Vec::new();
        for k in &key.cols {
            let mut expr = match &k.expr {
                Some(e) => e.clone(),
                None => var(krti, k.attnum, k.typid, k.typmod, k.typcoll),
            };
            set_varno(&mut expr, krti);
            let pk = super::indxpath::PathKey {
                expr,
                opfamily: k.opfamily,
                collation: k.collation,
                reverse: false,
                nulls_first: false,
            };
            let flip = super::indxpath::PathKey {
                reverse: true,
                nulls_first: true,
                ..pk.clone()
            };
            // partkey_is_bool_constant_for_query: a boolean key a qual
            // (`b`, `NOT b`) fixes, in no EquivalenceClass (not wanted)
            let in_ec = wanted.iter().any(|w| w.expr == pk.expr);
            let bool_const = !in_ec
                && k.typid == BOOLOID
                && quals.iter().any(|q| match q {
                    Expr::Bool(b) if b.boolop == parser::ast::BoolExprType::Not => {
                        b.args.first() == Some(&pk.expr)
                    }
                    q => *q == pk.expr,
                });
            if bool_const || super::indxpath::const_pathkey(self.cat, quals, &pk) {
                continue;
            }
            if !wanted.contains(&pk) && !wanted.contains(&flip) {
                return Ok(Some((out, true, nested)));
            }
            out.push(pk);
        }
        Ok(Some((out, false, nested)))
    }

    /// The ordered Append's `children` (in member order) with each of the
    /// sub-partitioned partitions `nested`'s leaves merged by their own
    /// Merge Append (`generate_orderedappend_paths` keeps a child rel's
    /// MergeAppend path: get_singleton_append_subpath), on `merge` over
    /// the members' columns `cols` and computed keys `mexprs`; those
    /// `in_order` appended by their own ordered Append (backwards if
    /// `desc`).
    fn nest_subpartitions(
        &self,
        rti: usize,
        cols: &[i16],
        (nested, in_order, desc): (&[storage::Oid], &[storage::Oid], bool),
        children: Vec<Plan>,
        (merge, mexprs): (&[SortKey], &[Expr]),
    ) -> Result<Vec<Plan>> {
        let mut groups: Vec<(storage::Oid, Vec<storage::Oid>)> = Vec::new();
        for &o in nested {
            groups.push((o, partition_leaves(self.cat, o)?));
        }
        let mids = self.inh_mid.get(&rti).map_or(&[][..], |m| &m[..]);
        let mut out: Vec<Plan> = Vec::new();
        let mut open: Option<(usize, Vec<Plan>)> = None;
        let close = |open: &mut Option<(usize, Vec<Plan>)>, out: &mut Vec<Plan>| {
            let Some((g, kids)) = open.take() else { return };
            let mid = mids.iter().find(|m| m.relid == groups[g].0);
            let (Some(mid), true) = (mid, kids.len() > 1) else {
                out.extend(kids);
                return;
            };
            if in_order.contains(&groups[g].0) {
                let mut kids = kids;
                if desc {
                    kids.reverse();
                }
                out.push(Plan::Append {
                    children: kids,
                    apprelid: mid.rti,
                    relid: mid.relid,
                    cols: child_attnos(mid, cols),
                    prune: Vec::new(),
                    merge: Vec::new(),
                    exprs: Vec::new(),
                    ordered: true,
                    parallel: 0,
                    aware: None,
                });
                return;
            }
            out.push(Plan::Append {
                children: kids,
                apprelid: mid.rti,
                relid: mid.relid,
                cols: child_attnos(mid, cols),
                prune: Vec::new(),
                merge: merge.to_vec(),
                exprs: (mexprs.iter())
                    .map(|e| {
                        let mut e = e.clone();
                        translate(&mut e, rti, mid);
                        e
                    })
                    .collect(),
                ordered: false,
                parallel: 0,
                aware: None,
            });
        };
        for (c, p) in self.inh[&rti].iter().zip(children) {
            let g = groups.iter().position(|(_, l)| l.contains(&c.relid));
            if open.as_ref().map(|o| o.0) != g {
                close(&mut open, &mut out);
            }
            match g {
                Some(g) => open.get_or_insert_with(|| (g, Vec::new())).1.push(p),
                None => out.push(p),
            }
        }
        close(&mut open, &mut out);
        Ok(out)
    }

    /// A member table's scan chosen by cost among `seq` and its index
    /// paths, like a plain table's (`set_plain_rel_pathlist` per child);
    /// with `want` (the parent's ORDER BY) all the paths kept for it,
    /// cheapest total first, with their pathkeys.
    fn member_paths(
        &self,
        rti: usize,
        c: &InhChild,
        seq: Plan,
        want: Option<&super::indxpath::Want>,
    ) -> Result<Vec<(Plan, Vec<super::indxpath::PathKey>)>> {
        // a foreign member: the wrapper's scan sorted on the order too
        // (postgres_fdw.c add_paths_with_pathkeys_for_rel of the child:
        // the query pathkeys, a merge join's single key only with remote
        // estimates)
        if let (
            Plan::SeqScan {
                relid,
                fdw: Some(_),
                ..
            },
            Some(w),
        ) = (&seq, want)
        {
            let query = (self.join_wants.get(&rti)).is_none_or(|jw| jw.pathkeys == w.pathkeys);
            if !query && !(w.pathkeys.len() == 1 && crate::fdw::param_paths(self.cat, *relid)) {
                return Ok(vec![(seq, Vec::new())]);
            }
            let mut keys = w.pathkeys.clone();
            keys.iter_mut().for_each(|k| translate(&mut k.expr, rti, c));
            let sorted = self.foreign_sorted_scan(c.rti, &seq, &keys);
            return Ok(std::iter::once((seq, Vec::new()))
                .chain(sorted.map(|p| (p, keys)))
                .collect());
        }
        let Plan::SeqScan {
            cols,
            qual,
            sample: None,
            fdw: None,
            ..
        } = &seq
        else {
            return Ok(vec![(seq, Vec::new())]);
        };
        let Some(env) = self.g.env else {
            return Ok(vec![(seq, Vec::new())]);
        };
        let ctid = qual.iter().any(|q| {
            (q.vars().iter()).any(|v| v.varno == c.rti && v.varattno == -1 && v.varlevelsup == 0)
        });
        if c.relid < super::FIRST_NORMAL_OBJECT_ID
            || !(ctid || self.cat.rel(c.relid).is_some_and(|r| r.relhasindex))
        {
            return Ok(vec![(seq, Vec::new())]);
        }
        let ms = self.member_scan(rti, c, cols.clone(), qual.clone());
        let sr = ms.scanrel(self);
        let Some(w) = want else {
            // a join search member's cheapest total path is among its
            // index paths ordered for merge joins too
            // (pathkeys_useful_for_merging)
            let mut w = super::indxpath::Want::default();
            for (e, f, r) in self
                .join_wants
                .get(&rti)
                .into_iter()
                .flat_map(|jw| &jw.merge)
            {
                if matches!(e, Expr::Var(v) if v.varno == rti && v.varlevelsup == 0) {
                    let mut e = e.clone();
                    translate(&mut e, rti, c);
                    w.merge.push((e, *f, *r));
                }
            }
            let plan = super::indxpath::best_scan(self.cat, env, &w, &sr)?.0;
            return Ok(vec![(plan, Vec::new())]);
        };
        let mut w = w.clone();
        w.limit = None;
        w.pathkeys
            .iter_mut()
            .for_each(|k| translate(&mut k.expr, rti, c));
        let paths = super::indxpath::scan_paths(self.cat, env, &w, &sr)?;
        Ok(paths.into_iter().map(|(p, k, _)| (p, k)).collect())
    }
}

/// [`Planner::partition_pathkeys`]: the partition key's pathkeys, whether
/// they were cut short, and the sub-partitioned partitions with several
/// leaves scanned.
type PartitionOrder = (Vec<super::indxpath::PathKey>, bool, Vec<storage::Oid>);

/// A plan whose rows come out of a sorted Unique (under projections).
/// Member plan `p` without the projection and gating Results over it,
/// and their quals.
fn strip_results(mut p: Plan) -> (Plan, Vec<Expr>) {
    let mut quals = Vec::new();
    while let Plan::Result {
        child: Some(c),
        qual,
        ..
    } = p
    {
        quals.extend(qual);
        p = *c;
    }
    (p, quals)
}

fn is_unique(mut p: &Plan) -> bool {
    loop {
        match p {
            Plan::Unique { .. } => return true,
            Plan::Result { child: Some(c), .. } => p = c,
            _ => return false,
        }
    }
}
