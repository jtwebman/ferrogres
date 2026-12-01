//! Storage manager: the only code that touches files under the data folder
//! (relation forks and segments, plus small control files like `pg_control`,
//! `pg_filenode.map` and `pg_xact` segments). WASM will swap this module.
//!
//! Paths match src/common/relpath.c `GetRelationPath`; segments match
//! src/backend/storage/smgr/md.c (`<path>.<segno>`, `RELSEG_SIZE` blocks each).

use crate::{BLCKSZ, Oid, RELSEG_SIZE};
use errors::{PgError, Result, error, sqlstate};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;

/// `GLOBALTABLESPACE_OID` (pg_global) and `DEFAULTTABLESPACE_OID` (pg_default).
pub const GLOBAL_TABLESPACE: Oid = 1664;
pub const DEFAULT_TABLESPACE: Oid = 1663;

/// Major version and catalog version, for `TABLESPACE_VERSION_DIRECTORY`
/// (src/include/common/relpath.h, catversion.h).
const TABLESPACE_VERSION_DIRECTORY: &str = "PG_19_202610061";

/// Relation forks (src/include/common/relpath.h `ForkNumber`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fork {
    Main,
    Fsm,
    Vm,
    Init,
}

impl Fork {
    /// Upstream `forkNames[]`.
    pub fn name(self) -> &'static str {
        match self {
            Fork::Main => "main",
            Fork::Fsm => "fsm",
            Fork::Vm => "vm",
            Fork::Init => "init",
        }
    }
}

/// Where a relation's files live (upstream `RelFileLocator`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RelFileLocator {
    /// Tablespace OID: `GLOBAL_TABLESPACE`, `DEFAULT_TABLESPACE`, or another.
    pub spc: Oid,
    /// Database OID; 0 for shared relations.
    pub db: Oid,
    /// `relfilenode` (upstream `RelFileNumber`).
    pub rel: Oid,
}

impl RelFileLocator {
    /// Relative path of the fork's first segment (`GetRelationPath`, no
    /// temp-relation `t<proc>_` form since we have no backends yet).
    pub fn path(&self, fork: Fork) -> String {
        let base = format!("{}/{}", db_path(self.spc, self.db), self.rel);
        match fork {
            Fork::Main => base,
            f => format!("{base}_{}", f.name()),
        }
    }
}

/// A database's directory (`GetDatabasePath`).
pub fn db_path(spc: Oid, db: Oid) -> String {
    match spc {
        GLOBAL_TABLESPACE => "global".into(),
        DEFAULT_TABLESPACE => format!("base/{db}"),
        _ => format!("pg_tblspc/{spc}/{TABLESPACE_VERSION_DIRECTORY}/{db}"),
    }
}

/// Upstream `errcode_for_file_access()` plus the `%m` text.
pub(crate) fn file_error(e: &io::Error) -> (errors::SqlState, String) {
    let code = match e.kind() {
        io::ErrorKind::NotFound => sqlstate::UNDEFINED_FILE,
        io::ErrorKind::PermissionDenied => sqlstate::INSUFFICIENT_PRIVILEGE,
        _ => sqlstate::IO_ERROR,
    };
    // Rust appends " (os error N)" to strerror(); %m is strerror() alone.
    let text = e.to_string();
    let text = match text.find(" (os error ") {
        Some(i) => text[..i].to_string(),
        None => text,
    };
    (code, text)
}

fn open_error(path: &str, e: &io::Error) -> PgError {
    let (code, m) = file_error(e);
    error!(code, "could not open file \"%s\": %m", path, m)
}

/// File access rooted at a data folder.
#[derive(Clone, Debug)]
pub struct Smgr {
    root: PathBuf,
}

impl Smgr {
    pub fn new(root: impl Into<PathBuf>) -> Smgr {
        Smgr { root: root.into() }
    }

    fn open(&self, path: &str) -> io::Result<File> {
        File::open(self.root.join(path))
    }

    /// Up to `buf.len()` bytes of `path` (relative to the data folder) at
    /// `offset`; returns how many were read (short at end of file). Errors
    /// keep the OS error so callers can word their own message.
    pub fn read_at(&self, path: &str, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let mut f = self.open(path)?;
        f.seek(SeekFrom::Start(offset))?;
        let mut n = 0;
        while n < buf.len() {
            match f.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(n)
    }

    /// Exactly `len` bytes from the start of a small file (pg_control,
    /// pg_filenode.map), with upstream's `read_relmap_file`/`ReadControlFile`
    /// messages.
    pub fn read_file(&self, path: &str, len: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0; len];
        let n = self
            .read_at(path, 0, &mut buf)
            .map_err(|e| match e.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => open_error(path, &e),
                _ => {
                    let (code, m) = file_error(&e);
                    error!(code, "could not read file \"%s\": %m", path, m)
                }
            })?;
        if n != len {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "could not read file \"%s\": read %d of %zu", path, n, len
            ));
        }
        Ok(buf)
    }

    fn seg_path(rel: &RelFileLocator, fork: Fork, segno: u32) -> String {
        let p = rel.path(fork);
        if segno == 0 {
            p
        } else {
            format!("{p}.{segno}")
        }
    }

    /// Whether the fork's first segment exists (`smgrexists`).
    pub fn exists(&self, rel: &RelFileLocator, fork: Fork) -> bool {
        self.root.join(rel.path(fork)).is_file()
    }

    /// Number of blocks in a fork (`mdnblocks`): full segments, then the
    /// size of the first non-full one.
    pub fn nblocks(&self, rel: &RelFileLocator, fork: Fork) -> Result<u32> {
        let mut total = 0u32;
        for segno in 0.. {
            let path = Self::seg_path(rel, fork, segno);
            let len = match std::fs::metadata(self.root.join(&path)) {
                Ok(m) => m.len(),
                Err(e) if segno > 0 && e.kind() == io::ErrorKind::NotFound => break,
                Err(e) => return Err(open_error(&path, &e)),
            };
            let blocks = (len / BLCKSZ as u64).min(RELSEG_SIZE as u64) as u32;
            total += blocks;
            if blocks < RELSEG_SIZE {
                break;
            }
        }
        Ok(total)
    }

    /// Read one block into `buf` (`mdreadv`). Reading past the end is an
    /// error, as upstream (callers check `nblocks` first).
    pub fn read_block(
        &self,
        rel: &RelFileLocator,
        fork: Fork,
        blkno: u32,
        buf: &mut [u8; BLCKSZ],
    ) -> Result<()> {
        let path = Self::seg_path(rel, fork, blkno / RELSEG_SIZE);
        let offset = (blkno % RELSEG_SIZE) as u64 * BLCKSZ as u64;
        let n = self
            .read_at(&path, offset, buf)
            .map_err(|e| match e.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => open_error(&path, &e),
                _ => {
                    let (code, m) = file_error(&e);
                    error!(
                        code,
                        "could not read blocks %u..%u in file \"%s\": %m", blkno, blkno, &path, m
                    )
                }
            })?;
        if n != BLCKSZ {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "could not read blocks %u..%u in file \"%s\": read only %zu of %zu bytes",
                blkno,
                blkno,
                path,
                n,
                BLCKSZ
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        let shared = RelFileLocator {
            spc: GLOBAL_TABLESPACE,
            db: 0,
            rel: 1262,
        };
        assert_eq!(shared.path(Fork::Main), "global/1262");
        assert_eq!(shared.path(Fork::Fsm), "global/1262_fsm");
        let r = RelFileLocator {
            spc: DEFAULT_TABLESPACE,
            db: 5,
            rel: 16384,
        };
        assert_eq!(r.path(Fork::Vm), "base/5/16384_vm");
        assert_eq!(Smgr::seg_path(&r, Fork::Main, 2), "base/5/16384.2");
        assert_eq!(Smgr::seg_path(&r, Fork::Init, 1), "base/5/16384_init.1");
        let t = RelFileLocator { spc: 16400, ..r };
        assert_eq!(
            t.path(Fork::Main),
            "pg_tblspc/16400/PG_19_202610061/5/16384"
        );
    }
}
