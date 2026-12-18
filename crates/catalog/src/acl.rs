//! Access control lists: `aclitem`, the ACL arrays in the catalogs' `*acl`
//! columns and role membership (src/backend/utils/adt/acl.c, aclchk.c
//! `merge_acl_with_grant`/`select_best_grantor`).
//!
//! An ACL is a `Vec<AclItem>`; a NULL column is "the default ACL" for the
//! object (`acl_default`). Snapshots hold the stored ones in
//! `Rows::acls` (see [`CatalogSnapshot::acl`]); the `*acl` columns
//! themselves aren't in the typed rows.

use crate::rows::{array_elems, make_array};
use crate::{CatalogSnapshot, PgAuthMembers};
use errors::{Result, error, sqlstate};
use storage::Oid;
use types::Datum;

pub type AclMode = u64;
pub const ACL_INSERT: AclMode = 1 << 0;
pub const ACL_SELECT: AclMode = 1 << 1;
pub const ACL_UPDATE: AclMode = 1 << 2;
pub const ACL_DELETE: AclMode = 1 << 3;
pub const ACL_TRUNCATE: AclMode = 1 << 4;
pub const ACL_REFERENCES: AclMode = 1 << 5;
pub const ACL_TRIGGER: AclMode = 1 << 6;
pub const ACL_EXECUTE: AclMode = 1 << 7;
pub const ACL_USAGE: AclMode = 1 << 8;
pub const ACL_CREATE: AclMode = 1 << 9;
pub const ACL_CREATE_TEMP: AclMode = 1 << 10;
pub const ACL_CONNECT: AclMode = 1 << 11;
pub const ACL_SET: AclMode = 1 << 12;
pub const ACL_ALTER_SYSTEM: AclMode = 1 << 13;
pub const ACL_MAINTAIN: AclMode = 1 << 14;
pub const ACL_ALL_RIGHTS_STR: &str = "arwdDxtXUCTcsAm";
pub const ACL_ALL_RIGHTS_COLUMN: AclMode = ACL_INSERT | ACL_SELECT | ACL_UPDATE | ACL_REFERENCES;
pub const ACL_ALL_RIGHTS_RELATION: AclMode = ACL_INSERT
    | ACL_SELECT
    | ACL_UPDATE
    | ACL_DELETE
    | ACL_TRUNCATE
    | ACL_REFERENCES
    | ACL_TRIGGER
    | ACL_MAINTAIN;
pub const ACL_ALL_RIGHTS_SEQUENCE: AclMode = ACL_USAGE | ACL_SELECT | ACL_UPDATE;
pub const ACL_ALL_RIGHTS_DATABASE: AclMode = ACL_CREATE | ACL_CREATE_TEMP | ACL_CONNECT;
pub const ACL_ALL_RIGHTS_FUNCTION: AclMode = ACL_EXECUTE;
pub const ACL_ALL_RIGHTS_LANGUAGE: AclMode = ACL_USAGE;
pub const ACL_ALL_RIGHTS_SCHEMA: AclMode = ACL_USAGE | ACL_CREATE;
pub const ACL_ALL_RIGHTS_TABLESPACE: AclMode = ACL_CREATE;
pub const ACL_ALL_RIGHTS_TYPE: AclMode = ACL_USAGE;
pub const ACL_ALL_RIGHTS_PARAMETER: AclMode = ACL_SET | ACL_ALTER_SYSTEM;
pub const ACL_ID_PUBLIC: Oid = 0;
pub const ROLE_PG_DATABASE_OWNER: Oid = 6171;
pub const BOOTSTRAP_SUPERUSERID: Oid = 10;
pub const ACLITEM_OID: Oid = 1033;
const GOPTION_BITS: AclMode = 0xFFFF_FFFF << 32;

/// `ACL_GRANT_OPTION_FOR`.
pub const fn grant_option_for(privs: AclMode) -> AclMode {
    (privs & 0xFFFF_FFFF) << 32
}
/// `ACL_OPTION_TO_PRIVS`.
pub const fn option_to_privs(privs: AclMode) -> AclMode {
    (privs >> 32) & 0xFFFF_FFFF
}

/// What an ACL is on (`acldefault`'s `ObjectType`s).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AclKind {
    Column,
    Table,
    Sequence,
    Database,
    Function,
    Language,
    LargeObject,
    Schema,
    Tablespace,
    Fdw,
    ForeignServer,
    Type,
    Parameter,
}

impl AclKind {
    /// `ACL_ALL_RIGHTS_*` of the kind.
    pub fn all_rights(self) -> AclMode {
        use AclKind::*;
        match self {
            Column => ACL_ALL_RIGHTS_COLUMN,
            Table => ACL_ALL_RIGHTS_RELATION,
            Sequence => ACL_ALL_RIGHTS_SEQUENCE,
            Database => ACL_ALL_RIGHTS_DATABASE,
            Function => ACL_EXECUTE,
            Language | Fdw | ForeignServer | Type => ACL_USAGE,
            LargeObject => ACL_SELECT | ACL_UPDATE,
            Schema => ACL_ALL_RIGHTS_SCHEMA,
            Tablespace => ACL_CREATE,
            Parameter => ACL_ALL_RIGHTS_PARAMETER,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AclItem {
    pub grantee: Oid,
    pub grantor: Oid,
    pub privs: AclMode,
}

pub type Acl = Vec<AclItem>;

impl AclItem {
    pub fn goptions(&self) -> AclMode {
        (self.privs >> 32) & 0xFFFF_FFFF
    }
    /// `ACLITEM_GET_RIGHTS`: privileges and grant options.
    pub fn rights(&self) -> AclMode {
        self.privs
    }
    /// `ACLITEM_GET_PRIVS`.
    pub fn privs32(&self) -> AclMode {
        self.privs & 0xFFFF_FFFF
    }
    pub fn to_bytes(&self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[..4].copy_from_slice(&self.grantee.to_le_bytes());
        b[4..8].copy_from_slice(&self.grantor.to_le_bytes());
        b[8..].copy_from_slice(&self.privs.to_le_bytes());
        b
    }
    pub fn from_bytes(b: &[u8]) -> Option<AclItem> {
        let b = b.get(..16)?;
        Some(AclItem {
            grantee: u32::from_le_bytes(b[..4].try_into().ok()?),
            grantor: u32::from_le_bytes(b[4..8].try_into().ok()?),
            privs: u64::from_le_bytes(b[8..16].try_into().ok()?),
        })
    }
    pub fn to_datum(&self) -> Datum {
        Datum::from_bytes(self.to_bytes().as_slice())
    }
}

/// The `_aclitem` value (no varlena header; see [`make_array`]). An empty
/// ACL is a one-dimensional array of zero items (`allocacl(0)`: ndim 1,
/// dims 0, so `array_length(acl, 1)` is 0, not NULL).
pub fn acl_to_datum(acl: &[AclItem]) -> Datum {
    if acl.is_empty() {
        let mut v = Vec::new();
        for w in [1, 0, ACLITEM_OID as i32, 0, 1] {
            v.extend(w.to_le_bytes());
        }
        return Datum::from_bytes(v.as_slice());
    }
    let elems: Vec<Datum> = acl.iter().map(AclItem::to_datum).collect();
    make_array(ACLITEM_OID, 1, &elems, 16, b'd')
}

/// An ACL array's items, or `None` if it isn't a plain aclitem array.
pub fn acl_from_datum(d: &Datum) -> Option<Acl> {
    let b = d.as_bytes();
    if b.len() < 12 {
        return None;
    }
    if i32::from_le_bytes(b[..4].try_into().ok()?) == 0
        || (b.len() >= 20 && i32::from_le_bytes(b[12..16].try_into().ok()?) == 0)
    {
        return Some(Vec::new());
    }
    array_elems(b, 16, b'd')?
        .into_iter()
        .map(|e| AclItem::from_bytes(e?.as_bytes()))
        .collect()
}

/// `acldefault`.
pub fn acl_default(kind: AclKind, owner: Oid) -> Acl {
    use AclKind::*;
    let world = match kind {
        Database => ACL_CREATE_TEMP | ACL_CONNECT,
        Function => ACL_EXECUTE,
        Language | Type => ACL_USAGE,
        _ => 0,
    };
    let own = if kind == Column { 0 } else { kind.all_rights() };
    let mut acl = Vec::new();
    if world != 0 {
        acl.push(AclItem {
            grantee: ACL_ID_PUBLIC,
            grantor: owner,
            privs: world,
        });
    }
    if own != 0 {
        acl.push(AclItem {
            grantee: owner,
            grantor: owner,
            privs: own,
        });
    }
    acl
}

/// `is_safe_acl_char`.
fn safe_acl_char(c: u8, is_getid: bool) -> bool {
    if c >= 0x80 {
        return is_getid;
    }
    c.is_ascii_alphanumeric() || c == b'_'
}

/// `putid`: a role name, quoted if it needs it.
pub fn put_id(out: &mut String, s: &str) {
    let safe = s.bytes().all(|c| safe_acl_char(c, false));
    if !safe {
        out.push('"');
    }
    out.push_str(&s.replace('"', "\"\""));
    if !safe {
        out.push('"');
    }
}

/// `aclitemout`.
pub fn aclitem_out(cat: &CatalogSnapshot, a: &AclItem) -> String {
    let putid = |out: &mut String, role: Oid| match cat.authid(role) {
        Some(r) => put_id(out, &r.rolname),
        None => out.push_str(&role.to_string()),
    };
    let mut out = String::new();
    if a.grantee != ACL_ID_PUBLIC {
        putid(&mut out, a.grantee);
    }
    out.push('=');
    for (i, c) in ACL_ALL_RIGHTS_STR.chars().enumerate() {
        if a.privs32() & (1 << i) != 0 {
            out.push(c);
        }
        if a.goptions() & (1 << i) != 0 {
            out.push('*');
        }
    }
    out.push('/');
    putid(&mut out, a.grantor);
    out
}

/// `getid`: a possibly quoted name, and the rest after it.
fn getid(s: &str) -> Result<(String, &str)> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    let mut n = Vec::new();
    let mut in_quotes = false;
    while i < b.len() && (in_quotes || b[i] == b'"' || safe_acl_char(b[i], true)) {
        if b[i] == b'"' {
            if !in_quotes {
                in_quotes = true;
                i += 1;
                continue;
            }
            if b.get(i + 1) != Some(&b'"') {
                in_quotes = false;
                i += 1;
                continue;
            }
            i += 1;
        }
        if n.len() >= 63 {
            return Err(
                error!(sqlstate::NAME_TOO_LONG, "identifier too long").detail(
                    "Identifier must be less than %d characters.",
                    errors::args![64],
                ),
            );
        }
        n.push(b[i]);
        i += 1;
    }
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    Ok((String::from_utf8_lossy(&n).into_owned(), &s[i..]))
}

/// `aclitemin`: `grantee=privs/grantor`. A missing grantor defaults to
/// the bootstrap superuser (stock also warns).
pub fn aclitem_in(cat: &CatalogSnapshot, s: &str) -> Result<AclItem> {
    let bad = |m: &'static str| error!(sqlstate::INVALID_TEXT_REPRESENTATION, "%s", m);
    let (mut name, mut rest) = getid(s)?;
    if !rest.starts_with('=') {
        if name != "group" && name != "user" {
            return Err(error!(
                sqlstate::INVALID_TEXT_REPRESENTATION,
                "unrecognized key word: \"%s\"", &name
            )
            .hint(
                "ACL key word must be \"group\" or \"user\".",
                errors::args![],
            ));
        }
        (name, rest) = getid(rest)?;
        if name.is_empty() {
            return Err(
                error!(sqlstate::INVALID_TEXT_REPRESENTATION, "missing name").hint(
                    "A name must follow the \"group\" or \"user\" key word.",
                    errors::args![],
                ),
            );
        }
    }
    if !rest.starts_with('=') {
        return Err(bad("missing \"=\" sign"));
    }
    rest = &rest[1..];
    let (mut privs, mut goption, mut read) = (0u64, 0u64, 0u64);
    let mut end = 0;
    for c in rest.bytes() {
        if !(c.is_ascii_alphabetic() || c == b'*') {
            break;
        }
        if c == b'*' {
            goption |= read;
        } else {
            let Some(i) = ACL_ALL_RIGHTS_STR.bytes().position(|r| r == c) else {
                return Err(error!(
                    sqlstate::INVALID_TEXT_REPRESENTATION,
                    "invalid mode character: must be one of \"%s\"", ACL_ALL_RIGHTS_STR
                ));
            };
            read = 1 << i;
        }
        privs |= read;
        end += 1;
    }
    rest = &rest[end..];
    let role = |n: &str| {
        cat.authid_by_name(n)
            .map(|r| r.oid)
            .ok_or_else(|| error!(sqlstate::UNDEFINED_OBJECT, "role \"%s\" does not exist", n))
    };
    let grantee = if name.is_empty() {
        ACL_ID_PUBLIC
    } else {
        role(&name)?
    };
    let grantor = if let Some(r) = rest.strip_prefix('/') {
        let (n2, r2) = getid(r)?;
        if n2.is_empty() {
            return Err(bad("a name must follow the \"/\" sign"));
        }
        rest = r2;
        role(&n2)?
    } else {
        BOOTSTRAP_SUPERUSERID
    };
    if !rest.trim_start().is_empty() {
        return Err(bad("extra garbage at the end of the ACL specification"));
    }
    Ok(AclItem {
        grantee,
        grantor,
        privs: privs | (goption << 32),
    })
}

/// `aclitem_match`: same grantee and grantor.
fn matches(a: &AclItem, b: &AclItem) -> bool {
    a.grantee == b.grantee && a.grantor == b.grantor
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModeChg {
    Add,
    Del,
    Eql,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Behavior {
    Restrict,
    Cascade,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MaskHow {
    All,
    Any,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RoleRecurse {
    Members,
    Privs,
    SetRole,
}

impl CatalogSnapshot {
    /// The stored ACL of an object (`classid`, `objid`, column number or
    /// 0), if it has a non-NULL one.
    pub fn acl(&self, classid: Oid, objid: Oid, subid: i16) -> Option<&Acl> {
        self.rows.acls.get(&(classid, objid, subid))
    }

    /// `superuser_arg`.
    pub fn is_superuser(&self, role: Oid) -> bool {
        self.authid(role).is_some_and(|a| a.rolsuper)
    }

    /// `roles_is_member_of`: the roles `roleid` belongs to (itself
    /// first), and the first one that holds ADMIN on `admin_of` (0 if
    /// none or not asked).
    pub fn roles_is_member_of(
        &self,
        roleid: Oid,
        kind: RoleRecurse,
        admin_of: Oid,
    ) -> (Vec<Oid>, Oid) {
        let dba = self.database(self.db.oid).map_or(0, |d| d.datdba);
        let mut list = vec![roleid];
        let mut admin = 0;
        let mut i = 0;
        while i < list.len() {
            let memberid = list[i];
            i += 1;
            for m in self.memberships_of(memberid) {
                if m.roleid == admin_of && m.admin_option && admin_of != 0 && admin == 0 {
                    admin = memberid;
                }
                if kind == RoleRecurse::Privs && !m.inherit_option {
                    continue;
                }
                if kind == RoleRecurse::SetRole && !m.set_option {
                    continue;
                }
                if !list.contains(&m.roleid) {
                    list.push(m.roleid);
                }
            }
            if memberid == dba && dba != 0 && !list.contains(&ROLE_PG_DATABASE_OWNER) {
                list.push(ROLE_PG_DATABASE_OWNER);
            }
        }
        (list, admin)
    }

    /// The `pg_auth_members` rows of which `member` is the member, in
    /// AUTHMEMMEMROLE order (roleid, grantor).
    pub fn memberships_of(&self, member: Oid) -> Vec<&PgAuthMembers> {
        let mut v: Vec<_> = self
            .rows
            .auth_members
            .iter()
            .filter(|m| m.member == member)
            .collect();
        v.sort_by_key(|m| (m.roleid, m.grantor));
        v
    }

    /// The `pg_auth_members` rows granting `role`, in AUTHMEMROLEMEM order.
    pub fn members_of(&self, role: Oid) -> Vec<&PgAuthMembers> {
        let mut v: Vec<_> = self
            .rows
            .auth_members
            .iter()
            .filter(|m| m.roleid == role)
            .collect();
        v.sort_by_key(|m| (m.member, m.grantor));
        v
    }

    fn member_check(&self, member: Oid, role: Oid, kind: RoleRecurse, super_ok: bool) -> bool {
        if member == role {
            return true;
        }
        if super_ok && self.is_superuser(member) {
            return true;
        }
        self.roles_is_member_of(member, kind, 0).0.contains(&role)
    }

    /// `has_privs_of_role`.
    pub fn has_privs_of_role(&self, member: Oid, role: Oid) -> bool {
        self.member_check(member, role, RoleRecurse::Privs, true)
    }
    /// `member_can_set_role`.
    pub fn member_can_set_role(&self, member: Oid, role: Oid) -> bool {
        self.member_check(member, role, RoleRecurse::SetRole, true)
    }
    /// `is_member_of_role`.
    pub fn is_member_of_role(&self, member: Oid, role: Oid) -> bool {
        self.member_check(member, role, RoleRecurse::Members, true)
    }
    /// `is_member_of_role_nosuper`.
    pub fn is_member_of_role_nosuper(&self, member: Oid, role: Oid) -> bool {
        self.member_check(member, role, RoleRecurse::Members, false)
    }
    /// `is_admin_of_role`.
    pub fn is_admin_of_role(&self, member: Oid, role: Oid) -> bool {
        if self.is_superuser(member) {
            return true;
        }
        member != role
            && self
                .roles_is_member_of(member, RoleRecurse::Members, role)
                .1
                != 0
    }
    /// `has_admin_privs_of_role`.
    pub fn has_admin_privs_of_role(&self, member: Oid, role: Oid) -> bool {
        if self.is_superuser(member) {
            return true;
        }
        member != role && self.roles_is_member_of(member, RoleRecurse::Privs, role).1 != 0
    }
    /// `select_best_admin`.
    pub fn select_best_admin(&self, member: Oid, role: Oid) -> Oid {
        if member == role {
            return 0;
        }
        self.roles_is_member_of(member, RoleRecurse::Privs, role).1
    }

    /// `aclmask`: the bits of `mask` that `roleid` holds through `acl`.
    pub fn aclmask(
        &self,
        acl: &[AclItem],
        roleid: Oid,
        owner: Oid,
        mask: AclMode,
        how: MaskHow,
    ) -> AclMode {
        if mask == 0 {
            return 0;
        }
        let done = |r: AclMode| {
            if how == MaskHow::All {
                r == mask
            } else {
                r != 0
            }
        };
        let mut result = 0;
        if mask & GOPTION_BITS != 0 && self.has_privs_of_role(roleid, owner) {
            result = mask & GOPTION_BITS;
            if done(result) {
                return result;
            }
        }
        for a in acl {
            if a.grantee == ACL_ID_PUBLIC || a.grantee == roleid {
                result |= a.privs & mask;
                if done(result) {
                    return result;
                }
            }
        }
        let mut remaining = mask & !result;
        for a in acl {
            if a.grantee == ACL_ID_PUBLIC || a.grantee == roleid {
                continue;
            }
            if a.privs & remaining != 0 && self.has_privs_of_role(roleid, a.grantee) {
                result |= a.privs & mask;
                if done(result) {
                    return result;
                }
                remaining = mask & !result;
            }
        }
        result
    }

    /// `aclmask_direct`: no role membership.
    pub fn aclmask_direct(
        acl: &[AclItem],
        roleid: Oid,
        owner: Oid,
        mask: AclMode,
        how: MaskHow,
    ) -> AclMode {
        if mask == 0 {
            return 0;
        }
        let done = |r: AclMode| {
            if how == MaskHow::All {
                r == mask
            } else {
                r != 0
            }
        };
        let mut result = 0;
        if mask & GOPTION_BITS != 0 && roleid == owner {
            result = mask & GOPTION_BITS;
            if done(result) {
                return result;
            }
        }
        for a in acl {
            if a.grantee == roleid {
                result |= a.privs & mask;
                if done(result) {
                    return result;
                }
            }
        }
        result
    }

    /// `aclupdate`.
    pub fn aclupdate(
        &self,
        old: &[AclItem],
        m: &AclItem,
        chg: ModeChg,
        owner: Oid,
        behavior: Behavior,
    ) -> Result<Acl> {
        if chg != ModeChg::Del && m.goptions() != 0 {
            self.check_circularity(old, m, owner)?;
        }
        let mut new = old.to_vec();
        let dst = match new.iter().position(|a| matches(m, a)) {
            Some(d) => d,
            None => {
                new.push(AclItem {
                    grantee: m.grantee,
                    grantor: m.grantor,
                    privs: 0,
                });
                new.len() - 1
            }
        };
        let old_goptions = new[dst].goptions();
        new[dst].privs = match chg {
            ModeChg::Add => new[dst].privs | m.privs,
            ModeChg::Del => new[dst].privs & !m.privs,
            ModeChg::Eql => m.privs,
        };
        let new_goptions = new[dst].goptions();
        if new[dst].rights() == 0 {
            new.remove(dst);
        }
        if old_goptions & !new_goptions != 0 {
            return self.recursive_revoke(
                new,
                m.grantee,
                old_goptions & !new_goptions,
                owner,
                behavior,
            );
        }
        Ok(new)
    }

    fn check_circularity(&self, old: &[AclItem], m: &AclItem, owner: Oid) -> Result<()> {
        if m.grantor == owner {
            return Ok(());
        }
        let mut acl = old.to_vec();
        'restart: loop {
            for i in 0..acl.len() {
                if acl[i].grantee == m.grantee && acl[i].goptions() != 0 {
                    let item = acl[i];
                    acl = self.aclupdate(&acl, &item, ModeChg::Del, owner, Behavior::Cascade)?;
                    continue 'restart;
                }
            }
            break;
        }
        let own = self.aclmask(
            &acl,
            m.grantor,
            owner,
            grant_option_for(m.goptions()),
            MaskHow::All,
        );
        if m.goptions() & !option_to_privs(own) != 0 {
            return Err(error!(
                sqlstate::INVALID_GRANT_OPERATION,
                "grant options cannot be granted back to your own grantor"
            ));
        }
        Ok(())
    }

    fn recursive_revoke(
        &self,
        mut acl: Acl,
        grantee: Oid,
        mut revoke: AclMode,
        owner: Oid,
        behavior: Behavior,
    ) -> Result<Acl> {
        if grantee == owner {
            return Ok(acl);
        }
        let still = self.aclmask(&acl, grantee, owner, grant_option_for(revoke), MaskHow::All);
        revoke &= !option_to_privs(still);
        if revoke == 0 {
            return Ok(acl);
        }
        'restart: loop {
            for i in 0..acl.len() {
                if acl[i].grantor == grantee && acl[i].privs32() & revoke != 0 {
                    if behavior == Behavior::Restrict {
                        return Err(error!(
                            sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                            "dependent privileges exist"
                        )
                        .hint("Use CASCADE to revoke them too.", errors::args![]));
                    }
                    let m = AclItem {
                        grantor: grantee,
                        grantee: acl[i].grantee,
                        privs: revoke | grant_option_for(revoke),
                    };
                    acl = self.aclupdate(&acl, &m, ModeChg::Del, owner, behavior)?;
                    continue 'restart;
                }
            }
            return Ok(acl);
        }
    }

    /// `aclnewowner`.
    pub fn aclnewowner(old: &[AclItem], old_owner: Oid, new_owner: Oid) -> Acl {
        let mut new = old.to_vec();
        let mut newpresent = false;
        for a in &mut new {
            if a.grantor == old_owner {
                a.grantor = new_owner;
            } else if a.grantor == new_owner {
                newpresent = true;
            }
            if a.grantee == old_owner {
                a.grantee = new_owner;
            } else if a.grantee == new_owner {
                newpresent = true;
            }
        }
        if newpresent {
            let mut out: Acl = Vec::new();
            for t in 0..new.len() {
                if new[t].rights() == 0 {
                    continue;
                }
                for s in t + 1..new.len() {
                    if new[s].rights() == 0 {
                        continue;
                    }
                    if matches(&new[t], &new[s]) {
                        new[t].privs |= new[s].privs;
                        new[s].privs = 0;
                    }
                }
                out.push(new[t]);
            }
            return out;
        }
        new
    }

    /// `merge_acl_with_grant`.
    #[allow(clippy::too_many_arguments)]
    pub fn merge_acl_with_grant(
        &self,
        old: &[AclItem],
        is_grant: bool,
        grant_option: bool,
        behavior: Behavior,
        grantees: &[Oid],
        privileges: AclMode,
        grantor: Oid,
        owner: Oid,
    ) -> Result<Acl> {
        let chg = if is_grant { ModeChg::Add } else { ModeChg::Del };
        let mut acl = old.to_vec();
        for &g in grantees {
            if is_grant && grant_option && g == ACL_ID_PUBLIC {
                return Err(error!(
                    sqlstate::INVALID_GRANT_OPERATION,
                    "grant options can only be granted to roles"
                ));
            }
            let p = if is_grant || !grant_option {
                privileges
            } else {
                0
            };
            let go = if !is_grant || grant_option {
                privileges
            } else {
                0
            };
            let item = AclItem {
                grantee: g,
                grantor,
                privs: p | grant_option_for(go),
            };
            acl = self.aclupdate(&acl, &item, chg, owner, behavior)?;
        }
        Ok(acl)
    }

    /// `select_best_grantor`: `(grantor, grant options available)`.
    /// `grantor` is an explicit GRANTED BY role, `current` the current user.
    pub fn select_best_grantor(
        &self,
        current: Oid,
        explicit: Option<Oid>,
        privileges: AclMode,
        acl: &[AclItem],
        owner: Oid,
    ) -> Result<(Oid, AclMode)> {
        let needed = grant_option_for(privileges);
        if let Some(g) = explicit {
            if !self.has_privs_of_role(current, g) {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "must inherit privileges of role \"%s\"",
                    self.role_name(g)
                ));
            }
            return Ok((g, Self::aclmask_direct(acl, g, owner, needed, MaskHow::All)));
        }
        if current == owner || self.is_superuser(current) {
            return Ok((owner, needed));
        }
        let (roles, _) = self.roles_is_member_of(current, RoleRecurse::Privs, 0);
        let (mut grantor, mut goptions, mut nrights) = (current, 0, 0);
        for other in roles {
            let p = Self::aclmask_direct(acl, other, owner, needed, MaskHow::All);
            if p == needed {
                return Ok((other, p));
            }
            if p != 0 && p.count_ones() > nrights {
                grantor = other;
                goptions = p;
                nrights = p.count_ones();
            }
        }
        Ok((grantor, goptions))
    }

    /// `GetUserNameFromId(role, true)`'s name, or a placeholder.
    pub fn role_name(&self, role: Oid) -> String {
        match self.authid(role) {
            Some(a) => a.rolname.clone(),
            None => format!("unknown (OID={role})"),
        }
    }

    /// `aclmembers`: the roles an ACL mentions (not PUBLIC), sorted.
    pub fn aclmembers(acl: &[AclItem]) -> Vec<Oid> {
        let mut v: Vec<Oid> = acl
            .iter()
            .flat_map(|a| [a.grantor, a.grantee])
            .filter(|&r| r != ACL_ID_PUBLIC)
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }
}

/// Catalogs with an ACL column: `(relid, key column, subkey column, ACL
/// column)`. Large objects and foreign servers aren't here.
pub(crate) const ACL_CATALOGS: &[(Oid, &str, Option<&str>, &str)] = &[
    (1259, "oid", None, "relacl"),
    (826, "oid", None, "defaclacl"),
    (1249, "attrelid", Some("attnum"), "attacl"),
    (2615, "oid", None, "nspacl"),
    (1255, "oid", None, "proacl"),
    (1247, "oid", None, "typacl"),
    (2612, "oid", None, "lanacl"),
    (2328, "oid", None, "fdwacl"),
    (1417, "oid", None, "srvacl"),
    (1262, "oid", None, "datacl"),
    (1213, "oid", None, "spcacl"),
    (6243, "oid", None, "paracl"),
];

/// Every non-NULL ACL in the catalogs (`ACL_CATALOGS`), or only in
/// those `only` names.
pub(crate) fn read_acls(
    c: &storage::Cluster,
    src: &crate::Source,
    s: &CatalogSnapshot,
    only: Option<&[Oid]>,
) -> Result<std::collections::HashMap<(Oid, Oid, i16), Acl, crate::FastHash>> {
    let mut out = std::collections::HashMap::default();
    for &(relid, key, sub, col) in ACL_CATALOGS {
        if only.is_some_and(|o| !o.contains(&relid)) {
            continue;
        }
        let desc = s.tuple_desc(relid);
        let pos = |n: &str| desc.iter().position(|a| a.name == n);
        let (Some(k), Some(a)) = (pos(key), pos(col)) else {
            continue;
        };
        let sub = sub.and_then(pos);
        let last = a.max(k).max(sub.unwrap_or(0));
        for t in src.scan(c, s.locator(c, relid)?)? {
            let t = t?;
            // The columns before the ACL are not wanted: skip fetching
            // their TOASTed values.
            let v = t.deform_with(&desc[..=last], &mut |_| Ok(Vec::new()))?;
            let Some(acl) = v[a].as_ref().and_then(acl_from_datum) else {
                continue;
            };
            let objid = v[k].as_ref().map_or(0, |d| d.as_oid());
            let subid = sub.and_then(|i| v[i].as_ref()).map_or(0, |d| d.as_i16());
            out.insert((relid, objid, subid), acl);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datum_roundtrip() {
        let acl = vec![
            AclItem {
                grantee: 0,
                grantor: 10,
                privs: ACL_USAGE,
            },
            AclItem {
                grantee: 10,
                grantor: 10,
                privs: ACL_ALL_RIGHTS_SCHEMA | grant_option_for(ACL_USAGE),
            },
        ];
        assert_eq!(acl_from_datum(&acl_to_datum(&acl)), Some(acl));
        assert_eq!(acl_from_datum(&acl_to_datum(&[])), Some(vec![]));
    }
}
