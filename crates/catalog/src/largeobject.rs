//! Large objects: the `pg_largeobject_metadata` and `pg_largeobject` rows
//! (matches src/backend/catalog/pg_largeobject.c and
//! src/backend/storage/large_object/inv_api.c). Pages are `LOBLKSIZE` bytes
//! of `(loid, pageno, data)`. Dependencies, ACLs and comments are keyed by
//! `pg_largeobject` (`LargeObjectRelationId`) like stock, for pg_dump.
//!
//! The rows are found by scanning the heap (catalog indexes are not
//! maintained, see `ddl.rs`).
// ponytail: every operation scans pg_largeobject whole; use the btree on
// (loid, pageno) once catalog indexes are kept.

use crate::acl::{Acl, acl_from_datum, acl_to_datum};
use crate::ddl::{PG_DEPEND, PG_SHDEPEND, Writer, int4, oid};
use crate::opcmds::{o_, owner_dep};
use crate::{AclKind, CatalogSnapshot};
use errors::{Result, error, sqlstate};
use std::collections::HashSet;
use storage::xact::Snapshot;
use storage::{Oid, Tid, Transaction, heapam};
use types::Datum;

pub const PG_LARGEOBJECT: Oid = 2613;
pub const PG_LARGEOBJECT_METADATA: Oid = 2995;
/// `LOBLKSIZE`.
pub const LOBLKSIZE: usize = 2048;
/// `MAX_LARGE_OBJECT_SIZE`.
pub const MAX_LARGE_OBJECT_SIZE: i64 = i32::MAX as i64 * LOBLKSIZE as i64;

/// A `pg_largeobject_metadata` row.
#[derive(Clone, Debug)]
pub struct LoMeta {
    pub owner: Oid,
    pub acl: Option<Acl>,
}

struct Page {
    tid: Tid,
    pageno: i32,
    vals: Vec<Option<Datum>>,
}

impl Page {
    fn data(&self) -> Result<&[u8]> {
        let d = self.vals[2].as_ref().map_or(&[][..], |d| d.as_bytes());
        if d.len() > LOBLKSIZE {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "pg_largeobject entry for OID %u, page %d has invalid data field size %d",
                o_(&self.vals, 0),
                self.pageno,
                d.len() as i32
            ));
        }
        Ok(d)
    }
}

impl CatalogSnapshot {
    /// `LargeObjectExistsWithSnapshot` + the owner and ACL.
    pub fn lo_meta(&self, x: &Transaction, snap: &Snapshot, loid: Oid) -> Result<Option<LoMeta>> {
        Ok(self
            .lo_metas(x, snap, Some(loid))?
            .into_iter()
            .next()
            .map(|(_, m)| m))
    }

    /// Every large object's owner and ACL, by OID.
    pub fn lo_all(&self, x: &Transaction, snap: &Snapshot) -> Result<Vec<(Oid, LoMeta)>> {
        self.lo_metas(x, snap, None)
    }

    fn lo_metas(
        &self,
        x: &Transaction,
        snap: &Snapshot,
        only: Option<Oid>,
    ) -> Result<Vec<(Oid, LoMeta)>> {
        let loc = self.locator(x.cluster(), PG_LARGEOBJECT_METADATA)?;
        let desc = self.tuple_desc(PG_LARGEOBJECT_METADATA);
        let mut out = Vec::new();
        for t in x.scan(loc, snap)? {
            let v = t?.deform(x.cluster(), self, &desc)?;
            let id = o_(&v, 0);
            if only.is_none_or(|w| w == id) {
                out.push((
                    id,
                    LoMeta {
                        owner: o_(&v, 1),
                        acl: v[2].as_ref().and_then(acl_from_datum),
                    },
                ));
            }
        }
        Ok(out)
    }

    /// `LargeObjectCreate` and `inv_create`: a new empty large object owned
    /// by `owner` (`loid` 0: pick an OID).
    pub fn lo_create(&self, x: &Transaction, loid: Oid, owner: Oid) -> Result<Oid> {
        let snap = x.snapshot();
        let existing: HashSet<Oid> = self
            .lo_metas(x, &snap, None)?
            .into_iter()
            .map(|m| m.0)
            .collect();
        let id = if loid != 0 {
            if existing.contains(&loid) {
                // the unique index on the oid column says so
                return Err(crate::opcmds::unique_violation(
                    "pg_largeobject_metadata",
                    "pg_largeobject_metadata_oid_index",
                    "oid",
                    loid.to_string(),
                ));
            }
            loid
        } else {
            self.new_oid(x, |o| existing.contains(&o))?
        };
        let (acl_datum, acl) = self.new_object_acl(AclKind::LargeObject, b'L', owner, 0);
        let w = Writer { snap: self, x };
        w.insert(
            PG_LARGEOBJECT_METADATA,
            vec![
                ("oid", oid(id)),
                ("lomowner", oid(owner)),
                ("lomacl", acl_datum),
            ],
        )?;
        if let Some(a) = &acl {
            self.update_acl_dependencies(
                x,
                PG_LARGEOBJECT,
                id,
                0,
                owner,
                &[],
                &CatalogSnapshot::aclmembers(a),
            )?;
        }
        owner_dep(&w, PG_LARGEOBJECT, id, owner)?;
        x.command_counter_increment()?;
        Ok(id)
    }

    /// Store the ACL of a large object (NULL if `None`) and keep its role
    /// dependencies in step (`ExecGrant_Largeobject`).
    pub fn lo_set_acl(
        &self,
        x: &Transaction,
        loid: Oid,
        owner: Oid,
        old: Option<&Acl>,
        new: Option<&Acl>,
    ) -> Result<()> {
        self.update_cols(
            x,
            PG_LARGEOBJECT_METADATA,
            &[("oid", loid as i64)],
            &[("lomacl", new.map(|a| acl_to_datum(a)))],
        )?;
        let members = |a: Option<&Acl>| a.map_or(Vec::new(), |a| CatalogSnapshot::aclmembers(a));
        self.update_acl_dependencies(
            x,
            PG_LARGEOBJECT,
            loid,
            0,
            owner,
            &members(old),
            &members(new),
        )
    }

    /// `inv_drop`: the object, its pages, comment and dependencies.
    pub fn lo_drop(&self, x: &Transaction, loid: Oid) -> Result<()> {
        self.delete_where(x, PG_LARGEOBJECT_METADATA, 1, |v| o_(v, 0) == loid)?;
        self.delete_where(x, PG_LARGEOBJECT, 1, |v| o_(v, 0) == loid)?;
        self.delete_where(x, PG_DEPEND, 3, |v| {
            o_(v, 0) == PG_LARGEOBJECT && o_(v, 1) == loid
        })?;
        self.delete_where(x, PG_SHDEPEND, 3, |v| {
            o_(v, 0) == self.db.oid && o_(v, 1) == PG_LARGEOBJECT && o_(v, 2) == loid
        })?;
        self.delete_where(x, crate::ddl::PG_DESCRIPTION, 2, |v| {
            o_(v, 0) == loid && o_(v, 1) == PG_LARGEOBJECT
        })?;
        self.delete_seclabels(x, |c, i, _| c == PG_LARGEOBJECT && i == loid)?;
        x.command_counter_increment()
    }

    /// `AlterLargeObjectOwner`'s catalog changes: the owner, the ACL
    /// (`aclnewowner`) and their dependencies.
    pub fn lo_change_owner(&self, x: &Transaction, loid: Oid, new_owner: Oid) -> Result<()> {
        let Some(m) = self.lo_meta(x, &x.snapshot(), loid)? else {
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "large object %u does not exist", loid
            ));
        };
        let new_acl = m
            .acl
            .as_ref()
            .map(|a| CatalogSnapshot::aclnewowner(a, m.owner, new_owner));
        self.update_cols(
            x,
            PG_LARGEOBJECT_METADATA,
            &[("oid", loid as i64)],
            &[
                ("lomowner", oid(new_owner)),
                ("lomacl", new_acl.as_ref().map(|a| acl_to_datum(a))),
            ],
        )?;
        self.delete_where(x, PG_SHDEPEND, 7, |v| {
            o_(v, 0) == self.db.oid
                && o_(v, 1) == PG_LARGEOBJECT
                && o_(v, 2) == loid
                && v[6].as_ref().map(|d| d.as_char()) == Some(b'o')
        })?;
        owner_dep(&Writer { snap: self, x }, PG_LARGEOBJECT, loid, new_owner)?;
        if let (Some(old), Some(new)) = (&m.acl, &new_acl) {
            let strip = |a: &[crate::AclItem], who: Oid| -> Vec<Oid> {
                let mut m = CatalogSnapshot::aclmembers(a);
                m.retain(|&r| r != who);
                m
            };
            self.update_acl_dependencies(
                x,
                PG_LARGEOBJECT,
                loid,
                0,
                0,
                &strip(old, m.owner),
                &strip(new, new_owner),
            )?;
        }
        x.command_counter_increment()
    }

    /// The pages of `loid` from `from` on, in page order.
    fn lo_pages(
        &self,
        x: &Transaction,
        snap: &Snapshot,
        loid: Oid,
        from: i32,
    ) -> Result<Vec<Page>> {
        let loc = self.locator(x.cluster(), PG_LARGEOBJECT)?;
        let desc = self.tuple_desc(PG_LARGEOBJECT);
        let mut out = Vec::new();
        for t in x.scan(loc, snap)? {
            let t = t?;
            let vals = t.deform(x.cluster(), self, &desc)?;
            let pageno = vals[1].as_ref().map_or(0, |d| d.as_i32());
            if o_(&vals, 0) == loid && pageno >= from {
                out.push(Page {
                    tid: t.tid,
                    pageno,
                    vals,
                });
            }
        }
        out.sort_by_key(|p| p.pageno);
        Ok(out)
    }

    /// `inv_getsize`: the offset of the last byte + 1.
    pub fn lo_size(&self, x: &Transaction, snap: &Snapshot, loid: Oid) -> Result<u64> {
        match self.lo_pages(x, snap, loid, 0)?.last() {
            Some(p) => Ok(p.pageno as u64 * LOBLKSIZE as u64 + p.data()?.len() as u64),
            None => Ok(0),
        }
    }

    /// `inv_read`: up to `nbytes` from `offset`, holes as zeros.
    pub fn lo_read(
        &self,
        x: &Transaction,
        snap: &Snapshot,
        loid: Oid,
        mut offset: i64,
        nbytes: usize,
    ) -> Result<Vec<u8>> {
        let mut buf = Vec::new();
        if nbytes == 0 {
            return Ok(buf);
        }
        let first = (offset / LOBLKSIZE as i64) as i32;
        for p in self.lo_pages(x, snap, loid, first)? {
            let pageoff = p.pageno as i64 * LOBLKSIZE as i64;
            if pageoff > offset {
                let n = ((pageoff - offset) as usize).min(nbytes - buf.len());
                buf.resize(buf.len() + n, 0);
                offset += n as i64;
            }
            if buf.len() < nbytes {
                let d = p.data()?;
                let off = (offset - pageoff) as usize;
                if d.len() > off {
                    let n = (d.len() - off).min(nbytes - buf.len());
                    buf.extend_from_slice(&d[off..off + n]);
                    offset += n as i64;
                }
            }
            if buf.len() >= nbytes {
                break;
            }
        }
        Ok(buf)
    }

    fn lo_put_page(
        &self,
        x: &Transaction,
        old: Option<&Page>,
        loid: Oid,
        pageno: i32,
        data: Vec<u8>,
    ) -> Result<()> {
        let loc = self.write_locator(x, PG_LARGEOBJECT)?;
        let desc = self.tuple_desc(PG_LARGEOBJECT);
        let vals = vec![oid(loid), int4(pageno), Some(Datum::from_bytes(data))];
        match old {
            Some(p) => {
                if self
                    .tuple_update(x, PG_LARGEOBJECT, loc, p.tid, &desc, &vals)?
                    .is_err()
                {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "tuple concurrently updated"
                    ));
                }
            }
            None => {
                self.tuple_insert(x, PG_LARGEOBJECT, loc, &desc, &vals)?;
            }
        }
        Ok(())
    }

    fn lo_del_page(&self, x: &Transaction, p: &Page) -> Result<()> {
        let loc = self.write_locator(x, PG_LARGEOBJECT)?;
        let desc = self.tuple_desc(PG_LARGEOBJECT);
        if heapam::delete_toasted(x, loc, p.tid, &desc)?.is_err() {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "tuple concurrently updated"
            ));
        }
        Ok(())
    }

    /// `inv_write` (with an instantaneous snapshot).
    pub fn lo_write(&self, x: &Transaction, loid: Oid, offset: i64, buf: &[u8]) -> Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        if buf.len() as i64 + offset > MAX_LARGE_OBJECT_SIZE {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid large object write request size: %d",
                buf.len() as i32
            ));
        }
        let first = (offset / LOBLKSIZE as i64) as i32;
        let mut old = self
            .lo_pages(x, &x.snapshot(), loid, first)?
            .into_iter()
            .peekable();
        let (mut pos, mut written) = (offset, 0usize);
        while written < buf.len() {
            let pageno = (pos / LOBLKSIZE as i64) as i32;
            let off = (pos % LOBLKSIZE as i64) as usize;
            let n = (LOBLKSIZE - off).min(buf.len() - written);
            let existing = old.next_if(|p| p.pageno == pageno);
            let mut d = match &existing {
                Some(p) => p.data()?.to_vec(),
                None => Vec::new(),
            };
            // fill any hole, then lay the new bytes in
            d.resize(d.len().max(off + n), 0);
            d[off..off + n].copy_from_slice(&buf[written..written + n]);
            self.lo_put_page(x, existing.as_ref(), loid, pageno, d)?;
            written += n;
            pos += n as i64;
        }
        x.command_counter_increment()
    }

    /// `inv_truncate`.
    pub fn lo_truncate(&self, x: &Transaction, loid: Oid, len: i64) -> Result<()> {
        if !(0..=MAX_LARGE_OBJECT_SIZE).contains(&len) {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid large object truncation target: %lld", len
            ));
        }
        let pageno = (len / LOBLKSIZE as i64) as i32;
        let off = (len % LOBLKSIZE as i64) as usize;
        let pages = self.lo_pages(x, &x.snapshot(), loid, pageno)?;
        let mut rest = pages.iter();
        match rest.next() {
            Some(p) if p.pageno == pageno => {
                let mut d = p.data()?.to_vec();
                d.resize(off, 0);
                self.lo_put_page(x, Some(p), loid, pageno, d)?;
            }
            first => {
                if let Some(p) = first {
                    self.lo_del_page(x, p)?;
                }
                self.lo_put_page(x, None, loid, pageno, vec![0; off])?;
            }
        }
        for p in rest {
            self.lo_del_page(x, p)?;
        }
        x.command_counter_increment()
    }
}
