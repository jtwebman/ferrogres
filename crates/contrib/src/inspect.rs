//! What the page-inspection modules share: page layout readers (bufpage.h,
//! itemid.h), datum builders, relation checks.

use ext::storage::{Attribute, BLCKSZ, Fork, Relation, Storage};
use ext::{Cx, Datum, Oid, Result, Rows, error, sqlstate};

pub(crate) type Row = Vec<Option<Datum>>;

pub(crate) fn rows(v: Vec<Row>) -> Result<Rows> {
    Ok(Box::new(v.into_iter().map(Ok)))
}

pub(crate) fn i16d(v: u16) -> Option<Datum> {
    Some(Datum::from_i16(v as i16))
}
pub(crate) fn i32d(v: i64) -> Option<Datum> {
    Some(Datum::from_i32(v as i32))
}
pub(crate) fn i64d(v: i64) -> Option<Datum> {
    Some(Datum::from_i64(v))
}
pub(crate) fn boold(v: bool) -> Option<Datum> {
    Some(Datum::from_bool(v))
}
pub(crate) fn oidd(v: Oid) -> Option<Datum> {
    Some(Datum::from_oid(v))
}
pub(crate) fn txt(v: impl AsRef<str>) -> Option<Datum> {
    Some(Datum::from_bytes(v.as_ref().as_bytes().to_vec()))
}
/// The text of a `text` argument.
pub(crate) fn s(d: &Datum) -> String {
    String::from_utf8_lossy(d.as_bytes()).into_owned()
}

pub(crate) fn u16_at(p: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([p[o], p[o + 1]])
}
pub(crate) fn u32_at(p: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(p[o..o + 4].try_into().unwrap())
}
pub(crate) fn u64_at(p: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(p[o..o + 8].try_into().unwrap())
}

/// An `ItemPointerData` datum.
pub(crate) fn tid(blk: u32, off: u16) -> Datum {
    let mut b = [0u8; 6];
    b[0..2].copy_from_slice(&((blk >> 16) as u16).to_le_bytes());
    b[2..4].copy_from_slice(&(blk as u16).to_le_bytes());
    b[4..6].copy_from_slice(&off.to_le_bytes());
    Datum::from_bytes(b.to_vec())
}

/// The tid stored at `p[o..]`.
pub(crate) fn tid_at(p: &[u8], o: usize) -> Datum {
    Datum::from_bytes(p[o..o + 6].to_vec())
}

// ---- bufpage.h ----

/// `SizeOfPageHeaderData`.
pub(crate) const HEADER_SIZE: usize = 24;
pub(crate) const PD_ALL_VISIBLE: u16 = 0x0004;
pub(crate) const LP_UNUSED: u8 = 0;
pub(crate) const LP_NORMAL: u8 = 1;
pub(crate) const LP_REDIRECT: u8 = 2;
pub(crate) const LP_DEAD: u8 = 3;

/// `pd_flags`.
pub(crate) fn pd_flags(p: &[u8]) -> u16 {
    u16_at(p, 10)
}

/// `PageIsNew`.
pub(crate) fn is_new(p: &[u8]) -> bool {
    u16_at(p, 14) == 0
}

/// `PageGetSpecialSize`.
pub(crate) fn special_size(p: &[u8]) -> usize {
    BLCKSZ - u16_at(p, 16) as usize
}

/// `PageGetMaxOffsetNumber`.
pub(crate) fn max_off(p: &[u8]) -> u16 {
    let lower = u16_at(p, 12) as usize;
    lower.saturating_sub(HEADER_SIZE) as u16 / 4
}

/// `ItemIdData`.
pub(crate) struct ItemId {
    pub off: u16,
    pub flags: u8,
    pub len: u16,
}

/// Line pointer `n` (1-based).
pub(crate) fn item_id(p: &[u8], n: u16) -> ItemId {
    let w = u32_at(p, HEADER_SIZE + (n as usize - 1) * 4);
    ItemId {
        off: (w & 0x7FFF) as u16,
        flags: ((w >> 15) & 3) as u8,
        len: (w >> 17) as u16,
    }
}

/// The item at line pointer `n`.
pub(crate) fn item(p: &[u8], n: u16) -> Result<&[u8]> {
    let id = item_id(p, n);
    if id.flags == LP_UNUSED {
        return Err(error!(sqlstate::INTERNAL_ERROR, "invalid ItemId"));
    }
    let (o, l) = (id.off as usize, id.len as usize);
    p.get(o..o + l)
        .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "invalid ItemId"))
}

/// `PageGetFreeSpace`.
pub(crate) fn free_space(p: &[u8]) -> i64 {
    let (lo, up) = (u16_at(p, 12) as i64, u16_at(p, 14) as i64);
    (up - lo - 4).max(0)
}

/// `PageXLogRecPtrGet(pd_lsn)`.
pub(crate) fn page_lsn(p: &[u8]) -> u64 {
    (u32_at(p, 0) as u64) << 32 | u32_at(p, 4) as u64
}

pub(crate) fn is_dead(p: &[u8], n: u16) -> bool {
    item_id(p, n).flags == LP_DEAD
}

/// `PageGetExactFreeSpace`.
pub(crate) fn exact_free(p: &[u8]) -> u64 {
    let (lo, up) = (u16_at(p, 12) as i64, u16_at(p, 14) as i64);
    (up - lo).max(0) as u64
}

/// `TransactionIdPrecedes`.
pub(crate) fn xid_precedes(a: u32, b: u32) -> bool {
    if a < 3 || b < 3 {
        return a < b;
    }
    (a.wrapping_sub(b) as i32) < 0
}

// ---- visibilitymap.c ----

/// `visibilitymap_get_status`: `VISIBILITYMAP_ALL_VISIBLE` (1) and
/// `VISIBILITYMAP_ALL_FROZEN` (2) bits of heap block `blk`.
pub(crate) fn vm_status(i: &dyn Storage, r: &Relation, blk: u32) -> Result<u8> {
    const PER_PAGE: u32 = (BLCKSZ - HEADER_SIZE) as u32 * 4;
    let (map_blk, rest) = (blk / PER_PAGE, blk % PER_PAGE);
    if map_blk >= i.nblocks(r, Fork::Vm)? {
        return Ok(0);
    }
    let p = i.read_page(r, Fork::Vm, map_blk)?;
    Ok((p[HEADER_SIZE + rest as usize / 4] >> ((rest % 4) * 2)) & 3)
}

// ---- nbtree.h ----

pub(crate) struct BtOpaque {
    pub prev: u32,
    pub next: u32,
    pub level: u32,
    pub flags: u16,
}

/// `BTPageOpaqueData`.
pub(crate) fn bt_opaque(p: &[u8]) -> BtOpaque {
    let o = BLCKSZ - 16;
    BtOpaque {
        prev: u32_at(p, o),
        next: u32_at(p, o + 4),
        level: u32_at(p, o + 8),
        flags: u16_at(p, o + 12),
    }
}

// ---- tuples (tupmacs.h, varatt.h, itup.h) ----

/// `att_align_nominal`'s alignment of `attalign`.
pub(crate) fn alignby(align: u8) -> usize {
    match align {
        b's' => 2,
        b'i' => 4,
        b'd' => 8,
        _ => 1,
    }
}

/// `VARSIZE_ANY` of the varlena at the start of `b` (an on-disk TOAST
/// pointer is 18 bytes); `None` if its header is bad or it runs past `b`.
pub(crate) fn varsize_any(b: &[u8]) -> Option<usize> {
    let &h = b.first()?;
    let n = if h == 0x01 {
        // VARTAG_ONDISK only: the other tags are in-memory pointers
        if *b.get(1)? != 18 {
            return None;
        }
        18
    } else if h & 0x01 == 0x01 {
        (h >> 1) as usize
    } else {
        let n = (u32::from_le_bytes(b.get(..4)?.try_into().unwrap()) >> 2) as usize;
        if n < 4 {
            return None;
        }
        n
    };
    (n >= 1 && n <= b.len()).then_some(n)
}

/// The value of the varlena `v` (exactly [`varsize_any`] long): its payload
/// when stored plain, else detoasted through the storage.
pub(crate) fn varlena_value(st: &dyn Storage, rel: &Relation, v: &[u8]) -> Result<Vec<u8>> {
    if v[0] == 0x01 || v[0] & 0x03 == 0x02 {
        st.detoast(rel, v)
    } else if v[0] & 0x01 == 0x01 {
        Ok(v[1..].to_vec())
    } else {
        Ok(v[4..].to_vec())
    }
}

/// `IndexInfoFindDataOffset` of `t_info`.
pub(crate) fn index_data_off(info: u16) -> usize {
    if info & 0x8000 == 0 { 8 } else { 16 }
}

/// `index_deform_tuple` of index tuple `t` of `rel` over `atts`.
pub(crate) fn index_deform(
    st: &dyn Storage,
    rel: &Relation,
    t: &[u8],
    atts: &[Attribute],
) -> Result<Vec<Option<Datum>>> {
    let info = u16_at(t, 6);
    let mut off = index_data_off(info);
    let mut out = Vec::new();
    let corrupt = || error!(sqlstate::DATA_CORRUPTED, "unexpected end of tuple data");
    for (i, at) in atts.iter().enumerate() {
        if info & 0x8000 != 0 && t[8 + i / 8] & (1 << (i % 8)) == 0 {
            out.push(None);
            continue;
        }
        let align = alignby(at.align);
        let d = if at.len > 0 {
            off = off.next_multiple_of(align);
            let n = at.len as usize;
            let b = t.get(off..off + n).ok_or_else(corrupt)?;
            off += n;
            if at.byval {
                let mut w = [0u8; 8];
                w[..n].copy_from_slice(b);
                Datum::from_word(u64::from_le_bytes(w))
            } else {
                Datum::from_bytes(b.to_vec())
            }
        } else if at.len == -1 {
            if t.get(off).ok_or_else(corrupt)? & 1 == 0 {
                off = off.next_multiple_of(align);
            }
            let rest = t.get(off..).ok_or_else(corrupt)?;
            let n = varsize_any(rest).ok_or_else(corrupt)?;
            off += n;
            Datum::from_bytes(varlena_value(st, rel, &rest[..n])?)
        } else {
            off = off.next_multiple_of(align);
            let rest = t.get(off..).ok_or_else(corrupt)?;
            let n = rest.iter().position(|&c| c == 0).ok_or_else(corrupt)?;
            off += n + 1;
            Datum::from_bytes(rest[..n].to_vec())
        };
        out.push(Some(d));
    }
    Ok(out)
}

// ---- relations ----

/// `errdetail_relkind_not_supported`.
pub(crate) fn relkind_detail(relkind: u8) -> &'static str {
    match relkind {
        b'r' => "This operation is not supported for tables.",
        b'i' => "This operation is not supported for indexes.",
        b'S' => "This operation is not supported for sequences.",
        b't' => "This operation is not supported for TOAST tables.",
        b'v' => "This operation is not supported for views.",
        b'm' => "This operation is not supported for materialized views.",
        b'c' => "This operation is not supported for composite types.",
        b'f' => "This operation is not supported for foreign tables.",
        b'p' => "This operation is not supported for partitioned tables.",
        _ => "This operation is not supported for partitioned indexes.",
    }
}

/// `relation "%s" does not have storage` for a relation without any.
pub(crate) fn no_storage(r: &Relation) -> ext::Error {
    error!(
        sqlstate::WRONG_OBJECT_TYPE,
        "relation \"%s\" does not have storage",
        r.name.as_str()
    )
    .detail(relkind_detail(r.relkind), vec![])
}

/// The internals and relation `oid`.
pub(crate) fn open(cx: &dyn Cx, oid: Oid) -> Result<(&dyn Storage, Relation)> {
    let i = cx.storage()?;
    Ok((i, i.relation(oid)?))
}

/// [`open`] by name (a `text` argument, as `regclass` input).
pub(crate) fn open_name<'a>(cx: &'a dyn Cx, name: &Datum) -> Result<(&'a dyn Storage, Relation)> {
    const REGCLASS: Oid = 2205;
    let oid = cx.type_input(REGCLASS, &s(name), -1)?.as_oid();
    open(cx, oid)
}
