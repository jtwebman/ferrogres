//! `pg_namespace` rows for CREATE/ALTER/DROP SCHEMA (catalog/pg_namespace.c
//! `NamespaceCreate`, commands/schemacmds.c) and `pg_description` /
//! `pg_shdescription` rows (commands/comment.c `CreateComments`,
//! `CreateSharedComments`). The caller (query crate) checks permissions.

use crate::ddl::{BOOTSTRAP_SUPERUSERID, Writer, ch, int4, is_pinned, name, oid, text};
use crate::tablecmds::swap_in;
use crate::{CatalogSnapshot, PgNamespace};
use errors::{Result, error, sqlstate};
use storage::{Oid, Transaction};
use types::Datum;

const PG_NAMESPACE: Oid = 2615;
const PG_AUTHID: Oid = 1260;
const PG_SHDEPEND: Oid = 1214;
const PG_DESCRIPTION: Oid = 2609;
const PG_SHDESCRIPTION: Oid = 2396;
const PG_SECLABEL: Oid = 3596;
const PG_SHSECLABEL: Oid = 3592;

fn o(v: &[Option<Datum>], i: usize) -> Oid {
    v[i].as_ref().map_or(0, |d| d.as_oid())
}

impl CatalogSnapshot {
    /// `NamespaceCreate`: the row, owned by `owner`, no ACL.
    pub fn create_schema(
        &self,
        x: &Transaction,
        nspname: &str,
        owner: Oid,
    ) -> Result<(Oid, CatalogSnapshot)> {
        if self.namespace_by_name(nspname).is_some() {
            return Err(error!(
                sqlstate::DUPLICATE_SCHEMA,
                "schema \"%s\" already exists", nspname
            ));
        }
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |o| self.namespace(o).is_some())?;
        let mut rows = self.rows.clone();
        let (nspacl, new_acl) = self.new_object_acl(crate::AclKind::Schema, b'n', owner, 0);
        rows.namespace.push(w.insert_row(vec![
            ("oid", oid(id)),
            ("nspname", name(nspname)),
            ("nspowner", oid(owner)),
            ("nspacl", nspacl),
        ])?);
        self.record_new_acl(x, &mut rows, PG_NAMESPACE, id, owner, &new_acl)?;
        if owner != BOOTSTRAP_SUPERUSERID && !is_pinned(PG_AUTHID, owner) {
            w.insert(
                PG_SHDEPEND,
                vec![
                    ("dbid", oid(self.db.oid)),
                    ("classid", oid(PG_NAMESPACE)),
                    ("objid", oid(id)),
                    ("objsubid", int4(0)),
                    ("refclassid", oid(PG_AUTHID)),
                    ("refobjid", oid(owner)),
                    ("deptype", ch(b'o')),
                ],
            )?;
        }
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `RenameSchema`'s update.
    pub fn rename_schema(
        &self,
        x: &Transaction,
        nsp: Oid,
        newname: &str,
    ) -> Result<CatalogSnapshot> {
        let new = self.update::<PgNamespace>(
            x,
            |n| n.oid == nsp,
            |_, e| e.set("nspname", name(newname)),
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.namespace, new, |n| n.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// The `pg_namespace` row and ACL of a dropped schema; the caller
    /// removes its dependency and comment rows with the other dropped objects.
    pub fn drop_schema_row(&self, x: &Transaction, nsp: Oid) -> Result<CatalogSnapshot> {
        self.delete_where(x, PG_NAMESPACE, 1, |v| o(v, 0) == nsp)?;
        let mut rows = self.rows.clone();
        rows.namespace.retain(|n| n.oid != nsp);
        rows.acls.remove(&(PG_NAMESPACE, nsp, 0));
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `CreateComments`: replace the object's comment; `None` or empty
    /// deletes it. `subid` is the column number for a column comment.
    pub fn set_comment(
        &self,
        x: &Transaction,
        classoid: Oid,
        objoid: Oid,
        subid: i32,
        comment: Option<&str>,
    ) -> Result<()> {
        self.delete_where(x, PG_DESCRIPTION, 3, |v| {
            o(v, 0) == objoid
                && o(v, 1) == classoid
                && v[2].as_ref().map_or(0, |d| d.as_i32()) == subid
        })?;
        if let Some(c) = comment.filter(|c| !c.is_empty()) {
            Writer { snap: self, x }.insert(
                PG_DESCRIPTION,
                vec![
                    ("objoid", oid(objoid)),
                    ("classoid", oid(classoid)),
                    ("objsubid", int4(subid)),
                    ("description", text(c)),
                ],
            )?;
        }
        Ok(())
    }

    /// `GetComment`: the object's comment, if any.
    pub fn get_comment(
        &self,
        x: &Transaction,
        classoid: Oid,
        objoid: Oid,
        subid: i32,
    ) -> Result<Option<String>> {
        let loc = self.locator(x.cluster(), PG_DESCRIPTION)?;
        let desc = self.tuple_desc(PG_DESCRIPTION);
        let snap = x.snapshot();
        for t in x.scan(loc, &snap)? {
            let vals = t?.deform(x.cluster(), self, &desc[..4])?;
            if o(&vals, 0) == objoid
                && o(&vals, 1) == classoid
                && vals[2].as_ref().map_or(0, |d| d.as_i32()) == subid
            {
                return Ok(vals[3]
                    .as_ref()
                    .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned()));
            }
        }
        Ok(None)
    }

    /// `CreateSharedComments`.
    pub fn set_shared_comment(
        &self,
        x: &Transaction,
        classoid: Oid,
        objoid: Oid,
        comment: Option<&str>,
    ) -> Result<()> {
        self.delete_where(x, PG_SHDESCRIPTION, 2, |v| {
            o(v, 0) == objoid && o(v, 1) == classoid
        })?;
        if let Some(c) = comment.filter(|c| !c.is_empty()) {
            Writer { snap: self, x }.insert(
                PG_SHDESCRIPTION,
                vec![
                    ("objoid", oid(objoid)),
                    ("classoid", oid(classoid)),
                    ("description", text(c)),
                ],
            )?;
        }
        Ok(())
    }
    /// `DeleteSecurityLabel`: drop every label of the objects `f(class, oid,
    /// subid)` accepts (a whole object when `subid` is 0 and columns too).
    pub(crate) fn delete_seclabels(
        &self,
        x: &Transaction,
        f: impl Fn(Oid, Oid, i32) -> bool,
    ) -> Result<()> {
        self.delete_where(x, PG_SECLABEL, 3, |v| {
            f(o(v, 1), o(v, 0), v[2].as_ref().map_or(0, |d| d.as_i32()))
        })?;
        Ok(())
    }

    /// [`Self::delete_seclabels`] for the labels of `doomed` `(class, object)`
    /// pairs, by the (objoid, classoid) index.
    pub(crate) fn delete_seclabels_of(&self, x: &Transaction, doomed: &[(Oid, Oid)]) -> Result<()> {
        let keys = doomed.iter().map(|&(c, i)| vec![i, c]).collect();
        self.delete_where_via(x, PG_SECLABEL, 3, &[(&[1, 2], keys)], |v| {
            doomed.contains(&(o(v, 1), o(v, 0)))
        })?;
        Ok(())
    }

    /// `DeleteSharedSecurityLabel` (and `DeleteSharedComments`).
    pub(crate) fn delete_shared_labels(&self, x: &Transaction, class: Oid, obj: Oid) -> Result<()> {
        for rel in [PG_SHDESCRIPTION, PG_SHSECLABEL] {
            self.delete_where(x, rel, 2, |v| o(v, 0) == obj && o(v, 1) == class)?;
        }
        Ok(())
    }

    /// `SetSecurityLabel` / `SetSharedSecurityLabel`: replace the object's
    /// label of `provider`; `None` deletes it. `shared` picks `pg_shseclabel`
    /// (databases, tablespaces, roles), which has no `objsubid`.
    pub fn set_security_label(
        &self,
        x: &Transaction,
        shared: bool,
        (classoid, objoid, subid): (Oid, Oid, i32),
        provider: &str,
        label: Option<&str>,
    ) -> Result<()> {
        let is_prov = |d: &Option<Datum>| {
            d.as_ref()
                .is_some_and(|d| d.as_bytes() == provider.as_bytes())
        };
        let w = Writer { snap: self, x };
        if shared {
            self.delete_where(x, PG_SHSECLABEL, 3, |v| {
                o(v, 0) == objoid && o(v, 1) == classoid && is_prov(&v[2])
            })?;
            if let Some(l) = label {
                w.insert(
                    PG_SHSECLABEL,
                    vec![
                        ("objoid", oid(objoid)),
                        ("classoid", oid(classoid)),
                        ("provider", text(provider)),
                        ("label", text(l)),
                    ],
                )?;
            }
        } else {
            self.delete_where(x, PG_SECLABEL, 4, |v| {
                o(v, 0) == objoid
                    && o(v, 1) == classoid
                    && v[2].as_ref().map_or(0, |d| d.as_i32()) == subid
                    && is_prov(&v[3])
            })?;
            if let Some(l) = label {
                w.insert(
                    PG_SECLABEL,
                    vec![
                        ("objoid", oid(objoid)),
                        ("classoid", oid(classoid)),
                        ("objsubid", int4(subid)),
                        ("provider", text(provider)),
                        ("label", text(l)),
                    ],
                )?;
            }
        }
        Ok(())
    }
}

/// `IsPinnedObject`: objects the system needs, which can't be dropped.
pub fn object_is_pinned(class: Oid, obj: Oid) -> bool {
    crate::ddl::is_pinned(class, obj)
}
