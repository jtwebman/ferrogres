//! `pg_extension` rows and extension membership (`pg_depend` type `e`),
//! the catalog side of commands/extension.c and catalog/pg_depend.c
//! (`recordDependencyOnCurrentExtension`, `getExtensionOfObject`).
//!
//! Membership is recorded in one go at the end of a script
//! ([`CatalogSnapshot::adopt_extension_members`]) instead of by each
//! object-creating command: everything the script created is an object
//! that was not a dependent in `pg_depend` (or a schema) when it started.

use crate::ddl::{PG_DEPEND, PG_NAMESPACE, Vals, Writer, boolean, name, oid, text};
use crate::opcmds::{owner_dep, replace};
use crate::{CatalogSnapshot, ObjAddr, PgExtension};
use errors::Result;
use std::collections::HashSet;
use storage::{Oid, Transaction};
use types::Datum;

pub const PG_EXTENSION: Oid = 3079;

fn o(v: &[Option<Datum>], i: usize) -> Oid {
    v[i].as_ref().map_or(0, |d| d.as_oid())
}

impl CatalogSnapshot {
    /// EXTENSIONNAME
    pub fn extension_by_name(&self, name: &str) -> Option<&PgExtension> {
        self.rows.extension.iter().find(|e| e.extname == name)
    }

    /// EXTENSIONOID
    pub fn extension_by_oid(&self, id: Oid) -> Option<&PgExtension> {
        self.rows.extension.iter().find(|e| e.oid == id)
    }

    /// `InsertExtensionTuple`: the row and its dependencies on the owner,
    /// the schema and the extensions it `requires`.
    pub fn extension_insert(
        &self,
        x: &Transaction,
        e: &PgExtension,
        requires: &[Oid],
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.extension_by_oid(i).is_some())?;
        let row: PgExtension = w.insert_row(vec![
            ("oid", oid(id)),
            ("extname", name(&e.extname)),
            ("extowner", oid(e.extowner)),
            ("extnamespace", oid(e.extnamespace)),
            ("extrelocatable", boolean(e.extrelocatable)),
            ("extversion", text(&e.extversion)),
            ("extconfig", None),
            ("extcondition", None),
        ])?;
        owner_dep(&w, PG_EXTENSION, id, e.extowner)?;
        w.depend(
            (PG_EXTENSION, id, 0),
            (PG_NAMESPACE, e.extnamespace, 0),
            b'n',
        )?;
        for &r in requires {
            w.depend((PG_EXTENSION, id, 0), (PG_EXTENSION, r, 0), b'n')?;
        }
        let mut rows = self.rows.clone();
        rows.extension.push(row);
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `AlterExtensionOwner_internal` (REASSIGN OWNED): the new owner and
    /// the dependency on it.
    pub fn change_extension_owner(
        &self,
        x: &Transaction,
        id: Oid,
        owner: Oid,
    ) -> Result<CatalogSnapshot> {
        let new =
            self.update::<PgExtension>(x, |e| e.oid == id, |_, e| e.set("extowner", oid(owner)))?;
        let mut rows = self.rows.clone();
        crate::tablecmds::swap_in(&mut rows.extension, new, |e| e.oid);
        self.delete_where(x, crate::ddl::PG_SHDEPEND, 7, |v| {
            o(v, 0) == self.db.oid
                && o(v, 1) == PG_EXTENSION
                && o(v, 2) == id
                && v[6].as_ref().map(|d| d.as_char()) == Some(b'o')
        })?;
        owner_dep(&Writer { snap: self, x }, PG_EXTENSION, id, owner)?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `binary_upgrade_create_empty_extension`'s `extconfig` and
    /// `extcondition`, as the old cluster had them.
    pub fn extension_set_config(
        &self,
        x: &Transaction,
        id: Oid,
        config: Option<Datum>,
        condition: Option<Datum>,
    ) -> Result<CatalogSnapshot> {
        self.extension_update(
            x,
            id,
            vec![("extconfig", config), ("extcondition", condition)],
        )
    }

    /// Overwrite columns of the `pg_extension` row `id`.
    fn extension_update(&self, x: &Transaction, id: Oid, vals: Vals) -> Result<CatalogSnapshot> {
        let row: PgExtension = self.update_catalog_row(x, PG_EXTENSION, id, &vals)?;
        let mut rows = self.rows.clone();
        replace(&mut rows.extension, |e| e.oid == id, row);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `ApplyExtensionUpdates`' change of `extversion` and `extrelocatable`.
    pub fn extension_set_version(
        &self,
        x: &Transaction,
        id: Oid,
        version: &str,
        relocatable: bool,
    ) -> Result<CatalogSnapshot> {
        self.extension_update(
            x,
            id,
            vec![
                ("extversion", text(version)),
                ("extrelocatable", boolean(relocatable)),
            ],
        )
    }

    /// Replace the extension's dependencies on the extensions it
    /// `requires`.
    pub fn extension_set_requires(&self, x: &Transaction, id: Oid, requires: &[Oid]) -> Result<()> {
        self.delete_where(x, PG_DEPEND, 7, |v| {
            o(v, 0) == PG_EXTENSION
                && o(v, 1) == id
                && o(v, 3) == PG_EXTENSION
                && v[6].as_ref().map(|d| d.as_char()) == Some(b'n')
        })?;
        let w = Writer { snap: self, x };
        for &r in requires {
            w.depend((PG_EXTENSION, id, 0), (PG_EXTENSION, r, 0), b'n')?;
        }
        Ok(())
    }

    /// `AlterExtensionNamespace`'s change of the extension's schema.
    pub fn extension_set_schema(
        &self,
        x: &Transaction,
        id: Oid,
        nsp: Oid,
    ) -> Result<CatalogSnapshot> {
        let snap = self.extension_update(x, id, vec![("extnamespace", oid(nsp))])?;
        self.delete_where(x, PG_DEPEND, 7, |v| {
            o(v, 0) == PG_EXTENSION && o(v, 1) == id && o(v, 3) == PG_NAMESPACE
        })?;
        Writer { snap: &snap, x }.depend((PG_EXTENSION, id, 0), (PG_NAMESPACE, nsp, 0), b'n')?;
        Ok(snap)
    }

    /// The `(dependent, extension)` pairs of all `e` dependencies.
    fn ext_deps(&self, x: &Transaction) -> Result<Vec<(ObjAddr, Oid)>> {
        let desc = self.tuple_desc(PG_DEPEND);
        let snap = x.snapshot();
        let mut out = Vec::new();
        for t in x.scan(self.locator(x.cluster(), PG_DEPEND)?, &snap)? {
            let v = t?.deform(x.cluster(), self, &desc)?;
            if o(&v, 3) == PG_EXTENSION && v[6].as_ref().map(|d| d.as_char()) == Some(b'e') {
                let sub = v[2].as_ref().map_or(0, |d| d.as_i32());
                out.push(((o(&v, 0), o(&v, 1), sub), o(&v, 4)));
            }
        }
        Ok(out)
    }

    /// `getExtensionOfObject`.
    pub fn extension_of_object(&self, x: &Transaction, obj: ObjAddr) -> Result<Option<Oid>> {
        // by pg_depend_depender_index
        let loc = self.locator(x.cluster(), PG_DEPEND)?;
        let rows = self.select_via(
            x,
            loc,
            PG_DEPEND,
            7,
            &[(&[1, 2], vec![vec![obj.0, obj.1]])],
            |v| {
                (o(v, 0), o(v, 1), v[2].as_ref().map_or(0, |d| d.as_i32())) == obj
                    && o(v, 3) == PG_EXTENSION
                    && v[6].as_ref().map(|d| d.as_char()) == Some(b'e')
            },
        )?;
        Ok(rows.first().map(|(_, v)| o(v, 4)))
    }

    /// The members of extension `ext`, in `pg_depend` order.
    pub fn extension_members(&self, x: &Transaction, ext: Oid) -> Result<Vec<ObjAddr>> {
        Ok(self
            .ext_deps(x)?
            .into_iter()
            .filter(|d| d.1 == ext)
            .map(|d| d.0)
            .collect())
    }

    /// `ALTER EXTENSION ... ADD`: record `obj` as a member.
    pub fn extension_add_member(&self, x: &Transaction, ext: Oid, obj: ObjAddr) -> Result<()> {
        Writer { snap: self, x }.depend(obj, (PG_EXTENSION, ext, 0), b'e')
    }

    /// `ALTER EXTENSION ... DROP`: `obj` is no longer a member.
    pub fn extension_drop_member(&self, x: &Transaction, ext: Oid, obj: ObjAddr) -> Result<()> {
        self.delete_where(x, PG_DEPEND, 7, |v| {
            (o(v, 0), o(v, 1), v[2].as_ref().map_or(0, |d| d.as_i32())) == obj
                && o(v, 3) == PG_EXTENSION
                && o(v, 4) == ext
                && v[6].as_ref().map(|d| d.as_char()) == Some(b'e')
        })?;
        Ok(())
    }

    /// `ALTER ... [NO] DEPENDS ON EXTENSION` (`ExecAlterObjectDependsStmt`):
    /// add (once) or remove `obj`'s automatic dependency on `ext`.
    pub fn set_auto_extension_dep(
        &self,
        x: &Transaction,
        obj: ObjAddr,
        ext: Oid,
        remove: bool,
    ) -> Result<()> {
        let hit = |v: &[Option<types::Datum>]| {
            (o(v, 0), o(v, 1)) == (obj.0, obj.1)
                && o(v, 3) == PG_EXTENSION
                && o(v, 4) == ext
                && v[6].as_ref().map(|d| d.as_char()) == Some(b'x')
        };
        if remove {
            self.delete_where(x, PG_DEPEND, 7, hit)?;
        } else if !self.scan_raw(x, PG_DEPEND, 7)?.iter().any(|v| hit(v)) {
            Writer { snap: self, x }.depend(obj, (PG_EXTENSION, ext, 0), b'x')?;
        }
        Ok(())
    }

    /// The objects that exist before a script runs: all dependents in
    /// `pg_depend`, all schemas, functions and access methods (see [`Self::adopt_extension_members`]).
    pub fn extension_baseline(&self, x: &Transaction) -> Result<HashSet<ObjAddr>> {
        let desc = self.tuple_desc(PG_DEPEND);
        let snap = x.snapshot();
        let mut out: HashSet<ObjAddr> = self
            .rows
            .namespace
            .iter()
            .map(|n| (PG_NAMESPACE, n.oid, 0))
            // a function in pg_catalog may depend only on pinned objects
            // (plpgsql's handlers, made by initdb): no pg_depend row
            .chain(self.rows.proc.iter().map(|p| (1255, p.oid, 0)))
            // a composite type has no pg_depend row of its own
            .chain(self.rows.typ.iter().map(|t| (1247, t.oid, 0)))
            // wrappers and servers may have no pg_depend row either
            .chain(self.rows.fdw.iter().map(|f| (2328, f.oid, 0)))
            .chain(self.rows.foreign_server.iter().map(|f| (1417, f.oid, 0)))
            // an access method whose handler is pinned
            .chain(self.rows.am.iter().map(|a| (2601, a.oid, 0)))
            .collect();
        for t in x.scan(self.locator(x.cluster(), PG_DEPEND)?, &snap)? {
            let v = t?.deform(x.cluster(), self, &desc)?;
            out.insert((o(&v, 0), o(&v, 1), 0));
        }
        Ok(out)
    }

    /// `recordDependencyOnCurrentExtension` for everything a script made
    /// (run after each statement, so a later statement sees the members):
    /// the objects not in `before` and not yet members, of the classes the creating commands
    /// record membership for (pg_type.c, heap.c, pg_proc.c, pg_operator.c,
    /// opclasscmds.c, pg_cast.c, tsearchcmds.c, ...).
    pub fn adopt_extension_members(
        &self,
        x: &Transaction,
        ext: Oid,
        before: &HashSet<ObjAddr>,
    ) -> Result<()> {
        const PG_CONVERSION: Oid = 2607;
        const PG_AM: Oid = 2601;
        let eligible = |class: Oid, id: Oid| match class {
            1259 => self
                .rel(id)
                .is_some_and(|r| !matches!(r.relkind, b'c' | b't' | b'i' | b'I')),
            1247
            | 1255
            | 2617
            | 2616
            | 2753
            | 2605
            | 3576
            | 3456
            | 2612
            | PG_CONVERSION
            | PG_AM
            | 3600..=3602
            // foreigncmds.c: wrappers and servers
            | 2328
            | 3466
            | 1417
            | 3764 => true,
            _ => false,
        };
        let desc = self.tuple_desc(PG_DEPEND);
        let snap = x.snapshot();
        let mut seen: HashSet<ObjAddr> = HashSet::new();
        let mut found: Vec<ObjAddr> = Vec::new();
        let mut deps = Vec::new();
        for t in x.scan(self.locator(x.cluster(), PG_DEPEND)?, &snap)? {
            deps.push(t?.deform(x.cluster(), self, &desc)?);
        }
        // already members (an earlier statement of the script made them)
        let members: HashSet<(Oid, Oid)> = deps
            .iter()
            .filter(|v| {
                o(v, 3) == PG_EXTENSION
                    && o(v, 4) == ext
                    && v[6].as_ref().map(|d| d.as_char()) == Some(b'e')
            })
            .map(|v| (o(v, 0), o(v, 1)))
            .collect();
        for v in deps {
            let (class, id) = (o(&v, 0), o(&v, 1));
            let sub = v[2].as_ref().map_or(0, |d| d.as_i32());
            if sub == 0
                && eligible(class, id)
                && !before.contains(&(class, id, 0))
                && !members.contains(&(class, id))
                && seen.insert((class, id, 0))
            {
                found.push((class, id, 0));
            }
        }
        // schemas record no pg_depend row of their own; nor may functions
        // and access methods
        let objs = (self.rows.namespace.iter())
            // a session's temp schemas are not members (InitTempTableNamespace)
            .filter(|n| {
                !n.nspname.starts_with("pg_temp_") && !n.nspname.starts_with("pg_toast_temp_")
            })
            .map(|n| (PG_NAMESPACE, n.oid))
            .chain(self.rows.proc.iter().map(|p| (1255, p.oid)))
            .chain(self.rows.typ.iter().map(|t| (1247, t.oid)))
            .chain(self.rows.fdw.iter().map(|f| (2328, f.oid)))
            .chain(self.rows.foreign_server.iter().map(|f| (1417, f.oid)))
            .chain(self.rows.am.iter().map(|a| (PG_AM, a.oid)));
        for (class, id) in objs {
            if !before.contains(&(class, id, 0))
                && !members.contains(&(class, id))
                && seen.insert((class, id, 0))
            {
                found.push((class, id, 0));
            }
        }
        let w = Writer { snap: self, x };
        for &obj in &found {
            w.depend(obj, (PG_EXTENSION, ext, 0), b'e')?;
        }
        Ok(())
    }

    /// Delete the `pg_extension` rows `ids` (DROP EXTENSION's last step).
    pub(crate) fn delete_extension_rows(&self, x: &Transaction, ids: &[Oid]) -> Result<()> {
        self.delete_where(x, PG_EXTENSION, 1, |v| ids.contains(&o(v, 0)))?;
        Ok(())
    }
}

impl CatalogSnapshot {
    /// `pg_extension_config_dump`: add `table` (or, if it is there, change
    /// its condition) to the extension's `extconfig` and `extcondition`.
    pub fn extension_config_dump(
        &self,
        x: &Transaction,
        ext: Oid,
        table: Oid,
        condition: Option<&str>,
    ) -> Result<()> {
        let desc = self.tuple_desc(PG_EXTENSION);
        let (ci, ki) = (
            desc.iter().position(|a| a.name == "extconfig").unwrap(),
            desc.iter().position(|a| a.name == "extcondition").unwrap(),
        );
        let loc = self.locator(x.cluster(), PG_EXTENSION)?;
        let snap = x.snapshot();
        let mut cur: Option<(Vec<Oid>, Vec<Option<Datum>>)> = None;
        for t in x.scan(loc, &snap)? {
            let v = t?.deform(x.cluster(), self, &desc)?;
            if o(&v, 0) != ext {
                continue;
            }
            let oids = v[ci]
                .as_ref()
                .and_then(|d| crate::array_elems(d.as_bytes(), 4, b'i'))
                .unwrap_or_default()
                .iter()
                .map(|e| e.as_ref().map_or(0, |d| d.as_oid()))
                .collect();
            let conds = v[ki]
                .as_ref()
                .and_then(|d| crate::array_elems(d.as_bytes(), -1, b'i'))
                .unwrap_or_default();
            cur = Some((oids, conds));
        }
        let Some((mut oids, mut conds)) = cur else {
            return Err(errors::error!(
                errors::sqlstate::INTERNAL_ERROR,
                "could not find tuple for extension %u",
                ext
            ));
        };
        let cond = Datum::from_bytes(condition.unwrap_or("").as_bytes());
        match oids.iter().position(|&t| t == table) {
            Some(i) => conds[i] = Some(cond),
            None => {
                oids.push(table);
                conds.push(Some(cond));
            }
        }
        let oidd: Vec<Datum> = oids.iter().map(|&t| Datum::from_oid(t)).collect();
        let condd: Vec<Datum> = conds.into_iter().flatten().collect();
        let vals: Vals = vec![
            ("extconfig", Some(crate::make_array(26, 1, &oidd, 4, b'i'))),
            (
                "extcondition",
                Some(crate::make_array(25, 1, &condd, -1, b'i')),
            ),
        ];
        let _row: PgExtension = self.update_catalog_row(x, PG_EXTENSION, ext, &vals)?;
        Ok(())
    }
}
