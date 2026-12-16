//! Standard page layout: header and line pointers (src/include/storage/
//! bufpage.h, itemid.h), page checksums (src/include/storage/
//! checksum_impl.h), and the sanity check of src/backend/storage/page/
//! bufpage.c `PageIsVerified`.

use crate::{BLCKSZ, u16_at, u32_at};
use errors::{PgError, report, sqlstate};

/// `SizeOfPageHeaderData`.
pub const HEADER_SIZE: usize = 24;
pub const PG_PAGE_LAYOUT_VERSION: u16 = 4;
/// `PD_VALID_FLAG_BITS`: `PD_HAS_FREE_LINES | PD_PAGE_FULL | PD_ALL_VISIBLE`.
pub const PD_VALID_FLAG_BITS: u16 = 0x0007;
pub const PD_HAS_FREE_LINES: u16 = 0x0001;
pub const PD_PAGE_FULL: u16 = 0x0002;
pub const PD_ALL_VISIBLE: u16 = 0x0004;
/// `MaxHeapTuplesPerPage`.
pub const MAX_HEAP_TUPLES_PER_PAGE: u16 = ((BLCKSZ - HEADER_SIZE) / (24 + 4)) as u16;
/// `MaxHeapTupleSize`.
pub const MAX_HEAP_TUPLE_SIZE: usize = BLCKSZ - (HEADER_SIZE + 4).next_multiple_of(8);

/// `PageHeaderData`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageHeader {
    /// `pd_lsn`, stored as two native-endian u32 halves (xlogid, xrecoff).
    pub lsn: u64,
    pub checksum: u16,
    pub flags: u16,
    pub lower: u16,
    pub upper: u16,
    pub special: u16,
    pub pagesize_version: u16,
    pub prune_xid: u32,
}

/// Parse the header; `page` must be `BLCKSZ` bytes.
pub fn header(page: &[u8]) -> PageHeader {
    PageHeader {
        lsn: (u32_at(page, 0) as u64) << 32 | u32_at(page, 4) as u64,
        checksum: u16_at(page, 8),
        flags: u16_at(page, 10),
        lower: u16_at(page, 12),
        upper: u16_at(page, 14),
        special: u16_at(page, 16),
        pagesize_version: u16_at(page, 18),
        prune_xid: u32_at(page, 20),
    }
}

/// `lp_flags` values.
pub const LP_UNUSED: u8 = 0;
pub const LP_NORMAL: u8 = 1;
pub const LP_REDIRECT: u8 = 2;
pub const LP_DEAD: u8 = 3;

/// `ItemIdData`: a 32-bit bitfield `lp_off:15, lp_flags:2, lp_len:15`,
/// low bits first on little-endian.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemId {
    pub off: u16,
    pub flags: u8,
    pub len: u16,
}

/// Number of line pointers (`PageGetMaxOffsetNumber`).
pub fn max_offset(page: &[u8]) -> u16 {
    let lower = u16_at(page, 12) as usize;
    if lower <= HEADER_SIZE {
        0
    } else {
        ((lower - HEADER_SIZE) / 4) as u16
    }
}

/// Line pointer `n` (1-based `OffsetNumber`), `1 <= n <= max_offset`.
pub fn item_id(page: &[u8], n: u16) -> ItemId {
    let w = u32_at(page, HEADER_SIZE + (n as usize - 1) * 4);
    ItemId {
        off: (w & 0x7FFF) as u16,
        flags: ((w >> 15) & 3) as u8,
        len: (w >> 17) as u16,
    }
}

fn put16(page: &mut [u8], off: usize, v: u16) {
    page[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

/// `PageInit`: an empty page with `special` bytes of special space.
pub fn init(page: &mut [u8], special: usize) {
    page[..BLCKSZ].fill(0);
    put16(page, 12, HEADER_SIZE as u16);
    put16(page, 14, (BLCKSZ - special) as u16);
    put16(page, 16, (BLCKSZ - special) as u16);
    put16(page, 18, BLCKSZ as u16 | PG_PAGE_LAYOUT_VERSION);
}

pub fn set_flags(page: &mut [u8], flags: u16) {
    put16(page, 10, flags);
}

pub fn set_lower(page: &mut [u8], lower: u16) {
    put16(page, 12, lower);
}

/// Store the checksum of the page as block `blkno` (done right before the
/// page is written, like bufmgr.c `PageSetChecksumCopy`).
pub fn set_checksum(page: &mut [u8], blkno: u32) {
    let c = checksum(page, blkno);
    put16(page, 8, c);
}

/// `PageSetPrunable`: remember the oldest xid that may leave dead tuples.
pub fn set_prunable(page: &mut [u8], xid: u32) {
    let old = u32_at(page, 20);
    if old == 0 || crate::xact::xid_precedes(xid, old) {
        page[20..24].copy_from_slice(&xid.to_le_bytes());
    }
}

pub fn set_item_id(page: &mut [u8], n: u16, id: ItemId) {
    let w = id.off as u32 & 0x7FFF | (id.flags as u32 & 3) << 15 | (id.len as u32) << 17;
    let at = HEADER_SIZE + (n as usize - 1) * 4;
    page[at..at + 4].copy_from_slice(&w.to_le_bytes());
}

/// `PageGetHeapFreeSpace`: room for one more heap tuple, line pointer
/// already deducted.
pub fn heap_free_space(page: &[u8]) -> usize {
    let h = header(page);
    let space = (h.upper as usize).saturating_sub(h.lower as usize + 4);
    if space == 0 || max_offset(page) < MAX_HEAP_TUPLES_PER_PAGE {
        return space;
    }
    let reusable = h.flags & PD_HAS_FREE_LINES != 0
        && (1..=max_offset(page))
            .any(|n| item_id(page, n).flags == LP_UNUSED && item_id(page, n).len == 0);
    if reusable { space } else { 0 }
}

/// `PageAddItemExtended(page, item, size, InvalidOffsetNumber, PAI_IS_HEAP)`:
/// put a heap tuple in the first unused line pointer (or a new one) and
/// return its offset number, or `None` if it doesn't fit.
pub fn add_heap_item(page: &mut [u8], item: &[u8]) -> Option<u16> {
    let h = header(page);
    assert!(
        h.lower as usize >= HEADER_SIZE
            && h.lower <= h.upper
            && h.upper <= h.special
            && h.special as usize <= BLCKSZ,
        "corrupted page pointers: lower = {}, upper = {}, special = {}",
        h.lower,
        h.upper,
        h.special
    );
    let limit = max_offset(page) + 1;
    let mut off = limit;
    if h.flags & PD_HAS_FREE_LINES != 0 {
        off = (1..limit)
            .find(|&n| {
                let id = item_id(page, n);
                id.flags == LP_UNUSED && id.len == 0
            })
            .unwrap_or(limit);
        if off == limit {
            set_flags(page, h.flags & !PD_HAS_FREE_LINES); // the hint was wrong
        }
    }
    if off > MAX_HEAP_TUPLES_PER_PAGE {
        return None;
    }
    let lower = if off == limit { h.lower + 4 } else { h.lower };
    let upper = (h.upper as usize).checked_sub(item.len().next_multiple_of(8))?;
    if (lower as usize) > upper {
        return None;
    }
    set_item_id(
        page,
        off,
        ItemId {
            off: upper as u16,
            flags: LP_NORMAL,
            len: item.len() as u16,
        },
    );
    page[upper..upper + item.len()].copy_from_slice(item);
    put16(page, 12, lower);
    put16(page, 14, upper as u16);
    Some(off)
}

/// `ItemIdSetRedirect` / `ItemIdSetDead` / `ItemIdSetUnused`: line
/// pointer `n` without storage.
pub fn set_line_pointer(page: &mut [u8], n: u16, flags: u8, redirect: u16) {
    set_item_id(
        page,
        n,
        ItemId {
            off: redirect,
            flags,
            len: 0,
        },
    );
}

fn set_free_lines_hint(page: &mut [u8], on: bool) {
    let f = header(page).flags & !PD_HAS_FREE_LINES;
    set_flags(page, if on { f | PD_HAS_FREE_LINES } else { f });
}

/// `PageRepairFragmentation`: tuples packed against `pd_special` in line
/// pointer order (`compactify_tuples`), unused line pointers at the end
/// dropped, the free-lines hint set.
pub fn repair_fragmentation(page: &mut [u8]) {
    let h = header(page);
    let old = page.to_vec();
    let nline = max_offset(page);
    let mut upper = h.special as usize;
    let (mut nunused, mut finalused) = (0, 0);
    for n in 1..=nline {
        let mut id = item_id(page, n);
        if id.flags == LP_UNUSED {
            set_item_id(
                page,
                n,
                ItemId {
                    off: 0,
                    flags: LP_UNUSED,
                    len: 0,
                },
            );
            nunused += 1;
            continue;
        }
        finalused = n;
        if id.len > 0 {
            let len = (id.len as usize).next_multiple_of(8);
            upper -= len;
            page[upper..upper + len].copy_from_slice(&old[id.off as usize..id.off as usize + len]);
            id.off = upper as u16;
            set_item_id(page, n, id);
        }
    }
    put16(page, 14, upper as u16);
    if finalused != nline {
        nunused -= nline - finalused;
        put16(page, 12, h.lower - 4 * (nline - finalused));
    }
    set_free_lines_hint(page, nunused > 0);
}

/// `PageTruncateLinePointerArray`: unused line pointers at the end go
/// (one always stays).
pub fn truncate_line_pointers(page: &mut [u8]) {
    let nline = max_offset(page);
    let mut end = nline;
    while end > 1 && item_id(page, end).flags == LP_UNUSED {
        end -= 1;
    }
    let hint = (1..=end).any(|n| item_id(page, n).flags == LP_UNUSED);
    put16(page, 12, header(page).lower - 4 * (nline - end));
    set_free_lines_hint(page, hint);
}

/// `PageAddItem(page, item, size, off, true, true)` (replay): a heap tuple
/// at line pointer `off`, an unused one or the next new one.
pub fn add_heap_item_at(page: &mut [u8], item: &[u8], off: u16) -> bool {
    let h = header(page);
    let limit = max_offset(page) + 1;
    if off == 0 || off > limit || off > MAX_HEAP_TUPLES_PER_PAGE {
        return false;
    }
    if off < limit {
        let id = item_id(page, off);
        if id.flags != LP_UNUSED || id.len != 0 {
            return false; // "will not overwrite a used ItemId"
        }
    }
    let lower = if off == limit { h.lower + 4 } else { h.lower };
    let Some(upper) = (h.upper as usize).checked_sub(item.len().next_multiple_of(8)) else {
        return false;
    };
    if lower as usize > upper {
        return false;
    }
    set_item_id(
        page,
        off,
        ItemId {
            off: upper as u16,
            flags: LP_NORMAL,
            len: item.len() as u16,
        },
    );
    page[upper..upper + item.len()].copy_from_slice(item);
    put16(page, 12, lower);
    put16(page, 14, upper as u16);
    true
}

/// `PageIsNew`: never initialized (all zeros, or extended but not written).
pub fn is_new(page: &[u8]) -> bool {
    u16_at(page, 14) == 0
}

const N_SUMS: usize = 32;
const FNV_PRIME: u32 = 16777619;
const CHECKSUM_BASE_OFFSETS: [u32; N_SUMS] = [
    0x5B1F36E9, 0xB8525960, 0x02AB50AA, 0x1DE66D2A, 0x79FF467A, 0x9BB9F8A3, 0x217E7CD2, 0x83E13D2C,
    0xF8D4474F, 0xE39EB970, 0x42C6AE16, 0x993216FA, 0x7B093B5D, 0x98DAFF3C, 0xF718902A, 0x0B1C9CDB,
    0xE58F764B, 0x187636BC, 0x5D7B3BB1, 0xE73DE7DE, 0x92BEC979, 0xCCA6C0B2, 0x304A0979, 0x85AA43D4,
    0x783125BB, 0x6CA8EAA2, 0xE407EAC6, 0x4B5CFC3E, 0x9FBF8C76, 0x15CA20BE, 0xF2CA9FD3, 0x959BD756,
];

fn checksum_comp(sum: &mut u32, value: u32) {
    let tmp = *sum ^ value;
    *sum = tmp.wrapping_mul(FNV_PRIME) ^ (tmp >> 17);
}

/// [`checksum`]'s main loop, out of line so it vectorizes (its sums
/// kept in vector registers, not one scalar per lane).
#[inline(never)]
fn checksum_rows(sums: &mut [u32; N_SUMS], rows: &[[[u8; 4]; N_SUMS]]) {
    for r in rows {
        for (s, w) in sums.iter_mut().zip(r) {
            checksum_comp(s, u32::from_le_bytes(*w));
        }
    }
}

/// `pg_checksum_page`: the FNV-1a variant over 32 parallel lanes, with
/// `pd_checksum` treated as zero and the block number mixed in.
// matches src/include/storage/checksum_impl.h pg_checksum_block (row by
// row of N_SUMS words, the form that auto-vectorizes)
pub fn checksum(page: &[u8], blkno: u32) -> u16 {
    let mut sums = CHECKSUM_BASE_OFFSETS;
    let rows = page[..BLCKSZ].as_chunks::<4>().0.as_chunks::<N_SUMS>().0;
    let mut first = rows[0];
    first[2][..2].fill(0); // pd_checksum, the low half of word 2
    checksum_rows(&mut sums, &[first]);
    checksum_rows(&mut sums, &rows[1..]);
    for _ in 0..2 {
        for s in &mut sums {
            checksum_comp(s, 0);
        }
    }
    let c = sums.iter().fold(0, |a, s| a ^ s) ^ blkno;
    ((c % 65535) + 1) as u16
}

/// `PageIsVerified`'s check that the header looks sane enough to allow
/// the page into the buffer pool.
pub fn header_sane(page: &[u8]) -> bool {
    let h = header(page);
    h.flags & !PD_VALID_FLAG_BITS == 0
        && h.lower <= h.upper
        && h.upper <= h.special
        && h.special as usize <= BLCKSZ
        && h.special.is_multiple_of(8)
}

/// `PageIsVerified` (with `PIV_LOG_LOG`): `Ok` for a sane page or an
/// all-zero one. `Err(Some(log message))` on a checksum failure, `Err(None)` for
/// a bad header; the caller then reports `invalid page in block ...`.
pub fn verify(page: &[u8], blkno: u32, checksums: bool) -> Result<(), Option<PgError>> {
    let h = header(page);
    let mut failed = None;
    if !is_new(page) {
        if checksums {
            let c = checksum(page, blkno);
            if c != h.checksum {
                failed = Some(c);
            }
        }
        if header_sane(page) && failed.is_none() {
            return Ok(());
        }
    }
    if page[..BLCKSZ].iter().all(|&b| b == 0) {
        return Ok(());
    }
    Err(failed.map(|c| {
        report!(
            Log,
            sqlstate::DATA_CORRUPTED,
            "page verification failed, calculated checksum %u but expected %u",
            c,
            h.checksum
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The row-wise checksum equals the word-by-word definition.
    #[test]
    fn checksum_matches_scalar() {
        let mut p = vec![0u8; BLCKSZ];
        let mut x = 0x1234_5678u32;
        for b in &mut p {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *b = x as u8;
        }
        let mut sums = CHECKSUM_BASE_OFFSETS;
        for (k, w) in p.as_chunks::<4>().0.iter().enumerate() {
            let v = u32::from_le_bytes(*w) & if k == 2 { 0xFFFF_0000 } else { !0 };
            checksum_comp(&mut sums[k % N_SUMS], v);
        }
        for _ in 0..2 {
            sums.iter_mut().for_each(|s| checksum_comp(s, 0));
        }
        let c = sums.iter().fold(0, |a, s| a ^ s) ^ 77;
        assert_eq!(checksum(&p, 77), ((c % 65535) + 1) as u16);
    }

    #[test]
    fn add_items_until_full() {
        let mut p = vec![0u8; BLCKSZ];
        init(&mut p, 0);
        assert_eq!(header(&p).pagesize_version, 0x2004);
        assert_eq!(heap_free_space(&p), BLCKSZ - HEADER_SIZE - 4);
        assert_eq!(add_heap_item(&mut p, &[7; 30]), Some(1));
        let id = item_id(&p, 1);
        assert_eq!(
            (id.off, id.flags, id.len),
            (BLCKSZ as u16 - 32, LP_NORMAL, 30)
        );
        assert_eq!(&p[id.off as usize..id.off as usize + 30], &[7; 30]);
        let mut n = 1;
        while add_heap_item(&mut p, &[1; 24]).is_some() {
            n += 1;
        }
        assert_eq!(n, MAX_HEAP_TUPLES_PER_PAGE); // 291 minimal tuples fit
        assert_eq!(heap_free_space(&p), 0);
        assert!(verify(&p, 0, false).is_ok());
        set_checksum(&mut p, 3);
        assert!(verify(&p, 3, true).is_ok());
        assert!(verify(&p, 4, true).is_err());
    }
}
