//! pg_am and pg_language rows and their dependencies (src/backend/commands/
//! amcmds.c `CreateAccessMethod`, `RemoveAccessMethodById`; proclang.c
//! `CreateProceduralLanguage`; alter.c `AlterObjectRename_internal` and
//! `AlterObjectOwner_internal` for languages). Checks and name lookup are
//! the query crate's.

use crate::ddl::*;
use crate::opcmds::{PG_AM, owner_dep};
use crate::tablecmds::swap_in;
use crate::{CatalogSnapshot, DropPlan, PgAm, PgLanguage};
use errors::Result;
use storage::{Oid, Transaction};
use types::Datum;

/// `LanguageRelationId`.
pub const PG_LANGUAGE: Oid = 2612;
const PG_PROC: Oid = 1255;

fn o(v: &[Option<Datum>], i: usize) -> Oid {
    v[i].as_ref().map_or(0, |d| d.as_oid())
}

impl CatalogSnapshot {
    /// `CreateAccessMethod`'s row and handler dependency.
    pub fn am_insert(
        &self,
        x: &Transaction,
        amname: &str,
        handler: Oid,
        amtype: u8,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.rows.am.iter().any(|a| a.oid == i))?;
        let row: PgAm = w.insert_row(vec![
            ("oid", oid(id)),
            ("amname", name(amname)),
            ("amhandler", oid(handler)),
            ("amtype", ch(amtype)),
        ])?;
        w.depend((PG_AM, id, 0), (PG_PROC, handler, 0), b'n')?;
        let mut rows = self.rows.clone();
        rows.am.push(row);
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `CreateProceduralLanguage`: the row (`replace`: the existing
    /// language's, keeping its OID, owner and ACL) and its dependencies.
    #[allow(clippy::too_many_arguments)]
    pub fn language_insert(
        &self,
        x: &Transaction,
        lanname: &str,
        owner: Oid,
        trusted: bool,
        handler: Oid,
        inline: Oid,
        validator: Oid,
        replace: Option<Oid>,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let id = match replace {
            Some(id) => {
                let new = self.update::<PgLanguage>(
                    x,
                    |l| l.oid == id,
                    |_, e| {
                        e.set("lanname", name(lanname));
                        e.set("lanispl", boolean(true));
                        e.set("lanpltrusted", boolean(trusted));
                        e.set("lanplcallfoid", oid(handler));
                        e.set("laninline", oid(inline));
                        e.set("lanvalidator", oid(validator));
                    },
                )?;
                swap_in(&mut rows.language, new, |l| l.oid);
                // deleteDependencyRecordsFor(skipExtensionDeps)
                self.delete_where(x, PG_DEPEND, 7, |v| {
                    o(v, 0) == PG_LANGUAGE
                        && o(v, 1) == id
                        && v[6].as_ref().map_or(0, |d| d.as_char()) != b'e'
                })?;
                id
            }
            None => {
                let id = self.new_oid(x, |i| self.language(i).is_some())?;
                let row: PgLanguage = w.insert_row(vec![
                    ("oid", oid(id)),
                    ("lanname", name(lanname)),
                    ("lanowner", oid(owner)),
                    ("lanispl", boolean(true)),
                    ("lanpltrusted", boolean(trusted)),
                    ("lanplcallfoid", oid(handler)),
                    ("laninline", oid(inline)),
                    ("lanvalidator", oid(validator)),
                    ("lanacl", None),
                ])?;
                rows.language.push(row);
                owner_dep(&w, PG_LANGUAGE, id, owner)?;
                id
            }
        };
        for f in [handler, inline, validator].into_iter().filter(|&f| f != 0) {
            w.depend((PG_LANGUAGE, id, 0), (PG_PROC, f, 0), b'n')?;
        }
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// ALTER LANGUAGE ... RENAME.
    pub fn language_rename(&self, x: &Transaction, id: Oid, n: &str) -> Result<CatalogSnapshot> {
        let new =
            self.update::<PgLanguage>(x, |r| r.oid == id, |_, e| e.set("lanname", name(n)))?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.language, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// ALTER LANGUAGE ... OWNER TO: the owner, the ACL (`aclnewowner`) and
    /// the owner dependency.
    pub fn language_set_owner(
        &self,
        x: &Transaction,
        id: Oid,
        owner: Oid,
    ) -> Result<CatalogSnapshot> {
        let old = self
            .language(id)
            .ok_or_else(|| crate::lookup_failed(id))?
            .lanowner;
        let old_acl = self.acl(PG_LANGUAGE, id, 0).cloned();
        let new_acl = (old_acl.as_ref()).map(|a| CatalogSnapshot::aclnewowner(a, old, owner));
        let new = self.update::<PgLanguage>(
            x,
            |r| r.oid == id,
            |_, e| {
                e.set("lanowner", oid(owner));
                if let Some(a) = &new_acl {
                    e.set("lanacl", Some(crate::acl_to_datum(a)));
                }
            },
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.language, new, |r| r.oid);
        if let (Some(oa), Some(na)) = (&old_acl, &new_acl) {
            let strip = |a: &[crate::AclItem], who: Oid| -> Vec<Oid> {
                let mut m = CatalogSnapshot::aclmembers(a);
                m.retain(|&r| r != who);
                m
            };
            self.update_acl_dependencies(
                x,
                PG_LANGUAGE,
                id,
                0,
                0,
                &strip(oa, old),
                &strip(na, owner),
            )?;
            rows.acls.insert((PG_LANGUAGE, id, 0), na.clone());
        }
        self.delete_where(x, PG_SHDEPEND, 7, |v| {
            o(v, 0) == self.db.oid
                && o(v, 1) == PG_LANGUAGE
                && o(v, 2) == id
                && v[6].as_ref().map(|d| d.as_char()) == Some(b'o')
        })?;
        owner_dep(&Writer { snap: self, x }, PG_LANGUAGE, id, owner)?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// The pg_am and pg_language rows of the objects in `plan`; their
    /// dependency rows go with the other dropped objects.
    pub(crate) fn drop_misc_objects(
        &self,
        x: &Transaction,
        plan: &DropPlan,
    ) -> Result<CatalogSnapshot> {
        let ids = |class: Oid| -> Vec<Oid> {
            (plan.objects.iter())
                .filter(|p| p.0.0 == class && p.0.2 == 0)
                .map(|p| p.0.1)
                .collect()
        };
        let (ams, langs) = (ids(PG_AM), ids(PG_LANGUAGE));
        let mut rows = self.rows.clone();
        if !ams.is_empty() {
            self.delete_where(x, PG_AM, 1, |v| ams.contains(&o(v, 0)))?;
            rows.am.retain(|r| !ams.contains(&r.oid));
        }
        if !langs.is_empty() {
            self.delete_where(x, PG_LANGUAGE, 1, |v| langs.contains(&o(v, 0)))?;
            rows.language.retain(|r| !langs.contains(&r.oid));
            rows.acls
                .retain(|k, _| !(k.0 == PG_LANGUAGE && langs.contains(&k.1)));
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}
