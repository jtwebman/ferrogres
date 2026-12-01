//! Read a data folder written by stock Postgres 19: `pg_control`, the
//! relation mapper, relation files, heap pages and tuples, and `pg_xact`.
//!
//! Read-only for now; no WAL, no buffer manager (each block is read straight
//! from its file on demand).
//!
//! # Reading a relation
//!
//! ```no_run
//! use storage::{Cluster, Db, bootstrap};
//! let c = Cluster::open("/path/to/data")?;
//! // Shared catalogs: db = None. pg_database is mapped, so relfilenode 0.
//! let loc = c.locator(None, bootstrap::PG_DATABASE, "pg_database", 0, 0)?;
//! let desc = bootstrap::desc(bootstrap::PG_DATABASE).unwrap();
//! let mut scan = c.scan(loc)?;
//! for tup in &mut scan {
//!     let values = tup?.deform(&desc)?; // Vec<Option<types::Datum>>
//! }
//! # Ok::<(), errors::PgError>(())
//! ```
//!
//! # Simplifications (see `heap::visible`)
//!
//! Visibility is "committed as of now", not MVCC: no snapshots, no own
//! transaction, no multixacts (a non-lock-only multi xmax is an error), no
//! subtransactions (`SUB_COMMITTED` counts as not committed), no pre-9.0
//! `HEAP_MOVED`. In-progress xids count as not committed, which is right for
//! a cleanly stopped cluster. Missing trailing attributes deform as NULL
//! (`atthasmissing` defaults are the catalog's job). TOASTed or compressed
//! values are an error (see `types::varlena`).

pub mod bootstrap;
pub mod clog;
pub mod control;
pub mod heap;
pub mod page;
pub mod relmap;
pub mod smgr;

pub use control::ControlFile;
pub use errors::{PgError, Result};
pub use heap::{Attr, HeapScan, HeapTuple};
pub use smgr::{Fork, RelFileLocator, Smgr};

use errors::{error, sqlstate};
use std::path::PathBuf;

pub type Oid = u32;
pub type TransactionId = u32;

/// Page size (`BLCKSZ`).
pub const BLCKSZ: usize = 8192;
/// Blocks per 1 GB segment file (`RELSEG_SIZE`).
pub const RELSEG_SIZE: u32 = 131072;

/// A database, as far as file locations care.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Db {
    pub oid: Oid,
    /// `pg_database.dattablespace`.
    pub tablespace: Oid,
}

/// An opened data folder.
#[derive(Debug)]
pub struct Cluster {
    pub smgr: Smgr,
    pub control: ControlFile,
}

impl Cluster {
    /// Read and check `global/pg_control`.
    pub fn open(datadir: impl Into<PathBuf>) -> Result<Cluster> {
        let smgr = Smgr::new(datadir);
        let control = ControlFile::read(&smgr)?;
        Ok(Cluster { smgr, control })
    }

    /// Whether pages carry checksums to verify.
    pub fn checksums(&self) -> bool {
        self.control.data_checksum_version > 0
    }

    /// The relation map of a database, or the shared one for `None`.
    pub fn relmap(&self, db: Option<Db>) -> Result<relmap::RelMap> {
        let dir = match db {
            None => "global".to_string(),
            Some(d) => smgr::db_path(d.tablespace, d.oid),
        };
        relmap::RelMap::read(&self.smgr, &dir)
    }

    /// Where a relation's files are, from its `pg_class` row: `db = None`
    /// for shared relations (`relisshared`); `relfilenode = 0` means a mapped
    /// catalog, looked up in the relation map; `reltablespace = 0` means the
    /// database's default tablespace. Matches relcache.c
    /// `RelationInitPhysicalAddr`.
    pub fn locator(
        &self,
        db: Option<Db>,
        relid: Oid,
        relname: &str,
        relfilenode: Oid,
        reltablespace: Oid,
    ) -> Result<RelFileLocator> {
        let rel = if relfilenode != 0 {
            relfilenode
        } else {
            self.relmap(db)?.get(relid).ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "could not find relation mapping for relation \"%s\", OID %u", relname, relid
                )
            })?
        };
        Ok(match db {
            None => RelFileLocator {
                spc: smgr::GLOBAL_TABLESPACE,
                db: 0,
                rel,
            },
            Some(d) => RelFileLocator {
                spc: if reltablespace == 0 {
                    d.tablespace
                } else {
                    reltablespace
                },
                db: d.oid,
                rel,
            },
        })
    }

    /// Sequential scan of a heap's visible tuples.
    pub fn scan(&self, rel: RelFileLocator) -> Result<HeapScan<'_>> {
        HeapScan::new(self, rel)
    }
}

/// CRC-32C (Castagnoli), as `INIT_CRC32C`/`COMP_CRC32C`/`FIN_CRC32C` in
/// src/include/port/pg_crc32c.h.
pub(crate) fn crc32c(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 {
                    (c >> 1) ^ 0x82F6_3B78
                } else {
                    c >> 1
                };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    // ponytail: bytewise table, ~500 MB/s; only control files use it. Slice-by-8 or hw crc if WAL needs it.
    let mut crc = !0u32;
    for &b in data {
        crc = TABLE[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

/// Little-endian field readers; callers check lengths first.
pub(crate) fn u16_at(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}
pub(crate) fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}
pub(crate) fn u64_at(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    #[test]
    fn crc32c_check_value() {
        assert_eq!(super::crc32c(b"123456789"), 0xE306_9283);
    }
}
