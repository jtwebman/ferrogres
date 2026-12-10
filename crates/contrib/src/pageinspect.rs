//! contrib/pageinspect (rawpage.c, heapfuncs.c, btreefuncs.c, fsmfuncs.c,
//! hashfuncs.c, ginfuncs.c, gistfuncs.c, brinfuncs.c): raw page readers.
//! Pages are the pool's copy of a block; the layouts are stock's.

use crate::inspect::{
    HEADER_SIZE, LP_DEAD, LP_UNUSED, Row, boold, bt_opaque, free_space, i16d, i32d, i64d,
    index_data_off, index_deform, is_dead, is_new, item, item_id, max_off, oidd, open, open_name,
    page_lsn, relkind_detail, rows, s, special_size, tid, tid_at, txt, u16_at, u32_at, u64_at,
    varsize_any,
};
use ext::array::{Array, Elem};
use ext::storage::{Attribute, BLCKSZ, Fork, Relation, Storage};
use ext::{Cx, Datum, Function, Library, Oid, Registry, Result, Rows, args, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "pageinspect",
    register,
};

fn register(r: &mut Registry) {
    let scalar: [(&'static str, ext::CxFn); 9] = [
        ("get_raw_page", get_raw_page),
        ("get_raw_page_1_9", get_raw_page),
        ("get_raw_page_fork", get_raw_page_fork),
        ("get_raw_page_fork_1_9", get_raw_page_fork),
        ("page_checksum", page_checksum),
        ("page_checksum_1_9", page_checksum),
        ("tuple_data_split", tuple_data_split),
        ("fsm_page_contents", fsm_page_contents),
        ("hash_page_type", hash_page_type),
    ];
    for (s, f) in scalar {
        r.add(s, Function::WithCx(f));
    }
    r.add("brin_page_type", Function::WithCx(brin_page_type));
    let set: [(&'static str, ext::CxSetFn); 23] = [
        ("page_header", page_header),
        ("heap_page_items", heap_page_items),
        ("heap_tuple_infomask_flags", heap_tuple_infomask_flags),
        ("bt_metap", bt_metap),
        ("bt_page_stats", bt_page_stats),
        ("bt_page_stats_1_9", bt_page_stats),
        ("bt_multi_page_stats", bt_multi_page_stats),
        ("bt_page_items", bt_page_items),
        ("bt_page_items_1_9", bt_page_items),
        ("bt_page_items_bytea", bt_page_items_bytea),
        ("hash_page_stats", hash_page_stats),
        ("hash_page_items", hash_page_items),
        ("hash_bitmap_info", hash_bitmap_info),
        ("hash_metapage_info", hash_metapage_info),
        ("gin_metapage_info", gin_metapage_info),
        ("gin_page_opaque_info", gin_page_opaque_info),
        ("gin_leafpage_items", gin_leafpage_items),
        ("gist_page_opaque_info", gist_page_opaque_info),
        ("gist_page_items_bytea", gist_page_items_bytea),
        ("gist_page_items", gist_page_items),
        ("brin_metapage_info", brin_metapage_info),
        ("brin_revmap_data", brin_revmap_data),
        ("brin_page_items", brin_page_items),
    ];
    for (s, f) in set {
        r.add(s, Function::WithCxSet(f));
    }
}

const TID: Oid = 27;
const INT4: Oid = 23;
const INT8: Oid = 20;

const TID_ELEM: Elem = Elem {
    typ: TID,
    len: 6,
    byval: false,
    align: b's',
    delim: b',',
};
const INT8_ELEM: Elem = Elem {
    typ: INT8,
    len: 8,
    byval: true,
    align: b'd',
    delim: b',',
};

fn su(cx: &dyn Cx, what: &str) -> Result<()> {
    if !cx.superuser() {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to use %s functions", what
        ));
    }
    Ok(())
}

fn arg(a: &[Option<Datum>], i: usize) -> &Datum {
    a[i].as_ref().unwrap()
}

fn arr(e: &Elem, items: Vec<Datum>) -> Option<Datum> {
    Some(Array::from_items(e.typ, items.into_iter().map(Some).collect()).encode(e))
}

fn text_arr(items: Vec<String>) -> Result<Option<Datum>> {
    ext::util::text_array(items.into_iter().map(|s| Some(s.into_bytes())).collect()).map(Some)
}

/// `PG_RETURN_NULL()` from a record-returning function.
fn null_set() -> Result<Rows> {
    rows(vec![vec![None]])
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

fn must_be(r: &Relation, am: Oid, what: &str) -> Result<()> {
    if r.relkind != b'i' || r.relam != am {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not a %s index",
            r.name.as_str(),
            what
        ));
    }
    Ok(())
}

fn fork_of(name: &str) -> Result<Fork> {
    Fork::from_name(name).ok_or_else(|| {
        error!(sqlstate::INVALID_PARAMETER_VALUE, "invalid fork name").hint(
            "Valid fork names are \"main\", \"fsm\", \"vm\", and \"init\".",
            vec![],
        )
    })
}

/// A block-number argument: int8 (1.9+) or uint32 (older entry points).
fn blk_arg(cx: &dyn Cx, a: &[Option<Datum>], i: usize) -> i64 {
    let d = arg(a, i);
    if cx.arg_type(i) == INT8 {
        d.as_i64()
    } else {
        d.as_i32() as u32 as i64
    }
}

const MAX_BLOCK: i64 = 0xFFFF_FFFE;

fn get_raw_page_internal(cx: &dyn Cx, rel: &Datum, fork: Fork, blk: i64) -> Result<Option<Datum>> {
    su(cx, "raw page")?;
    if !(0..=MAX_BLOCK).contains(&blk) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid block number"
        ));
    }
    let (st, r) = open_name(cx, rel)?;
    if !matches!(r.relkind, b'r' | b'i' | b'S' | b't' | b'm') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot get raw page from relation \"%s\"",
            r.name.as_str()
        )
        .detail(relkind_detail(r.relkind), vec![]));
    }
    if blk as u32 >= st.nblocks(&r, fork)? {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "block number %u is out of range for relation \"%s\"",
            blk as u32,
            r.name.as_str()
        ));
    }
    Ok(Some(Datum::from_bytes(
        st.read_page(&r, fork, blk as u32)?.to_vec(),
    )))
}

fn get_raw_page(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let blk = blk_arg(cx, a, 1);
    get_raw_page_internal(cx, arg(a, 0), Fork::Main, blk)
}

fn get_raw_page_fork(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let fork = fork_of(&s(arg(a, 1)))?;
    let blk = blk_arg(cx, a, 2);
    get_raw_page_internal(cx, arg(a, 0), fork, blk)
}

fn page_header(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(arg(a, 0))?;
    // 1.9+ has int4 lower/upper/special/pagesize columns
    let wide = cx.result_columns()?.get(3).is_some_and(|c| c.typid == INT4);
    let n = |o: usize| {
        let v = u16_at(p, o);
        if wide { i32d(v as i64) } else { i16d(v) }
    };
    let ver = u16_at(p, 18);
    rows(vec![vec![
        Some(Datum::from_i64(page_lsn(p) as i64)),
        i16d(u16_at(p, 8)),
        i16d(u16_at(p, 10)),
        n(12),
        n(14),
        n(16),
        if wide {
            i32d((ver & 0xFF00) as i64)
        } else {
            i16d(ver & 0xFF00)
        },
        i16d(ver & 0xFF),
        oidd(u32_at(p, 20)),
    ]])
}

fn page_checksum(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    su(cx, "raw page")?;
    let blk = blk_arg(cx, a, 1);
    if !(0..=MAX_BLOCK).contains(&blk) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid block number"
        ));
    }
    let p = raw(arg(a, 0))?;
    if is_new(p) {
        return Ok(None);
    }
    let c = cx.storage()?.page_checksum(p, blk as u32);
    Ok(Some(Datum::from_i16(c as i16)))
}

// ---- heap ----

const HEAP_HASNULL: u16 = 0x0001;
const HEAP_HASOID_OLD: u16 = 0x0008;
const HEAP_NATTS_MASK: u16 = 0x07FF;

fn heap_page_items(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(arg(a, 0))?;
    let mut out = Vec::new();
    for off in 1..=max_off(p) {
        let id = item_id(p, off);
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

fn tuple_data_split(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    su(cx, "raw page")?;
    let Some(data) = &a[1] else { return Ok(None) };
    let relid = arg(a, 0).as_oid();
    let infomask = arg(a, 2).as_i32() as u16;
    let infomask2 = arg(a, 3).as_i32() as u16;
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
    let (st, rel) = open(cx, relid)?;
    if rel.relkind != b'S' && rel.relam != 2 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "only heap AM is supported"
        ));
    }
    let cols = st.attributes(&rel)?;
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
        let align = crate::inspect::alignby(at.align);
        let len;
        if at.len == -1 {
            if td.get(off).copied().unwrap_or(0) == 0 {
                off = off.next_multiple_of(align);
            }
            let rest = td.get(off..).unwrap_or(&[]);
            len = varsize_any(rest).ok_or_else(|| {
                error!(
                    sqlstate::DATA_CORRUPTED,
                    "first byte of varlena attribute is incorrect for attribute %d", i as i32
                )
            })?;
        } else if at.len == -2 {
            off = off.next_multiple_of(align);
            len = td
                .get(off..)
                .and_then(|r| r.iter().position(|&c| c == 0))
                .map_or(0, |n| n + 1);
        } else {
            off = off.next_multiple_of(align);
            len = at.len as usize;
        }
        if td.len() < off + len {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "unexpected end of tuple data"
            ));
        }
        // ponytail: do_detoast is ignored (values are the stored bytes);
        // detoast through Storage::detoast if a test needs it.
        items.push(Some(Datum::from_bytes(td[off..off + len].to_vec())));
        off += len;
    }
    if td.len() != off {
        return Err(error!(
            sqlstate::DATA_CORRUPTED,
            "end of tuple reached without looking at all its data"
        ));
    }
    const BYTEA: Elem = Elem {
        typ: 17,
        len: -1,
        byval: false,
        align: b'i',
        delim: b',',
    };
    Ok(Some(Array::from_items(BYTEA.typ, items).encode(&BYTEA)))
}

fn heap_tuple_infomask_flags(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let m = arg(a, 0).as_i32() as u16;
    let m2 = arg(a, 1).as_i32() as u16;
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
    rows(vec![vec![text_arr(raw_f)?, text_arr(comb)?]])
}

// ---- fsm ----

fn fsm_page_contents(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    su(cx, "raw page")?;
    let p = raw(arg(a, 0))?;
    if is_new(p) {
        return Ok(None);
    }
    let mut out = String::new();
    // FSMPageData: fp_next_slot, then fp_nodes[NodesPerPage] bytes
    let nodes = &p[HEADER_SIZE + 4..];
    let n = BLCKSZ - HEADER_SIZE - 4;
    for (i, &v) in nodes.iter().take(n).enumerate() {
        if v != 0 {
            out.push_str(&format!("{i}: {v}\n"));
        }
    }
    out.push_str(&format!(
        "fp_next_slot: {}\n",
        u32_at(p, HEADER_SIZE) as i32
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

fn check_block_range(st: &dyn Storage, r: &Relation, blk: i64) -> Result<()> {
    if !(0..=MAX_BLOCK).contains(&blk) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid block number %lld", blk
        ));
    }
    if blk as u32 >= st.nblocks(r, Fork::Main)? {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "block number %lld is out of range", blk
        ));
    }
    Ok(())
}

fn bt_index_block_validate(st: &dyn Storage, r: &Relation, blk: i64) -> Result<()> {
    must_be(r, BTREE_AM_OID, "btree")?;
    if blk == 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "block 0 is a meta page"
        ));
    }
    check_block_range(st, r, blk)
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
        let id = item_id(p, off);
        let t = &p[id.off as usize..];
        size += (u16_at(t, 6) & 0x1FFF) as i64;
        if id.flags == LP_DEAD {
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

fn bt_page_stats(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "pageinspect")?;
    let (st, r) = open_name(cx, arg(a, 0))?;
    let blk = blk_arg(cx, a, 1);
    bt_index_block_validate(st, &r, blk)?;
    let p = st.read_page(&r, Fork::Main, blk as u32)?;
    rows(vec![bt_stats_row(&p[..], blk as u32)])
}

fn bt_multi_page_stats(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "pageinspect")?;
    let (st, r) = open_name(cx, arg(a, 0))?;
    let blk = arg(a, 1).as_i64();
    let count = arg(a, 2).as_i64();
    bt_index_block_validate(st, &r, blk)?;
    if count > 1 {
        check_block_range(st, &r, blk + count - 1)?;
    }
    let count = if count < 0 {
        st.nblocks(&r, Fork::Main)? as i64 - blk
    } else {
        count
    };
    let mut out = Vec::new();
    for b in blk..blk + count {
        let p = st.read_page(&r, Fork::Main, b as u32)?;
        out.push(bt_stats_row(&p[..], b as u32));
    }
    rows(out)
}

fn bt_print_tuples(p: &[u8], leaf: bool, rightmost: bool, out: &mut Vec<Row>) -> Result<()> {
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
                &TID_ELEM,
                (0..n).map(|i| tid_at(t, post_off + 6 * i)).collect(),
            )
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

fn bt_page_items(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "pageinspect")?;
    let (st, r) = open_name(cx, arg(a, 0))?;
    let blk = blk_arg(cx, a, 1);
    bt_index_block_validate(st, &r, blk)?;
    let p = st.read_page(&r, Fork::Main, blk as u32)?;
    let o = bt_opaque(&p[..]);
    let mut out = Vec::new();
    if o.flags & BTP_DELETED == 0 {
        bt_print_tuples(&p[..], o.flags & BTP_LEAF != 0, o.next == 0, &mut out)?;
    }
    rows(out)
}

fn bt_page_items_bytea(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(arg(a, 0))?;
    if is_new(p) {
        return null_set();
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
        bt_print_tuples(p, o.flags & BTP_LEAF != 0, o.next == 0, &mut out)?;
    }
    rows(out)
}

fn bt_metap(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "pageinspect")?;
    let (st, r) = open_name(cx, arg(a, 0))?;
    must_be(&r, BTREE_AM_OID, "btree")?;
    let p = st.read_page(&r, Fork::Main, 0)?;
    let p = &p[..];
    let m = HEADER_SIZE;
    let version = u32_at(p, m + 4);
    let (delpages, tuples, equalimage) = if version >= 3 {
        (
            u32_at(p, m + 24) as i64,
            f64::from_le_bytes(p[m + 32..m + 40].try_into().unwrap()),
            p[m + 40] != 0,
        )
    } else {
        (0, -1.0, false)
    };
    rows(vec![vec![
        i32d(u32_at(p, m) as i32 as i64),
        i32d(version as i64),
        i64d(u32_at(p, m + 8) as i64),
        i64d(u32_at(p, m + 12) as i64),
        i64d(u32_at(p, m + 16) as i64),
        i64d(u32_at(p, m + 20) as i64),
        i64d(delpages),
        Some(Datum::from_f64(tuples)),
        boold(equalimage),
    ]])
}

// ---- hash (hash.h) ----

const HASH_AM_OID: Oid = 405;
const HASH_METAPAGE: u32 = 0;
const HASH_MAGIC: u32 = 0x6440640;
const HASH_VERSION: u32 = 4;
const LH_UNUSED_PAGE: u16 = 0;
const LH_OVERFLOW_PAGE: u16 = 1;
const LH_BUCKET_PAGE: u16 = 2;
const LH_BITMAP_PAGE: u16 = 4;
const LH_META_PAGE: u16 = 8;
const HASHO_PAGE_ID: u16 = 0xFF80;
const HASH_PAGE_TYPE_MASK: u16 = 0x0F;
const HASH_MAX_SPLITPOINTS: usize = 98;
const HASH_MAX_BITMAPS: usize = 1024;

/// `HashPageOpaqueData`: prev, next, bucket, flag.
fn hash_opaque(p: &[u8]) -> (u32, u32, u32, u16) {
    let o = BLCKSZ - 16;
    (
        u32_at(p, o),
        u32_at(p, o + 4),
        u32_at(p, o + 8),
        u16_at(p, o + 12),
    )
}

/// `HashMetaPageData`, after the magic number and version.
struct HashMeta {
    ntuples: f64,
    ffactor: u16,
    bsize: u16,
    bmsize: u16,
    bmshift: u16,
    maxbucket: u32,
    highmask: u32,
    lowmask: u32,
    ovflpoint: u32,
    firstfree: u32,
    nmaps: u32,
    procid: Oid,
    spares: Vec<u32>,
    mapp: Vec<u32>,
}

fn hash_meta(p: &[u8]) -> HashMeta {
    let m = HEADER_SIZE;
    let w = |o| u32_at(p, m + o);
    HashMeta {
        ntuples: f64::from_le_bytes(p[m + 8..m + 16].try_into().unwrap()),
        ffactor: u16_at(p, m + 16),
        bsize: u16_at(p, m + 18),
        bmsize: u16_at(p, m + 20),
        bmshift: u16_at(p, m + 22),
        maxbucket: w(24),
        highmask: w(28),
        lowmask: w(32),
        ovflpoint: w(36),
        firstfree: w(40),
        nmaps: w(44),
        procid: w(48),
        spares: (0..HASH_MAX_SPLITPOINTS).map(|i| w(52 + 4 * i)).collect(),
        mapp: (0..HASH_MAX_BITMAPS).map(|i| w(444 + 4 * i)).collect(),
    }
}

/// `_hash_get_totalbuckets`.
fn hash_totalbuckets(phase: u32) -> u32 {
    const ONE_PHASE: u32 = 10;
    if phase < ONE_PHASE {
        return 1 << phase;
    }
    let group = ONE_PHASE + ((phase - ONE_PHASE) >> 2);
    let within = ((phase - ONE_PHASE) & 3) + 1;
    (1 << (group - 1)) + ((1 << (group - 1)) >> 2) * within
}

fn verify_hash_page(p: &[u8], flags: u16) -> Result<u16> {
    let mut ty = LH_UNUSED_PAGE;
    if !is_new(p) {
        check_special(p, "hash", 16)?;
        let id = u16_at(p, BLCKSZ - 2);
        if id != HASHO_PAGE_ID {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "input page is not a valid %s page", "hash"
            )
            .detail(
                "Expected %08x, got %08x.",
                args![HASHO_PAGE_ID as u32, id as u32],
            ));
        }
        ty = hash_opaque(p).3 & HASH_PAGE_TYPE_MASK;
    }
    if ![
        LH_OVERFLOW_PAGE,
        LH_BUCKET_PAGE,
        LH_BITMAP_PAGE,
        LH_META_PAGE,
        LH_UNUSED_PAGE,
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
            LH_META_PAGE => error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "page is not a hash meta page"
            ),
            _ => error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "page is not a hash bucket or overflow page"
            ),
        });
    }
    if ty == LH_META_PAGE {
        let magic = u32_at(p, HEADER_SIZE);
        if magic != HASH_MAGIC {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "invalid magic number for metadata"
            )
            .detail("Expected 0x%08x, got 0x%08x.", args![HASH_MAGIC, magic]));
        }
        let v = u32_at(p, HEADER_SIZE + 4);
        if v != HASH_VERSION {
            return Err(
                error!(sqlstate::INDEX_CORRUPTED, "invalid version for metadata")
                    .detail("Expected %d, got %d.", args![HASH_VERSION as i32, v as i32]),
            );
        }
    }
    Ok(ty)
}

fn hash_page_type(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    su(cx, "raw page")?;
    let p = raw(arg(a, 0))?;
    let ty = verify_hash_page(p, 0)?;
    Ok(txt(match ty {
        LH_META_PAGE => "metapage",
        LH_OVERFLOW_PAGE => "overflow",
        LH_BUCKET_PAGE => "bucket",
        LH_BITMAP_PAGE => "bitmap",
        _ => "unused",
    }))
}

fn hash_page_stats(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(arg(a, 0))?;
    verify_hash_page(p, LH_BUCKET_PAGE | LH_OVERFLOW_PAGE)?;
    let (mut live, mut dead) = (0, 0);
    for off in 1..=max_off(p) {
        if is_dead(p, off) {
            dead += 1;
        } else {
            live += 1;
        }
    }
    let (prev, next, bucket, flag) = hash_opaque(p);
    rows(vec![vec![
        i32d(live),
        i32d(dead),
        i32d(BLCKSZ as i64),
        i32d(free_space(p)),
        i64d(prev as i64),
        i64d(next as i64),
        i64d(bucket as i64),
        i32d(flag as i64),
        i32d(u16_at(p, BLCKSZ - 2) as i64),
    ]])
}

fn hash_page_items(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(arg(a, 0))?;
    verify_hash_page(p, LH_BUCKET_PAGE | LH_OVERFLOW_PAGE)?;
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

fn hash_metapage_info(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(arg(a, 0))?;
    verify_hash_page(p, LH_META_PAGE)?;
    let m = hash_meta(p);
    let i8s = |v: &[u32]| {
        arr(
            &INT8_ELEM,
            v.iter().map(|&v| Datum::from_i64(v as i64)).collect(),
        )
    };
    rows(vec![vec![
        i64d(u32_at(p, HEADER_SIZE) as i64),
        i64d(u32_at(p, HEADER_SIZE + 4) as i64),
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
        i8s(&m.spares),
        i8s(&m.mapp),
    ]])
}

fn hash_bitmap_info(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let (st, r) = open(cx, arg(a, 0).as_oid())?;
    must_be(&r, HASH_AM_OID, "hash")?;
    let ovfl = arg(a, 1).as_i64();
    if !(0..=MAX_BLOCK).contains(&ovfl) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid block number"
        ));
    }
    if ovfl as u32 >= st.nblocks(&r, Fork::Main)? {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "block number %lld is out of range for relation \"%s\"",
            ovfl,
            r.name.as_str()
        ));
    }
    let mp = st.read_page(&r, Fork::Main, HASH_METAPAGE)?;
    let meta = hash_meta(&mp[..]);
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
        let total = hash_totalbuckets(i);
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
        return Err(bad());
    };
    let bmpage = bitno >> meta.bmshift;
    let bit = bitno & ((meta.bmsize as u32) * 8 - 1);
    if bmpage >= meta.nmaps {
        return Err(bad());
    }
    let mapblk = meta.mapp[bmpage as usize];
    let map = st.read_page(&r, Fork::Main, mapblk)?;
    let word = u32_at(&map[..], HEADER_SIZE + 4 * (bit / 32) as usize);
    rows(vec![vec![
        i64d(mapblk as i64),
        i32d(bit as i64),
        boold(word & (1 << (bit % 32)) != 0),
    ]])
}

// ---- gin (ginblock.h) ----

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

/// The TIDs of a `GinPostingList` segment (`ginPostingListDecode`) and its
/// size (`SizeOfGinPostingList`).
pub(crate) fn gin_segment(seg: &[u8]) -> (Vec<(u32, u16)>, usize) {
    let to_u64 = |b: &[u8]| {
        let blk = (u16_at(b, 0) as u64) << 16 | u16_at(b, 2) as u64;
        blk << 11 | u16_at(b, 4) as u64
    };
    let nbytes = u16_at(seg, 6) as usize;
    let mut v = to_u64(seg);
    let mut out = vec![((v >> 11) as u32, (v & 0x7FF) as u16)];
    let data = &seg[8..(8 + nbytes).min(seg.len())];
    let mut i = 0;
    while i < data.len() {
        let (mut d, mut shift) = (0u64, 0);
        loop {
            let c = data[i] as u64;
            i += 1;
            if shift == 42 {
                d |= c << 42;
                break;
            }
            d |= (c & 0x7F) << shift;
            shift += 7;
            if c & 0x80 == 0 || i >= data.len() {
                break;
            }
        }
        v += d;
        out.push(((v >> 11) as u32, (v & 0x7FF) as u16));
    }
    (out, 8 + nbytes.next_multiple_of(2))
}

fn gin_metapage_info(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(arg(a, 0))?;
    if is_new(p) {
        return null_set();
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
    let m = HEADER_SIZE;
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

fn gin_page_opaque_info(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(arg(a, 0))?;
    if is_new(p) {
        return null_set();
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
        text_arr(names)?,
    ]])
}

fn gin_leafpage_items(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(arg(a, 0))?;
    if is_new(p) {
        return null_set();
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
    let end = u16_at(p, 12) as usize;
    let mut out = Vec::new();
    let mut o = HEADER_SIZE + 8;
    while o < end {
        let (tids, size) = gin_segment(&p[o..end]);
        out.push(vec![
            Some(Datum::from_bytes(p[o..o + 6].to_vec())),
            i16d(u16_at(p, o + 6)),
            arr(&TID_ELEM, tids.into_iter().map(|t| tid(t.0, t.1)).collect()),
        ]);
        o += size;
    }
    rows(out)
}

// ---- gist (gist.h) ----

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

fn gist_page_opaque_info(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(arg(a, 0))?;
    verify_gist_page(p)?;
    if is_new(p) {
        return null_set();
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
        Some(Datum::from_i64(page_lsn(p) as i64)),
        Some(Datum::from_i64(nsn as i64)),
        i64d(u32_at(p, BLCKSZ - 8) as i64),
        text_arr(names)?,
    ]])
}

fn gist_page_items_bytea(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(arg(a, 0))?;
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

fn gist_page_items(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let (st, r) = open(cx, arg(a, 1).as_oid())?;
    must_be(&r, GIST_AM_OID, "GiST")?;
    let p = raw(arg(a, 0))?;
    verify_gist_page(p)?;
    if is_new(p) {
        return rows(vec![]);
    }
    let nkey = r.index.map_or(0, |i| i.nkeyatts);
    let all = st.attributes(&r)?;
    let leaf = u16_at(p, BLCKSZ - 4) & 1 != 0;
    let atts: &[Attribute] = if leaf { &all } else { &all[..nkey] };
    let names: Vec<&str> = all.iter().map(|c| c.name.as_str()).collect();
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
        let vals = index_deform(st, &r, t, atts)?;
        let mut buf = format!("({cols})=(");
        for (i, v) in vals.iter().enumerate() {
            let value = match v {
                None => "null".to_string(),
                Some(d) => cx.type_output(atts[i].typid, d)?,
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

// ---- brin (brin_page.h, brin_tuple.h) ----

const BRIN_AM_OID: Oid = 3580;
const BRIN_PAGETYPE_META: u16 = 0xF091;
const BRIN_PAGETYPE_REVMAP: u16 = 0xF092;
const BRIN_PAGETYPE_REGULAR: u16 = 0xF093;
/// `REVMAP_PAGE_MAXITEMS`.
const REVMAP_PAGE_MAXITEMS: usize = (BLCKSZ - HEADER_SIZE - 8) / 6;

fn brin_special(p: &[u8]) -> u16 {
    u16_at(p, BLCKSZ - 2)
}

fn brin_page_type(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    su(cx, "raw page")?;
    let p = raw(arg(a, 0))?;
    if is_new(p) {
        return Ok(None);
    }
    check_special(p, "BRIN", 8)?;
    Ok(txt(match brin_special(p) {
        BRIN_PAGETYPE_META => "meta".to_string(),
        BRIN_PAGETYPE_REVMAP => "revmap".to_string(),
        BRIN_PAGETYPE_REGULAR => "regular".to_string(),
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

fn brin_metapage_info(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(arg(a, 0))?;
    verify_brin_page(p, BRIN_PAGETYPE_META, "metapage")?;
    if is_new(p) {
        return null_set();
    }
    let m = HEADER_SIZE;
    rows(vec![vec![
        txt(format!("0x{:08X}", u32_at(p, m))),
        i32d(u32_at(p, m + 4) as i64),
        i32d(u32_at(p, m + 8) as i64),
        i64d(u32_at(p, m + 12) as i64),
    ]])
}

fn brin_revmap_data(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    let p = raw(arg(a, 0))?;
    verify_brin_page(p, BRIN_PAGETYPE_REVMAP, "revmap")?;
    if is_new(p) {
        return null_set();
    }
    rows(
        (0..REVMAP_PAGE_MAXITEMS)
            .map(|i| vec![Some(tid_at(p, HEADER_SIZE + 6 * i))])
            .collect(),
    )
}

/// One column of a deformed BRIN tuple (`BrinValues`).
struct BrinCol {
    allnulls: bool,
    hasnulls: bool,
    values: Vec<Datum>,
}

/// `brin_deform_tuple`: the columns given the stored types per column.
fn brin_deform(
    st: &dyn Storage,
    r: &Relation,
    stored: &[Vec<Attribute>],
    t: &[u8],
) -> Result<Vec<BrinCol>> {
    const NULLS: u8 = 0x80;
    const OFFSET_MASK: u8 = 0x1F;
    let natts = stored.len();
    let info = t[4];
    let nulls = info & NULLS != 0;
    let bit = |b: usize| t[5 + b / 8] & (1 << (b % 8)) != 0;
    // the stored values as one index tuple without nulls
    let hoff = (info & OFFSET_MASK) as usize;
    let mut it = vec![0u8; 8];
    it.extend_from_slice(&t[hoff..]);
    let atts: Vec<Attribute> = (stored.iter().enumerate())
        .filter(|(k, _)| !(nulls && bit(*k)))
        .flat_map(|(_, s)| s.iter().cloned())
        .collect();
    let mut vals = index_deform(st, r, &it, &atts)?.into_iter();
    let mut out = Vec::new();
    for (k, sts) in stored.iter().enumerate() {
        let mut col = BrinCol {
            allnulls: true,
            hasnulls: false,
            values: Vec::new(),
        };
        if !(nulls && bit(k)) {
            col.allnulls = false;
            col.hasnulls = nulls && bit(natts + k);
            for _ in sts {
                col.values.push(vals.next().flatten().ok_or_else(|| {
                    error!(sqlstate::INDEX_CORRUPTED, "corrupted BRIN index tuple")
                })?);
            }
        }
        out.push(col);
    }
    Ok(out)
}

fn brin_page_items(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    su(cx, "raw page")?;
    // the 1.12 result has the "empty" column
    if cx.result_columns()?.len() < 8 {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "function has wrong number of declared columns"
        )
        .hint(
            "To resolve the problem, update the \"pageinspect\" extension to the latest version.",
            vec![],
        ));
    }
    let (st, r) = open(cx, arg(a, 1).as_oid())?;
    must_be(&r, BRIN_AM_OID, "BRIN")?;
    let stored = st.brin_stored(&r)?;
    let p = raw(arg(a, 0))?;
    verify_brin_page(p, BRIN_PAGETYPE_REGULAR, "regular")?;
    if is_new(p) {
        return rows(vec![]);
    }
    let mut out = Vec::new();
    for off in 1..=max_off(p) {
        if item_id(p, off).flags == LP_UNUSED {
            let mut row: Row = vec![None; 8];
            row[0] = i32d(off as i64);
            out.push(row);
            continue;
        }
        let t = item(p, off)?;
        let blkno = u32_at(t, 0);
        let (placeholder, empty) = (t[4] & 0x40 != 0, t[4] & 0x20 != 0);
        for (att, col) in brin_deform(st, &r, &stored, t)?.iter().enumerate() {
            let value = if col.allnulls {
                None
            } else {
                let mut vs = Vec::new();
                for (i, v) in col.values.iter().enumerate() {
                    vs.push(cx.type_output(stored[att][i].typid, v)?);
                }
                txt(format!("{{{}}}", vs.join(" .. ")))
            };
            out.push(vec![
                i32d(off as i64),
                i64d(blkno as i64),
                i32d(att as i64 + 1),
                boold(col.allnulls),
                boold(col.hasnulls),
                boold(placeholder),
                boold(empty),
                value,
            ]);
        }
    }
    rows(out)
}
