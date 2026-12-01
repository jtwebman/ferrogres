//! `pg_xact` (commit log) lookups: 2 status bits per xid, 4 xids per byte,
//! `BLCKSZ` bytes per page, 32 pages per segment file named `%04X`.
//! Matches src/backend/access/transam/clog.c and slru.c `SlruFileName`.

use crate::{BLCKSZ, Smgr, TransactionId, smgr::file_error};
use errors::{Result, args, error, sqlstate};

pub const SLRU_PAGES_PER_SEGMENT: u32 = 32;
const XACTS_PER_BYTE: u32 = 4;
const XACTS_PER_PAGE: u32 = BLCKSZ as u32 * XACTS_PER_BYTE;

/// Special xids (src/include/access/transam.h).
pub const INVALID_XID: TransactionId = 0;
pub const BOOTSTRAP_XID: TransactionId = 1;
pub const FROZEN_XID: TransactionId = 2;
pub const FIRST_NORMAL_XID: TransactionId = 3;

/// `XidStatus` (src/include/access/clog.h).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XidStatus {
    InProgress,
    Committed,
    Aborted,
    SubCommitted,
}

/// Where an xid's status bits live: (segment file, byte offset, bit shift).
fn locate(xid: TransactionId) -> (String, u64, u64, u32) {
    let pageno = xid / XACTS_PER_PAGE;
    let segno = pageno / SLRU_PAGES_PER_SEGMENT;
    let page_off = (pageno % SLRU_PAGES_PER_SEGMENT) as u64 * BLCKSZ as u64;
    let byte = ((xid % XACTS_PER_PAGE) / XACTS_PER_BYTE) as u64;
    let shift = (xid % XACTS_PER_BYTE) * 2;
    (format!("pg_xact/{segno:04X}"), page_off, byte, shift)
}

/// `TransactionIdGetStatus` for a normal xid, read from disk each call.
pub fn status(smgr: &Smgr, xid: TransactionId) -> Result<XidStatus> {
    // ponytail: one 8 KB read per lookup, no SLRU buffers; hint bits make this rare on catalogs. Add an SLRU cache with the writer (P1-9).
    let (path, page_off, byte, shift) = locate(xid);
    let detail = |e: errors::PgError| {
        e.detail(
            "Could not access commit status of transaction %u.",
            args![xid],
        )
    };
    let mut page = vec![0u8; BLCKSZ];
    let n = smgr.read_at(&path, page_off, &mut page).map_err(|e| {
        let (code, m) = file_error(&e);
        use std::io::ErrorKind::{NotFound, PermissionDenied};
        detail(if matches!(e.kind(), NotFound | PermissionDenied) {
            error!(code, "could not open file \"%s\": %m", &path, m)
        } else {
            error!(
                code,
                "could not read from file \"%s\" at offset %d: %m", &path, page_off, m
            )
        })
    })?;
    if n != BLCKSZ {
        return Err(detail(error!(
            sqlstate::INTERNAL_ERROR,
            "could not read from file \"%s\" at offset %d: read too few bytes", path, page_off
        )));
    }
    Ok(match (page[byte as usize] >> shift) & 3 {
        0 => XidStatus::InProgress,
        1 => XidStatus::Committed,
        2 => XidStatus::Aborted,
        _ => XidStatus::SubCommitted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_math() {
        assert_eq!(locate(3), ("pg_xact/0000".into(), 0, 0, 6));
        assert_eq!(locate(32768), ("pg_xact/0000".into(), 8192, 0, 0));
        // xid 1048576 = page 32 = first page of segment 1.
        assert_eq!(locate(1048576 + 9), ("pg_xact/0001".into(), 0, 2, 2));
        assert_eq!(locate(u32::MAX).0, "pg_xact/0FFF");
    }
}
