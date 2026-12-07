//! contrib/bloom glue between the catalogs, the opclasses' hash functions
//! and `storage::bloom`: an index's state (blutils.c `initBloomState`),
//! its signatures (`BloomFormTuple`) and bitmap scans (blscan.c
//! `blgetbitmap`).

use crate::exec::ExecCx;
use crate::gistutil::ScanQuals;
use crate::nodes::IndexScanSpec;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use storage::bloom::{BloomIndex, Opts};
use storage::gist::scan::KeyTest;
use storage::{Oid, Tid};
use types::{Datum, Support};

/// `BLOOM_HASH_PROC`.
const BLOOM_HASH_PROC: i16 = 1;

pub(crate) struct BloomInfo {
    pub ix: BloomIndex,
    /// The hash function of each column's opclass.
    pub hashes: Vec<Support>,
    pub opts: Opts,
}

/// `index_open` + `initBloomState` of bloom index `index`: the options
/// are the metapage's, or the reloptions' while the index is being built.
pub(crate) fn bloom_index(
    cat: &CatalogSnapshot,
    c: &storage::Cluster,
    index: Oid,
) -> Result<BloomInfo> {
    let lookup = || {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for relation %u", index
        )
    };
    let rel = cat.rel(index).ok_or_else(lookup)?;
    let ind = cat.index(index).ok_or_else(lookup)?;
    let mut hashes = Vec::new();
    for i in 0..ind.indnkeyatts as usize {
        let o = cat.opclass(ind.indclass[i]).ok_or_else(lookup)?;
        let (fam, t) = (o.opcfamily, o.opcintype);
        let p = cat
            .amproc(fam, t, t, BLOOM_HASH_PROC)
            .ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "missing support function %d(%u,%u) in opfamily %u",
                    BLOOM_HASH_PROC as i32,
                    t,
                    t,
                    fam
                )
            })?
            .amproc;
        hashes.push(crate::exec::expr::function_support(cat, p)?.0);
    }
    let ix = BloomIndex {
        loc: cat.locator(c, index)?,
        name: rel.relname.clone(),
    };
    let opts = if c.fork_nblocks(ix.loc, storage::Fork::Main)? > 0 {
        storage::bloom::read_opts(c, &ix)?
    } else {
        Opts::from_reloptions(rel.reloptions.as_deref().unwrap_or(&[]))
    };
    Ok(BloomInfo { ix, hashes, opts })
}

fn hash_of(info: &BloomInfo, col: usize, v: &Datum) -> Result<i32> {
    Ok(info.hashes[col].call(std::slice::from_ref(v))?.as_i32())
}

/// `BloomFormTuple`'s signature of a row's key values (NULLs add no bits).
pub(crate) fn signature(info: &BloomInfo, values: &[Option<Datum>]) -> Result<Vec<u16>> {
    let mut sign = vec![0u16; info.opts.length];
    for (i, v) in values.iter().enumerate().take(info.hashes.len()) {
        if let Some(v) = v {
            storage::bloom::sign_value(&info.opts, &mut sign, hash_of(info, i, v)?, i);
        }
    }
    Ok(sign)
}

/// A bloom bitmap scan's conditions, compiled.
pub(crate) struct BloomKeys {
    info: BloomInfo,
    q: ScanQuals,
}

impl BloomKeys {
    pub fn new(cx: &ExecCx, spec: &IndexScanSpec) -> Result<BloomKeys> {
        Ok(BloomKeys {
            info: bloom_index(cx.io.cat, cx.cluster, spec.indexid)?,
            q: ScanQuals::new(cx, spec)?,
        })
    }

    /// The candidate heap TIDs (the executor rechecks every condition).
    pub fn tids(&self, cx: &ExecCx) -> Result<Vec<Tid>> {
        let Some((keys, _)) = self.q.keys(cx)? else {
            // a NULL comparison value matches nothing
            return Ok(Vec::new());
        };
        let mut sign = vec![0u16; self.info.opts.length];
        for k in &keys {
            if let KeyTest::Op { arg, .. } = &k.test {
                let h = hash_of(&self.info, k.attno - 1, arg)?;
                storage::bloom::sign_value(&self.info.opts, &mut sign, h, k.attno - 1);
            }
        }
        storage::bloom::scan(cx.cluster, &self.info.ix, &sign)
    }
}
