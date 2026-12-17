//! CREATE TABLESPACE / DROP TABLESPACE rows and directories
//! (src/backend/commands/tablespace.c `CreateTableSpace`,
//! `DropTableSpace`, `get_tablespace_oid`) and the `pg_class` statistics
//! update of VACUUM/ANALYZE (vacuum.c `vac_update_relstats`).
//!
//! The caller (the query crate) checks permissions, the location and the
//! option names. Like `database.rs`, lookups are MVCC scans of the shared
//! catalog, so other sessions' tablespaces are seen.
//!

use crate::ddl::{Writer, ch, int4, name, oid};
use crate::tablecmds::swap_in;
use crate::{CatalogSnapshot, PgTablespace};
use errors::{Result, error, sqlstate};
use storage::{Oid, Transaction};
use types::Datum;

const PG_TABLESPACE: Oid = 1213;
const PG_AUTHID: Oid = 1260;
const PG_SHDEPEND: Oid = 1214;
const BOOTSTRAP_SUPERUSERID: Oid = 10;

/// A tablespace with its own `seq_page_cost` / `random_page_cost`: `(oid, seq, random)`.
pub type SpcCosts = (Oid, Option<f64>, Option<f64>);

impl CatalogSnapshot {
    /// Before writing pg_tablespace: stop serving the cached costs.
    fn note_spc_write(&self) {
        self.spc_dirty
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// `get_tablespace_oid` / TABLESPACEOID lookups by name.
    pub fn tablespace_by_name(&self, x: &Transaction, spc: &str) -> Result<Option<PgTablespace>> {
        Ok(self
            .scan_rows::<PgTablespace>(x)?
            .into_iter()
            .map(|r| r.1)
            .find(|t| t.spcname == spc))
    }

    /// `changeDependencyOnTablespace` (also `recordDependencyOnTablespace`):
    /// relation `relid` has no files, so its tablespace is protected by a
    /// pg_shdepend row instead. `spc` 0: the database's default, no row.
    pub fn change_tablespace_dep(&self, x: &Transaction, relid: Oid, spc: Oid) -> Result<()> {
        let o = |v: &[Option<types::Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        self.delete_where(x, PG_SHDEPEND, 7, |v| {
            o(v, 0) == self.db.oid
                && o(v, 1) == crate::ddl::PG_CLASS
                && o(v, 2) == relid
                && v[6].as_ref().is_some_and(|d| d.as_char() == b't')
        })?;
        if spc == 0 || spc == self.db.tablespace {
            return Ok(());
        }
        let w = crate::ddl::Writer { snap: self, x };
        w.insert(
            PG_SHDEPEND,
            vec![
                ("dbid", crate::ddl::oid(self.db.oid)),
                ("classid", crate::ddl::oid(crate::ddl::PG_CLASS)),
                ("objid", crate::ddl::oid(relid)),
                ("objsubid", crate::ddl::int4(0)),
                ("refclassid", crate::ddl::oid(PG_TABLESPACE)),
                ("refobjid", crate::ddl::oid(spc)),
                ("deptype", crate::ddl::ch(b't')),
            ],
        )?;
        Ok(())
    }

    /// The pg_shdepend rows that make tablespace `spc` busy: `(classid,
    /// objid)` of relations without files that live there.
    pub fn tablespace_dependents(&self, x: &Transaction, spc: Oid) -> Result<Vec<(Oid, Oid)>> {
        let o = |v: &[Option<types::Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        Ok(self
            .scan_raw(x, PG_SHDEPEND, 7)?
            .into_iter()
            .filter(|v| o(v, 4) == PG_TABLESPACE && o(v, 5) == spc)
            .map(|v| (o(&v, 1), o(&v, 2)))
            .collect())
    }

    /// `object_aclcheck(TableSpaceRelationId, spc, role, ACL_CREATE)`.
    pub fn tablespace_create_ok(&self, spc: &PgTablespace, role: Oid) -> bool {
        if self.is_superuser(role) {
            return true;
        }
        let acl = (self.acl(PG_TABLESPACE, spc.oid, 0).cloned())
            .unwrap_or_else(|| crate::acl_default(crate::AclKind::Tablespace, spc.spcowner));
        self.aclmask(
            &acl,
            role,
            spc.spcowner,
            crate::ACL_CREATE,
            crate::MaskHow::Any,
        ) != 0
    }

    /// The `pg_tablespace` row with OID `spc`.
    pub fn tablespace_by_oid(&self, x: &Transaction, spc: Oid) -> Result<Option<PgTablespace>> {
        Ok((self.scan_rows::<PgTablespace>(x)?.into_iter())
            .map(|r| r.1)
            .find(|t| t.oid == spc))
    }

    /// `get_tablespace_name`.
    pub fn tablespace_name(&self, x: &Transaction, spc: Oid) -> Result<Option<String>> {
        Ok((self.scan_rows::<PgTablespace>(x)?.into_iter())
            .find(|t| t.1.oid == spc)
            .map(|t| t.1.spcname))
    }

    /// CREATE TABLESPACE after the caller's checks: the `pg_tablespace`
    /// row, the owner dependency and the directories. `options` makes the
    /// validated `name=value` items, once the OID is taken (as stock).
    pub fn create_tablespace(
        &self,
        x: &Transaction,
        spcname: &str,
        owner: Oid,
        location: &str,
        options: impl FnOnce() -> Result<Vec<String>>,
    ) -> Result<Oid> {
        self.note_spc_write();
        if self.tablespace_by_name(x, spcname)?.is_some() {
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "tablespace \"%s\" already exists", spcname
            ));
        }
        let used: Vec<Oid> = (self.scan_rows::<PgTablespace>(x)?)
            .into_iter()
            .map(|r| r.1.oid)
            .collect();
        // matches src/backend/commands/tablespace.c CreateTableSpace
        let msg = "pg_tablespace OID value not set when in binary upgrade mode";
        let spcoid = match crate::ddl::upgrade_next(x, |b| &b.tablespace, msg)? {
            Some(o) => o,
            None => self.new_oid(x, |o| used.contains(&o))?,
        };
        let options = options()?;
        let w = Writer { snap: self, x };
        w.insert(
            PG_TABLESPACE,
            vec![
                ("oid", oid(spcoid)),
                ("spcname", name(spcname)),
                ("spcowner", oid(owner)),
                ("spcacl", None),
                ("spcoptions", crate::ddl::text_array(&options)),
            ],
        )?;
        // recordDependencyOnOwner (the bootstrap superuser is pinned).
        if owner != BOOTSTRAP_SUPERUSERID {
            w.insert(
                PG_SHDEPEND,
                vec![
                    ("dbid", oid(0)),
                    ("classid", oid(PG_TABLESPACE)),
                    ("objid", oid(spcoid)),
                    ("objsubid", int4(0)),
                    ("refclassid", oid(PG_AUTHID)),
                    ("refobjid", oid(owner)),
                    ("deptype", ch(b'o')),
                ],
            )?;
        }
        x.cluster().smgr.create_tablespace_dirs(spcoid, location)?;
        x.log_tablespace(spcoid, Some(location))?;
        Ok(spcoid)
    }

    /// ALTER TABLESPACE ... RENAME TO (`RenameTableSpace`, after the
    /// caller's checks).
    pub fn rename_tablespace(&self, x: &Transaction, spc: &PgTablespace, new: &str) -> Result<()> {
        if self.tablespace_by_name(x, new)?.is_some() {
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "tablespace \"%s\" already exists", new
            ));
        }
        self.update_cols(
            x,
            PG_TABLESPACE,
            &[("oid", spc.oid as i64)],
            &[("spcname", name(new))],
        )?;
        x.command_counter_increment()
    }

    /// ALTER TABLESPACE ... OWNER TO, after the caller's checks: the owner,
    /// the ACL (`aclnewowner`) and the dependencies on both.
    pub fn change_tablespace_owner(
        &self,
        x: &Transaction,
        spc: &PgTablespace,
        new_owner: Oid,
    ) -> Result<()> {
        let row = self
            .scan_raw(x, PG_TABLESPACE, 4)?
            .into_iter()
            .find(|v| v[0].as_ref().map(|d| d.as_oid()) == Some(spc.oid))
            .ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for tablespace %u", spc.oid
                )
            })?;
        let old_acl = row[3].as_ref().and_then(crate::acl_from_datum);
        let new_acl = old_acl
            .as_ref()
            .map(|a| CatalogSnapshot::aclnewowner(a, spc.spcowner, new_owner));
        let mut sets = vec![("spcowner", oid(new_owner))];
        if let Some(a) = &new_acl {
            sets.push(("spcacl", Some(crate::acl_to_datum(a))));
        }
        self.update_cols(x, PG_TABLESPACE, &[("oid", spc.oid as i64)], &sets)?;
        self.delete_where(x, PG_SHDEPEND, 7, |v| {
            let o = |i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
            o(0) == 0
                && o(1) == PG_TABLESPACE
                && o(2) == spc.oid
                && v[6].as_ref().map(|d| d.as_char()) == Some(b'o')
        })?;
        if new_owner != BOOTSTRAP_SUPERUSERID {
            Writer { snap: self, x }.insert(
                PG_SHDEPEND,
                vec![
                    ("dbid", oid(0)),
                    ("classid", oid(PG_TABLESPACE)),
                    ("objid", oid(spc.oid)),
                    ("objsubid", int4(0)),
                    ("refclassid", oid(PG_AUTHID)),
                    ("refobjid", oid(new_owner)),
                    ("deptype", ch(b'o')),
                ],
            )?;
        }
        if let (Some(old), Some(new)) = (&old_acl, &new_acl) {
            let strip = |a: &[crate::AclItem], who: Oid| -> Vec<Oid> {
                let mut m = CatalogSnapshot::aclmembers(a);
                m.retain(|&r| r != who);
                m
            };
            self.update_acl_dependencies(
                x,
                PG_TABLESPACE,
                spc.oid,
                0,
                0,
                &strip(old, spc.spcowner),
                &strip(new, new_owner),
            )?;
        }
        x.command_counter_increment()
    }

    /// The `spcoptions` of a tablespace (`name=value` items).
    pub fn tablespace_options(&self, x: &Transaction, spc: Oid) -> Result<Vec<String>> {
        use crate::rows::FromDatum;
        Ok(self
            .scan_raw(x, PG_TABLESPACE, 5)?
            .into_iter()
            .find(|v| v[0].as_ref().map(|d| d.as_oid()) == Some(spc))
            .and_then(|v| <Vec<String>>::from_datum(v[4].as_ref()))
            .unwrap_or_default())
    }

    /// `get_tablespace_page_costs`' source: every tablespace's
    /// `(oid, seq_page_cost, random_page_cost)` that sets one of them.
    pub fn tablespace_page_costs(&self, x: &Transaction) -> Result<Vec<SpcCosts>> {
        use std::sync::atomic::Ordering::SeqCst;
        if self.spc_dirty.load(SeqCst) {
            return self.scan_tablespace_costs(x);
        }
        if let Some(c) = self.spc_costs.get() {
            return Ok(c.clone());
        }
        let c = self.scan_tablespace_costs(x)?;
        // not cached if a writer got in meanwhile
        if !self.spc_dirty.load(SeqCst) {
            let _ = self.spc_costs.set(c.clone());
        }
        Ok(c)
    }

    fn scan_tablespace_costs(&self, x: &Transaction) -> Result<Vec<SpcCosts>> {
        use crate::rows::FromDatum;
        let mut out = Vec::new();
        for v in self.scan_raw(x, PG_TABLESPACE, 5)? {
            let items = <Vec<String>>::from_datum(v[4].as_ref()).unwrap_or_default();
            let get = |k: &str| {
                items.iter().rev().find_map(|i| {
                    i.strip_prefix(k)
                        .and_then(|r| r.strip_prefix('='))
                        .and_then(|n| n.parse::<f64>().ok())
                })
            };
            let (seq, rnd) = (get("seq_page_cost"), get("random_page_cost"));
            if seq.is_some() || rnd.is_some() {
                out.push((v[0].as_ref().map_or(0, |d| d.as_oid()), seq, rnd));
            }
        }
        Ok(out)
    }

    /// Replace a tablespace's `spcoptions` (ALTER TABLESPACE SET/RESET,
    /// after the caller's checks); no items store NULL.
    pub fn set_tablespace_options(
        &self,
        x: &Transaction,
        spc: Oid,
        items: &[String],
    ) -> Result<()> {
        self.note_spc_write();
        self.update_cols(
            x,
            PG_TABLESPACE,
            &[("oid", spc as i64)],
            &[("spcoptions", crate::ddl::text_array(items))],
        )?;
        x.command_counter_increment()
    }

    /// DROP TABLESPACE after the caller's existence and owner checks.
    pub fn drop_tablespace(&self, x: &Transaction, spc: &PgTablespace) -> Result<()> {
        self.note_spc_write();
        self.delete_where(x, PG_TABLESPACE, 1, |v| {
            v[0].as_ref().map(|d| d.as_oid()) == Some(spc.oid)
        })?;
        self.delete_shared_labels(x, PG_TABLESPACE, spc.oid)?;
        // deleteSharedDependencyRecordsFor
        self.delete_where(x, PG_SHDEPEND, 4, |v| {
            v[1].as_ref().map(|d| d.as_oid()) == Some(PG_TABLESPACE)
                && v[2].as_ref().map(|d| d.as_oid()) == Some(spc.oid)
        })?;
        // tablespace.c DropTableSpace: dropped relations' tombstones wait
        // for a checkpoint; force one and try again
        let c = x.cluster();
        let mut gone = c.smgr.destroy_tablespace_dirs(spc.oid)?;
        if !gone {
            c.checkpoint()?;
            gone = c.smgr.destroy_tablespace_dirs(spc.oid)?;
        }
        if !gone {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "tablespace \"%s\" is not empty", &spc.spcname
            ));
        }
        x.log_tablespace(spc.oid, None)
    }

    /// `SetRelationHasSubclass(relid, false)`, for ANALYZE of an inheritance
    /// tree that has no children left (analyze.c acquire_inherited_sample_rows).
    pub fn clear_has_subclass(
        &self,
        x: &Transaction,
        relid: Oid,
    ) -> Result<Option<CatalogSnapshot>> {
        if !self.rel(relid).is_some_and(|r| r.relhassubclass) {
            return Ok(None);
        }
        let mut rows = self.rows.clone();
        let new = self.update::<crate::PgClass>(
            x,
            |r| r.oid == relid,
            |_, e| e.set("relhassubclass", crate::ddl::boolean(false)),
        )?;
        swap_in(&mut rows.class, new, |r| r.oid);
        Ok(Some(CatalogSnapshot::new(self.db, rows)))
    }
    /// `vac_update_relstats` for the numbers VACUUM/ANALYZE know:
    /// `pg_class.relpages`, `reltuples` and, if given, `relallvisible` and
    /// `relallfrozen`, and VACUUM's new `relfrozenxid` / `relminmxid`
    /// (`frozen`; 0 for one it can't advance), written only if one
    /// changed. Returns the new snapshot, or `None` if nothing changed.
    /// The caller increments the command counter before the next call for
    /// the same relation. `inplace`: VACUUM/ANALYZE's in-place update,
    /// else a new row version (CLUSTER's `copy_table_data`).
    // matches src/backend/commands/vacuum.c vac_update_relstats
    #[allow(clippy::too_many_arguments)]
    pub fn set_rel_stats(
        &self,
        x: &Transaction,
        relid: Oid,
        pages: i32,
        tuples: f32,
        visible: Option<(i32, i32)>,
        frozen: Option<(u32, u32)>,
        inplace: bool,
    ) -> Result<Option<CatalogSnapshot>> {
        use storage::multixact::precedes as mxid_precedes;
        use storage::xact::xid_precedes;
        let r = self.rel_row(relid)?;
        let (av, af) = visible.unwrap_or((r.relallvisible, r.relallfrozen));
        let (mut fx, mut mm) = (r.relfrozenxid, r.relminmxid);
        if let Some((nfx, nmm)) = frozen {
            let c = x.cluster();
            if nfx >= 3 && nfx != fx {
                let future = xid_precedes(c.next_full_xid() as u32, fx);
                if xid_precedes(fx, nfx) || future {
                    fx = nfx;
                }
            }
            if nmm != 0 && nmm != mm {
                let future = mxid_precedes(c.next_multixact(), mm);
                if mxid_precedes(mm, nmm) || future {
                    mm = nmm;
                }
            }
        }
        if (r.relpages, r.reltuples, r.relallvisible, r.relallfrozen) == (pages, tuples, av, af)
            && (r.relfrozenxid, r.relminmxid) == (fx, mm)
        {
            return Ok(None);
        }
        let mut rows = self.rows.clone();
        let edit = |_: &crate::PgClass, e: &mut crate::tablecmds::Ed| {
            e.set("relpages", int4(pages));
            e.set("reltuples", Some(Datum::from_f32(tuples)));
            e.set("relallvisible", int4(av));
            e.set("relallfrozen", int4(af));
            e.set("relfrozenxid", Some(Datum::from_oid(fx)));
            e.set("relminmxid", Some(Datum::from_oid(mm)));
        };
        if inplace {
            self.update_class_inplace(x, &mut rows, relid, edit)?;
        } else {
            self.update_class(x, &mut rows, relid, edit)?;
        }
        Ok(Some(CatalogSnapshot::new(self.db, rows)))
    }
}
