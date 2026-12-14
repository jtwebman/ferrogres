//! CREATE / ALTER ... REFRESH VERSION / DROP COLLATION (matches
//! src/backend/commands/collationcmds.c, catalog/pg_collation.c); RENAME,
//! OWNER TO and SET SCHEMA go through `opcmds` (alter.c).
//!
//! Only the C/POSIX/builtin collations have their own ordering; libc and ICU
//! locales are checked against the names the database already knows (initdb
//! imported them) and compare as C for now (no locale data, no ICU).

use crate::QueryCtx;
use crate::analyze::Cx;
use crate::basetype::{def_get_boolean, def_get_string};
use crate::opcmds::{check_schema_create, creation_namespace, name_list, names_of, skip};
use crate::utility::UtilityResult;
use catalog::{CatalogSnapshot, NewCollation, PG_COLLATION};
use errors::{PgError, Result, args, error, report, sqlstate};
use parser::ast::{self, DefElem, DropBehavior, Node, ObjectType, Stmt};
use storage::Oid;

const DEFAULT_COLLATION_OID: Oid = 100;
const UTF8: i32 = 6;

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Define(d) => d.kind == ObjectType::Collation,
        Stmt::AlterCollation(_) | Stmt::AlterDatabaseRefreshColl(_) => true,
        Stmt::Drop(d) => d.remove_type == ObjectType::Collation,
        _ => false,
    }
}

fn tag(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::Define(_) => "CREATE COLLATION",
        Stmt::AlterCollation(_) => "ALTER COLLATION",
        Stmt::AlterDatabaseRefreshColl(_) => "ALTER DATABASE",
        _ => "DROP COLLATION",
    }
}

pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction",
            tag(stmt)
        ));
    }
    let mut notices = Vec::new();
    let catalog = match stmt {
        Stmt::Define(d) => define(&cx, ctx, d, &mut notices)?,
        Stmt::AlterCollation(a) => Some(refresh_version(&cx, ctx, a, &mut notices)?),
        Stmt::AlterDatabaseRefreshColl(a) => refresh_db_version(ctx, &a.dbname, &mut notices)?,
        Stmt::Drop(d) => drop_objects(&cx, ctx, d, &mut notices)?,
        _ => unreachable!(),
    };
    Ok(UtilityResult {
        tag: tag(stmt).into(),
        catalog,
        notices,
        rows: None,
    })
}

pub(crate) fn encoding(cat: &CatalogSnapshot) -> i32 {
    cat.database(cat.db.oid).map_or(UTF8, |d| d.encoding)
}

/// `get_collation_oid`: a collation by (possibly qualified) name.
pub(crate) fn lookup(cx: &Cx, names: &[String], missing_ok: bool) -> Result<Option<Oid>> {
    match crate::indexcmds::collation_oid(cx.cat, cx.sp, names) {
        Ok(o) => Ok(Some(o)),
        Err(_) if missing_ok => Ok(None),
        Err(e) => Err(e),
    }
}

/// `IsThereCollationInNamespace`.
pub(crate) fn is_there_in_namespace(cat: &CatalogSnapshot, name: &str, ns: Oid) -> Result<()> {
    let enc = encoding(cat);
    let nsp = || {
        cat.namespace(ns)
            .map_or(String::new(), |n| n.nspname.clone())
    };
    if cat.collation_by_name(name, enc, ns).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "collation \"%s\" for encoding \"%s\" already exists in schema \"%s\"",
            name,
            catalog::encoding_name(enc),
            nsp()
        ));
    }
    if cat.collation_by_name(name, -1, ns).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "collation \"%s\" already exists in schema \"%s\"",
            name,
            nsp()
        ));
    }
    Ok(())
}

/// `get_collation_actual_version`: libc has no version here (stock on this
/// platform gives NULL), the builtin ones are "1", ICU's is the one the
/// database's own ICU collations were made with.
pub(crate) fn actual_version(
    cat: &CatalogSnapshot,
    provider: u8,
    locale: &str,
) -> Result<Option<String>> {
    Ok(match provider {
        b'b' => match locale {
            "C" | "C.UTF-8" | "PG_UNICODE_FAST" => Some("1".into()),
            _ => {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "invalid locale name \"%s\" for builtin provider", locale
                ));
            }
        },
        b'i' => Some(cat.icu_actual_version(locale)),
        _ => None,
    })
}

/// `pg_collation_actual_version`.
pub(crate) fn actual_version_of(cat: &CatalogSnapshot, collid: Oid) -> Result<Option<String>> {
    if collid == DEFAULT_COLLATION_OID {
        let Some(d) = cat.database(cat.db.oid) else {
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "database with OID %u does not exist", cat.db.oid
            ));
        };
        let loc = if d.datlocprovider == b'c' {
            d.datcollate.clone()
        } else {
            d.datlocale.clone().unwrap_or_default()
        };
        return actual_version(cat, d.datlocprovider, &loc);
    }
    let Some(c) = cat.collation(collid) else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "collation with OID %u does not exist", collid
        ));
    };
    let loc = if c.collprovider == b'c' {
        c.collcollate.clone()
    } else {
        c.colllocale.clone()
    };
    actual_version(cat, c.collprovider, loc.as_deref().unwrap_or_default())
}

fn conflicting(cx: &Cx, d: &DefElem) -> PgError {
    cx.pos(
        error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options"),
        d.location,
    )
}

fn plain_conflict(detail: &'static str) -> PgError {
    error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options").detail(detail, vec![])
}

/// A libc locale name the system knows: the ones initdb found, C and POSIX.
// ponytail: no newlocale(); a name must already be in pg_collation.
fn libc_locale_exists(cat: &CatalogSnapshot, name: &str) -> bool {
    matches!(name, "C" | "POSIX")
        || cat
            .rows
            .collation
            .iter()
            .any(|c| c.collprovider == b'c' && c.collcollate.as_deref() == Some(name))
}

/// A report at `icu_validation_level` (`None` when disabled or below what
/// a client sees).
fn icu_report(level: Option<&str>, e: PgError) -> Result<Option<PgError>> {
    match level.unwrap_or("warning") {
        "error" => Err(e),
        "warning" => Ok(Some(PgError {
            severity: errors::Severity::Warning,
            ..e
        })),
        "notice" => Ok(Some(PgError {
            severity: errors::Severity::Notice,
            ..e
        })),
        _ => Ok(None),
    }
}

/// `icu_language_tag` (pg_locale.c): the BCP 47 form of an ICU locale,
/// with a notice when it differs; the locale as given when it can't be
/// converted (reported at `icu_validation_level`).
pub(crate) fn icu_language_tag(
    l: &str,
    level: Option<&str>,
    notices: &mut Vec<PgError>,
) -> Result<String> {
    match uca::language_tag(l) {
        Ok(tag) => {
            if tag != l {
                notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "using standard form \"%s\" for ICU locale \"%s\"",
                    tag.as_str(),
                    l
                ));
            }
            Ok(tag)
        }
        Err(e) => {
            let err = error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "could not convert locale name \"%s\" to language tag: %s", l, e
            );
            notices.extend(icu_report(level, err)?);
            Ok(l.to_string())
        }
    }
}

/// `icu_validate_locale` (pg_locale.c): a known language (one of the ICU
/// locales initdb imported), and a collator that opens.
pub(crate) fn icu_validate_locale(
    cat: &CatalogSnapshot,
    l: &str,
    level: Option<&str>,
    notices: &mut Vec<PgError>,
) -> Result<()> {
    if level == Some("disabled") {
        return Ok(());
    }
    let lang = uca::language_of(l);
    let known = matches!(lang.as_str(), "" | "root" | "und")
        || cat.rows.collation.iter().any(|c| {
            c.collprovider == b'i'
                && c.colllocale
                    .as_deref()
                    .is_some_and(|o| uca::language_of(o) == lang)
        });
    if !known {
        let err = error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "ICU locale \"%s\" has unknown language \"%s\"",
            l,
            lang.as_str()
        )
        .hint(
            "To disable ICU locale validation, set the parameter \"%s\" to \"%s\".",
            args!["icu_validation_level", "disabled"],
        );
        notices.extend(icu_report(level, err)?);
    }
    if let Err(e) = uca::Collator::open(l) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "could not open collator for locale \"%s\": %s", l, e
        ));
    }
    Ok(())
}

/// `DefineCollation`.
fn define(
    cx: &Cx,
    ctx: &QueryCtx,
    d: &ast::DefineStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let (ns, name) = creation_namespace(cx, &d.defnames)?;
    check_schema_create(cat, ctx, ns)?;
    let mut el: [Option<&DefElem>; 8] = [None; 8];
    const KEYS: [&str; 8] = [
        "from",
        "locale",
        "lc_collate",
        "lc_ctype",
        "provider",
        "deterministic",
        "rules",
        "version",
    ];
    for def in &d.definition {
        let Some(i) = KEYS.iter().position(|k| *k == def.defname) else {
            return Err(cx.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "collation attribute \"%s\" not recognized",
                    def.defname.as_str()
                ),
                def.location,
            ));
        };
        if el[i].is_some() {
            return Err(conflicting(cx, def));
        }
        el[i] = Some(def);
    }
    let [
        from,
        locale,
        lc_collate,
        lc_ctype,
        provider,
        determ,
        rules,
        version,
    ] = el;
    if locale.is_some() && (lc_collate.is_some() || lc_ctype.is_some()) {
        return Err(plain_conflict(
            "LOCALE cannot be specified together with LC_COLLATE or LC_CTYPE.",
        ));
    }
    if from.is_some() && d.definition.len() != 1 {
        return Err(plain_conflict(
            "FROM cannot be specified together with any other options.",
        ));
    }
    let (mut collate, mut ctype, mut loc, mut icurules): (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let (prov, deterministic, enc);
    let mut collversion: Option<String> = None;
    if let Some(f) = from {
        let names = match &f.arg {
            Some(a) => names_of(a),
            None => Vec::new(),
        };
        let id = lookup(cx, &names, false)?.unwrap();
        let c = cat.collation(id).unwrap();
        prov = c.collprovider;
        deterministic = c.collisdeterministic;
        enc = c.collencoding;
        (collate, ctype, loc, icurules) = (
            c.collcollate.clone(),
            c.collctype.clone(),
            c.colllocale.clone(),
            c.collicurules.clone(),
        );
        if prov == b'd' {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "collation \"default\" cannot be copied"
            ));
        }
    } else {
        (collate, ctype, loc, icurules) = (None, None, None, None);
        let provstr = provider.map(def_get_string).transpose()?;
        deterministic = match determ {
            Some(e) => def_get_boolean(e)?,
            None => true,
        };
        if let Some(r) = rules {
            icurules = Some(def_get_string(r)?);
        }
        if let Some(v) = version {
            collversion = Some(def_get_string(v)?);
        }
        prov = match provstr.as_deref().map(str::to_ascii_lowercase).as_deref() {
            Some("builtin") => b'b',
            Some("icu") => b'i',
            Some("libc") | None => b'c',
            Some(_) => {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "unrecognized collation provider: %s",
                    provstr.unwrap().as_str()
                ));
            }
        };
        if let Some(l) = locale {
            let s = def_get_string(l)?;
            if prov == b'c' {
                collate = Some(s.clone());
                ctype = Some(s);
            } else {
                loc = Some(s);
            }
        }
        if let Some(l) = lc_collate {
            collate = Some(def_get_string(l)?);
        }
        if let Some(l) = lc_ctype {
            ctype = Some(def_get_string(l)?);
        }
        let must = |what: &'static str| {
            error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "parameter \"%s\" must be specified", what
            )
        };
        match prov {
            b'b' => {
                let l = loc.clone().ok_or_else(|| must("locale"))?;
                // builtin_validate_locale
                let canon = match l.as_str() {
                    "C" => "C",
                    "C.UTF-8" | "C.UTF8" => "C.UTF-8",
                    "PG_UNICODE_FAST" => "PG_UNICODE_FAST",
                    _ => {
                        return Err(error!(
                            sqlstate::WRONG_OBJECT_TYPE,
                            "invalid locale name \"%s\" for builtin provider",
                            l.as_str()
                        ));
                    }
                };
                if canon != "C" && encoding(cat) != UTF8 {
                    return Err(error!(
                        sqlstate::WRONG_OBJECT_TYPE,
                        "encoding \"%s\" does not match locale \"%s\"",
                        catalog::encoding_name(encoding(cat)),
                        l.as_str()
                    ));
                }
                loc = Some(canon.to_string());
            }
            b'c' => {
                let c = collate.clone().ok_or_else(|| must("lc_collate"))?;
                let t = ctype.clone().ok_or_else(|| must("lc_ctype"))?;
                for n in [&c, &t] {
                    if !libc_locale_exists(cat, n) {
                        return Err(error!(
                            sqlstate::INVALID_PARAMETER_VALUE,
                            "could not create locale \"%s\": No such file or directory",
                            n.as_str()
                        )
                        .detail(
                            "The operating system could not find any locale data for the locale name \"%s\".",
                            args![n.as_str()],
                        ));
                    }
                }
            }
            _ => {
                let l = loc.clone().ok_or_else(|| must("locale"))?;
                let level = ctx.guc.guc().get("icu_validation_level");
                // sent even when the statement fails later
                let mut sent = ctx.session.notices.borrow_mut();
                let l = icu_language_tag(&l, level.as_deref(), &mut sent)?;
                icu_validate_locale(cat, &l, level.as_deref(), &mut sent)?;
                loc = Some(l);
            }
        }
        if !deterministic && prov != b'i' {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "nondeterministic collations not supported with this provider"
            ));
        }
        if icurules.is_some() && prov != b'i' {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "ICU rules cannot be specified unless locale provider is ICU"
            ));
        }
        enc = match prov {
            b'b' => {
                if loc.as_deref() == Some("C") {
                    -1
                } else {
                    UTF8
                }
            }
            b'i' => -1,
            _ => encoding(cat),
        };
    }
    if collversion.is_none() {
        let l = if prov == b'c' { &collate } else { &loc };
        collversion = actual_version(cat, prov, l.as_deref().unwrap_or_default())?;
    }
    // pg_newlocale_from_collation's version check (after the insert upstream)
    let mut warning = None;
    if let Some(rec) = &collversion {
        let l = if prov == b'c' { &collate } else { &loc };
        match actual_version(cat, prov, l.as_deref().unwrap_or_default())? {
            None => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "collation \"%s\" has no actual version, but a version was recorded",
                    name.as_str()
                ));
            }
            Some(act) if &act != rec => {
                let nsp = cat
                    .namespace(ns)
                    .map_or(String::new(), |n| n.nspname.clone());
                let q = format!(
                    "{}.{}",
                    guc::quote_identifier(&nsp, false),
                    guc::quote_identifier(&name, false)
                );
                warning = Some(
                    report!(
                        Warning,
                        sqlstate::WARNING,
                        "collation \"%s\" has version mismatch",
                        name.as_str()
                    )
                    .detail(
                        "The collation in the database was created using version %s, but the operating system provides version %s.",
                        args![rec.as_str(), act.as_str()],
                    )
                    .hint(
                        "Rebuild all objects affected by this collation and run ALTER COLLATION %s REFRESH VERSION, or build PostgreSQL with the right library version.",
                        args![q],
                    ),
                );
            }
            _ => {}
        }
    }
    // pg_newlocale_from_collation after the insert upstream: rules must parse
    if let (Some(r), b'i') = (&icurules, prov) {
        let l = loc.as_deref().unwrap_or_default();
        if let Err(e) = uca::Collator::with_rules(l, r) {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "could not open collator for locale \"%s\" with rules \"%s\": %s",
                l,
                r.as_str(),
                e
            ));
        }
    }
    // CollationCreate: duplicates
    let dup = |e: i32| cat.collation_by_name(&name, e, ns).is_some();
    let exists_msg = if dup(enc) {
        Some(enc)
    } else if enc == -1 && dup(encoding(cat)) || enc != -1 && dup(-1) {
        Some(-1)
    } else {
        None
    };
    if let Some(e) = exists_msg {
        let same = e == enc;
        if d.if_not_exists {
            if let Some(c) = cat.collation_by_name(&name, e, ns) {
                crate::extension::check_membership_in_current_extension(cx, ctx, (3456, c.oid, 0))?;
            }
            notices.push(if same && enc != -1 {
                report!(
                    Notice,
                    sqlstate::DUPLICATE_OBJECT,
                    "collation \"%s\" for encoding \"%s\" already exists, skipping",
                    name.as_str(),
                    catalog::encoding_name(enc)
                )
            } else {
                report!(
                    Notice,
                    sqlstate::DUPLICATE_OBJECT,
                    "collation \"%s\" already exists, skipping",
                    name.as_str()
                )
            });
            return Ok(None);
        }
        return Err(if same && enc != -1 {
            error!(
                sqlstate::DUPLICATE_OBJECT,
                "collation \"%s\" for encoding \"%s\" already exists",
                name.as_str(),
                catalog::encoding_name(enc)
            )
        } else {
            error!(
                sqlstate::DUPLICATE_OBJECT,
                "collation \"%s\" already exists",
                name.as_str()
            )
        });
    }
    let (_, snap) = cat.collation_insert(
        ctx.xact,
        &NewCollation {
            name: &name,
            namespace: ns,
            owner: ctx.role,
            provider: prov,
            deterministic,
            encoding: enc,
            collate: collate.as_deref(),
            ctype: ctype.as_deref(),
            locale: loc.as_deref(),
            icurules: icurules.as_deref(),
            version: collversion.as_deref(),
        },
    )?;
    notices.extend(warning);
    Ok(Some(snap))
}

/// `AlterDatabaseRefreshColl` (dbcommands.c).
// ponytail: a changed version isn't written back (datcollversion never
// differs here: the provider versions are fixed)
fn refresh_db_version(
    ctx: &QueryCtx,
    dbname: &str,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = ctx.catalog;
    let d = cat.database_by_name(dbname).ok_or_else(|| {
        error!(
            sqlstate::UNDEFINED_DATABASE,
            "database \"%s\" does not exist", dbname
        )
    })?;
    if !crate::aclchk::owns(ctx, d.datdba) {
        return Err(crate::aclchk::not_owner_error(ObjectType::Database, dbname));
    }
    let loc = if d.datlocprovider == b'c' {
        d.datcollate.clone()
    } else {
        d.datlocale.clone().unwrap_or_default()
    };
    let new = actual_version(cat, d.datlocprovider, &loc)?;
    match (&d.datcollversion, &new) {
        (Some(o), Some(n)) if o != n => Err(crate::analyze::not_supported(
            "changing a database's collation version",
        )),
        (None, Some(_)) | (Some(_), None) => Err(error!(
            sqlstate::INTERNAL_ERROR,
            "invalid collation version change"
        )),
        _ => {
            notices.push(report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "version has not changed"
            ));
            Ok(None)
        }
    }
}

/// `AlterCollation`: ALTER COLLATION ... REFRESH VERSION.
fn refresh_version(
    cx: &Cx,
    ctx: &QueryCtx,
    a: &ast::AlterCollationStmt,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let id = lookup(cx, &a.collname, false)?.unwrap();
    if id == DEFAULT_COLLATION_OID {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "cannot refresh version of default collation"
        )
        .hint(
            "Use %s instead.",
            args!["ALTER DATABASE ... REFRESH COLLATION VERSION"],
        ));
    }
    let c = cat.collation(id).unwrap();
    if !crate::aclchk::owns(ctx, c.collowner) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::Collation,
            &name_list(&a.collname),
        ));
    }
    let loc = if c.collprovider == b'c' {
        c.collcollate.clone()
    } else {
        c.colllocale.clone()
    };
    let new = actual_version(cat, c.collprovider, loc.as_deref().unwrap_or_default())?;
    #[allow(clippy::needless_late_init)]
    let vals: Vec<(&'static str, Option<types::Datum>)>;
    match (&c.collversion, &new) {
        (Some(_), None) | (None, Some(_)) => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "invalid collation version change"
            ));
        }
        (Some(o), Some(n)) if o != n => {
            notices.push(report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "changing version from %s to %s",
                o.as_str(),
                n.as_str()
            ));
            vals = vec![("collversion", Some(types::Datum::from_bytes(n.as_bytes())))];
        }
        _ => {
            notices.push(report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "version has not changed"
            ));
            vals = Vec::new();
        }
    }
    cat.alter_collation_object(ctx.xact, id, &vals)
}

/// DROP COLLATION (`RemoveObjects`).
fn drop_objects(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::DropStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let mut roots = Vec::new();
    for obj in &s.objects {
        let names = names_of(obj);
        // schema errors first, as in get_object_address
        let refs = crate::opcmds::names_ref(&names);
        let (schema, _) = cx.cat.deconstruct_qualified_name(&refs)?;
        let found = match schema {
            Some(sc) => match cx.cat.lookup_explicit_namespace(cx.sp, sc, s.missing_ok)? {
                Some(_) => lookup(cx, &names, s.missing_ok)?,
                None => None,
            },
            None => lookup(cx, &names, s.missing_ok)?,
        };
        match found {
            Some(id) => {
                let c = cx.cat.collation(id).unwrap();
                if !crate::aclchk::owns(ctx, c.collowner) {
                    return Err(crate::aclchk::not_owner_error(
                        ObjectType::Collation,
                        &name_list(&names),
                    ));
                }
                if !roots.contains(&(PG_COLLATION, id, 0)) {
                    roots.push((PG_COLLATION, id, 0));
                }
            }
            None => notices.push(match crate::opcmds::schema_missing(cx, &names) {
                Some(sc) => skip("schema \"%s\" does not exist, skipping", args![sc]),
                None => skip(
                    "collation \"%s\" does not exist, skipping",
                    args![name_list(&names)],
                ),
            }),
        }
    }
    if roots.is_empty() {
        return Ok(None);
    }
    crate::typecmds::perform_deletion(
        cx,
        ctx,
        &roots,
        s.behavior == DropBehavior::Cascade,
        notices,
    )
    .map(Some)
}

/// `getObjectDescription` of a collation.
pub(crate) fn describe(cx: &Cx, obj: Oid) -> errors::Msg {
    match cx.cat.collation(obj) {
        Some(c) => {
            let enc = encoding(cx.cat);
            let visible = cx.sp.path.iter().find_map(|&n| {
                let f = |e| cx.cat.collation_by_name(&c.collname, e, n);
                f(enc).or_else(|| f(-1)).map(|v| v.oid)
            }) == Some(obj);
            let q = |s: &str| guc::quote_identifier(s, false);
            let name = if visible {
                q(&c.collname)
            } else {
                let nsp = cx
                    .cat
                    .namespace(c.collnamespace)
                    .map_or(String::new(), |n| n.nspname.clone());
                format!("{}.{}", q(&nsp), q(&c.collname))
            };
            errors::Msg {
                id: "collation %s",
                args: args![name],
            }
        }
        None => errors::Msg {
            id: "collation %u",
            args: args![obj],
        },
    }
}

/// `pg_import_system_collations(schema)`: a collation per libc locale
/// (`locale -a`, plus aliases without the encoding tag) and per ICU
/// locale (with its display name as comment); the number created.
// matches src/backend/commands/collationcmds.c pg_import_system_collations
pub(crate) fn import_system_collations(env: &crate::exec::typeio::Env, nspid: Oid) -> Result<i32> {
    if !env.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to import system collations"
        ));
    }
    let Some(mut cat) = env
        .session
        .catalog
        .borrow()
        .as_deref()
        .map(|c| c.clone_snapshot())
    else {
        return Err(error!(sqlstate::INTERNAL_ERROR, "no session catalogs"));
    };
    if cat.namespace(nspid).is_none() {
        return Err(error!(
            sqlstate::UNDEFINED_SCHEMA,
            "schema with OID %u does not exist", nspid
        ));
    }
    let mut created = 0;
    // CollationCreate(..., if_not_exists, quiet): the OID, unless the name
    // is taken for this encoding or any
    let mut create = |cat: &mut CatalogSnapshot,
                      name: &str,
                      prov: u8,
                      enc: i32,
                      loc: &str,
                      version: Option<&str>|
     -> Result<Option<Oid>> {
        let taken = cat.rows.collation.iter().any(|c| {
            c.collname == name
                && c.collnamespace == nspid
                && (c.collencoding == enc || c.collencoding == -1 || enc == -1)
        });
        if taken {
            return Ok(None);
        }
        let libc = (prov == b'c').then_some(loc);
        let (id, next) = cat.collation_insert(
            env.xact,
            &NewCollation {
                name,
                namespace: nspid,
                owner: env.role,
                provider: prov,
                deterministic: true,
                encoding: enc,
                collate: libc,
                ctype: libc,
                locale: (prov == b'i').then_some(loc),
                icurules: None,
                version,
            },
        )?;
        *cat = next;
        created += 1;
        Ok(Some(id))
    };
    // libc: "locale -a"; ASCII names of a server encoding but SQL_ASCII
    let out = std::process::Command::new("locale").arg("-a").output();
    let names = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    let mut aliases = Vec::new();
    let mut valid = 0;
    for l in names.as_deref().unwrap_or_default().lines() {
        let Some(enc) =
            locale_encoding(l).filter(|&e| e > 0 && types::mb::valid_server_encoding(e))
        else {
            continue;
        };
        valid += 1;
        create(&mut cat, l, b'c', enc, l, None)?;
        // normalize_libc_locale_name: "en_US.UTF-8" -> "en_US"
        if let Some((head, tail)) = l.split_once('.') {
            let at = tail.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'));
            let alias = format!("{head}{}", at.map_or("", |i| &tail[i..]));
            aliases.push((l.to_string(), alias, enc));
        }
    }
    aliases.sort();
    for (l, alias, enc) in &aliases {
        create(&mut cat, alias, b'c', *enc, l, None)?;
    }
    if valid == 0 {
        env.session.notices.borrow_mut().push(report!(
            Warning,
            sqlstate::WARNING,
            "no usable system locales were found"
        ));
    }
    // ICU: uloc_getAvailable's locales (and root, "und") as language tags
    // ponytail: the list, versions and display names are ICU 79's, as stock
    // reports them (no ICU library here)
    for line in include_str!("icu_locales.tsv").lines() {
        let mut f = line.split('\t');
        let (Some(tag), Some(version), Some(comment)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        let name = format!("{tag}-x-icu");
        if let Some(id) = create(&mut cat, &name, b'i', -1, tag, Some(version))? {
            cat.set_comment(env.xact, PG_COLLATION, id, 0, Some(comment))?;
        }
    }
    env.session.set_catalog(std::sync::Arc::new(cat));
    Ok(created)
}

/// `pg_get_encoding_from_locale` for a `locale -a` name: its codeset (the
/// tag after the dot; macOS: the LC_CTYPE a bare name links to) matched
/// against chklocale.c's `encoding_match_list`. `None`: unknown, C, POSIX.
// matches src/port/chklocale.c pg_get_encoding_from_locale
// ponytail: from the name, not setlocale() + nl_langinfo(CODESET)
fn locale_encoding(l: &str) -> Option<i32> {
    if !l.is_ascii() || l.eq_ignore_ascii_case("C") || l.eq_ignore_ascii_case("POSIX") {
        return None;
    }
    let codeset = match l.split_once('.') {
        // (macOS: "sr_RS.UTF-8@latin" has codeset "UTF-8@latin", no match)
        Some((_, t)) => t.to_string(),
        None if cfg!(target_os = "macos") => {
            let p = std::path::Path::new("/usr/share/locale")
                .join(l)
                .join("LC_CTYPE");
            let target = std::fs::canonicalize(p).ok()?;
            let dir = target.parent()?.file_name()?.to_str()?.to_string();
            dir.split_once('.')?.1.to_string()
        }
        None => return None,
    };
    const MATCH: &[(&str, &[&str])] = &[
        (
            "EUC_JP",
            &["EUC-JP", "eucJP", "IBM-eucJP", "sdeckanji", "CP20932"],
        ),
        (
            "EUC_CN",
            &[
                "EUC-CN",
                "eucCN",
                "IBM-eucCN",
                "GB2312",
                "dechanzi",
                "CP20936",
            ],
        ),
        (
            "EUC_KR",
            &[
                "EUC-KR",
                "eucKR",
                "IBM-eucKR",
                "deckorean",
                "5601",
                "CP51949",
            ],
        ),
        ("EUC_TW", &["EUC-TW", "eucTW", "IBM-eucTW", "cns11643"]),
        ("UTF8", &["UTF-8", "utf8", "CP65001"]),
        (
            "LATIN1",
            &["ISO-8859-1", "ISO8859-1", "iso88591", "CP28591"],
        ),
        (
            "LATIN2",
            &["ISO-8859-2", "ISO8859-2", "iso88592", "CP28592"],
        ),
        (
            "LATIN3",
            &["ISO-8859-3", "ISO8859-3", "iso88593", "CP28593"],
        ),
        (
            "LATIN4",
            &["ISO-8859-4", "ISO8859-4", "iso88594", "CP28594"],
        ),
        (
            "LATIN5",
            &["ISO-8859-9", "ISO8859-9", "iso88599", "CP28599"],
        ),
        ("LATIN6", &["ISO-8859-10", "ISO8859-10", "iso885910"]),
        ("LATIN7", &["ISO-8859-13", "ISO8859-13", "iso885913"]),
        ("LATIN8", &["ISO-8859-14", "ISO8859-14", "iso885914"]),
        (
            "LATIN9",
            &["ISO-8859-15", "ISO8859-15", "iso885915", "CP28605"],
        ),
        ("LATIN10", &["ISO-8859-16", "ISO8859-16", "iso885916"]),
        ("KOI8R", &["KOI8-R", "CP20866"]),
        ("KOI8U", &["KOI8-U", "CP21866"]),
        ("WIN866", &["CP866"]),
        ("WIN874", &["CP874"]),
        ("WIN1250", &["CP1250"]),
        ("WIN1251", &["CP1251", "ansi-1251"]),
        ("WIN1252", &["CP1252"]),
        ("WIN1253", &["CP1253"]),
        ("WIN1254", &["CP1254"]),
        ("WIN1255", &["CP1255"]),
        ("WIN1256", &["CP1256"]),
        ("WIN1257", &["CP1257"]),
        ("WIN1258", &["CP1258"]),
        (
            "ISO_8859_5",
            &["ISO-8859-5", "ISO8859-5", "iso88595", "CP28595"],
        ),
        (
            "ISO_8859_6",
            &["ISO-8859-6", "ISO8859-6", "iso88596", "CP28596"],
        ),
        (
            "ISO_8859_7",
            &["ISO-8859-7", "ISO8859-7", "iso88597", "CP28597"],
        ),
        (
            "ISO_8859_8",
            &["ISO-8859-8", "ISO8859-8", "iso88598", "CP28598"],
        ),
        ("SJIS", &["SJIS", "PCK", "CP932", "SHIFT_JIS"]),
        ("BIG5", &["BIG5", "BIG5HKSCS", "Big5-HKSCS", "CP950"]),
        ("GBK", &["GBK", "CP936"]),
        ("UHC", &["UHC", "CP949"]),
        ("JOHAB", &["JOHAB", "CP1361"]),
        ("GB18030", &["GB18030", "CP54936"]),
        ("SHIFT_JIS_2004", &["SJIS_2004"]),
        ("SQL_ASCII", &["US-ASCII"]),
    ];
    let (pg, _) = MATCH
        .iter()
        .find(|(_, sys)| sys.iter().any(|s| s.eq_ignore_ascii_case(&codeset)))?;
    Some(types::mb::encoding_by_name(pg))
}

/// Unused import guard for `Node`.
#[allow(dead_code)]
fn _n(_: Node) {}
