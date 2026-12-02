//! Compressed posting lists (src/backend/access/gin/ginpostinglist.c):
//! `GinPostingList` = the first TID unpacked (6 bytes), `nbytes` (u16),
//! then varbyte-encoded deltas of the TIDs as 43-bit integers
//! (block << 11 | offset), padded to an even length.

use super::Tid;
use crate::nbtree::{read_tid, write_tid};
use crate::u16_at;

const MAX_HEAP_TUPLES_PER_PAGE_BITS: u32 = 11;
const MAX_BYTES_PER_INTEGER: usize = 7;
/// `offsetof(GinPostingList, bytes)`.
pub const HEADER: usize = 8;

fn to_u64((blk, off): Tid) -> u64 {
    (blk as u64) << MAX_HEAP_TUPLES_PER_PAGE_BITS | off as u64
}

fn from_u64(v: u64) -> Tid {
    (
        (v >> MAX_HEAP_TUPLES_PER_PAGE_BITS) as u32,
        (v & ((1 << MAX_HEAP_TUPLES_PER_PAGE_BITS) - 1)) as u16,
    )
}

fn encode_varbyte(mut v: u64, out: &mut Vec<u8>) {
    while v > 0x7F {
        out.push((v & 0x7F) as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// `SizeOfGinPostingList` of the segment at the start of `seg`.
pub fn seg_size(seg: &[u8]) -> usize {
    HEADER + (u16_at(seg, 6) as usize).next_multiple_of(2)
}

/// The first TID of a segment.
pub fn seg_first(seg: &[u8]) -> Tid {
    read_tid(seg, 0)
}

/// `ginCompressPostingList`: as many of `items` (sorted, distinct) as fit
/// in `maxsize` bytes; returns the segment and how many it holds.
pub fn compress(items: &[Tid], maxsize: usize) -> (Vec<u8>, usize) {
    let maxsize = maxsize & !1;
    let maxbytes = maxsize - HEADER;
    let mut out = vec![0u8; HEADER];
    write_tid(&mut out, 0, items[0]);
    let mut prev = to_u64(items[0]);
    let mut n = 1;
    let mut buf = Vec::with_capacity(MAX_BYTES_PER_INTEGER);
    while n < items.len() {
        let v = to_u64(items[n]);
        buf.clear();
        encode_varbyte(v - prev, &mut buf);
        if out.len() - HEADER + buf.len() > maxbytes {
            break;
        }
        out.extend_from_slice(&buf);
        prev = v;
        n += 1;
    }
    let nbytes = out.len() - HEADER;
    out[6..8].copy_from_slice(&(nbytes as u16).to_le_bytes());
    if !nbytes.is_multiple_of(2) {
        out.push(0);
    }
    (out, n)
}

/// `ginPostingListDecodeAllSegments`: the TIDs of the segments in `b`.
pub fn decode_all(mut b: &[u8]) -> Vec<Tid> {
    let mut out = Vec::new();
    while b.len() >= HEADER {
        let first = read_tid(b, 0);
        out.push(first);
        let mut v = to_u64(first);
        let nbytes = u16_at(b, 6) as usize;
        let data = &b[HEADER..(HEADER + nbytes).min(b.len())];
        let mut i = 0;
        while i < data.len() {
            let mut d = 0u64;
            let mut shift = 0;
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
            out.push(from_u64(v));
        }
        let size = seg_size(b);
        if size > b.len() {
            break;
        }
        b = &b[size..];
    }
    out
}

/// `ginMergeItemPointers`: the sorted union (one copy of equal TIDs).
pub fn merge(a: &[Tid], b: &[Tid]) -> Vec<Tid> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => {
                out.push(a[i]);
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                out.push(b[j]);
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out.extend_from_slice(&a[i..]);
    out.extend_from_slice(&b[j..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let items: Vec<Tid> = (0..2000u32)
            .map(|i| (i * 37 + (i % 7) * 100_000, (i % 200 + 1) as u16))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let (seg, n) = compress(&items, 384);
        assert!(seg.len() <= 384 && n < items.len());
        assert_eq!(seg_size(&seg), seg.len());
        assert_eq!(decode_all(&seg), items[..n]);
        let (seg, n) = compress(&items, 1 << 20);
        assert_eq!(n, items.len());
        assert_eq!(decode_all(&seg), items);
        assert_eq!(
            merge(&[(1, 1), (2, 2)], &[(1, 1), (1, 5)]),
            vec![(1, 1), (1, 5), (2, 2)]
        );
    }
}
