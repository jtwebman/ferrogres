//! CREATE DATABASE, DROP DATABASE and ALTER DATABASE/ROLE SET: the
//! catalog side of src/backend/commands/dbcommands.c (`createdb`,
//! `dropdb`, `AlterDatabaseSet`) and src/backend/catalog/pg_db_role_setting.c
//! (`AlterSetting`, `DropSetting`), in the caller's transaction.
//!
//! The caller (the server) parses the statement's options (with their
//! error positions), checks that no other session uses the database, and
//! edits `setconfig` arrays (guc.c `GUCArrayAdd`/`GUCArrayDelete`).
//!
//! Catalog lookups here are MVCC scans with the transaction's latest
//! snapshot, not the session's [`CatalogSnapshot`] rows, so they see
//! databases other sessions just created or dropped. Like all our DDL, no
//! catalog index entries are written (see [`crate::ddl`]).
//!
//! Not here: tablespaces other than `pg_default`, ICU (no ICU library:
//! `ICU is not supported in this build`), locale names checked against
//! the OS (`check_locale`), role membership (only superusers and the owner
//! itself pass ownership and `SET ROLE` checks).

use crate::ddl::{Writer, boolean, ch, int4, name, oid, text};
use crate::rows::make_array;
use crate::{CatalogSnapshot, PgDatabase, PgDbRoleSetting, Row, row_columns, to_row};
use errors::{Result, args, error, sqlstate};
use storage::{Db, Oid, Tid, Transaction, heapam};
use types::Datum;

const PG_DATABASE: Oid = 1262;
const PG_AUTHID: Oid = 1260;
const PG_SHDEPEND: Oid = 1214;
const PG_SHDESCRIPTION: Oid = 2396;
const PG_SHSECLABEL: Oid = 3592;
const BOOTSTRAP_SUPERUSERID: Oid = 10;
const DEFAULT_TABLESPACE: Oid = 1663;
const TEXT_OID: Oid = 25;
/// `DATCONNLIMIT_INVALID_DB`: a DROP DATABASE was interrupted.
const DATCONNLIMIT_INVALID_DB: i32 = -2;
const SQL_ASCII: i32 = 0;
const UTF8: i32 = 6;

/// `pg_enc2name_tbl` names by encoding id (src/common/encnames.c); id 7
/// is unused in 19.
const ENCODINGS: [&str; 42] = [
    "SQL_ASCII",
    "EUC_JP",
    "EUC_CN",
    "EUC_KR",
    "EUC_TW",
    "EUC_JIS_2004",
    "UTF8",
    "",
    "LATIN1",
    "LATIN2",
    "LATIN3",
    "LATIN4",
    "LATIN5",
    "LATIN6",
    "LATIN7",
    "LATIN8",
    "LATIN9",
    "LATIN10",
    "WIN1256",
    "WIN1258",
    "WIN866",
    "WIN874",
    "KOI8R",
    "WIN1251",
    "WIN1252",
    "ISO_8859_5",
    "ISO_8859_6",
    "ISO_8859_7",
    "ISO_8859_8",
    "WIN1250",
    "WIN1253",
    "WIN1254",
    "WIN1255",
    "WIN1257",
    "KOI8U",
    "SJIS",
    "BIG5",
    "GBK",
    "UHC",
    "GB18030",
    "JOHAB",
    "SHIFT_JIS_2004",
];
/// `PG_ENCODING_BE_LAST` (KOI8U): ids above are client-only.
const ENCODING_BE_LAST: i32 = 34;

/// `pg_encoding_to_char`: "" for an invalid id.
pub fn encoding_name(enc: i32) -> &'static str {
    usize::try_from(enc)
        .ok()
        .and_then(|i| ENCODINGS.get(i))
        .unwrap_or(&"")
}

/// `PG_VALID_BE_ENCODING`.
pub fn valid_server_encoding(enc: i32) -> bool {
    (0..=ENCODING_BE_LAST).contains(&enc) && enc != 7
}

/// `pg_char_to_encoding` (`pg_encname_tbl` plus `clean_encoding_name`):
/// the encoding id for a name or alias, -1 if unknown.
pub fn encoding_by_name(name: &str) -> i32 {
    const ALIASES: &[(&str, &str)] = &[
        ("abc", "WIN1258"),
        ("alt", "WIN866"),
        ("iso88591", "LATIN1"),
        ("iso885910", "LATIN6"),
        ("iso885913", "LATIN7"),
        ("iso885914", "LATIN8"),
        ("iso885915", "LATIN9"),
        ("iso885916", "LATIN10"),
        ("iso88592", "LATIN2"),
        ("iso88593", "LATIN3"),
        ("iso88594", "LATIN4"),
        ("iso88599", "LATIN5"),
        ("koi8", "KOI8R"),
        ("mskanji", "SJIS"),
        ("shiftjis", "SJIS"),
        ("tcvn", "WIN1258"),
        ("tcvn5712", "WIN1258"),
        ("unicode", "UTF8"),
        ("vscii", "WIN1258"),
        ("win", "WIN1251"),
        ("win932", "SJIS"),
        ("win936", "GBK"),
        ("win949", "UHC"),
        ("win950", "BIG5"),
        ("windows932", "SJIS"),
        ("windows936", "GBK"),
        ("windows949", "UHC"),
        ("windows950", "BIG5"),
    ];
    let clean = |s: &str| -> String {
        s.chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect()
    };
    let key = clean(name);
    let canonical = ALIASES
        .iter()
        .find(|a| a.0 == key)
        .map_or(key.clone(), |a| clean(a.1));
    // "windows1250" etc. are aliases of "win1250".
    let canonical = match canonical.strip_prefix("windows") {
        Some(n) if n.parse::<u32>().is_ok() => format!("win{n}"),
        _ => canonical,
    };
    ENCODINGS
        .iter()
        .position(|e| !e.is_empty() && clean(e) == canonical)
        .map_or(-1, |i| i as i32)
}

/// chklocale.c `pg_get_encoding_from_locale`, from the locale name alone:
/// C/POSIX allow any encoding; otherwise the codeset after the dot, if we
/// know it; -1 (unknown, trusted) else.
// ponytail: upstream asks the OS (nl_langinfo(CODESET)); names without a
// codeset ("en_US") come out unknown here.
fn encoding_from_locale(locale: &str) -> i32 {
    if locale.eq_ignore_ascii_case("C") || locale.eq_ignore_ascii_case("POSIX") {
        return SQL_ASCII;
    }
    let Some((_, codeset)) = locale.split_once('.') else {
        return -1;
    };
    let codeset = codeset.split('@').next().unwrap_or("");
    let squashed: String = codeset
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match squashed.as_str() {
        "utf8" => UTF8,
        s if s.starts_with("iso8859") => encoding_by_name(s),
        _ => -1,
    }
}

/// What CREATE DATABASE was asked for, options already parsed the way
/// `createdb` extracts them (LOCALE folded into the three locale fields,
/// later options winning).
#[derive(Clone, Debug, Default)]
pub struct CreateDatabase {
    pub name: String,
    pub owner: Option<String>,
    pub template: Option<String>,
    pub encoding: Option<i32>,
    pub collate: Option<String>,
    pub ctype: Option<String>,
    pub locale: Option<String>,
    /// BUILTIN_LOCALE / ICU_LOCALE were given.
    pub builtin_locale_given: bool,
    pub icu_locale_given: bool,
    pub icu_rules: Option<String>,
    /// `COLLPROVIDER_*`: b'b', b'i', b'c'.
    pub locale_provider: Option<u8>,
    pub is_template: bool,
    pub allow_connections: bool,
    /// -1 = unlimited.
    pub connection_limit: i32,
    pub collation_version: Option<String>,
    pub strategy: Option<String>,
    pub tablespace: Option<String>,
    pub oid: Option<Oid>,
}

/// pg_locale.c `builtin_validate_locale`.
fn builtin_validate_locale(encoding: i32, locale: &str) -> Result<&'static str> {
    let (canonical, required) = match locale {
        "C" => ("C", -1),
        "C.UTF-8" | "C.UTF8" => ("C.UTF-8", UTF8),
        "PG_UNICODE_FAST" => ("PG_UNICODE_FAST", UTF8),
        _ => {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "invalid locale name \"%s\" for builtin provider", locale
            ));
        }
    };
    if required >= 0 && encoding != required {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "encoding \"%s\" does not match locale \"%s\"",
            encoding_name(encoding),
            locale
        ));
    }
    Ok(canonical)
}

/// `get_collation_actual_version`.
// ponytail: libc is macOS's answer (no version); glibc and FreeBSD report
// one upstream.
fn collation_actual_version(provider: u8, locale: &str) -> Option<String> {
    match provider {
        b'b' if matches!(locale, "C" | "C.UTF-8" | "PG_UNICODE_FAST") => Some("1".into()),
        _ => None,
    }
}

/// pg_locale.c `check_locale`: does the OS have this locale?
// ponytail: looks in /usr/share/locale (macOS's layout) instead of asking
// newlocale(); other systems accept every name.
fn locale_exists(name: &str) -> bool {
    if name.eq_ignore_ascii_case("C") || name.eq_ignore_ascii_case("POSIX") {
        return true;
    }
    if !cfg!(target_os = "macos") {
        return true;
    }
    !name.is_empty()
        && !name.contains('/')
        && std::path::Path::new("/usr/share/locale")
            .join(name)
            .is_dir()
}

/// pg_collation.c `collprovider_name`.
fn provider_name(p: u8) -> &'static str {
    match p {
        b'b' => "builtin",
        b'i' => "icu",
        b'c' => "libc",
        _ => "",
    }
}

/// dbcommands.c `check_encoding_locale_matches`.
fn check_encoding_locale_matches(
    encoding: i32,
    collate: &str,
    ctype: &str,
    superuser: bool,
) -> Result<()> {
    for (locale, detail) in [
        (
            ctype,
            "The chosen LC_CTYPE setting requires encoding \"%s\".",
        ),
        (
            collate,
            "The chosen LC_COLLATE setting requires encoding \"%s\".",
        ),
    ] {
        let need = encoding_from_locale(locale);
        if !(need == encoding
            || need == SQL_ASCII
            || need == -1
            || encoding == SQL_ASCII && superuser)
        {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "encoding \"%s\" does not match locale \"%s\"",
                encoding_name(encoding),
                locale
            )
            .detail(detail, args![encoding_name(need)]));
        }
    }
    Ok(())
}

/// One visible row of a shared catalog, with where it is.
type Found<R> = Vec<(Tid, R, Vec<Option<Datum>>)>;

impl CatalogSnapshot {
    /// Every row of catalog `R` visible to a fresh snapshot of `x` (so
    /// including what other sessions committed after this catalog
    /// snapshot was taken), with its tid and leading values.
    pub(crate) fn scan_rows<R: Row>(&self, x: &Transaction) -> Result<Found<R>> {
        let relname = self.rel(R::RELID).map_or("", |r| r.relname.as_str());
        let desc = self.tuple_desc(R::RELID);
        let (idx, n) = row_columns::<R>(&desc, relname)?;
        let snap = x.snapshot();
        let mut out = Vec::new();
        for t in x.scan(self.locator(x.cluster(), R::RELID)?, &snap)? {
            let t = t?;
            let row = to_row(x.cluster(), &t, &desc[..n], &idx, relname)?;
            out.push((t.tid, row, t.deform(x.cluster(), &desc)?));
        }
        Ok(out)
    }

    /// `get_db_info` by name.
    fn find_database(&self, x: &Transaction, dbname: &str) -> Result<Option<PgDatabase>> {
        Ok(self
            .scan_rows::<PgDatabase>(x)?
            .into_iter()
            .map(|r| r.1)
            .find(|d| d.datname == dbname))
    }

    /// `object_ownercheck(DatabaseRelationId, ...)`.
    fn check_db_owner(&self, d: &PgDatabase, user: Oid, superuser: bool) -> Result<()> {
        if superuser || d.datdba == user {
            return Ok(());
        }
        Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be owner of database %s", &d.datname
        ))
    }

    /// CREATE DATABASE (`createdb` after option parsing): checks in
    /// stock's order, then the pg_database row, the owner's pg_shdepend
    /// row, the template's pg_shdepend rows for the copy, and the copied
    /// directory (removed again if `x` aborts). `busy(oid, name)` fails if
    /// another session uses the template (`CountOtherDBBackends`). The
    /// caller makes the new database visible after commit.
    pub fn create_database(
        &self,
        x: &Transaction,
        d: &CreateDatabase,
        user: Oid,
        superuser: bool,
        busy: &dyn Fn(Oid, &str) -> Result<()>,
    ) -> Result<Oid> {
        let datdba = match &d.owner {
            Some(o) => {
                self.authid_by_name(o)
                    .ok_or_else(|| {
                        error!(sqlstate::UNDEFINED_OBJECT, "role \"%s\" does not exist", o)
                    })?
                    .oid
            }
            None => user,
        };
        let createdb = superuser || self.authid(user).is_some_and(|a| a.rolcreatedb);
        if !createdb {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to create database"
            ));
        }
        // check_can_set_role
        // ponytail: no pg_auth_members; only superusers may give a database away.
        if !superuser && datdba != user {
            let role = self.authid(datdba).map_or("", |a| a.rolname.as_str());
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be able to SET ROLE \"%s\"", role
            ));
        }
        let dbtemplate = d.template.as_deref().unwrap_or("template1");
        let src = self.find_database(x, dbtemplate)?.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_DATABASE,
                "template database \"%s\" does not exist", dbtemplate
            )
        })?;
        if src.datconnlimit == DATCONNLIMIT_INVALID_DB {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot use invalid database \"%s\" as template", dbtemplate
            )
            .hint("Use DROP DATABASE to drop invalid databases.", args![]));
        }
        if !src.datistemplate && !(superuser || src.datdba == user) {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to copy database \"%s\"", dbtemplate
            ));
        }
        // Both strategies end in the same files; we always copy files.
        if let Some(s) = &d.strategy
            && !s.eq_ignore_ascii_case("wal_log")
            && !s.eq_ignore_ascii_case("file_copy")
        {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid create database strategy \"%s\"", s
            )
            .hint(
                "Valid strategies are \"wal_log\" and \"file_copy\".",
                args![],
            ));
        }

        let encoding = d.encoding.unwrap_or(src.encoding);
        let collate = d.collate.clone().unwrap_or(src.datcollate.clone());
        let ctype = d.ctype.clone().unwrap_or(src.datctype.clone());
        let provider = d.locale_provider.unwrap_or(src.datlocprovider);
        let mut locale = d.locale.clone();
        if locale.is_none() && provider == src.datlocprovider {
            locale = src.datlocale.clone();
        }
        let icu_rules = d.icu_rules.clone().or(src.daticurules.clone());
        if !valid_server_encoding(encoding) {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "invalid server encoding %d", encoding
            ));
        }
        for (category, l) in [("LC_COLLATE", &collate), ("LC_CTYPE", &ctype)] {
            if locale_exists(l) {
                continue;
            }
            let e = errors::PgError::new(
                errors::Severity::Error,
                sqlstate::WRONG_OBJECT_TYPE,
                if category == "LC_COLLATE" {
                    "invalid LC_COLLATE locale name: \"%s\""
                } else {
                    "invalid LC_CTYPE locale name: \"%s\""
                },
                args![l.as_str()],
            );
            return Err(match provider {
                b'b' => e.hint(
                    "If the locale name is specific to the builtin provider, use BUILTIN_LOCALE.",
                    args![],
                ),
                b'i' => e.hint(
                    "If the locale name is specific to the ICU provider, use ICU_LOCALE.",
                    args![],
                ),
                _ => e,
            });
        }
        check_encoding_locale_matches(encoding, &collate, &ctype, superuser)?;
        if provider != b'b' && d.builtin_locale_given {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "BUILTIN_LOCALE cannot be specified unless locale provider is builtin"
            ));
        }
        if provider != b'i' {
            if d.icu_locale_given {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "ICU locale cannot be specified unless locale provider is ICU"
                ));
            }
            if icu_rules.is_some() {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "ICU rules cannot be specified unless locale provider is ICU"
                ));
            }
        }
        match provider {
            b'b' => {
                let l = locale.as_deref().ok_or_else(|| {
                    error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "LOCALE or BUILTIN_LOCALE must be specified"
                    )
                })?;
                locale = Some(builtin_validate_locale(encoding, l)?.into());
            }
            b'i' => {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "ICU is not supported in this build"
                ));
            }
            _ => locale = None,
        }
        if dbtemplate != "template0" {
            let mismatch = |msg, hint, ours: &str, theirs: &str| {
                Err(errors::PgError::new(
                    errors::Severity::Error,
                    sqlstate::INVALID_PARAMETER_VALUE,
                    msg,
                    args![ours, theirs],
                )
                .hint(hint, args![]))
            };
            if encoding != src.encoding {
                return mismatch(
                    "new encoding (%s) is incompatible with the encoding of the template database (%s)",
                    "Use the same encoding as in the template database, or use template0 as template.",
                    encoding_name(encoding),
                    encoding_name(src.encoding),
                );
            }
            if collate != src.datcollate {
                return mismatch(
                    "new collation (%s) is incompatible with the collation of the template database (%s)",
                    "Use the same collation as in the template database, or use template0 as template.",
                    &collate,
                    &src.datcollate,
                );
            }
            if ctype != src.datctype {
                return mismatch(
                    "new LC_CTYPE (%s) is incompatible with the LC_CTYPE of the template database (%s)",
                    "Use the same LC_CTYPE as in the template database, or use template0 as template.",
                    &ctype,
                    &src.datctype,
                );
            }
            if provider != src.datlocprovider {
                return mismatch(
                    "new locale provider (%s) does not match locale provider of the template database (%s)",
                    "Use the same locale provider as in the template database, or use template0 as template.",
                    provider_name(provider),
                    provider_name(src.datlocprovider),
                );
            }
        }
        let version_locale = if provider == b'c' {
            collate.clone()
        } else {
            locale.clone().unwrap_or_default()
        };
        if let Some(srcv) = &src.datcollversion
            && d.collation_version.is_none()
        {
            let Some(actual) = collation_actual_version(provider, &version_locale) else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "template database \"%s\" has a collation version, but no actual collation version could be determined",
                    dbtemplate
                ));
            };
            if &actual != srcv {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "template database \"%s\" has a collation version mismatch", dbtemplate
                )
                .detail(
                    "The template database was created using collation version %s, but the operating system provides version %s.",
                    args![srcv.as_str(), actual.as_str()],
                )
                .hint(
                    "Rebuild all objects in the template database that use the default collation and run ALTER DATABASE %s REFRESH COLLATION VERSION, or build PostgreSQL with the right library version.",
                    args![guc::quote_identifier(dbtemplate, false)],
                ));
            }
        }
        let collversion = (d.collation_version.clone())
            .or(src.datcollversion.clone())
            .or_else(|| collation_actual_version(provider, &version_locale));

        let tablespace = match d.tablespace.as_deref() {
            None => src.dattablespace,
            // ponytail: no pg_tablespace lookups; only the built-in two.
            Some("pg_default") => DEFAULT_TABLESPACE,
            Some("pg_global") => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "pg_global cannot be used as default tablespace"
                ));
            }
            Some(t) => {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "tablespace \"%s\" does not exist", t
                ));
            }
        };
        let databases = self.scan_rows::<PgDatabase>(x)?;
        if databases.iter().any(|r| r.1.datname == d.name) {
            return Err(error!(
                sqlstate::DUPLICATE_DATABASE,
                "database \"%s\" already exists", &d.name
            ));
        }
        busy(src.oid, dbtemplate)?;

        let c = x.cluster();
        let dir_taken = |o: Oid| c.smgr.dir_exists(&storage::smgr::db_path(tablespace, o));
        let dboid = match d.oid {
            Some(o) => {
                if let Some(r) = databases.iter().find(|r| r.1.oid == o) {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "database OID %u is already in use by database \"%s\"", o, &r.1.datname
                    ));
                }
                if dir_taken(o) {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "data directory with the specified OID %u already exists", o
                    ));
                }
                o
            }
            None => self.new_oid(x, |o| {
                databases.iter().any(|r| r.1.oid == o) || dir_taken(o)
            })?,
        };

        let opt_text = |v: &Option<String>| v.as_deref().and_then(text);
        let w = Writer { snap: self, x };
        w.insert(
            PG_DATABASE,
            vec![
                ("oid", oid(dboid)),
                ("datname", name(&d.name)),
                ("datdba", oid(datdba)),
                ("encoding", int4(encoding)),
                ("datlocprovider", ch(provider)),
                ("datistemplate", boolean(d.is_template)),
                ("datallowconn", boolean(d.allow_connections)),
                ("dathasloginevt", boolean(src.dathasloginevt)),
                ("datconnlimit", int4(d.connection_limit)),
                ("datfrozenxid", Some(Datum::from_oid(src.datfrozenxid))),
                ("datminmxid", Some(Datum::from_oid(src.datminmxid))),
                ("dattablespace", oid(tablespace)),
                ("datcollate", text(&collate)),
                ("datctype", text(&ctype)),
                ("datlocale", opt_text(&locale)),
                ("daticurules", opt_text(&icu_rules)),
                ("datcollversion", opt_text(&collversion)),
                ("datacl", None),
            ],
        )?;
        // recordDependencyOnOwner (the bootstrap superuser is pinned).
        if datdba != BOOTSTRAP_SUPERUSERID {
            w.insert(
                PG_SHDEPEND,
                vec![
                    ("dbid", oid(0)),
                    ("classid", oid(PG_DATABASE)),
                    ("objid", oid(dboid)),
                    ("objsubid", int4(0)),
                    ("refclassid", oid(PG_AUTHID)),
                    ("refobjid", oid(datdba)),
                    ("deptype", ch(b'o')),
                ],
            )?;
        }
        // copyTemplateDependencies
        let sd_desc = self.tuple_desc(PG_SHDEPEND);
        let sd_loc = self.write_locator(x, PG_SHDEPEND)?;
        let snap = x.snapshot();
        let mut copies = Vec::new();
        for t in x.scan(sd_loc, &snap)? {
            let mut v = t?.deform(x.cluster(), &sd_desc)?;
            if v[0].as_ref().map(|d| d.as_oid()) == Some(src.oid) {
                v[0] = oid(dboid);
                copies.push(v);
            }
        }
        for v in copies {
            self.tuple_insert(x, PG_SHDEPEND, sd_loc, &sd_desc, &v)?;
        }

        let from = Db {
            oid: src.oid,
            tablespace: src.dattablespace,
        };
        let to = Db {
            oid: dboid,
            tablespace,
        };
        x.create_database_dir(from, to)?;
        Ok(dboid)
    }

    /// DROP DATABASE (`dropdb`): `Ok(false)` if it doesn't exist and
    /// `missing_ok` (the caller sends the NOTICE). `busy(oid, name)` fails
    /// if other sessions use it (and ends them first for FORCE). The
    /// directory goes when `x` commits.
    pub fn drop_database(
        &self,
        x: &Transaction,
        dbname: &str,
        missing_ok: bool,
        user: Oid,
        superuser: bool,
        busy: &dyn Fn(Oid, &str) -> Result<()>,
    ) -> Result<bool> {
        let Some(d) = self.find_database(x, dbname)? else {
            if missing_ok {
                return Ok(false);
            }
            return Err(error!(
                sqlstate::UNDEFINED_DATABASE,
                "database \"%s\" does not exist", dbname
            ));
        };
        self.check_db_owner(&d, user, superuser)?;
        if d.datistemplate {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "cannot drop a template database"
            ));
        }
        if d.oid == self.db.oid {
            return Err(error!(
                sqlstate::OBJECT_IN_USE,
                "cannot drop the currently open database"
            ));
        }
        busy(d.oid, dbname)?;
        let db = d.oid;
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        // DeleteSharedComments, DeleteSharedSecurityLabel
        for rel in [PG_SHDESCRIPTION, PG_SHSECLABEL] {
            self.delete_where(x, rel, 2, |v| o(v, 0) == db && o(v, 1) == PG_DATABASE)?;
        }
        // DropSetting(db, InvalidOid)
        self.delete_where(x, PgDbRoleSetting::RELID, 1, |v| o(v, 0) == db)?;
        // dropDatabaseDependencies
        self.delete_where(x, PG_SHDEPEND, 3, |v| {
            o(v, 0) == db || (o(v, 0) == 0 && o(v, 1) == PG_DATABASE && o(v, 2) == db)
        })?;
        self.delete_where(x, PG_DATABASE, 1, |v| o(v, 0) == db)?;
        x.drop_database_dir(Db {
            oid: db,
            tablespace: d.dattablespace,
        });
        Ok(true)
    }

    /// ALTER DATABASE name SET TABLESPACE spc (`movedb`): the directory is
    /// copied now and the old one removed when `x` commits (the new one if
    /// it aborts). `busy(oid, name)` fails if other sessions use it.
    // matches src/backend/commands/dbcommands.c movedb
    #[allow(clippy::too_many_arguments)]
    pub fn move_database(
        &self,
        x: &Transaction,
        dbname: &str,
        spcname: &str,
        user: Oid,
        superuser: bool,
        busy: &dyn Fn(Oid, &str) -> Result<()>,
    ) -> Result<()> {
        let d = self.find_database(x, dbname)?.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_DATABASE,
                "database \"%s\" does not exist", dbname
            )
        })?;
        self.check_db_owner(&d, user, superuser)?;
        if d.oid == self.db.oid {
            return Err(error!(
                sqlstate::OBJECT_IN_USE,
                "cannot change the tablespace of the currently open database"
            ));
        }
        let t = self.tablespace_by_name(x, spcname)?.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "tablespace \"%s\" does not exist", spcname
            )
        })?;
        // pg_tablespace_aclcheck(ACL_CREATE): superusers and the owner.
        if !superuser && t.spcowner != user {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied for tablespace %s", spcname
            ));
        }
        if t.oid == storage::smgr::GLOBAL_TABLESPACE {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "pg_global cannot be used as default tablespace"
            ));
        }
        if t.oid == d.dattablespace {
            return Ok(());
        }
        busy(d.oid, dbname)?;
        // ponytail: stock allows an empty leftover directory (rmdir's it).
        let c = x.cluster();
        if c.smgr.dir_exists(&storage::smgr::db_path(t.oid, d.oid)) {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "some relations of database \"%s\" are already in tablespace \"%s\"",
                dbname,
                spcname
            )
            .hint(
                "You must move them back to the database's default tablespace before using this command.",
                args![],
            ));
        }
        self.update_cols(
            x,
            PG_DATABASE,
            &[("oid", d.oid as i64)],
            &[("dattablespace", oid(t.oid))],
        )?;
        let from = Db {
            oid: d.oid,
            tablespace: d.dattablespace,
        };
        x.create_database_dir(
            from,
            Db {
                oid: d.oid,
                tablespace: t.oid,
            },
        )?;
        x.drop_database_dir(from);
        x.command_counter_increment()
    }

    /// ALTER DATABASE name [WITH] IS_TEMPLATE / ALLOW_CONNECTIONS /
    /// CONNECTION LIMIT (`AlterDatabase` after option parsing; the caller
    /// checked the limit).
    #[allow(clippy::too_many_arguments)]
    pub fn alter_database_options(
        &self,
        x: &Transaction,
        dbname: &str,
        user: Oid,
        superuser: bool,
        template: Option<bool>,
        allow_conn: Option<bool>,
        conn_limit: Option<i32>,
    ) -> Result<()> {
        let d = self.find_database(x, dbname)?.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_DATABASE,
                "database \"%s\" does not exist", dbname
            )
        })?;
        if d.datconnlimit == DATCONNLIMIT_INVALID_DB {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot alter invalid database \"%s\"", dbname
            )
            .hint("Use DROP DATABASE to drop invalid databases.", args![]));
        }
        self.check_db_owner(&d, user, superuser)?;
        if allow_conn == Some(false) && d.oid == self.db.oid {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "cannot disallow connections for current database"
            ));
        }
        let mut sets = Vec::new();
        if let Some(t) = template {
            sets.push(("datistemplate", boolean(t)));
        }
        if let Some(a) = allow_conn {
            sets.push(("datallowconn", boolean(a)));
        }
        if let Some(l) = conn_limit {
            sets.push(("datconnlimit", int4(l)));
        }
        self.update_cols(x, PG_DATABASE, &[("oid", d.oid as i64)], &sets)?;
        x.command_counter_increment()
    }

    /// `SetDatabaseHasLoginEventTriggers` and the clearing in
    /// `EventTriggerOnLogin`: `pg_database.dathasloginevt` of `db`.
    pub fn set_database_has_login_evt(&self, x: &Transaction, db: Oid, on: bool) -> Result<()> {
        if self.database(db).is_some_and(|d| d.dathasloginevt == on) {
            return Ok(());
        }
        self.update_cols(
            x,
            PG_DATABASE,
            &[("oid", db as i64)],
            &[("dathasloginevt", boolean(on))],
        )?;
        x.command_counter_increment()
    }

    /// ALTER DATABASE old RENAME TO new (`RenameDatabase`); `busy(oid,
    /// name)` fails if other sessions use it.
    pub fn rename_database(
        &self,
        x: &Transaction,
        old: &str,
        new: &str,
        user: Oid,
        superuser: bool,
        busy: &dyn Fn(Oid, &str) -> Result<()>,
    ) -> Result<()> {
        if new.contains(['\n', '\r']) {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "database name \"%s\" contains a newline or carriage return character", new
            ));
        }
        let d = self.find_database(x, old)?.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_DATABASE,
                "database \"%s\" does not exist", old
            )
        })?;
        self.check_db_owner(&d, user, superuser)?;
        if !(superuser || self.authid(user).is_some_and(|a| a.rolcreatedb)) {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to rename database"
            ));
        }
        if self.find_database(x, new)?.is_some() {
            return Err(error!(
                sqlstate::DUPLICATE_DATABASE,
                "database \"%s\" already exists", new
            ));
        }
        if d.oid == self.db.oid {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "current database cannot be renamed"
            ));
        }
        busy(d.oid, old)?;
        self.update_cols(
            x,
            PG_DATABASE,
            &[("oid", d.oid as i64)],
            &[("datname", name(new))],
        )?;
        x.command_counter_increment()
    }

    /// ALTER DATABASE name OWNER TO (`AlterDatabaseOwner`): the owner, the
    /// ACL (`aclnewowner`) and the dependencies on both.
    pub fn change_database_owner(
        &self,
        x: &Transaction,
        dbname: &str,
        new_owner: Oid,
        user: Oid,
        superuser: bool,
    ) -> Result<()> {
        let d = self.find_database(x, dbname)?.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_DATABASE,
                "database \"%s\" does not exist", dbname
            )
        })?;
        if d.datdba == new_owner {
            return Ok(());
        }
        self.check_db_owner(&d, user, superuser)?;
        if !(superuser || self.member_can_set_role(user, new_owner)) {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be able to SET ROLE \"%s\"",
                self.role_name(new_owner)
            ));
        }
        if !(superuser || self.authid(user).is_some_and(|a| a.rolcreatedb)) {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to change owner of database"
            ));
        }
        let old_acl = self.acl(PG_DATABASE, d.oid, 0).cloned();
        let new_acl = old_acl
            .as_ref()
            .map(|a| CatalogSnapshot::aclnewowner(a, d.datdba, new_owner));
        let mut sets = vec![("datdba", oid(new_owner))];
        if let Some(a) = &new_acl {
            sets.push(("datacl", Some(crate::acl_to_datum(a))));
        }
        self.update_cols(x, PG_DATABASE, &[("oid", d.oid as i64)], &sets)?;
        // changeDependencyOnOwner
        self.delete_where(x, PG_SHDEPEND, 7, |v| {
            let o = |i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
            o(0) == 0
                && o(1) == PG_DATABASE
                && o(2) == d.oid
                && v[6].as_ref().map(|d| d.as_char()) == Some(b'o')
        })?;
        if new_owner != BOOTSTRAP_SUPERUSERID {
            Writer { snap: self, x }.insert(
                PG_SHDEPEND,
                vec![
                    ("dbid", oid(0)),
                    ("classid", oid(PG_DATABASE)),
                    ("objid", oid(d.oid)),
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
                PG_DATABASE,
                d.oid,
                0,
                0,
                &strip(old, d.datdba),
                &strip(new, new_owner),
            )?;
        }
        x.command_counter_increment()
    }

    /// The database for ALTER DATABASE name SET (`get_database_oid` plus
    /// the ownership check).
    pub fn alter_database_target(
        &self,
        x: &Transaction,
        dbname: &str,
        user: Oid,
        superuser: bool,
    ) -> Result<Oid> {
        let d = self.find_database(x, dbname)?.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_DATABASE,
                "database \"%s\" does not exist", dbname
            )
        })?;
        self.check_db_owner(&d, user, superuser)?;
        Ok(d.oid)
    }

    /// `AlterSetting`: replace the `setconfig` of (`db`, `role`) with
    /// `edit(old)`; no array left deletes the row, a new one is inserted.
    pub fn alter_setting(
        &self,
        x: &Transaction,
        db: Oid,
        role: Oid,
        edit: impl FnOnce(Option<Vec<String>>) -> Result<Option<Vec<String>>>,
    ) -> Result<()> {
        let found = self
            .scan_rows::<PgDbRoleSetting>(x)?
            .into_iter()
            .find(|r| r.1.setdatabase == db && r.1.setrole == role);
        let new = edit(found.as_ref().and_then(|r| r.1.setconfig.clone()))?;
        let relid = PgDbRoleSetting::RELID;
        let loc = self.write_locator(x, relid)?;
        let desc = self.tuple_desc(relid);
        let array = |items: Vec<String>| {
            let elems: Vec<Datum> = items
                .iter()
                .map(|s| Datum::from_bytes(s.as_bytes()))
                .collect();
            Some(make_array(TEXT_OID, 1, &elems, -1, b'i'))
        };
        let tuple_failed = |_| error!(sqlstate::INTERNAL_ERROR, "tuple concurrently updated");
        match (found, new) {
            (Some((tid, _, mut vals)), Some(items)) => {
                vals[2] = array(items);
                self.tuple_update(x, relid, loc, tid, &desc, &vals)?
                    .map_err(tuple_failed)?;
            }
            (Some((tid, _, _)), None) => {
                heapam::delete(x, loc, tid)?.map_err(tuple_failed)?;
            }
            (None, Some(items)) => {
                self.tuple_insert(x, relid, loc, &desc, &[oid(db), oid(role), array(items)])?;
            }
            (None, None) => {}
        }
        Ok(())
    }

    /// The `setconfig` arrays a session in `db` logging in as `role`
    /// applies, in `process_settings` order (database+role, role,
    /// database, all), each with its source rank (0..4).
    pub fn login_settings(&self, db: Oid, role: Oid) -> Vec<(usize, &[String])> {
        let keys = [(db, role), (0, role), (db, 0), (0, 0)];
        let mut out = Vec::new();
        for (rank, k) in keys.iter().enumerate() {
            for s in &self.rows.db_role_setting {
                if (s.setdatabase, s.setrole) == *k
                    && let Some(c) = &s.setconfig
                {
                    out.push((rank, c.as_slice()));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodings() {
        assert_eq!(encoding_by_name("UTF8"), 6);
        assert_eq!(encoding_by_name("utf-8"), 6);
        assert_eq!(encoding_by_name("Unicode"), 6);
        assert_eq!(encoding_by_name("latin1"), 8);
        assert_eq!(encoding_by_name("ISO-8859-1"), 8);
        assert_eq!(encoding_by_name("windows-1252"), 24);
        assert_eq!(encoding_by_name("SJIS"), 35);
        assert!(!valid_server_encoding(35));
        assert_eq!(encoding_by_name("nope"), -1);
        assert_eq!(encoding_by_name("MULE_INTERNAL"), -1);
        assert_eq!(encoding_name(6), "UTF8");
        assert_eq!(encoding_from_locale("en_US.UTF-8"), UTF8);
        assert_eq!(encoding_from_locale("C"), SQL_ASCII);
        assert_eq!(encoding_from_locale("de_DE.ISO8859-1"), 8);
        assert_eq!(encoding_from_locale("en_US"), -1);
    }
}
