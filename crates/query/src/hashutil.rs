//! Hash index glue between the catalogs, the opclass hash functions (the
//! `types` builtins hash joins use too) and `storage::hash`: an index's
//! state, its hash codes (hashutil.c `_hash_datum2hashkey`,
//! `_hash_datum2hashkey_type`) and `=` scans (hashsearch.c `_hash_first`).

use crate::exec::ExecCx;
use crate::exec::expr::{ExprState, Layout, compile};
use crate::nodes::{Expr, IndexScanSpec};
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use storage::hash::{HASH_DEFAULT_FILLFACTOR, HashIndex};
use storage::{Oid, Tid};
use types::{Datum, Support};

/// `HASHSTANDARD_PROC`.
const HASHSTANDARD_PROC: i16 = 1;

/// A hash index and the hash function of its column's type.
pub(crate) struct HashInfo {
    pub ix: HashIndex,
    pub hash: Support,
}

fn no_hash_proc(t: Oid, fam: Oid) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "missing support function %d(%u,%u) in opfamily %u", HASHSTANDARD_PROC as i32, t, t, fam
    )
}

/// The opfamily's hash function for type `t` (`index_getprocinfo`).
fn hash_proc(cat: &CatalogSnapshot, fam: Oid, t: Oid) -> Result<(Oid, Support)> {
    let p = cat
        .amproc(fam, t, t, HASHSTANDARD_PROC)
        .ok_or_else(|| no_hash_proc(t, fam))?
        .amproc;
    Ok((p, crate::exec::expr::function_support(cat, p)?.0))
}

/// `index_open` of hash index `index`.
pub(crate) fn hash_index(
    cat: &CatalogSnapshot,
    c: &storage::Cluster,
    index: Oid,
) -> Result<HashInfo> {
    let lookup = || {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for relation %u", index
        )
    };
    let rel = cat.rel(index).ok_or_else(lookup)?;
    let ind = cat.index(index).ok_or_else(lookup)?;
    let o = cat.opclass(ind.indclass[0]).ok_or_else(lookup)?;
    let (procid, hash) = hash_proc(cat, o.opcfamily, o.opcintype)?;
    let fillfactor = (rel.reloptions.iter().flatten())
        .find_map(|o| o.strip_prefix("fillfactor=")?.parse().ok())
        .unwrap_or(HASH_DEFAULT_FILLFACTOR);
    Ok(HashInfo {
        ix: HashIndex {
            loc: cat.locator(c, index)?,
            name: rel.relname.clone(),
            procid,
            fillfactor,
        },
        hash,
    })
}

/// `_hash_datum2hashkey`.
pub(crate) fn hashkey(f: &Support, v: &Datum) -> Result<u32> {
    Ok(f.call(std::slice::from_ref(v))?.as_i32() as u32)
}

/// A hash index scan's key: the first `=` condition's comparison value
/// and the hash function of its type (the scan is lossy: the executor
/// rechecks every condition).
pub(crate) struct HashKeys {
    ix: HashIndex,
    arg: ExprState,
    hash: Support,
    /// `col = ANY (array)` (bitmap scans: one scan per element,
    /// `ExecIndexEvalArrayKeys`): the elements' type.
    array: Option<types::array::Elem>,
}

impl HashKeys {
    pub fn new(cx: &ExecCx, spec: &IndexScanSpec) -> Result<HashKeys> {
        let cat = cx.io.cat;
        let info = hash_index(cat, cx.cluster, spec.indexid)?;
        let (opno, arg, array) = match spec.quals.first() {
            Some((_, Expr::Op(o))) => (o.opno, &o.args[1], None),
            Some((_, Expr::ScalarArrayOp(s))) => {
                let et = cat.element_type(cat.base_type(s.args[1].typ()));
                (
                    s.opno,
                    &s.args[1],
                    Some(crate::exec::typeio::elem_info(cat, et)?),
                )
            }
            _ => {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "hash indexes do not support whole-index scans"
                ));
            }
        };
        let ind = cat.index(spec.indexid).unwrap();
        let o_class = cat.opclass(ind.indclass[0]).unwrap();
        let fam = o_class.opcfamily;
        let amop = cat
            .amops_of(opno)
            .find(|a| a.amopfamily == fam && a.amoppurpose == b's')
            .ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "operator %u is not a member of opfamily %u", opno, fam
                )
            })?;
        if amop.amopstrategy != 1 {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "hash indexes support only = operator"
            ));
        }
        // _hash_datum2hashkey_type for a cross-type comparison
        let hash = if amop.amoprighttype == o_class.opcintype {
            info.hash
        } else {
            hash_proc(cat, fam, amop.amoprighttype)?.1
        };
        Ok(HashKeys {
            ix: info.ix,
            arg: compile(cat, arg, &Layout::new())?,
            hash,
            array,
        })
    }

    /// The candidate heap TIDs in bucket order (none for a NULL value),
    /// and the index searches made.
    pub fn tids(&self, cx: &ExecCx) -> Result<(Vec<Tid>, usize)> {
        let v = self.arg.eval(&[], cx, None)?;
        let Some(elem) = &self.array else {
            let Some(v) = v else {
                return Ok((Vec::new(), 1));
            };
            let ssi = storage::predicate::sxact(cx.xact);
            let t = storage::hash::search(cx.cluster, &self.ix, hashkey(&self.hash, &v)?, ssi)?;
            return Ok((t, 1));
        };
        let Some(a) = v else {
            return Ok((Vec::new(), 0));
        };
        let arr = types::array::Array::decode(a.as_bytes(), elem)?;
        let n = arr.items.len();
        let ssi = storage::predicate::sxact(cx.xact);
        let mut out = Vec::new();
        for v in arr.items.into_iter().flatten() {
            let key = hashkey(&self.hash, &v)?;
            out.extend(storage::hash::search(cx.cluster, &self.ix, key, ssi)?);
        }
        Ok((out, n))
    }
}
