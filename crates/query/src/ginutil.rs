//! GIN glue between the catalogs, the opclass support functions
//! (`types::gin`, extension opclasses) and `storage::gin`: what an index's
//! columns need (ginutil.c `initGinState`), a row's entries
//! (`ginExtractEntries`), and the bitmap scan (ginscan.c `ginNewScanKey`,
//! ginget.c `gingetbitmap`, ginlogic.c).
//!
//! The scan computes each scan entry's TID set, then asks each key's
//! consistent function about every candidate TID with exact entry
//! matches; the bitmap heap scan rechecks every row anyway, so this is
//! stock's answer without its lossy pages and ordered iteration.

use crate::exec::ExecCx;
use crate::exec::expr::{ExprState, Layout, compile};
use crate::exec::typeio::IoCx;
use crate::nodes::{Expr, IndexScanSpec};
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use std::collections::BTreeSet;
use storage::gin::{self, GinIndex, Key};
use storage::{Oid, Tid};
use types::Datum;
use types::gin::{
    GinOpclass, GinQuery, SEARCH_MODE_ALL, SEARCH_MODE_DEFAULT, SEARCH_MODE_EVERYTHING,
    SEARCH_MODE_INCLUDE_EMPTY,
};

/// `GIN_AM_OID`.
pub(crate) const GIN_AM_OID: Oid = 2742;
const BTREE_AM_OID: Oid = 403;

/// An index's GIN state (`GinState`).
pub(crate) struct GinInfo {
    pub ix: GinIndex,
    pub ops: Vec<Box<dyn GinOpclass>>,
    /// Per column: has a comparePartial proc (`canPartialMatch`).
    pub can_partial: Vec<bool>,
    /// `GinGetUseFastUpdate`.
    pub fastupdate: bool,
    /// The `gin_pending_list_limit` reloption, in kB.
    pub pending_list_limit: Option<usize>,
}

/// The session's memory GUC `name` in kB (its boot value without one).
pub(crate) fn mem_kb(io: &IoCx, name: &str) -> usize {
    match io.env.as_ref() {
        Some(env) => env.guc.guc().int(name).max(64) as usize,
        None => 4096,
    }
}

/// `gininsert`: index heap row `tid` with entries `e`, through the
/// pending list when `fastupdate` is on.
pub(crate) fn insert(cx: &ExecCx, g: &GinInfo, e: &[Key], tid: Tid) -> Result<()> {
    if !g.fastupdate {
        return gin::build::insert(cx.xact, &g.ix, e, tid);
    }
    // GinGetPendingListCleanupSize
    let limit = g
        .pending_list_limit
        .unwrap_or_else(|| mem_kb(&cx.io, "gin_pending_list_limit"));
    let work_mem = mem_kb(&cx.io, "work_mem");
    gin::fast::insert(cx.xact, &g.ix, e, tid, limit, work_mem)
}

/// An extension-API GIN opclass as the server's; its query rides in
/// `GinQuery::extra`.
struct ExtGin(Box<dyn ext::gin::GinOpclass>);

fn ext_query(q: &GinQuery) -> &ext::gin::GinQuery {
    q.extra
        .downcast_ref()
        .expect("GIN query of an extension opclass")
}

impl GinOpclass for ExtGin {
    fn extract_value(&self, v: &Datum) -> Result<Vec<Option<Datum>>> {
        let keys = ext::host::host_result(self.0.extract_value(&ext::host::datum(v)))?;
        Ok(keys
            .into_iter()
            .map(|k| k.map(ext::host::host_datum))
            .collect())
    }
    fn extract_query(&self, q: &Datum, strategy: u16) -> Result<GinQuery> {
        self.extract_query_dt(q, strategy, &types::DateTimeConfig::default())
    }
    fn extract_query_dt(
        &self,
        q: &Datum,
        strategy: u16,
        dt: &types::DateTimeConfig,
    ) -> Result<GinQuery> {
        let dt = ext::host::datetime_config(dt);
        let q =
            ext::host::host_result(self.0.extract_query_dt(&ext::host::datum(q), strategy, &dt))?;
        Ok(GinQuery {
            entries: (q.entries.iter().cloned())
                .map(|k| k.map(ext::host::host_datum))
                .collect(),
            partial: q.partial.clone(),
            search_mode: q.search_mode,
            extra: Box::new(q),
        })
    }
    fn consistent(&self, q: &GinQuery, strategy: u16, check: &[bool]) -> Result<bool> {
        ext::host::host_result(self.0.consistent(ext_query(q), strategy, check))
    }
    fn compare_partial(&self, q: &GinQuery, i: usize, key: &Datum, strategy: u16) -> Result<i32> {
        let key = ext::host::datum(key);
        ext::host::host_result(self.0.compare_partial(ext_query(q), i, &key, strategy))
    }
}

fn unsupported(name: &str) -> errors::PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "gin operator class \"%s\" is not supported yet", name
    )
}

/// The support functions of opclass `opclass` with keys of type
/// `keytype`, and whether it can do partial matches.
pub(crate) fn column_opclass(
    cat: &CatalogSnapshot,
    opclass: Oid,
    keytype: Oid,
    ecx: &crate::funccmds::ExtCx,
) -> Result<(Box<dyn GinOpclass>, bool)> {
    let o = cat.opclass(opclass).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for opclass %u", opclass
        )
    })?;
    let (fam, t) = (o.opcfamily, o.opcintype);
    let p = cat
        .amproc(fam, t, t, 2)
        .and_then(|p| cat.proc(p.amproc))
        .ok_or_else(|| unsupported(&o.opcname))?;
    // intarray's extractValue is the core ginarrayextract: its builder is
    // registered under extractQuery (support 3)
    let ext_of = |p: &catalog::PgProc| {
        (p.probin.as_deref()).and_then(|l| crate::funccmds::ext_function(cat, l, &p.prosrc))
    };
    let ext = ext_of(p).or_else(|| {
        let q = cat.amproc(fam, t, t, 3).and_then(|q| cat.proc(q.amproc))?;
        ext_of(q).filter(|f| matches!(f, ext::Function::Gin(_)))
    });
    let ops: Box<dyn GinOpclass> = if let Some(ext::Function::Gin(f)) = ext {
        Box::new(ExtGin(ext::host::host_result(f(ecx))?))
    } else {
        let elem = crate::exec::typeio::elem_info(cat, keytype).ok();
        types::gin::opclass(&p.prosrc, elem, cat.encoding())
            .ok_or_else(|| unsupported(&o.opcname))?
    };
    Ok((ops, cat.amproc(fam, t, t, 5).is_some()))
}

/// `initGinState`.
pub(crate) fn gin_info(
    cat: &CatalogSnapshot,
    c: &storage::Cluster,
    index: Oid,
    ecx: &crate::funccmds::ExtCx,
) -> Result<GinInfo> {
    let rel = cat.rel(index).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for relation %u", index
        )
    })?;
    let ind = cat.index(index).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for index %u", index
        )
    })?;
    let cols = cat.columns(index);
    let mut keys = Vec::new();
    let mut cmp = Vec::new();
    let mut ops = Vec::new();
    let mut can_partial = Vec::new();
    for (i, a) in cols.iter().enumerate().take(ind.indnkeyatts as usize) {
        let opc = ind.indclass[i];
        let o = cat.opclass(opc).ok_or_else(|| unsupported("?"))?;
        let (fam, t) = (o.opcfamily, o.opcintype);
        let kt = a.atttypid;
        let proc = match cat.amproc(fam, t, t, 1) {
            Some(p) => Some(p.amproc),
            None => cat
                .default_opclass(kt, BTREE_AM_OID)?
                .and_then(|bo| cat.opclass(bo))
                .and_then(|bo| cat.amproc(bo.opcfamily, kt, kt, 1))
                .map(|p| p.amproc),
        };
        // text keys order by the stored bytes in a non-UTF8 database (P1-350d)
        let enc = cat.encoding();
        let coll = ind.indcollation.get(i).copied().filter(|&c| c != 0);
        let f = proc
            .filter(|_| types::mb::stored_differently(enc))
            .and_then(|p| {
                types::encoded_gin(&cat.proc(p)?.prosrc, enc)
                    .or_else(|| cat.collated_builtin(p, coll.unwrap_or(100)))
            })
            .or_else(|| proc.and_then(|p| cat.support(p)))
            .ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "could not identify a comparison function for type %s",
                    cat.typ(kt).map_or(String::new(), |t| t.typname.clone())
                )
            })?;
        let (op, partial) = column_opclass(cat, opc, kt, ecx)?;
        keys.push(a.attr());
        cmp.push(f);
        ops.push(op);
        can_partial.push(partial);
    }
    let (mut fastupdate, mut pending_list_limit) = (true, None);
    for opt in rel.reloptions.iter().flatten() {
        match opt.split_once('=') {
            Some(("fastupdate", v)) => fastupdate = crate::varcmds::parse_bool(v).unwrap_or(true),
            Some(("gin_pending_list_limit", v)) => pending_list_limit = v.parse().ok(),
            _ => {}
        }
    }
    Ok(GinInfo {
        ix: GinIndex {
            loc: cat.locator(c, index)?,
            name: rel.relname.clone(),
            keys,
            cmp,
            enc: cat.encoding(),
        },
        ops,
        can_partial,
        fastupdate,
        pending_list_limit,
    })
}

/// `ginExtractEntries` for every column of one row's index values.
pub(crate) fn entries(g: &GinInfo, values: &[Option<Datum>]) -> Result<Vec<Key>> {
    let mut out = Vec::new();
    for (i, v) in values.iter().enumerate().take(g.ops.len()) {
        let raw = match v {
            None => None,
            Some(d) => Some(g.ops[i].extract_value(d)?),
        };
        out.extend(gin::build::extract_entries(&g.ix, i as u16 + 1, raw)?);
    }
    Ok(out)
}

/// One index condition of a bitmap scan: `col op value`.
struct Qual {
    col: usize,
    strategy: u16,
    arg: ExprState,
}

/// A GIN index's conditions, compiled (`GinScanOpaque` before keys).
pub(crate) struct GinKeys {
    info: GinInfo,
    quals: Vec<Qual>,
}

/// `GinScanKey`.
struct ScanKey {
    attnum: u16,
    strategy: u16,
    query: GinQuery,
    mode: i32,
    exclude_only: bool,
    /// The hidden entry's category, if any.
    hidden: Option<i8>,
}

impl GinKeys {
    pub fn new(cx: &ExecCx, spec: &IndexScanSpec) -> Result<GinKeys> {
        let cat = cx.io.cat;
        let info = gin_info(
            cat,
            cx.cluster,
            spec.indexid,
            &crate::funccmds::ExtCx::new(Some(&cx.io)),
        )?;
        let ind = cat.index(spec.indexid).unwrap();
        let empty = Layout::new();
        let mut quals = Vec::new();
        for (col, e) in &spec.quals {
            let fam = cat
                .opclass(ind.indclass[col - 1])
                .map_or(0, |o| o.opcfamily);
            let Expr::Op(o) = e else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unsupported GIN indexqual type: %d", 0
                ));
            };
            let strategy = cat
                .amops_of(o.opno)
                .find(|a| a.amopfamily == fam)
                .map(|a| a.amopstrategy as u16)
                .ok_or_else(|| {
                    error!(
                        sqlstate::INTERNAL_ERROR,
                        "operator %u is not a member of opfamily %u", o.opno, fam
                    )
                })?;
            quals.push(Qual {
                col: *col,
                strategy,
                arg: compile(cat, &o.args[1], &empty)?,
            });
        }
        Ok(GinKeys { info, quals })
    }

    /// `ginNewScanKey`: `None` when nothing can match (`isVoidRes`).
    fn scan_keys(&self, cx: &ExecCx) -> Result<Option<Vec<ScanKey>>> {
        let mut keys = Vec::new();
        let mut normal = vec![false; self.info.ops.len()];
        for q in &self.quals {
            let Some(v) = q.arg.eval(&[], cx, None)? else {
                return Ok(None);
            };
            let query = self.info.ops[q.col - 1].extract_query_dt(&v, q.strategy, cx.io.dt)?;
            let mut mode = query.search_mode;
            if !(SEARCH_MODE_DEFAULT..=SEARCH_MODE_ALL).contains(&mode) {
                mode = SEARCH_MODE_ALL;
            }
            if query.entries.is_empty() && mode == SEARCH_MODE_DEFAULT {
                return Ok(None);
            }
            if mode != SEARCH_MODE_ALL {
                normal[q.col - 1] = true;
            }
            keys.push(ScanKey {
                attnum: q.col as u16,
                strategy: q.strategy,
                query,
                mode,
                exclude_only: mode == SEARCH_MODE_ALL,
                hidden: match mode {
                    SEARCH_MODE_INCLUDE_EMPTY => Some(gin::GIN_CAT_EMPTY_ITEM),
                    SEARCH_MODE_EVERYTHING => Some(gin::GIN_CAT_EMPTY_QUERY),
                    _ => None,
                },
            });
        }
        for k in &mut keys {
            if k.mode == SEARCH_MODE_ALL && !normal[k.attnum as usize - 1] {
                k.exclude_only = false;
                k.hidden = Some(gin::GIN_CAT_EMPTY_QUERY);
                normal[k.attnum as usize - 1] = true;
            }
        }
        Ok(Some(keys))
    }

    fn entry_key(k: &ScanKey, i: usize) -> Key {
        match &k.query.entries[i] {
            Some(d) => Key::norm(k.attnum, d.clone()),
            None => Key::special(k.attnum, gin::GIN_CAT_NULL_KEY),
        }
    }

    fn is_partial(&self, k: &ScanKey, i: usize) -> bool {
        self.info.can_partial[k.attnum as usize - 1]
            && k.query.partial.get(i).copied().unwrap_or(false)
    }

    /// The TIDs of a key's entries (user entries, then the hidden one).
    fn entry_sets(&self, cx: &ExecCx, k: &ScanKey, ssi: Option<u64>) -> Result<Vec<Vec<Tid>>> {
        let c = cx.cluster;
        let ix = &self.info.ix;
        let mut out = Vec::new();
        for i in 0..k.query.entries.len() {
            cx.check_cancel()?;
            let key = Self::entry_key(k, i);
            out.push(if self.is_partial(k, i) {
                let ops = &self.info.ops[k.attnum as usize - 1];
                let mut cmp = |d: &Datum| ops.compare_partial(&k.query, i, d, k.strategy);
                gin::scan::matching_tids(c, ix, &key, gin::scan::Walk::Partial(&mut cmp), ssi)?
            } else {
                gin::scan::entry_tids(c, ix, &key, ssi)?
            });
        }
        match k.hidden {
            Some(gin::GIN_CAT_EMPTY_QUERY) => out.push(gin::scan::matching_tids(
                c,
                ix,
                &Key::special(k.attnum, gin::GIN_CAT_EMPTY_QUERY),
                gin::scan::Walk::Column {
                    all: k.mode == SEARCH_MODE_ALL,
                },
                ssi,
            )?),
            Some(cat) => out.push(gin::scan::entry_tids(
                c,
                ix,
                &Key::special(k.attnum, cat),
                ssi,
            )?),
            None => {}
        }
        Ok(out)
    }

    fn consistent(&self, k: &ScanKey, check: &[bool]) -> Result<bool> {
        self.info.ops[k.attnum as usize - 1].consistent(&k.query, k.strategy, check)
    }

    /// `gingetbitmap`: the matching TIDs; returns the index searches.
    pub fn tids(&self, cx: &ExecCx, out: &mut BTreeSet<Tid>) -> Result<usize> {
        let Some(keys) = self.scan_keys(cx)? else {
            return Ok(1);
        };
        let ssi = storage::predicate::sxact(cx.xact);
        self.scan_pending(cx, &keys, out, ssi)?;
        let mut sets = Vec::new();
        for k in &keys {
            sets.push(self.entry_sets(cx, k, ssi)?);
        }
        let has = |s: &[Tid], t: &Tid| s.binary_search(t).is_ok();
        let mut result: Option<Vec<Tid>> = None;
        for (k, s) in keys.iter().zip(&sets).filter(|(k, _)| !k.exclude_only) {
            let mut cand: Vec<Tid> = s.iter().flatten().copied().collect();
            cand.sort_unstable();
            cand.dedup();
            if let Some(r) = &result {
                cand.retain(|t| has(r, t));
            }
            let n = k.query.entries.len();
            let mut keep = Vec::with_capacity(cand.len());
            for t in cand {
                let check: Vec<bool> = s[..n].iter().map(|e| has(e, &t)).collect();
                if self.consistent(k, &check)? {
                    keep.push(t);
                }
            }
            result = Some(keep);
        }
        let mut result = result.unwrap_or_default();
        for (k, s) in keys.iter().zip(&sets).filter(|(k, _)| k.exclude_only) {
            let n = k.query.entries.len();
            let mut keep = Vec::with_capacity(result.len());
            for t in result {
                let check: Vec<bool> = s[..n].iter().map(|e| has(e, &t)).collect();
                if self.consistent(k, &check)? {
                    keep.push(t);
                }
            }
            result = keep;
        }
        out.extend(result);
        Ok(1)
    }

    /// `scanPendingInsert`: rows in the fast-update pending list.
    fn scan_pending(
        &self,
        cx: &ExecCx,
        keys: &[ScanKey],
        out: &mut BTreeSet<Tid>,
        ssi: Option<u64>,
    ) -> Result<()> {
        let ix = &self.info.ix;
        let rows = gin::scan::pending_rows(cx.cluster, ix, ssi)?;
        for (tid, rkeys) in rows {
            cx.check_cancel()?;
            let mut ok = true;
            let mut checks = Vec::with_capacity(keys.len());
            for k in keys {
                let mine: Vec<&Key> = rkeys.iter().filter(|r| r.attnum == k.attnum).collect();
                let mut check = Vec::new();
                for i in 0..k.query.entries.len() {
                    let q = Self::entry_key(k, i);
                    let m = if self.is_partial(k, i) {
                        let ops = &self.info.ops[k.attnum as usize - 1];
                        let mut m = false;
                        for r in &mine {
                            if r.cat != gin::GIN_CAT_NORM_KEY
                                || gin::compare_entries(ix, k.attnum, &q, r)? > 0
                            {
                                continue;
                            }
                            let c = ops.compare_partial(
                                &k.query,
                                i,
                                r.datum.as_ref().unwrap(),
                                k.strategy,
                            )?;
                            if c == 0 {
                                m = true;
                                break;
                            }
                            if c > 0 {
                                break;
                            }
                        }
                        m
                    } else {
                        let mut m = false;
                        for r in &mine {
                            if gin::compare_entries(ix, k.attnum, &q, r)? == 0 {
                                m = true;
                                break;
                            }
                        }
                        m
                    };
                    check.push(m);
                }
                let hidden = match k.hidden {
                    Some(gin::GIN_CAT_EMPTY_QUERY) => mine
                        .iter()
                        .any(|r| k.mode != SEARCH_MODE_ALL || r.cat != gin::GIN_CAT_NULL_ITEM),
                    Some(c) => mine.iter().any(|r| r.cat == c),
                    None => false,
                };
                if !k.exclude_only && !hidden && !check.iter().any(|&b| b) {
                    ok = false;
                    break;
                }
                checks.push(check);
            }
            if !ok {
                continue;
            }
            let mut all = true;
            for (k, check) in keys.iter().zip(&checks) {
                if !self.consistent(k, check)? {
                    all = false;
                    break;
                }
            }
            if all {
                out.insert(tid);
            }
        }
        Ok(())
    }
}
