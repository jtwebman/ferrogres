//! Generic WAL records (src/backend/access/transam/generic_xlog.c): page
//! changes of an extension's access method logged as byte deltas (or
//! whole images), replayed without the access method's code. The record
//! format is stock's, so either server replays the other's.

use crate::bufmgr::Pool;
use crate::xlog::{self, Record};
use crate::xlogreader::Rec;
use crate::xlogrecovery::Redo;
use crate::{BLCKSZ, Cluster, Fork, RelFileLocator, Result};
use errors::{error, sqlstate};

/// `RM_GENERIC_ID`.
pub const RM_GENERIC_ID: u8 = 20;

/// `FRAGMENT_HEADER_SIZE`: offset and length, two bytes each.
const FRAGMENT_HEADER_SIZE: usize = 4;
const MATCH_THRESHOLD: usize = FRAGMENT_HEADER_SIZE;

fn lower_upper(p: &[u8]) -> (usize, usize) {
    let lower = (u16::from_le_bytes([p[12], p[13]]) as usize).min(BLCKSZ);
    let upper = (u16::from_le_bytes([p[14], p[15]]) as usize).clamp(lower, BLCKSZ);
    (lower, upper)
}

fn write_fragment(delta: &mut Vec<u8>, off: usize, data: &[u8]) {
    delta.extend_from_slice(&(off as u16).to_le_bytes());
    delta.extend_from_slice(&(data.len() as u16).to_le_bytes());
    delta.extend_from_slice(data);
}

// matches generic_xlog.c computeRegionDelta: the fragments turning
// cur[start..end] into target's, cur being valid only in [vstart, vend).
fn region_delta(
    delta: &mut Vec<u8>,
    cur: &[u8],
    target: &[u8],
    (mut start, end): (usize, usize),
    (vstart, vend): (usize, usize),
) {
    let (mut begin, mut fend): (Option<usize>, Option<usize>) = (None, None);
    if vstart > start {
        begin = Some(start);
        start = vstart;
    }
    let loop_end = end.min(vend);
    let mut i = start;
    while i < loop_end {
        if cur[i] != target[i] {
            begin.get_or_insert(i);
            fend = None;
            i += 1;
            while i < loop_end && cur[i] != target[i] {
                i += 1;
            }
            if i >= loop_end {
                break;
            }
        }
        fend = Some(i);
        i += 1;
        while i < loop_end && cur[i] == target[i] {
            i += 1;
        }
        if let (Some(b), Some(e)) = (begin, fend)
            && i - e > MATCH_THRESHOLD
        {
            write_fragment(delta, b, &target[b..e]);
            begin = None;
        }
    }
    if loop_end < end {
        begin.get_or_insert(loop_end);
        fend = Some(end);
    }
    if let Some(b) = begin {
        let e = fend.unwrap_or(end);
        write_fragment(delta, b, &target[b..e]);
    }
}

/// `computeDelta`: the delta turning page `cur` into `target`, the hole
/// between `pd_lower` and `pd_upper` left out.
pub fn compute_delta(cur: &[u8], target: &[u8]) -> Vec<u8> {
    let (tl, tu) = lower_upper(target);
    let (cl, cu) = lower_upper(cur);
    let mut delta = Vec::new();
    region_delta(&mut delta, cur, target, (0, tl), (0, cl));
    region_delta(&mut delta, cur, target, (tu, BLCKSZ), (cu, BLCKSZ));
    delta
}

/// `applyPageRedo`.
fn apply_delta(page: &mut [u8], mut delta: &[u8]) -> Result<()> {
    let bad = || error!(sqlstate::INTERNAL_ERROR, "invalid generic xlog delta");
    while !delta.is_empty() {
        let h = delta.get(..FRAGMENT_HEADER_SIZE).ok_or_else(bad)?;
        let off = u16::from_le_bytes([h[0], h[1]]) as usize;
        let len = u16::from_le_bytes([h[2], h[3]]) as usize;
        let data = (delta.get(FRAGMENT_HEADER_SIZE..FRAGMENT_HEADER_SIZE + len)).ok_or_else(bad)?;
        page.get_mut(off..off + len)
            .ok_or_else(bad)?
            .copy_from_slice(data);
        delta = &delta[FRAGMENT_HEADER_SIZE + len..];
    }
    Ok(())
}

/// Copy `image` over `page` with the hole between its `pd_lower` and
/// `pd_upper` zeroed, as replay will produce it.
fn put_image(page: &mut [u8], image: &[u8]) {
    let (lower, upper) = lower_upper(image);
    page[..lower].copy_from_slice(&image[..lower]);
    page[lower..upper].fill(0);
    page[upper..BLCKSZ].copy_from_slice(&image[upper..BLCKSZ]);
}

/// `GenericXLogFinish`: the new images of blocks of `rel` (fork, block,
/// image, `GENERIC_XLOG_FULL_IMAGE`) go in place under `pool`, logged as
/// one record when the relation needs WAL.
pub fn finish(
    c: &Cluster,
    pool: &mut Pool,
    xid: u32,
    rel: RelFileLocator,
    pages: &[(Fork, u32, &[u8; BLCKSZ], bool)],
) -> Result<()> {
    let logged = pages.iter().all(|p| pool.needs_wal(&c.smgr, rel, p.0));
    let mut rec = Record::new(RM_GENERIC_ID, 0, xid);
    for (i, &(fork, blk, image, full)) in pages.iter().enumerate() {
        let cur = pool.page(&c.smgr, c.checksums(), rel, fork, blk)?;
        if !logged {
            cur.copy_from_slice(image);
            continue;
        }
        let delta = if full {
            Vec::new()
        } else {
            compute_delta(&cur[..], &image[..])
        };
        put_image(&mut cur[..], &image[..]);
        let flags = xlog::REGBUF_STANDARD | if full { xlog::REGBUF_FORCE_IMAGE } else { 0 };
        *rec.block(i as u8, rel, fork, blk, flags) = delta;
    }
    if logged && !pages.is_empty() {
        c.buffers.log(pool, &rec)?;
    }
    Ok(())
}

/// `generic_redo`.
pub(crate) fn generic_redo(redo: &mut Redo, r: &Rec) -> Result<bool> {
    for b in &r.blocks {
        if let Some(p) = redo.page(r, b.id)? {
            apply_delta(&mut p[..], &b.data)?;
            let (lower, upper) = lower_upper(&p[..]);
            p[lower..upper].fill(0);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(lower: u16, upper: u16, fill: u8) -> Vec<u8> {
        let mut p = vec![fill; BLCKSZ];
        p[12..14].copy_from_slice(&lower.to_le_bytes());
        p[14..16].copy_from_slice(&upper.to_le_bytes());
        p
    }

    #[test]
    fn deltas_replay_to_the_target() {
        let cur = page(100, 8000, 0);
        let mut target = page(140, 7990, 0);
        target[30] = 1;
        target[33] = 2; // within MATCH_THRESHOLD: one fragment
        target[120] = 3;
        target[8100] = 4;
        let d = compute_delta(&cur, &target);
        let mut got = cur.clone();
        apply_delta(&mut got, &d).unwrap();
        let (l, u) = lower_upper(&target);
        assert_eq!(got[..l], target[..l]);
        assert_eq!(got[u..], target[u..]);
        // no change: no fragments
        assert!(compute_delta(&target, &target).is_empty());
    }
}
