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

use crate::heap::{HEADER_LEN, HEAP_HASNULL, HeapScan, Vis};
use crate::{Cluster, Oid, RelFileLocator};
use errors::{PgError, Result, error, sqlstate};
use types::varlena::{self, External, Varlena};

/// `TOAST_MAX_CHUNK_SIZE` for 8 kB pages (checked against `pg_control`).
pub const TOAST_MAX_CHUNK_SIZE: i32 = 1996;

/// An opened TOAST table and its `(chunk_id, chunk_seq)` index (`None`
/// if it has none: fetches scan the table).
struct ToastRel {
    name: String,
    loc: RelFileLocator,
    index: Option<BtIndex>,
}

/// A heap's TOAST table and the pg_attribute / pg_class facts writers need
/// (what stock reads off `Relation`: `rd_rel->reltoastrelid`, the TOAST
/// relation and its indexes, `attcompression`, `toast_tuple_target`). The
/// caller builds it from its catalog snapshot and hands it to
/// [`Transaction::set_toast`] when it opens the heap for writing.
#[derive(Clone, Debug)]
pub struct ToastInfo {
    pub toastrelid: Oid,
    pub toast: RelFileLocator,
    pub toast_name: String,
    /// `toast_tuple_target` reloption.
    pub tuple_target: Option<usize>,
    /// `attcompression` per column (0 = the default).
    pub compression: Vec<u8>,
    /// The TOAST table's indexes (`RelationGetIndexList`).
    pub indexes: Vec<ToastIndex>,
}

/// One index of a TOAST table.
#[derive(Clone, Debug)]
pub struct ToastIndex {
    pub loc: RelFileLocator,
    pub name: String,
    pub ready: bool,
    pub valid: bool,
}

/// An opened TOAST table's writer side: its valid index, which the value
/// ID check goes through, and the other ready indexes (a REINDEX
/// CONCURRENTLY's new one) new chunks go into too.
struct ToastRelAndIndex {
    toast: RelFileLocator,
    toastrelid: Oid,
    index: BtIndex,
    others: Vec<BtIndex>,
}

/// `table_open(toastrel, RowExclusiveLock)` + `toast_open_indexes`.
/// Errors if it has no valid index.
fn open_for_write(x: &Transaction, i: &ToastInfo) -> Result<ToastRelAndIndex> {
    x.lock_relation(i.toast.db, i.toastrelid, crate::lmgr::ROW_EXCLUSIVE)?;
    let bt = |ix: &ToastIndex| toast_btindex(ix.loc, &ix.name, &i.toast_name);
    let Some(valid) = i.indexes.iter().find(|ix| ix.valid) else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "no valid index found for toast relation with Oid %u", i.toastrelid
        ));
    };
    Ok(ToastRelAndIndex {
        toast: i.toast,
        toastrelid: i.toastrelid,
        index: bt(valid),
        others: (i.indexes.iter())
            .filter(|ix| ix.ready && ix.loc != valid.loc)
            .map(bt)
            .collect(),
    })
}

/// Where TOAST reads find the relation `va_toastrelid` names (stock:
/// `table_open` through the relcache): the caller's catalog snapshot.
pub trait ToastRels {
    /// TOAST table `toastrelid` and its indexes, `None` if there is no
    /// such relation. Readers ignore `tuple_target` and `compression`.
    fn toast_rel(&self, c: &Cluster, toastrelid: Oid) -> Result<Option<ToastInfo>>;
}

/// A given set of TOAST tables (tests, tools reading a data folder).
impl ToastRels for Vec<ToastInfo> {
    fn toast_rel(&self, _: &Cluster, toastrelid: Oid) -> Result<Option<ToastInfo>> {
        Ok(self.iter().find(|i| i.toastrelid == toastrelid).cloned())
    }
}

/// [`ToastRels`] for reads before a database's catalogs are loaded
/// (`pg_database`): the shared catalogs' TOAST tables, which are mapped
/// and have fixed OIDs.
pub struct SharedCatalogs;

impl ToastRels for SharedCatalogs {
    fn toast_rel(&self, c: &Cluster, toastrelid: Oid) -> Result<Option<ToastInfo>> {
        // (catalog, TOAST table) of src/include/catalog/pg_*.h
        // DECLARE_TOAST_WITH_MACRO for the shared catalogs; the index is
        // the TOAST table's OID + 1.
        const SHARED: [(Oid, Oid); 7] = [
            (1262, 4177),
            (2964, 2966),
            (6243, 6244),
            (2396, 2846),
            (3592, 4060),
            (6100, 4183),
            (1213, 4185),
        ];
        let Some(&(heap, _)) = SHARED.iter().find(|s| s.1 == toastrelid) else {
            return Ok(None);
        };
        let name = format!("pg_toast_{heap}");
        let iname = format!("{name}_index");
        Ok(Some(ToastInfo {
            toastrelid,
            toast: c.locator(None, toastrelid, &name, 0, 0)?,
            indexes: vec![ToastIndex {
                loc: c.locator(None, toastrelid + 1, &iname, 0, 0)?,
                name: iname,
                ready: true,
                valid: true,
            }],
            toast_name: name,
            tuple_target: None,
            compression: Vec::new(),
        }))
    }
}

/// `table_open(va_toastrelid)` + `toast_open_indexes`: the TOAST table
/// and its first valid index (else any; none: fetches scan the table).
fn open(c: &Cluster, rels: &dyn ToastRels, toastrelid: Oid) -> Result<ToastRel> {
    let Some(i) = rels.toast_rel(c, toastrelid)? else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "could not open relation with OID %u", toastrelid
        ));
    };
    let ix = (i.indexes.iter().find(|ix| ix.valid)).or(i.indexes.first());
    Ok(ToastRel {
        index: ix.map(|ix| toast_btindex(ix.loc, &ix.name, &i.toast_name)),
        loc: i.toast,
        name: i.toast_name,
    })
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
/// an external value, its TOAST table found through `rels`. For `substr`
/// and friends.
pub fn fetch_datum_slice(
    c: &Cluster,
    rels: &dyn ToastRels,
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
    let rel = open(c, rels, ptr.toastrelid)?;
    fetch_slice(c, &rel, ptr.valueid, attrsize, sliceoffset, slicelength)
}

/// `detoast_attr` of an external pointer, its TOAST table found through
/// `rels`: the plain value (no varlena header), fetched and decompressed.
pub fn detoast(c: &Cluster, rels: &dyn ToastRels, ptr: &External) -> Result<Vec<u8>> {
    // toast_fetch_datum
    let attrsize = ptr.extsize() as i32;
    let data = if attrsize == 0 {
        Vec::new()
    } else {
        let rel = open(c, rels, ptr.toastrelid)?;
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

/// TOAST index `name` at `loc` of the TOAST table `heap_name` (columns
/// `chunk_id`, `chunk_seq`).
fn toast_btindex(loc: RelFileLocator, name: &str, heap_name: &str) -> BtIndex {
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
    BtIndex {
        loc,
        name: name.into(),
        heap_name: heap_name.into(),
        atts: vec![att("chunk_id", 26), att("chunk_seq", 23)],
        keys: vec![key("btoidcmp"), key("btint4cmp")],
        unique: true,
        nulls_not_distinct: false,
        fillfactor: nbtree::BTREE_DEFAULT_FILLFACTOR,
        deduplicate: true,
        enc: "UTF8",
        shapes: None,
    }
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
    crate::injection_point!(x, "toast-save-datum-indexes-opened")?;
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
        let tid = crate::heapam::insert_toast(x, t.toast, &desc, &vals)?;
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
/// `external`: out-of-line values stored compressed too
/// (detoast_external_attr keeps them compressed).
// ponytail: recompressed with the stored method (deterministic, same bytes)
// instead of keeping the stored bytes in the Datum; costs a compress per copy.
pub(crate) fn kept_compressed(
    desc: &[Attr],
    values: &[Option<Datum>],
    external: bool,
) -> Result<Vec<Option<Vec<u8>>>> {
    let mut raw = vec![None; values.len()];
    for (i, (a, v)) in desc.iter().zip(values).enumerate() {
        if let Some(Datum::Toasted(t)) = v
            && a.len == -1
            && (external || t.chunk_id.is_none())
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
    let tgt = x.toast_info(rel);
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
    let opened: std::cell::OnceCell<ToastRelAndIndex> = Default::default();
    let comp_of = |i: usize| match tgt
        .as_ref()
        .map_or(0, |t| t.compression.get(i).copied().unwrap_or(0))
    {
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
        // only now is the TOAST table locked
        if opened.get().is_none() {
            let _ = opened.set(open_for_write(x, tg)?);
        }
        let t = opened.get().unwrap();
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

    let mut max_data = tgt.as_ref().map_or(TOAST_TUPLE_THRESHOLD, |t| {
        t.tuple_target.unwrap_or(TOAST_TUPLE_THRESHOLD)
    }) - hoff;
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
/// from heap `rel`'s TOAST table, which its caller must have registered
/// ([`Transaction::set_toast`]): an error otherwise, rather than leave the
/// chunks behind. `speculative`: super-delete them (`heap_abort_speculative`).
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
    let info = x.toast_info(rel);
    for p in ptrs {
        let Some(info) = info.as_deref().filter(|i| i.toastrelid == p.toastrelid) else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "could not open relation with OID %u", p.toastrelid
            ));
        };
        let t = open_for_write(x, info)?;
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
