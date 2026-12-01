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
            relkind: b'r',
            inh: true,
        } = q.rte(rti).kind
        else {
            continue;
        };
        if !cat.rel(relid).is_some_and(|r| r.relhassubclass) {
            continue;
        }
        let parent_name = q.rte(rti).eref.aliasname.clone();
        let mut kids = Vec::new();
        for child in cat.find_all_inheritors(relid) {
            let crel = cat.rel(child).unwrap();
            // ponytail: other sessions' temp children are scanned too
            // (stock skips them); we don't track whose they are here.
            let attmap = translation(cat, relid, child)?;
            q.rtable.push(RangeTblEntry {
                kind: RteKind::Relation {
                    relid: child,
                    relkind: crel.relkind,
                    inh: false,
                },
                alias: None,
                eref: Alias {
                    aliasname: parent_name.clone(),
                    colnames: cat
                        .columns(child)
                        .iter()
                        .map(|a| {
                            if a.attisdropped {
                                String::new()
                            } else {
                                a.attname.clone()
                            }
                        })
                        .collect(),
                },
            });
            kids.push(InhChild {
                rti: q.rtable.len(),
                relid: child,
                attmap,
            });
        }
        out.insert(rti, kids);
    }
    if q.command_type != CmdType::Select && out.contains_key(&q.result_relation) {
        q.target_list.push(TargetEntry {
            expr: var(q.result_relation, -6, OIDOID, -1, 0),
            resno: q.target_list.len() as i16 + 1,
            resname: Some("tableoid".into()),
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: true,
        });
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
    if attno > 0 { c.attmap[attno as usize - 1] } else { attno }
}

/// `adjust_appendrel_attrs`: `e` over parent `rti`'s columns, over child
/// `c`'s instead.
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
    /// An inheritance parent's scan: an Append of its member tables'
    /// scans, each with the pushed-down quals translated
    /// (`set_append_rel_size` + `create_append_plan`).
    pub(super) fn inherited_scan(&self, rti: usize, qual: Vec<Expr>) -> Result<Plan> {
        let cols: Vec<i16> = self
            .needed
            .get(&rti)
            .map_or(Vec::new(), |s| s.iter().copied().collect());
        if cols.contains(&0) {
            return Err(crate::analyze::not_supported(
                "whole-row references to an inheritance parent",
            ));
        }
        let children = self.inh[&rti]
            .iter()
            .map(|c| Plan::SeqScan {
                scanrelid: c.rti,
                relid: c.relid,
                cols: cols.iter().map(|&a| child_attno(c, a)).collect(),
                qual: qual
                    .iter()
                    .map(|q| {
                        let mut q = q.clone();
                        translate(&mut q, rti, c);
                        q
                    })
                    .collect(),
            })
            .collect();
        Ok(Plan::Append {
            children,
            apprelid: rti,
            cols,
        })
    }
}
