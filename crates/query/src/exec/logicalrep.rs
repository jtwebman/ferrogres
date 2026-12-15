//! The catalog side of pgoutput (replication/pgoutput/pgoutput.c
//! `get_rel_sync_entry`, `pgoutput_row_filter_init`,
//! `check_and_init_gencol`, `pgoutput_column_list_init`,
//! `pgoutput_row_filter_exec_expr`) for the extension API's decoding
//! calls ([`ext::Cx::published`], [`ext::Cx::row_filter`]): what a
//! client's publications publish of a relation, read from the catalogs of
//! the change being decoded.

use super::typeio::IoCx;
use crate::publicationcmds::{relation_publications, schema_publications};
use catalog::{CatalogSnapshot, PgPublication};
use errors::{Result, error, sqlstate};
use ext::decoding as dec;
use storage::Oid;

fn relname(cat: &CatalogSnapshot, relid: Oid) -> (String, String) {
    let r = cat.rel(relid);
    let nsp = (r.and_then(|r| cat.namespace(r.relnamespace)))
        .map_or(String::new(), |n| n.nspname.clone());
    (nsp, r.map_or(String::new(), |r| r.relname.clone()))
}

/// `pub_form_cols_map`: the columns published without a column list.
fn all_columns(cat: &CatalogSnapshot, relid: Oid, stored_gencols: bool) -> Vec<i16> {
    (cat.columns(relid).iter())
        .filter(|a| {
            !a.attisdropped && (a.attgenerated == 0 || (a.attgenerated == b's' && stored_gencols))
        })
        .map(|a| a.attnum)
        .collect()
}

/// `get_rel_sync_entry` for publications `names`.
pub(crate) fn published(
    cat: &CatalogSnapshot,
    names: &[String],
    relid: Oid,
) -> Result<dec::Published> {
    let mut e = dec::Published {
        publish_as: relid,
        ..Default::default()
    };
    let Some(rel) = cat.rel(relid) else {
        return Ok(e);
    };
    // LoadPublications (the output plugin warns of the missing ones)
    let pubs: Vec<&PgPublication> = names
        .iter()
        .filter_map(|n| cat.publication_by_name(n))
        .collect();
    e.missing = (names.iter())
        .filter(|n| cat.publication_by_name(n).is_none())
        .cloned()
        .collect();
    let pubids = relation_publications(cat, relid, false);
    let schema_pubids = schema_publications(cat, rel.relnamespace);
    let ancestors = if rel.relispartition {
        cat.partition_ancestors(relid)
    } else {
        Vec::new()
    };
    let mut level = 0;
    let mut rel_pubs: Vec<&PgPublication> = Vec::new();
    for p in pubs {
        let mut publish = false;
        let (mut pub_relid, mut anc_level) = (relid, 0);
        if p.puballtables {
            let top = ancestors.last().copied().unwrap_or(relid);
            if !ancestors.is_empty() && p.pubviaroot {
                pub_relid = top;
                anc_level = ancestors.len();
            }
            if !relation_publications(cat, top, true).contains(&p.oid) {
                publish = true;
            }
            if !publish {
                continue;
            }
        }
        if !publish {
            let mut anc_published = false;
            if let Some((a, l)) =
                crate::publicationcmds::topmost_ancestor_in_publication(cat, p.oid, &ancestors)
            {
                anc_published = true;
                if p.pubviaroot {
                    (pub_relid, anc_level) = (a, l);
                }
            }
            publish = pubids.contains(&p.oid) || schema_pubids.contains(&p.oid) || anc_published;
        }
        if publish && (rel.relkind != b'p' || p.pubviaroot) {
            e.insert |= p.pubinsert;
            e.update |= p.pubupdate;
            e.delete |= p.pubdelete;
            e.truncate |= p.pubtruncate;
            if level > anc_level {
                continue;
            }
            if level < anc_level {
                e.publish_as = pub_relid;
                level = anc_level;
                rel_pubs.clear();
            }
            rel_pubs.push(p);
        }
    }
    if !(e.insert || e.update || e.delete) {
        return Ok(e);
    }
    let target = e.publish_as;
    let Some(trel) = cat.rel(target) else {
        return Ok(e);
    };
    // pgoutput_row_filter_init
    let mut no_filter = [false; 3];
    for p in &rel_pubs {
        let qual = if p.puballtables
            || cat
                .publication_namespace(trel.relnamespace, p.oid)
                .is_some()
        {
            None
        } else {
            cat.publication_rel(target, p.oid)
                .and_then(|r| r.prqual.clone())
        };
        let acts = [p.pubinsert, p.pubupdate, p.pubdelete];
        match qual {
            None => {
                for (n, a) in no_filter.iter_mut().zip(acts) {
                    *n |= a;
                }
                if no_filter.iter().all(|&b| b) {
                    break;
                }
            }
            Some(q) => {
                for i in 0..3 {
                    if acts[i] && !no_filter[i] {
                        e.filters[i].push(q.to_string());
                    }
                }
            }
        }
    }
    for (f, no) in e.filters.iter_mut().zip(no_filter) {
        if no {
            f.clear();
        }
    }
    // check_and_init_gencol
    let collist = |p: &PgPublication| {
        (!p.puballtables)
            .then(|| {
                cat.publication_rel(target, p.oid)
                    .and_then(|r| r.prattrs.clone())
            })
            .flatten()
    };
    let (nsp, name) = relname(cat, target);
    if cat.columns(target).iter().any(|a| a.attgenerated != 0) {
        let mut first: Option<u8> = None;
        for p in rel_pubs.iter().filter(|p| collist(p).is_none()) {
            match first {
                None => first = Some(p.pubgencols),
                Some(g) if g != p.pubgencols => {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot use different values of publish_generated_columns for table \"%s.%s\" in different publications",
                        nsp.as_str(),
                        name.as_str()
                    ));
                }
                _ => {}
            }
        }
        e.stored_gencols = first == Some(b's');
    }
    // pgoutput_column_list_init
    let mut found = false;
    let mut cols: Option<Vec<i16>> = None;
    for (i, p) in rel_pubs.iter().enumerate() {
        let c = match collist(p) {
            Some(mut c) => {
                found = true;
                c.sort_unstable();
                c
            }
            None => all_columns(cat, target, e.stored_gencols),
        };
        if i == 0 {
            cols = Some(c);
        } else if cols.as_ref() != Some(&c) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot use different column lists for table \"%s.%s\" in different publications",
                nsp.as_str(),
                name.as_str()
            ));
        }
    }
    e.columns = cols.filter(|_| found);
    Ok(e)
}

/// `pgoutput_row_filter_exec_expr` of the OR of `filters` on `row` of
/// relation `relid` (a NULL result is false).
// ponytail: the filters are parsed and compiled per row; cache them per
// relation if decoding filtered tables gets slow.
pub(crate) fn row_filter(
    io: &IoCx,
    relid: Oid,
    filters: &[String],
    row: &[dec::Value],
) -> Result<bool> {
    use crate::exec::expr::{Layout, compile};
    let cat = io.cat;
    let env = io.env.ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "function needs a session but has none"
        )
    })?;
    let mut layout = Layout::new();
    for (i, a) in cat.columns(relid).iter().enumerate() {
        layout.insert((1, a.attnum), i);
    }
    let vals: Vec<Option<types::Datum>> = (row.iter())
        .map(|v| match v {
            dec::Value::Datum(d) => Some(ext::host::host_datum(d.clone())),
            _ => None,
        })
        .collect();
    let snap = env.xact.snapshot();
    // context-free is fine: an empty query reads no tables
    let planned = crate::plan::plan(
        cat,
        &crate::analyze::empty_query(crate::nodes::CmdType::Select),
    )?;
    let cx = crate::exec::ExecCx::new(
        env.xact.cluster(),
        env.xact,
        &snap,
        IoCx {
            cat,
            sp: io.sp,
            cfg: io.cfg,
            dt: io.dt,
            env: io.env,
        },
        env.cancel,
        &planned,
    );
    for f in filters {
        let mut e = crate::nodes::read::string_to_node(f)?;
        crate::generated::expand_in_expr_at(cat, relid, &mut e, 1);
        let st = compile(cat, &e, &layout)?;
        if st.eval(&vals, &cx, None)?.is_some_and(|d| d.as_bool()) {
            return Ok(true);
        }
    }
    Ok(false)
}
