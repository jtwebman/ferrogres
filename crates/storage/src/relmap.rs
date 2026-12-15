//! `pg_filenode.map`: relfilenodes of mapped catalogs (those with
//! `pg_class.relfilenode = 0`). Layout and checks match
//! src/backend/utils/cache/relmapper.c `RelMapFile` / `read_relmap_file`.
//!
//! Changes (VACUUM FULL / CLUSTER of a mapped catalog, a new file for one
//! of its indexes) are relmapper.c's "active updates": the transaction
//! sees them at once ([`Cluster::pending_relmap`]), everyone else after
//! commit: `Transaction::commit` writes the file with an
//! `XLOG_RELMAP_UPDATE` record before the commit record
//! (`AtEOXact_RelationMap`); abort forgets them.

use crate::xlog::{self, Put, Record};
use crate::{Cluster, Db, Oid, Smgr, TransactionId, crc32c, u32_at};
use errors::{Result, error, sqlstate};
use std::sync::Arc;

const FILENAME: &str = "pg_filenode.map";
const TEMP_FILENAME: &str = "pg_filenode.map.tmp";
pub(crate) const XLOG_RELMAP_UPDATE: u8 = 0x00;
const FILEMAGIC: u32 = 0x592717;
const MAX_MAPPINGS: usize = 64;
/// `sizeof(RelMapFile)`: magic, count, 64 (oid, filenumber) pairs, crc.
pub const FILE_SIZE: usize = 8 + MAX_MAPPINGS * 8 + 4;

/// One map file's (catalog OID, relfilenode) pairs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelMap(pub Vec<(Oid, Oid)>);

impl RelMap {
    /// Read `<dir>/pg_filenode.map`; `dir` is `global` or a database path.
    pub fn read(smgr: &Smgr, dir: &str) -> Result<RelMap> {
        Ok((*RelMap::cached(smgr, dir)?).clone())
    }

    /// The map from the in-memory copy (`load_relmap_file` once, then
    /// reused; [`Smgr::replace_file`] drops the copies when a map file is
    /// replaced). A miss reads the file under the write lock, so a
    /// concurrent replace cannot leave a stale copy behind.
    pub fn cached(smgr: &Smgr, dir: &str) -> Result<Arc<RelMap>> {
        if let Some(m) = smgr
            .relmaps
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(dir)
        {
            return Ok(m.clone());
        }
        let mut w = smgr.relmaps.write().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = w.get(dir) {
            return Ok(m.clone());
        }
        let path = format!("{dir}/{FILENAME}");
        let m = Arc::new(RelMap::parse(&smgr.read_file(&path, FILE_SIZE)?, &path)?);
        w.insert(dir.to_string(), m.clone());
        Ok(m)
    }

    pub fn parse(b: &[u8], path: &str) -> Result<RelMap> {
        if b.len() < FILE_SIZE {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "could not read file \"%s\": read %d of %zu",
                path,
                b.len(),
                FILE_SIZE
            ));
        }
        let n = u32_at(b, 4) as i32;
        if u32_at(b, 0) != FILEMAGIC || !(0..=MAX_MAPPINGS as i32).contains(&n) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "relation mapping file \"%s\" contains invalid data", path
            ));
        }
        if crc32c(&b[..FILE_SIZE - 4]) != u32_at(b, FILE_SIZE - 4) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "relation mapping file \"%s\" contains incorrect checksum", path
            ));
        }
        Ok(RelMap(
            (0..n as usize)
                .map(|i| (u32_at(b, 8 + i * 8), u32_at(b, 12 + i * 8)))
                .collect(),
        ))
    }

    /// `RelationMapOidToFilenumber`.
    pub fn get(&self, relid: Oid) -> Option<Oid> {
        self.0.iter().find(|m| m.0 == relid).map(|m| m.1)
    }

    /// `apply_map_update` with `add_okay = false`.
    fn set(&mut self, relid: Oid, node: Oid) -> Result<()> {
        let m = self.0.iter_mut().find(|m| m.0 == relid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "attempt to apply a mapping to unmapped relation %u", relid
            )
        })?;
        m.1 = node;
        Ok(())
    }

    /// The file's bytes, CRC included (`write_relmap_file`).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(FILE_SIZE);
        b.u32(FILEMAGIC).u32(self.0.len() as u32);
        for &(o, n) in &self.0 {
            b.u32(o).u32(n);
        }
        b.resize(FILE_SIZE - 4, 0);
        let crc = crc32c(&b);
        b.u32(crc);
        b
    }
}

/// The directory of a map: `global` or the database's.
pub(crate) fn dir(db: Option<Db>) -> String {
    db.map_or("global".into(), |d| {
        crate::smgr::db_path(d.tablespace, d.oid)
    })
}

/// Put a map file's bytes in place: a temp file, then a durable rename.
pub(crate) fn write_file(smgr: &Smgr, dir: &str, bytes: &[u8]) -> Result<()> {
    smgr.replace_file(
        &format!("{dir}/{TEMP_FILENAME}"),
        &format!("{dir}/{FILENAME}"),
        bytes,
    )
}

/// A transaction's map change, not yet committed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pending {
    pub xid: TransactionId,
    /// `None`: the shared map.
    pub db: Option<Db>,
    pub relid: Oid,
    pub node: Oid,
}

impl Cluster {
    /// Mapped relation `relid`'s file as transaction `xid` changed it, if
    /// it did (`RelationMapOidToFilenumber` seeing the active updates).
    pub fn pending_relmap(&self, xid: TransactionId, relid: Oid) -> Option<Oid> {
        if xid == 0 {
            return None;
        }
        let p = self.relmap_pending.lock().unwrap();
        (p.iter().find(|e| e.xid == xid && e.relid == relid)).map(|e| e.node)
    }

    pub(crate) fn add_pending_relmap(&self, e: Pending) {
        let mut p = self.relmap_pending.lock().unwrap();
        match p.iter_mut().find(|o| o.xid == e.xid && o.relid == e.relid) {
            Some(o) => o.node = e.node,
            None => p.push(e),
        }
    }

    /// Take transaction `xid`'s pending changes out.
    pub(crate) fn take_pending_relmap(&self, xid: TransactionId) -> Vec<Pending> {
        let mut p = self.relmap_pending.lock().unwrap();
        let (mine, rest) = p.drain(..).partition(|e| e.xid == xid);
        *p = rest;
        mine
    }

    /// `perform_relmap_update`: merge `updates` into the current map of
    /// `db` (`None`: shared) and write it as `write_relmap_file` does, the
    /// WAL record flushed first. One writer at a time
    /// (`RelationMappingLock`).
    pub(crate) fn write_relmap(
        &self,
        xid: TransactionId,
        db: Option<Db>,
        updates: &[(Oid, Oid)],
    ) -> Result<()> {
        let _g = self.relmap_write.lock().unwrap();
        let dir = dir(db);
        let mut map = RelMap::read(&self.smgr, &dir)?;
        for &(relid, node) in updates {
            map.set(relid, node)?;
        }
        let bytes = map.to_bytes();
        // xl_relmap_update {dbid, tsid, nbytes}, then the map.
        let (dbid, tsid) = db.map_or((0, crate::smgr::GLOBAL_TABLESPACE), |d| {
            (d.oid, d.tablespace)
        });
        let mut r = Record::new(xlog::RM_RELMAP_ID, XLOG_RELMAP_UPDATE, xid);
        r.main.u32(dbid).u32(tsid).u32(FILE_SIZE as u32);
        r.main.extend_from_slice(&bytes);
        self.log(&r, true)?;
        crate::injection_point!(self, "relmap-after-wal")?;
        write_file(&self.smgr, &dir, &bytes)?;
        crate::injection_point!(self, "relmap-after-file-write")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_corruption() {
        let mut b = vec![0u8; FILE_SIZE];
        b[..4].copy_from_slice(&FILEMAGIC.to_le_bytes());
        b[4..8].copy_from_slice(&1u32.to_le_bytes());
        b[8..12].copy_from_slice(&1259u32.to_le_bytes());
        b[12..16].copy_from_slice(&1259u32.to_le_bytes());
        let crc = crc32c(&b[..FILE_SIZE - 4]);
        b[FILE_SIZE - 4..].copy_from_slice(&crc.to_le_bytes());
        let m = RelMap::parse(&b, "x").unwrap();
        assert_eq!(m.get(1259), Some(1259));
        assert_eq!(m.get(1249), None);
        b[20] ^= 1;
        let e = RelMap::parse(&b, "global/pg_filenode.map").unwrap_err();
        assert_eq!(
            e.message.render(),
            "relation mapping file \"global/pg_filenode.map\" contains incorrect checksum"
        );
        assert_eq!(RelMap::parse(&m.to_bytes(), "x").unwrap(), m);
        let mut m2 = m.clone();
        m2.set(1259, 16500).unwrap();
        assert!(m2.set(1249, 1).is_err());
        let m2 = RelMap::parse(&m2.to_bytes(), "x").unwrap();
        assert_eq!(m2.get(1259), Some(16500));
        b[4] = 65;
        assert!(RelMap::parse(&b, "x").is_err());
        assert!(RelMap::parse(&b[..10], "x").is_err());
    }
}
