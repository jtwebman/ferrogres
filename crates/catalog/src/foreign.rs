//! The catalog side of foreign-data wrappers, servers, user mappings and
//! foreign tables: pg_foreign_data_wrapper, pg_foreign_server,
//! pg_user_mapping and pg_foreign_table rows with their dependencies
//! (src/backend/commands/foreigncmds.c `CreateForeignDataWrapper`,
//! `AlterForeignDataWrapper`, `CreateForeignServer`, `AlterForeignServer`,
//! `CreateUserMapping`, `AlterUserMapping`, `CreateForeignTable`, the
//! `*Owner_internal` functions; deletion is `RemoveForeignDataWrapperById`
//! and friends). Option validation and name lookup are the query crate's.

use crate::acl::acl_to_datum;
use crate::ddl::*;
use crate::opcmds::owner_dep;
use crate::tablecmds::swap_in;
use crate::{
    CatalogSnapshot, DropPlan, PgForeignDataWrapper, PgForeignServer, PgForeignTable, PgUserMapping,
};
use errors::Result;
use storage::{Oid, Transaction};
use types::Datum;

pub const PG_FOREIGN_DATA_WRAPPER: Oid = 2328;
pub const PG_FOREIGN_SERVER: Oid = 1417;
pub const PG_USER_MAPPING: Oid = 1418;
pub const PG_FOREIGN_TABLE: Oid = 3118;
const PG_PROC: Oid = 1255;

fn o(v: &[Option<Datum>], i: usize) -> Oid {
    v[i].as_ref().map_or(0, |d| d.as_oid())
}

/// What ALTER FOREIGN DATA WRAPPER changes: `Some` replaces (a function
/// of 0 is NO HANDLER and so on; an empty option list is NULL).
#[derive(Clone, Debug, Default)]
pub struct FdwAlter {
    pub handler: Option<Oid>,
    pub validator: Option<Oid>,
    pub connection: Option<Oid>,
    pub options: Option<Vec<String>>,
}

fn opts(v: &[String]) -> Option<Datum> {
    text_array(v)
}

impl CatalogSnapshot {
    /// FOREIGNDATAWRAPPERNAME
    pub fn fdw_by_name(&self, n: &str) -> Option<&PgForeignDataWrapper> {
        self.rows.fdw.iter().find(|f| f.fdwname == n)
    }
    /// FOREIGNDATAWRAPPEROID
    pub fn fdw_by_oid(&self, id: Oid) -> Option<&PgForeignDataWrapper> {
        self.rows.fdw.iter().find(|f| f.oid == id)
    }
    /// FOREIGNSERVERNAME
    pub fn server_by_name(&self, n: &str) -> Option<&PgForeignServer> {
        self.rows.foreign_server.iter().find(|f| f.srvname == n)
    }
    /// FOREIGNSERVEROID
    pub fn server_by_oid(&self, id: Oid) -> Option<&PgForeignServer> {
        self.rows.foreign_server.iter().find(|f| f.oid == id)
    }
    /// USERMAPPINGUSERSERVER
    pub fn user_mapping(&self, user: Oid, server: Oid) -> Option<&PgUserMapping> {
        (self.rows.user_mapping.iter()).find(|u| u.umuser == user && u.umserver == server)
    }
    /// USERMAPPINGOID
    pub fn user_mapping_by_oid(&self, id: Oid) -> Option<&PgUserMapping> {
        self.rows.user_mapping.iter().find(|u| u.oid == id)
    }
    /// The `pg_foreign_table` row of a foreign table.
    pub fn foreign_table(&self, relid: Oid) -> Option<&PgForeignTable> {
        self.rows.foreign_table.iter().find(|f| f.ftrelid == relid)
    }

    fn fdw_func_deps(&self, x: &Transaction, id: Oid, f: [Oid; 3]) -> Result<()> {
        let w = Writer { snap: self, x };
        for p in f.into_iter().filter(|&p| p != 0) {
            w.depend((PG_FOREIGN_DATA_WRAPPER, id, 0), (PG_PROC, p, 0), b'n')?;
        }
        Ok(())
    }

    /// `CreateForeignDataWrapper`'s row and dependencies.
    pub fn fdw_insert(
        &self,
        x: &Transaction,
        fdwname: &str,
        owner: Oid,
        funcs: [Oid; 3],
        options: &[String],
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.fdw_by_oid(i).is_some())?;
        let row: PgForeignDataWrapper = w.insert_row(vec![
            ("oid", oid(id)),
            ("fdwname", name(fdwname)),
            ("fdwowner", oid(owner)),
            ("fdwhandler", oid(funcs[0])),
            ("fdwvalidator", oid(funcs[1])),
            ("fdwconnection", oid(funcs[2])),
            ("fdwacl", None),
            ("fdwoptions", opts(options)),
        ])?;
        self.fdw_func_deps(x, id, funcs)?;
        owner_dep(&w, PG_FOREIGN_DATA_WRAPPER, id, owner)?;
        let mut rows = self.rows.clone();
        rows.fdw.push(row);
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `AlterForeignDataWrapper`'s update and function dependencies.
    pub fn fdw_alter(&self, x: &Transaction, id: Oid, a: &FdwAlter) -> Result<CatalogSnapshot> {
        let old = self.fdw_by_oid(id).expect("fdw").clone();
        let funcs = [
            a.handler.unwrap_or(old.fdwhandler),
            a.validator.unwrap_or(old.fdwvalidator),
            a.connection.unwrap_or(old.fdwconnection),
        ];
        let new = self.update::<PgForeignDataWrapper>(
            x,
            |r| r.oid == id,
            |_, e| {
                if let Some(h) = a.handler {
                    e.set("fdwhandler", oid(h));
                }
                if let Some(h) = a.validator {
                    e.set("fdwvalidator", oid(h));
                }
                if let Some(h) = a.connection {
                    e.set("fdwconnection", oid(h));
                }
                if let Some(v) = &a.options {
                    e.set("fdwoptions", opts(v));
                }
            },
        )?;
        if a.handler.is_some() || a.validator.is_some() || a.connection.is_some() {
            self.delete_where(x, PG_DEPEND, 7, |v| {
                o(v, 0) == PG_FOREIGN_DATA_WRAPPER
                    && o(v, 1) == id
                    && o(v, 3) == PG_PROC
                    && v[6].as_ref().map(|d| d.as_char()) == Some(b'n')
            })?;
            self.fdw_func_deps(x, id, funcs)?;
        }
        let mut rows = self.rows.clone();
        swap_in(&mut rows.fdw, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// ALTER FOREIGN DATA WRAPPER ... RENAME TO.
    pub fn fdw_rename(&self, x: &Transaction, id: Oid, n: &str) -> Result<CatalogSnapshot> {
        let new = self.update::<PgForeignDataWrapper>(
            x,
            |r| r.oid == id,
            |_, e| e.set("fdwname", name(n)),
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.fdw, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// ALTER SERVER ... RENAME TO.
    pub fn server_rename(&self, x: &Transaction, id: Oid, n: &str) -> Result<CatalogSnapshot> {
        let new =
            self.update::<PgForeignServer>(x, |r| r.oid == id, |_, e| e.set("srvname", name(n)))?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.foreign_server, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `CreateForeignServer`'s row and dependencies.
    #[allow(clippy::too_many_arguments)]
    pub fn server_insert(
        &self,
        x: &Transaction,
        srvname: &str,
        owner: Oid,
        fdw: Oid,
        srvtype: Option<&str>,
        version: Option<&str>,
        options: &[String],
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.server_by_oid(i).is_some())?;
        let row: PgForeignServer = w.insert_row(vec![
            ("oid", oid(id)),
            ("srvname", name(srvname)),
            ("srvowner", oid(owner)),
            ("srvfdw", oid(fdw)),
            ("srvtype", srvtype.and_then(text)),
            ("srvversion", version.and_then(text)),
            ("srvacl", None),
            ("srvoptions", opts(options)),
        ])?;
        w.depend(
            (PG_FOREIGN_SERVER, id, 0),
            (PG_FOREIGN_DATA_WRAPPER, fdw, 0),
            b'n',
        )?;
        owner_dep(&w, PG_FOREIGN_SERVER, id, owner)?;
        let mut rows = self.rows.clone();
        rows.foreign_server.push(row);
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `AlterForeignServer`: `version` is `Some` if VERSION was given
    /// (`None` inside: NULL).
    pub fn server_alter(
        &self,
        x: &Transaction,
        id: Oid,
        version: Option<Option<&str>>,
        options: Option<&[String]>,
    ) -> Result<CatalogSnapshot> {
        let new = self.update::<PgForeignServer>(
            x,
            |r| r.oid == id,
            |_, e| {
                if let Some(v) = version {
                    e.set("srvversion", v.and_then(text));
                }
                if let Some(v) = options {
                    e.set("srvoptions", opts(v));
                }
            },
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.foreign_server, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `CreateUserMapping`'s row and dependencies (`user` 0 is PUBLIC).
    pub fn user_mapping_insert(
        &self,
        x: &Transaction,
        user: Oid,
        server: Oid,
        options: &[String],
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.user_mapping_by_oid(i).is_some())?;
        let row: PgUserMapping = w.insert_row(vec![
            ("oid", oid(id)),
            ("umuser", oid(user)),
            ("umserver", oid(server)),
            ("umoptions", opts(options)),
        ])?;
        w.depend(
            (PG_USER_MAPPING, id, 0),
            (PG_FOREIGN_SERVER, server, 0),
            b'n',
        )?;
        if user != 0 {
            owner_dep(&w, PG_USER_MAPPING, id, user)?;
        }
        let mut rows = self.rows.clone();
        rows.user_mapping.push(row);
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `AlterUserMapping`: replace `umoptions`.
    pub fn user_mapping_alter(
        &self,
        x: &Transaction,
        id: Oid,
        options: &[String],
    ) -> Result<CatalogSnapshot> {
        let new = self.update::<PgUserMapping>(
            x,
            |r| r.oid == id,
            |_, e| e.set("umoptions", opts(options)),
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.user_mapping, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `CreateForeignTable`'s pg_foreign_table row and the dependency of
    /// the table on its server.
    pub fn foreign_table_insert(
        &self,
        x: &Transaction,
        relid: Oid,
        server: Oid,
        options: &[String],
    ) -> Result<CatalogSnapshot> {
        let w = Writer { snap: self, x };
        let row: PgForeignTable = w.insert_row(vec![
            ("ftrelid", oid(relid)),
            ("ftserver", oid(server)),
            ("ftoptions", opts(options)),
        ])?;
        w.depend((PG_CLASS, relid, 0), (PG_FOREIGN_SERVER, server, 0), b'n')?;
        let mut rows = self.rows.clone();
        rows.foreign_table.push(row);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// ALTER FOREIGN TABLE ... OPTIONS: replace `ftoptions`.
    pub fn foreign_table_set_options(
        &self,
        x: &Transaction,
        relid: Oid,
        options: &[String],
    ) -> Result<CatalogSnapshot> {
        let new = self.update::<PgForeignTable>(
            x,
            |r| r.ftrelid == relid,
            |_, e| e.set("ftoptions", opts(options)),
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.foreign_table, new, |r| r.ftrelid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// A text[] column of pg_attribute without a field in the snapshot
    /// (`attoptions`, `attfdwoptions`): the items (a heap read).
    pub fn attribute_options(
        &self,
        x: &Transaction,
        relid: Oid,
        attnum: i16,
        col: &str,
    ) -> Result<Vec<String>> {
        let desc = self.tuple_desc(PG_ATTRIBUTE);
        let pos = |c: &str| desc.iter().position(|a| a.name == c).expect("column");
        let (ri, ni, oi) = (pos("attrelid"), pos("attnum"), pos(col));
        for v in self.scan_raw(x, PG_ATTRIBUTE, desc.len())? {
            if o(&v, ri) == relid && v[ni].as_ref().map(|d| d.as_i16()) == Some(attnum) {
                return Ok(v[oi]
                    .as_ref()
                    .and_then(|d| crate::rows::array_elems(d.as_bytes(), -1, b'i'))
                    .unwrap_or_default()
                    .into_iter()
                    .flatten()
                    .map(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
                    .collect());
            }
        }
        Ok(Vec::new())
    }

    /// Replace such a column's items (NULL if none).
    pub fn set_att_text_array(
        &self,
        x: &Transaction,
        relid: Oid,
        attnum: i16,
        col: &'static str,
        options: &[String],
    ) -> Result<()> {
        self.update_cols(
            x,
            PG_ATTRIBUTE,
            &[("attrelid", relid as i64), ("attnum", attnum as i64)],
            &[(col, opts(options))],
        )?;
        Ok(())
    }

    /// `ATExecAlterColumnGenericOptions`: the column's `attfdwoptions`.
    pub fn set_attfdwoptions(
        &self,
        x: &Transaction,
        relid: Oid,
        attnum: i16,
        options: &[String],
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        self.update_atts(
            x,
            &mut rows,
            |a| a.attrelid == relid && a.attnum == attnum,
            |_, e| e.set("attfdwoptions", opts(options)),
        )?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `AlterForeignDataWrapperOwner_internal` /
    /// `AlterForeignServerOwner_internal`: the owner, its ACL
    /// (`aclnewowner`) and the owner dependency.
    pub fn foreign_set_owner(
        &self,
        x: &Transaction,
        class: Oid,
        id: Oid,
        owner: Oid,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let is_fdw = class == PG_FOREIGN_DATA_WRAPPER;
        let old_owner = if is_fdw {
            self.fdw_by_oid(id).map_or(0, |f| f.fdwowner)
        } else {
            self.server_by_oid(id).map_or(0, |f| f.srvowner)
        };
        let old_acl = self.acl(class, id, 0).cloned();
        let new_acl = (old_acl.as_ref()).map(|a| CatalogSnapshot::aclnewowner(a, old_owner, owner));
        let acl_col = if is_fdw { "fdwacl" } else { "srvacl" };
        if is_fdw {
            let new = self.update::<PgForeignDataWrapper>(
                x,
                |r| r.oid == id,
                |_, e| {
                    e.set("fdwowner", oid(owner));
                    if let Some(a) = &new_acl {
                        e.set(acl_col, Some(acl_to_datum(a)));
                    }
                },
            )?;
            swap_in(&mut rows.fdw, new, |r| r.oid);
        } else {
            let new = self.update::<PgForeignServer>(
                x,
                |r| r.oid == id,
                |_, e| {
                    e.set("srvowner", oid(owner));
                    if let Some(a) = &new_acl {
                        e.set(acl_col, Some(acl_to_datum(a)));
                    }
                },
            )?;
            swap_in(&mut rows.foreign_server, new, |r| r.oid);
        }
        self.delete_where(x, PG_SHDEPEND, 7, |v| {
            o(v, 0) == self.db.oid
                && o(v, 1) == class
                && o(v, 2) == id
                && v[6].as_ref().map(|d| d.as_char()) == Some(b'o')
        })?;
        owner_dep(&Writer { snap: self, x }, class, id, owner)?;
        if let (Some(old), Some(new)) = (&old_acl, &new_acl) {
            let strip = |a: &[crate::AclItem], who: Oid| -> Vec<Oid> {
                let mut m = CatalogSnapshot::aclmembers(a);
                m.retain(|&r| r != who);
                m
            };
            self.update_acl_dependencies(
                x,
                class,
                id,
                0,
                0,
                &strip(old, old_owner),
                &strip(new, owner),
            )?;
            rows.acls.insert((class, id, 0), new.clone());
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// The pg_foreign_data_wrapper, pg_foreign_server and pg_user_mapping
    /// rows of the objects in `plan` (`RemoveForeignDataWrapperById` ...);
    /// their dependency rows go with the other dropped objects.
    pub(crate) fn drop_foreign_objects(
        &self,
        x: &Transaction,
        plan: &DropPlan,
    ) -> Result<CatalogSnapshot> {
        let ids = |class: Oid| -> Vec<Oid> {
            plan.objects
                .iter()
                .filter(|p| p.0.0 == class && p.0.2 == 0)
                .map(|p| p.0.1)
                .collect()
        };
        let (fdws, srvs, ums) = (
            ids(PG_FOREIGN_DATA_WRAPPER),
            ids(PG_FOREIGN_SERVER),
            ids(PG_USER_MAPPING),
        );
        if fdws.is_empty() && srvs.is_empty() && ums.is_empty() {
            return Ok(CatalogSnapshot::new(self.db, self.rows.clone()));
        }
        self.delete_where(x, PG_FOREIGN_DATA_WRAPPER, 1, |v| fdws.contains(&o(v, 0)))?;
        self.delete_where(x, PG_FOREIGN_SERVER, 1, |v| srvs.contains(&o(v, 0)))?;
        self.delete_where(x, PG_USER_MAPPING, 1, |v| ums.contains(&o(v, 0)))?;
        let mut rows = self.rows.clone();
        rows.fdw.retain(|r| !fdws.contains(&r.oid));
        rows.foreign_server.retain(|r| !srvs.contains(&r.oid));
        rows.user_mapping.retain(|r| !ums.contains(&r.oid));
        rows.acls.retain(|k, _| {
            !((k.0 == PG_FOREIGN_DATA_WRAPPER && fdws.contains(&k.1))
                || (k.0 == PG_FOREIGN_SERVER && srvs.contains(&k.1)))
        });
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}
