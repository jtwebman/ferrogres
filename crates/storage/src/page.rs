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
pub const PD_ALL_VISIBLE: u16 = 0x0004;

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

/// `pg_checksum_page`: the FNV-1a variant over 32 parallel lanes, with
/// `pd_checksum` treated as zero and the block number mixed in.
pub fn checksum(page: &[u8], blkno: u32) -> u16 {
    // ponytail: scalar loop; upstream relies on auto-vectorization here. Check with pgbench in phase 5.
    let mut sums = CHECKSUM_BASE_OFFSETS;
    // Word k goes to lane k % N_SUMS (upstream's data[i][j] view of the page).
    for (k, w) in page[..BLCKSZ].as_chunks::<4>().0.iter().enumerate() {
        let mut v = u32::from_le_bytes(*w);
        if k == 2 {
            v &= 0xFFFF_0000; // pd_checksum is the low half of word 2
        }
        checksum_comp(&mut sums[k % N_SUMS], v);
    }
    for _ in 0..2 {
        for s in &mut sums {
            checksum_comp(s, 0);
        }
    }
    let c = sums.iter().fold(0, |a, s| a ^ s) ^ blkno;
    ((c % 65535) + 1) as u16
}

/// `PageIsVerified` (with `PIV_LOG_WARNING`): `Ok` for a sane page or an
/// all-zero one. `Err(Some(warning))` on a checksum failure, `Err(None)` for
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
        let sane = h.flags & !PD_VALID_FLAG_BITS == 0
            && h.lower <= h.upper
            && h.upper <= h.special
            && h.special as usize <= BLCKSZ
            && h.special.is_multiple_of(8);
        if sane && failed.is_none() {
            return Ok(());
        }
    }
    if page[..BLCKSZ].iter().all(|&b| b == 0) {
        return Ok(());
    }
    Err(failed.map(|c| {
        report!(
            Warning,
            sqlstate::DATA_CORRUPTED,
            "page verification failed, calculated checksum %u but expected %u",
            c,
            h.checksum
        )
    }))
}
