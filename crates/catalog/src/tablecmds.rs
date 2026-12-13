//! ALTER TABLE, TRUNCATE and the session's temp namespace: the catalog rows
//! stock 19 writes (tablecmds.c, heap.c `RemoveAttributeById`/
//! `StoreAttrMissingVal`, pg_attrdef.c, namespace.c
//! `InitTempTableNamespace`, relcache.c `RelationSetNewRelfilenumber`,
//! cluster.c `make_new_heap`/`finish_heap_swap`).
//!
//! Callers (the query crate) check names, permissions and relkinds and
//! pick the error texts; these write rows and return the snapshot with
//! them. Each call updates a catalog row at most once, so the caller
//! increments the command counter between calls, as stock does between
//! subcommands.

use crate::ddl::*;
use crate::rows::{FromDatum, make_array};
use crate::{CatalogSnapshot, PgAttrdef, PgAttribute, PgClass, PgConstraint, PgType, Row};
use errors::{Result, error, sqlstate};
use std::collections::HashSet;
use storage::{Attr, Oid, RelFileLocator, Transaction, heapam};
use types::Datum;

/// An object a default uses: `(classid, objid, objsubid)`.
type Dep = (Oid, Oid, i32);

/// One catalog row's values, edited by column name.
pub(crate) struct Ed<'a> {
    desc: &'a [Attr],
    vals: &'a mut [Option<Datum>],
}

impl Ed<'_> {
    fn ix(&self, col: &str) -> usize {
        (self.desc.iter().position(|a| a.name == col)).unwrap_or_else(|| panic!("no column {col}"))
    }
    pub(crate) fn set(&mut self, col: &str, v: Option<Datum>) {
        let i = self.ix(col);
        self.vals[i] = v;
    }
    pub(crate) fn get(&self, col: &str) -> Option<&Datum> {
        self.vals[self.ix(col)].as_ref()
    }
}

/// The typed row of full catalog values.
fn typed<R: Row>(desc: &[Attr], vals: &[Option<Datum>]) -> R {
    let picked: Vec<Option<Datum>> = (R::COLUMNS.iter())
        .map(|c| vals[desc.iter().position(|a| a.name == *c).unwrap()].clone())
        .collect();
    R::from_values(&picked).expect("catalog row")
}

/// Put `new` rows in place of the ones with the same key.
pub(crate) fn swap_in<R, K: PartialEq>(v: &mut Vec<R>, new: Vec<R>, key: impl Fn(&R) -> K) {
    for n in new {
        match v.iter().position(|r| key(r) == key(&n)) {
            Some(i) => v[i] = n,
            None => v.push(n),
        }
    }
}

/// `attoptions` with the attribute version set (`attoptions_set_version`:
/// other options kept, the version last).
fn with_version(opts: Option<&Datum>, version: u64) -> Option<Datum> {
    let mut items: Vec<String> = opts
        .and_then(|d| Vec::<String>::from_datum(Some(d)))
        .unwrap_or_default();
    items.retain(|o| !o.starts_with("pg_attver="));
    items.push(format!("pg_attver={version}"));
    text_array(&items)
}

/// The attribute version alone, other options dropped (`RemoveAttributeById`).
fn only_version(opts: Option<&Datum>) -> Option<Datum> {
    let items: Vec<String> = opts
        .and_then(|d| Vec::<String>::from_datum(Some(d)))
        .unwrap_or_default();
    text_array(
        &(items.into_iter())
            .filter(|o| o.starts_with("pg_attver="))
            .collect::<Vec<_>>(),
    )
}

/// A column's new type for ALTER COLUMN TYPE.
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnType {
    pub typid: Oid,
    pub typmod: i32,
    pub collation: Oid,
    pub ndims: i16,
}

/// What a relation's files were and are after TRUNCATE or a rewrite.
#[derive(Clone, Copy, Debug)]
pub struct NewStorage {
    pub old: RelFileLocator,
    pub new: RelFileLocator,
}

fn tuple_failed(f: storage::TmFailure) -> errors::PgError {
    match f {
        storage::TmFailure::SelfModified { .. } => {
            error!(sqlstate::INTERNAL_ERROR, "tuple already updated by self")
        }
        _ => error!(sqlstate::INTERNAL_ERROR, "tuple concurrently updated"),
    }
}

impl CatalogSnapshot {
    /// `CatalogTupleUpdate` of each visible row of `R` matching `pred`
    /// after `edit`; returns the new rows.
    pub(crate) fn update<R: Row>(
        &self,
        x: &Transaction,
        pred: impl Fn(&R) -> bool,
        edit: impl FnMut(&R, &mut Ed),
    ) -> Result<Vec<R>> {
        self.update_with(x, pred, edit, false)
    }

    /// [`Self::update`], or with `inplace` `systable_inplace_update_finish`
    /// (no new row version; a regular update if the length changes).
    fn update_with<R: Row>(
        &self,
        x: &Transaction,
        pred: impl Fn(&R) -> bool,
        mut edit: impl FnMut(&R, &mut Ed),
        inplace: bool,
    ) -> Result<Vec<R>> {
        let desc = self.tuple_desc(R::RELID);
        let loc = self.write_locator(x, R::RELID)?;
        let relname = self.rel(R::RELID).map_or("", |r| r.relname.as_str());
        let mut out = Vec::new();
        // systable_inplace_update_begin: after a wait, the rows again
        if inplace {
            storage::injection_point!(x, "inplace-before-pin")?;
        }
        let mut rows = self.scan_rows::<R>(x)?.into_iter();
        while let Some((tid, row, mut vals)) = rows.next() {
            if !pred(&row) {
                continue;
            }
            edit(
                &row,
                &mut Ed {
                    desc: &desc,
                    vals: &mut vals,
                },
            );
            let how = match inplace {
                true => heapam::inplace_update(x, loc, relname, tid, &desc, &vals)?,
                false => heapam::Inplace::LengthDiffers,
            };
            match how {
                // heap_inplace_update_and_unlock: CacheInvalidateHeapTupleInplace
                heapam::Inplace::Done => {
                    let oid = desc.iter().position(|a| a.name == "oid");
                    if let Some(Some(d)) = oid.map(|i| &vals[i]) {
                        x.note_inplace(R::RELID, d.as_oid());
                    }
                }
                heapam::Inplace::LengthDiffers => {
                    self.tuple_update(x, R::RELID, loc, tid, &desc, &vals)?
                        .map_err(tuple_failed)?;
                }
                heapam::Inplace::Retry => {
                    out.clear();
                    storage::injection_point!(x, "inplace-before-pin")?;
                    rows = self.scan_rows::<R>(x)?.into_iter();
                    continue;
                }
            }
            out.push(typed(&desc, &vals));
        }
        Ok(out)
    }

    pub(crate) fn update_class(
        &self,
        x: &Transaction,
        rows: &mut crate::Rows,
        relid: Oid,
        edit: impl FnMut(&PgClass, &mut Ed),
    ) -> Result<()> {
        let new = self.update::<PgClass>(x, |r| r.oid == relid, edit)?;
        swap_in(&mut rows.class, new, |r| r.oid);
        Ok(())
    }

    /// `relrewrite` of relation `relid` set to `to`: logical decoding
    /// skips rows written to a relation while it is set (as stock does the
    /// transient heap of a table rewrite).
    pub fn set_relrewrite(&self, x: &Transaction, relid: Oid, to: Oid) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        self.update_class(x, &mut rows, relid, |_, e| e.set("relrewrite", oid(to)))?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// [`Self::update_class`] in place (vacuum.c `vac_update_relstats`,
    /// index.c `index_update_stats`).
    pub(crate) fn update_class_inplace(
        &self,
        x: &Transaction,
        rows: &mut crate::Rows,
        relid: Oid,
        edit: impl FnMut(&PgClass, &mut Ed),
    ) -> Result<()> {
        let new = self.update_with::<PgClass>(x, |r| r.oid == relid, edit, true)?;
        swap_in(&mut rows.class, new, |r| r.oid);
        Ok(())
    }

    /// `vac_update_datfrozenxid`: advance this database's
    /// `pg_database.datfrozenxid` / `datminmxid` in place to the oldest
    /// `relfrozenxid` / `relminmxid` of its tables (never backwards,
    /// unless in the future), written only if one changed (a GRANT
    /// updating the row is waited for all the same, as stock's
    /// `systable_inplace_update_begin`); then, if it changed,
    /// [`Self::vac_truncate_clog`]. The WARNINGs to send.
    // matches src/backend/commands/vacuum.c vac_update_datfrozenxid
    // ponytail: no LockDatabaseFrozenIds (two VACUUMs of one database
    // only race to the same values).
    pub fn vac_update_datfrozenxid(&self, x: &Transaction) -> Result<Vec<errors::PgError>> {
        use storage::multixact::precedes as mxid_precedes;
        use storage::xact::xid_precedes;
        let c = x.cluster();
        let mut new_xid = c.oldest_nonremovable(None, Some(x));
        let mut new_mxid = c.oldest_multixact();
        let last_sane_xid = c.next_full_xid() as u32;
        let last_sane_mxid = c.next_multixact();
        // (a fresh scan: a table committed since our snapshot counts)
        for (_, r, _) in self.scan_rows::<PgClass>(x)? {
            if !matches!(r.relkind, b'r' | b'm' | b't') {
                continue;
            }
            let (f, m) = (r.relfrozenxid, r.relminmxid);
            if f >= 3 {
                if xid_precedes(last_sane_xid, f) {
                    return Ok(Vec::new());
                }
                if xid_precedes(f, new_xid) {
                    new_xid = f;
                }
            }
            if m != 0 {
                if mxid_precedes(last_sane_mxid, m) {
                    return Ok(Vec::new());
                }
                if mxid_precedes(m, new_mxid) {
                    new_mxid = m;
                }
            }
        }
        let db = self.db.oid;
        let (mut dirty, mut fx, mut mm) = (false, new_xid, new_mxid);
        self.update_with::<crate::PgDatabase>(
            x,
            |d| d.oid == db,
            |d, e| {
                (dirty, fx, mm) = (false, new_xid, new_mxid);
                let old = d.datfrozenxid;
                if old != new_xid
                    && (xid_precedes(old, new_xid) || xid_precedes(last_sane_xid, old))
                {
                    e.set("datfrozenxid", oid(new_xid));
                    dirty = true;
                } else {
                    fx = old;
                }
                let old = d.datminmxid;
                if old != new_mxid
                    && (mxid_precedes(old, new_mxid) || mxid_precedes(last_sane_mxid, old))
                {
                    e.set("datminmxid", oid(new_mxid));
                    dirty = true;
                } else {
                    mm = old;
                }
            },
            true,
        )?;
        // ForceTransactionIdLimitUpdate
        let l = c.xid_limits();
        let force = l.oldest < 3
            || storage::xact::xid_follows_or_equals(last_sane_xid, l.vac)
            || !self.rows.database.iter().any(|d| d.oid == l.oldest_db);
        if dirty || force {
            return self.vac_truncate_clog(x, fx, mm, last_sane_xid, last_sane_mxid);
        }
        Ok(Vec::new())
    }

    /// vacuum.c `vac_truncate_clog`: the oldest `datfrozenxid` and
    /// `datminmxid` of all databases (ours just set to `frozen_xid` /
    /// `min_mxid`) bound what `pg_xact` and the multixact SLRUs keep and
    /// where the wraparound limits go ([`storage::Cluster::vac_truncate`]).
    /// Nothing if a value is in the future (WARNING if a database seems
    /// wrapped already). The WARNINGs to send.
    pub fn vac_truncate_clog(
        &self,
        x: &Transaction,
        mut frozen_xid: u32,
        mut min_mxid: u32,
        last_sane_xid: u32,
        last_sane_mxid: u32,
    ) -> Result<Vec<errors::PgError>> {
        use storage::multixact::precedes as mxid_precedes;
        use storage::xact::xid_precedes;
        let c = x.cluster();
        let next_xid = c.next_full_xid() as u32;
        let me = (self.rows.database.iter())
            .find(|d| d.oid == self.db.oid)
            .map_or_else(String::new, |d| d.datname.clone());
        let me = (self.db.oid, me);
        let (mut xid_db, mut mxid_db) = (me.clone(), me);
        let (mut bogus, mut wrapped) = (false, false);
        for (_, d, _) in self.scan_rows::<crate::PgDatabase>(x)? {
            // database_is_invalid_form
            if d.datconnlimit == -2 {
                continue;
            }
            if xid_precedes(last_sane_xid, d.datfrozenxid)
                || mxid_precedes(last_sane_mxid, d.datminmxid)
            {
                bogus = true;
            }
            if xid_precedes(next_xid, d.datfrozenxid) {
                wrapped = true;
            } else if xid_precedes(d.datfrozenxid, frozen_xid) {
                frozen_xid = d.datfrozenxid;
                xid_db = (d.oid, d.datname.clone());
            }
            if mxid_precedes(d.datminmxid, min_mxid) {
                min_mxid = d.datminmxid;
                mxid_db = (d.oid, d.datname.clone());
            }
        }
        if wrapped {
            return Ok(vec![
                errors::report!(
                    Warning,
                    errors::sqlstate::WARNING,
                    "some databases have not been vacuumed in over 2 billion transactions"
                )
                .detail(
                    "You might have already suffered transaction-wraparound data loss.",
                    errors::args![],
                ),
            ]);
        }
        if bogus {
            return Ok(Vec::new());
        }
        c.vac_truncate(
            (frozen_xid, xid_db.0, Some(xid_db.1)),
            (min_mxid, mxid_db.0, Some(mxid_db.1)),
        )
    }

    /// `SetRelationHasSubclass(parent, true)`, if not set yet.
    pub(crate) fn set_has_subclass(
        &self,
        x: &Transaction,
        rows: &mut crate::Rows,
        parent: Oid,
    ) -> Result<()> {
        if rows
            .class
            .iter()
            .any(|c| c.oid == parent && c.relhassubclass)
        {
            return Ok(());
        }
        self.update_class(x, rows, parent, |_, e| {
            e.set("relhassubclass", boolean(true))
        })
    }

    /// `SetAttrMissing` (pg_upgrade): column `attname` of plain table
    /// `relid` gets the missing value `missing` (a one-element array).
    // matches src/backend/catalog/heap.c SetAttrMissing
    pub fn set_attr_missing(
        &self,
        x: &Transaction,
        relid: Oid,
        attname: &str,
        missing: Datum,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        x.lock_relation(self.db.oid, relid, storage::lmgr::ACCESS_EXCLUSIVE)?;
        if self.rel(relid).is_none_or(|r| r.relkind != b'r') {
            return Ok(CatalogSnapshot::new(self.db, rows));
        }
        if self.attribute_by_name(relid, attname).is_none() {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for attribute %s of relation %u", attname, relid
            ));
        }
        self.update_atts(
            x,
            &mut rows,
            |a| a.attrelid == relid && a.attname == attname,
            |_, e| {
                e.set("atthasmissing", boolean(true));
                e.set("attmissingval", Some(missing.clone()));
            },
        )?;
        x.command_counter_increment()?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    pub(crate) fn update_atts(
        &self,
        x: &Transaction,
        rows: &mut crate::Rows,
        pred: impl Fn(&PgAttribute) -> bool,
        edit: impl FnMut(&PgAttribute, &mut Ed),
    ) -> Result<()> {
        let new = self.update::<PgAttribute>(x, pred, edit)?;
        swap_in(&mut rows.attribute, new, |r| (r.attrelid, r.attnum));
        Ok(())
    }

    fn update_types(
        &self,
        x: &Transaction,
        rows: &mut crate::Rows,
        types: &[Oid],
        edit: impl FnMut(&PgType, &mut Ed),
    ) -> Result<()> {
        let new = self.update::<PgType>(x, |t| types.contains(&t.oid), edit)?;
        swap_in(&mut rows.typ, new, |r| r.oid);
        Ok(())
    }

    pub(crate) fn rel_row(&self, relid: Oid) -> Result<&PgClass> {
        self.rel(relid).ok_or_else(|| crate::lookup_failed(relid))
    }

    // --- inheritance ---

    /// The child's NOT NULL constraints matching the parent's inheritable
    /// ones (by column name), as constraint OIDs.
    fn inherited_not_nulls(&self, child: Oid, parent: Oid) -> Vec<Oid> {
        let mut out = Vec::new();
        for pc in self.constraints_of(parent) {
            // CHECK constraints match by name.
            if pc.contype == b'c'
                && !pc.connoinherit
                && let Some(c) = self
                    .constraints_of(child)
                    .find(|c| c.contype == b'c' && c.conname == pc.conname)
            {
                out.push(c.oid);
            }
            if pc.contype != b'n' || pc.connoinherit {
                continue;
            }
            let Some(&k) = pc.conkey.as_ref().and_then(|k| k.first()) else {
                continue;
            };
            let Some(name) = self.attribute(parent, k).map(|a| a.attname.as_str()) else {
                continue;
            };
            if let Some(a) = self.attribute_by_name(child, name)
                && let Some(c) = self.not_null_constraint(child, a.attnum)
            {
                out.push(c.oid);
            }
        }
        out
    }

    /// ALTER TABLE ... INHERIT (tablecmds.c `CreateInheritance`): the
    /// child's columns and NOT NULL constraints count one more parent
    /// (`MergeAttributesIntoExisting`, `MergeConstraintsIntoExisting`), then
    /// the pg_inherits row, the dependency and `relhassubclass`. Checking
    /// that the child matches is the caller's.
    pub fn add_inheritance(
        &self,
        x: &Transaction,
        child: Oid,
        parent: Oid,
    ) -> Result<CatalogSnapshot> {
        self.add_inheritance_as(x, child, parent, b'n')
    }

    /// [`CatalogSnapshot::add_inheritance`] with the dependency type
    /// (`a` for a partition, whose columns and NOT NULL constraints are
    /// then inherited only, not local).
    pub(crate) fn add_inheritance_as(
        &self,
        x: &Transaction,
        child: Oid,
        parent: Oid,
        deptype: u8,
    ) -> Result<CatalogSnapshot> {
        let part = self.rel(parent).is_some_and(|p| p.relkind == b'p');
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let names: HashSet<&str> = (self.columns(parent).iter())
            .filter(|a| !a.attisdropped)
            .map(|a| a.attname.as_str())
            .collect();
        self.update_atts(
            x,
            &mut rows,
            |a| {
                a.attrelid == child
                    && a.attnum > 0
                    && !a.attisdropped
                    && names.contains(a.attname.as_str())
            },
            |a, e| {
                e.set("attinhcount", int2(a.attinhcount + 1));
                if part {
                    e.set("attislocal", boolean(false));
                }
            },
        )?;
        let cons = self.inherited_not_nulls(child, parent);
        let new = self.update::<PgConstraint>(
            x,
            |c| cons.contains(&c.oid),
            |c, e| {
                e.set("coninhcount", int2(c.coninhcount + 1));
                if part {
                    e.set("conislocal", boolean(false));
                }
            },
        )?;
        swap_in(&mut rows.constraint, new, |r| r.oid);
        let seq = (rows.inherits.iter())
            .filter(|i| i.inhrelid == child)
            .map(|i| i.inhseqno)
            .max()
            .unwrap_or(0);
        rows.inherits.push(w.insert_row(vec![
            ("inhrelid", oid(child)),
            ("inhparent", oid(parent)),
            ("inhseqno", int4(seq + 1)),
            ("inhdetachpending", boolean(false)),
        ])?);
        w.depend((PG_CLASS, child, 0), (PG_CLASS, parent, 0), deptype)?;
        self.set_has_subclass(x, &mut rows, parent)?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// ALTER TABLE ... NO INHERIT (`RemoveInheritance`): the pg_inherits
    /// row and the dependency go; the child's columns and NOT NULL
    /// constraints count one parent less, and become the child's own when
    /// none is left. `false` if `parent` isn't a parent of `child`.
    pub fn remove_inheritance(
        &self,
        x: &Transaction,
        child: Oid,
        parent: Oid,
    ) -> Result<Option<CatalogSnapshot>> {
        self.remove_inheritance_as(x, child, parent, b'n')
    }

    /// [`CatalogSnapshot::remove_inheritance`] of a dependency of type
    /// `deptype` (`a` for a partition).
    pub(crate) fn remove_inheritance_as(
        &self,
        x: &Transaction,
        child: Oid,
        parent: Oid,
        deptype: u8,
    ) -> Result<Option<CatalogSnapshot>> {
        // (also a partition pending detach, whatever the snapshot)
        let row = |i: &crate::PgInherits| i.inhrelid == child && i.inhparent == parent;
        if !self.rows.inherits.iter().any(row) {
            return Ok(None);
        }
        let mut rows = self.rows.clone();
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        self.delete_where(x, PG_INHERITS, 2, |v| o(v, 0) == child && o(v, 1) == parent)?;
        rows.inherits
            .retain(|i| !(i.inhrelid == child && i.inhparent == parent));
        let names: HashSet<&str> = (self.columns(parent).iter())
            .filter(|a| !a.attisdropped)
            .map(|a| a.attname.as_str())
            .collect();
        self.update_atts(
            x,
            &mut rows,
            |a| {
                a.attrelid == child
                    && a.attnum > 0
                    && !a.attisdropped
                    && a.attinhcount > 0
                    && names.contains(a.attname.as_str())
            },
            |a, e| {
                e.set("attinhcount", int2(a.attinhcount - 1));
                if a.attinhcount == 1 {
                    e.set("attislocal", boolean(true));
                }
            },
        )?;
        let cons = self.inherited_not_nulls(child, parent);
        let new = self.update::<PgConstraint>(
            x,
            |c| cons.contains(&c.oid) && c.coninhcount > 0,
            |c, e| {
                e.set("coninhcount", int2(c.coninhcount - 1));
                if c.coninhcount == 1 {
                    e.set("conislocal", boolean(true));
                }
            },
        )?;
        swap_in(&mut rows.constraint, new, |r| r.oid);
        // drop_parent_dependency
        self.delete_where(x, PG_DEPEND, 7, |v| {
            o(v, 0) == PG_CLASS
                && o(v, 1) == child
                && v[2].as_ref().is_some_and(|d| d.as_i32() == 0)
                && o(v, 3) == PG_CLASS
                && o(v, 4) == parent
                && v[6].as_ref().is_some_and(|d| d.as_char() == deptype)
        })?;
        Ok(Some(CatalogSnapshot::new(self.db, rows)))
    }

    /// A column's `attinhcount` and `attislocal`.
    pub fn set_column_inheritance(
        &self,
        x: &Transaction,
        relid: Oid,
        attnum: i16,
        inhcount: i16,
        islocal: bool,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        self.update_atts(
            x,
            &mut rows,
            |a| a.attrelid == relid && a.attnum == attnum,
            |_, e| {
                e.set("attinhcount", int2(inhcount));
                e.set("attislocal", boolean(islocal));
            },
        )?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    // --- temp namespaces ---

    /// `InitTempTableNamespace` for proc number `proc`: `pg_temp_N` and
    /// `pg_toast_temp_N`, made if missing (owned by the bootstrap
    /// superuser, no ACL), else emptied of an earlier session's tables.
    /// Returns both OIDs. Assigns an xid even if nothing was written, so
    /// the caller can tell later whether this transaction committed.
    pub fn init_temp_namespace(
        &self,
        x: &Transaction,
        proc: u32,
    ) -> Result<(Oid, Oid, CatalogSnapshot)> {
        x.xid()?;
        let name = format!("pg_temp_{proc}");
        let (nsp, mut cur) = match self.namespace_by_name(&name) {
            Some(n) => {
                let o = n.oid;
                (o, self.drop_relations_in(x, o)?)
            }
            None => self.create_namespace(x, &name)?,
        };
        x.command_counter_increment()?;
        let tname = format!("pg_toast_temp_{proc}");
        let toast = match cur.namespace_by_name(&tname) {
            Some(n) => {
                let o = n.oid;
                cur = cur.drop_relations_in(x, o)?;
                o
            }
            None => {
                let (o, s) = cur.create_namespace(x, &tname)?;
                x.command_counter_increment()?;
                cur = s;
                o
            }
        };
        Ok((nsp, toast, cur))
    }

    /// `NamespaceCreate(name, BOOTSTRAP_SUPERUSERID, isTemp = true)`.
    fn create_namespace(&self, x: &Transaction, name: &str) -> Result<(Oid, CatalogSnapshot)> {
        if self.namespace_by_name(name).is_some() {
            return Err(error!(
                sqlstate::DUPLICATE_SCHEMA,
                "schema \"%s\" already exists", name
            ));
        }
        let w = Writer { snap: self, x };
        let o = self.new_oid(x, |o| self.namespace(o).is_some())?;
        let mut rows = self.rows.clone();
        rows.namespace.push(w.insert_row(vec![
            ("oid", oid(o)),
            ("nspname", self::name(name)),
            ("nspowner", oid(BOOTSTRAP_SUPERUSERID)),
            ("nspacl", None),
        ])?);
        Ok((o, CatalogSnapshot::new(self.db, rows)))
    }

    /// `RemoveTempRelations`: delete everything in namespace `nsp` (the
    /// namespace itself stays) through the shared dependency walk with
    /// DROP_CASCADE, PERFORM_DELETION_INTERNAL | QUIETLY | SKIP_ORIGINAL.
    // matches src/backend/catalog/namespace.c RemoveTempRelations
    pub fn drop_relations_in(&self, x: &Transaction, nsp: Oid) -> Result<CatalogSnapshot> {
        let root = (crate::ddl::PG_NAMESPACE, nsp, 0);
        let (mut plan, _) = self.find_dependent_objects(x, &[root], true)?;
        // SKIP_ORIGINAL; objects owned by extensions go with their extension
        // (SKIP_EXTENSIONS) -- none live in a temp namespace
        plan.objects.retain(|p| p.0 != root);
        if plan.objects.is_empty() {
            return Ok(CatalogSnapshot::new(self.db, self.rows.clone()));
        }
        let cur = self.drop_type_objects(x, &plan)?;
        x.command_counter_increment()?;
        Ok(cur)
    }

    // --- columns ---

    /// `CheckAttributeType`'s self-containment check: a column of type
    /// `typid` in row type `rowtype` must not contain `rowtype` (through
    /// domains, composites, ranges, multiranges or arrays).
    // matches src/backend/catalog/heap.c CheckAttributeType
    pub fn check_not_member_of_itself(&self, rowtype: Oid, typid: Oid) -> Result<()> {
        fn walk(cat: &CatalogSnapshot, t: Oid, containing: &mut Vec<Oid>) -> Result<()> {
            errors::check_stack_depth()?;
            let Some(ty) = cat.typ(t) else {
                return Ok(());
            };
            match ty.typtype {
                b'd' => walk(cat, ty.typbasetype, containing),
                b'c' => {
                    if containing.contains(&t) {
                        return Err(error!(
                            sqlstate::INVALID_TABLE_DEFINITION,
                            "composite type %s cannot be made a member of itself", &ty.typname
                        ));
                    }
                    containing.push(t);
                    for a in cat.columns(ty.typrelid).iter().filter(|a| !a.attisdropped) {
                        walk(cat, a.atttypid, containing)?;
                    }
                    containing.pop();
                    Ok(())
                }
                b'r' => walk(cat, cat.get_range_subtype(t), containing),
                b'm' => walk(cat, cat.get_multirange_range(t), containing),
                _ if ty.typelem != 0 && ty.typlen == -1 => walk(cat, ty.typelem, containing),
                _ => Ok(()),
            }
        }
        walk(self, typid, &mut vec![rowtype])
    }

    /// ADD COLUMN (`ATExecAddColumn`): the pg_attribute row (a new
    /// attribute version; `missing` = the fast default, `StoreAttrMissingVal`),
    /// relnatts, the default and the type/collation dependencies. A NOT
    /// NULL constraint is the caller's next step ([`Self::add_not_null`]).
    /// Returns the new attnum.
    pub fn add_column(
        &self,
        x: &Transaction,
        relid: Oid,
        col: &ColumnDef,
        missing: Option<Datum>,
    ) -> Result<(i16, CatalogSnapshot)> {
        let rel = self.rel_row(relid)?;
        let attnum = rel.relnatts as usize + 1;
        if attnum > MAX_HEAP_ATTRIBUTE_NUMBER {
            return Err(error!(
                sqlstate::TOO_MANY_COLUMNS,
                "tables can have at most %d columns", MAX_HEAP_ATTRIBUTE_NUMBER
            ));
        }
        let attnum = attnum as i16;
        let t = self.typ(col.typid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for type %u", col.typid
            )
        })?;
        if t.typtype == b'p' {
            return Err(error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "column \"%s\" has pseudo-type %s", &col.name, &t.typname
            ));
        }
        self.check_not_member_of_itself(rel.reltype, col.typid)?;
        self.lock_column_type(x, col.typid)?;
        let collation = col.collation.unwrap_or(t.typcollation);
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let version = x.cluster().insert_lsn()?;
        let mut vals = attribute_vals(
            relid,
            &AttRow {
                name: &col.name,
                num: attnum,
                typid: col.typid,
                typmod: col.typmod,
                ndims: col.ndims,
                len: t.typlen,
                byval: t.typbyval,
                align: t.typalign,
                storage: t.typstorage,
                notnull: col.not_null,
                hasdef: col.default.is_some(),
                generated: col.generated,
                collation,
                options: with_version(None, version),
                islocal: col.is_local,
                inhcount: col.inhcount,
                compression: col.compression,
            },
        );
        if let Some(m) = &missing {
            for v in vals.iter_mut() {
                match v.0 {
                    "atthasmissing" => v.1 = boolean(true),
                    "attmissingval" => {
                        v.1 = Some(make_array(
                            col.typid,
                            1,
                            std::slice::from_ref(m),
                            t.typlen,
                            t.typalign,
                        ))
                    }
                    _ => {}
                }
            }
        }
        rows.attribute.push(w.insert_row(vals)?);
        self.update_class(x, &mut rows, relid, |_, e| {
            e.set("relnatts", int2(attnum));
        })?;
        if let Some(adbin) = &col.default {
            let used: HashSet<Oid> = self.rows.attrdef.iter().map(|d| d.oid).collect();
            let def_oid = self.new_oid(x, |o| used.contains(&o))?;
            self.store_default(
                &w,
                &mut rows,
                relid,
                attnum,
                def_oid,
                adbin,
                &col.default_deps,
                col.generated,
            )?;
        }
        let att = (PG_CLASS, relid, attnum as i32);
        w.depend(att, (PG_TYPE, col.typid, 0), b'n')?;
        if collation != 0 && collation != DEFAULT_COLLATION_OID {
            w.depend(att, (crate::ddl::PG_COLLATION, collation, 0), b'n')?;
        }
        Ok((attnum, CatalogSnapshot::new(self.db, rows)))
    }

    /// `StoreAttrDefault`'s pg_attrdef row and dependencies.
    #[allow(clippy::too_many_arguments)]
    fn store_default(
        &self,
        w: &Writer,
        rows: &mut crate::Rows,
        relid: Oid,
        attnum: i16,
        def_oid: Oid,
        adbin: &str,
        deps: &[(Oid, Oid, i32)],
        generated: u8,
    ) -> Result<()> {
        rows.attrdef.push(w.insert_row::<PgAttrdef>(vec![
            ("oid", oid(def_oid)),
            ("adrelid", oid(relid)),
            ("adnum", int2(attnum)),
            ("adbin", text(adbin)),
        ])?);
        w.depend(
            (PG_ATTRDEF, def_oid, 0),
            (PG_CLASS, relid, attnum as i32),
            if generated != 0 { b'i' } else { b'a' },
        )?;
        for &d in deps {
            w.depend((PG_ATTRDEF, def_oid, 0), d, b'n')?;
        }
        Ok(())
    }

    /// Delete pg_depend and pg_description rows of objects `(class, oid,
    /// subid)` (as dependents), as `deleteOneObject` does.
    fn forget_objects(&self, x: &Transaction, objs: &[(Oid, Oid, i32)]) -> Result<()> {
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        let s = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_i32());
        self.delete_where(x, PG_DEPEND, 3, |v| {
            objs.contains(&(o(v, 0), o(v, 1), s(v, 2)))
        })?;
        self.delete_where(x, PG_DESCRIPTION, 3, |v| {
            objs.contains(&(o(v, 1), o(v, 0), s(v, 2)))
        })?;
        Ok(())
    }

    /// Remove the column's default, if any (`RemoveAttrDefault`), without
    /// touching `atthasdef`.
    fn remove_default(
        &self,
        x: &Transaction,
        rows: &mut crate::Rows,
        relid: Oid,
        attnum: i16,
    ) -> Result<bool> {
        let Some(d) = self.attrdef(relid, attnum).map(|d| d.oid) else {
            return Ok(false);
        };
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        self.delete_where(x, PG_ATTRDEF, 1, |v| o(v, 0) == d)?;
        self.forget_objects(x, &[(PG_ATTRDEF, d, 0)])?;
        rows.attrdef.retain(|a| a.oid != d);
        Ok(true)
    }

    /// SET DEFAULT / DROP DEFAULT (`ATExecColumnDefault`): the old default
    /// goes, the new one (cooked `adbin` and what it uses) gets a new OID.
    pub fn set_default(
        &self,
        x: &Transaction,
        relid: Oid,
        attnum: i16,
        new: Option<(&str, &[Dep])>,
    ) -> Result<CatalogSnapshot> {
        let g = self.attribute(relid, attnum).map_or(0, |a| a.attgenerated);
        self.set_default_gen(x, relid, attnum, new, if new.is_some() { g } else { 0 })
    }

    /// [`set_default`](Self::set_default) for a column of generation kind
    /// `generated` (`s`, `v`, or 0 for none): SET EXPRESSION stores the new
    /// expression, DROP EXPRESSION (`new` None, 0) clears `attgenerated`.
    pub fn set_default_gen(
        &self,
        x: &Transaction,
        relid: Oid,
        attnum: i16,
        new: Option<(&str, &[Dep])>,
        generated: u8,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let had = self.remove_default(x, &mut rows, relid, attnum)?;
        let w = Writer { snap: self, x };
        if let Some((adbin, deps)) = new {
            let used: HashSet<Oid> = self.rows.attrdef.iter().map(|d| d.oid).collect();
            let def_oid = self.new_oid(x, |o| used.contains(&o))?;
            self.store_default(
                &w, &mut rows, relid, attnum, def_oid, adbin, deps, generated,
            )?;
        }
        let was_gen = self.attribute(relid, attnum).map_or(0, |a| a.attgenerated);
        if had || new.is_some() || was_gen != generated {
            self.update_atts(
                x,
                &mut rows,
                |a| a.attrelid == relid && a.attnum == attnum,
                |_, e| {
                    e.set("atthasdef", boolean(new.is_some()));
                    e.set("attgenerated", ch(generated));
                },
            )?;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// The NOT NULL constraint of a column (`findNotNullConstraintAttnum`).
    pub fn not_null_constraint(&self, relid: Oid, attnum: i16) -> Option<&PgConstraint> {
        self.constraints_of(relid)
            .find(|c| c.contype == b'n' && c.conkey.as_deref() == Some(&[attnum][..]))
    }

    /// The column has a valid not-null constraint (upstream's
    /// `attnullability == ATTNULLABLE_VALID`): its rows are known not null.
    /// A NOT VALID one keeps `attnotnull`, but old rows may hold nulls.
    pub fn att_not_null_valid(&self, a: &PgAttribute) -> bool {
        a.attnotnull
            && self
                .not_null_constraint(a.attrelid, a.attnum)
                .is_none_or(|c| c.convalidated)
    }

    /// SET NOT NULL (`ATExecSetNotNull`): a pg_constraint `n` row named
    /// `conname` and `attnotnull`. Checking the rows is the caller's.
    pub fn add_not_null(
        &self,
        x: &Transaction,
        relid: Oid,
        attnum: i16,
        conname: &str,
    ) -> Result<CatalogSnapshot> {
        let rel = self.rel_row(relid)?;
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let con_oid = self.new_oid(x, |o| self.constraint(o).is_some())?;
        rows.constraint.push(w.insert_row(not_null_vals(
            con_oid,
            conname,
            rel.relnamespace,
            relid,
            attnum,
            (true, 0),
        ))?);
        w.depend(
            (PG_CONSTRAINT, con_oid, 0),
            (PG_CLASS, relid, attnum as i32),
            b'a',
        )?;
        if self.attribute(relid, attnum).is_some_and(|a| !a.attnotnull) {
            self.update_atts(
                x,
                &mut rows,
                |a| a.attrelid == relid && a.attnum == attnum,
                |_, e| e.set("attnotnull", boolean(true)),
            )?;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// Delete a constraint row and its dependency/comment rows.
    pub(crate) fn remove_constraint(
        &self,
        x: &Transaction,
        rows: &mut crate::Rows,
        con: Oid,
    ) -> Result<()> {
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        self.delete_where(x, PG_CONSTRAINT, 1, |v| o(v, 0) == con)?;
        self.forget_objects(x, &[(PG_CONSTRAINT, con, 0)])?;
        rows.constraint.retain(|c| c.oid != con);
        Ok(())
    }

    /// DROP NOT NULL (`ATExecDropNotNull`): the constraint goes,
    /// `attnotnull` is cleared. `keep_flag`: leave `attnotnull` (ALTER
    /// TYPE drops and re-adds the constraint).
    pub fn drop_not_null(
        &self,
        x: &Transaction,
        relid: Oid,
        attnum: i16,
        keep_flag: bool,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        if let Some(c) = self.not_null_constraint(relid, attnum).map(|c| c.oid) {
            self.remove_constraint(x, &mut rows, c)?;
        }
        if !keep_flag {
            self.update_atts(
                x,
                &mut rows,
                |a| a.attrelid == relid && a.attnum == attnum,
                |_, e| e.set("attnotnull", boolean(false)),
            )?;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// Objects depending on a column other than its default and NOT NULL
    /// constraint, as `(classid, objid, deptype)`.
    pub fn column_dependents(
        &self,
        x: &Transaction,
        relid: Oid,
        attnum: i16,
    ) -> Result<Vec<(Oid, Oid, u8)>> {
        let loc = self.locator(x.cluster(), PG_DEPEND)?;
        let desc = self.tuple_desc(PG_DEPEND);
        let snap = x.snapshot();
        let mut out = Vec::new();
        for t in x.scan(loc, &snap)? {
            let v = t?.deform(x.cluster(), self, &desc)?;
            let g = |i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
            let sub = v[5].as_ref().map_or(0, |d| d.as_i32());
            if (g(3), g(4), sub) == (PG_CLASS, relid, attnum as i32) {
                out.push((g(0), g(1), v[6].as_ref().map_or(0, |d| d.as_char())));
            }
        }
        Ok(out)
    }

    /// DROP COLUMN (`ATExecDropColumn` → `RemoveAttributeById`): the
    /// column's default and NOT NULL constraint go, the attribute is
    /// marked dropped and renamed `........pg.dropped.N........`. Other
    /// dependents (indexes, views, ...) aren't supported yet.
    pub fn drop_column(&self, x: &Transaction, relid: Oid, attnum: i16) -> Result<CatalogSnapshot> {
        // CHECK, PRIMARY KEY and UNIQUE constraints on the column, and the
        // plain indexes using it, depend on it automatically.
        let deps = self.column_dependents(x, relid, attnum)?;
        let mut cons: Vec<Oid> = Vec::new();
        let mut idxs: Vec<Oid> = Vec::new();
        for &(class, obj, _) in &deps {
            if class == PG_CONSTRAINT
                && self.constraint(obj).is_some_and(|k| k.contype != b'n')
                && !cons.contains(&obj)
            {
                cons.push(obj);
            }
            if class == PG_CLASS
                && self
                    .rel(obj)
                    .is_some_and(|r| matches!(r.relkind, b'i' | b'I'))
                && !idxs.contains(&obj)
            {
                idxs.push(obj);
            }
        }
        // extended statistics using the column
        let stxs: Vec<Oid> = (deps.iter())
            .filter(|d| d.0 == crate::PG_STATISTIC_EXT)
            .map(|d| d.1)
            .collect();
        if !stxs.is_empty() {
            let snap = self.drop_statexts(x, &stxs)?;
            x.command_counter_increment()?;
            return snap.drop_column(x, relid, attnum);
        }
        if !cons.is_empty() || !idxs.is_empty() {
            let mut snap = CatalogSnapshot::new(self.db, self.rows.clone());
            for con in cons {
                snap = snap.drop_constraint(x, con)?;
                x.command_counter_increment()?;
            }
            for ix in idxs {
                if snap.rel(ix).is_some() {
                    snap = snap.drop_index(x, ix)?;
                    x.command_counter_increment()?;
                }
            }
            return snap.drop_column(x, relid, attnum);
        }
        let mut rows = self.rows.clone();
        // sequences the column owns (serial, identity) go with it
        let mut owned_seqs = Vec::new();
        for (class, obj, _) in self.column_dependents(x, relid, attnum)? {
            match class {
                PG_CLASS if self.rel(obj).is_some_and(|r| r.relkind == b'S') => {
                    owned_seqs.push(obj);
                }
                PG_ATTRDEF => {
                    self.remove_default(x, &mut rows, relid, attnum)?;
                }
                PG_CONSTRAINT if self.constraint(obj).is_some_and(|c| c.contype == b'n') => {
                    self.remove_constraint(x, &mut rows, obj)?;
                }
                _ => {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "DROP COLUMN of a column with dependent objects in catalog %u is not supported yet",
                        class
                    ));
                }
            }
        }
        self.forget_objects(x, &[(PG_CLASS, relid, attnum as i32)])?;
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        let s = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_i16());
        self.delete_where(x, PG_STATISTIC, 2, |v| {
            o(v, 0) == relid && s(v, 1) == attnum
        })?;
        let dropped = format!("........pg.dropped.{attnum}........");
        self.update_atts(
            x,
            &mut rows,
            |a| a.attrelid == relid && a.attnum == attnum,
            |_, e| {
                e.set("attisdropped", boolean(true));
                e.set("atttypid", oid(0));
                e.set("attnotnull", boolean(false));
                e.set("atthasdef", boolean(false));
                e.set("attgenerated", ch(0));
                e.set("attname", name(&dropped));
                e.set("atthasmissing", boolean(false));
                e.set("attmissingval", None);
                e.set("attstattarget", None);
                e.set("attacl", None);
                let opts = only_version(e.get("attoptions"));
                e.set("attoptions", opts);
                e.set("attfdwoptions", None);
            },
        )?;
        let mut snap = CatalogSnapshot::new(self.db, rows);
        if !owned_seqs.is_empty() {
            x.command_counter_increment()?;
            for seq in owned_seqs {
                snap = snap.drop_table(x, seq)?;
                x.command_counter_increment()?;
            }
        }
        Ok(snap)
    }

    /// RENAME COLUMN (`renameatt_internal`).
    pub fn rename_column(
        &self,
        x: &Transaction,
        relid: Oid,
        attnum: i16,
        newname: &str,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        self.update_atts(
            x,
            &mut rows,
            |a| a.attrelid == relid && a.attnum == attnum,
            |_, e| e.set("attname", name(newname)),
        )?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// RENAME TO (`RenameRelationInternal` + `RenameTypeInternal` of the
    /// row type and its array type).
    pub fn rename_relation(
        &self,
        x: &Transaction,
        relid: Oid,
        newname: &str,
    ) -> Result<CatalogSnapshot> {
        self.rename_relation_skip(x, relid, newname, 0)
    }

    /// [`Self::rename_relation`]; `moved_arr` is the array type already
    /// renamed out of the way (it needs no second rename).
    fn rename_relation_skip(
        &self,
        x: &Transaction,
        relid: Oid,
        newname: &str,
        moved_arr: Oid,
    ) -> Result<CatalogSnapshot> {
        let rel = self.rel_row(relid)?;
        let nsp = rel.relnamespace;
        if self.rel_by_name(newname, nsp).is_some() {
            return Err(error!(
                sqlstate::DUPLICATE_TABLE,
                "relation \"%s\" already exists", newname
            ));
        }
        if let Some(t) = self.typ(rel.reltype) {
            // RenameTypeInternal: an autogenerated array type in the way
            // gets moved aside; anything else is a conflict.
            if let Some(o) = self.typ_by_name(newname, nsp) {
                if o.oid != t.oid
                    && o.typisdefined
                    && let Some(moved) = self.move_array_type_name(x, o.oid, newname, nsp)?
                {
                    return moved.rename_relation_skip(x, relid, newname, o.oid);
                }
                if o.oid != t.oid {
                    return Err(error!(
                        sqlstate::DUPLICATE_OBJECT,
                        "type \"%s\" already exists", newname
                    ));
                }
            }
        }
        let mut rows = self.rows.clone();
        self.update_class(x, &mut rows, relid, |_, e| e.set("relname", name(newname)))?;
        if let Some(t) = self.typ(rel.reltype) {
            let arr = t.typarray;
            let arrname = self.make_array_type_name(newname, nsp);
            self.update_types(x, &mut rows, &[t.oid], |_, e| {
                e.set("typname", name(newname))
            })?;
            if arr != 0 && arr != moved_arr {
                self.update_types(x, &mut rows, &[arr], |_, e| {
                    e.set("typname", name(&arrname))
                })?;
            }
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// SET SCHEMA (`AlterTableNamespaceInternal`): the relation, its row
    /// and array types, its constraints, and its namespace dependency.
    pub fn set_namespace(&self, x: &Transaction, relid: Oid, nsp: Oid) -> Result<CatalogSnapshot> {
        let rel = self.rel_row(relid)?;
        let old = rel.relnamespace;
        let nspname = self.namespace(nsp).map_or("", |n| n.nspname.as_str());
        if self.rel_by_name(&rel.relname, nsp).is_some() {
            return Err(error!(
                sqlstate::DUPLICATE_TABLE,
                "relation \"%s\" already exists in schema \"%s\"", &rel.relname, nspname
            ));
        }
        let types: Vec<Oid> = self
            .typ(rel.reltype)
            .map(|t| [t.oid, t.typarray])
            .into_iter()
            .flatten()
            .filter(|&t| t != 0)
            .collect();
        for &t in &types {
            let tn = &self.typ(t).unwrap().typname;
            if self.typ_by_name(tn, nsp).is_some() {
                return Err(error!(
                    sqlstate::DUPLICATE_OBJECT,
                    "type \"%s\" already exists in schema \"%s\"", tn, nspname
                ));
            }
        }
        let mut rows = self.rows.clone();
        self.update_class(x, &mut rows, relid, |_, e| e.set("relnamespace", oid(nsp)))?;
        self.update_types(x, &mut rows, &types, |_, e| e.set("typnamespace", oid(nsp)))?;
        let new = self.update::<PgConstraint>(
            x,
            |c| c.conrelid == relid && c.connamespace == old,
            |_, e| e.set("connamespace", oid(nsp)),
        )?;
        swap_in(&mut rows.constraint, new, |c| c.oid);
        // changeDependencyFor
        let w = Writer { snap: self, x };
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        let me = (PG_CLASS, relid);
        self.delete_where(x, PG_DEPEND, 5, |v| {
            (o(v, 0), o(v, 1)) == me && (o(v, 3), o(v, 4)) == (PG_NAMESPACE, old)
        })?;
        w.depend((PG_CLASS, relid, 0), (PG_NAMESPACE, nsp, 0), b'n')?;
        // AlterSeqNamespaces: the sequences the table owns come along
        let mut seqs: Vec<Oid> = Vec::new();
        for (dep, refd, ty) in self.all_deps(x)? {
            if dep.0 == PG_CLASS
                && refd.0 == PG_CLASS
                && refd.1 == relid
                && matches!(ty, b'a' | b'i')
                && self
                    .rel(dep.1)
                    .is_some_and(|r| r.relkind == b'S' && r.relnamespace == old)
                && !seqs.contains(&dep.1)
            {
                seqs.push(dep.1);
            }
        }
        for seq in seqs {
            let sname = self.rel(seq).unwrap().relname.clone();
            if self.rel_by_name(&sname, nsp).is_some() {
                return Err(error!(
                    sqlstate::DUPLICATE_TABLE,
                    "relation \"%s\" already exists in schema \"%s\"", &sname, nspname
                ));
            }
            self.update_class(x, &mut rows, seq, |_, e| e.set("relnamespace", oid(nsp)))?;
            self.delete_where(x, PG_DEPEND, 5, |v| {
                (o(v, 0), o(v, 1)) == (PG_CLASS, seq) && (o(v, 3), o(v, 4)) == (PG_NAMESPACE, old)
            })?;
            w.depend((PG_CLASS, seq, 0), (PG_NAMESPACE, nsp, 0), b'n')?;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// OWNER TO (`ATExecChangeOwner`): the relation, its TOAST table and
    /// index, its row and array types, and the owner dependency.
    pub fn change_owner(&self, x: &Transaction, relid: Oid, owner: Oid) -> Result<CatalogSnapshot> {
        let rel = self.rel_row(relid)?;
        if rel.relowner == owner {
            return Ok(CatalogSnapshot::new(self.db, self.rows.clone()));
        }
        let mut rels = vec![relid];
        if rel.reltoastrelid != 0 {
            rels.push(rel.reltoastrelid);
            rels.extend(self.toast_index(rel.reltoastrelid));
        }
        let mut rows = self.rows.clone();
        // The ACL follows the owner (aclnewowner); its role dependencies
        // are adjusted below.
        let old_acl = self.acl(PG_CLASS, relid, 0).cloned();
        let new_acl = old_acl
            .as_ref()
            .map(|a| CatalogSnapshot::aclnewowner(a, rel.relowner, owner));
        let new = self.update::<PgClass>(
            x,
            |r| rels.contains(&r.oid),
            |r, e| {
                e.set("relowner", oid(owner));
                if r.oid == relid
                    && let Some(a) = &new_acl
                {
                    e.set("relacl", Some(crate::acl_to_datum(a)));
                }
            },
        )?;
        swap_in(&mut rows.class, new, |r| r.oid);
        if let (Some(old), Some(new)) = (&old_acl, &new_acl) {
            let strip = |a: &[crate::AclItem], who: Oid| -> Vec<Oid> {
                let mut m = CatalogSnapshot::aclmembers(a);
                m.retain(|&r| r != who);
                m
            };
            self.update_acl_dependencies(
                x,
                PG_CLASS,
                relid,
                0,
                0,
                &strip(old, rel.relowner),
                &strip(new, owner),
            )?;
            rows.acls.insert((PG_CLASS, relid, 0), new.clone());
        }
        let types: Vec<Oid> = self
            .typ(rel.reltype)
            .map(|t| [t.oid, t.typarray])
            .into_iter()
            .flatten()
            .filter(|&t| t != 0)
            .collect();
        // AlterTypeOwnerInternal: a composite type's own ACL follows the
        // owner too, and its pg_type row carries the owner dependency
        let tid = rel.reltype;
        let old_tacl = (rel.relkind == b'c')
            .then(|| self.acl(PG_TYPE, tid, 0).cloned())
            .flatten();
        let new_tacl = old_tacl
            .as_ref()
            .map(|a| CatalogSnapshot::aclnewowner(a, rel.relowner, owner));
        self.update_types(x, &mut rows, &types, |t, e| {
            e.set("typowner", oid(owner));
            if t.oid == tid
                && let Some(a) = &new_tacl
            {
                e.set("typacl", Some(crate::acl_to_datum(a)));
            }
        })?;
        if rel.relkind == b'c' {
            if let (Some(old), Some(new)) = (&old_tacl, &new_tacl) {
                let strip = |a: &[crate::AclItem], who: Oid| -> Vec<Oid> {
                    let mut m = CatalogSnapshot::aclmembers(a);
                    m.retain(|&r| r != who);
                    m
                };
                self.update_acl_dependencies(
                    x,
                    PG_TYPE,
                    tid,
                    0,
                    0,
                    &strip(old, rel.relowner),
                    &strip(new, owner),
                )?;
                rows.acls.insert((PG_TYPE, tid, 0), new.clone());
            }
            let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
            let had = self.scan_raw(x, PG_SHDEPEND, 7)?.iter().any(|v| {
                o(v, 0) == self.db.oid
                    && (o(v, 1), o(v, 2)) == (PG_TYPE, tid)
                    && v[6].as_ref().map_or(0, |d| d.as_char()) == b'o'
            });
            if had {
                self.delete_where(x, PG_SHDEPEND, 7, |v| {
                    o(v, 0) == self.db.oid
                        && (o(v, 1), o(v, 2)) == (PG_TYPE, tid)
                        && v[6].as_ref().map_or(0, |d| d.as_char()) == b'o'
                })?;
                if !is_pinned(PG_AUTHID, owner) {
                    Writer { snap: self, x }.insert(
                        PG_SHDEPEND,
                        vec![
                            ("dbid", oid(self.db.oid)),
                            ("classid", oid(PG_TYPE)),
                            ("objid", oid(tid)),
                            ("objsubid", int4(0)),
                            ("refclassid", oid(PG_AUTHID)),
                            ("refobjid", oid(owner)),
                            ("deptype", ch(b'o')),
                        ],
                    )?;
                }
            }
        }
        // changeDependencyOnOwner (shdepChangeDep); a composite type has
        // none (its pg_type row carries it), nor do indexes and TOAST tables
        if !matches!(rel.relkind, b'c' | b'i' | b'I' | b't') {
            let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
            self.delete_where(x, PG_SHDEPEND, 7, |v| {
                o(v, 0) == self.db.oid
                    && (o(v, 1), o(v, 2)) == (PG_CLASS, relid)
                    && v[6].as_ref().map_or(0, |d| d.as_char()) == b'o'
            })?;
            if !is_pinned(PG_AUTHID, owner) {
                Writer { snap: self, x }.insert(
                    PG_SHDEPEND,
                    vec![
                        ("dbid", oid(self.db.oid)),
                        ("classid", oid(PG_CLASS)),
                        ("objid", oid(relid)),
                        ("objsubid", int4(0)),
                        ("refclassid", oid(PG_AUTHID)),
                        ("refobjid", oid(owner)),
                        ("deptype", ch(b'o')),
                    ],
                )?;
            }
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// SET/RESET (storage parameters): the new `reloptions`.
    pub fn set_reloptions(
        &self,
        x: &Transaction,
        relid: Oid,
        options: &[String],
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        self.update_class(x, &mut rows, relid, |_, e| {
            e.set("reloptions", text_array(options))
        })?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// A relation's `reloptions` items.
    pub fn reloptions(&self, x: &Transaction, relid: Oid) -> Result<Vec<String>> {
        let desc = self.tuple_desc(PgClass::RELID);
        let i = desc.iter().position(|a| a.name == "reloptions").unwrap();
        Ok(self
            .scan_rows::<PgClass>(x)?
            .into_iter()
            .find(|r| r.1.oid == relid)
            .and_then(|r| Vec::<String>::from_datum(r.2[i].as_ref()))
            .unwrap_or_default())
    }

    /// ALTER COLUMN TYPE's catalog part (`ATExecAlterColumnType`): the
    /// attribute (new attribute versions for it and every later column),
    /// its type/collation dependencies, statistics. `rewrite`: the table is
    /// rewritten, so every missing value goes (`RelationClearMissing`); else
    /// this column's is repacked as the new type. The default is the
    /// caller's ([`Self::set_default`]), as is the NOT NULL constraint.
    pub fn alter_column_type(
        &self,
        x: &Transaction,
        relid: Oid,
        attnum: i16,
        t: &ColumnType,
        rewrite: bool,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let mut cur = self;
        let cleared;
        if rewrite && self.attributes(relid).iter().any(|a| a.atthasmissing) {
            self.update_atts(
                x,
                &mut rows,
                |a| a.attrelid == relid && a.atthasmissing,
                |_, e| {
                    e.set("atthasmissing", boolean(false));
                    e.set("attmissingval", None);
                },
            )?;
            x.command_counter_increment()?;
            cleared = CatalogSnapshot::new(self.db, rows.clone());
            cur = &cleared;
        }
        let old = cur
            .attribute(relid, attnum)
            .ok_or_else(|| crate::lookup_failed(relid))?;
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        let s = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_i32());
        let (oldtyp, oldcoll) = (old.atttypid, old.attcollation);
        cur.delete_where(x, PG_DEPEND, 6, |v| {
            (o(v, 0), o(v, 1), s(v, 2)) == (PG_CLASS, relid, attnum as i32)
                && ((o(v, 3), o(v, 4)) == (PG_TYPE, oldtyp)
                    || (o(v, 3), o(v, 4)) == (crate::ddl::PG_COLLATION, oldcoll))
        })?;
        let ty = cur.typ(t.typid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for type %u", t.typid
            )
        })?;
        let version = x.cluster().insert_lsn()?;
        let missing = (!rewrite && old.atthasmissing)
            .then(|| old.missing_value())
            .flatten();
        cur.update_atts(
            x,
            &mut rows,
            |a| a.attrelid == relid && a.attnum >= attnum,
            |a, e| {
                if a.attnum == attnum {
                    if let Some(m) = &missing {
                        let arr =
                            make_array(t.typid, 1, std::slice::from_ref(m), ty.typlen, ty.typalign);
                        e.set("attmissingval", Some(arr));
                    }
                    e.set("atttypid", oid(t.typid));
                    e.set("atttypmod", int4(t.typmod));
                    e.set("attcollation", oid(t.collation));
                    e.set("attndims", int2(t.ndims));
                    e.set("attlen", int2(ty.typlen));
                    e.set("attbyval", boolean(ty.typbyval));
                    e.set("attalign", ch(ty.typalign));
                    e.set("attstorage", ch(ty.typstorage));
                    e.set("attcompression", ch(0));
                }
                let opts = with_version(e.get("attoptions"), version);
                e.set("attoptions", opts);
            },
        )?;
        let w = Writer { snap: cur, x };
        let att = (PG_CLASS, relid, attnum as i32);
        w.depend(att, (PG_TYPE, t.typid, 0), b'n')?;
        if t.collation != 0 && t.collation != DEFAULT_COLLATION_OID {
            w.depend(att, (crate::ddl::PG_COLLATION, t.collation, 0), b'n')?;
        }
        let s2 = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_i16());
        cur.delete_where(x, PG_STATISTIC, 2, |v| {
            o(v, 0) == relid && s2(v, 1) == attnum
        })?;
        // The snapshot's copy of those rows goes too (the planner reads it).
        let mut m = (*rows.statistic.0).clone();
        m.retain(|k, _| (k.0, k.1) != (relid, attnum));
        rows.statistic = crate::Statistics(std::sync::Arc::new(m));
        // Extended statistics using the column: stock rebuilds the objects
        // (ATPostAlterTypeCleanup), which leaves them without data until the
        // next ANALYZE; the old data is for the old type.
        let stxs: Vec<Oid> = (cur.column_dependents(x, relid, attnum)?.iter())
            .filter(|d| d.0 == crate::PG_STATISTIC_EXT)
            .map(|d| d.1)
            .collect();
        if !stxs.is_empty() {
            cur.delete_where(x, crate::PG_STATISTIC_EXT_DATA, 1, |v| {
                stxs.contains(&o(v, 0))
            })?;
            let mut m = (*rows.statext_data.0).clone();
            m.retain(|k, _| !stxs.contains(&k.0));
            rows.statext_data = crate::StatExtData(std::sync::Arc::new(m));
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    // --- new files: TRUNCATE and table rewrites ---

    /// The TOAST index of a TOAST table.
    fn toast_index(&self, toast: Oid) -> Option<Oid> {
        let want = format!("{}_index", self.rel(toast)?.relname);
        let nsp = self.rel(toast)?.relnamespace;
        (self.rows.class.iter())
            .find(|r| r.relkind == b'i' && r.relnamespace == nsp && r.relname == want)
            .map(|r| r.oid)
    }

    /// `RelationSetNewRelfilenumber`: a new, empty file for `relid`
    /// (dropped at abort; the old one goes at commit) and its pg_class
    /// row updated. An index gets its empty btree (`reindex_index`).
    pub(crate) fn set_new_relfilenode(
        &self,
        x: &Transaction,
        rows: &mut crate::Rows,
        relid: Oid,
    ) -> Result<NewStorage> {
        self.set_new_relfilenode_in(x, rows, relid, None)
    }

    /// [`Self::set_new_relfilenode`] that also moves the relation to
    /// tablespace `spc` (0: the database's default), REINDEX (TABLESPACE).
    pub(crate) fn set_new_relfilenode_in(
        &self,
        x: &Transaction,
        rows: &mut crate::Rows,
        relid: Oid,
        spc: Option<Oid>,
    ) -> Result<NewStorage> {
        let rel = self.rel_row(relid)?.clone();
        let old = self.locator(x.cluster(), relid)?;
        let upgrade = x.binary_upgrade().is_some();
        let new_rel = if upgrade {
            // matches src/backend/utils/cache/relcache.c RelationSetNewRelfilenumber
            let n = match rel.relkind {
                b'i' => {
                    let msg = "index relfilenumber value not set when in binary upgrade mode";
                    crate::ddl::upgrade_next(x, |b| &b.index_relfilenumber, msg)?
                }
                b'r' => {
                    let msg = "heap relfilenumber value not set when in binary upgrade mode";
                    crate::ddl::upgrade_next(x, |b| &b.heap_relfilenumber, msg)?
                }
                _ => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "unexpected request for new relfilenumber in binary upgrade mode"
                    ));
                }
            };
            x.drop_storage_now(old)?;
            n.unwrap_or(0)
        } else {
            self.new_relfilenode(x, old.backend)?
        };
        let new = RelFileLocator {
            rel: new_rel,
            spc: spc.map_or(old.spc, |s| if s == 0 { self.db.tablespace } else { s }),
            ..old
        };
        self.create_rel_storage(x, new, rel.relpersistence)?;
        let index = rel.relkind == b'i';
        // SSI locks name the file: carry them to the new one (an index's
        // to its heap, reindex_index)
        let heap = match self.index(relid) {
            Some(i) => self.locator(x.cluster(), i.indrelid)?,
            None => new,
        };
        storage::predicate::transfer_to_heap(x.cluster(), &old, &heap);
        let am = self.am_kind(rel.relam);
        if index && am == storage::gin::GIN_AM_OID {
            storage::gin::build::build_empty(x.cluster(), new, storage::Fork::Main)?;
            if rel.relpersistence == b'u' {
                storage::gin::build::build_empty(x.cluster(), new, storage::Fork::Init)?;
            }
        } else if index && am == storage::hash::HASH_AM_OID {
            // ponytail: 2 buckets; stock reindexes with estimate_rel_size (10
            // pages x density) buckets. Size from the estimate if layouts must match.
            let ix = self.hash_index(relid, new);
            storage::hash::insert::build_empty(x, &ix, storage::Fork::Main)?;
            if rel.relpersistence == b'u' {
                storage::hash::insert::build_empty(x, &ix, storage::Fork::Init)?;
            }
        } else if index && am == storage::brin::BRIN_AM_OID {
            // brinbuild of the empty table
            let ix = storage::brin::BrinIndex {
                loc: new,
                name: rel.relname.clone(),
            };
            let ppr = self.brin_pages_per_range(relid);
            let natts = self.index(relid).map_or(1, |i| i.indnkeyatts as usize);
            storage::brin::build_empty_table(x, &ix, ppr, natts)?;
            if rel.relpersistence == b'u' {
                storage::brin::build_empty(x.cluster(), new, storage::Fork::Init, ppr)?;
            }
        } else if index && am == crate::EXT_AM_KIND {
            // an extension's: the caller builds it (ambuild, ambuildempty)
        } else if index && am == storage::spgist::SPGIST_AM_OID {
            storage::spgist::insert::build_empty(x.cluster(), new, storage::Fork::Main)?;
            if rel.relpersistence == b'u' {
                storage::spgist::insert::build_empty(x.cluster(), new, storage::Fork::Init)?;
            }
        } else if index && am == storage::gist::GIST_AM_OID {
            storage::gist::build::build_empty(x.cluster(), new, storage::Fork::Main)?;
            if rel.relpersistence == b'u' {
                storage::gist::build::build_empty(x.cluster(), new, storage::Fork::Init)?;
            }
        } else if index {
            build_empty_btree(
                x.cluster(),
                new,
                rel.relpersistence,
                self.index_allequalimage(relid),
            )?;
        }
        let (xmin, mxid) = if index {
            (0, 0)
        } else {
            (x.snapshot().xmin, x.cluster().oldest_multixact())
        };
        // A mapped relation's new file goes in the relation map instead.
        let mapped = rel.relfilenode == 0;
        if mapped {
            self.map_relation(x, rows, &rel, new_rel)?;
        }
        self.update_class(x, rows, relid, |_, e| {
            if !mapped {
                e.set("relfilenode", oid(new_rel));
            }
            if let Some(s) = spc {
                e.set("reltablespace", oid(s));
            }
            // index_update_stats leaves a never-counted index at -1.
            e.set("relpages", int4(0));
            e.set("reltuples", Some(Datum::from_f32(-1.0)));
            e.set("relallvisible", int4(0));
            e.set("relallfrozen", int4(0));
            e.set("relfrozenxid", oid(xmin));
            e.set("relminmxid", oid(mxid));
        })?;
        if !upgrade {
            x.drop_storage(old);
        }
        Ok(NewStorage { old, new })
    }

    /// `index_create` with `oldNumber` (ALTER TYPE's `TryReuseIndex`):
    /// the re-made, unbuilt `index` takes over the dropped index's file
    /// `old`, which then stays; the file made for `index` goes at commit.
    pub fn adopt_index_file(
        &self,
        x: &Transaction,
        index: Oid,
        old: RelFileLocator,
    ) -> Result<CatalogSnapshot> {
        let new = self.locator(x.cluster(), index)?;
        let mut rows = self.rows.clone();
        self.update_class(x, &mut rows, index, |_, e| {
            e.set("relfilenode", oid(old.rel))
        })?;
        x.drop_storage(new);
        x.preserve_storage(old);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `RelationMapUpdateMap`: mapped relation `rel` gets file `node`,
    /// seen by snapshots built from `rows` until we commit and by everyone
    /// after.
    fn map_relation(
        &self,
        x: &Transaction,
        rows: &mut crate::Rows,
        rel: &PgClass,
        node: Oid,
    ) -> Result<()> {
        x.relmap_update((!rel.relisshared).then_some(self.db), rel.oid, node)?;
        rows.relmap_xid = x.xid()?;
        Ok(())
    }

    /// TRUNCATE of a table made in an earlier transaction
    /// (`ExecuteTruncateGuts`): new files for it, its TOAST table and the
    /// TOAST index, then its indexes (`reindex_relation`), in that order.
    pub fn truncate_new_files(&self, x: &Transaction, relid: Oid) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        self.set_new_relfilenode(x, &mut rows, relid)?;
        let toast = self.rel_row(relid)?.reltoastrelid;
        if toast != 0 {
            self.set_new_relfilenode(x, &mut rows, toast)?;
            if let Some(i) = self.toast_index(toast) {
                self.set_new_relfilenode(x, &mut rows, i)?;
            }
        }
        let indexes: Vec<Oid> = self.indexes_of(relid).map(|i| i.indexrelid).collect();
        for i in indexes {
            self.set_new_relfilenode(x, &mut rows, i)?;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `heap_truncate_one_rel`: empty a table made in this transaction (or
    /// an ON COMMIT DELETE ROWS one) in place, with its TOAST table; the
    /// TOAST index gets its empty btree back.
    pub fn truncate_in_place(&self, x: &Transaction, relid: Oid) -> Result<()> {
        // matches src/backend/catalog/heap.c heap_truncate_one_rel:
        // partitioned tables have no storage
        if self.rel_row(relid)?.relkind == b'p' {
            return Ok(());
        }
        let c = x.cluster();
        x.truncate_storage(self.locator(c, relid)?)?;
        let toast = self.rel_row(relid)?.reltoastrelid;
        if toast != 0 {
            x.truncate_storage(self.locator(c, toast)?)?;
            if let Some(i) = self.toast_index(toast) {
                let loc = self.locator(c, i)?;
                x.truncate_storage(loc)?;
                heapam::init_block(c, loc, storage::Fork::Main, |p| btree_metapage(p, true))?;
            }
        }
        for i in self.indexes_of(relid) {
            let loc = self.locator(c, i.indexrelid)?;
            x.truncate_storage(loc)?;
            // an extension's access method: the caller builds it (ambuild)
            if self.rel_am(i.indexrelid) == crate::EXT_AM_KIND {
                continue;
            }
            let all = self.index_allequalimage(i.indexrelid);
            heapam::init_block(c, loc, storage::Fork::Main, |p| btree_metapage(p, all))?;
        }
        Ok(())
    }

    /// A table rewrite's catalog side (`make_new_heap` + `finish_heap_swap`
    /// without swapping TOAST by content): the transient table's OIDs (its
    /// relation, which becomes the new relfilenode, array and row types,
    /// TOAST table and index), a new TOAST table `pg_toast_<relid>` if the
    /// current columns need one, the old TOAST table dropped. The caller
    /// copies the rows from `old` to `new`.
    pub fn rewrite_table(
        &self,
        x: &Transaction,
        relid: Oid,
    ) -> Result<(NewStorage, CatalogSnapshot)> {
        let frozen = (x.snapshot().xmin, x.cluster().oldest_multixact());
        self.rewrite_table_frozen(x, relid, frozen)
    }

    /// [`Self::rewrite_table`] whose new file holds rows of xids from
    /// `frozen` (relfrozenxid, relminmxid) on: CLUSTER / VACUUM FULL keep
    /// the rows' xmins (repack.c copy_table_data's `FreezeXid`).
    pub fn rewrite_table_frozen(
        &self,
        x: &Transaction,
        relid: Oid,
        frozen: (u32, u32),
    ) -> Result<(NewStorage, CatalogSnapshot)> {
        let rel = self.rel_row(relid)?.clone();
        let old = self.locator(x.cluster(), relid)?;
        let backend = old.backend;
        let transient = self.new_relfilenode(x, backend)?;
        let type_used = |o| self.typ(o).is_some();
        let a = self.new_oid(x, type_used)?;
        self.new_oid(x, |o| type_used(o) || o == a)?;
        let new = RelFileLocator {
            rel: transient,
            ..old
        };
        self.create_rel_storage(x, new, rel.relpersistence)?;
        // TransferPredicateLocksToHeapRelation: the rows get new ctids
        storage::predicate::transfer_to_heap(x.cluster(), &old, &new);
        if relid < storage::xact::FIRST_NORMAL_OBJECT_ID {
            return self.rewrite_catalog(x, &rel, NewStorage { old, new }, frozen);
        }
        let cols: Vec<&PgAttribute> = self
            .columns(relid)
            .iter()
            .filter(|c| !c.attisdropped)
            .collect();
        let atts: Vec<Attr> = cols.iter().map(|c| c.attr()).collect();
        let typmods: Vec<i32> = cols.iter().map(|c| c.atttypmod).collect();
        let encoding = self.database(self.db.oid).map_or(6, |d| d.encoding);
        let toast = if needs_toast_table(&atts, &typmods, encoding) {
            let t = self.new_relfilenode(x, backend)?;
            Some((t, self.new_relfilenode(x, backend)?))
        } else {
            None
        };
        let toast_opts = (self.rel(rel.reltoastrelid))
            .and_then(|r| r.reloptions.clone())
            .unwrap_or_default();
        // Drop the old TOAST table and index.
        let mut cur = CatalogSnapshot::new(self.db, self.rows.clone());
        if rel.reltoastrelid != 0 {
            cur = cur.drop_toast(x, rel.reltoastrelid)?;
        }
        let mut rows = cur.rows.clone();
        let (xmin, mxid) = (x.snapshot().xmin, x.cluster().oldest_multixact());
        if let Some((t, i)) = toast {
            let nt = NewToast {
                oid: t,
                files: [t, i],
                am: rel.relam,
                index: i,
                namespace: cur.toast_namespace_for(rel.relnamespace),
                owner: rel.relowner,
                persistence: rel.relpersistence,
                frozenxid: xmin,
                minmxid: mxid,
                options: toast_opts,
                tablespace: rel.reltablespace,
            };
            cur.create_toast(&Writer { snap: &cur, x }, &mut rows, relid, &nt, backend)?;
        }
        cur.update_class(x, &mut rows, relid, |_, e| {
            e.set("relfilenode", oid(transient));
            e.set("reltoastrelid", oid(toast.map_or(0, |t| t.0)));
            e.set("relpages", int4(0));
            e.set("reltuples", Some(Datum::from_f32(-1.0)));
            e.set("relallvisible", int4(0));
            e.set("relallfrozen", int4(0));
            e.set("relfrozenxid", oid(frozen.0));
            e.set("relminmxid", oid(frozen.1));
        })?;
        // finish_heap_swap: the rewritten rows hold every value.
        cur.update_atts(
            x,
            &mut rows,
            |a| a.attrelid == relid && a.atthasmissing,
            |_, e| {
                e.set("atthasmissing", boolean(false));
                e.set("attmissingval", None);
            },
        )?;
        x.drop_storage(old);
        Ok((NewStorage { old, new }, CatalogSnapshot::new(self.db, rows)))
    }

    /// [`Self::rewrite_table`] of a system catalog (CLUSTER / VACUUM FULL),
    /// as repack.c `swap_relation_files` does it: the TOAST table is
    /// swapped by content (it and its index keep their OIDs and get new
    /// files, `make_new_heap`'s OIDs for them), a mapped catalog gets its
    /// new file through the relation map, and pg_class's own row is left
    /// alone (`target_is_pg_class`: it would be updated in the old file).
    /// Missing attribute values stay (catalogs have none).
    fn rewrite_catalog(
        &self,
        x: &Transaction,
        rel: &PgClass,
        st: NewStorage,
        frozen: (u32, u32),
    ) -> Result<(NewStorage, CatalogSnapshot)> {
        let mut rows = self.rows.clone();
        if rel.reltoastrelid != 0 {
            self.set_new_relfilenode(x, &mut rows, rel.reltoastrelid)?;
            if let Some(i) = self.toast_index(rel.reltoastrelid) {
                self.set_new_relfilenode(x, &mut rows, i)?;
            }
        }
        let mapped = rel.relfilenode == 0;
        if mapped {
            self.map_relation(x, &mut rows, rel, st.new.rel)?;
        }
        if rel.oid != PG_CLASS {
            let (xmin, mxid) = frozen;
            self.update_class(x, &mut rows, rel.oid, |_, e| {
                if !mapped {
                    e.set("relfilenode", oid(st.new.rel));
                }
                e.set("relpages", int4(0));
                e.set("reltuples", Some(Datum::from_f32(-1.0)));
                e.set("relallvisible", int4(0));
                e.set("relallfrozen", int4(0));
                e.set("relfrozenxid", oid(xmin));
                e.set("relminmxid", oid(mxid));
            })?;
        }
        x.drop_storage(st.old);
        Ok((st, CatalogSnapshot::new(self.db, rows)))
    }

    /// Whether the live columns of `relid` may need TOAST.
    fn needs_toast(&self, relid: Oid) -> bool {
        let cols: Vec<&PgAttribute> = self
            .columns(relid)
            .iter()
            .filter(|c| !c.attisdropped)
            .collect();
        let atts: Vec<Attr> = cols.iter().map(|c| c.attr()).collect();
        let typmods: Vec<i32> = cols.iter().map(|c| c.atttypmod).collect();
        let encoding = self.database(self.db.oid).map_or(6, |d| d.encoding);
        needs_toast_table(&atts, &typmods, encoding)
    }

    /// `AlterTableCreateToastTable` after ALTER TABLE's catalog changes:
    /// a TOAST table if the table has none and now needs one.
    pub fn ensure_toast(&self, x: &Transaction, relid: Oid) -> Result<Option<CatalogSnapshot>> {
        let rel = self.rel_row(relid)?.clone();
        // toasting.c needs_toast_table: never a shared relation or a
        // catalog (IsCatalogRelationOid) after bootstrap
        if rel.reltoastrelid != 0
            || rel.relisshared
            || relid < storage::xact::FIRST_UNPINNED_OBJECT_ID
        {
            return Ok(None);
        }
        let backend = self.locator(x.cluster(), relid)?.backend;
        let Some(([t, i], files)) = self.toast_oids(x, backend, self.needs_toast(relid))? else {
            return Ok(None);
        };
        let mut rows = self.rows.clone();
        let nt = NewToast {
            oid: t,
            files,
            am: rel.relam,
            index: i,
            namespace: self.toast_namespace_for(rel.relnamespace),
            owner: rel.relowner,
            persistence: rel.relpersistence,
            frozenxid: x.snapshot().xmin,
            minmxid: x.cluster().oldest_multixact(),
            options: Vec::new(),
            tablespace: rel.reltablespace,
        };
        self.create_toast(&Writer { snap: self, x }, &mut rows, relid, &nt, backend)?;
        self.update_class(x, &mut rows, relid, |_, e| e.set("reltoastrelid", oid(t)))?;
        Ok(Some(CatalogSnapshot::new(self.db, rows)))
    }

    /// Delete a TOAST table, its index, and their rows.
    fn drop_toast(&self, x: &Transaction, toast: Oid) -> Result<CatalogSnapshot> {
        let mut rels = vec![toast];
        rels.extend(self.toast_index(toast));
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        for r in &rels {
            x.drop_storage(self.locator(x.cluster(), *r)?);
        }
        self.delete_where(x, PG_CLASS, 1, |v| rels.contains(&o(v, 0)))?;
        self.delete_where(x, PG_ATTRIBUTE, 1, |v| rels.contains(&o(v, 0)))?;
        self.delete_where(x, PG_INDEX, 1, |v| rels.contains(&o(v, 0)))?;
        self.delete_where(x, PG_DEPEND, 5, |v| {
            (o(v, 0) == PG_CLASS && rels.contains(&o(v, 1)))
                || (o(v, 3) == PG_CLASS && rels.contains(&o(v, 4)))
        })?;
        let mut rows = self.rows.clone();
        rows.class.retain(|c| !rels.contains(&c.oid));
        rows.attribute.retain(|a| !rels.contains(&a.attrelid));
        rows.index.retain(|i| !rels.contains(&i.indexrelid));
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}

// --- ALTER TYPE: owner and schema (typecmds.c) --------------------------------

impl CatalogSnapshot {
    /// `AlterTypeOwner_oid`: `typ` (a composite type's relation too, with
    /// its array type, or a range's multirange) and its owner dependency.
    pub fn set_type_owner(&self, x: &Transaction, typ: Oid, owner: Oid) -> Result<CatalogSnapshot> {
        let t = self.typ(typ).ok_or_else(|| crate::lookup_failed(typ))?;
        let (typtype, typrelid) = (t.typtype, t.typrelid);
        let cur = if typtype == b'c' {
            self.change_owner(x, typrelid, owner)?
        } else {
            let mut ids = vec![typ];
            ids.extend(Some(t.typarray).filter(|&a| a != 0));
            if typtype == b'r'
                && let Some(r) = self.rows.range.iter().find(|r| r.rngtypid == typ)
            {
                ids.push(r.rngmultitypid);
                ids.extend((self.typ(r.rngmultitypid).map(|m| m.typarray)).filter(|&a| a != 0));
            }
            let mut rows = self.rows.clone();
            for id in ids {
                let old = self
                    .typ(id)
                    .ok_or_else(|| crate::lookup_failed(id))?
                    .typowner;
                let old_acl = self.acl(PG_TYPE, id, 0).cloned();
                let new_acl = old_acl
                    .as_ref()
                    .map(|a| CatalogSnapshot::aclnewowner(a, old, owner));
                self.update_types(x, &mut rows, &[id], |_, e| {
                    e.set("typowner", oid(owner));
                    if let Some(a) = &new_acl {
                        e.set("typacl", Some(crate::acl_to_datum(a)));
                    }
                })?;
                if let (Some(o), Some(n)) = (&old_acl, &new_acl) {
                    let strip = |a: &[crate::AclItem], who: Oid| -> Vec<Oid> {
                        let mut m = CatalogSnapshot::aclmembers(a);
                        m.retain(|&r| r != who);
                        m
                    };
                    self.update_acl_dependencies(
                        x,
                        PG_TYPE,
                        id,
                        0,
                        0,
                        &strip(o, old),
                        &strip(n, owner),
                    )?;
                    rows.acls.insert((PG_TYPE, id, 0), n.clone());
                }
            }
            CatalogSnapshot::new(self.db, rows)
        };
        // changeDependencyOnOwner
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        self.delete_where(x, PG_SHDEPEND, 7, |v| {
            o(v, 0) == self.db.oid
                && (o(v, 1), o(v, 2)) == (PG_TYPE, typ)
                && v[6].as_ref().map_or(0, |d| d.as_char()) == b'o'
        })?;
        if !is_pinned(PG_AUTHID, owner) {
            Writer { snap: self, x }.insert(
                PG_SHDEPEND,
                vec![
                    ("dbid", oid(self.db.oid)),
                    ("classid", oid(PG_TYPE)),
                    ("objid", oid(typ)),
                    ("objsubid", int4(0)),
                    ("refclassid", oid(PG_AUTHID)),
                    ("refobjid", oid(owner)),
                    ("deptype", ch(b'o')),
                ],
            )?;
        }
        Ok(cur)
    }

    /// `AlterTypeNamespaceInternal` (after the caller's checks): `typ` and
    /// its array type in `nsp`; a composite type's relation and constraints
    /// go along, a domain's constraints too.
    pub fn set_type_namespace(
        &self,
        x: &Transaction,
        typ: Oid,
        nsp: Oid,
    ) -> Result<CatalogSnapshot> {
        let t = self.typ(typ).ok_or_else(|| crate::lookup_failed(typ))?;
        let (old, typtype, typrelid, arr) = (t.typnamespace, t.typtype, t.typrelid, t.typarray);
        if old == nsp {
            return Ok(CatalogSnapshot::new(self.db, self.rows.clone()));
        }
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        let w = Writer { snap: self, x };
        if typtype == b'c' {
            let cur = self.set_namespace(x, typrelid, nsp)?;
            self.delete_where(x, PG_DEPEND, 5, |v| {
                (o(v, 0), o(v, 1)) == (PG_TYPE, typ) && (o(v, 3), o(v, 4)) == (PG_NAMESPACE, old)
            })?;
            w.depend((PG_TYPE, typ, 0), (PG_NAMESPACE, nsp, 0), b'n')?;
            return Ok(cur);
        }
        let mut rows = self.rows.clone();
        let ids: Vec<Oid> = [typ, arr].into_iter().filter(|&i| i != 0).collect();
        self.update_types(x, &mut rows, &ids, |_, e| e.set("typnamespace", oid(nsp)))?;
        if typtype == b'd' {
            let new = self.update::<PgConstraint>(
                x,
                |c| c.contypid == typ && c.connamespace == old,
                |_, e| e.set("connamespace", oid(nsp)),
            )?;
            swap_in(&mut rows.constraint, new, |c| c.oid);
        }
        self.delete_where(x, PG_DEPEND, 5, |v| {
            (o(v, 0), o(v, 1)) == (PG_TYPE, typ) && (o(v, 3), o(v, 4)) == (PG_NAMESPACE, old)
        })?;
        w.depend((PG_TYPE, typ, 0), (PG_NAMESPACE, nsp, 0), b'n')?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}
