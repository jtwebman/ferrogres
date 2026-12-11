//! SP-GiST glue between the catalogs, the opclass support functions
//! (`types::spgist`) and `storage::spgist`: an index's state (spgutils.c
//! `initSpGistState`). Scans go through [`crate::gistutil::GistKeys`].

use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use std::sync::Arc;
use storage::Oid;
use storage::spgist::{DEFAULT_FILLFACTOR, SpgIndex};

fn unsupported(name: &str) -> errors::PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "spgist operator class \"%s\" is not supported yet", name
    )
}

/// `initSpGistState` for index `index`.
pub(crate) fn spgist_index(
    cat: &CatalogSnapshot,
    c: &storage::Cluster,
    index: Oid,
) -> Result<SpgIndex> {
    let lookup = || {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for relation %u", index
        )
    };
    let rel = cat.rel(index).ok_or_else(lookup)?;
    let ind = cat.index(index).ok_or_else(lookup)?;
    let o = cat.opclass(ind.indclass[0]).ok_or_else(lookup)?;
    let (fam, t) = (o.opcfamily, o.opcintype);
    let config = cat
        .amproc(fam, t, t, 1)
        .and_then(|p| cat.proc(p.amproc))
        .ok_or_else(|| unsupported(&o.opcname))?;
    let vt = crate::gistutil::value_types(cat, index)?;
    // the built-in opclass by the config function's symbol (an internal row's)
    let sym = crate::plan::support::internal(cat, config.oid);
    let ops: Arc<dyn types::spgist::SpgOpclass> = if sym == "spg_range_quad_config" {
        Arc::new(types::spgist_range::RangeQuad {
            t: crate::gistutil::range_type(cat, cat.base_type(vt[0]))?,
        })
    } else if sym == "spg_text_config" && types::mb::stored_differently(cat.encoding()) {
        Arc::new(types::spgist_text::StoredTextOps {
            enc: cat.encoding(),
        })
    } else {
        types::spgist::opclass(sym)
            .ok_or_else(|| unsupported(&o.opcname))?
            .into()
    };
    let key_varlena = cat
        .typ(cat.base_type(vt[0]))
        .is_some_and(|t| t.typlen == -1);
    Ok(SpgIndex {
        loc: cat.locator(c, index)?,
        name: rel.relname.clone(),
        atts: cat.columns(index).iter().map(|a| a.attr()).collect(),
        key_varlena,
        config: ops.config(),
        ops,
        fillfactor: (rel.reloptions.iter().flatten())
            .find_map(|o| o.strip_prefix("fillfactor=")?.parse().ok())
            .unwrap_or(DEFAULT_FILLFACTOR),
    })
}

/// `spgcanreturn`.
pub(crate) fn can_return(
    cat: &CatalogSnapshot,
    c: &storage::Cluster,
    index: Oid,
    col: usize,
) -> bool {
    col > 0 || spgist_index(cat, c, index).is_ok_and(|s| s.config.can_return)
}
