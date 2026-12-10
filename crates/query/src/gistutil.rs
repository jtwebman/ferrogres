//! GiST glue between the catalogs, the opclass support functions
//! (`types::gist`, `contrib`) and `storage::gist`: an index's state
//! (gist.c `initGISTstate`), its build options, and the scans
//! (gistscan.c `gistrescan`: scan keys and ORDER BY keys from the plan).

use crate::exec::ExecCx;
use crate::exec::expr::{ExprState, Layout, compile};
use crate::nodes::{Expr, IndexScanSpec};
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use parser::ast::NullTestType;
use std::collections::BTreeSet;
use std::sync::Arc;
use storage::gist::scan::{self, Hit, KeyTest, Mode, OrderBy, ScanKey};
use storage::gist::{GistIndex, build};
use storage::{Oid, Tid};
use types::Datum;
use types::gist::{GistOpclass, RangeOps, RangeType};
use types::range::Canonical;

/// `pg_am` OID of gist.
pub(crate) const GIST_AM_OID: Oid = 783;

/// GiST or SP-GiST: the AMs scanned through [`GistKeys`].
pub(crate) fn gist_like(am: Oid) -> bool {
    am == GIST_AM_OID || am == storage::spgist::SPGIST_AM_OID
}

fn unsupported(name: &str) -> errors::PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "gist operator class \"%s\" is not supported yet", name
    )
}

/// An extension-API GiST opclass as the server's.
struct ExtGist(Arc<dyn ext::gist::GistOpclass>);

impl GistOpclass for ExtGist {
    fn has_compress(&self) -> bool {
        self.0.has_compress()
    }
    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        to_host(self.0.compress(&ext::host::datum(v), leaf))
    }
    fn decompress(&self, k: &Datum) -> Result<Datum> {
        to_host(self.0.decompress(&ext::host::datum(k)))
    }
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        let keys: Vec<ext::Datum> = keys.iter().map(|k| ext::host::datum(k)).collect();
        to_host(self.0.union(&keys.iter().collect::<Vec<_>>()))
    }
    fn penalty(&self, orig: &Datum, add: &Datum) -> Result<f32> {
        let (o, a) = (ext::host::datum(orig), ext::host::datum(add));
        ext::host::host_result(self.0.penalty(&o, &a))
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<types::gist::Split> {
        let s = ext::host::host_result(self.0.picksplit(&ext::host::datums(keys)))?;
        Ok(types::gist::Split {
            left: s.left,
            right: s.right,
            ldatum: ext::host::host_datum(s.ldatum),
            rdatum: ext::host::host_datum(s.rdatum),
        })
    }
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        let (a, b) = (ext::host::datum(a), ext::host::datum(b));
        ext::host::host_result(self.0.same(&a, &b))
    }
    fn consistent(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        subtype: Oid,
        leaf: bool,
    ) -> Result<(bool, bool)> {
        let (k, q) = (ext::host::datum(key), ext::host::datum(query));
        ext::host::host_result(self.0.consistent(&k, &q, strategy, subtype, leaf))
    }
    fn has_distance(&self) -> bool {
        self.0.has_distance()
    }
    fn distance(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        subtype: Oid,
        leaf: bool,
    ) -> Result<(f64, bool)> {
        let (k, q) = (ext::host::datum(key), ext::host::datum(query));
        ext::host::host_result(self.0.distance(&k, &q, strategy, subtype, leaf))
    }
    fn has_fetch(&self) -> bool {
        self.0.has_fetch()
    }
    fn fetch(&self, key: &Datum) -> Result<Datum> {
        to_host(self.0.fetch(&ext::host::datum(key)))
    }
    fn has_sortsupport(&self) -> bool {
        self.0.has_sortsupport()
    }
    fn sort_cmp(&self, a: &Datum, b: &Datum) -> Result<std::cmp::Ordering> {
        let (a, b) = (ext::host::datum(a), ext::host::datum(b));
        ext::host::host_result(self.0.sort_cmp(&a, &b))
    }
}

fn to_host(r: ext::Result<ext::Datum>) -> Result<Datum> {
    ext::host::host_result(r).map(ext::host::host_datum)
}

fn lookup_failed(what: &str, oid: Oid) -> errors::PgError {
    let _ = what;
    error!(
        sqlstate::INTERNAL_ERROR,
        "cache lookup failed for relation %u", oid
    )
}

/// The typcache range info of range type `rng`.
pub(crate) fn range_type(cat: &CatalogSnapshot, rng: Oid) -> Result<RangeType> {
    let r = cat
        .range(rng)
        .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "type %u is not a range type", rng))?;
    let st = cat
        .typ(r.rngsubtype)
        .ok_or_else(|| lookup_failed("type", r.rngsubtype))?;
    let opc = if r.rngsubopc != 0 {
        cat.opclass(r.rngsubopc)
    } else {
        cat.default_opclass(cat.base_type(r.rngsubtype), crate::analyze::BTREE_AM_OID)?
            .and_then(|o| cat.opclass(o))
    };
    let cmp = opc
        .and_then(|o| cat.amproc(o.opcfamily, o.opcintype, o.opcintype, 1))
        .and_then(|p| cat.builtin(p.amproc))
        .ok_or_else(|| {
            error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "GiST indexes on range type %s are not supported yet",
                cat.typ(rng).map_or(String::new(), |t| t.typname.clone())
            )
        })?;
    Ok(RangeType {
        typid: rng,
        elem: crate::exec::typeio::elem_info(cat, r.rngsubtype)?,
        storage: st.typstorage,
        canonical: cat
            .proc(r.rngcanonical)
            .and_then(|p| Canonical::from_prosrc(&p.prosrc))
            .unwrap_or(Canonical::None),
        cmp,
        // ponytail: a subtype_diff that isn't a built-in counts as none
        // (penalties and splits differ from stock's, answers don't)
        subdiff: (r.rngsubdiff != 0)
            .then(|| cat.builtin(r.rngsubdiff))
            .flatten(),
    })
}

/// The support functions of opclass `opclass` on values of type `valtype`
/// (the heap column's or expression's type), with the column's opclass
/// options (`attoptions`).
pub(crate) fn column_opclass(
    cat: &CatalogSnapshot,
    opclass: Oid,
    valtype: Oid,
    attoptions: &[String],
    ecx: &crate::funccmds::ExtCx,
    natts: usize,
) -> Result<Arc<dyn GistOpclass>> {
    let siglen = attoptions
        .iter()
        .find_map(|o| o.strip_prefix("siglen=")?.parse::<usize>().ok());
    let o = cat
        .opclass(opclass)
        .ok_or_else(|| lookup_failed("opclass", opclass))?;
    let (fam, t) = (o.opcfamily, o.opcintype);
    let p = cat
        .amproc(fam, t, t, 1)
        .and_then(|p| cat.proc(p.amproc))
        .ok_or_else(|| unsupported(&o.opcname))?;
    let vt = cat.base_type(valtype);
    match (p.probin.as_deref()).and_then(|l| crate::funccmds::ext_function(cat, l, &p.prosrc)) {
        Some(ext::Function::Gist(f)) => {
            return Ok(Arc::new(ExtGist(ext::host::host_result(f(
                ecx, attoptions,
            ))?)));
        }
        Some(ext::Function::GistIndexed(f)) => {
            // btree_gist's enum opclass needs the type's sort order
            let enum_order: Vec<(Oid, f32)> = if p.prosrc == "gbt_enum_consistent" {
                cat.enums_of(vt).map(|e| (e.oid, e.enumsortorder)).collect()
            } else {
                Vec::new()
            };
            let b = ext::GistBuild {
                options: attoptions,
                natts,
                enum_order: &enum_order,
            };
            return Ok(Arc::new(ExtGist(ext::host::host_result(f(ecx, &b))?)));
        }
        _ => {}
    }
    Ok(match p.prosrc.as_str() {
        "gtsvector_consistent" | "gtsvector_consistent_oldsig" => {
            Arc::new(types::gist::TsvectorOps {
                siglen: siglen.unwrap_or(types::gist::SIGLEN_DEFAULT),
                enc: cat.encoding(),
            })
        }
        "range_gist_consistent" => Arc::new(RangeOps {
            t: range_type(cat, vt)?,
            multi: false,
        }),
        "multirange_gist_consistent" => Arc::new(RangeOps {
            t: range_type(cat, cat.get_multirange_range(vt))?,
            multi: true,
        }),
        s => Arc::from(types::gist::opclass(s).ok_or_else(|| unsupported(&o.opcname))?),
    })
}

/// The heap-side type of each key column of `index` (the column's, or
/// the expression's).
pub(crate) fn value_types(cat: &CatalogSnapshot, index: Oid) -> Result<Vec<Oid>> {
    let ind = cat
        .index(index)
        .ok_or_else(|| lookup_failed("index", index))?;
    let exprs = match &ind.indexprs {
        Some(s) => crate::nodes::read::string_to_list(s)?,
        None => Vec::new(),
    };
    let mut ex = exprs.iter();
    Ok((0..ind.indnkeyatts as usize)
        .map(|i| match ind.indkey[i] {
            0 => ex.next().map_or(0, |e| e.typ()),
            n => cat.attribute(ind.indrelid, n).map_or(0, |a| a.atttypid),
        })
        .collect())
}

/// `initGISTstate` without the session (GUCs read as unset).
pub(crate) fn gist_index(
    cat: &CatalogSnapshot,
    c: &storage::Cluster,
    index: Oid,
) -> Result<GistIndex> {
    gist_index_in(cat, c, index, &crate::funccmds::ExtCx::new(None))
}

/// `initGISTstate` with the session `ecx` (extension opclasses read GUCs).
fn gist_index_in(
    cat: &CatalogSnapshot,
    c: &storage::Cluster,
    index: Oid,
    ecx: &crate::funccmds::ExtCx,
) -> Result<GistIndex> {
    let rel = cat
        .rel(index)
        .ok_or_else(|| lookup_failed("relation", index))?;
    let ind = cat
        .index(index)
        .ok_or_else(|| lookup_failed("index", index))?;
    let nkey = ind.indnkeyatts as usize;
    let vt = value_types(cat, index)?;
    let mut ops = Vec::with_capacity(nkey);
    let cols = cat.columns(index);
    for (i, &t) in vt.iter().enumerate() {
        let opts = cols
            .get(i)
            .and_then(|a| a.attoptions.as_deref())
            .unwrap_or(&[]);
        ops.push(column_opclass(
            cat,
            ind.indclass[i],
            t,
            opts,
            ecx,
            cols.len(),
        )?);
    }
    Ok(GistIndex {
        loc: cat.locator(c, index)?,
        name: rel.relname.clone(),
        atts: cat.columns(index).iter().map(|a| a.attr()).collect(),
        nkey,
        ops,
        enc: cat.encoding(),
    })
}

/// The index's `GiSTOptions`.
pub(crate) fn options(cat: &CatalogSnapshot, index: Oid) -> build::Options {
    let mut o = build::Options::default();
    for opt in cat
        .rel(index)
        .iter()
        .flat_map(|r| r.reloptions.iter().flatten())
    {
        match opt.split_once('=') {
            Some(("fillfactor", v)) => o.fillfactor = v.parse().unwrap_or(o.fillfactor),
            Some(("buffering", v)) => o.buffering_on = v.eq_ignore_ascii_case("on"),
            _ => {}
        }
    }
    o
}

/// `gistcanreturn` for 0-based column `col`.
pub(crate) fn can_return(cat: &CatalogSnapshot, index: Oid, col: usize) -> bool {
    let Some(ind) = cat.index(index) else {
        return false;
    };
    if col >= ind.indnkeyatts as usize {
        return true;
    }
    let Some(o) = cat.opclass(ind.indclass[col]) else {
        return false;
    };
    let (f, t) = (o.opcfamily, o.opcintype);
    cat.amproc(f, t, t, 9).is_some() || cat.amproc(f, t, t, 3).is_none()
}

/// One compiled index condition.
enum Qual {
    Op {
        col: usize,
        strategy: u16,
        subtype: Oid,
        arg: ExprState,
    },
    Null(usize, bool),
}

/// An index scan's conditions and ORDER BY keys, compiled (GiST and
/// SP-GiST share them).
pub(crate) struct ScanQuals {
    quals: Vec<Qual>,
    orderbys: Vec<(usize, u16, Oid, ExprState)>,
}

/// The index a [`GistKeys`] scans.
enum Ix {
    Gist(GistIndex),
    Spg(storage::spgist::SpgIndex),
}

/// A GiST (or SP-GiST: same planner and executor paths) index's
/// conditions and ORDER BY keys, compiled.
pub(crate) struct GistKeys {
    ix: Ix,
    q: ScanQuals,
}

fn amop_of(cat: &CatalogSnapshot, opno: Oid, fam: Oid, purpose: u8) -> Result<(u16, Oid)> {
    cat.amops_of(opno)
        .find(|a| a.amopfamily == fam && a.amoppurpose == purpose)
        .map(|a| (a.amopstrategy as u16, a.amoprighttype))
        .ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "operator %u is not a member of opfamily %u", opno, fam
            )
        })
}

impl GistKeys {
    pub fn new(cx: &ExecCx, spec: &IndexScanSpec) -> Result<GistKeys> {
        let cat = cx.io.cat;
        let ix = if cat.rel_am(spec.indexid) == storage::spgist::SPGIST_AM_OID {
            Ix::Spg(crate::spgistutil::spgist_index(
                cat,
                cx.cluster,
                spec.indexid,
            )?)
        } else {
            Ix::Gist(gist_index_in(
                cat,
                cx.cluster,
                spec.indexid,
                &crate::funccmds::ExtCx::new(Some(&cx.io)),
            )?)
        };
        Ok(GistKeys {
            ix,
            q: ScanQuals::new(cx, spec)?,
        })
    }

    /// SSI: a GiST scan SIREAD-locks the pages it reads (this id, if
    /// serializable); SP-GiST has no `ampredlocks`, so the whole index
    /// is locked up front (`index_beginscan_internal`).
    fn ssi(&self, cx: &ExecCx) -> Option<u64> {
        match &self.ix {
            Ix::Gist(_) => storage::predicate::sxact(cx.xact),
            Ix::Spg(ix) => {
                storage::predicate::lock_relation(cx.xact, &ix.loc);
                None
            }
        }
    }

    /// `gistgetbitmap`: the matching TIDs; returns the index searches.
    pub fn tids(&self, cx: &ExecCx, out: &mut BTreeSet<Tid>) -> Result<usize> {
        let ssi = self.ssi(cx);
        let Some((keys, _)) = self.q.keys(cx)? else {
            return Ok(0);
        };
        let hits = match &self.ix {
            Ix::Gist(ix) => scan::search(cx.cluster, ix, &keys, &[], Mode::Bitmap, ssi)?,
            Ix::Spg(ix) => storage::spgist::scan::search(cx.cluster, ix, &keys, &[], false)?,
        };
        for h in hits {
            out.insert(h.tid);
        }
        Ok(1)
    }

    /// `gistgettuple` until the end: the rows in scan order.
    pub fn hits(&self, cx: &ExecCx) -> Result<(Vec<Hit>, usize)> {
        let ssi = self.ssi(cx);
        let Some((keys, obs)) = self.q.keys(cx)? else {
            return Ok((Vec::new(), 0));
        };
        let hits = match &self.ix {
            Ix::Gist(ix) => scan::search(
                cx.cluster,
                ix,
                &keys,
                &obs,
                Mode::Tuples { want_itup: false },
                ssi,
            )?,
            Ix::Spg(ix) => storage::spgist::scan::search(cx.cluster, ix, &keys, &obs, false)?,
        };
        Ok((hits, 1))
    }
}

impl ScanQuals {
    pub fn new(cx: &ExecCx, spec: &IndexScanSpec) -> Result<ScanQuals> {
        let cat = cx.io.cat;
        let ind = cat.index(spec.indexid).unwrap();
        let fam = |col: usize| {
            cat.opclass(ind.indclass[col - 1])
                .map_or(0, |o| o.opcfamily)
        };
        let empty = Layout::new();
        let mut quals = Vec::new();
        for (col, e) in &spec.quals {
            quals.push(match e {
                Expr::Op(o) => {
                    let (strategy, subtype) = amop_of(cat, o.opno, fam(*col), b's')?;
                    Qual::Op {
                        col: *col,
                        strategy,
                        subtype,
                        arg: compile(cat, &o.args[1], &empty)?,
                    }
                }
                Expr::NullTest(n) => Qual::Null(*col, n.nulltesttype == NullTestType::IsNull),
                _ => {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "unsupported indexqual type: %d", 0
                    ));
                }
            });
        }
        let mut orderbys = Vec::new();
        for (col, e) in &spec.orderbys {
            let Expr::Op(o) = e else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unsupported indexorderby type: %d", 0
                ));
            };
            let (strategy, subtype) = amop_of(cat, o.opno, fam(*col), b'o')?;
            orderbys.push((*col, strategy, subtype, compile(cat, &o.args[1], &empty)?));
        }
        Ok(ScanQuals { quals, orderbys })
    }

    /// The operator conditions as extension-API scan keys (a NULL
    /// comparison value stays: `SK_ISNULL`).
    pub fn ext_keys(&self, cx: &ExecCx) -> Result<Vec<ext::indexam::ScanKey>> {
        (self.quals.iter())
            .map(|q| match q {
                Qual::Op {
                    col,
                    strategy,
                    subtype,
                    arg,
                } => Ok(ext::indexam::ScanKey {
                    attno: *col,
                    strategy: *strategy,
                    subtype: *subtype,
                    arg: arg.eval(&[], cx, None)?.as_ref().map(ext::host::datum),
                }),
                Qual::Null(..) => Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unsupported indexqual type: %d", 0
                )),
            })
            .collect()
    }

    /// The scan keys (`None`: a NULL comparison value, nothing matches).
    pub fn keys(&self, cx: &ExecCx) -> Result<Option<(Vec<ScanKey>, Vec<OrderBy>)>> {
        let mut keys = Vec::new();
        for q in &self.quals {
            keys.push(match q {
                Qual::Op {
                    col,
                    strategy,
                    subtype,
                    arg,
                } => {
                    let Some(v) = arg.eval(&[], cx, None)? else {
                        return Ok(None);
                    };
                    ScanKey {
                        attno: *col,
                        test: KeyTest::Op {
                            strategy: *strategy,
                            subtype: *subtype,
                            arg: v,
                        },
                    }
                }
                Qual::Null(col, isnull) => ScanKey {
                    attno: *col,
                    test: if *isnull {
                        KeyTest::IsNull
                    } else {
                        KeyTest::IsNotNull
                    },
                },
            });
        }
        let mut obs = Vec::new();
        for (col, strategy, subtype, arg) in &self.orderbys {
            obs.push(OrderBy {
                attno: *col,
                strategy: *strategy,
                subtype: *subtype,
                arg: arg.eval(&[], cx, None)?,
            });
        }
        Ok(Some((keys, obs)))
    }
}
