//! What the page-inspection modules share: page layout readers (bufpage.h,
//! itemid.h), datum builders, relation checks.

use ext::storage::{BLCKSZ, Relation, Storage};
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

// ---- nbtree.h ----

pub(crate) struct BtOpaque {
    pub next: u32,
    pub flags: u16,
}

/// `BTPageOpaqueData`.
pub(crate) fn bt_opaque(p: &[u8]) -> BtOpaque {
    let o = BLCKSZ - 16;
    BtOpaque {
        next: u32_at(p, o + 4),
        flags: u16_at(p, o + 12),
    }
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
