//! The catalog rows of roles and privileges: `pg_authid`,
//! `pg_auth_members`, the `*acl` columns and their `pg_shdepend` entries
//! (src/backend/commands/user.c, catalog/aclchk.c `ExecGrant_*`,
//! catalog/pg_shdepend.c `updateAclDependencies`).
//!
//! The caller (the query crate) checks permissions and picks error
//! texts; these write rows and return the snapshot with them. Each call
//! updates a row at most once per command: the caller increments the
//! command counter between calls that touch the same row.

use crate::acl::{ACL_CATALOGS, Acl, acl_to_datum};
use crate::ddl::{BOOTSTRAP_SUPERUSERID, Writer, boolean, ch, int4, is_pinned, name, oid, text};
use crate::tablecmds::swap_in;
use crate::{CatalogSnapshot, PgAuthMembers, PgAuthid};
use errors::Result;
use storage::{Oid, Transaction};
use types::Datum;

const PG_AUTHID: Oid = 1260;
const PG_AUTH_MEMBERS: Oid = 1261;
const PG_SHDEPEND: Oid = 1214;
const PG_DB_ROLE_SETTING: Oid = 2964;
const SHARED_CLASSES: [Oid; 5] = [1262, 1213, PG_AUTHID, PG_AUTH_MEMBERS, 6243];

/// What CREATE ROLE stores.
#[derive(Clone, Debug, Default)]
pub struct NewRole {
    pub name: String,
    pub superuser: bool,
    pub inherit: bool,
    pub createrole: bool,
    pub createdb: bool,
    pub canlogin: bool,
    pub replication: bool,
    pub bypassrls: bool,
    pub connlimit: i32,
    pub password: Option<String>,
    /// `rolvaliduntil`, microseconds since 2000-01-01 (timestamptz).
    pub valid_until: Option<i64>,
}

/// A `pg_shdepend` row's identity: `(dbid, classid, objid, objsubid, refclassid,
/// refobjid, deptype)`.
pub type ShDep = (Oid, Oid, Oid, i32, Oid, Oid, u8);

fn o(v: &[Option<Datum>], i: usize) -> Oid {
    v[i].as_ref().map_or(0, |d| d.as_oid())
}

impl CatalogSnapshot {
    /// `classIdGetDbId`.
    fn shdep_dbid(&self, classid: Oid) -> Oid {
        if SHARED_CLASSES.contains(&classid) {
            0
        } else {
            self.db.oid
        }
    }

    /// Every visible row of a catalog, deformed (`ncols` leading columns).
    pub(crate) fn scan_raw(
        &self,
        x: &Transaction,
        relid: Oid,
        ncols: usize,
    ) -> Result<Vec<Vec<Option<Datum>>>> {
        let desc = self.tuple_desc(relid);
        let snap = x.snapshot();
        let mut out = Vec::new();
        for t in x.scan(self.locator(x.cluster(), relid)?, &snap)? {
            out.push(t?.deform(x.cluster(), self, &desc[..ncols])?);
        }
        Ok(out)
    }

    /// Rows of `relid` where the named columns equal `key`, each edited by
    /// `sets`; returns how many.
    pub(crate) fn update_cols(
        &self,
        x: &Transaction,
        relid: Oid,
        key: &[(&str, i64)],
        sets: &[(&str, Option<Datum>)],
    ) -> Result<usize> {
        let desc = self.tuple_desc(relid);
        let loc = self.write_locator(x, relid)?;
        let pos = |n: &str| desc.iter().position(|a| a.name == n).expect("column");
        let hits = self.rows_where(x, relid, loc, key)?;
        let n = hits.len();
        for (tid, mut v) in hits {
            for (c, val) in sets {
                v[pos(c)] = val.clone();
            }
            if self.tuple_update(x, relid, loc, tid, &desc, &v)?.is_err() {
                return Err(errors::error!(
                    errors::sqlstate::INTERNAL_ERROR,
                    "tuple concurrently updated"
                ));
            }
        }
        Ok(n)
    }

    /// The rows of `relid` (stored at `loc`) visible to a new snapshot
    /// where the named columns equal `key`, with their tids.
    fn rows_where(
        &self,
        x: &Transaction,
        relid: Oid,
        loc: storage::RelFileLocator,
        key: &[(&str, i64)],
    ) -> Result<Vec<(storage::Tid, Vec<Option<Datum>>)>> {
        let desc = self.tuple_desc(relid);
        let snap = x.snapshot();
        let pos = |n: &str| desc.iter().position(|a| a.name == n).expect("column");
        let mut hits = Vec::new();
        for t in x.scan(loc, &snap)? {
            let t = t?;
            let v = t.deform(x.cluster(), self, &desc)?;
            let eq = key.iter().all(|&(c, want)| {
                let i = pos(c);
                v[i].as_ref().is_some_and(|d| match desc[i].len {
                    2 => d.as_i16() as i64 == want,
                    _ => d.as_oid() as i64 == want,
                })
            });
            if eq {
                hits.push((t.tid, v));
            }
        }
        Ok(hits)
    }

    /// `SearchSysCacheLocked1` on the row of object `objid` in ACL catalog
    /// `classid`: its latest version, read after locking that tuple in
    /// `InplaceUpdateTupleLock` (so inplace updates wait for the GRANT),
    /// with the row's ACL. The lock is held until
    /// [`Self::unlock_acl_row`]; `None` if the row is gone (nothing held).
    // matches src/backend/utils/cache/syscache.c SearchSysCacheLocked1
    pub fn lock_acl_row(
        &self,
        x: &Transaction,
        classid: Oid,
        objid: Oid,
    ) -> Result<Option<(storage::Tid, Option<Acl>)>> {
        let &(_, key, _, col) = (ACL_CATALOGS.iter())
            .find(|c| c.0 == classid)
            .expect("catalog with an ACL");
        let loc = self.write_locator(x, classid)?;
        let at = (self.tuple_desc(classid).iter())
            .position(|a| a.name == col)
            .expect("column");
        let mut locked = None;
        loop {
            let found = self.rows_where(x, classid, loc, &[(key, objid as i64)])?;
            let found = found.into_iter().next();
            if let Some(tid) = locked {
                if let Some((t, v)) = &found
                    && *t == tid
                {
                    return Ok(Some((
                        tid,
                        v[at].as_ref().and_then(crate::acl::acl_from_datum),
                    )));
                }
                self.unlock_acl_row(x, classid, tid)?;
            }
            let Some((tid, _)) = found else {
                return Ok(None);
            };
            x.tuple_lock(loc.db, loc.rel, tid, storage::lmgr::EXCLUSIVE, true)?;
            locked = Some(tid);
        }
    }

    /// Release [`Self::lock_acl_row`]'s lock (`UnlockTuple`).
    pub fn unlock_acl_row(&self, x: &Transaction, classid: Oid, tid: storage::Tid) -> Result<()> {
        let loc = self.write_locator(x, classid)?;
        x.tuple_unlock(loc.db, loc.rel, tid, storage::lmgr::EXCLUSIVE);
        Ok(())
    }

    /// `GetNewOidWithIndex` on `pg_authid`.
    fn new_role_oid(&self, x: &Transaction) -> Result<Oid> {
        // matches src/backend/commands/user.c CreateRole (binary upgrade)
        let msg = "pg_authid OID value not set when in binary upgrade mode";
        if let Some(o) = crate::ddl::upgrade_next(x, |b| &b.authid, msg)? {
            return Ok(o);
        }
        let used: Vec<Oid> = self
            .scan_raw(x, PG_AUTHID, 1)?
            .iter()
            .map(|v| o(v, 0))
            .collect();
        self.new_oid(x, |id| used.contains(&id))
    }

    /// CREATE ROLE's row.
    pub fn create_role(&self, x: &Transaction, r: &NewRole) -> Result<(Oid, CatalogSnapshot)> {
        let id = self.new_role_oid(x)?;
        let w = Writer { snap: self, x };
        let row: PgAuthid = w.insert_row(vec![
            ("oid", oid(id)),
            ("rolname", name(&r.name)),
            ("rolsuper", boolean(r.superuser)),
            ("rolinherit", boolean(r.inherit)),
            ("rolcreaterole", boolean(r.createrole)),
            ("rolcreatedb", boolean(r.createdb)),
            ("rolcanlogin", boolean(r.canlogin)),
            ("rolreplication", boolean(r.replication)),
            ("rolbypassrls", boolean(r.bypassrls)),
            ("rolconnlimit", int4(r.connlimit)),
            ("rolpassword", r.password.as_deref().and_then(text)),
            ("rolvaliduntil", r.valid_until.map(Datum::from_i64)),
        ])?;
        let mut rows = self.rows.clone();
        rows.authid.push(row);
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// ALTER ROLE / RENAME: set columns of a `pg_authid` row.
    pub fn alter_authid(
        &self,
        x: &Transaction,
        role: Oid,
        sets: Vec<(&'static str, Option<Datum>)>,
    ) -> Result<CatalogSnapshot> {
        let new = self.update::<PgAuthid>(
            x,
            |r| r.oid == role,
            |_, e| {
                for (c, v) in &sets {
                    e.set(c, v.clone());
                }
            },
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.authid, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// The rows DROP ROLE removes with the role (user.c `DropRole`, after
    /// the dependency check): `pg_authid`, its memberships, its
    /// `pg_db_role_setting` rows.
    pub fn drop_role(&self, x: &Transaction, role: Oid) -> Result<CatalogSnapshot> {
        self.delete_where(x, PG_AUTHID, 1, |v| o(v, 0) == role)?;
        let gone = self.delete_where(x, PG_AUTH_MEMBERS, 4, |v| {
            o(v, 1) == role || o(v, 2) == role
        })?;
        for g in &gone {
            self.delete_where(x, PG_SHDEPEND, 4, |v| {
                o(v, 1) == PG_AUTH_MEMBERS && o(v, 2) == o(g, 0)
            })?;
        }
        // The role's own entries as the owner/grantee are checked by the
        // caller (nothing may depend on it).
        self.delete_where(x, PG_DB_ROLE_SETTING, 2, |v| o(v, 1) == role)?;
        self.delete_shared_labels(x, PG_AUTHID, role)?;
        let mut rows = self.rows.clone();
        rows.authid.retain(|a| a.oid != role);
        rows.auth_members
            .retain(|m| m.roleid != role && m.member != role);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `pg_auth_members` rows as a fresh scan sees them (other sessions'
    /// commits included).
    pub fn scan_auth_members(&self, x: &Transaction) -> Result<Vec<PgAuthMembers>> {
        Ok(self
            .scan_rows::<PgAuthMembers>(x)?
            .into_iter()
            .map(|r| r.1)
            .collect())
    }

    /// A new `pg_auth_members` row and its `pg_shdepend` entry on the
    /// grantor (`AddRoleMems`).
    #[allow(clippy::too_many_arguments)]
    pub fn insert_auth_member(
        &self,
        x: &Transaction,
        roleid: Oid,
        member: Oid,
        grantor: Oid,
        admin: bool,
        inherit: bool,
        set: bool,
    ) -> Result<CatalogSnapshot> {
        let used: Vec<Oid> = self
            .scan_raw(x, PG_AUTH_MEMBERS, 1)?
            .iter()
            .map(|v| o(v, 0))
            .collect();
        let id = self.new_oid(x, |i| used.contains(&i))?;
        let w = Writer { snap: self, x };
        let row: PgAuthMembers = w.insert_row(vec![
            ("oid", oid(id)),
            ("roleid", oid(roleid)),
            ("member", oid(member)),
            ("grantor", oid(grantor)),
            ("admin_option", boolean(admin)),
            ("inherit_option", boolean(inherit)),
            ("set_option", boolean(set)),
        ])?;
        self.update_acl_dependencies(x, PG_AUTH_MEMBERS, id, 0, 0, &[], &[grantor])?;
        let mut rows = self.rows.clone();
        rows.auth_members.push(row);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// Change the options of an existing membership.
    pub fn update_auth_member(
        &self,
        x: &Transaction,
        id: Oid,
        sets: Vec<(&'static str, Option<Datum>)>,
    ) -> Result<CatalogSnapshot> {
        let new = self.update::<PgAuthMembers>(
            x,
            |r| r.oid == id,
            |_, e| {
                for (c, v) in &sets {
                    e.set(c, v.clone());
                }
            },
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.auth_members, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// Delete a membership and its dependency (`DelRoleMems`).
    pub fn delete_auth_member(&self, x: &Transaction, id: Oid) -> Result<CatalogSnapshot> {
        self.delete_where(x, PG_SHDEPEND, 4, |v| {
            o(v, 1) == PG_AUTH_MEMBERS && o(v, 2) == id
        })?;
        self.delete_where(x, PG_AUTH_MEMBERS, 1, |v| o(v, 0) == id)?;
        let mut rows = self.rows.clone();
        rows.auth_members.retain(|m| m.oid != id);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `shdepAddDependency` / `shdepDropDependency` for roles named in an
    /// ACL (`updateAclDependencies`).
    #[allow(clippy::too_many_arguments)]
    pub fn update_acl_dependencies(
        &self,
        x: &Transaction,
        classid: Oid,
        objid: Oid,
        subid: i32,
        owner: Oid,
        old: &[Oid],
        new: &[Oid],
    ) -> Result<()> {
        self.update_acl_deps_worker(x, classid, objid, subid, owner, b'a', old, new)
    }

    /// `updateInitAclDependencies`: the same for an initial ACL
    /// (`pg_init_privs`, deptype 'i').
    pub fn update_init_acl_dependencies(
        &self,
        x: &Transaction,
        classid: Oid,
        objid: Oid,
        subid: i32,
        old: &[Oid],
        new: &[Oid],
    ) -> Result<()> {
        self.update_acl_deps_worker(x, classid, objid, subid, 0, b'i', old, new)
    }

    /// `updateAclDependenciesWorker`.
    #[allow(clippy::too_many_arguments)]
    fn update_acl_deps_worker(
        &self,
        x: &Transaction,
        classid: Oid,
        objid: Oid,
        subid: i32,
        owner: Oid,
        deptype: u8,
        old: &[Oid],
        new: &[Oid],
    ) -> Result<()> {
        let w = Writer { snap: self, x };
        let skip = |r: Oid| r == owner || is_pinned(PG_AUTHID, r);
        for &r in new.iter().filter(|r| !old.contains(r)) {
            if skip(r) {
                continue;
            }
            w.insert(
                PG_SHDEPEND,
                vec![
                    ("dbid", oid(self.shdep_dbid(classid))),
                    ("classid", oid(classid)),
                    ("objid", oid(objid)),
                    ("objsubid", int4(subid)),
                    ("refclassid", oid(PG_AUTHID)),
                    ("refobjid", oid(r)),
                    ("deptype", ch(deptype)),
                ],
            )?;
        }
        for &r in old.iter().filter(|r| !new.contains(r)) {
            if skip(r) {
                continue;
            }
            self.delete_where(x, PG_SHDEPEND, 7, |v| {
                o(v, 1) == classid
                    && o(v, 2) == objid
                    && v[3].as_ref().map(|d| d.as_i32()) == Some(subid)
                    && o(v, 5) == r
                    && v[6].as_ref().map(|d| d.as_char()) == Some(deptype)
            })?;
        }
        Ok(())
    }

    /// Store an object's ACL (NULL if `None`) and keep its role
    /// dependencies in step, without making a new snapshot (see
    /// [`CatalogSnapshot::with_acls`]). `old` is the ACL it had (`None`
    /// for NULL); `owner` is the object's owner.
    #[allow(clippy::too_many_arguments)]
    pub fn write_acl(
        &self,
        x: &Transaction,
        classid: Oid,
        objid: Oid,
        subid: i16,
        owner: Oid,
        old: Option<&Acl>,
        acl: Option<&Acl>,
    ) -> Result<()> {
        let &(_, key, subkey, col) = ACL_CATALOGS
            .iter()
            .find(|c| c.0 == classid)
            .expect("catalog with an ACL");
        let mut keys = vec![(key, objid as i64)];
        if let Some(sk) = subkey {
            keys.push((sk, subid as i64));
        }
        let n = self.update_cols(x, classid, &keys, &[(col, acl.map(|a| acl_to_datum(a)))])?;
        debug_assert_eq!(n, 1);
        let old = old.map_or(Vec::new(), |a| CatalogSnapshot::aclmembers(a));
        let new = acl.map_or(Vec::new(), |a| CatalogSnapshot::aclmembers(a));
        // Column ACLs depend as `pg_class` sub-objects.
        let dep_class = if classid == 1249 { 1259 } else { classid };
        self.update_acl_dependencies(x, dep_class, objid, subid as i32, owner, &old, &new)
    }

    /// The snapshot with these ACLs (NULL for `None`) in place.
    pub fn with_acls(&self, changes: Vec<((Oid, Oid, i16), Option<Acl>)>) -> CatalogSnapshot {
        let mut rows = self.rows.clone();
        for (k, acl) in changes {
            match acl {
                Some(a) => rows.acls.insert(k, a),
                None => rows.acls.remove(&k),
            };
        }
        CatalogSnapshot::new(self.db, rows)
    }

    /// ALTER SCHEMA ... OWNER TO / REASSIGN OWNED: the schema's owner, its
    /// ACL (`aclnewowner`) and the dependencies on both.
    pub fn change_namespace_owner(
        &self,
        x: &Transaction,
        nsp: Oid,
        owner: Oid,
    ) -> Result<CatalogSnapshot> {
        const PG_NAMESPACE: Oid = 2615;
        let old_owner = self.namespace(nsp).map_or(0, |n| n.nspowner);
        let old_acl = self.acl(PG_NAMESPACE, nsp, 0).cloned();
        let new_acl = old_acl
            .as_ref()
            .map(|a| CatalogSnapshot::aclnewowner(a, old_owner, owner));
        let new = self.update::<crate::PgNamespace>(
            x,
            |n| n.oid == nsp,
            |_, e| {
                e.set("nspowner", oid(owner));
                if let Some(a) = &new_acl {
                    e.set("nspacl", Some(acl_to_datum(a)));
                }
            },
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.namespace, new, |n| n.oid);
        self.delete_where(x, PG_SHDEPEND, 7, |v| {
            o(v, 0) == self.db.oid
                && o(v, 1) == PG_NAMESPACE
                && o(v, 2) == nsp
                && v[6].as_ref().map(|d| d.as_char()) == Some(b'o')
        })?;
        if !is_pinned(PG_AUTHID, owner) {
            Writer { snap: self, x }.insert(
                PG_SHDEPEND,
                vec![
                    ("dbid", oid(self.db.oid)),
                    ("classid", oid(PG_NAMESPACE)),
                    ("objid", oid(nsp)),
                    ("objsubid", int4(0)),
                    ("refclassid", oid(PG_AUTHID)),
                    ("refobjid", oid(owner)),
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
                PG_NAMESPACE,
                nsp,
                0,
                0,
                &strip(old, old_owner),
                &strip(new, owner),
            )?;
            rows.acls.insert((PG_NAMESPACE, nsp, 0), new.clone());
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// The shared dependencies on role `role` (`checkSharedDependencies`),
    /// from a fresh scan.
    pub fn shared_dependents(&self, x: &Transaction, role: Oid) -> Result<Vec<ShDep>> {
        Ok(self
            .scan_raw(x, PG_SHDEPEND, 7)?
            .into_iter()
            .filter(|v| o(v, 4) == PG_AUTHID && o(v, 5) == role)
            .map(|v| {
                (
                    o(&v, 0),
                    o(&v, 1),
                    o(&v, 2),
                    v[3].as_ref().map_or(0, |d| d.as_i32()),
                    o(&v, 4),
                    o(&v, 5),
                    v[6].as_ref().map_or(0, |d| d.as_char()),
                )
            })
            .collect())
    }

    /// `pg_database_owner`-style check helper: is the role pinned?
    pub fn role_is_pinned(role: Oid) -> bool {
        role == BOOTSTRAP_SUPERUSERID || is_pinned(PG_AUTHID, role)
    }
}
