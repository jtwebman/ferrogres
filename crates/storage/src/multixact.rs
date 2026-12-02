//! MultiXact replay (src/backend/access/transam/multixact.c
//! `multixact_redo`, `RecordNewMultiXact`): the `pg_multixact/offsets`
//! (8-byte offsets, `%04X` segments) and `pg_multixact/members` (groups
//! of 4 flag bytes + 4 xids, `%015X` segments) SLRUs, and the
//! next-multi/offset counters the end-of-recovery checkpoint carries.
//!
//! ponytail: replay only; we never create multixacts ourselves, and
//! truncation records move the oldest-multi horizon without removing
//! old segment files (stock removes them at its next checkpoint).

use crate::xlogreader::Rec;
use crate::{BLCKSZ, Smgr, u32_at, u64_at};
use errors::Result;
use std::collections::HashMap;

const SLRU_PAGES_PER_SEGMENT: u64 = 32;
const OFFSETS_PER_PAGE: u64 = BLCKSZ as u64 / 8;
const GROUP_SIZE: u64 = 4 * 4 + 4;
const MEMBERS_PER_PAGE: u64 = BLCKSZ as u64 / GROUP_SIZE * 4;

/// The counters `pg_control`'s checkpoint keeps (`nextMulti`,
/// `nextMultiOffset`, `oldestMulti`, `oldestMultiDB`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counters {
    pub next: u32,
    pub next_offset: u64,
    pub oldest: u32,
    pub oldest_db: u32,
}

/// Replayed SLRU pages, by file and offset; written at the end.
#[derive(Default)]
pub struct Pages(HashMap<(String, u64), Box<[u8; BLCKSZ]>>);

fn offsets_page(pageno: u64) -> (String, u64) {
    let seg = pageno / SLRU_PAGES_PER_SEGMENT;
    let off = pageno % SLRU_PAGES_PER_SEGMENT * BLCKSZ as u64;
    (format!("pg_multixact/offsets/{seg:04X}"), off)
}

fn members_page(pageno: u64) -> (String, u64) {
    let seg = pageno / SLRU_PAGES_PER_SEGMENT;
    let off = pageno % SLRU_PAGES_PER_SEGMENT * BLCKSZ as u64;
    (format!("pg_multixact/members/{seg:015X}"), off)
}

/// `MultiXactIdPrecedes`.
fn precedes(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

/// `NextMultiXactId`: 0 is invalid.
fn next_multi(m: u32) -> u32 {
    if m == u32::MAX { 1 } else { m + 1 }
}

impl Pages {
    /// `SimpleLruReadPage` in recovery: a missing file or page reads as zeros.
    fn page(&mut self, smgr: &Smgr, at: (String, u64)) -> &mut [u8; BLCKSZ] {
        self.0.entry(at).or_insert_with_key(|(path, off)| {
            let mut p = Box::new([0u8; BLCKSZ]);
            if smgr.read_at(path, *off, &mut p[..]).unwrap_or(0) != BLCKSZ {
                p.fill(0);
            }
            p
        })
    }

    /// `SimpleLruZeroAndWritePage`.
    fn zero(&mut self, at: (String, u64)) {
        self.0.insert(at, Box::new([0; BLCKSZ]));
    }

    /// Write and fsync every replayed page.
    pub fn flush(&mut self, smgr: &Smgr) -> Result<()> {
        let mut pages: Vec<_> = std::mem::take(&mut self.0).into_iter().collect();
        pages.sort_by(|a, b| a.0.cmp(&b.0));
        for ((path, off), p) in &pages {
            smgr.write_at(path, *off, &p[..])?;
        }
        pages.dedup_by(|a, b| a.0.0 == b.0.0);
        for ((path, _), _) in &pages {
            smgr.sync(path)?;
        }
        Ok(())
    }

    /// `RecordNewMultiXact`.
    fn record(&mut self, smgr: &Smgr, multi: u32, offset: u64, members: &[(u32, u32)]) {
        let set = |p: &mut [u8; BLCKSZ], entry: u64, v: u64| {
            let at = entry as usize * 8;
            p[at..at + 8].copy_from_slice(&v.to_le_bytes());
        };
        let m = multi as u64;
        set(
            self.page(smgr, offsets_page(m / OFFSETS_PER_PAGE)),
            m % OFFSETS_PER_PAGE,
            offset,
        );
        let next = next_multi(multi) as u64;
        let mut next_offset = offset + members.len() as u64;
        if next_offset == 0 {
            next_offset = 1;
        }
        let p = self.page(smgr, offsets_page(next / OFFSETS_PER_PAGE));
        set(p, next % OFFSETS_PER_PAGE, next_offset);
        for (i, &(xid, status)) in members.iter().enumerate() {
            let o = offset + i as u64;
            let in_group = (o % 4) as usize;
            let flags = (o / 4 % (BLCKSZ as u64 / GROUP_SIZE) * GROUP_SIZE) as usize;
            let p = self.page(smgr, members_page(o / MEMBERS_PER_PAGE));
            let at = flags + 4 + in_group * 4;
            p[at..at + 4].copy_from_slice(&xid.to_le_bytes());
            let mut f = u32_at(&p[..], flags);
            f &= !(0xFF << (in_group * 8));
            f |= status << (in_group * 8);
            p[flags..flags + 4].copy_from_slice(&f.to_le_bytes());
        }
    }
}

impl Counters {
    /// `MultiXactAdvanceNextMXact`.
    pub fn advance(&mut self, next: u32, next_offset: u64) {
        if precedes(self.next, next) {
            self.next = next;
        }
        if self.next_offset < next_offset {
            self.next_offset = next_offset;
        }
    }
}

/// `multixact_redo`; `false` for an unknown record. `max_xid` is raised
/// to the members' xids.
pub fn redo(
    smgr: &Smgr,
    pages: &mut Pages,
    c: &mut Counters,
    r: &Rec,
    max_xid: &mut dyn FnMut(u32),
) -> Result<bool> {
    let m = &r.main;
    match r.op() {
        // XLOG_MULTIXACT_ZERO_OFF_PAGE / ZERO_MEM_PAGE {pageno int64}
        0x00 => pages.zero(offsets_page(u64_at(m, 0))),
        0x10 => pages.zero(members_page(u64_at(m, 0))),
        0x20 => {
            // xl_multixact_create {mid, moff (8-aligned), nmembers, members[]}
            let (mid, moff, n) = (u32_at(m, 0), u64_at(m, 8), u32_at(m, 16) as usize);
            let members: Vec<(u32, u32)> = (0..n)
                .map(|i| (u32_at(m, 20 + 8 * i), u32_at(m, 24 + 8 * i)))
                .collect();
            pages.record(smgr, mid, moff, &members);
            c.advance(next_multi(mid), moff + n as u64);
            for &(xid, _) in &members {
                max_xid(xid);
            }
        }
        0x30 => {
            // xl_multixact_truncate {oldestMultiDB, oldestMulti, ...}
            // (SetMultiXactIdLimit)
            c.oldest_db = u32_at(m, 0);
            c.oldest = u32_at(m, 4);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        // 1024 offsets per page; 409 groups of 4 members per page.
        assert_eq!(offsets_page(33), ("pg_multixact/offsets/0001".into(), 8192));
        assert_eq!(MEMBERS_PER_PAGE, 1636);
        assert_eq!(members_page(32).0, "pg_multixact/members/000000000000001");
        let dir = std::env::temp_dir().join(format!("mxact-test-{}", std::process::id()));
        let smgr = Smgr::new(&dir);
        let mut p = Pages::default();
        p.record(&smgr, 1, 1, &[(700, 0), (701, 1)]);
        let off = p.page(&smgr, offsets_page(0));
        assert_eq!((u64_at(&off[..], 8), u64_at(&off[..], 16)), (1, 3));
        let mem = p.page(&smgr, members_page(0));
        // offsets 1 and 2: group 0, members 1 and 2
        assert_eq!((u32_at(&mem[..], 8), u32_at(&mem[..], 12)), (700, 701));
        assert_eq!(u32_at(&mem[..], 0), 1 << 16);
    }
}
