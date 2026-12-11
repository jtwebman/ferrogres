//! Built-ins behind assorted system views and small utility functions:
//! pg_config.c `pg_config`, hba.c `pg_hba_file_rules` and
//! `pg_ident_file_mappings`, waitfuncs `pg_get_wait_events`, pg_tablespace.c
//! `get_tablespace_location`, guc_funcs.c `pg_settings_get_flags`,
//! multixactfuncs.c `pg_get_multixact_stats`, and the libxml-less xml.c
//! mapping functions.

use super::funcs::{FnCx, Native, Rows};
#[cfg(not(feature = "xml"))]
use super::typeio::no_xml_support;
use errors::{Result, error, sqlstate};
use types::Datum;

type Row = Vec<Option<Datum>>;

fn text(s: &str) -> Option<Datum> {
    Some(Datum::from_bytes(s.as_bytes().to_vec()))
}

fn text_array(items: Vec<String>) -> Result<Option<Datum>> {
    Ok(Some(types::regexp::text_array(
        items.into_iter().map(|s| Some(s.into_bytes())).collect(),
    )?))
}

fn rows(v: Vec<Row>) -> Result<Rows> {
    Ok(Box::new(v.into_iter().map(Ok)))
}

/// `pg_config()`: the compile-time settings of a default install.
// ponytail: fixed values for a /usr/local/pgsql build, not this binary's real layout.
fn pg_config(_: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    let p = "/usr/local/pgsql";
    let kv: Vec<(&str, String)> = vec![
        ("BINDIR", format!("{p}/bin")),
        ("DOCDIR", format!("{p}/share/doc")),
        ("HTMLDIR", format!("{p}/share/doc")),
        ("INCLUDEDIR", format!("{p}/include")),
        ("PKGINCLUDEDIR", format!("{p}/include")),
        ("INCLUDEDIR-SERVER", format!("{p}/include/server")),
        ("LIBDIR", format!("{p}/lib")),
        ("PKGLIBDIR", format!("{p}/lib")),
        ("LOCALEDIR", format!("{p}/share/locale")),
        ("MANDIR", format!("{p}/share/man")),
        ("SHAREDIR", format!("{p}/share")),
        ("SYSCONFDIR", format!("{p}/etc")),
        ("PGXS", format!("{p}/lib/pgxs/src/makefiles/pgxs.mk")),
        ("CONFIGURE", String::new()),
        ("CC", "cc".into()),
        ("CPPFLAGS", String::new()),
        ("CFLAGS", "-O2".into()),
        ("CFLAGS_SL", "-fPIC".into()),
        ("LDFLAGS", String::new()),
        ("LDFLAGS_EX", String::new()),
        ("LDFLAGS_SL", String::new()),
        ("LIBS", String::new()),
        ("VERSION", "PostgreSQL 19.0".into()),
    ];
    rows(kv.iter().map(|(k, v)| vec![text(k), text(v)]).collect())
}

/// The significant lines of a config file: (line number, tokens), `#`
/// comments dropped, double quotes removed from tokens.
fn conf_lines(path: &std::path::Path) -> Vec<(i32, Vec<String>)> {
    let Ok(s) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (i, line) in s.lines().enumerate() {
        let (mut toks, mut cur, mut quoted, mut has) = (Vec::new(), String::new(), false, false);
        for c in line.chars() {
            match c {
                '"' => {
                    quoted = !quoted;
                    has = true;
                }
                '#' if !quoted => break,
                c if c.is_whitespace() && !quoted => {
                    if has {
                        toks.push(std::mem::take(&mut cur));
                        has = false;
                    }
                }
                c => {
                    cur.push(c);
                    has = true;
                }
            }
        }
        if has {
            toks.push(cur);
        }
        if !toks.is_empty() {
            out.push((i as i32 + 1, toks));
        }
    }
    out
}

fn prefix_mask(v6: bool, bits: u32) -> String {
    if v6 {
        let m = if bits == 0 {
            0
        } else {
            u128::MAX << (128 - bits)
        };
        std::net::Ipv6Addr::from(m).to_string()
    } else {
        let m = if bits == 0 {
            0
        } else {
            u32::MAX << (32 - bits)
        };
        std::net::Ipv4Addr::from(m).to_string()
    }
}

/// `pg_hba_file_rules` (hba.c fill_hba_line).
fn hba_rules(cx: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    let path = cx.env()?.xact.cluster().smgr.root().join("pg_hba.conf");
    let file = path.display().to_string();
    let mut out = Vec::new();
    for (line, t) in conf_lines(&path) {
        let list = |s: &str| s.split(',').map(str::to_string).collect::<Vec<_>>();
        let mut it = t.into_iter();
        let typ = it.next().unwrap();
        let local = typ == "local";
        let (Some(db), Some(user)) = (it.next(), it.next()) else {
            continue;
        };
        let (mut addr, mut mask) = (None, None);
        if !local {
            let Some(a) = it.next() else { continue };
            match a.split_once('/') {
                Some((ip, bits)) if bits.parse::<u32>().is_ok() => {
                    let v6 = ip.contains(':');
                    mask = Some(prefix_mask(v6, bits.parse().unwrap()));
                    addr = Some(ip.to_string());
                }
                _ if a.parse::<std::net::IpAddr>().is_ok() => {
                    addr = Some(a);
                    mask = it.next();
                }
                _ => addr = Some(a),
            }
        }
        let Some(method) = it.next() else { continue };
        let opts: Vec<String> = it.collect();
        out.push(vec![
            Some(Datum::from_i32(out.len() as i32 + 1)),
            text(&file),
            Some(Datum::from_i32(line)),
            text(&typ),
            text_array(list(&db))?,
            text_array(list(&user))?,
            addr.as_deref().and_then(text),
            mask.as_deref().and_then(text),
            text(&method),
            if opts.is_empty() {
                None
            } else {
                text_array(opts)?
            },
            None,
        ]);
    }
    rows(out)
}

/// `pg_ident_file_mappings` (hba.c fill_ident_line).
fn ident_mappings(cx: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    let path = cx.env()?.xact.cluster().smgr.root().join("pg_ident.conf");
    let file = path.display().to_string();
    let mut out = Vec::new();
    for (line, t) in conf_lines(&path) {
        if let [m, sys, pg] = &t[..] {
            out.push(vec![
                Some(Datum::from_i32(out.len() as i32 + 1)),
                text(&file),
                Some(Datum::from_i32(line)),
                text(m),
                text(sys),
                text(pg),
                None,
            ]);
        }
    }
    rows(out)
}

fn wait_events(_: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    rows(
        super::wait_events::WAIT_EVENTS
            .iter()
            .map(|(t, n, d)| vec![text(t), text(n), text(d)])
            .collect(),
    )
}

/// `get_tablespace_location`.
fn tablespace_location(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let oid = a[0].as_ref().unwrap().as_oid();
    // 0 means the database's tablespace; pg_default and pg_global have no location
    if matches!(oid, 0 | 1663 | 1664) {
        return Ok(text(""));
    }
    let rel = format!("pg_tblspc/{oid}");
    let path = cx.env()?.xact.cluster().smgr.root().join(&rel);
    let md = std::fs::symlink_metadata(&path).map_err(|e| {
        error!(
            crate::copy::file_code(&e),
            "could not stat file \"%s\": %m",
            rel.as_str(),
            crate::copy::strerror(&e)
        )
    })?;
    if !md.file_type().is_symlink() {
        return Ok(text(&rel));
    }
    let target = std::fs::read_link(&path).map_err(|e| {
        error!(
            crate::copy::file_code(&e),
            "could not read symbolic link \"%s\": %m",
            rel.as_str(),
            crate::copy::strerror(&e)
        )
    })?;
    Ok(text(&target.display().to_string()))
}

/// `pg_settings_get_flags`: NULL for an unknown name.
fn settings_get_flags(_: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    use guc::*;
    let name = String::from_utf8_lossy(a[0].as_ref().unwrap().as_bytes()).into_owned();
    let Some(def) = Guc::definition(&name) else {
        return Ok(None);
    };
    let flags = [
        (GUC_EXPLAIN, "EXPLAIN"),
        (GUC_NO_RESET, "NO_RESET"),
        (GUC_NO_RESET_ALL, "NO_RESET_ALL"),
        (GUC_NO_SHOW_ALL, "NO_SHOW_ALL"),
        (GUC_NOT_IN_SAMPLE, "NOT_IN_SAMPLE"),
        (GUC_RUNTIME_COMPUTED, "RUNTIME_COMPUTED"),
    ];
    text_array(
        flags
            .iter()
            .filter(|(f, _)| def.flags & f != 0)
            .map(|(_, n)| n.to_string())
            .collect(),
    )
}

/// `pg_get_multixact_stats`: all NULL without pg_monitor.
fn multixact_stats(cx: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    const ROLE_PG_MONITOR: u32 = 3373;
    let env = cx.env()?;
    if !env.superuser && !cx.io.cat.has_privs_of_role(env.role, ROLE_PG_MONITOR) {
        return rows(vec![vec![None; 4]]);
    }
    let c = env.xact.cluster().multixact_counters();
    let mxids = c.next.wrapping_sub(c.oldest) as i64;
    // ponytail: the oldest member offset isn't tracked; counts from offset 0.
    let members = c.next_offset as i64;
    rows(vec![vec![
        Some(Datum::from_i64(mxids)),
        Some(Datum::from_i64(members)),
        Some(Datum::from_i64(members * 5)),
        Some(Datum::from_oid(c.oldest)),
    ]])
}

/// `pg_prepared_xact()` (twophase.c): transaction, gid, prepared,
/// ownerid, dbid.
/// guc_funcs.c `show_all_file_settings`.
fn file_settings(cx: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    let env = cx.env()?;
    let all = env.guc.guc().file_settings();
    rows(
        (all.into_iter().enumerate())
            .map(|(i, f)| {
                vec![
                    f.file.as_deref().and_then(text),
                    f.line.map(|l| Datum::from_i32(l as i32)),
                    Some(Datum::from_i32(i as i32 + 1)),
                    f.name.as_deref().and_then(text),
                    f.setting.as_deref().and_then(text),
                    Some(Datum::from_bool(f.applied)),
                    f.error.as_deref().and_then(text),
                ]
            })
            .collect(),
    )
}

fn prepared_xacts(cx: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    let env = cx.env()?;
    rows(
        (env.xact.cluster().prepared_xacts().into_iter())
            .map(|p| {
                vec![
                    Some(Datum::from_oid(p.xid)),
                    text(&p.gid),
                    Some(Datum::from_i64(p.prepared_at)),
                    Some(Datum::from_oid(p.owner)),
                    Some(Datum::from_oid(p.db)),
                ]
            })
            .collect(),
    )
}

/// `record_send` (rowtypes.c): attribute count, then (type oid, length, bytes) per column.
fn record_send(io: &super::typeio::IoCx, d: &Datum) -> Result<Vec<u8>> {
    let r = super::record::deform_io(io, d)?;
    let live: Vec<_> = r
        .desc
        .iter()
        .zip(&r.vals)
        .filter(|(a, _)| a.typid != 0)
        .collect();
    let mut out = (live.len() as i32).to_be_bytes().to_vec();
    for (a, v) in live {
        out.extend(a.typid.to_be_bytes());
        let Some(v) = v else {
            out.extend((-1i32).to_be_bytes());
            continue;
        };
        let is_row = io.cat.typ(a.typid).is_some_and(|t| t.typtype == b'c')
            || a.typid == catalog::pseudo::RECORD;
        let b = if is_row {
            record_send(io, v)?
        } else {
            crate::copy::bin_send(io, a.typid, v)?
        };
        out.extend((b.len() as i32).to_be_bytes());
        out.extend(b);
    }
    Ok(out)
}

pub fn native(prosrc: &str) -> Option<Native> {
    Some(match prosrc {
        "pg_config" => Native::Set(pg_config),
        "pg_hba_file_rules" => Native::Set(hba_rules),
        "pg_ident_file_mappings" => Native::Set(ident_mappings),
        "pg_get_wait_events" => Native::Set(wait_events),
        "pg_prepared_xact" => Native::Set(prepared_xacts),
        "show_all_file_settings" => Native::Set(file_settings),
        // ponytail: no AIO or shared memory to show.
        "pg_get_aios" | "pg_get_shmem_allocations" => Native::Set(|_, _| rows(Vec::new())),
        "pg_tablespace_location" => Native::Scalar(tablespace_location),
        "PG_char_to_encoding" => Native::Scalar(|_, a| {
            let b = a[0].as_ref().unwrap().as_bytes();
            let n = String::from_utf8_lossy(b);
            Ok(Some(Datum::from_i32(catalog::encoding_by_name(
                n.trim_end_matches('\0'),
            ))))
        }),
        "pg_settings_get_flags" => Native::Scalar(settings_get_flags),
        "record_send" => Native::Scalar(|cx, a| {
            Ok(Some(Datum::from_bytes(record_send(
                cx.io,
                a[0].as_ref().unwrap(),
            )?)))
        }),
        "pg_get_multixact_stats" => Native::Set(multixact_stats),
        // matches src/backend/replication/logical/origin.c replorigin_create
        "pg_replication_origin_create" => Native::Scalar(|_, a| {
            if a[0].as_ref().unwrap().as_bytes().len() > 512 {
                return Err(error!(
                    sqlstate::PROGRAM_LIMIT_EXCEEDED,
                    "replication origin name is too long"
                )
                .detail(
                    "Replication origin names must be no longer than %d bytes.",
                    vec![512i32.into()],
                ));
            }
            Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "function %s is not implemented yet", "pg_replication_origin_create"
            ))
        }),
        // xml.c without libxml: the mapping functions end in NO_XML_SUPPORT
        "table_to_xml"
        | "query_to_xml"
        | "cursor_to_xml"
        | "table_to_xmlschema"
        | "query_to_xmlschema"
        | "cursor_to_xmlschema"
        | "table_to_xml_and_xmlschema"
        | "query_to_xml_and_xmlschema"
        | "schema_to_xml"
        | "schema_to_xmlschema"
        | "schema_to_xml_and_xmlschema"
        | "database_to_xml"
        | "database_to_xmlschema"
        | "database_to_xml_and_xmlschema" => return xmlmap(prosrc),
        _ => return None,
    })
}

#[cfg(feature = "xml")]
fn xmlmap(prosrc: &str) -> Option<Native> {
    super::xmlmapfuncs::native(prosrc)
}

#[cfg(not(feature = "xml"))]
fn xmlmap(_: &str) -> Option<Native> {
    Some(Native::Scalar(|_, _| Err(no_xml_support())))
}
