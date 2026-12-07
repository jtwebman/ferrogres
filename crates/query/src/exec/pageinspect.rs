//! contrib/pageinspect (rawpage.c, heapfuncs.c, btreefuncs.c, fsmfuncs.c,
//! hashfuncs.c, ginfuncs.c, gistfuncs.c, brinfuncs.c): raw page readers.
//! Pages are the pool's copy of a block; the layouts are stock's.

use super::funcs::{FnCx, Native, Rows};
use super::typeio;
use errors::{Result, args, error, sqlstate};
use storage::{BLCKSZ, Fork, Oid, RelFileLocator, page};
use types::Datum;
use types::array::Array;

type Row = Vec<Option<Datum>>;

const TEXT: Oid = 25;
const BYTEA: Oid = 17;
const TID: Oid = 27;
const INT8: Oid = 20;

pub(super) fn rows(v: Vec<Row>) -> Result<Rows> {
    Ok(Box::new(v.into_iter().map(Ok)))
}

pub(super) fn su(cx: &FnCx, what: &str) -> Result<()> {
    if !cx.env()?.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to use %s functions", what
        ));
    }
    Ok(())
}

pub(super) fn s(d: &Datum) -> String {
    String::from_utf8_lossy(d.as_bytes()).into_owned()
}

pub(super) fn txt(v: impl AsRef<str>) -> Option<Datum> {
    Some(Datum::from_bytes(v.as_ref().as_bytes().to_vec()))
}

pub(super) fn i16d(v: u16) -> Option<Datum> {
    Some(Datum::from_i16(v as i16))
}
pub(super) fn i32d(v: i64) -> Option<Datum> {
    Some(Datum::from_i32(v as i32))
}
pub(super) fn i64d(v: i64) -> Option<Datum> {
    Some(Datum::from_i64(v))
}
pub(super) fn boold(v: bool) -> Option<Datum> {
    Some(Datum::from_bool(v))
}
pub(super) fn oidd(v: u32) -> Option<Datum> {
    Some(Datum::from_oid(v))
}

pub(super) fn u16_at(p: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([p[o], p[o + 1]])
}
pub(super) fn u32_at(p: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(p[o..o + 4].try_into().unwrap())
}
pub(super) fn u64_at(p: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(p[o..o + 8].try_into().unwrap())
}

/// An `ItemPointerData` datum.
pub(super) fn tid(blk: u32, off: u16) -> Datum {
    let mut b = [0u8; 6];
    b[0..2].copy_from_slice(&((blk >> 16) as u16).to_le_bytes());
    b[2..4].copy_from_slice(&(blk as u16).to_le_bytes());
    b[4..6].copy_from_slice(&off.to_le_bytes());
    Datum::from_bytes(b.to_vec())
}

/// The tid stored at `p[o..]`.
pub(super) fn tid_at(p: &[u8], o: usize) -> Datum {
    Datum::from_bytes(p[o..o + 6].to_vec())
}

fn arr(cx: &FnCx, typ: Oid, items: Vec<Datum>) -> Result<Option<Datum>> {
    let e = cx.io.cat.elem_of(typ)?;
    Ok(Some(
        Array::from_items(typ, items.into_iter().map(Some).collect()).encode(&e),
    ))
}

fn text_arr(cx: &FnCx, items: Vec<String>) -> Result<Option<Datum>> {
    arr(
        cx,
        TEXT,
        items
            .into_iter()
            .map(|s| Datum::from_bytes(s.into_bytes()))
            .collect(),
    )
}

/// `get_page_from_raw`.
fn raw(d: &Datum) -> Result<&[u8]> {
    let b = d.as_bytes();
    if b.len() != BLCKSZ {
        return Err(
            error!(sqlstate::INVALID_PARAMETER_VALUE, "invalid page size").detail(
                "Expected %d bytes, got %d.",
                args![BLCKSZ as i32, b.len() as i32],
            ),
        );
    }
    Ok(b)
}

pub(super) fn is_new(p: &[u8]) -> bool {
    page::is_new(p)
}

pub(super) fn special_size(p: &[u8]) -> usize {
    BLCKSZ - u16_at(p, 16) as usize
}

fn check_special(p: &[u8], what: &str, expect: usize) -> Result<()> {
    if special_size(p) != expect {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "input page is not a valid %s page", what
        )
        .detail(
            "Expected special size %d, got %d.",
            args![expect as i32, special_size(p) as i32],
        ));
    }
    Ok(())
}

pub(super) fn max_off(p: &[u8]) -> u16 {
    page::max_offset(p)
}

pub(super) fn item(p: &[u8], n: u16) -> Result<&[u8]> {
    let id = page::item_id(p, n);
    if id.flags == page::LP_UNUSED {
        return Err(error!(sqlstate::INTERNAL_ERROR, "invalid ItemId"));
    }
    let (o, l) = (id.off as usize, id.len as usize);
    p.get(o..o + l)
        .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "invalid ItemId"))
}

pub(super) fn is_dead(p: &[u8], n: u16) -> bool {
    page::item_id(p, n).flags == page::LP_DEAD
}

/// `PageGetFreeSpace`.
pub(super) fn free_space(p: &[u8]) -> i64 {
    let (lo, up) = (u16_at(p, 12) as i64, u16_at(p, 14) as i64);
    (up - lo - 4).max(0)
}

// ---- relation access ----

pub(super) struct Rel<'a> {
    /// `None` for a relation without storage.
    pub(super) relid: Oid,
    pub(super) loc: Option<RelFileLocator>,
    pub(super) cluster: &'a storage::Cluster,
    pub(super) name: String,
    pub(super) relkind: u8,
    pub(super) relam: Oid,
}

pub(super) fn open<'a>(cx: &'a FnCx, relid: Oid) -> Result<Rel<'a>> {
    let cat = cx.io.cat;
    let r = cat.rel(relid).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "could not open relation with OID %u", relid
        )
    })?;
    let c = cx.env()?.xact.cluster();
    Ok(Rel {
        relid,
        loc: if matches!(r.relkind, b'r' | b'i' | b'S' | b't' | b'm') {
            Some(cat.locator(c, relid)?)
        } else {
            None
        },
        cluster: c,
        name: r.relname.clone(),
        relkind: r.relkind,
        relam: r.relam,
    })
}

pub(super) fn open_name<'a>(cx: &'a FnCx, name: &Datum) -> Result<Rel<'a>> {
    let id = super::regproc::input(cx.io, 2205, &s(name))?;
    open(cx, id)
}

impl Rel<'_> {
    pub(super) fn nblocks(&self, f: Fork) -> Result<u32> {
        self.cluster.fork_nblocks(self.loc.unwrap(), f)
    }
    pub(super) fn page(&self, f: Fork, blk: u32) -> Result<Box<[u8; BLCKSZ]>> {
        self.cluster.read_page(self.loc.unwrap(), f, blk)
    }
    pub(super) fn must_be(&self, am: Oid, what: &str) -> Result<()> {
        if self.relkind != b'i' || self.relam != am {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not a %s index",
                self.name.as_str(),
                what
            ));
        }
        Ok(())
    }
}

fn fork_of(name: &str) -> Result<Fork> {
    Ok(match name {
        "main" => Fork::Main,
        "fsm" => Fork::Fsm,
        "vm" => Fork::Vm,
        "init" => Fork::Init,
        _ => {
            return Err(
                error!(sqlstate::INVALID_PARAMETER_VALUE, "invalid fork name").hint(
                    "Valid fork names are \"main\", \"fsm\", \"vm\", and \"init\".",
                    vec![],
                ),
            );
        }
    })
}

/// A block-number argument: int8 (1.9+) or uint32 (older entry points).
fn blk_arg(cx: &FnCx, i: usize, d: &Datum) -> i64 {
    if cx.argtypes[i] == INT8 {
        d.as_i64()
    } else {
        d.as_i32() as u32 as i64
    }
}

const MAX_BLOCK: i64 = 0xFFFF_FFFE;

fn get_raw_page_internal(cx: &FnCx, rel: &Datum, fork: Fork, blk: i64) -> Result<Option<Datum>> {
    su(cx, "raw page")?;
    if !(0..=MAX_BLOCK).contains(&blk) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid block number"
        ));
    }
    let r = open_name(cx, rel)?;
    if !matches!(r.relkind, b'r' | b'i' | b'S' | b't' | b'm') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot get raw page from relation \"%s\"",
            r.name.as_str()
        )
        .detail(crate::tablecmds::relkind_detail(r.relkind), vec![]));
    }
    if blk as u32 >= r.nblocks(fork)? {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "block number %u is out of range for relation \"%s\"",
            blk as u32,
            r.name.as_str()
        ));
    }
    Ok(Some(Datum::from_bytes(r.page(fork, blk as u32)?.to_vec())))
}

fn get_raw_page(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let blk = blk_arg(cx, 1, a[1].as_ref().unwrap());
    get_raw_page_internal(cx, a[0].as_ref().unwrap(), Fork::Main, blk)
}

fn get_raw_page_fork(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let fork = fork_of(&s(a[1].as_ref().unwrap()))?;
    let blk = blk_arg(cx, 2, a[2].as_ref().unwrap());
    get_raw_page_internal(cx, a[0].as_ref().unwrap(), fork, blk)
}

fn page_header<const WIDE: bool>(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(a[0].as_ref().unwrap())?;
    let h = page::header(p);
    let n = |v: u16| {
        if WIDE { i32d(v as i64) } else { i16d(v) }
    };
    rows(vec![vec![
        Some(Datum::from_i64(h.lsn as i64)),
        i16d(h.checksum),
        i16d(h.flags),
        n(h.lower),
        n(h.upper),
        n(h.special),
        n(h.pagesize_version & 0xFF00),
        i16d(h.pagesize_version & 0xFF),
        oidd(h.prune_xid),
    ]])
}

fn page_checksum(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    su(cx, "raw page")?;
    let blk = blk_arg(cx, 1, a[1].as_ref().unwrap());
    if !(0..=MAX_BLOCK).contains(&blk) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid block number"
        ));
    }
    let p = raw(a[0].as_ref().unwrap())?;
    if is_new(p) {
        return Ok(None);
    }
    Ok(Some(Datum::from_i16(page::checksum(p, blk as u32) as i16)))
}

// ---- heap ----

const HEAP_HASNULL: u16 = 0x0001;
const HEAP_HASOID_OLD: u16 = 0x0008;
const HEAP_NATTS_MASK: u16 = 0x07FF;

fn heap_page_items(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(a[0].as_ref().unwrap())?;
    let mut out = Vec::new();
    for off in 1..=max_off(p) {
        let id = page::item_id(p, off);
        let (lo, lf, ll) = (id.off as usize, id.flags, id.len as usize);
        let mut r: Row = vec![None; 14];
        r[0] = i16d(off);
        r[1] = i16d(lo as u16);
        r[2] = i16d(lf as u16);
        r[3] = i16d(ll as u16);
        // ItemIdHasStorage, MinHeapTupleSize
        if ll != 0 && ll >= 24 && lo == lo.next_multiple_of(8) && lo + ll <= BLCKSZ {
            let t = &p[lo..lo + ll];
            let (infomask2, infomask, hoff) = (u16_at(t, 18), u16_at(t, 20), t[22] as usize);
            r[4] = oidd(u32_at(t, 0));
            r[5] = oidd(u32_at(t, 4));
            r[6] = i32d(u32_at(t, 8) as i64);
            r[7] = Some(tid_at(t, 12));
            r[8] = i32d(infomask2 as i64);
            r[9] = i32d(infomask as i64);
            r[10] = i16d(hoff as u16);
            if hoff >= 23 && hoff <= ll && hoff == hoff.next_multiple_of(8) {
                if infomask & HEAP_HASNULL != 0 {
                    let bl = ((infomask2 & HEAP_NATTS_MASK) as usize).div_ceil(8);
                    if bl <= hoff - 23 {
                        let bits: String = (0..bl * 8)
                            .map(|i| {
                                if t[23 + i / 8] & (1 << (i % 8)) != 0 {
                                    '1'
                                } else {
                                    '0'
                                }
                            })
                            .collect();
                        r[11] = txt(bits);
                    }
                }
                if infomask & HEAP_HASOID_OLD != 0 {
                    r[12] = oidd(u32_at(t, hoff - 4));
                }
                r[13] = Some(Datum::from_bytes(t[hoff..].to_vec()));
            }
        }
        out.push(r);
    }
    rows(out)
}

/// `att_pointer_alignby` / `att_addlength_pointer` over raw tuple data.
fn varlena_len(b: &[u8]) -> Option<usize> {
    types::varlena::total_size(b)
}

fn tuple_data_split(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    su(cx, "raw page")?;
    let Some(data) = &a[1] else { return Ok(None) };
    let relid = a[0].as_ref().unwrap().as_oid();
    let infomask = a[2].as_ref().unwrap().as_i32() as u16;
    let infomask2 = a[3].as_ref().unwrap().as_i32() as u16;
    let bits_str = a[4].as_ref().map(s);
    let mut bits: Vec<u8> = Vec::new();
    if infomask & HEAP_HASNULL != 0 {
        let want = ((infomask2 & HEAP_NATTS_MASK) as usize).div_ceil(8) * 8;
        let Some(bs) = &bits_str else {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "t_bits string must not be NULL"
            ));
        };
        if bs.len() != want {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "unexpected length of t_bits string: %zu, expected %zu",
                bs.len(),
                want
            ));
        }
        bits = vec![0; want / 8 + 1];
        for (i, c) in bs.chars().enumerate() {
            match c {
                '1' => bits[i / 8] |= 1 << (i % 8),
                '0' => {}
                _ => {
                    return Err(error!(
                        sqlstate::DATA_CORRUPTED,
                        "invalid character \"%.*s\" in t_bits string",
                        c.len_utf8() as i32,
                        c.to_string()
                    ));
                }
            }
        }
    } else if let Some(bs) = &bits_str {
        return Err(error!(
            sqlstate::DATA_CORRUPTED,
            "t_bits string is expected to be NULL, but instead it is %zu bytes long",
            bs.len()
        ));
    }
    let cat = cx.io.cat;
    let rel = cat.rel(relid).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "could not open relation with OID %u", relid
        )
    })?;
    if rel.relkind != b'S' && rel.relam != 2 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "only heap AM is supported"
        ));
    }
    let cols: Vec<_> = cat.columns(relid).iter().filter(|c| c.attnum > 0).collect();
    let natts_hdr = (infomask2 & HEAP_NATTS_MASK) as usize;
    if cols.len() < natts_hdr {
        return Err(error!(
            sqlstate::DATA_CORRUPTED,
            "number of attributes in tuple header is greater than number of attributes in tuple descriptor"
        ));
    }
    let td = data.as_bytes();
    let mut off = 0usize;
    let mut items: Vec<Option<Datum>> = Vec::new();
    for (i, at) in cols.iter().enumerate() {
        let null =
            i >= natts_hdr || (infomask & HEAP_HASNULL != 0 && bits[i / 8] & (1 << (i % 8)) == 0);
        if null {
            items.push(None);
            continue;
        }
        let align = storage::heap::alignby(at.attalign);
        let len;
        if at.attlen == -1 {
            if td.get(off).copied().unwrap_or(0) == 0 {
                off = off.next_multiple_of(align);
            }
            let rest = td.get(off..).unwrap_or(&[]);
            len = varlena_len(rest).ok_or_else(|| {
                error!(
                    sqlstate::DATA_CORRUPTED,
                    "first byte of varlena attribute is incorrect for attribute %d", i as i32
                )
            })?;
        } else if at.attlen == -2 {
            off = off.next_multiple_of(align);
            len = td
                .get(off..)
                .and_then(|r| r.iter().position(|&c| c == 0))
                .map_or(0, |n| n + 1);
        } else {
            off = off.next_multiple_of(align);
            len = at.attlen as usize;
        }
        if td.len() < off + len {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "unexpected end of tuple data"
            ));
        }
        // ponytail: do_detoast is ignored (values are the stored bytes);
        // detoast through the cluster if a test needs it.
        items.push(Some(Datum::from_bytes(td[off..off + len].to_vec())));
        off += len;
    }
    if td.len() != off {
        return Err(error!(
            sqlstate::DATA_CORRUPTED,
            "end of tuple reached without looking at all its data"
        ));
    }
    let e = cat.elem_of(BYTEA)?;
    Ok(Some(Array::from_items(BYTEA, items).encode(&e)))
}

fn heap_tuple_infomask_flags(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let m = a[0].as_ref().unwrap().as_i32() as u16;
    let m2 = a[1].as_ref().unwrap().as_i32() as u16;
    let mut raw_f: Vec<String> = Vec::new();
    for (bit, name) in [
        (0x0001, "HEAP_HASNULL"),
        (0x0002, "HEAP_HASVARWIDTH"),
        (0x0004, "HEAP_HASEXTERNAL"),
        (0x0008, "HEAP_HASOID_OLD"),
        (0x0010, "HEAP_XMAX_KEYSHR_LOCK"),
        (0x0020, "HEAP_COMBOCID"),
        (0x0040, "HEAP_XMAX_EXCL_LOCK"),
        (0x0080, "HEAP_XMAX_LOCK_ONLY"),
        (0x0100, "HEAP_XMIN_COMMITTED"),
        (0x0200, "HEAP_XMIN_INVALID"),
        (0x0400, "HEAP_XMAX_COMMITTED"),
        (0x0800, "HEAP_XMAX_INVALID"),
        (0x1000, "HEAP_XMAX_IS_MULTI"),
        (0x2000, "HEAP_UPDATED"),
        (0x4000, "HEAP_MOVED_OFF"),
        (0x8000, "HEAP_MOVED_IN"),
    ] {
        if m & bit != 0 {
            raw_f.push(name.into());
        }
    }
    for (bit, name) in [
        (0x2000, "HEAP_KEYS_UPDATED"),
        (0x4000, "HEAP_HOT_UPDATED"),
        (0x8000, "HEAP_ONLY_TUPLE"),
    ] {
        if m2 & bit != 0 {
            raw_f.push(name.into());
        }
    }
    let mut comb: Vec<String> = Vec::new();
    for (mask, name) in [
        (0x0050, "HEAP_XMAX_SHR_LOCK"),
        (0x0300, "HEAP_XMIN_FROZEN"),
        (0xC000, "HEAP_MOVED"),
    ] {
        if m & mask == mask {
            comb.push(name.into());
        }
    }
    // no flags at all: two empty arrays
    if m.count_ones() + m2.count_ones() == 0 {
        raw_f.clear();
        comb.clear();
    }
    rows(vec![vec![text_arr(cx, raw_f)?, text_arr(cx, comb)?]])
}

// ---- fsm ----

fn fsm_page_contents(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    su(cx, "raw page")?;
    let p = raw(a[0].as_ref().unwrap())?;
    if is_new(p) {
        return Ok(None);
    }
    let mut out = String::new();
    // FSMPageData: fp_next_slot, then fp_nodes[NodesPerPage] bytes
    let nodes = &p[page::HEADER_SIZE + 4..];
    let n = BLCKSZ - page::HEADER_SIZE - 4;
    for (i, &v) in nodes.iter().take(n).enumerate() {
        if v != 0 {
            out.push_str(&format!("{i}: {v}\n"));
        }
    }
    out.push_str(&format!(
        "fp_next_slot: {}\n",
        u32_at(p, page::HEADER_SIZE) as i32
    ));
    Ok(txt(out))
}

// ---- btree ----

const BTP_LEAF: u16 = 1;
const BTP_ROOT: u16 = 2;
const BTP_DELETED: u16 = 4;
const BTP_META: u16 = 8;
const BTP_HALF_DEAD: u16 = 16;
const BTP_HAS_FULLXID: u16 = 256;
const BTREE_AM_OID: Oid = 403;

pub(super) struct BtOpaque {
    pub(super) prev: u32,
    pub(super) next: u32,
    pub(super) level: u32,
    pub(super) flags: u16,
}

pub(super) fn bt_opaque(p: &[u8]) -> BtOpaque {
    let o = BLCKSZ - 16;
    BtOpaque {
        prev: u32_at(p, o),
        next: u32_at(p, o + 4),
        level: u32_at(p, o + 8),
        flags: u16_at(p, o + 12),
    }
}

fn check_block_range(r: &Rel, blk: i64) -> Result<()> {
    if !(0..=MAX_BLOCK).contains(&blk) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid block number %lld", blk
        ));
    }
    if blk as u32 >= r.nblocks(Fork::Main)? {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "block number %lld is out of range", blk
        ));
    }
    Ok(())
}

fn bt_index_block_validate(r: &Rel, blk: i64) -> Result<()> {
    r.must_be(BTREE_AM_OID, "btree")?;
    if blk == 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "block 0 is a meta page"
        ));
    }
    check_block_range(r, blk)
}

fn bt_stats_row(p: &[u8], blk: u32) -> Row {
    let o = bt_opaque(p);
    let mut maxoff = max_off(p);
    let ty = if o.flags & BTP_DELETED != 0 {
        maxoff = 0;
        if o.flags & BTP_LEAF != 0 || o.flags & BTP_HAS_FULLXID == 0 {
            b'd'
        } else {
            b'D'
        }
    } else if o.flags & (BTP_DELETED | BTP_HALF_DEAD) != 0 {
        b'e'
    } else if o.flags & BTP_LEAF != 0 {
        b'l'
    } else if o.flags & BTP_ROOT != 0 {
        b'r'
    } else {
        b'i'
    };
    let (mut live, mut dead, mut size) = (0i64, 0i64, 0i64);
    for off in 1..=maxoff {
        let id = page::item_id(p, off);
        let t = &p[id.off as usize..];
        size += (u16_at(t, 6) & 0x1FFF) as i64;
        if id.flags == page::LP_DEAD {
            dead += 1;
        } else {
            live += 1;
        }
    }
    let avg = if live + dead > 0 {
        size / (live + dead)
    } else {
        0
    };
    vec![
        i64d(blk as i64),
        Some(Datum::from_char(ty)),
        i32d(live),
        i32d(dead),
        i32d(avg),
        i32d(BLCKSZ as i64),
        i32d(free_space(p)),
        i64d(o.prev as i64),
        i64d(o.next as i64),
        i64d(o.level as i64),
        i32d(o.flags as i64),
    ]
}

fn bt_page_stats(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "pageinspect")?;
    let r = open_name(cx, a[0].as_ref().unwrap())?;
    let blk = blk_arg(cx, 1, a[1].as_ref().unwrap());
    bt_index_block_validate(&r, blk)?;
    let p = r.page(Fork::Main, blk as u32)?;
    rows(vec![bt_stats_row(&p[..], blk as u32)])
}

fn bt_multi_page_stats(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "pageinspect")?;
    let r = open_name(cx, a[0].as_ref().unwrap())?;
    let blk = a[1].as_ref().unwrap().as_i64();
    let count = a[2].as_ref().unwrap().as_i64();
    bt_index_block_validate(&r, blk)?;
    if count > 1 {
        check_block_range(&r, blk + count - 1)?;
    }
    let count = if count < 0 {
        r.nblocks(Fork::Main)? as i64 - blk
    } else {
        count
    };
    let mut out = Vec::new();
    for b in blk..blk + count {
        let p = r.page(Fork::Main, b as u32)?;
        out.push(bt_stats_row(&p[..], b as u32));
    }
    rows(out)
}

/// `IndexInfoFindDataOffset`.
fn index_data_off(info: u16) -> usize {
    if info & 0x8000 == 0 { 8 } else { 16 }
}

fn bt_print_tuples(
    cx: &FnCx,
    p: &[u8],
    leaf: bool,
    rightmost: bool,
    out: &mut Vec<Row>,
) -> Result<()> {
    for off in 1..=max_off(p) {
        let t = item(p, off)?;
        let size = (u16_at(t, 6) & 0x1FFF) as usize;
        let info = u16_at(t, 6);
        let posid = u16_at(t, 4);
        let alt = info & 0x2000 != 0;
        let posting = alt && posid & 0x2000 != 0;
        let pivot = alt && !posting;
        let doff = index_data_off(info);
        let mut dlen = size as i64 - doff as i64;
        // BlockNumber stored as bi_hi, bi_lo: the posting offset
        let post_off = ((u16_at(t, 0) as usize) << 16) | u16_at(t, 2) as usize;
        let heap_tid_of = |t: &[u8]| -> Option<Datum> {
            if pivot {
                (posid & 0x1000 != 0).then(|| tid_at(t, size - 6))
            } else if posting {
                Some(tid_at(t, post_off))
            } else {
                Some(tid_at(t, 0))
            }
        };
        if posting {
            dlen -= (size - post_off) as i64;
        } else if pivot && heap_tid_of(t).is_some() {
            dlen -= 8;
        }
        if !(0..=0x1FFF).contains(&dlen) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "invalid tuple length %d for tuple at offset number %u", dlen as i32, off as u32
            ));
        }
        let data: Vec<String> = t[doff..doff + dlen as usize]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let ispivot = !leaf || (!rightmost && off == 1);
        let htid = if posting {
            Some(tid_at(t, post_off))
        } else {
            heap_tid_of(t)
        };
        let htid = if ispivot && !pivot { None } else { htid };
        let tids = if posting {
            let n = (posid & 0x0FFF) as usize;
            arr(
                cx,
                TID,
                (0..n).map(|i| tid_at(t, post_off + 6 * i)).collect(),
            )?
        } else {
            None
        };
        out.push(vec![
            i16d(off),
            Some(tid_at(t, 0)),
            i16d(size as u16),
            boold(info & 0x8000 != 0),
            boold(info & 0x4000 != 0),
            txt(data.join(" ")),
            if ispivot {
                None
            } else {
                boold(is_dead(p, off))
            },
            htid,
            tids,
        ]);
    }
    Ok(())
}

fn bt_page_items(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "pageinspect")?;
    let r = open_name(cx, a[0].as_ref().unwrap())?;
    let blk = blk_arg(cx, 1, a[1].as_ref().unwrap());
    bt_index_block_validate(&r, blk)?;
    let p = r.page(Fork::Main, blk as u32)?;
    let o = bt_opaque(&p[..]);
    let mut out = Vec::new();
    if o.flags & BTP_DELETED == 0 {
        bt_print_tuples(cx, &p[..], o.flags & BTP_LEAF != 0, o.next == 0, &mut out)?;
    }
    rows(out)
}

/// `PG_RETURN_NULL()` from a record-returning function: one NULL (a NULL
/// record outside FROM, a row of NULLs in it).
fn null_set(cx: &FnCx, n: usize) -> Result<Rows> {
    rows(vec![vec![None; if cx.scalar { 1 } else { n }]])
}

fn bt_page_items_bytea(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(a[0].as_ref().unwrap())?;
    if is_new(p) {
        return null_set(cx, 9);
    }
    check_special(p, "btree", 16)?;
    let o = bt_opaque(p);
    if o.flags & BTP_META != 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "block is a meta page"
        ));
    }
    if o.flags & BTP_LEAF != 0 && o.level != 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "block is not a valid btree leaf page"
        ));
    }
    let mut out = Vec::new();
    if o.flags & BTP_DELETED == 0 {
        bt_print_tuples(cx, p, o.flags & BTP_LEAF != 0, o.next == 0, &mut out)?;
    }
    rows(out)
}

fn bt_metap(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "pageinspect")?;
    let r = open_name(cx, a[0].as_ref().unwrap())?;
    r.must_be(BTREE_AM_OID, "btree")?;
    let p = r.page(Fork::Main, 0)?;
    let m = page::HEADER_SIZE;
    let version = u32_at(&p[..], m + 4);
    let (delpages, tuples, equalimage) = if version >= 3 {
        (
            u32_at(&p[..], m + 24) as i64,
            f64::from_le_bytes(p[m + 32..m + 40].try_into().unwrap()),
            p[m + 40] != 0,
        )
    } else {
        (0, -1.0, false)
    };
    rows(vec![vec![
        i32d(u32_at(&p[..], m) as i32 as i64),
        i32d(version as i64),
        i64d(u32_at(&p[..], m + 8) as i64),
        i64d(u32_at(&p[..], m + 12) as i64),
        i64d(u32_at(&p[..], m + 16) as i64),
        i64d(u32_at(&p[..], m + 20) as i64),
        i64d(delpages),
        Some(Datum::from_f64(tuples)),
        boold(equalimage),
    ]])
}

// ---- hash ----

use storage::hash as hs;

const HASH_PAGE_TYPE_MASK: u16 = 0x0F;

fn verify_hash_page(p: &[u8], flags: u16) -> Result<u16> {
    let mut ty = hs::LH_UNUSED_PAGE;
    if !is_new(p) {
        check_special(p, "hash", 16)?;
        let id = u16_at(p, BLCKSZ - 2);
        if id != hs::HASHO_PAGE_ID {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "input page is not a valid %s page", "hash"
            )
            .detail(
                "Expected %08x, got %08x.",
                args![hs::HASHO_PAGE_ID as u32, id as u32],
            ));
        }
        ty = hs::flag(p) & HASH_PAGE_TYPE_MASK;
    }
    if ![
        hs::LH_OVERFLOW_PAGE,
        hs::LH_BUCKET_PAGE,
        hs::LH_BITMAP_PAGE,
        hs::LH_META_PAGE,
        hs::LH_UNUSED_PAGE,
    ]
    .contains(&ty)
    {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid hash page type %08x", ty as u32
        ));
    }
    if flags != 0 && ty & flags == 0 {
        return Err(match flags {
            hs::LH_META_PAGE => error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "page is not a hash meta page"
            ),
            _ => error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "page is not a hash bucket or overflow page"
            ),
        });
    }
    if ty == hs::LH_META_PAGE {
        let magic = u32_at(p, page::HEADER_SIZE);
        if magic != hs::HASH_MAGIC {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "invalid magic number for metadata"
            )
            .detail("Expected 0x%08x, got 0x%08x.", args![hs::HASH_MAGIC, magic]));
        }
        let v = u32_at(p, page::HEADER_SIZE + 4);
        if v != hs::HASH_VERSION {
            return Err(
                error!(sqlstate::INDEX_CORRUPTED, "invalid version for metadata").detail(
                    "Expected %d, got %d.",
                    args![hs::HASH_VERSION as i32, v as i32],
                ),
            );
        }
    }
    Ok(ty)
}

fn hash_page_type(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    su(cx, "raw page")?;
    let p = raw(a[0].as_ref().unwrap())?;
    let ty = verify_hash_page(p, 0)?;
    Ok(txt(match ty {
        hs::LH_META_PAGE => "metapage",
        hs::LH_OVERFLOW_PAGE => "overflow",
        hs::LH_BUCKET_PAGE => "bucket",
        hs::LH_BITMAP_PAGE => "bitmap",
        _ => "unused",
    }))
}

fn hash_page_stats(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(a[0].as_ref().unwrap())?;
    verify_hash_page(p, hs::LH_BUCKET_PAGE | hs::LH_OVERFLOW_PAGE)?;
    let (mut live, mut dead) = (0, 0);
    for off in 1..=max_off(p) {
        if is_dead(p, off) {
            dead += 1;
        } else {
            live += 1;
        }
    }
    rows(vec![vec![
        i32d(live),
        i32d(dead),
        i32d(BLCKSZ as i64),
        i32d(free_space(p)),
        i64d(hs::prev(p) as i64),
        i64d(hs::next(p) as i64),
        i64d(hs::bucket(p) as i64),
        i32d(hs::flag(p) as i64),
        i32d(u16_at(p, BLCKSZ - 2) as i64),
    ]])
}

fn hash_page_items(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(a[0].as_ref().unwrap())?;
    verify_hash_page(p, hs::LH_BUCKET_PAGE | hs::LH_OVERFLOW_PAGE)?;
    let mut out = Vec::new();
    for off in 1..=max_off(p) {
        let t = item(p, off)?;
        let info = u16_at(t, 6);
        out.push(vec![
            i32d(off as i64),
            Some(tid_at(t, 0)),
            i64d(u32_at(t, index_data_off(info)) as i64),
        ]);
    }
    rows(out)
}

fn hash_metapage_info(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(a[0].as_ref().unwrap())?;
    verify_hash_page(p, hs::LH_META_PAGE)?;
    let m = hs::Meta::read(p);
    let m8 = page::HEADER_SIZE;
    let spares = arr(
        cx,
        INT8,
        m.spares
            .iter()
            .map(|&v| Datum::from_i64(v as i64))
            .collect(),
    )?;
    let mapp = arr(
        cx,
        INT8,
        m.mapp.iter().map(|&v| Datum::from_i64(v as i64)).collect(),
    )?;
    rows(vec![vec![
        i64d(u32_at(p, m8) as i64),
        i64d(u32_at(p, m8 + 4) as i64),
        Some(Datum::from_f64(m.ntuples)),
        i32d(m.ffactor as i64),
        i32d(m.bsize as i64),
        i32d(m.bmsize as i64),
        i32d(m.bmshift as i64),
        i64d(m.maxbucket as i64),
        i64d(m.highmask as i64),
        i64d(m.lowmask as i64),
        i64d(m.ovflpoint as i64),
        i64d(m.firstfree as i64),
        i64d(m.nmaps as i64),
        oidd(m.procid),
        spares,
        mapp,
    ]])
}

fn hash_bitmap_info(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let r = open(cx, a[0].as_ref().unwrap().as_oid())?;
    r.must_be(hs::HASH_AM_OID, "hash")?;
    let ovfl = a[1].as_ref().unwrap().as_i64();
    if !(0..=MAX_BLOCK).contains(&ovfl) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid block number"
        ));
    }
    if ovfl as u32 >= r.nblocks(Fork::Main)? {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "block number %lld is out of range for relation \"%s\"",
            ovfl,
            r.name.as_str()
        ));
    }
    let mp = r.page(Fork::Main, hs::HASH_METAPAGE)?;
    let meta = hs::Meta::read(&mp[..]);
    let bad = || {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid overflow block number %u", ovfl as u32
        )
    };
    if ovfl == 0
        || meta
            .mapp
            .iter()
            .take(meta.nmaps as usize)
            .any(|&b| b as i64 == ovfl)
    {
        return Err(bad());
    }
    // _hash_ovflblkno_to_bitno
    let mut bitno = None;
    for i in 1..=meta.ovflpoint {
        let total = hs::get_totalbuckets(i);
        if ovfl as u32 <= total {
            break;
        }
        let b = ovfl as u32 - total;
        if b > meta.spares[i as usize - 1] && b <= meta.spares[i as usize] {
            bitno = Some(b - 1);
            break;
        }
    }
    let Some(bitno) = bitno else {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid overflow block number %u", ovfl as u32
        ));
    };
    let bmpage = bitno >> meta.bmshift;
    let bit = bitno & ((meta.bmsize as u32) * 8 - 1);
    if bmpage >= meta.nmaps {
        return Err(bad());
    }
    let mapblk = meta.mapp[bmpage as usize];
    let map = r.page(Fork::Main, mapblk)?;
    let word = u32_at(&map[..], page::HEADER_SIZE + 4 * (bit / 32) as usize);
    rows(vec![vec![
        i64d(mapblk as i64),
        i32d(bit as i64),
        boold(word & (1 << (bit % 32)) != 0),
    ]])
}

// ---- gin ----

const GIN_DATA: u16 = 1;
const GIN_LEAF: u16 = 2;
const GIN_DELETED: u16 = 4;
const GIN_META: u16 = 8;
const GIN_LIST: u16 = 16;
const GIN_LIST_FULLROW: u16 = 32;
const GIN_INCOMPLETE_SPLIT: u16 = 64;
const GIN_COMPRESSED: u16 = 128;

fn gin_flags(p: &[u8]) -> u16 {
    u16_at(p, BLCKSZ - 2)
}

fn gin_metapage_info(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(a[0].as_ref().unwrap())?;
    if is_new(p) {
        return null_set(cx, 10);
    }
    if special_size(p) != 8 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "input page is not a valid GIN metapage"
        )
        .detail(
            "Expected special size %d, got %d.",
            args![8i32, special_size(p) as i32],
        ));
    }
    if gin_flags(p) != GIN_META {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "input page is not a GIN metapage"
        )
        .detail(
            "Flags %04X, expected %04X",
            args![gin_flags(p) as u32, GIN_META as u32],
        ));
    }
    let m = page::HEADER_SIZE;
    rows(vec![vec![
        i64d(u32_at(p, m) as i64),
        i64d(u32_at(p, m + 4) as i64),
        i32d(u32_at(p, m + 8) as i64),
        i64d(u32_at(p, m + 12) as i64),
        i64d(u64_at(p, m + 16) as i64),
        i64d(u32_at(p, m + 24) as i64),
        i64d(u32_at(p, m + 28) as i64),
        i64d(u32_at(p, m + 32) as i64),
        i64d(u64_at(p, m + 40) as i64),
        i32d(u32_at(p, m + 48) as i64),
    ]])
}

fn gin_page_opaque_info(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(a[0].as_ref().unwrap())?;
    if is_new(p) {
        return null_set(cx, 3);
    }
    check_special(p, "GIN data leaf", 8).map_err(|_| {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "input page is not a valid GIN data leaf page"
        )
        .detail(
            "Expected special size %d, got %d.",
            args![8i32, special_size(p) as i32],
        )
    })?;
    let f = gin_flags(p);
    let mut names: Vec<String> = Vec::new();
    for (bit, n) in [
        (GIN_DATA, "data"),
        (GIN_LEAF, "leaf"),
        (GIN_DELETED, "deleted"),
        (GIN_META, "meta"),
        (GIN_LIST, "list"),
        (GIN_LIST_FULLROW, "list_fullrow"),
        (GIN_INCOMPLETE_SPLIT, "incomplete_split"),
        (GIN_COMPRESSED, "compressed"),
    ] {
        if f & bit != 0 {
            names.push(n.into());
        }
    }
    let rest = f & !0xFF;
    if rest != 0 {
        names.push(format!("{rest:x}"));
    }
    rows(vec![vec![
        i64d(u32_at(p, BLCKSZ - 8) as i64),
        i32d(u16_at(p, BLCKSZ - 4) as i64),
        text_arr(cx, names)?,
    ]])
}

fn gin_leafpage_items(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(a[0].as_ref().unwrap())?;
    if is_new(p) {
        return null_set(cx, 3);
    }
    if special_size(p) != 8 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "input page is not a valid GIN data leaf page"
        )
        .detail(
            "Expected special size %d, got %d.",
            args![8i32, special_size(p) as i32],
        ));
    }
    let want = GIN_DATA | GIN_LEAF | GIN_COMPRESSED;
    if gin_flags(p) != want {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "input page is not a compressed GIN data leaf page"
        )
        .detail(
            "Flags %04X, expected %04X",
            args![gin_flags(p) as u32, want as u32],
        ));
    }
    let start = page::HEADER_SIZE + 8;
    let end = u16_at(p, 12) as usize;
    let mut out = Vec::new();
    let mut o = start;
    while o < end {
        let seg = &p[o..end];
        let size = storage::gin::postinglist::seg_size(seg);
        let tids = storage::gin::postinglist::decode_all(&seg[..size.min(seg.len())]);
        let first = &p[o..o + 6];
        out.push(vec![
            Some(Datum::from_bytes(first.to_vec())),
            i16d(u16_at(p, o + 6)),
            arr(cx, TID, tids.into_iter().map(|t| tid(t.0, t.1)).collect())?,
        ]);
        o += size;
    }
    rows(out)
}

// ---- gist ----

const GIST_PAGE_ID: u16 = 0xFF81;
const GIST_AM_OID: Oid = 783;

fn verify_gist_page(p: &[u8]) -> Result<()> {
    if is_new(p) {
        return Ok(());
    }
    check_special(p, "GiST", 16)?;
    let id = u16_at(p, BLCKSZ - 2);
    if id != GIST_PAGE_ID {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "input page is not a valid %s page", "GiST"
        )
        .detail(
            "Expected %08x, got %08x.",
            args![GIST_PAGE_ID as u32, id as u32],
        ));
    }
    Ok(())
}

fn gist_page_opaque_info(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(a[0].as_ref().unwrap())?;
    verify_gist_page(p)?;
    if is_new(p) {
        return null_set(cx, 4);
    }
    let f = u16_at(p, BLCKSZ - 4);
    let mut names: Vec<String> = Vec::new();
    for (bit, n) in [
        (1, "leaf"),
        (2, "deleted"),
        (4, "tuples_deleted"),
        (8, "follow_right"),
        (16, "has_garbage"),
    ] {
        if f & bit != 0 {
            names.push(n.into());
        }
    }
    let rest = f & !0x1F;
    if rest != 0 {
        names.push(format!("{rest:x}"));
    }
    let nsn = (u32_at(p, BLCKSZ - 16) as u64) << 32 | u32_at(p, BLCKSZ - 12) as u64;
    rows(vec![vec![
        Some(Datum::from_i64(page::header(p).lsn as i64)),
        Some(Datum::from_i64(nsn as i64)),
        i64d(u32_at(p, BLCKSZ - 8) as i64),
        text_arr(cx, names)?,
    ]])
}

fn gist_page_items_bytea(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(a[0].as_ref().unwrap())?;
    verify_gist_page(p)?;
    if is_new(p) || u16_at(p, BLCKSZ - 4) & 2 != 0 {
        return rows(vec![]);
    }
    let mut out = Vec::new();
    for off in 1..=max_off(p) {
        let t = item(p, off)?;
        let size = (u16_at(t, 6) & 0x1FFF) as usize;
        out.push(vec![
            i16d(off),
            Some(tid_at(t, 0)),
            i16d(size as u16),
            boold(is_dead(p, off)),
            Some(Datum::from_bytes(t[..size].to_vec())),
        ]);
    }
    rows(out)
}

/// `index_deform_tuple` over `atts` (plain values only).
fn index_deform(t: &[u8], atts: &[catalog::PgAttribute]) -> Result<Vec<Option<Datum>>> {
    let info = u16_at(t, 6);
    let mut off = index_data_off(info);
    let mut out = Vec::new();
    for (i, at) in atts.iter().enumerate() {
        if info & 0x8000 != 0 && t[8 + i / 8] & (1 << (i % 8)) == 0 {
            out.push(None);
            continue;
        }
        let corrupt = || error!(sqlstate::DATA_CORRUPTED, "unexpected end of tuple data");
        let align = storage::heap::alignby(at.attalign);
        let d = if at.attlen > 0 {
            off = off.next_multiple_of(align);
            let n = at.attlen as usize;
            let b = t.get(off..off + n).ok_or_else(corrupt)?;
            off += n;
            if at.attbyval {
                let mut w = [0u8; 8];
                w[..n].copy_from_slice(b);
                Datum::ByVal(u64::from_le_bytes(w))
            } else {
                Datum::from_bytes(b.to_vec())
            }
        } else if at.attlen == -1 {
            if t.get(off).ok_or_else(corrupt)? & 1 == 0 {
                off = off.next_multiple_of(align);
            }
            let rest = t.get(off..).ok_or_else(corrupt)?;
            let n = types::varlena::total_size(rest).ok_or_else(corrupt)?;
            let (v, _) = types::varlena::parse(rest)?;
            off += n;
            match v {
                types::varlena::Varlena::Plain(p) => Datum::from_bytes(p.to_vec()),
                types::varlena::Varlena::Compressed { tcinfo, data } => {
                    Datum::from_bytes(types::varlena::decompress(tcinfo, data)?)
                }
                types::varlena::Varlena::External(_) => {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "out-of-line TOAST values are not supported here"
                    ));
                }
            }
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

fn gist_page_items(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let idx = a[1].as_ref().unwrap().as_oid();
    let r = open(cx, idx)?;
    r.must_be(GIST_AM_OID, "GiST")?;
    let p = raw(a[0].as_ref().unwrap())?;
    verify_gist_page(p)?;
    if is_new(p) {
        return rows(vec![]);
    }
    let cat = cx.io.cat;
    let ind = cat.index(idx).unwrap();
    let nkey = ind.indnkeyatts as usize;
    let all: Vec<catalog::PgAttribute> = cat
        .columns(idx)
        .iter()
        .filter(|c| c.attnum > 0)
        .cloned()
        .collect();
    let leaf = u16_at(p, BLCKSZ - 4) & 1 != 0;
    let atts: &[catalog::PgAttribute] = if leaf { &all } else { &all[..nkey] };
    let names: Vec<&str> = all.iter().map(|c| c.attname.as_str()).collect();
    // pg_get_indexdef_columns_extended: key columns, then the INCLUDE list
    // ponytail: expression columns print as their pg_attribute name
    let cols = if leaf && all.len() > nkey {
        format!(
            "{}) INCLUDE ({}",
            names[..nkey].join(", "),
            names[nkey..].join(", ")
        )
    } else {
        names[..nkey].join(", ")
    };
    if u16_at(p, BLCKSZ - 4) & 2 != 0 {
        return rows(vec![]);
    }
    let mut out = Vec::new();
    for off in 1..=max_off(p) {
        let t = item(p, off)?;
        let size = (u16_at(t, 6) & 0x1FFF) as usize;
        let vals = index_deform(t, atts)?;
        let mut buf = format!("({cols})=(");
        for (i, v) in vals.iter().enumerate() {
            let value = match v {
                None => "null".to_string(),
                Some(d) => typeio::output(cx.io, atts[i].atttypid, d)?,
            };
            if i == nkey {
                buf.push_str(") INCLUDE (");
            } else if i > 0 {
                buf.push_str(", ");
            }
            let nq = value.is_empty()
                || value
                    .chars()
                    .any(|c| matches!(c, '"' | '\\' | '(' | ')' | ',') || c.is_ascii_whitespace());
            if nq {
                buf.push('"');
            }
            for c in value.chars() {
                if c == '"' || c == '\\' {
                    buf.push(c);
                }
                buf.push(c);
            }
            if nq {
                buf.push('"');
            }
        }
        buf.push(')');
        out.push(vec![
            i16d(off),
            Some(tid_at(t, 0)),
            i16d(size as u16),
            boold(is_dead(p, off)),
            txt(buf),
        ]);
    }
    rows(out)
}

// ---- brin ----

const BRIN_AM_OID: Oid = 3580;

fn brin_special(p: &[u8]) -> u16 {
    u16_at(p, BLCKSZ - 2)
}

fn brin_page_type(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    su(cx, "raw page")?;
    let p = raw(a[0].as_ref().unwrap())?;
    if is_new(p) {
        return Ok(None);
    }
    check_special(p, "BRIN", 8)?;
    Ok(txt(match brin_special(p) {
        storage::brin::PAGETYPE_META => "meta".to_string(),
        storage::brin::PAGETYPE_REVMAP => "revmap".to_string(),
        storage::brin::PAGETYPE_REGULAR => "regular".to_string(),
        t => format!("unknown ({t:02x})"),
    }))
}

fn verify_brin_page(p: &[u8], ty: u16, name: &str) -> Result<()> {
    if is_new(p) {
        return Ok(());
    }
    check_special(p, "BRIN", 8)?;
    if brin_special(p) != ty {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "page is not a BRIN page of type \"%s\"", name
        )
        .detail(
            "Expected special type %08x, got %08x.",
            args![ty as u32, brin_special(p) as u32],
        ));
    }
    Ok(())
}

fn brin_metapage_info(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(a[0].as_ref().unwrap())?;
    verify_brin_page(p, storage::brin::PAGETYPE_META, "metapage")?;
    if is_new(p) {
        return null_set(cx, 4);
    }
    let m = page::HEADER_SIZE;
    rows(vec![vec![
        txt(format!("0x{:08X}", u32_at(p, m))),
        i32d(u32_at(p, m + 4) as i64),
        i32d(u32_at(p, m + 8) as i64),
        i64d(u32_at(p, m + 12) as i64),
    ]])
}

fn brin_revmap_data(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(a[0].as_ref().unwrap())?;
    verify_brin_page(p, storage::brin::PAGETYPE_REVMAP, "revmap")?;
    if is_new(p) {
        return null_set(cx, 1);
    }
    let n = storage::brin::REVMAP_PAGE_MAXITEMS as usize;
    rows(
        (0..n)
            .map(|i| vec![Some(tid_at(p, page::HEADER_SIZE + 6 * i))])
            .collect(),
    )
}

fn brin_page_items<const EMPTY: bool>(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    if !EMPTY {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "function has wrong number of declared columns"
        )
        .hint(
            "To resolve the problem, update the \"pageinspect\" extension to the latest version.",
            vec![],
        ));
    }
    let idx = a[1].as_ref().unwrap().as_oid();
    let r = open(cx, idx)?;
    r.must_be(BRIN_AM_OID, "BRIN")?;
    let bdesc = crate::brinutil::brin_index(cx.io.cat, r.cluster, idx)?;
    let p = raw(a[0].as_ref().unwrap())?;
    verify_brin_page(p, storage::brin::PAGETYPE_REGULAR, "regular")?;
    if is_new(p) {
        return rows(vec![]);
    }
    let mut out = Vec::new();
    for off in 1..=max_off(p) {
        let id = page::item_id(p, off);
        if id.flags == page::LP_UNUSED {
            let mut r: Row = vec![None; 8];
            r[0] = i32d(off as i64);
            out.push(r);
            continue;
        }
        let t = item(p, off)?;
        let dtup = bdesc.deform(t)?;
        for (att, col) in dtup.cols.iter().enumerate() {
            let value = if col.allnulls {
                None
            } else {
                let mut vs = Vec::new();
                for (i, v) in col.values.iter().enumerate() {
                    let typ = bdesc.stored()[att][i].typid;
                    vs.push(typeio::output(cx.io, typ, v)?);
                }
                txt(format!("{{{}}}", vs.join(" .. ")))
            };
            out.push(vec![
                i32d(off as i64),
                i64d(dtup.blkno as i64),
                i32d(att as i64 + 1),
                boold(col.allnulls),
                boold(col.hasnulls),
                boold(dtup.placeholder),
                boold(dtup.empty_range),
                value,
            ]);
        }
    }
    rows(out)
}

pub fn native(p: &catalog::PgProc) -> Option<Native> {
    use Native::{Scalar, Set};
    let wide = p
        .proallargtypes
        .as_ref()
        .is_some_and(|t| t.get(4) == Some(&23));
    Some(match p.prosrc.as_str() {
        "get_raw_page" | "get_raw_page_1_9" => Scalar(get_raw_page),
        "get_raw_page_fork" | "get_raw_page_fork_1_9" => Scalar(get_raw_page_fork),
        "page_header" if wide => Set(page_header::<true>),
        "page_header" => Set(page_header::<false>),
        "page_checksum" | "page_checksum_1_9" => Scalar(page_checksum),
        "heap_page_items" => Set(heap_page_items),
        "tuple_data_split" => Scalar(tuple_data_split),
        "heap_tuple_infomask_flags" => Set(heap_tuple_infomask_flags),
        "fsm_page_contents" => Scalar(fsm_page_contents),
        "bt_metap" => Set(bt_metap),
        "bt_page_stats" | "bt_page_stats_1_9" => Set(bt_page_stats),
        "bt_multi_page_stats" => Set(bt_multi_page_stats),
        "bt_page_items" | "bt_page_items_1_9" => Set(bt_page_items),
        "bt_page_items_bytea" => Set(bt_page_items_bytea),
        "hash_page_type" => Scalar(hash_page_type),
        "hash_page_stats" => Set(hash_page_stats),
        "hash_page_items" => Set(hash_page_items),
        "hash_bitmap_info" => Set(hash_bitmap_info),
        "hash_metapage_info" => Set(hash_metapage_info),
        "gin_metapage_info" => Set(gin_metapage_info),
        "gin_page_opaque_info" => Set(gin_page_opaque_info),
        "gin_leafpage_items" => Set(gin_leafpage_items),
        "gist_page_opaque_info" => Set(gist_page_opaque_info),
        "gist_page_items_bytea" => Set(gist_page_items_bytea),
        "gist_page_items" => Set(gist_page_items),
        "brin_page_type" => Scalar(brin_page_type),
        "brin_metapage_info" => Set(brin_metapage_info),
        "brin_revmap_data" => Set(brin_revmap_data),
        "brin_page_items" if p.proallargtypes.as_ref().is_some_and(|t| t.len() >= 10) => {
            Set(brin_page_items::<true>)
        }
        "brin_page_items" => Set(brin_page_items::<false>),
        _ => return None,
    })
}
