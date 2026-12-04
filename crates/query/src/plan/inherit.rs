//! Inheritance expansion (optimizer/util/inherit.c
//! `expand_inherited_rtentry`, appendinfo.c `make_inh_translation_list`
//! and `adjust_appendrel_attrs`): a scan of a parent without ONLY becomes
//! an `Append` of scans of each member table (the parent first, then its
//! descendants breadth-first), each its own range table entry named like
//! the parent, with the parent's columns translated to the child's by name.

use super::Planner;
use crate::analyze::var;
use crate::nodes::*;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use std::collections::HashMap;

const OIDOID: storage::Oid = 26;

/// Add the member tables of each inheritance parent to `q`'s range table
/// (`expand_inherited_rtentry`; `inh` is only kept if `relhassubclass`,
/// prepjointree.c). UPDATE/DELETE through a parent also read `tableoid`
/// (a junk column after ctid).
pub(super) fn expand_inherited_tables(
    cat: &CatalogSnapshot,
    q: &mut Query,
) -> Result<HashMap<usize, Vec<InhChild>>> {
    let mut out = HashMap::new();
    for rti in 1..=q.rtable.len() {
        let RteKind::Relation {
            relid,
            relkind: relkind @ (b'r' | b'p'),
            inh: true,
        } = q.rte(rti).kind
        else {
            continue;
        };
        if !cat.rel(relid).is_some_and(|r| r.relhassubclass) {
            continue;
        }
        let members = if relkind == b'p' {
            // expand_partitioned_rtentry: the leaf partitions in bound
            // order, depth first (sub-partitioned tables aren't scanned).
            let leaves = partition_leaves(cat, relid)?;
            if leaves.is_empty() {
                continue;
            }
            leaves
        } else {
            cat.find_all_inheritors(relid)
        };
        // (the target of UPDATE/DELETE stays expanded, with itself as the
        // only member)
        let target =
            rti == q.result_relation && matches!(q.command_type, CmdType::Update | CmdType::Delete);
        if relkind == b'r' && members.len() == 1 && !target {
            // No children left: stock's single-member Append is removed
            // (setrefs.c), so this is a plain scan; the unused member
            // entry is kept for EXPLAIN (it qualifies column names when
            // the range table has more than one entry).
            let mut rte = q.rte(rti).clone();
            rte.alias = None;
            q.rtable.push(rte);
            continue;
        }
        let parent_name = q.rte(rti).eref.aliasname.clone();
        let mut kids = Vec::new();
        for child in members {
            let crel = cat.rel(child).unwrap();
            // ponytail: other sessions' temp children are scanned too
            // (stock skips them); we don't track whose they are here.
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
                .collect();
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
            kids.push(kid);
        }
        out.insert(rti, kids);
    }
    if q.command_type != CmdType::Select && out.contains_key(&q.result_relation) {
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
        super::renumber_junk(&mut q.target_list);
    }
    Ok(out)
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

/// A parent column's attnum in the child (system columns are the same).
pub(crate) fn child_attno(c: &InhChild, attno: i16) -> i16 {
    if attno > 0 {
        c.attmap[attno as usize - 1]
    } else {
        attno
    }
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

fn translate(e: &mut Expr, rti: usize, c: &InhChild) {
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

impl Planner<'_, '_> {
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
                if v.varno == rti
                    && v.varlevelsup == 0
                    && !(ret && v.varno == skip)
                    && !out.contains(&v.varattno)
                {
                    out.push(v.varattno);
                }
            }
        };
        let whr = self.q.jointree.quals.as_ref();
        let sec = &self.q.rte(rti).security_quals;
        for e in self.q.exprs() {
            if sec.iter().any(|s| std::ptr::eq(s, e)) {
                continue;
            }
            if whr.is_some_and(|w| std::ptr::eq(w, e)) {
                let mut cs = Vec::new();
                super::conjuncts(e.clone(), &mut cs);
                cs.iter().filter(|c| !qual.contains(c)).for_each(&mut add);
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
        out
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
        let rti = match &*c {
            Plan::Append { apprelid, cols, .. }
                if *apprelid > 0
                    && qual.is_empty()
                    // a projection that only passes the columns through
                    // isn't one
                    && !(tlist.len() == cols.len()
                        && tlist.iter().zip(cols).all(|(e, &a)| {
                            matches!(e, Expr::Var(v)
                                if v.varno == *apprelid && v.varattno == a && v.varlevelsup == 0)
                        }))
                    && matches!(
                        self.q.rte(*apprelid).kind,
                        RteKind::Relation { relkind: b'p', .. }
                    ) =>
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
            ..
        } = *c
        else {
            unreachable!()
        };
        let children = children
            .into_iter()
            .zip(&self.inh[&rti])
            .map(|(scan, ic)| {
                let scan = match scan {
                    Plan::Result { child: Some(s), .. } => *s,
                    s => s,
                };
                Plan::Result {
                    tlist: tlist
                        .iter()
                        .map(|e| {
                            let mut e = e.clone();
                            translate(&mut e, rti, ic);
                            e
                        })
                        .collect(),
                    qual: Vec::new(),
                    child: Some(Box::new(scan)),
                }
            })
            .collect();
        Plan::Append {
            children,
            apprelid: rti,
            cols: Vec::new(),
            prune,
            merge,
        }
    }

    /// An inheritance parent's scan: an Append of its member tables'
    /// scans, each with the pushed-down quals translated
    /// (`set_append_rel_size` + `create_append_plan`). A scan that reads
    /// columns only for its quals projects them away (a `Result`).
    pub(super) fn inherited_scan(&self, rti: usize, qual: Vec<Expr>) -> Result<Plan> {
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
        if sample
            .as_ref()
            .is_some_and(|ts| ts.exprs().any(|e| !e.vars().is_empty()))
        {
            // ponytail: needs the Append's parameters; partition_join has one.
            return Err(crate::analyze::not_supported(
                "LATERAL references in TABLESAMPLE of an inheritance parent",
            ));
        }
        let children = self.inh[&rti]
            .iter()
            .map(|c| {
                let seq = Plan::SeqScan {
                    scanrelid: c.rti,
                    relid: c.relid,
                    cols: read.iter().map(|&a| child_attno(c, a)).collect(),
                    qual: qual
                        .iter()
                        .filter(|q| member_qual_const(self.cat, rti, c, q) != Some(true))
                        .map(|q| {
                            let mut q = q.clone();
                            translate(&mut q, rti, c);
                            q
                        })
                        .collect(),
                    sample: sample.clone(),
                };
                let scan = self.member_scan(rti, c, seq)?;
                if read.len() == cols.len() {
                    return Ok(scan);
                }
                let tlist = cols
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
                    .collect();
                Ok(Plan::Result {
                    tlist,
                    qual: Vec::new(),
                    child: Some(Box::new(scan)),
                })
            })
            .collect::<Result<_>>()?;
        Ok(Plan::Append {
            children,
            apprelid: rti,
            cols,
            prune: None,
            merge: Vec::new(),
        })
    }

    /// A member table's scan chosen by cost among `seq` and its index
    /// paths, like a plain table's (`set_plain_rel_pathlist` per child).
    fn member_scan(&self, rti: usize, c: &InhChild, seq: Plan) -> Result<Plan> {
        let Plan::SeqScan {
            cols,
            qual,
            sample: None,
            ..
        } = &seq
        else {
            return Ok(seq);
        };
        let Some(env) = self.g.env else {
            return Ok(seq);
        };
        let ctid = qual.iter().any(|q| {
            (q.vars().iter()).any(|v| v.varno == c.rti && v.varattno == -1 && v.varlevelsup == 0)
        });
        if c.relid < super::FIRST_NORMAL_OBJECT_ID
            || !(ctid || self.cat.rel(c.relid).is_some_and(|r| r.relhasindex))
        {
            return Ok(seq);
        }
        let reltarget = (self.upper_needed.get(&rti).into_iter().flatten())
            .map(|&a| child_attno(c, a))
            .collect();
        let sr = super::indxpath::ScanRel {
            rti: c.rti,
            relid: c.relid,
            cols: cols.clone(),
            quals: qual.clone(),
            reltarget: &reltarget,
            total_table_pages: self.total_table_pages,
            is_target: rti == self.q.result_relation
                || self.q.row_marks.iter().any(|m| m.rti == rti),
            security: &self.q.rte(c.rti).security_quals,
            qual_level: super::qual_level(&self.q.rtable),
        };
        Ok(super::indxpath::best_scan(self.cat, env, &Default::default(), &sr)?.0)
    }
}
