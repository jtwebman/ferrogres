//! Object locks that keep a referenced object from being dropped while a
//! dependency on it is recorded, and that DROP takes on what it deletes
//! (dependency.c `AcquireDeletionLock`, pg_depend.c
//! `dependencyLockAndCheckObject`, pg_shdepend.c `shdepLockAndCheckObject`).

use crate::ddl::PG_CLASS;
use crate::{CatalogSnapshot, ObjAddr};
use errors::{Result, error, sqlstate};
use storage::lmgr::{ACCESS_EXCLUSIVE, ACCESS_SHARE, Got};
use storage::{Oid, Transaction};

/// objectaddress.c `get_object_class_descr`.
fn class_descr(classid: Oid) -> &'static str {
    match classid {
        2601 => "access method",
        2602 => "access method operator",
        2603 => "access method procedure",
        2605 => "cast",
        3456 => "collation",
        2606 => "constraint",
        2607 => "conversion",
        1262 => "database",
        826 => "default ACL",
        3079 => "extension",
        2328 => "foreign-data wrapper",
        1417 => "foreign server",
        1255 => "function",
        2612 => "language",
        2995 => "large object metadata",
        2616 => "operator class",
        2617 => "operator",
        2753 => "operator family",
        1260 => "role",
        1261 => "role membership",
        2618 => "rule",
        2615 => "schema",
        1259 => "relation",
        1213 => "tablespace",
        3576 => "transform",
        2620 => "trigger",
        3256 => "policy",
        3466 => "event trigger",
        3602 => "text search configuration",
        3600 => "text search dictionary",
        3601 => "text search parser",
        3764 => "text search template",
        1247 => "type",
        6104 => "publication",
        6100 => "subscription",
        3381 => "extended statistics",
        1418 => "user mapping",
        _ => "object",
    }
}

impl CatalogSnapshot {
    /// The lock tag's database for an object of catalog `classid`: 0 for
    /// a shared catalog's (`LockSharedObject`), else this database's
    /// (`LockDatabaseObject`).
    fn object_lock_db(&self, classid: Oid) -> Oid {
        match self.rel(classid) {
            Some(r) if r.relisshared => 0,
            _ => self.db.oid,
        }
    }

    /// lmgr.c `LockDatabaseObject` / `LockSharedObject` (by the catalog).
    /// A wait before the statement wrote anything retries the statement
    /// on the catalogs the holder committed.
    pub fn lock_object(&self, x: &Transaction, classid: Oid, objid: Oid, mode: i32) -> Result<Got> {
        x.lock_object(self.object_lock_db(classid), classid, objid, mode, true)
    }

    /// [`Self::lock_object`] without the retry: after a wait
    /// ([`Got::Waited`]) the caller rereads what it needs.
    pub fn lock_object_here(
        &self,
        x: &Transaction,
        classid: Oid,
        objid: Oid,
        mode: i32,
    ) -> Result<Got> {
        x.lock_object(self.object_lock_db(classid), classid, objid, mode, false)
    }

    /// lmgr.c `UnlockDatabaseObject` / `UnlockSharedObject`.
    pub fn unlock_object(&self, x: &Transaction, classid: Oid, objid: Oid, mode: i32) {
        x.unlock_object(self.object_lock_db(classid), classid, objid, mode)
    }

    /// dependency.c `AcquireDeletionLock` (without `CONCURRENTLY`):
    /// AccessExclusiveLock on the relation or the whole object.
    pub fn acquire_deletion_lock(&self, x: &Transaction, obj: ObjAddr) -> Result<Got> {
        if obj.0 == PG_CLASS {
            let db = if self.rel(obj.1).is_some_and(|r| r.relisshared) {
                0
            } else {
                self.db.oid
            };
            x.lock_relation(db, obj.1, ACCESS_EXCLUSIVE)
        } else {
            self.lock_object(x, obj.0, obj.1, ACCESS_EXCLUSIVE)
        }
    }

    /// Whether object `objid` of catalog `classid` exists as of now (a new
    /// snapshot: what committed meanwhile, and this transaction's earlier
    /// commands), the recheck after a lock wait.
    pub fn object_exists_now(&self, x: &Transaction, classid: Oid, objid: Oid) -> Result<bool> {
        let desc = self.tuple_desc(classid);
        let Some(col) = desc.iter().position(|a| a.name == "oid") else {
            return Ok(true);
        };
        let snap = x.snapshot();
        for t in x.scan(self.locator(x.cluster(), classid)?, &snap)? {
            let v = t?.deform(x.cluster(), &desc)?;
            if v[col].as_ref().is_some_and(|d| d.as_oid() == objid) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// pg_depend.c `dependencyLockAndCheckObject`: AccessShareLock on an
    /// object a dependency is about to be recorded on (unless already
    /// held, or a stronger one), and an error if a concurrent DROP removed
    /// it while we waited.
    // matches src/backend/catalog/pg_depend.c dependencyLockAndCheckObject
    pub(crate) fn dependency_lock_and_check(
        &self,
        x: &Transaction,
        classid: Oid,
        objid: Oid,
    ) -> Result<()> {
        let got = if classid == PG_CLASS {
            let db = self.db.oid;
            if (ACCESS_SHARE..=ACCESS_EXCLUSIVE).any(|m| x.holds_relation_lock(db, objid, m)) {
                return Ok(());
            }
            x.lock_relation(db, objid, ACCESS_SHARE)?
        } else {
            let db = self.object_lock_db(classid);
            if x.holds_object_lock(db, classid, objid, ACCESS_SHARE) {
                return Ok(());
            }
            x.lock_object(db, classid, objid, ACCESS_SHARE, false)?
        };
        // ours: before the wait, the statement's catalogs showed it
        if got == Got::Waited && !self.object_exists_now(x, classid, objid)? {
            return Err(if classid == PG_CLASS {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "referenced relation was concurrently dropped"
                )
            } else {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "referenced %s was concurrently dropped",
                    class_descr(classid)
                )
            });
        }
        Ok(())
    }

    /// pg_shdepend.c `shdepLockAndCheckObject`: AccessShareLock on a
    /// shared object (a role, tablespace or database) and an error if a
    /// concurrent DROP removed it while we waited.
    // matches src/backend/catalog/pg_shdepend.c shdepLockAndCheckObject
    pub fn shdep_lock_and_check(&self, x: &Transaction, classid: Oid, objid: Oid) -> Result<()> {
        if x.holds_object_lock(0, classid, objid, ACCESS_SHARE) {
            return Ok(());
        }
        let got = x.lock_object(0, classid, objid, ACCESS_SHARE, false)?;
        if got == Got::Waited && !self.object_exists_now(x, classid, objid)? {
            return Err(match classid {
                1260 => error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "role %u was concurrently dropped", objid
                ),
                1213 => error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "tablespace %u was concurrently dropped", objid
                ),
                _ => error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "database %u was concurrently dropped", objid
                ),
            });
        }
        Ok(())
    }

    /// heap.c `CheckAttributeType`'s lock: AccessShareLock on the relation
    /// of each composite type a column of type `typid` holds (through
    /// domains, arrays, ranges), so its attributes can't change until the
    /// dependency on it is recorded and committed.
    pub fn lock_column_type(&self, x: &Transaction, typid: Oid) -> Result<()> {
        fn walk(cat: &CatalogSnapshot, x: &Transaction, t: Oid, seen: &mut Vec<Oid>) -> Result<()> {
            let Some(ty) = cat.typ(t) else { return Ok(()) };
            match ty.typtype {
                b'd' => walk(cat, x, ty.typbasetype, seen),
                b'c' if !seen.contains(&t) => {
                    seen.push(t);
                    x.lock_relation(cat.db.oid, ty.typrelid, ACCESS_SHARE)?;
                    for a in cat.columns(ty.typrelid).iter().filter(|a| !a.attisdropped) {
                        walk(cat, x, a.atttypid, seen)?;
                    }
                    Ok(())
                }
                b'r' => walk(cat, x, cat.get_range_subtype(t), seen),
                _ if ty.typelem != 0 && ty.typlen == -1 => walk(cat, x, ty.typelem, seen),
                _ => Ok(()),
            }
        }
        walk(self, x, typid, &mut Vec::new())
    }
}
