//! File access functions (src/backend/utils/adt/genfile.c): `pg_read_file`,
//! `pg_read_binary_file`, `pg_ls_dir`. Privileges come from the functions'
//! ACLs (revoked from PUBLIC); the path check is `convert_and_check_filename`.
// ponytail: no pg_stat_file / pg_ls_*dir yet (they need a record result).

use super::funcs::{FnCx, Native, Rows};
use errors::{Result, error, sqlstate};
use std::io::{Read, Seek, SeekFrom};
use types::Datum;

/// `ROLE_PG_READ_SERVER_FILES`
const ROLE_PG_READ_SERVER_FILES: u32 = 4570;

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

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::*;
    Some(match prosrc {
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
        _ => return None,
    })
}
