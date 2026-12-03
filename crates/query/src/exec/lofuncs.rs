//! The large-object functions (src/backend/libpq/be-fsstubs.c, with the
//! permission checks of storage/large_object/inv_api.c `inv_open`):
//! `lo_creat`, `lo_create`, `lo_open`, `loread`, `lowrite`, `lo_lseek[64]`,
//! `lo_tell[64]`, `lo_truncate[64]`, `lo_close`, `lo_unlink`, `lo_import`,
//! `lo_export`, `lo_from_bytea`, `lo_get`, `lo_put`. The page rows are
//! `catalog::largeobject`'s.
//!
//! Descriptors (`cookies`) live in the session and belong to one
//! transaction ([`Session::xact_gen`]) and subtransaction.
// ponytail: a descriptor opened read-only reads as of the open (an
// instantaneous snapshot, not the statement's active snapshot).

use super::funcs::{FnCx, Native};
use super::typeio::Env;
use catalog::{
    CatalogSnapshot, LOBLKSIZE, LoMeta, MAX_LARGE_OBJECT_SIZE, ROLE_PG_READ_ALL_DATA,
    ROLE_PG_WRITE_ALL_DATA,
};
use errors::{Result, error, sqlstate};
use std::cell::RefMut;
use storage::xact::Snapshot;
use storage::{Oid, SubTransactionId};
use types::Datum;

const INV_WRITE: i32 = 0x20000;
const INV_READ: i32 = 0x40000;

struct Fd {
    id: Oid,
    offset: i64,
    read: bool,
    write: bool,
    subid: SubTransactionId,
    /// The snapshot of a read-only descriptor.
    snap: Option<Snapshot>,
}

/// The session's `cookies`.
#[derive(Default)]
pub struct LoState {
    gen_: u64,
    fds: Vec<Option<Fd>>,
}

fn env<'a>(cx: &FnCx<'_, 'a>) -> Result<Env<'a>> {
    cx.io.env.ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "function needs a session but has none"
        )
    })
}

/// The descriptor table, with those of ended transactions and rolled-back
/// subtransactions gone (`AtEOXact_LargeObject`, `AtEOSubXact_LargeObject`).
fn state<'a>(env: &Env<'a>) -> RefMut<'a, LoState> {
    let mut st = env.session.lo.borrow_mut();
    let g = env.session.xact_gen.get();
    if st.gen_ != g {
        st.gen_ = g;
        st.fds.clear();
    }
    for f in st.fds.iter_mut() {
        if f.as_ref().is_some_and(|d| !env.xact.subid_live(d.subid)) {
            *f = None;
        }
    }
    st
}

fn invalid_fd(fd: i32) -> errors::PgError {
    error!(
        sqlstate::UNDEFINED_OBJECT,
        "invalid large-object descriptor: %d", fd
    )
}

fn prevent_ro(env: &Env, what: &str) -> Result<()> {
    if env.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction", what
        ));
    }
    Ok(())
}

pub(super) fn compat(env: &Env) -> bool {
    env.guc.guc().bool("lo_compat_privileges")
}

/// `pg_largeobject_aclmask_snapshot` for one privilege.
pub(super) fn has_priv(
    cat: &CatalogSnapshot,
    role: Oid,
    m: &LoMeta,
    mask: catalog::AclMode,
) -> bool {
    if cat.is_superuser(role) {
        return true;
    }
    let acl = m
        .acl
        .clone()
        .unwrap_or_else(|| catalog::acl_default(catalog::AclKind::LargeObject, m.owner));
    if cat.aclmask(&acl, role, m.owner, mask, catalog::MaskHow::All) == mask {
        return true;
    }
    let role_ok = |r| cat.has_privs_of_role(role, r);
    (mask == catalog::ACL_SELECT && role_ok(ROLE_PG_READ_ALL_DATA))
        || (mask == catalog::ACL_UPDATE && role_ok(ROLE_PG_WRITE_ALL_DATA))
}

fn permission_denied(id: Oid) -> errors::PgError {
    error!(
        sqlstate::INSUFFICIENT_PRIVILEGE,
        "permission denied for large object %u", id
    )
}

/// What `inv_open` checks: existence and the privileges `read`/`write` need.
fn check_open(
    cx: &FnCx,
    env: &Env,
    id: Oid,
    read: bool,
    write: bool,
    snap: &Snapshot,
) -> Result<()> {
    let cat = cx.io.cat;
    let Some(m) = cat.lo_meta(env.xact, snap, id)? else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "large object %u does not exist", id
        ));
    };
    if !compat(env) {
        if read && !has_priv(cat, env.role, &m, catalog::ACL_SELECT) {
            return Err(permission_denied(id));
        }
        if write && !has_priv(cat, env.role, &m, catalog::ACL_UPDATE) {
            return Err(permission_denied(id));
        }
    }
    Ok(())
}

fn int(a: &[Option<Datum>], i: usize) -> i32 {
    a[i].as_ref().unwrap().as_i32()
}

fn bytes(a: &[Option<Datum>], i: usize) -> &[u8] {
    a[i].as_ref().unwrap().as_bytes()
}

/// A live descriptor, copied out (`cookies[fd]`).
fn with_fd<R>(env: &Env, fd: i32, f: impl FnOnce(&mut Fd) -> Result<R>) -> Result<R> {
    let mut st = state(env);
    match usize::try_from(fd).ok().and_then(|i| st.fds.get_mut(i)) {
        Some(Some(d)) => f(d),
        _ => Err(invalid_fd(fd)),
    }
}

/// `inv_seek`.
fn seek(cx: &FnCx, env: &Env, d: &mut Fd, offset: i64, whence: i32) -> Result<i64> {
    let new = match whence {
        0 => offset,
        1 => d.offset.wrapping_add(offset),
        2 => {
            let snap = d.snap.clone().unwrap_or_else(|| env.xact.snapshot());
            (cx.io.cat.lo_size(env.xact, &snap, d.id)? as i64).wrapping_add(offset)
        }
        _ => {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid whence setting: %d", whence
            ));
        }
    };
    check_seek(new)?;
    d.offset = new;
    Ok(new)
}

fn check_seek(new: i64) -> Result<()> {
    if !(0..=MAX_LARGE_OBJECT_SIZE).contains(&new) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid large object seek target: %lld", new
        ));
    }
    Ok(())
}

fn read_desc(cx: &FnCx, env: &Env, d: &mut Fd, nbytes: usize) -> Result<Vec<u8>> {
    let snap = d.snap.clone().unwrap_or_else(|| env.xact.snapshot());
    let b = cx.io.cat.lo_read(env.xact, &snap, d.id, d.offset, nbytes)?;
    d.offset += b.len() as i64;
    Ok(b)
}

fn bytea(v: Vec<u8>) -> Result<Option<Datum>> {
    Ok(Some(Datum::from_bytes(v)))
}

fn some_i32(v: i32) -> Result<Option<Datum>> {
    Ok(Some(Datum::from_i32(v)))
}

fn some_i64(v: i64) -> Result<Option<Datum>> {
    Ok(Some(Datum::from_i64(v)))
}

fn lo_open(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let env = env(cx)?;
    let (id, mode) = (a[0].as_ref().unwrap().as_oid(), int(a, 1));
    if mode & INV_WRITE != 0 {
        prevent_ro(&env, "lo_open(INV_WRITE)")?;
    }
    let (write, read) = (mode & INV_WRITE != 0, mode & (INV_READ | INV_WRITE) != 0);
    if !read {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid flags for opening a large object: %d", mode
        ));
    }
    let snap = env.xact.snapshot();
    check_open(cx, &env, id, read, write, &snap)?;
    let mut st = state(&env);
    let d = Fd {
        id,
        offset: 0,
        read,
        write,
        subid: env.xact.subid(),
        snap: (!write).then_some(snap),
    };
    let i = match st.fds.iter().position(Option::is_none) {
        Some(i) => {
            st.fds[i] = Some(d);
            i
        }
        None => {
            st.fds.push(Some(d));
            st.fds.len() - 1
        }
    };
    some_i32(i as i32)
}

/// `lo_get_fragment_internal`.
fn get_fragment(cx: &FnCx, id: Oid, offset: i64, nbytes: i32) -> Result<Vec<u8>> {
    let env = env(cx)?;
    let snap = env.xact.snapshot();
    check_open(cx, &env, id, true, false, &snap)?;
    let size = cx.io.cat.lo_size(env.xact, &snap, id)? as i64;
    let len = if size > offset {
        if nbytes >= 0 && nbytes as i64 <= size - offset {
            nbytes as i64
        } else {
            size - offset
        }
    } else {
        0
    };
    // MaxAllocSize - VARHDRSZ
    if len > 0x3fff_ffff - 4 {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "large object read request is too large"
        ));
    }
    check_seek(offset)?;
    cx.io.cat.lo_read(env.xact, &snap, id, offset, len as usize)
}

/// `lo_import_internal`.
fn import(cx: &FnCx, name: &[u8], loid: Oid) -> Result<Option<Datum>> {
    let env = env(cx)?;
    prevent_ro(&env, "lo_import()")?;
    let name = String::from_utf8_lossy(name).into_owned();
    let data = std::fs::read(&name).map_err(|e| {
        error!(
            crate::copy::file_code(&e),
            "could not open server file \"%s\": %m",
            name.as_str(),
            crate::copy::strerror(&e)
        )
    })?;
    let id = cx.io.cat.lo_create(env.xact, loid, env.role)?;
    cx.io.cat.lo_write(env.xact, id, 0, &data)?;
    Ok(Some(Datum::from_oid(id)))
}

fn export(cx: &FnCx, id: Oid, name: &[u8]) -> Result<Option<Datum>> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let env = env(cx)?;
    let snap = env.xact.snapshot();
    check_open(cx, &env, id, true, false, &snap)?;
    let name = String::from_utf8_lossy(name).into_owned();
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .open(&name)
        .map_err(|e| {
            error!(
                crate::copy::file_code(&e),
                "could not create server file \"%s\": %m",
                name.as_str(),
                crate::copy::strerror(&e)
            )
        })?;
    let size = cx.io.cat.lo_size(env.xact, &snap, id)? as usize;
    let data = cx.io.cat.lo_read(env.xact, &snap, id, 0, size)?;
    f.write_all(&data).map_err(|e| {
        error!(
            crate::copy::file_code(&e),
            "could not write server file \"%s\": %m",
            name.as_str(),
            crate::copy::strerror(&e)
        )
    })?;
    some_i32(1)
}

fn truncate(cx: &FnCx, fd: i32, len: i64, what: &str) -> Result<Option<Datum>> {
    let env = env(cx)?;
    prevent_ro(&env, what)?;
    with_fd(&env, fd, |d| {
        if !d.write {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "large object descriptor %d was not opened for writing", fd
            ));
        }
        cx.io.cat.lo_truncate(env.xact, d.id, len)
    })?;
    some_i32(0)
}

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::Scalar;
    Some(match prosrc {
        "be_lo_open" => Scalar(lo_open),
        "be_lo_close" => Scalar(|cx, a| {
            let env = env(cx)?;
            let fd = int(a, 0);
            let mut st = state(&env);
            match usize::try_from(fd).ok().and_then(|i| st.fds.get_mut(i)) {
                Some(f @ Some(_)) => *f = None,
                _ => return Err(invalid_fd(fd)),
            }
            some_i32(0)
        }),
        "be_loread" => Scalar(|cx, a| {
            let env = env(cx)?;
            let (fd, len) = (int(a, 0), int(a, 1).max(0));
            let b = with_fd(&env, fd, |d| {
                if !d.read {
                    return Err(error!(
                        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        "large object descriptor %d was not opened for reading", fd
                    ));
                }
                read_desc(cx, &env, d, len as usize)
            })?;
            bytea(b)
        }),
        "be_lowrite" => Scalar(|cx, a| {
            let env = env(cx)?;
            prevent_ro(&env, "lowrite()")?;
            let fd = int(a, 0);
            let buf = bytes(a, 1);
            with_fd(&env, fd, |d| {
                if !d.write {
                    return Err(error!(
                        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        "large object descriptor %d was not opened for writing", fd
                    ));
                }
                if !buf.is_empty() {
                    cx.io.cat.lo_write(env.xact, d.id, d.offset, buf)?;
                    d.offset += buf.len() as i64;
                }
                Ok(())
            })?;
            some_i32(buf.len() as i32)
        }),
        "be_lo_lseek" => Scalar(|cx, a| {
            let env = env(cx)?;
            let fd = int(a, 0);
            let r = with_fd(&env, fd, |d| seek(cx, &env, d, int(a, 1) as i64, int(a, 2)))?;
            if r != r as i32 as i64 {
                return Err(error!(
                    sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                    "lo_lseek result out of range for large-object descriptor %d", fd
                ));
            }
            some_i32(r as i32)
        }),
        "be_lo_lseek64" => Scalar(|cx, a| {
            let env = env(cx)?;
            let off = a[1].as_ref().unwrap().as_i64();
            let r = with_fd(&env, int(a, 0), |d| seek(cx, &env, d, off, int(a, 2)))?;
            some_i64(r)
        }),
        "be_lo_tell" => Scalar(|cx, a| {
            let env = env(cx)?;
            let fd = int(a, 0);
            let r = with_fd(&env, fd, |d| Ok(d.offset))?;
            if r != r as i32 as i64 {
                return Err(error!(
                    sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                    "lo_tell result out of range for large-object descriptor %d", fd
                ));
            }
            some_i32(r as i32)
        }),
        "be_lo_tell64" => Scalar(|cx, a| {
            let env = env(cx)?;
            some_i64(with_fd(&env, int(a, 0), |d| Ok(d.offset))?)
        }),
        "be_lo_creat" | "be_lo_create" => Scalar(|cx, a| {
            let env = env(cx)?;
            let (what, id) = match a[0].as_ref().map(|_| ()) {
                _ if cx.argtypes[0] == 23 => ("lo_creat()", 0),
                _ => ("lo_create()", a[0].as_ref().unwrap().as_oid()),
            };
            prevent_ro(&env, what)?;
            let id = cx.io.cat.lo_create(env.xact, id, env.role)?;
            Ok(Some(Datum::from_oid(id)))
        }),
        "be_lo_unlink" => Scalar(|cx, a| {
            let env = env(cx)?;
            prevent_ro(&env, "lo_unlink()")?;
            let id = a[0].as_ref().unwrap().as_oid();
            let Some(m) = cx.io.cat.lo_meta(env.xact, &env.xact.snapshot(), id)? else {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "large object %u does not exist", id
                ));
            };
            if !compat(&env) && !cx.io.cat.has_privs_of_role(env.role, m.owner) {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "must be owner of large object %u", id
                ));
            }
            for f in state(&env).fds.iter_mut() {
                if f.as_ref().is_some_and(|d| d.id == id) {
                    *f = None;
                }
            }
            cx.io.cat.lo_drop(env.xact, id)?;
            some_i32(1)
        }),
        "be_lo_import" => Scalar(|cx, a| import(cx, bytes(a, 0), 0)),
        "be_lo_import_with_oid" => {
            Scalar(|cx, a| import(cx, bytes(a, 0), a[1].as_ref().unwrap().as_oid()))
        }
        "be_lo_export" => Scalar(|cx, a| export(cx, a[0].as_ref().unwrap().as_oid(), bytes(a, 1))),
        "be_lo_truncate" => {
            Scalar(|cx, a| truncate(cx, int(a, 0), int(a, 1) as i64, "lo_truncate()"))
        }
        "be_lo_truncate64" => Scalar(|cx, a| {
            truncate(
                cx,
                int(a, 0),
                a[1].as_ref().unwrap().as_i64(),
                "lo_truncate64()",
            )
        }),
        "be_lo_get" => {
            Scalar(|cx, a| bytea(get_fragment(cx, a[0].as_ref().unwrap().as_oid(), 0, -1)?))
        }
        "be_lo_get_fragment" => Scalar(|cx, a| {
            let n = int(a, 2);
            if n < 0 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "requested length cannot be negative"
                ));
            }
            bytea(get_fragment(
                cx,
                a[0].as_ref().unwrap().as_oid(),
                a[1].as_ref().unwrap().as_i64(),
                n,
            )?)
        }),
        "be_lo_from_bytea" => Scalar(|cx, a| {
            let env = env(cx)?;
            prevent_ro(&env, "lo_from_bytea()")?;
            let id = cx
                .io
                .cat
                .lo_create(env.xact, a[0].as_ref().unwrap().as_oid(), env.role)?;
            cx.io.cat.lo_write(env.xact, id, 0, bytes(a, 1))?;
            Ok(Some(Datum::from_oid(id)))
        }),
        "be_lo_put" => Scalar(|cx, a| {
            let env = env(cx)?;
            prevent_ro(&env, "lo_put()")?;
            let id = a[0].as_ref().unwrap().as_oid();
            check_open(cx, &env, id, true, true, &env.xact.snapshot())?;
            let off = a[1].as_ref().unwrap().as_i64();
            check_seek(off)?;
            cx.io.cat.lo_write(env.xact, id, off, bytes(a, 2))?;
            Ok(Some(Datum::ByVal(0)))
        }),
        _ => return None,
    })
}

const _: () = assert!(LOBLKSIZE == 2048);
