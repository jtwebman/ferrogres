//! File access functions (src/backend/utils/adt/genfile.c): `pg_read_file`,
//! `pg_read_binary_file`, `pg_ls_dir`. Privileges come from the functions'
//! ACLs (revoked from PUBLIC); the path check is `convert_and_check_filename`.

use super::funcs::{FnCx, Native, Rows};
use errors::{Result, error, sqlstate};
use std::io::{Read, Seek, SeekFrom};
use types::Datum;

/// `ROLE_PG_READ_SERVER_FILES`
const ROLE_PG_READ_SERVER_FILES: u32 = 4569; // pg_authid.dat

fn s(a: &Option<Datum>) -> String {
    String::from_utf8_lossy(a.as_ref().unwrap().as_bytes()).into_owned()
}

/// `convert_and_check_filename`: the path to open, relative names under the
/// data directory.
fn check_filename(cx: &FnCx, name: &str) -> Result<std::path::PathBuf> {
    let env = cx.io.env.expect("session");
    let root = env.xact.cluster().smgr.root().to_path_buf();
    let path = std::path::Path::new(name);
    if env.superuser
        || cx
            .io
            .cat
            .has_privs_of_role(env.role, ROLE_PG_READ_SERVER_FILES)
    {
        return Ok(if path.is_absolute() {
            path.to_path_buf()
        } else {
            root.join(path)
        });
    }
    if path.is_absolute() {
        if !path.starts_with(&root) {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "absolute path not allowed"
            ));
        }
        Ok(path.to_path_buf())
    } else if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "path must be in or below the data directory"
        ))
    } else {
        Ok(root.join(path))
    }
}

/// `read_binary_file`: None if missing and `missing_ok`.
fn read_binary(
    path: &std::path::Path,
    shown: &str,
    off: i64,
    len: i64,
    missing_ok: bool,
) -> Result<Option<Vec<u8>>> {
    if len > 0x3fff_ffff - 4 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "requested length too large"
        ));
    }
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if missing_ok && e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(error!(
                crate::copy::file_code(&e),
                "could not open file \"%s\" for reading: %m",
                shown,
                crate::copy::strerror(&e)
            ));
        }
    };
    let pos = if off >= 0 {
        SeekFrom::Start(off as u64)
    } else {
        SeekFrom::End(off)
    };
    f.seek(pos).map_err(|e| {
        error!(
            crate::copy::file_code(&e),
            "could not seek in file \"%s\": %m",
            shown,
            crate::copy::strerror(&e)
        )
    })?;
    let mut buf = Vec::new();
    let r = if len >= 0 {
        f.take(len as u64).read_to_end(&mut buf)
    } else {
        f.read_to_end(&mut buf)
    };
    r.map_err(|e| {
        error!(
            crate::copy::file_code(&e),
            "could not read file \"%s\": %m",
            shown,
            crate::copy::strerror(&e)
        )
    })?;
    Ok(Some(buf))
}

/// The four argument shapes of pg_read_file / pg_read_binary_file.
fn read_file(
    cx: &FnCx,
    a: &[Option<Datum>],
    text: bool,
    off_len: bool,
    missing: bool,
) -> Result<Option<Datum>> {
    let (off, len) = if off_len {
        (
            a[1].as_ref().unwrap().as_i64(),
            a[2].as_ref().unwrap().as_i64(),
        )
    } else {
        (0, -1)
    };
    if off_len && len < 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "requested length cannot be negative"
        ));
    }
    let missing_ok = missing && a.last().unwrap().as_ref().unwrap().as_bool();
    let path = check_filename(cx, &s(&a[0]))?;
    let Some(buf) = read_binary(&path, &s(&a[0]), off, len, missing_ok)? else {
        return Ok(None);
    };
    if text {
        types::mb::verify("UTF8", &buf)?;
    }
    Ok(Some(Datum::from_bytes(buf)))
}

fn ls_dir(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let flag = |i: usize| {
        a.get(i)
            .and_then(|d| d.as_ref())
            .is_some_and(|d| d.as_bool())
    };
    let (missing_ok, dots) = (flag(1), flag(2));
    let path = check_filename(cx, &s(&a[0]))?;
    let rd = match std::fs::read_dir(&path) {
        Ok(r) => r,
        Err(e) if missing_ok && e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Box::new(std::iter::empty()));
        }
        Err(e) => {
            return Err(error!(
                crate::copy::file_code(&e),
                "could not open directory \"%s\": %m",
                s(&a[0]).as_str(),
                crate::copy::strerror(&e)
            ));
        }
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    if dots {
        names.extend([".".to_string(), "..".to_string()]);
    }
    Ok(Box::new(names.into_iter().map(|n| {
        Ok(vec![Some(Datum::from_bytes(n.into_bytes()))])
    })))
}

/// `pg_stat_file(filename [, missing_ok])`.
fn stat_file(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    use std::os::unix::fs::MetadataExt;
    let missing_ok = a
        .get(1)
        .and_then(|d| d.as_ref())
        .is_some_and(|d| d.as_bool());
    let path = check_filename(cx, &s(&a[0]))?;
    let m = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(e) if missing_ok && e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Box::new(std::iter::once(Ok(vec![None; 6]))));
        }
        Err(e) => {
            return Err(error!(
                crate::copy::file_code(&e),
                "could not stat file \"%s\": %m",
                path.display().to_string(),
                crate::copy::strerror(&e)
            ));
        }
    };
    let ts = |secs: i64| Some(Datum::from_i64((secs - 946_684_800) * 1_000_000));
    Ok(Box::new(std::iter::once(Ok(vec![
        Some(Datum::from_i64(m.len() as i64)),
        ts(m.atime()),
        ts(m.mtime()),
        ts(m.ctime()),
        None,
        Some(Datum::from_bool(m.is_dir())),
    ]))))
}

/// `pg_ls_dir_files`: name, size and mtime of the regular files in a
/// directory below the data directory (hidden files skipped).
fn ls_files(cx: &FnCx, rel: &str, missing_ok: bool, keep: fn(&str) -> bool) -> Result<Rows> {
    let root = cx.env()?.xact.cluster().smgr.root().to_path_buf();
    let rd = match std::fs::read_dir(root.join(rel)) {
        Ok(r) => r,
        Err(e) if missing_ok && e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Box::new(std::iter::empty()));
        }
        Err(e) => {
            return Err(error!(
                crate::copy::file_code(&e),
                "could not open directory \"%s\": %m",
                rel,
                crate::copy::strerror(&e)
            ));
        }
    };
    let mut rows: Vec<(String, u64, i64)> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let m = e.metadata().ok()?;
            (!name.starts_with('.') && m.is_file() && keep(&name)).then(|| {
                let t = m.modified().map_or(0, super::walfuncs::to_timestamptz);
                (name, m.len(), t)
            })
        })
        .collect();
    rows.sort();
    Ok(Box::new(rows.into_iter().map(|(n, size, t)| {
        Ok(vec![
            Some(Datum::from_bytes(n.into_bytes())),
            Some(Datum::from_i64(size as i64)),
            Some(Datum::from_i64(t)),
        ])
    })))
}

/// `pg_tablespace_databases(tablespace)` (misc.c): the databases that have a
/// non-empty directory in the tablespace; WARNING and no rows for the
/// global tablespace or an unknown one.
fn tablespace_databases(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let env = cx.env()?;
    let root = env.xact.cluster().smgr.root().to_path_buf();
    let ts = a[0].as_ref().unwrap().as_oid();
    let warn = |m: &'static str, args: Vec<errors::Arg>| {
        env.session.notices.borrow_mut().push(errors::PgError::new(
            errors::Severity::Warning,
            sqlstate::WARNING,
            m,
            args,
        ));
    };
    if ts == 1664 {
        warn("global tablespace never has databases", vec![]);
        return Ok(Box::new(std::iter::empty()));
    }
    let location = storage::smgr::tablespace_path(ts);
    let rd = match std::fs::read_dir(root.join(&location)) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            warn("%u is not a tablespace OID", errors::args![ts]);
            return Ok(Box::new(std::iter::empty()));
        }
        Err(e) => {
            return Err(error!(
                crate::copy::file_code(&e),
                "could not open directory \"%s\": %m",
                location.as_str(),
                crate::copy::strerror(&e)
            ));
        }
    };
    let mut ids: Vec<u32> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            // atooid: 0 skips ".", ".." and the like; an empty directory is unused
            let id: u32 = e.file_name().to_str()?.parse().ok().filter(|&n| n != 0)?;
            let used = std::fs::read_dir(e.path()).ok()?.next().is_some();
            used.then_some(id)
        })
        .collect();
    ids.sort();
    Ok(Box::new(
        ids.into_iter().map(|d| Ok(vec![Some(Datum::from_oid(d))])),
    ))
}

/// `pg_ls_tmpdir(tablespace)`: the files in its `pgsql_tmp`.
fn ls_tmpdir(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let ts = a[0].as_ref().unwrap().as_oid();
    let env = cx.env()?;
    if cx.io.cat.tablespace_by_oid(env.xact, ts)?.is_none() {
        return Err(error!(
            errors::sqlstate::UNDEFINED_OBJECT,
            "tablespace with OID %u does not exist", ts
        ));
    }
    let dir = match ts {
        1663 | 1664 => "base/pgsql_tmp".to_string(),
        _ => format!(
            "{}/pgsql_tmp",
            storage::smgr::db_path(ts, 0).trim_end_matches("/0")
        ),
    };
    ls_files(cx, &dir, true, |_| true)
}

/// `IsXLogFileName`.
fn is_wal_name(n: &str) -> bool {
    n.len() == 24
        && n.bytes()
            .all(|c| c.is_ascii_digit() || (b'A'..=b'F').contains(&c))
}

/// misc.c `pg_current_logfile`: the path the log collector writes the
/// given format to, from `current_logfiles`.
fn current_logfile(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let fmt = a.first().and_then(|x| x.as_ref()).map(|_| s(&a[0]));
    if let Some(f) = &fmt
        && !["stderr", "csvlog", "jsonlog"].contains(&f.as_str())
    {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "log format \"%s\" is not supported",
            f.as_str()
        )
        .hint(
            "The supported log formats are \"stderr\", \"csvlog\", and \"jsonlog\".",
            vec![],
        ));
    }
    let root = cx
        .io
        .env
        .expect("session")
        .xact
        .cluster()
        .smgr
        .root()
        .to_path_buf();
    let text = match std::fs::read_to_string(root.join("current_logfiles")) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            let (code, m) = storage::smgr::file_error(&e);
            return Err(errors::PgError::new(
                errors::Severity::Error,
                code,
                "could not read file \"%s\": %m",
                errors::args!["current_logfiles", m],
            ));
        }
    };
    for l in text.lines() {
        let Some((f, p)) = l.split_once(' ') else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "missing space character in \"%s\"", "current_logfiles"
            ));
        };
        if fmt.as_deref().is_none_or(|x| x == f) {
            return Ok(Some(Datum::from_bytes(p.as_bytes().to_vec())));
        }
    }
    Ok(None)
}

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::*;
    Some(match prosrc {
        "pg_current_logfile" | "pg_current_logfile_1arg" => Scalar(current_logfile),
        "pg_read_file_off_len" => Scalar(|cx, a| read_file(cx, a, true, true, false)),
        "pg_read_file_off_len_missing" => Scalar(|cx, a| read_file(cx, a, true, true, true)),
        "pg_read_file_all" => Scalar(|cx, a| read_file(cx, a, true, false, false)),
        "pg_read_file_all_missing" => Scalar(|cx, a| read_file(cx, a, true, false, true)),
        "pg_read_binary_file_off_len" => Scalar(|cx, a| read_file(cx, a, false, true, false)),
        "pg_read_binary_file_off_len_missing" => {
            Scalar(|cx, a| read_file(cx, a, false, true, true))
        }
        "pg_read_binary_file_all" => Scalar(|cx, a| read_file(cx, a, false, false, false)),
        "pg_read_binary_file_all_missing" => Scalar(|cx, a| read_file(cx, a, false, false, true)),
        "pg_ls_dir" | "pg_ls_dir_1arg" => Set(ls_dir),
        "pg_tablespace_databases" => Set(tablespace_databases),
        "pg_stat_file" | "pg_stat_file_1arg" => Set(stat_file),
        "pg_ls_waldir" => Set(|cx, _| ls_files(cx, "pg_wal", false, is_wal_name)),
        "pg_ls_archive_statusdir" => {
            Set(|cx, _| ls_files(cx, "pg_wal/archive_status", true, |_| true))
        }
        "pg_ls_logdir" => Set(|cx, _| {
            let dir = cx.env()?.guc.guc().str("log_directory").to_string();
            ls_files(cx, &dir, false, |_| true)
        }),
        "pg_ls_summariesdir" => Set(|cx, _| ls_files(cx, "pg_wal/summaries", true, |_| true)),
        "pg_ls_logicalsnapdir" => Set(|cx, _| ls_files(cx, "pg_logical/snapshots", true, |_| true)),
        // pg_ls_replslotdir
        "pg_ls_replslotdir" => Set(|cx, a| {
            let name = a[0].as_ref().map_or(String::new(), |d| {
                String::from_utf8_lossy(d.as_bytes()).into_owned()
            });
            let slots = cx.env()?.xact.cluster().slots.list();
            if !slots.iter().any(|s| s.name() == name) {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "replication slot \"%s\" does not exist", name
                ));
            }
            ls_files(cx, &format!("pg_replslot/{name}"), false, |_| true)
        }),
        "pg_ls_logicalmapdir" => Set(|cx, _| ls_files(cx, "pg_logical/mappings", true, |_| true)),
        "pg_ls_tmpdir_noargs" => Set(|cx, _| ls_files(cx, "base/pgsql_tmp", true, |_| true)),
        "pg_ls_tmpdir_1arg" => Set(ls_tmpdir),
        _ => return None,
    })
}
