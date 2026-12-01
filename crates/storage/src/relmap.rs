//! `pg_filenode.map`: relfilenodes of mapped catalogs (those with
//! `pg_class.relfilenode = 0`). Layout and checks match
//! src/backend/utils/cache/relmapper.c `RelMapFile` / `read_relmap_file`.

use crate::{Oid, Smgr, crc32c, u32_at};
use errors::{Result, error, sqlstate};

const FILENAME: &str = "pg_filenode.map";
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
        let path = format!("{dir}/{FILENAME}");
        RelMap::parse(&smgr.read_file(&path, FILE_SIZE)?, &path)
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
        b[4] = 65;
        assert!(RelMap::parse(&b, "x").is_err());
        assert!(RelMap::parse(&b[..10], "x").is_err());
    }
}
