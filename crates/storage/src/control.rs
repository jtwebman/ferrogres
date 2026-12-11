//! `global/pg_control`: layout of `ControlFileData` and `CheckPoint` in
//! src/include/catalog/pg_control.h (PG_CONTROL_VERSION 1905), checked like
//! src/backend/access/transam/xlog.c `ReadControlFile`.
//!
//! Offsets are for 64-bit little-endian builds (the only kind we support),
//! taken from `offsetof()` against the stock 19.0 headers.

use crate::{BLCKSZ, Oid, RELSEG_SIZE, Smgr, TransactionId, crc32c, u32_at, u64_at};
use errors::{Result, args, error, report, sqlstate};

pub const PG_CONTROL_VERSION: u32 = 1905;
pub const CATALOG_VERSION_NO: u32 = 202610061;
/// `sizeof(ControlFileData)`; the file itself is `PG_CONTROL_FILE_SIZE` (8192).
pub const CONTROL_DATA_SIZE: usize = 312;
/// `offsetof(ControlFileData, crc)`: the CRC covers everything before it.
pub const CRC_OFFSET: usize = 308;
pub const PATH: &str = "global/pg_control";

/// `DBState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DbState {
    Startup,
    Shutdowned,
    ShutdownedInRecovery,
    Shutdowning,
    InCrashRecovery,
    InArchiveRecovery,
    InProduction,
    Unknown(u32),
}

/// The fields we use. `raw` keeps all `CONTROL_DATA_SIZE` bytes so a writer
/// can patch fields and recompute the CRC over `raw[..CRC_OFFSET]`.
#[derive(Clone, Debug)]
pub struct ControlFile {
    pub system_identifier: u64,
    pub pg_control_version: u32,
    pub catalog_version_no: u32,
    pub state: DbState,
    /// `time`: when pg_control was last updated (Unix seconds).
    pub time: i64,
    /// Last checkpoint record LSN.
    pub checkpoint: u64,
    /// `checkPointCopy.redo`.
    pub redo: u64,
    pub timeline: u32,
    /// `checkPointCopy.nextXid` (a FullTransactionId: epoch << 32 | xid).
    pub next_xid: u64,
    pub next_oid: Oid,
    pub next_multi: u32,
    pub next_multi_offset: u64,
    pub oldest_xid: TransactionId,
    pub oldest_xid_db: Oid,
    pub oldest_multi: u32,
    pub oldest_multi_db: Oid,
    pub oldest_active_xid: TransactionId,
    /// 0 = off, 1 = `PG_DATA_CHECKSUM_VERSION` (src/include/storage/checksum.h).
    pub data_checksum_version: u32,
    pub default_char_signedness: bool,
    pub raw: Vec<u8>,
}

impl ControlFile {
    pub fn read(smgr: &Smgr) -> Result<ControlFile> {
        ControlFile::parse(&smgr.read_file(PATH, CONTROL_DATA_SIZE)?)
    }

    pub fn parse(b: &[u8]) -> Result<ControlFile> {
        if b.len() < CONTROL_DATA_SIZE {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "could not read file \"%s\": read %d of %zu",
                PATH,
                b.len(),
                CONTROL_DATA_SIZE
            ));
        }
        let incompatible = || {
            report!(
                Fatal,
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "database files are incompatible with server"
            )
        };
        let version = u32_at(b, 8);
        if version != PG_CONTROL_VERSION && version.is_multiple_of(65536) && version / 65536 != 0 {
            return Err(incompatible()
                .detail(
                    "The database cluster was initialized with PG_CONTROL_VERSION %d (0x%08x), but the server was compiled with PG_CONTROL_VERSION %d (0x%08x).",
                    args![version, version, PG_CONTROL_VERSION, PG_CONTROL_VERSION],
                )
                .hint(
                    "This could be a problem of mismatched byte ordering.  It looks like you need to initdb.",
                    args![],
                ));
        }
        if version != PG_CONTROL_VERSION {
            return Err(incompatible()
                .detail(
                    "The database cluster was initialized with PG_CONTROL_VERSION %d, but the server was compiled with PG_CONTROL_VERSION %d.",
                    args![version, PG_CONTROL_VERSION],
                )
                .hint("It looks like you need to initdb.", args![]));
        }
        if crc32c(&b[..CRC_OFFSET]) != u32_at(b, CRC_OFFSET) {
            return Err(report!(
                Fatal,
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "incorrect checksum in control file"
            ));
        }
        const INITDB: &str = "It looks like you need to initdb.";
        const RECOMPILE: &str = "It looks like you need to recompile or initdb.";
        // (name, offset, compiled-in value, hint)
        let checks: [(&str, usize, u32, &'static str); 10] = [
            ("CATALOG_VERSION_NO", 12, CATALOG_VERSION_NO, INITDB),
            ("MAXALIGN", 212, 8, INITDB),
            ("BLCKSZ", 224, BLCKSZ as u32, RECOMPILE),
            ("RELSEG_SIZE", 228, RELSEG_SIZE, RECOMPILE),
            (
                "SLRU_PAGES_PER_SEGMENT",
                232,
                crate::clog::SLRU_PAGES_PER_SEGMENT,
                RECOMPILE,
            ),
            ("XLOG_BLCKSZ", 236, 8192, RECOMPILE),
            ("NAMEDATALEN", 244, 64, RECOMPILE),
            ("INDEX_MAX_KEYS", 248, 32, RECOMPILE),
            ("TOAST_MAX_CHUNK_SIZE", 252, 1996, RECOMPILE),
            ("LOBLKSIZE", 256, 2048, RECOMPILE),
        ];
        for (i, (name, off, want, hint)) in checks.into_iter().enumerate() {
            let got = u32_at(b, off);
            if got != want {
                return Err(incompatible()
                    .detail(
                        "The database cluster was initialized with %s %d, but the server was compiled with %s %d.",
                        args![name, got, name, want],
                    )
                    .hint(hint, args![]));
            }
            // floatFormat is checked right after MAXALIGN upstream.
            if i == 1 && f64::from_bits(u64_at(b, 216)) != 1234567.0 {
                return Err(incompatible()
                    .detail(
                        "The database cluster appears to use a different floating-point number format than the server executable.",
                        args![],
                    )
                    .hint(INITDB, args![]));
            }
        }
        let state = match u32_at(b, 16) {
            0 => DbState::Startup,
            1 => DbState::Shutdowned,
            2 => DbState::ShutdownedInRecovery,
            3 => DbState::Shutdowning,
            4 => DbState::InCrashRecovery,
            5 => DbState::InArchiveRecovery,
            6 => DbState::InProduction,
            n => DbState::Unknown(n),
        };
        const CP: usize = 40; // checkPointCopy
        Ok(ControlFile {
            system_identifier: u64_at(b, 0),
            pg_control_version: version,
            catalog_version_no: u32_at(b, 12),
            state,
            time: u64_at(b, 24) as i64,
            checkpoint: u64_at(b, 32),
            redo: u64_at(b, CP),
            timeline: u32_at(b, CP + 8),
            next_xid: u64_at(b, CP + 32),
            next_oid: u32_at(b, CP + 40),
            next_multi: u32_at(b, CP + 44),
            next_multi_offset: u64_at(b, CP + 48),
            oldest_xid: u32_at(b, CP + 56),
            oldest_xid_db: u32_at(b, CP + 60),
            oldest_multi: u32_at(b, CP + 64),
            oldest_multi_db: u32_at(b, CP + 68),
            oldest_active_xid: u32_at(b, CP + 88),
            data_checksum_version: u32_at(b, 268),
            default_char_signedness: b[272] != 0,
            raw: b[..CONTROL_DATA_SIZE].to_vec(),
        })
    }
}
