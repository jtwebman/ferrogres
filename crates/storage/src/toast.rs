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

use crate::heap::{HEAP_HASNULL, HEADER_LEN, HeapScan, Vis};
use crate::smgr::DEFAULT_TABLESPACE;
use crate::{Cluster, Db, Oid, RelFileLocator, bootstrap};
use errors::{PgError, Result, error, sqlstate};
use types::varlena::{self, External, Varlena};

/// `TOAST_MAX_CHUNK_SIZE` for 8 kB pages (checked against `pg_control`).
pub const TOAST_MAX_CHUNK_SIZE: i32 = 1996;

/// `template1`: where a shared catalog's TOAST table is looked up (shared
/// relations have a `pg_class` row in every database).
const TEMPLATE1: Oid = 1;

/// An opened TOAST table.
struct ToastRel {
    name: String,
    loc: RelFileLocator,
}

/// `table_open(va_toastrelid)`, for a value found in relation `heap`:
/// the TOAST table's `pg_class` row, read from the heap's database.
///
/// ponytail: scans pg_class for every value (no relcache), and assumes the
/// database's default tablespace is pg_default (the only one we support).
fn open(c: &Cluster, heap: RelFileLocator, toastrelid: Oid) -> Result<ToastRel> {
    let db = Db {
        oid: if heap.db == 0 { TEMPLATE1 } else { heap.db },
        tablespace: DEFAULT_TABLESPACE,
    };
    let desc = bootstrap::desc(bootstrap::PG_CLASS).expect("pg_class descriptor");
    let col = |name: &str| desc.iter().position(|a| a.name == name).unwrap();
    let (name_i, node_i, spc_i, shared_i, pers_i) = (
        col("relname"),
        col("relfilenode"),
        col("reltablespace"),
        col("relisshared"),
        col("relpersistence"),
    );
    let n = [name_i, node_i, spc_i, shared_i, pers_i].into_iter().max().unwrap() + 1;
    let loc = c.locator(Some(db), bootstrap::PG_CLASS, "pg_class", 0, 0)?;
    for t in c.scan(loc)? {
        let t = t?;
        let v = t.deform_with(&desc[..n], &mut |_| Err(nested()))?;
        if v[0].as_ref().map(|d| d.as_oid()) != Some(toastrelid) {
            continue;
        }
        let get = |i: usize| v[i].as_ref().ok_or_else(nested);
        let name = types::nameout(get(name_i)?.as_bytes());
        let shared = get(shared_i)?.as_bool();
        let mut loc = c.locator(
            (!shared).then_some(db),
            toastrelid,
            &name,
            get(node_i)?.as_oid(),
            get(spc_i)?.as_oid(),
        )?;
        if get(pers_i)?.as_char() == b't' {
            loc.backend = heap.backend;
        }
        return Ok(ToastRel { name, loc });
    }
    Err(error!(
        sqlstate::INTERNAL_ERROR,
        "could not open relation with OID %u", toastrelid
    ))
}

fn nested() -> PgError {
    error!(
        sqlstate::DATA_CORRUPTED,
        "unexpected null or TOAST value in pg_class"
    )
}

/// `heap_fetch_toast_slice`: bytes `sliceoffset..sliceoffset+slicelength`
/// of the stored value `valueid` (`attrsize` bytes in all).
///
/// ponytail: a sequential scan of the whole TOAST table per value (upstream
/// uses the `(chunk_id, chunk_seq)` btree); O(table size). Use the index
/// once btree reads exist (P2-4).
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
    // fetching all), in chunk_seq order.
    let mut chunks: Vec<(i32, Vec<u8>)> = Vec::new();
    // ponytail: checksum WARNINGs of this scan are dropped (the error that
    // follows them still surfaces); pass them on once deform can report.
    for t in HeapScan::new(c, rel.loc, Vis::Toast)? {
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
        let start = if cur == startchunk { sliceoffset % max } else { 0 };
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
            "missing chunk number %d for toast value %u in %s",
            expected,
            valueid,
            name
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
    fetch_slice(
        c,
        &rel,
        ptr.valueid,
        attrsize,
        sliceoffset,
        slicelength,
    )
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
