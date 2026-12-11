//! Publication SQL functions of catalog/pg_publication.c:
//! `pg_get_publication_tables` (both forms), `pg_get_publication_sequences`
//! and `pg_relation_is_publishable`.

use super::funcs::{FnCx, Native, Rows};
use crate::publicationcmds::{
    PartOpt, all_publication_relations, all_schema_relations, included_relations,
    is_publishable_class, table_publishable_in,
};
use errors::{Result, error, sqlstate};
use storage::Oid;
use types::Datum;

fn texts(d: &Option<Datum>) -> Vec<String> {
    let Some(d) = d else { return Vec::new() };
    catalog::array_elems(d.as_bytes(), -1, b'i')
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .map(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
        .collect()
}

fn int2vector(v: &[i16]) -> Datum {
    let e: Vec<Datum> = v.iter().map(|&a| Datum::from_i16(a)).collect();
    catalog::make_array(21, 0, &e, 2, b's')
}

/// `pg_get_publication_tables` (`target`: the `_b` form's relation).
fn publication_tables(cx: &FnCx, a: &[Option<Datum>], target: Option<Oid>) -> Result<Rows> {
    let cat = cx.io.cat;
    let mut infos: Vec<(Oid, Oid)> = Vec::new();
    let mut viaroot = false;
    let filter = target.is_some();
    let publishable = target.is_none_or(|t| {
        cat.rel(t)
            .is_some_and(|r| r.relkind != b'S' && is_publishable_class(r))
    });
    if publishable {
        for name in texts(&a[0]) {
            let Some(p) = cat.publication_by_name(&name) else {
                // `_b` skips unknown publications, `_a` doesn't
                if filter {
                    continue;
                }
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "publication \"%s\" does not exist",
                    name.as_str()
                ));
            };
            let tables: Vec<Oid> = if let Some(t) = target {
                if table_publishable_in(cat, t, p) {
                    vec![t]
                } else {
                    vec![]
                }
            } else if p.puballtables {
                all_publication_relations(cat, p.oid, b'r', p.pubviaroot)
            } else {
                let opt = if p.pubviaroot {
                    PartOpt::Root
                } else {
                    PartOpt::Leaf
                };
                let mut rels = included_relations(cat, p.oid, opt);
                for o in all_schema_relations(cat, p.oid, opt) {
                    if !rels.contains(&o) {
                        rels.push(o);
                    }
                }
                rels
            };
            infos.extend(tables.into_iter().map(|t| (t, p.oid)));
            viaroot |= p.pubviaroot;
        }
    }
    if viaroot {
        // filter_partitions
        let all = infos.clone();
        infos.retain(|(rel, _)| {
            !(cat.rel(*rel).is_some_and(|r| r.relispartition)
                && cat
                    .partition_ancestors(*rel)
                    .iter()
                    .any(|anc| all.iter().any(|(r, _)| r == anc)))
        });
    }
    let mut rows: Vec<Vec<Option<Datum>>> = Vec::new();
    let x = cx.env()?.xact;
    for (relid, pubid) in infos {
        let Some(rel) = cat.rel(relid) else { continue };
        // try_table_open: a table dropped while we waited for its lock is
        // left out
        let got = x.lock_relation(cat.db.oid, relid, storage::lmgr::ACCESS_SHARE)?;
        if got == storage::lmgr::Got::Waited
            && !cat.object_exists_now(x, catalog::PG_CLASS_RELID, relid)?
        {
            continue;
        }
        let p = cat.publication_by_oid(pubid).unwrap();
        let pr = if !p.puballtables && cat.publication_namespace(rel.relnamespace, pubid).is_none()
        {
            cat.publication_rel(relid, pubid)
        } else {
            None
        };
        let mut attrs = pr.and_then(|r| r.prattrs.clone());
        let qual = pr.and_then(|r| r.prqual.as_ref());
        if attrs.is_none() {
            let v: Vec<i16> = (cat.columns(relid).iter())
                .filter(|c| c.attnum > 0 && !c.attisdropped)
                .filter(|c| c.attgenerated == 0 || (c.attgenerated == b's' && p.pubgencols == b's'))
                .map(|c| c.attnum)
                .collect();
            if !v.is_empty() {
                attrs = Some(v);
            }
        }
        rows.push(vec![
            Some(Datum::from_oid(pubid)),
            Some(Datum::from_oid(relid)),
            attrs.as_deref().map(int2vector),
            qual.map(|q| Datum::from_bytes(q.as_bytes())),
        ]);
    }
    Ok(Box::new(rows.into_iter().map(Ok)))
}

pub fn native(prosrc: &str) -> Option<Native> {
    Some(match prosrc {
        "pg_get_publication_tables_a" => Native::Set(|cx, a| publication_tables(cx, a, None)),
        "pg_get_publication_tables_b" => Native::Set(|cx, a| {
            let t = a[1].as_ref().map_or(0, |d| d.as_oid());
            publication_tables(cx, a, Some(t))
        }),
        "pg_get_publication_sequences" => Native::Set(|cx, a| {
            let cat = cx.io.cat;
            let n = a[0]
                .as_ref()
                .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned())
                .unwrap_or_default();
            let Some(p) = cat.publication_by_name(&n) else {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "publication \"%s\" does not exist",
                    n.as_str()
                ));
            };
            let seqs = if p.puballsequences {
                all_publication_relations(cat, p.oid, b'S', false)
            } else {
                Vec::new()
            };
            Ok(Box::new(seqs.into_iter().map(|o| Ok(vec![Some(Datum::from_oid(o))]))) as Rows)
        }),
        "pg_relation_is_publishable" => Native::Scalar(|cx, a| {
            Ok(a[0]
                .as_ref()
                .and_then(|d| cx.io.cat.rel(d.as_oid()))
                .map(|r| Datum::from_bool(is_publishable_class(r))))
        }),
        // matches utils/adt/misc.c pg_get_replica_identity_index
        "pg_get_replica_identity_index" => Native::Scalar(|cx, a| {
            let cat = cx.io.cat;
            let Some(r) = a[0].as_ref().and_then(|d| cat.rel(d.as_oid())) else {
                return Ok(None);
            };
            let idx = cat.indexes_of(r.oid).find(|i| match r.relreplident {
                b'd' => i.indisprimary,
                b'i' => i.indisreplident,
                _ => false,
            });
            Ok(idx.map(|i| Datum::from_oid(i.indexrelid)))
        }),
        _ => return None,
    })
}
