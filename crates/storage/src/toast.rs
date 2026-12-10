//! TOAST reads: fetch an out-of-line value's chunks from its TOAST table
//! and reassemble (and decompress) it. Matches src/backend/access/common/
//! detoast.c (`detoast_attr`, `toast_fetch_datum`, `toast_fetch_datum_slice`)
//! and src/backend/access/heap/heaptoast.c (`heap_fetch_toast_slice`).
//!
//! A TOAST table (`pg_toast.pg_toast_<relid>`) has rows (chunk_id oid,
//! chunk_seq int4, chunk_data bytea): value `va_valueid` is chunks 0..n of
//! `TOAST_MAX_CHUNK_SIZE` bytes each, the last one shorter. The stored bytes
//! are the value without its varlena header; for a compressed value that's
//! `va_tcinfo` and the compressed data.
//!
//! [`crate::HeapTuple::deform`] calls [`detoast`] for every external
//! pointer, so readers only ever see plain values. Writes (creating TOAST
//! values) are P2-6.

use crate::clog::INVALID_XID;
use crate::heap::{
    HEADER_LEN, HEAP_HASNULL, HEAP_XMAX_INVALID, HEAP_XMAX_IS_MULTI, HEAP_XMIN_COMMITTED, HeapScan,
    Vis, xmax_locked_only,
};
use crate::smgr::DEFAULT_TABLESPACE;
use crate::{Cluster, Db, Oid, RelFileLocator, bootstrap};
use errors::{PgError, Result, error, sqlstate};
use types::varlena::{self, External, Varlena};

/// `TOAST_MAX_CHUNK_SIZE` for 8 kB pages (checked against `pg_control`).
pub const TOAST_MAX_CHUNK_SIZE: i32 = 1996;

/// `template1`: where a shared catalog's TOAST table is looked up (shared
/// relations have a `pg_class` row in every database).
const TEMPLATE1: Oid = 1;

/// An opened TOAST table and its `(chunk_id, chunk_seq)` index (`None`
/// if it has none: fetches scan the table).
struct ToastRel {
    name: String,
    loc: RelFileLocator,
    index: Option<BtIndex>,
}

/// The relcache part TOAST reads need: `(database, toastrelid)` → the
/// `pg_class` file and the TIDs of the TOAST table's and its index's rows
/// in it, as last found. [`open`] re-reads those two rows on every use and
/// rescans `pg_class` if either is no longer the latest version.
pub(crate) type RelCache =
    std::sync::Mutex<std::collections::HashMap<(Oid, Oid), (RelFileLocator, Tid, Tid)>>;

/// A transaction's TOAST index lists by `(db, toastrelid)`:
/// `(indexrelid, indisready, indisvalid)` ([`toast_and_index`]).
pub(crate) type IndexLists =
    std::cell::RefCell<std::collections::HashMap<(Oid, Oid), Vec<(Oid, bool, bool)>>>;

type ClassDesc = (Vec<Attr>, [usize; 9]);

/// `pg_class`'s descriptor (up to the last column [`ClassRow`] uses) and
/// the positions of those columns.
fn class_desc() -> ClassDesc {
    let desc = bootstrap::desc(bootstrap::PG_CLASS).expect("pg_class descriptor");
    let col = |name: &str| desc.iter().position(|a| a.name == name).unwrap();
    let idx = [
        col("oid"),
        col("relname"),
        col("relnamespace"),
        col("relfilenode"),
        col("reltablespace"),
        col("relisshared"),
        col("relpersistence"),
        col("reltoastrelid"),
        col("reloptions"),
    ];
    let n = idx.into_iter().max().unwrap() + 1;
    (desc[..n].to_vec(), idx)
}

fn class_row(t: &HeapTuple, (desc, idx): &ClassDesc) -> Result<ClassRow> {
    // an out-of-line relacl/reloptions isn't needed here
    let v = t.deform_with(desc, &mut |_| Ok(Vec::new()))?;
    let get = |i: usize| v[idx[i]].as_ref().ok_or_else(nested);
    Ok(ClassRow {
        oid: get(0)?.as_oid(),
        name: types::nameout(get(1)?.as_bytes()),
        namespace: get(2)?.as_oid(),
        filenode: get(3)?.as_oid(),
        tablespace: get(4)?.as_oid(),
        shared: get(5)?.as_bool(),
        temp: get(6)?.as_char() == b't',
        toastrelid: get(7)?.as_oid(),
        tuple_target: v[idx[8]]
            .as_ref()
            .and_then(|d| toast_tuple_target(d.as_bytes())),
    })
}

/// `xid` (a normal one) neither committed nor running: aborted or crashed.
fn xid_aborted(c: &Cluster, xid: crate::TransactionId) -> Result<bool> {
    Ok(
        xid >= crate::clog::FIRST_NORMAL_XID
            && !c.xid_in_progress(xid)
            && !c.xid_did_commit(xid)?,
    )
}

/// A `pg_class` row version [`open`] may use: its inserter isn't aborted
/// and its deleter hasn't committed.
fn class_version_ok(c: &Cluster, t: &HeapTuple) -> Result<bool> {
    if !heap::satisfies_toast(t) || t.infomask & HEAP_XMIN_COMMITTED == 0 && xid_aborted(c, t.xmin)?
    {
        return Ok(false);
    }
    let dead = t.xmax != INVALID_XID
        && t.infomask & (HEAP_XMAX_INVALID | HEAP_XMAX_IS_MULTI) == 0
        && !xmax_locked_only(t.infomask)
        && c.xid_did_commit(t.xmax)?;
    Ok(!dead)
}

/// The cached `pg_class` row at `tid`, if it is still one [`find_class`]
/// would pick: usable and with no newer version (no updater, or one that
/// aborted).
fn cached_class_row(
    c: &Cluster,
    class: RelFileLocator,
    tid: Tid,
    cd: &ClassDesc,
) -> Result<Option<ClassRow>> {
    let Some(t) = crate::heapam::read_tuple(c, class, tid)? else {
        return Ok(None);
    };
    let m = t.infomask;
    let latest = t.xmax == INVALID_XID
        || m & HEAP_XMAX_INVALID != 0
        || m & HEAP_XMAX_IS_MULTI == 0 && (xmax_locked_only(m) || xid_aborted(c, t.xmax)?);
    if !latest || !class_version_ok(c, &t)? {
        return Ok(None);
    }
    class_row(&t, cd).map(Some)
}

/// The last usable version of the `pg_class` row matching `pred`, over
/// the files `locs` (in order), with its TID.
///
/// Not `Cluster::scan`: the heap may be created by a transaction still in
/// progress, whose pg_class row isn't committed. Take rows whose inserter
/// isn't aborted and whose deleter hasn't committed; the last such version
/// wins (the newest, if our own xact updated it). A rewrite of pg_class
/// not committed yet has its rows in its new file only: that comes last.
/// ponytail: no snapshot (the scan can't see the caller's); fine while
/// nothing rewrites a TOAST table under an open reader.
fn find_class(
    c: &Cluster,
    locs: &[RelFileLocator],
    cd: &ClassDesc,
    pred: &dyn Fn(&ClassRow) -> bool,
) -> Result<Option<(Tid, ClassRow)>> {
    let mut found = None;
    for &l in locs {
        for t in HeapScan::new(c, l, Vis::Toast)? {
            let t = t?;
            if !class_version_ok(c, &t)? {
                continue;
            }
            let r = class_row(&t, cd)?;
            if pred(&r) {
                found = Some((t.tid, r));
            }
        }
    }
    Ok(found)
}

const PG_INDEX: Oid = 2610;

/// `pg_index` up to `indislive` (all fixed width).
fn index_desc() -> Vec<Attr> {
    let cols: [(&str, Oid); 14] = [
        ("indexrelid", 26),
        ("indrelid", 26),
        ("indnatts", 21),
        ("indnkeyatts", 21),
        ("indisunique", 16),
        ("indnullsnotdistinct", 16),
        ("indisprimary", 16),
        ("indisexclusion", 16),
        ("indimmediate", 16),
        ("indisclustered", 16),
        ("indisvalid", 16),
        ("indcheckxmin", 16),
        ("indisready", 16),
        ("indislive", 16),
    ];
    (cols.iter())
        .map(|&(name, typid)| {
            let (len, align) = match typid {
                26 => (4, b'i'),
                21 => (2, b's'),
                _ => (1, b'c'),
            };
            Attr {
                name: name.into(),
                typid,
                len,
                byval: true,
                align,
                storage: b'p',
            }
        })
        .collect()
}

/// A `pg_index` row of [`index_desc`]: `(indexrelid, indrelid,
/// indisready, indisvalid)`.
fn index_row(t: &HeapTuple, desc: &[Attr]) -> Result<(Oid, Oid, bool, bool)> {
    let v = t.deform_with(desc, &mut |_| Ok(Vec::new()))?;
    let get = |i: usize| v[i].as_ref().ok_or_else(nested);
    Ok((
        get(0)?.as_oid(),
        get(1)?.as_oid(),
        get(12)?.as_bool(),
        get(10)?.as_bool(),
    ))
}

/// The index of TOAST table `toast` by `pg_index`, for a TOAST table whose
/// name was changed (allow_system_table_mods): its index isn't then
/// `<name>_index`. The first valid one (`toast_open_indexes`: a REINDEX
/// CONCURRENTLY's new index isn't built yet), else any.
fn toast_index_oid(c: &Cluster, db: Db, toast: Oid) -> Result<Option<Oid>> {
    let desc = index_desc();
    let loc = c.locator(Some(db), PG_INDEX, "pg_index", PG_INDEX, 0)?;
    let mut any = None;
    for t in HeapScan::new(c, loc, Vis::Toast)? {
        let t = t?;
        if !class_version_ok(c, &t)? {
            continue;
        }
        let (index, rel, _, valid) = index_row(&t, &desc)?;
        if rel == toast {
            if valid {
                return Ok(Some(index));
            }
            any.get_or_insert(index);
        }
    }
    Ok(any)
}

/// The file (`relfilenode`, `reltablespace`) of relation `relid` in
/// database `db` by its latest committed `pg_class` row, if it has one.
pub(crate) fn committed_file(c: &Cluster, db: Db, relid: Oid) -> Result<Option<(Oid, Oid)>> {
    let class = c.locator(Some(db), bootstrap::PG_CLASS, "pg_class", 0, 0)?;
    let cd = class_desc();
    for t in c.scan(class)? {
        let r = class_row(&t?, &cd)?;
        if r.oid == relid && r.filenode != 0 {
            return Ok(Some((r.filenode, r.tablespace)));
        }
    }
    Ok(None)
}

/// `table_open(va_toastrelid)` + `toast_open_indexes`, for a value found
/// in relation `heap`: the TOAST table's and its index's `pg_class` rows,
/// read from the heap's database (remembered in [`RelCache`]).
///
fn open(c: &Cluster, heap: RelFileLocator, toastrelid: Oid) -> Result<ToastRel> {
    let db = db_of(c, heap);
    let class = c.locator(Some(db), bootstrap::PG_CLASS, "pg_class", 0, 0)?;
    let pending = c.pending_files_of(Some(db), bootstrap::PG_CLASS);
    let cd = class_desc();
    let key = (db.oid, toastrelid);
    let cached = match pending.is_empty() {
        true => c.toast_rels.lock().unwrap().get(&key).copied(),
        false => None,
    };
    let mut rows = None;
    if let Some((cl, ttid, itid)) = cached
        && cl == class
        && let Some(toast) = cached_class_row(c, class, ttid, &cd)?
        && toast.oid == toastrelid
        && let Some(index) = cached_class_row(c, class, itid, &cd)?
        && index.namespace == toast.namespace
        && index.name == format!("{}_index", toast.name)
    {
        rows = Some((toast, Some(index)));
    }
    let (toast, index) = match rows {
        Some(r) => r,
        None => {
            let mut locs = vec![class];
            locs.extend(pending.iter().map(|&n| RelFileLocator { rel: n, ..class }));
            let Some((ttid, toast)) = find_class(c, &locs, &cd, &|r| r.oid == toastrelid)? else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "could not open relation with OID %u", toastrelid
                ));
            };
            let iname = format!("{}_index", toast.name);
            let mut index = find_class(c, &locs, &cd, &|r| {
                r.namespace == toast.namespace && r.name == iname
            })?;
            if index.is_none()
                && let Some(ioid) = toast_index_oid(c, db, toastrelid)?
            {
                index = find_class(c, &locs, &cd, &|r| r.oid == ioid)?;
            }
            if let Some((itid, _)) = &index
                && pending.is_empty()
            {
                c.toast_rels
                    .lock()
                    .unwrap()
                    .insert(key, (class, ttid, *itid));
            }
            (toast, index.map(|i| i.1))
        }
    };
    // A heap in a file a transaction mapped is read by that transaction:
    // its map changes count.
    let xid = c.pending_relmap_owner(&heap).map_or(0, |o| o.0);
    Ok(match index {
        Some(index) => {
            let t = toast_index(c, xid, db, &toast, &index, heap.backend)?;
            ToastRel {
                name: toast.name,
                loc: t.toast,
                index: Some(t.index),
            }
        }
        None => ToastRel {
            loc: locator_of(c, xid, db, &toast, heap.backend)?,
            name: toast.name,
            index: None,
        },
    })
}

/// `Cluster::locator` with transaction `xid`'s own relation map changes
/// (0: none).
fn locate(
    c: &Cluster,
    xid: crate::TransactionId,
    db: Option<Db>,
    relid: Oid,
    name: &str,
    filenode: Oid,
    spc: Oid,
) -> Result<RelFileLocator> {
    let node = match filenode {
        0 => c.pending_relmap(xid, relid).unwrap_or(0),
        n => n,
    };
    c.locator(db, relid, name, node, spc)
}

fn my_xid(x: &Transaction) -> crate::TransactionId {
    x.top_xid_if_any().unwrap_or(0)
}

fn nested() -> PgError {
    error!(
        sqlstate::DATA_CORRUPTED,
        "unexpected null or TOAST value in pg_class"
    )
}

/// `heap_fetch_toast_slice`: bytes `sliceoffset..sliceoffset+slicelength`
/// of the stored value `valueid` (`attrsize` bytes in all), through the
/// `(chunk_id, chunk_seq)` index (a scan of the table if it has none).
fn fetch_slice(
    c: &Cluster,
    rel: &ToastRel,
    valueid: Oid,
    attrsize: i32,
    sliceoffset: i32,
    slicelength: i32,
) -> Result<Vec<u8>> {
    let max = TOAST_MAX_CHUNK_SIZE;
    let totalchunks = (attrsize - 1) / max + 1;
    let startchunk = sliceoffset / max;
    let endchunk = (sliceoffset + slicelength - 1) / max;
    let all = startchunk == 0 && endchunk == totalchunks - 1;
    // The index scan's rows: chunks of this value (within the slice unless
    // fetching all), in chunk_seq order. No extra key when fetching all,
    // = for one chunk, a range otherwise.
    let tuples: Box<dyn Iterator<Item = Result<HeapTuple>>> = match &rel.index {
        Some(ix) => {
            let seq = |strategy, n: i32| ScanKey {
                attno: 2,
                strategy,
                arg: Some(Datum::from_i32(n)),
                cmp: types::builtin("btint4cmp").expect("btint4cmp").into(),
            };
            let mut keys = vec![chunk_id_key(valueid)];
            if startchunk == endchunk && !all {
                keys.push(seq(BT_EQUAL, startchunk));
            } else if !all {
                keys.push(seq(BT_GREATER_EQUAL, startchunk));
                keys.push(seq(BT_LESS_EQUAL, endchunk));
            }
            // systable_getnext_ordered with the TOAST snapshot. TOAST rows
            // are never updated: the TID is the tuple.
            let scan = BtScan::new(c, ix, keys, false);
            Box::new(scan.filter_map(move |r| {
                let tid = match r {
                    Ok((tid, _)) => tid,
                    Err(e) => return Some(Err(e)),
                };
                match crate::heapam::read_tuple(c, rel.loc, tid) {
                    Ok(Some(t)) if heap::satisfies_toast(&t) => Some(Ok(t)),
                    Ok(_) => None,
                    Err(e) => Some(Err(e)),
                }
            }))
        }
        // ponytail: checksum WARNINGs of this scan are dropped (the error
        // that follows them still surfaces); pass them on once deform can
        // report.
        None => Box::new(HeapScan::new(c, rel.loc, Vis::Toast)?),
    };
    let mut chunks: Vec<(i32, Vec<u8>)> = Vec::new();
    for t in tuples {
        let t = t?;
        let d = &t.data;
        let h = t.hoff as usize;
        let bad = || corrupt_tuple(rel, valueid);
        if t.natts() < 3 || t.infomask & HEAP_HASNULL != 0 && d[HEADER_LEN] & 7 != 7 {
            return Err(bad());
        }
        let field = |off: usize| d.get(h + off..h + off + 4).ok_or_else(bad);
        if u32::from_le_bytes(field(0)?.try_into().unwrap()) != valueid {
            continue;
        }
        let seq = i32::from_le_bytes(field(4)?.try_into().unwrap());
        if !all && !(startchunk..=endchunk).contains(&seq) {
            continue;
        }
        let rest = d.get(h + 8..).ok_or_else(bad)?;
        let (v, _) = varlena::parse(rest)?;
        let Varlena::Plain(data) = v else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "found toasted toast chunk for toast value %u in %s",
                valueid,
                rel.name.as_str()
            ));
        };
        chunks.push((seq, data.to_vec()));
    }
    chunks.sort_by_key(|c| c.0);

    // Chunks are checked to come in sequence, so the slice is built by
    // appending (and a corrupt size never allocates up front).
    let name = rel.name.as_str();
    let mut result = Vec::new();
    let mut expected = startchunk;
    for &(cur, ref data) in &chunks {
        let size = data.len() as i32;
        if cur != expected {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "unexpected chunk number %d (expected %d) for toast value %u in %s",
                cur,
                expected,
                valueid,
                name
            ));
        }
        if cur > endchunk {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "unexpected chunk number %d (out of range %d..%d) for toast value %u in %s",
                cur,
                startchunk,
                endchunk,
                valueid,
                name
            ));
        }
        let expected_size = if cur < totalchunks - 1 {
            max
        } else {
            attrsize - (totalchunks - 1) * max
        };
        if size != expected_size {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "unexpected chunk size %d (expected %d) in chunk %d of %d for toast value %u in %s",
                size,
                expected_size,
                cur,
                totalchunks,
                valueid,
                name
            ));
        }
        let start = if cur == startchunk {
            sliceoffset % max
        } else {
            0
        };
        let end = if cur == endchunk {
            (sliceoffset + slicelength - 1) % max
        } else {
            size - 1
        };
        result.extend_from_slice(&data[start as usize..=end as usize]);
        expected += 1;
    }
    if expected != endchunk + 1 {
        return Err(error!(
            sqlstate::DATA_CORRUPTED,
            "missing chunk number %d for toast value %u in %s", expected, valueid, name
        ));
    }
    Ok(result)
}

fn corrupt_tuple(rel: &ToastRel, valueid: Oid) -> PgError {
    error!(
        sqlstate::DATA_CORRUPTED,
        "unexpected null or malformed chunk for toast value %u in %s",
        valueid,
        rel.name.as_str()
    )
}

/// `toast_fetch_datum_slice` minus the compressed case: stored bytes
/// `sliceoffset..` (at most `slicelength`, all to the end if negative) of
/// an external value in relation `heap`. For `substr` and friends.
pub fn fetch_datum_slice(
    c: &Cluster,
    heap: RelFileLocator,
    ptr: &External,
    mut sliceoffset: i32,
    mut slicelength: i32,
) -> Result<Vec<u8>> {
    let attrsize = ptr.extsize() as i32;
    if sliceoffset >= attrsize {
        sliceoffset = 0;
        slicelength = 0;
    }
    if ptr.is_compressed() && slicelength > 0 {
        slicelength += 4;
    }
    if sliceoffset + slicelength > attrsize || slicelength < 0 {
        slicelength = attrsize - sliceoffset;
    }
    if slicelength == 0 {
        return Ok(Vec::new());
    }
    let rel = open(c, heap, ptr.toastrelid)?;
    fetch_slice(c, &rel, ptr.valueid, attrsize, sliceoffset, slicelength)
}

/// `detoast_attr` of an external pointer found in relation `heap`: the
/// plain value (no varlena header), fetched and decompressed.
pub fn detoast(c: &Cluster, heap: RelFileLocator, ptr: &External) -> Result<Vec<u8>> {
    // toast_fetch_datum
    let attrsize = ptr.extsize() as i32;
    let data = if attrsize == 0 {
        Vec::new()
    } else {
        let rel = open(c, heap, ptr.toastrelid)?;
        fetch_slice(c, &rel, ptr.valueid, attrsize, 0, attrsize)?
    };
    if !ptr.is_compressed() {
        return Ok(data);
    }
    let Some(tcinfo) = data.get(..4) else {
        return Err(error!(sqlstate::DATA_CORRUPTED, "invalid varlena header"));
    };
    let tcinfo = u32::from_le_bytes(tcinfo.try_into().unwrap());
    varlena::decompress(tcinfo, &data[4..])
}

// ---------------------------------------------------------------------------
// Writes: src/backend/access/heap/heaptoast.c heap_toast_insert_or_update,
// src/backend/access/table/toast_helper.c, src/backend/access/common/
// toast_internals.c (toast_compress_datum, toast_save_datum,
// toast_delete_datum).

use crate::Transaction;
use crate::heap::{self, Attr, HeapTuple, Tid};
use crate::nbtree::scan::{BT_EQUAL, BT_GREATER_EQUAL, BT_LESS_EQUAL, BtScan, ScanKey};
use crate::nbtree::{self, BtIndex, KeyCol};
use types::Datum;
use types::varlena::{EXTSIZE_BITS, TOAST_LZ4_COMPRESSION_ID, TOAST_PGLZ_COMPRESSION_ID};

/// `TOAST_TUPLE_THRESHOLD` = `TOAST_TUPLE_TARGET` for 8 kB pages: a tuple
/// longer than this is toasted, down to this size.
pub const TOAST_TUPLE_THRESHOLD: usize = 2032;
/// `TOAST_TUPLE_TARGET_MAIN`: the size `MAIN` columns are squeezed to
/// before going out of line (one tuple per page).
const TOAST_TUPLE_TARGET_MAIN: usize = crate::page::MAX_HEAP_TUPLE_SIZE;
/// `TOAST_POINTER_SIZE`: header, tag and `varatt_external`.
const TOAST_POINTER_SIZE: usize = 18;

/// The `pg_class` columns writers need.
struct ClassRow {
    oid: Oid,
    name: String,
    namespace: Oid,
    filenode: Oid,
    tablespace: Oid,
    shared: bool,
    temp: bool,
    toastrelid: Oid,
    /// `toast_tuple_target` from `reloptions`.
    tuple_target: Option<usize>,
}

/// The `toast_tuple_target=N` item of a `reloptions` array.
fn toast_tuple_target(b: &[u8]) -> Option<usize> {
    let e = types::array::Elem {
        typ: types::typoid::TEXT,
        len: -1,
        byval: false,
        align: b'i',
        delim: b',',
    };
    let a = types::array::Array::decode(b, &e).ok()?;
    a.items.iter().flatten().find_map(|d| {
        std::str::from_utf8(d.as_bytes())
            .ok()?
            .strip_prefix("toast_tuple_target=")?
            .parse()
            .ok()
    })
}

/// All of `pg_class` as `x` sees it, for the database `db`.
///
/// ponytail: a full scan per toasted write (no relcache); the tuples that
/// get here are over 2 kB so the scan is not the cost that matters. Cache
/// it per transaction when bulk loading big rows matters.
fn class_rows(x: &Transaction, db: Db) -> Result<Vec<ClassRow>> {
    let c = x.cluster();
    let cd = class_desc();
    let loc = locate(
        c,
        my_xid(x),
        Some(db),
        bootstrap::PG_CLASS,
        "pg_class",
        0,
        0,
    )?;
    let snap = x.snapshot();
    let mut rows = Vec::new();
    for t in x.scan(loc, &snap)? {
        rows.push(class_row(&t?, &cd)?);
    }
    Ok(rows)
}

fn locator_of(
    c: &Cluster,
    xid: crate::TransactionId,
    db: Db,
    r: &ClassRow,
    backend: Option<u32>,
) -> Result<RelFileLocator> {
    let mut loc = locate(
        c,
        xid,
        (!r.shared).then_some(db),
        r.oid,
        &r.name,
        r.filenode,
        r.tablespace,
    )?;
    if r.temp {
        loc.backend = backend;
    }
    Ok(loc)
}

/// A TOAST table and its `(chunk_id, chunk_seq)` unique btree.
struct ToastRelAndIndex {
    toast: RelFileLocator,
    toastrelid: Oid,
    /// The valid index: reads and the value ID check go through it.
    index: BtIndex,
    /// The other ready indexes (a REINDEX CONCURRENTLY's new one): new
    /// chunks go into them too.
    others: Vec<BtIndex>,
}

/// `RelationGetIndexList` of TOAST table `toast` as `x` sees `pg_index`:
/// `(indexrelid, indisready, indisvalid)`.
fn toast_index_list(
    x: &Transaction,
    db: Db,
    rows: &[ClassRow],
    toast: Oid,
) -> Result<Vec<(Oid, bool, bool)>> {
    let Some(pg_index) = rows.iter().find(|r| r.oid == PG_INDEX) else {
        return Ok(Vec::new());
    };
    let loc = locator_of(x.cluster(), my_xid(x), db, pg_index, None)?;
    let desc = index_desc();
    let snap = x.snapshot();
    let mut out = Vec::new();
    for t in x.scan(loc, &snap)? {
        let (index, rel, ready, valid) = index_row(&t?, &desc)?;
        if rel == toast {
            out.push((index, ready, valid));
        }
    }
    Ok(out)
}

/// `table_open(toastrel, RowExclusiveLock)` + `toast_open_indexes`: lock
/// the TOAST table `toast` of `rows`, then find its indexes. The index
/// list is cached for as long as the lock is held: a REINDEX CONCURRENTLY
/// waits for lockers after each of its catalog commits, so a newly taken
/// lock reads the list again (stock: relcache invalidations accepted when
/// a lock is first taken). `None` if it has no valid index.
fn toast_and_index(
    x: &Transaction,
    db: Db,
    rows: &[ClassRow],
    toast: &ClassRow,
    backend: Option<u32>,
) -> Result<Option<ToastRelAndIndex>> {
    let lock_db = if toast.shared { 0 } else { db.oid };
    let held = x.holds_relation_lock(lock_db, toast.oid, crate::lmgr::ROW_EXCLUSIVE);
    x.lock_relation(lock_db, toast.oid, crate::lmgr::ROW_EXCLUSIVE)?;
    let key = (lock_db, toast.oid);
    let cached = match held {
        true => x.toast_indexes.borrow().get(&key).cloned(),
        false => None,
    };
    let list = match cached {
        Some(l) => l,
        None => {
            let l = toast_index_list(x, db, rows, toast.oid)?;
            x.toast_indexes.borrow_mut().insert(key, l.clone());
            l
        }
    };
    let row = |oid: Oid| rows.iter().find(|r| r.oid == oid);
    let Some(valid) = list.iter().find(|i| i.2).and_then(|i| row(i.0)) else {
        return Ok(None);
    };
    let (c, xid) = (x.cluster(), my_xid(x));
    let mut t = toast_index(c, xid, db, toast, valid, backend)?;
    for &(oid, ready, _) in &list {
        if ready
            && oid != valid.oid
            && let Some(r) = row(oid)
        {
            t.others.push(toast_btindex(c, xid, db, toast, r, backend)?);
        }
    }
    Ok(Some(t))
}

/// TOAST table `toast` and its index `index`, located with transaction
/// `xid`'s relation map changes.
fn toast_index(
    c: &Cluster,
    xid: crate::TransactionId,
    db: Db,
    toast: &ClassRow,
    index: &ClassRow,
    backend: Option<u32>,
) -> Result<ToastRelAndIndex> {
    Ok(ToastRelAndIndex {
        toast: locator_of(c, xid, db, toast, backend)?,
        toastrelid: toast.oid,
        index: toast_btindex(c, xid, db, toast, index, backend)?,
        others: Vec::new(),
    })
}

/// TOAST index `index` of `toast` (columns `chunk_id`, `chunk_seq`).
fn toast_btindex(
    c: &Cluster,
    xid: crate::TransactionId,
    db: Db,
    toast: &ClassRow,
    index: &ClassRow,
    backend: Option<u32>,
) -> Result<BtIndex> {
    let att = |name: &str, typid| Attr {
        name: name.into(),
        typid,
        len: 4,
        byval: true,
        align: b'i',
        storage: b'p',
    };
    let key = |cmp: &str| KeyCol {
        cmp: types::builtin(cmp)
            .expect("btree comparison builtin")
            .into(),
        desc: false,
        nulls_first: false,
    };
    Ok(BtIndex {
        loc: locator_of(c, xid, db, index, backend)?,
        name: index.name.clone(),
        heap_name: toast.name.clone(),
        atts: vec![att("chunk_id", 26), att("chunk_seq", 23)],
        keys: vec![key("btoidcmp"), key("btint4cmp")],
        unique: true,
        nulls_not_distinct: false,
        fillfactor: nbtree::BTREE_DEFAULT_FILLFACTOR,
        deduplicate: true,
        enc: "UTF8",
        shapes: None,
    })
}

/// `rel`'s database. Its default tablespace is `rel.spc` unless the
/// relation was put elsewhere: only the default one holds the
/// database's relation map.
fn db_of(c: &Cluster, rel: RelFileLocator) -> Db {
    if rel.db == 0 {
        return Db {
            oid: TEMPLATE1,
            tablespace: DEFAULT_TABLESPACE,
        };
    }
    let map = format!("{}/pg_filenode.map", crate::smgr::db_path(rel.spc, rel.db));
    Db {
        oid: rel.db,
        tablespace: if rel.spc != DEFAULT_TABLESPACE && c.smgr.file_exists(&map) {
            rel.spc
        } else {
            DEFAULT_TABLESPACE
        },
    }
}

/// Where a relation's out-of-line values go, and its columns'
/// `attcompression` (0 = the default).
struct Target {
    db: Db,
    rows: Vec<ClassRow>,
    /// The TOAST table's position in `rows`.
    toast: usize,
    /// The TOAST table and indexes, once a value goes out of line (only
    /// then is the TOAST table locked).
    t: std::cell::OnceCell<ToastRelAndIndex>,
    compression: Vec<u8>,
    /// `RelationGetToastTupleTarget`.
    tuple_target: usize,
}

/// `rel`'s TOAST target; `None` if it has no TOAST table (or no `pg_class`
/// row, as while bootstrapping).
fn target(x: &Transaction, rel: RelFileLocator, ncols: usize) -> Result<Option<Target>> {
    let c = x.cluster();
    let db = db_of(c, rel);
    let rows = class_rows(x, db)?;
    // Mapped catalogs have relfilenode 0 in pg_class: find them through
    // the relation map (a new file of theirs through our pending change).
    let mapped = match c.pending_relmap_owner(&rel) {
        Some((_, relid)) => Some(relid),
        None => (c.relmap((rel.db != 0).then_some(db))?.0.iter())
            .find(|m| m.1 == rel.rel)
            .map(|m| m.0),
    };
    let Some(heap) = rows.iter().find(|r| match mapped {
        Some(oid) => r.oid == oid && r.filenode == 0,
        None => r.filenode == rel.rel && r.shared == (rel.db == 0),
    }) else {
        return Ok(None);
    };
    let Some(toast) = rows.iter().position(|r| r.oid == heap.toastrelid) else {
        return Ok(None);
    };
    let (heap_oid, tuple_target) = (heap.oid, heap.tuple_target);

    // attcompression: ponytail: a pg_attribute scan per toasted write;
    // needs the relcache's tuple descriptor to avoid it.
    let adesc = bootstrap::desc(bootstrap::PG_ATTRIBUTE).expect("pg_attribute descriptor");
    let acol = |name: &str| adesc.iter().position(|a| a.name == name).unwrap();
    let (rel_i, num_i, comp_i) = (acol("attrelid"), acol("attnum"), acol("attcompression"));
    let n = rel_i.max(num_i).max(comp_i) + 1;
    let aloc = locate(
        c,
        my_xid(x),
        Some(db),
        bootstrap::PG_ATTRIBUTE,
        "pg_attribute",
        0,
        0,
    )?;
    let snap = x.snapshot();
    let mut compression = vec![0u8; ncols];
    for tup in x.scan(aloc, &snap)? {
        let tup = tup?;
        let v = tup.deform_with(&adesc[..n], &mut |_| Err(nested()))?;
        let get = |i: usize| v[i].as_ref().ok_or_else(nested);
        if get(rel_i)?.as_oid() != heap_oid {
            continue;
        }
        let num = get(num_i)?.as_i16();
        if num >= 1 && (num as usize) <= ncols {
            compression[num as usize - 1] = get(comp_i)?.as_char();
        }
    }
    let tuple_target = tuple_target.unwrap_or(TOAST_TUPLE_THRESHOLD);
    Ok(Some(Target {
        db,
        rows,
        toast,
        t: Default::default(),
        compression,
        tuple_target,
    }))
}

/// A column's value while the tuple is being squeezed.
enum Cell {
    /// The caller's value (varlena payload, no header).
    Plain,
    /// `toast_compress_datum`'s result: a whole compressed varlena
    /// (8-byte header, then data).
    Compressed(Vec<u8>),
    /// A whole external pointer (18 bytes).
    External(Vec<u8>),
}

const TOASTCOL_IGNORE: u8 = 1;
const TOASTCOL_INCOMPRESSIBLE: u8 = 2;

struct Col {
    flags: u8,
    /// `tai_size`: the varlena's size as it stands.
    size: usize,
    cell: Cell,
}

impl Col {
    fn external(&self) -> bool {
        matches!(self.cell, Cell::External(_))
    }
    fn compressed(&self) -> bool {
        matches!(self.cell, Cell::Compressed(_))
    }
}

/// `heap_compute_data_size_ext(..., true)` for the tuple as it stands.
fn data_size(desc: &[Attr], values: &[Option<Datum>], cols: &[Col]) -> usize {
    let mut off = 0usize;
    for ((a, v), col) in desc.iter().zip(values).zip(cols) {
        let Some(v) = v else { continue };
        let al = heap::alignby(a.align);
        if a.len > 0 {
            off = off.next_multiple_of(al) + a.len as usize;
        } else if a.len == -1 {
            match &col.cell {
                Cell::External(r) => off += r.len(),
                Cell::Compressed(r) => off = off.next_multiple_of(al) + r.len(),
                Cell::Plain => {
                    let n = v.as_bytes().len();
                    if a.storage != b'p' && types::varlena::can_make_short(n) {
                        off += 1 + n;
                    } else {
                        off = off.next_multiple_of(al) + 4 + n;
                    }
                }
            }
        } else {
            off += v.as_bytes().len() + 1;
        }
    }
    off
}

/// `toast_compress_datum`: the compressed varlena of `payload`, if it
/// saves more than 2 bytes. `method`: `p` or `l`.
pub(crate) fn compress_datum(payload: &[u8], method: u8) -> Result<Option<Vec<u8>>> {
    let (data, cmid) = match method {
        b'p' => (types::pglz::compress(payload), TOAST_PGLZ_COMPRESSION_ID),
        b'l' => (
            types::lz4::compress_default(payload).filter(|d| !d.is_empty()),
            TOAST_LZ4_COMPRESSION_ID,
        ),
        m => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "invalid compression method %c", m as char
            ));
        }
    };
    let Some(data) = data else { return Ok(None) };
    if 8 + data.len() >= payload.len().saturating_sub(2) {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(8 + data.len());
    out.extend_from_slice(&(((8 + data.len()) as u32) << 2 | 0x02).to_le_bytes());
    out.extend_from_slice(&((payload.len() as u32) | cmid << EXTSIZE_BITS).to_le_bytes());
    out.extend_from_slice(&data);
    Ok(Some(out))
}

fn chunk_id_key(id: Oid) -> ScanKey {
    ScanKey {
        attno: 1,
        strategy: BT_EQUAL,
        arg: Some(Datum::from_oid(id)),
        cmp: types::builtin("btoidcmp").expect("btoidcmp").into(),
    }
}

/// The TOAST table's columns: `chunk_id oid, chunk_seq int4, chunk_data
/// bytea` (all storage PLAIN).
fn chunk_desc() -> [Attr; 3] {
    let a = |name: &str, typid, len, byval| Attr {
        name: name.into(),
        typid,
        len,
        byval,
        align: b'i',
        storage: b'p',
    };
    [
        a("chunk_id", 26, 4, true),
        a("chunk_seq", 23, 4, true),
        a("chunk_data", 17, -1, false),
    ]
}

/// `toast_save_datum`: store a value in chunks of the TOAST table and
/// return the external pointer. `data` is the payload, or (`compressed`)
/// a compressed varlena's bytes after its 4-byte header (`va_tcinfo` and
/// the compressed data). In a rewrite, `old` is the value ID the value had
/// in the old file: it is reused, and not written again if an earlier
/// version of the row already stored it.
fn save_datum(
    x: &Transaction,
    t: &ToastRelAndIndex,
    data: &[u8],
    compressed: bool,
    old: Option<Oid>,
) -> Result<Vec<u8>> {
    let c = x.cluster();
    let (rawsize, extinfo) = if compressed {
        let tcinfo = u32::from_le_bytes(data[..4].try_into().unwrap());
        let extsize = tcinfo & types::varlena::EXTSIZE_MASK;
        (
            extsize as i32 + 4,
            data.len() as u32 | (tcinfo >> EXTSIZE_BITS) << EXTSIZE_BITS,
        )
    } else {
        (data.len() as i32 + 4, data.len() as u32)
    };
    let exists = |id: Oid| -> Result<bool> {
        let mut scan = BtScan::new(c, &t.index, vec![chunk_id_key(id)], false);
        Ok(scan.next().transpose()?.is_some())
    };
    // GetNewOidWithIndex, or the rewrite case's reused ID
    // (toastrel_valueid_exists: already stored, so write no chunks).
    let (valueid, data) = match old {
        Some(id) if exists(id)? => (id, &[][..]),
        Some(id) => (id, data),
        None => loop {
            let id = c.new_oid()?;
            if !exists(id)? {
                break (id, data);
            }
        },
    };
    let desc = chunk_desc();
    for (seq, chunk) in data.chunks(TOAST_MAX_CHUNK_SIZE as usize).enumerate() {
        let vals = [
            Some(Datum::from_oid(valueid)),
            Some(Datum::from_i32(seq as i32)),
            Some(Datum::from_bytes(chunk)),
        ];
        let tid = crate::heapam::insert(x, t.toast, &desc, &vals)?;
        // every ready index (toast_save_datum)
        for index in std::iter::once(&t.index).chain(&t.others) {
            nbtree::insert::insert(x, index, t.toast, &vals[..2], tid, true, &|| {
                error!(
                    sqlstate::UNIQUE_VIOLATION,
                    "duplicate key value violates unique constraint \"%s\"",
                    index.name.as_str()
                )
            })?;
        }
    }
    Ok(pointer_bytes(&External {
        rawsize,
        extinfo,
        valueid,
        toastrelid: t.toastrelid,
    }))
}

/// A whole external pointer datum (`VARTAG_ONDISK`).
fn pointer_bytes(e: &External) -> Vec<u8> {
    let mut p = vec![0x01, 18];
    p.extend_from_slice(&e.rawsize.to_le_bytes());
    p.extend_from_slice(&e.extinfo.to_le_bytes());
    p.extend_from_slice(&e.valueid.to_le_bytes());
    p.extend_from_slice(&e.toastrelid.to_le_bytes());
    p
}

/// `toast_tuple_init`'s UPDATE case: per column, the old version's
/// external pointer if the new value is that same stored value (read from
/// it and left unchanged). The new version points at it too, and it is
/// not deleted with the old one.
pub(crate) fn unchanged_externals(
    old: &HeapTuple,
    desc: &[Attr],
    values: &[Option<Datum>],
) -> Result<Vec<Option<External>>> {
    let mut out = vec![None; values.len()];
    if old.infomask & heap::HEAP_HASEXTERNAL == 0 {
        return Ok(out);
    }
    let mut ptrs = Vec::new();
    let vals = old.deform_with(desc, &mut |p| {
        ptrs.push(*p);
        Ok(Vec::new())
    })?;
    let mut ptrs = ptrs.into_iter();
    for (i, v) in vals.iter().enumerate() {
        let Some(Datum::Toasted(t)) = v else { continue };
        if t.chunk_id.is_none() {
            continue;
        }
        let p = ptrs.next();
        if let (Some(p), Some(Some(Datum::Toasted(n)))) = (p, values.get(i))
            && n.chunk_id == Some(p.valueid)
            && n.toastrelid == p.toastrelid
        {
            out[i] = Some(p);
        }
    }
    Ok(out)
}

/// Values that were read from a tuple as stored inline compressed
/// (`Datum::Toasted`) keep that form when written again, whatever the
/// target column's compression method (toast_tuple_init leaves an inline
/// compressed datum alone). Returned as `form_tuple_raw`'s `raw`.
// ponytail: recompressed with the stored method (deterministic, same bytes)
// instead of keeping the stored bytes in the Datum; costs a compress per copy.
pub(crate) fn kept_compressed(
    desc: &[Attr],
    values: &[Option<Datum>],
) -> Result<Vec<Option<Vec<u8>>>> {
    let mut raw = vec![None; values.len()];
    for (i, (a, v)) in desc.iter().zip(values).enumerate() {
        if let Some(Datum::Toasted(t)) = v
            && a.len == -1
            && t.chunk_id.is_none()
            && let Some(m) = t.method
        {
            let method = if u32::from(m) == TOAST_LZ4_COMPRESSION_ID {
                b'l'
            } else {
                b'p'
            };
            raw[i] = compress_datum(&t.bytes, method)?;
        }
    }
    Ok(raw)
}

/// `heap_toast_insert_or_update` for a tuple of `rel` whose plain form is
/// over [`TOAST_TUPLE_THRESHOLD`]: the tuple bytes (as
/// [`heap::form_tuple`] makes them) with big values compressed and moved
/// to the TOAST table. Still too big if nothing more can be done (no
/// TOAST table, or `PLAIN` columns).
pub(crate) fn toast_tuple(
    x: &Transaction,
    rel: RelFileLocator,
    desc: &[Attr],
    values: &[Option<Datum>],
    kept: Vec<Option<Vec<u8>>>,
    rewrite: bool,
    reuse: &[Option<External>],
) -> Result<Vec<u8>> {
    let tgt = target(x, rel, desc.len())?;
    let has_nulls = values.iter().any(Option::is_none);
    let hoff =
        (HEADER_LEN + if has_nulls { desc.len().div_ceil(8) } else { 0 }).next_multiple_of(8);
    // toast_tuple_init
    let mut cols: Vec<Col> = desc
        .iter()
        .zip(values)
        .zip(kept)
        .enumerate()
        .map(|(i, ((a, v), k))| match v {
            // the old version's pointer, kept (TOASTCOL_IGNORE)
            Some(_) if reuse.get(i).is_some_and(Option::is_some) => Col {
                flags: TOASTCOL_IGNORE,
                size: TOAST_POINTER_SIZE,
                cell: Cell::External(pointer_bytes(reuse[i].as_ref().unwrap())),
            },
            Some(_) if k.is_some() => {
                let k = k.unwrap();
                Col {
                    flags: if a.storage == b'p' {
                        TOASTCOL_IGNORE
                    } else {
                        0
                    },
                    size: k.len(),
                    cell: Cell::Compressed(k),
                }
            }
            Some(v) if a.len == -1 => Col {
                flags: if a.storage == b'p' {
                    TOASTCOL_IGNORE
                } else {
                    0
                },
                size: v.as_bytes().len() + 4,
                cell: Cell::Plain,
            },
            _ => Col {
                flags: TOASTCOL_IGNORE,
                size: 0,
                cell: Cell::Plain,
            },
        })
        .collect();
    let comp_of = |i: usize| match tgt.as_ref().map_or(0, |t| t.compression[i]) {
        0 => x.default_toast_compression(),
        m => m,
    };
    let find_biggest = |cols: &[Col], for_compression: bool, check_main: bool| -> Option<usize> {
        let mut skip = TOASTCOL_IGNORE;
        if for_compression {
            skip |= TOASTCOL_INCOMPRESSIBLE;
        }
        let mut best = None;
        let mut biggest = TOAST_POINTER_SIZE.next_multiple_of(8);
        for (i, col) in cols.iter().enumerate() {
            if col.flags & skip != 0 || col.external() {
                continue;
            }
            if for_compression && col.compressed() {
                continue;
            }
            let st = desc[i].storage;
            if check_main && st != b'm' {
                continue;
            }
            if !check_main && st != b'x' && st != b'e' {
                continue;
            }
            if col.size > biggest {
                best = Some(i);
                biggest = col.size;
            }
        }
        best
    };
    let try_compression = |cols: &mut [Col], i: usize| -> Result<()> {
        let payload = values[i].as_ref().unwrap().as_bytes();
        match compress_datum(payload, comp_of(i))? {
            Some(v) => {
                cols[i].size = v.len();
                cols[i].cell = Cell::Compressed(v);
            }
            None => cols[i].flags |= TOASTCOL_INCOMPRESSIBLE,
        }
        Ok(())
    };
    let externalize = |cols: &mut [Col], i: usize| -> Result<()> {
        let tg = tgt.as_ref().expect("checked by the caller");
        if tg.t.get().is_none() {
            let toast = &tg.rows[tg.toast];
            let Some(t) = toast_and_index(x, tg.db, &tg.rows, toast, rel.backend)? else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "no valid index found for toast relation with Oid %u", toast.oid
                ));
            };
            let _ = tg.t.set(t);
        }
        let t = tg.t.get().unwrap();
        cols[i].flags |= TOASTCOL_IGNORE;
        // tai_oldexternal: the value ID it had in the table being rewritten
        let old = match values[i].as_ref() {
            Some(Datum::Toasted(v)) if rewrite => v.chunk_id,
            _ => None,
        };
        let ptr = match &cols[i].cell {
            Cell::Compressed(v) => save_datum(x, t, &v[4..], true, old)?,
            _ => save_datum(x, t, values[i].as_ref().unwrap().as_bytes(), false, old)?,
        };
        cols[i].size = ptr.len();
        cols[i].cell = Cell::External(ptr);
        Ok(())
    };
    let has_toast = tgt.is_some();
    let size = |cols: &[Col]| data_size(desc, values, cols);

    let mut max_data = tgt
        .as_ref()
        .map_or(TOAST_TUPLE_THRESHOLD, |t| t.tuple_target)
        - hoff;
    // First: compress inline and externalize, biggest first, EXTENDED and
    // EXTERNAL columns.
    while size(&cols) > max_data {
        let Some(i) = find_biggest(&cols, true, false) else {
            break;
        };
        if desc[i].storage == b'x' {
            try_compression(&mut cols, i)?;
        } else {
            cols[i].flags |= TOASTCOL_INCOMPRESSIBLE;
        }
        if cols[i].size > max_data && has_toast {
            externalize(&mut cols, i)?;
        }
    }
    // Second: externalize whatever is left of EXTENDED/EXTERNAL.
    while size(&cols) > max_data && has_toast {
        let Some(i) = find_biggest(&cols, false, false) else {
            break;
        };
        externalize(&mut cols, i)?;
    }
    // Third: compress MAIN columns inline.
    while size(&cols) > max_data {
        let Some(i) = find_biggest(&cols, true, true) else {
            break;
        };
        try_compression(&mut cols, i)?;
    }
    // Last resort: MAIN columns out of line, to fit a page.
    max_data = TOAST_TUPLE_TARGET_MAIN - hoff;
    while size(&cols) > max_data && has_toast {
        let Some(i) = find_biggest(&cols, false, true) else {
            break;
        };
        externalize(&mut cols, i)?;
    }

    let raw: Vec<Option<Vec<u8>>> = cols
        .into_iter()
        .map(|c| match c.cell {
            Cell::Plain => None,
            Cell::Compressed(v) | Cell::External(v) => Some(v),
        })
        .collect();
    heap::form_tuple_raw(desc, values, &raw)
}

/// The external pointers in a tuple of `desc`'s columns.
pub(crate) fn external_pointers(t: &HeapTuple, desc: &[Attr]) -> Result<Vec<External>> {
    let mut out = Vec::new();
    t.deform_with(desc, &mut |p| {
        out.push(*p);
        Ok(Vec::new())
    })?;
    Ok(out)
}

/// `toast_delete_datum` for each pointer: delete the value's chunk rows
/// (the TOAST table is found from the pointer, in `rel`'s database);
/// `speculative`: super-delete them (`heap_abort_speculative`).
pub(crate) fn delete_values(
    x: &Transaction,
    rel: RelFileLocator,
    ptrs: &[External],
    speculative: bool,
) -> Result<()> {
    if ptrs.is_empty() {
        return Ok(());
    }
    let c = x.cluster();
    let db = db_of(c, rel);
    let rows = class_rows(x, db)?;
    for p in ptrs {
        let Some(toast) = rows.iter().find(|r| r.oid == p.toastrelid) else {
            continue;
        };
        let Some(t) = toast_and_index(x, db, &rows, toast, rel.backend)? else {
            continue;
        };
        let tids: Vec<Tid> = BtScan::new(c, &t.index, vec![chunk_id_key(p.valueid)], false)
            .map(|r| r.map(|(tid, _)| tid))
            .collect::<Result<_>>()?;
        for tid in tids {
            if speculative {
                crate::heapam::abort_speculative(x, t.toast, tid, &[])?;
                continue;
            }
            // A chunk that is already dead (a TmFailure) is left alone.
            let _ = crate::heapam::delete(x, t.toast, tid)?;
        }
    }
    Ok(())
}
