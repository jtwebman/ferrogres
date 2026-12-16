//! An extension's initial privileges in pg_init_privs (aclchk.c
//! `recordExtensionInitPrivWorker`, `recordExtObjInitPriv`,
//! `removeExtObjInitPriv`; dependency.c `DeleteInitPrivs`).

use crate::ddl::{Writer, ch, int4, oid};
use crate::{Acl, CatalogSnapshot, ObjAddr, acl_from_datum, acl_to_datum};
use errors::Result;
use storage::{Oid, Transaction};

const PG_INIT_PRIVS: Oid = 3394;
const PG_CLASS: Oid = 1259;
const PG_ATTRIBUTE: Oid = 1249;
const PG_LARGEOBJECT: Oid = 2613;

fn o(v: &[Option<types::Datum>], i: usize) -> Oid {
    v[i].as_ref().map_or(0, |d| d.as_oid())
}

impl CatalogSnapshot {
    /// `recordExtensionInitPrivWorker`: replace the initial ACL of
    /// `(classoid, objoid, subid)` (`None` or empty: no row).
    pub fn record_ext_init_priv(
        &self,
        x: &Transaction,
        classoid: Oid,
        objoid: Oid,
        subid: i32,
        new: Option<&Acl>,
    ) -> Result<()> {
        let hit = |v: &[Option<types::Datum>]| {
            o(v, 0) == objoid
                && o(v, 1) == classoid
                && v[2].as_ref().map(|d| d.as_i32()) == Some(subid)
        };
        let old = (self.scan_raw(x, PG_INIT_PRIVS, 5)?.into_iter()).find(|v| hit(v));
        let new = new.filter(|a| !a.is_empty());
        let members = |a: Option<&Acl>| a.map_or(Vec::new(), |a| CatalogSnapshot::aclmembers(a));
        match old {
            Some(v) => {
                let old_acl = v[4].as_ref().and_then(acl_from_datum);
                self.update_init_acl_dependencies(
                    x,
                    classoid,
                    objoid,
                    subid,
                    &members(old_acl.as_ref()),
                    &members(new),
                )?;
                match new {
                    Some(a) => {
                        self.update_cols(
                            x,
                            PG_INIT_PRIVS,
                            &[
                                ("objoid", objoid as i64),
                                ("classoid", classoid as i64),
                                ("objsubid", subid as i64),
                            ],
                            &[("initprivs", Some(acl_to_datum(a)))],
                        )?;
                    }
                    None => {
                        self.delete_where(x, PG_INIT_PRIVS, 3, hit)?;
                    }
                }
            }
            None => {
                if let Some(a) = new {
                    Writer { snap: self, x }.insert(
                        PG_INIT_PRIVS,
                        vec![
                            ("objoid", oid(objoid)),
                            ("classoid", oid(classoid)),
                            ("objsubid", int4(subid)),
                            ("privtype", ch(b'e')),
                            ("initprivs", Some(acl_to_datum(a))),
                        ],
                    )?;
                    self.update_init_acl_dependencies(
                        x,
                        classoid,
                        objoid,
                        subid,
                        &[],
                        &members(Some(a)),
                    )?;
                }
            }
        }
        x.command_counter_increment()
    }

    /// `recordExtObjInitPriv` (`remove`: `removeExtObjInitPriv`): the
    /// object's current ACLs become (or stop being) its initial ones, at
    /// ALTER EXTENSION ADD / DROP.
    pub fn ext_obj_init_priv(&self, x: &Transaction, obj: ObjAddr, remove: bool) -> Result<()> {
        let (class, id) = (obj.0, obj.1);
        if class == PG_CLASS {
            let Some(r) = self.rel(id) else {
                return Ok(());
            };
            if matches!(r.relkind, b'i' | b'I' | b'c') {
                return Ok(());
            }
            if r.relkind != b'S' {
                let atts: Vec<i16> = (self.attributes(id).iter())
                    .filter(|a| a.attnum > 0 && (remove || !a.attisdropped))
                    .map(|a| a.attnum)
                    .collect();
                for n in atts {
                    let acl = (!remove).then(|| self.acl(PG_ATTRIBUTE, id, n)).flatten();
                    if remove || acl.is_some() {
                        self.record_ext_init_priv(x, class, id, n.into(), acl)?;
                    }
                }
            }
        }
        if remove {
            return self.record_ext_init_priv(x, class, id, 0, None);
        }
        let acl = if class == PG_LARGEOBJECT {
            self.lo_meta(x, &x.snapshot(), id)?.and_then(|m| m.acl)
        } else {
            self.acl(class, id, 0).cloned()
        };
        match acl {
            Some(a) => self.record_ext_init_priv(x, class, id, 0, Some(&a)),
            None => Ok(()),
        }
    }

    /// `RemoveRoleFromInitPriv`: DROP OWNED takes `role` out of the initial
    /// ACL of `(classid, objid, subid)`.
    pub fn remove_role_from_init_priv(
        &self,
        x: &Transaction,
        role: Oid,
        classid: Oid,
        objid: Oid,
        subid: i32,
    ) -> Result<()> {
        let old = (self.scan_raw(x, PG_INIT_PRIVS, 5)?.into_iter()).find(|v| {
            o(v, 0) == objid
                && o(v, 1) == classid
                && v[2].as_ref().map(|d| d.as_i32()) == Some(subid)
        });
        let Some(old_acl) = old.and_then(|v| v[4].as_ref().and_then(acl_from_datum)) else {
            return Ok(());
        };
        // the owner "the hard way"
        let Some(owner) = self.object_owner(classid, objid) else {
            return Ok(());
        };
        let new = self.merge_acl_with_grant(
            &old_acl,
            false,
            false,
            crate::Behavior::Restrict,
            &[role],
            0xFFFF, // ACLITEM_ALL_PRIV_BITS
            owner,
            owner,
        )?;
        // record_ext_init_priv replaces the ACL (none left: no row) and
        // keeps the shared dependencies in step
        self.record_ext_init_priv(x, classid, objid, subid, Some(&new))
    }

    /// `ReplaceRoleInInitPriv`: REASSIGN OWNED swaps `old` for `new` in the
    /// initial ACL of `(classid, objid, subid)`.
    pub fn replace_role_in_init_priv(
        &self,
        x: &Transaction,
        old: Oid,
        new: Oid,
        classid: Oid,
        objid: Oid,
        subid: i32,
    ) -> Result<()> {
        let found = (self.scan_raw(x, PG_INIT_PRIVS, 5)?.into_iter()).find(|v| {
            o(v, 0) == objid
                && o(v, 1) == classid
                && v[2].as_ref().map(|d| d.as_i32()) == Some(subid)
        });
        let Some(acl) = found.and_then(|v| v[4].as_ref().and_then(acl_from_datum)) else {
            return Ok(());
        };
        let new_acl = CatalogSnapshot::aclnewowner(&acl, old, new);
        self.record_ext_init_priv(x, classid, objid, subid, Some(&new_acl))
    }

    /// `DeleteInitPrivs`: the dropped objects' initial privileges
    /// (`(classoid, objoid)`, every sub-ID).
    pub(crate) fn delete_init_privs(&self, x: &Transaction, doomed: &[(Oid, Oid)]) -> Result<()> {
        let keys = doomed.iter().map(|&(c, i)| vec![i, c]).collect();
        self.delete_where_via(x, PG_INIT_PRIVS, 2, &[(&[1, 2], keys)], |v| {
            doomed.contains(&(o(v, 1), o(v, 0)))
        })?;
        Ok(())
    }
}
