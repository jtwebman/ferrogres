//! CREATE DATABASE, DROP DATABASE, ALTER DATABASE ... SET and ALTER ROLE
//! ... SET: `standard_ProcessUtility`'s cases, option parsing
//! (dbcommands.c `createdb`/`DropDatabase`, define.c `defGet*`), the
//! other-sessions checks (procarray.c `CountOtherDBBackends`,
//! `TerminateOtherDBBackends`) and the `setconfig` arrays (guc.c
//! `GUCArrayAdd`/`GUCArrayDelete`/`GUCArrayReset`,
//! `validate_option_array_item`). Catalog rows: `catalog::database`.
//!
//! All of these change shared catalogs, so their commit makes every
//! session reload its catalogs (see `Catalogs::commit`).

use crate::Shared;
use crate::session::Session;
use catalog::CreateDatabase;
use errors::{PgError, Result, args, error, report, sqlstate};
use parser::ast::{
    AlterDatabaseSetStmt, AlterRoleSetStmt, CreatedbStmt, DefElem, DropdbStmt, Node, RoleSpecType,
    Stmt, VariableSetStmt,
};
use std::sync::atomic::Ordering;
use std::time::Duration;
use storage::Oid;

/// The statements this module runs.
pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Rename(r) => r.rename_type == parser::ast::ObjectType::Database,
        Stmt::AlterOwner(a) => a.object_type == parser::ast::ObjectType::Database,
        _ => matches!(
            stmt,
            Stmt::Createdb(_)
                | Stmt::Dropdb(_)
                | Stmt::AlterDatabase(_)
                | Stmt::AlterDatabaseSet(_)
                | Stmt::AlterRoleSet(_)
        ),
    }
}

/// define.c `defGetString`.
fn def_string(d: &DefElem) -> Result<String> {
    Ok(match &d.arg {
        None => {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "%s requires a parameter", &d.defname
            ));
        }
        Some(Node::Integer(i)) => i.to_string(),
        Some(Node::Float(s) | Node::String(s)) => s.clone(),
        Some(Node::Boolean(b)) => b.to_string(),
        Some(Node::AStar) => "*".into(),
        Some(Node::TypeName(t)) => t.names.join("."),
        Some(Node::List(l)) => l
            .iter()
            .map(|n| match n {
                Node::String(s) => s.clone(),
                _ => String::new(),
            })
            .collect::<Vec<_>>()
            .join("."),
        Some(_) => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "unrecognized node type in option \"%s\"", &d.defname
            ));
        }
    })
}

/// define.c `defGetBoolean`.
fn def_bool(d: &DefElem) -> Result<bool> {
    match &d.arg {
        None => return Ok(true),
        Some(Node::Integer(0)) => return Ok(false),
        Some(Node::Integer(1)) => return Ok(true),
        Some(Node::Integer(_)) => {}
        Some(_) => match def_string(d)?.to_ascii_lowercase().as_str() {
            "true" | "on" => return Ok(true),
            "false" | "off" => return Ok(false),
            _ => {}
        },
    }
    Err(error!(
        sqlstate::SYNTAX_ERROR,
        "%s requires a Boolean value", &d.defname
    ))
}

/// define.c `defGetInt32`.
fn def_int32(d: &DefElem) -> Result<i32> {
    match &d.arg {
        Some(Node::Integer(i)) => Ok(*i),
        _ => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires an integer value", &d.defname
        )),
    }
}

/// define.c `defGetObjectId`.
fn def_oid(d: &DefElem) -> Result<Oid> {
    match &d.arg {
        Some(Node::Integer(i)) => Ok(*i as Oid),
        Some(Node::Float(s)) => Ok(s.parse::<u64>().map_or(0, |v| v as Oid)),
        _ => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires a numeric value", &d.defname
        )),
    }
}

/// `errdetail_busy_db` (no prepared transactions here).
fn busy_detail(e: PgError, n: usize) -> PgError {
    if n == 1 {
        e.detail(
            "There is %d other session using the database.",
            args![n as i32],
        )
    } else {
        e.detail(
            "There are %d other sessions using the database.",
            args![n as i32],
        )
    }
}

/// `CountOtherDBBackends`: sessions other than `me` connected to `db`,
/// after waiting up to 5 s for them to go. Autovacuum workers in `db` are
/// told to end.
fn other_sessions(shared: &Shared, me: i32, db: Oid) -> usize {
    let count = || {
        let s = shared.sessions.lock().unwrap();
        let others = s.values().filter(|h| h.db == db);
        for h in others.clone().filter(|h| h.autovacuum) {
            h.flags.terminate.store(true, Ordering::SeqCst);
            h.flags.cancel.store(true, Ordering::SeqCst);
        }
        others.count() - usize::from(s.get(&me).is_some_and(|h| h.db == db))
    };
    for _ in 0..50 {
        if count() == 0 {
            return 0;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    count()
}

/// `TerminateOtherDBBackends`: end the other sessions in `db` (as SIGTERM
/// does: FATAL "terminating connection due to administrator command").
fn terminate_others(shared: &Shared, me: i32, db: Oid, user: &str, superuser: bool) -> Result<()> {
    let s = shared.sessions.lock().unwrap();
    let others: Vec<_> = s.iter().filter(|(p, h)| **p != me && h.db == db).collect();
    for (_, h) in others.iter().filter(|(_, h)| !h.autovacuum) {
        if h.superuser && !superuser {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to terminate process"
            )
            .detail(
                "Only roles with the %s attribute may terminate processes of roles with the %s attribute.",
                args!["SUPERUSER", "SUPERUSER"],
            ));
        }
        // ponytail: no role membership, so pg_signal_backend members aren't
        // recognized; only one's own sessions.
        if !superuser && h.user != user {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to terminate process"
            )
            .detail(
                "Only roles with privileges of the role whose process is being terminated or with privileges of the \"%s\" role may terminate this process.",
                args!["pg_signal_backend"],
            ));
        }
    }
    for (_, h) in others {
        h.flags.terminate.store(true, Ordering::SeqCst);
        h.flags.cancel.store(true, Ordering::SeqCst);
        (h.wake)();
    }
    Ok(())
}

/// guc.c `ParseLongOption`: `name=value`, dashes in the name as underscores.
pub fn parse_long_option(s: &str) -> (String, Option<&str>) {
    let (n, v) = match s.split_once('=') {
        Some((n, v)) => (n, Some(v)),
        None => (s, None),
    };
    (n.replace('-', "_"), v)
}

impl Session {
    /// The current user's OID and name.
    fn user(&self) -> (Oid, String) {
        let name = match self.guc.str("role") {
            "" | "none" => self.guc.str("session_authorization"),
            r => r,
        }
        .to_string();
        let oid = self.catalog.authid_by_name(&name).map_or(0, |a| a.oid);
        (oid, name)
    }

    /// Runs one of [`handles`]' statements; returns its command tag.
    pub fn database_stmt(&mut self, sql: &str, stmt: &Stmt) -> Result<&'static str> {
        let tag = match stmt {
            Stmt::Createdb(_) => "CREATE DATABASE",
            Stmt::Dropdb(_) => "DROP DATABASE",
            Stmt::AlterDatabase(_)
            | Stmt::AlterDatabaseSet(_)
            | Stmt::Rename(_)
            | Stmt::AlterOwner(_) => "ALTER DATABASE",
            _ => "ALTER ROLE",
        };
        // PreventCommandIfReadOnly, then PreventInTransactionBlock.
        if self.guc.bool("transaction_read_only") {
            return Err(error!(
                sqlstate::READ_ONLY_SQL_TRANSACTION,
                "cannot execute %s in a read-only transaction", tag
            ));
        }
        if matches!(stmt, Stmt::Createdb(_) | Stmt::Dropdb(_)) {
            self.xact.prevent_in_block(tag)?;
        }
        if let Stmt::AlterDatabase(s) = stmt
            && s.options.iter().any(|o| o.defname == "tablespace")
        {
            self.xact
                .prevent_in_block("ALTER DATABASE SET TABLESPACE")?;
        }
        if let Some(c) = self.xact.catalog()? {
            self.catalog = c;
        }
        match stmt {
            Stmt::Createdb(s) => self.createdb(sql, s)?,
            Stmt::Dropdb(s) => self.dropdb(sql, s)?,
            Stmt::AlterDatabase(s) => self.alter_database(sql, s)?,
            Stmt::Rename(r) => self.rename_database(r)?,
            Stmt::AlterOwner(a) => self.alter_database_owner(a)?,
            Stmt::AlterDatabaseSet(s) => self.alter_database_set(s)?,
            Stmt::AlterRoleSet(s) => self.alter_role_set(s)?,
            _ => unreachable!(),
        }
        self.xact.shared_catalogs_changed();
        Ok(tag)
    }

    /// `createdb`'s option extraction, then the catalog work.
    fn createdb(&mut self, sql: &str, s: &CreatedbStmt) -> Result<()> {
        if s.dbname.contains(['\n', '\r']) {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "database name \"%s\" contains a newline or carriage return character", &s.dbname
            ));
        }
        let pos = |e: PgError, loc: i32| {
            if loc >= 0 {
                e.position(parser::char_position(sql, loc as usize))
            } else {
                e
            }
        };
        const NAMES: [&str; 17] = [
            "tablespace",
            "owner",
            "template",
            "encoding",
            "locale",
            "builtin_locale",
            "lc_collate",
            "lc_ctype",
            "icu_locale",
            "icu_rules",
            "locale_provider",
            "is_template",
            "allow_connections",
            "connection_limit",
            "collation_version",
            "strategy",
            "oid",
        ];
        let mut opts: [Option<&DefElem>; 17] = [None; 17];
        for d in &s.options {
            match NAMES.iter().position(|&n| n == d.defname) {
                // "oid" may repeat (the last one wins).
                Some(i) if opts[i].is_some() && d.defname != "oid" => {
                    return Err(pos(
                        error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options"),
                        d.location,
                    ));
                }
                Some(i) => {
                    if d.defname == "oid" {
                        let o = def_oid(d)?;
                        if o < storage::xact::FIRST_NORMAL_OBJECT_ID
                            && !self.guc.bool("allow_system_table_mods")
                            && !self.shared.binary_upgrade
                        {
                            return Err(error!(
                                sqlstate::INVALID_PARAMETER_VALUE,
                                "OIDs less than %u are reserved for system objects",
                                storage::xact::FIRST_NORMAL_OBJECT_ID
                            ));
                        }
                    }
                    opts[i] = Some(d);
                }
                None if d.defname == "location" => {
                    self.notices.push(pos(
                        report!(
                            Warning,
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "LOCATION is not supported anymore"
                        )
                        .hint("Consider using tablespaces instead.", args![]),
                        d.location,
                    ));
                }
                None => {
                    return Err(pos(
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "option \"%s\" not recognized", &d.defname
                        ),
                        d.location,
                    ));
                }
            }
        }
        // Options given with a value (`defel && defel->arg`).
        let val = |i: usize| opts[i].filter(|d| d.arg.is_some());
        let string = |i: usize| val(i).map(def_string).transpose();
        let mut c = CreateDatabase {
            name: s.dbname.clone(),
            owner: string(1)?,
            template: string(2)?,
            allow_connections: true,
            connection_limit: -1,
            ..Default::default()
        };
        if let Some(d) = val(3) {
            c.encoding = Some(match &d.arg {
                Some(Node::Integer(e)) => {
                    let e = *e;
                    if catalog::encoding_name(e).is_empty() || !catalog::valid_server_encoding(e) {
                        return Err(pos(
                            error!(
                                sqlstate::UNDEFINED_OBJECT,
                                "%d is not a valid encoding code", e
                            ),
                            d.location,
                        ));
                    }
                    e
                }
                _ => {
                    let name = def_string(d)?;
                    let e = catalog::encoding_by_name(&name);
                    if e < 0 || !catalog::valid_server_encoding(e) {
                        return Err(pos(
                            error!(
                                sqlstate::UNDEFINED_OBJECT,
                                "%s is not a valid encoding name", &name
                            ),
                            d.location,
                        ));
                    }
                    e
                }
            });
        }
        if let Some(l) = string(4)? {
            c.collate = Some(l.clone());
            c.ctype = Some(l.clone());
            c.locale = Some(l);
        }
        if let Some(l) = string(5)? {
            c.locale = Some(l);
        }
        if let Some(l) = string(6)? {
            c.collate = Some(l);
        }
        if let Some(l) = string(7)? {
            c.ctype = Some(l);
        }
        if let Some(l) = string(8)? {
            c.locale = Some(l);
        }
        c.builtin_locale_given = opts[5].is_some();
        c.icu_locale_given = opts[8].is_some();
        c.icu_rules = string(9)?;
        if let Some(p) = string(10)? {
            c.locale_provider = Some(match p.to_ascii_lowercase().as_str() {
                "builtin" => b'b',
                "icu" => b'i',
                "libc" => b'c',
                _ => {
                    return Err(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "unrecognized locale provider: %s", &p
                    ));
                }
            });
        }
        if let Some(d) = val(11) {
            c.is_template = def_bool(d)?;
        }
        if let Some(d) = val(12) {
            c.allow_connections = def_bool(d)?;
        }
        if let Some(d) = val(13) {
            c.connection_limit = def_int32(d)?;
            if c.connection_limit < -1 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "invalid connection limit: %d", c.connection_limit
                ));
            }
        }
        if let Some(d) = opts[14] {
            c.collation_version = Some(def_string(d)?);
        }
        c.tablespace = string(0)?;
        c.strategy = string(15)?;
        c.oid = opts[16].map(def_oid).transpose()?;

        let (user, _) = self.user();
        let (shared, me) = (self.shared.clone(), self.pid);
        let busy = |db: Oid, name: &str| -> Result<()> {
            match other_sessions(&shared, me, db) {
                0 => Ok(()),
                n => Err(busy_detail(
                    error!(
                        sqlstate::OBJECT_IN_USE,
                        "source database \"%s\" is being accessed by other users", name
                    ),
                    n,
                )),
            }
        };
        let x = self.xact.tx()?;
        self.catalog
            .create_database(x, &c, user, self.superuser, &busy)?;
        Ok(())
    }

    /// `DropDatabase`.
    // ponytail: no database lock, so a connection that starts between the
    // in-use check and our commit gets in (stock blocks it on the lock);
    // its queries then fail once the directory is gone.
    fn dropdb(&mut self, sql: &str, s: &DropdbStmt) -> Result<()> {
        let mut force = false;
        for o in &s.options {
            if o.defname == "force" {
                force = true;
            } else {
                let e = error!(
                    sqlstate::SYNTAX_ERROR,
                    "unrecognized DROP DATABASE option \"%s\"", &o.defname
                );
                return Err(if o.location >= 0 {
                    e.position(parser::char_position(sql, o.location as usize))
                } else {
                    e
                });
            }
        }
        let (user, username) = self.user();
        let (shared, me, superuser) = (self.shared.clone(), self.pid, self.superuser);
        let busy = |db: Oid, name: &str| -> Result<()> {
            if force {
                terminate_others(&shared, me, db, &username, superuser)?;
            }
            if let n @ 1.. = other_sessions(&shared, me, db) {
                return Err(busy_detail(
                    error!(
                        sqlstate::OBJECT_IN_USE,
                        "database \"%s\" is being accessed by other users", name
                    ),
                    n,
                ));
            }
            // ReplicationSlotsCountDBSlots, then ReplicationSlotsDropDBSlots
            let c = shared.cluster();
            let slots: Vec<_> = (c.slots.list().into_iter())
                .filter(|s| s.database() == db)
                .collect();
            let active = slots.iter().filter(|s| s.active_pid.is_some()).count() as i32;
            if active > 0 {
                let e = error!(
                    sqlstate::OBJECT_IN_USE,
                    "database \"%s\" is used by an active logical replication slot", name
                );
                return Err(match active {
                    1 => e.detail("There is %d active slot.", args![active]),
                    _ => e.detail("There are %d active slots.", args![active]),
                });
            }
            for s in slots {
                c.slots.drop_slot(&c.smgr, &s.name(), me)?;
            }
            Ok(())
        };
        let x = self.xact.tx()?;
        let dropped =
            self.catalog
                .drop_database(x, &s.dbname, s.missing_ok, user, superuser, &busy)?;
        if !dropped {
            self.notices.push(report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "database \"%s\" does not exist, skipping",
                &s.dbname
            ));
        }
        Ok(())
    }

    /// `ExtractSetVariableArgs`: the value to store, `None` for the RESET
    /// forms.
    pub(crate) fn setting_value(&mut self, s: &VariableSetStmt) -> Result<Option<String>> {
        query::settingcmds::setting_value(&mut self.guc, s)
    }

    fn setting_who(&self) -> query::settingcmds::Who {
        let (user, user_name) = self.user();
        query::settingcmds::Who {
            user,
            user_name,
            session_user: self.guc.str("session_authorization").to_string(),
            superuser: self.superuser,
        }
    }

    /// `AlterDatabase`.
    fn alter_database(&mut self, sql: &str, s: &parser::ast::AlterDatabaseStmt) -> Result<()> {
        let pos = |e: PgError, loc: i32| {
            if loc >= 0 {
                e.position(parser::char_position(sql, loc as usize))
            } else {
                e
            }
        };
        let (mut template, mut allow, mut limit, mut spc) = (None, None, None, None);
        for d in &s.options {
            let slot = match d.defname.as_str() {
                "is_template" => &mut template,
                "allow_connections" => &mut allow,
                "connection_limit" => &mut limit,
                "tablespace" => &mut spc,
                n => {
                    return Err(pos(
                        error!(sqlstate::SYNTAX_ERROR, "option \"%s\" not recognized", n),
                        d.location,
                    ));
                }
            };
            if slot.is_some() {
                return Err(pos(
                    error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options"),
                    d.location,
                ));
            }
            *slot = Some(d);
        }
        if let Some(d) = spc {
            if s.options.len() != 1 {
                return Err(pos(
                    error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "option \"%s\" cannot be specified with other options", &d.defname
                    ),
                    d.location,
                ));
            }
            let spcname = def_string(d)?;
            let (user, _) = self.user();
            let (shared, me) = (self.shared.clone(), self.pid);
            let busy = |db: Oid, name: &str| -> Result<()> {
                match other_sessions(&shared, me, db) {
                    0 => Ok(()),
                    n => Err(busy_detail(
                        error!(
                            sqlstate::OBJECT_IN_USE,
                            "database \"%s\" is being accessed by other users", name
                        ),
                        n,
                    )),
                }
            };
            let x = self.xact.tx()?;
            return self
                .catalog
                .move_database(x, &s.dbname, &spcname, user, self.superuser, &busy);
        }
        let template = template
            .filter(|d| d.arg.is_some())
            .map(def_bool)
            .transpose()?;
        let template = template.or(s
            .options
            .iter()
            .any(|d| d.defname == "is_template")
            .then_some(false));
        let allow = allow
            .filter(|d| d.arg.is_some())
            .map(def_bool)
            .transpose()?;
        let allow = allow.or(s
            .options
            .iter()
            .any(|d| d.defname == "allow_connections")
            .then_some(true));
        let limit = match limit {
            Some(d) if d.arg.is_some() => {
                let l = def_int32(d)?;
                if l < -1 {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "invalid connection limit: %d", l
                    ));
                }
                Some(l)
            }
            Some(_) => Some(-1),
            None => None,
        };
        let (user, _) = self.user();
        let x = self.xact.tx()?;
        self.catalog.alter_database_options(
            x,
            &s.dbname,
            user,
            self.superuser,
            template,
            allow,
            limit,
        )
    }

    /// `RenameDatabase`.
    fn rename_database(&mut self, r: &parser::ast::RenameStmt) -> Result<()> {
        let (user, _) = self.user();
        let (shared, me, superuser) = (self.shared.clone(), self.pid, self.superuser);
        let busy = |db: Oid, name: &str| -> Result<()> {
            match other_sessions(&shared, me, db) {
                0 => Ok(()),
                n => Err(busy_detail(
                    error!(
                        sqlstate::OBJECT_IN_USE,
                        "database \"%s\" is being accessed by other users", name
                    ),
                    n,
                )),
            }
        };
        let x = self.xact.tx()?;
        self.catalog.rename_database(
            x,
            r.subname.as_deref().unwrap_or_default(),
            &r.newname,
            user,
            superuser,
            &busy,
        )
    }

    /// `AlterDatabaseOwner`.
    fn alter_database_owner(&mut self, a: &parser::ast::AlterOwnerStmt) -> Result<()> {
        let (user, _) = self.user();
        let r = &a.newowner;
        let name = match r.roletype {
            RoleSpecType::CString => r.rolename.clone().unwrap_or_default(),
            RoleSpecType::SessionUser => self.guc.str("session_authorization").to_string(),
            RoleSpecType::CurrentRole | RoleSpecType::CurrentUser => self.user().1,
            RoleSpecType::Public => "public".to_string(),
        };
        let Some(new_owner) = self.catalog.authid_by_name(&name).map(|a| a.oid) else {
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "role \"%s\" does not exist",
                name.as_str()
            ));
        };
        let dbname = match &a.object {
            Some(Node::String(s)) => s.clone(),
            _ => String::new(),
        };
        let x = self.xact.tx()?;
        self.catalog
            .change_database_owner(x, &dbname, new_owner, user, self.superuser)
    }

    /// `AlterDatabaseSet`.
    fn alter_database_set(&mut self, s: &AlterDatabaseSetStmt) -> Result<()> {
        let w = self.setting_who();
        let x = self.xact.tx()?;
        query::settingcmds::alter_database_set(&mut self.guc, &self.catalog, x, &w, s)
    }

    /// user.c `AlterRoleSet`.
    fn alter_role_set(&mut self, s: &AlterRoleSetStmt) -> Result<()> {
        let w = self.setting_who();
        let x = self.xact.tx()?;
        query::settingcmds::alter_role_set(&mut self.guc, &self.catalog, x, &w, s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use guc::Guc;

    #[test]
    fn setting_arrays() {
        const SU: query::settingcmds::Setter = query::settingcmds::Setter {
            superuser: true,
            grants: None,
        };
        let mut g = Guc::new();
        let a = query::settingcmds::array_add(&mut g, None, "lc_messages", "C", SU).unwrap();
        let a = query::settingcmds::array_add(&mut g, a, "TIMEZONE", "UTC", SU).unwrap();
        let a = query::settingcmds::array_add(&mut g, a, "lc_messages", "POSIX", SU).unwrap();
        assert_eq!(a.as_deref().unwrap(), ["lc_messages=POSIX", "TimeZone=UTC"]);
        assert!(
            query::settingcmds::array_add(&mut g, a.clone(), "work_mem", "nope", SU).is_err()
        );
        assert!(query::settingcmds::array_add(&mut g, a.clone(), "nosuch", "1", SU).is_err());
        let a = query::settingcmds::array_delete(&mut g, a, "lc_messages", SU).unwrap();
        assert_eq!(a.as_deref().unwrap(), ["TimeZone=UTC"]);
        assert_eq!(
            query::settingcmds::array_delete(&mut g, a, "timezone", SU).unwrap(),
            None
        );
        assert_eq!(parse_long_option("a-b=c=d"), ("a_b".into(), Some("c=d")));
    }
}
