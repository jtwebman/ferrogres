//! jsonb functions and operators of src/backend/utils/adt/jsonfuncs.c
//! (`->`, `->>`, `#>`, `#>>`, `||`, `-`, `#-`, `jsonb_set`,
//! `jsonb_insert`, `jsonb_strip_nulls`, `*_each*`, `*_array_elements*`,
//! `jsonb_object_keys`, `jsonb_array_length`), on [`Jv`] trees.
//!
//! Set-returning functions return their rows as a `Vec` (stock
//! materializes them too); the executor wraps them as SRFs.

use super::{Jv, contains, exists, to_string, uniqueify};
use crate::{PgError, Result};
use errors::{error, sqlstate};

/// `strtoint(s, &end, 10)` accepting the whole string: leading
/// whitespace and a sign allowed, nothing after the digits, in int range.
pub fn strtoint(s: &str) -> Option<i32> {
    let t = s.trim_start_matches(|c: char| crate::is_space(c as u8) && c.is_ascii());
    let b = t.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let digits = &t[i..];
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    t.parse::<i64>().ok().and_then(|v| i32::try_from(v).ok())
}

/// `JsonbValueAsText`: the `->>` text of a value (`None` for null).
pub fn as_text(v: &Jv) -> Option<String> {
    match v {
        Jv::Null => None,
        Jv::Bool(b) => Some(if *b { "true" } else { "false" }.to_string()),
        Jv::String(s) => Some(s.clone()),
        Jv::Numeric(n) => Some(crate::numeric_out(n)),
        _ => Some(to_string(v)),
    }
}

/// `jsonb_object_field` (`->` text).
pub fn object_field<'a>(v: &'a Jv, key: &str) -> Option<&'a Jv> {
    v.get_key(key)
}

/// `jsonb_object_field_text` (`->>` text).
pub fn object_field_text(v: &Jv, key: &str) -> Option<String> {
    v.get_key(key).and_then(as_text)
}

/// Element `element` of an array (a raw scalar is a one-element array,
/// as `JB_ROOT_IS_ARRAY` says).
fn nth(v: &Jv, element: i32) -> Option<&Jv> {
    let a = match v {
        Jv::Array(a) => &a[..],
        Jv::Object(_) => return None,
        s => std::slice::from_ref(s),
    };
    let n = a.len() as i64;
    let mut e = element as i64;
    if e < 0 {
        if -e > n {
            return None;
        }
        e += n;
    }
    a.get(e as usize)
}

/// `jsonb_array_element` (`->` int).
pub fn array_element(v: &Jv, element: i32) -> Option<&Jv> {
    nth(v, element)
}

/// `jsonb_array_element_text` (`->>` int).
pub fn array_element_text(v: &Jv, element: i32) -> Option<String> {
    nth(v, element).and_then(as_text)
}

/// `jsonb_get_element` (`#>`, `#>>`, `jsonb_extract_path[_text]`).
/// The path has no NULLs (callers return NULL for those).
pub fn get_path(v: &Jv, path: &[String]) -> Option<Jv> {
    if path.is_empty() {
        return Some(v.clone());
    }
    let mut cur = v;
    for p in path {
        cur = match cur {
            Jv::Object(_) => cur.get_key(p)?,
            Jv::Array(a) => {
                let l = strtoint(p)?;
                let n = a.len() as i64;
                let idx = if l >= 0 {
                    l as i64
                } else if l == i32::MIN || -(l as i64) > n {
                    return None;
                } else {
                    n + l as i64
                };
                a.get(idx as usize)?
            }
            _ => return None,
        };
    }
    Some(cur.clone())
}

/// `#>>`: [`get_path`] as text (a container whole is its JSON text).
pub fn get_path_text(v: &Jv, path: &[String]) -> Option<String> {
    if path.is_empty() && !v.is_scalar() {
        return Some(to_string(v));
    }
    get_path(v, path).and_then(|x| as_text(&x))
}

/// `jsonb_array_length`.
pub fn array_length(v: &Jv) -> Result<i32> {
    match v {
        Jv::Array(a) => Ok(a.len() as i32),
        Jv::Object(_) => Err(param("cannot get array length of a non-array")),
        _ => Err(param("cannot get array length of a scalar")),
    }
}

fn param(m: &'static str) -> PgError {
    PgError::new(
        errors::Severity::Error,
        sqlstate::INVALID_PARAMETER_VALUE,
        m,
        vec![],
    )
}

/// `jsonb_each` / `jsonb_each_text` rows (key, value).
pub fn each(v: &Jv, funcname: &str) -> Result<Vec<(String, Jv)>> {
    match v {
        Jv::Object(p) => Ok(p.clone()),
        _ => Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "cannot call %s on a non-object", funcname
        )),
    }
}

/// `jsonb_each_text` rows.
pub fn each_text(v: &Jv) -> Result<Vec<(String, Option<String>)>> {
    Ok(each(v, "jsonb_each_text")?
        .into_iter()
        .map(|(k, v)| (k, as_text(&v)))
        .collect())
}

/// `jsonb_array_elements` rows.
pub fn array_elements(v: &Jv) -> Result<Vec<Jv>> {
    match v {
        Jv::Array(a) => Ok(a.clone()),
        Jv::Object(_) => Err(param("cannot extract elements from an object")),
        _ => Err(param("cannot extract elements from a scalar")),
    }
}

/// `jsonb_array_elements_text` rows.
pub fn array_elements_text(v: &Jv) -> Result<Vec<Option<String>>> {
    Ok(array_elements(v)?.iter().map(as_text).collect())
}

/// `jsonb_object_keys` rows.
pub fn object_keys(v: &Jv) -> Result<Vec<String>> {
    match v {
        Jv::Object(p) => Ok(p.iter().map(|p| p.0.clone()).collect()),
        Jv::Array(_) => Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "cannot call %s on an array", "jsonb_object_keys"
        )),
        _ => Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "cannot call %s on a scalar", "jsonb_object_keys"
        )),
    }
}

/// `jsonb_strip_nulls(jsonb [, strip_in_arrays])`.
pub fn strip_nulls(v: &Jv, strip_in_arrays: bool) -> Jv {
    match v {
        Jv::Object(p) => Jv::Object(
            p.iter()
                .filter(|(_, x)| *x != Jv::Null)
                .map(|(k, x)| (k.clone(), strip_nulls(x, strip_in_arrays)))
                .collect(),
        ),
        Jv::Array(a) => Jv::Array(
            a.iter()
                .filter(|x| !(strip_in_arrays && **x == Jv::Null))
                .map(|x| strip_nulls(x, strip_in_arrays))
                .collect(),
        ),
        s => s.clone(),
    }
}

/// `jsonb_concat` (`||`).
pub fn concat(a: &Jv, b: &Jv, enc: &str) -> Result<Jv> {
    let count = |v: &Jv| match v {
        Jv::Array(x) => x.len(),
        Jv::Object(x) => x.len(),
        _ => 1,
    };
    let is_obj = |v: &Jv| matches!(v, Jv::Object(_));
    if is_obj(a) == is_obj(b) {
        if count(a) == 0 && !b.is_scalar() {
            return Ok(b.clone());
        } else if count(b) == 0 && !a.is_scalar() {
            return Ok(a.clone());
        }
    }
    let elems = |v: &Jv| match v {
        Jv::Array(x) => x.clone(),
        s => vec![s.clone()],
    };
    Ok(match (a, b) {
        (Jv::Object(x), Jv::Object(y)) => {
            let mut p = x.clone();
            p.extend(y.iter().cloned());
            Jv::Object(uniqueify(p, false, false, enc)?)
        }
        (Jv::Object(_), _) => {
            let mut v = vec![a.clone()];
            v.extend(elems(b));
            Jv::Array(v)
        }
        (_, Jv::Object(_)) => {
            let mut v = elems(a);
            v.push(b.clone());
            Jv::Array(v)
        }
        _ => {
            let mut v = elems(a);
            v.extend(elems(b));
            Jv::Array(v)
        }
    })
}

fn scalar_delete() -> PgError {
    param("cannot delete from scalar")
}

/// `jsonb_delete` (`-` text).
pub fn delete_key(v: &Jv, key: &str) -> Result<Jv> {
    delete_keys(v, &[Some(key.to_string())])
}

/// `jsonb_delete_array` (`-` text[]).
pub fn delete_keys(v: &Jv, keys: &[Option<String>]) -> Result<Jv> {
    let hit = |s: &str| keys.iter().flatten().any(|k| k == s);
    Ok(match v {
        Jv::Object(p) => Jv::Object(p.iter().filter(|(k, _)| !hit(k)).cloned().collect()),
        Jv::Array(a) => Jv::Array(
            a.iter()
                .filter(|e| !matches!(e, Jv::String(s) if hit(s)))
                .cloned()
                .collect(),
        ),
        _ => return Err(scalar_delete()),
    })
}

/// `jsonb_delete_array`'s argument check.
pub fn check_path_dims(ndim: usize) -> Result<()> {
    if ndim > 1 {
        return Err(error!(
            sqlstate::ARRAY_SUBSCRIPT_ERROR,
            "wrong number of array subscripts"
        ));
    }
    Ok(())
}

/// `jsonb_delete_idx` (`-` int).
pub fn delete_idx(v: &Jv, idx: i32) -> Result<Jv> {
    let a = match v {
        Jv::Array(a) => a,
        Jv::Object(_) => return Err(param("cannot delete from object using integer index")),
        _ => return Err(scalar_delete()),
    };
    let n = a.len() as i64;
    let mut i = idx as i64;
    if i < 0 {
        i = if -i > n { n } else { n + i };
    }
    if i >= n {
        return Ok(v.clone());
    }
    let mut out = a.clone();
    out.remove(i as usize);
    Ok(Jv::Array(out))
}

// ---- setPath -------------------------------------------------------------

pub const JB_PATH_CREATE: u32 = 0x0001;
pub const JB_PATH_DELETE: u32 = 0x0002;
pub const JB_PATH_REPLACE: u32 = 0x0004;
pub const JB_PATH_INSERT_BEFORE: u32 = 0x0008;
pub const JB_PATH_INSERT_AFTER: u32 = 0x0010;
const JB_PATH_CREATE_OR_INSERT: u32 = JB_PATH_INSERT_BEFORE | JB_PATH_INSERT_AFTER | JB_PATH_CREATE;
pub const JB_PATH_FILL_GAPS: u32 = 0x0020;
pub const JB_PATH_CONSISTENT_POSITION: u32 = 0x0040;

fn scalar_key() -> PgError {
    error!(
        sqlstate::INVALID_PARAMETER_VALUE,
        "cannot replace existing key"
    )
    .detail(
        "The path assumes key is a composite object, but it is a scalar value.",
        vec![],
    )
}

/// `setPath`: `v` with `newval` set/inserted/deleted at `path[level..]`.
fn set_path(
    v: &Jv,
    raw: bool,
    path: &[Option<String>],
    level: usize,
    newval: Option<&Jv>,
    op: u32,
    enc: &str,
) -> Result<Jv> {
    if path[level].is_none() {
        return Err(error!(
            sqlstate::NULL_VALUE_NOT_ALLOWED,
            "path element at position %d is null",
            (level + 1) as i32
        ));
    }
    match v {
        Jv::Array(a) => {
            if op & JB_PATH_FILL_GAPS != 0 && raw {
                return Err(scalar_key());
            }
            Ok(Jv::Array(set_path_array(a, path, level, newval, op, enc)?))
        }
        Jv::Object(p) => Ok(Jv::Object(uniqueify(
            set_path_object(p, path, level, newval, op, enc)?,
            false,
            false,
            enc,
        )?)),
        s => {
            if op & JB_PATH_FILL_GAPS != 0 {
                return Err(scalar_key());
            }
            Ok(s.clone())
        }
    }
}

fn set_path_object(
    pairs: &[(String, Jv)],
    path: &[Option<String>],
    level: usize,
    newval: Option<&Jv>,
    op: u32,
    enc: &str,
) -> Result<Vec<(String, Jv)>> {
    let last = level + 1 == path.len();
    let pathelem = path[level].clone().unwrap_or_default();
    let nv = || newval.cloned().unwrap_or(Jv::Null);
    let mut done = false;
    let mut out = Vec::with_capacity(pairs.len() + 1);
    if pairs.is_empty() && op & JB_PATH_CREATE_OR_INSERT != 0 && last {
        out.push((pathelem.clone(), nv()));
    }
    for (i, (k, val)) in pairs.iter().enumerate() {
        if !done && *k == pathelem {
            done = true;
            if last {
                if op & (JB_PATH_INSERT_BEFORE | JB_PATH_INSERT_AFTER) != 0 {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "cannot replace existing key"
                    )
                    .hint(
                        "Try using the function jsonb_set to replace key value.",
                        vec![],
                    ));
                }
                if op & JB_PATH_DELETE == 0 {
                    out.push((k.clone(), nv()));
                }
            } else {
                out.push((
                    k.clone(),
                    set_path(val, false, path, level + 1, newval, op, enc)?,
                ));
            }
        } else {
            if op & JB_PATH_CREATE_OR_INSERT != 0 && !done && last && i + 1 == pairs.len() {
                out.push((pathelem.clone(), nv()));
            }
            out.push((k.clone(), val.clone()));
        }
    }
    if !done && op & JB_PATH_FILL_GAPS != 0 && !last {
        out.push((pathelem, push_path(path, level, nv())));
    }
    Ok(out)
}

fn set_path_array(
    elems: &[Jv],
    path: &[Option<String>],
    level: usize,
    newval: Option<&Jv>,
    op: u32,
    enc: &str,
) -> Result<Vec<Jv>> {
    let nelems = elems.len() as i64;
    let last = level + 1 == path.len();
    let nv = || newval.cloned().unwrap_or(Jv::Null);
    let mut idx: i64 = match &path[level] {
        Some(c) if level < path.len() => match strtoint(c) {
            Some(i) => i as i64,
            None => {
                return Err(error!(
                    sqlstate::INVALID_TEXT_REPRESENTATION,
                    "path element at position %d is not an integer: \"%s\"",
                    (level + 1) as i32,
                    c
                ));
            }
        },
        _ => nelems,
    };
    const INT_MIN: i64 = i32::MIN as i64;
    if idx < 0 {
        if -idx > nelems {
            if op & JB_PATH_CONSISTENT_POSITION != 0 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "path element at position %d is out of range: %d",
                    (level + 1) as i32,
                    idx as i32
                ));
            }
            idx = INT_MIN;
        } else {
            idx += nelems;
        }
    }
    if op & JB_PATH_FILL_GAPS == 0 && idx > 0 && idx > nelems {
        idx = nelems;
    }
    let mut out = Vec::with_capacity(elems.len() + 1);
    let mut done = false;
    if (idx == INT_MIN || nelems == 0) && last && op & JB_PATH_CREATE_OR_INSERT != 0 {
        if op & JB_PATH_FILL_GAPS != 0 && nelems == 0 && idx > 0 {
            out.extend((0..idx).map(|_| Jv::Null));
        }
        out.push(nv());
        done = true;
    }
    for (i, e) in elems.iter().enumerate() {
        if i as i64 == idx {
            done = true;
            if last {
                if op & (JB_PATH_INSERT_BEFORE | JB_PATH_CREATE) != 0 {
                    out.push(nv());
                }
                if op & (JB_PATH_INSERT_AFTER | JB_PATH_INSERT_BEFORE) != 0 {
                    out.push(e.clone());
                }
                if op & (JB_PATH_INSERT_AFTER | JB_PATH_REPLACE) != 0 {
                    out.push(nv());
                }
            } else {
                out.push(set_path(e, false, path, level + 1, newval, op, enc)?);
            }
        } else {
            out.push(e.clone());
        }
    }
    if op & JB_PATH_CREATE_OR_INSERT != 0 && !done && last {
        if op & JB_PATH_FILL_GAPS != 0 && idx > nelems {
            out.extend((0..idx - nelems).map(|_| Jv::Null));
        }
        out.push(nv());
        done = true;
    }
    if !done && op & JB_PATH_FILL_GAPS != 0 && !last {
        if idx > 0 {
            out.extend((0..(idx - nelems).max(0)).map(|_| Jv::Null));
        }
        out.push(push_path(path, level, nv()));
    }
    Ok(out)
}

/// `push_path`: the chain of new objects/arrays for `path[level+1..]`
/// ending in `newval`.
fn push_path(path: &[Option<String>], level: usize, newval: Jv) -> Jv {
    let mut chain: Vec<(bool, String, i32)> = vec![];
    for p in &path[level + 1..] {
        let Some(c) = p else { break };
        match strtoint(c) {
            None => chain.push((true, c.clone(), 0)),
            Some(l) => chain.push((false, String::new(), l)),
        }
    }
    let mut v = newval;
    for (is_obj, key, n) in chain.into_iter().rev() {
        v = if is_obj {
            Jv::Object(vec![(key, v)])
        } else {
            let mut a: Vec<Jv> = (0..n.max(0)).map(|_| Jv::Null).collect();
            a.push(v);
            Jv::Array(a)
        };
    }
    v
}

fn set_checks(v: &Jv, ndim: usize, what: &'static str) -> Result<()> {
    check_path_dims(ndim)?;
    if v.is_scalar() {
        return Err(param(what));
    }
    Ok(())
}

fn root_count(v: &Jv) -> usize {
    match v {
        Jv::Array(a) => a.len(),
        Jv::Object(p) => p.len(),
        _ => 1,
    }
}

/// `jsonb_set(target, path, new_value, create_if_missing)`.
pub fn set(
    v: &Jv,
    path: &[Option<String>],
    ndim: usize,
    newval: &Jv,
    create: bool,
    enc: &str,
) -> Result<Jv> {
    set_checks(v, ndim, "cannot set path in scalar")?;
    if (root_count(v) == 0 && !create) || path.is_empty() {
        return Ok(v.clone());
    }
    set_path(
        v,
        false,
        path,
        0,
        Some(newval),
        if create {
            JB_PATH_CREATE
        } else {
            JB_PATH_REPLACE
        },
        enc,
    )
}

/// `jsonb_set_lax`'s `null_value_treatment` handling for a NULL new value
/// (non-NULL values go to [`set`]).
pub fn set_lax_null(
    v: &Jv,
    path: &[Option<String>],
    ndim: usize,
    create: bool,
    treatment: Option<&str>,
    enc: &str,
) -> Result<Jv> {
    let bad = || {
        param(
            "null_value_treatment must be \"delete_key\", \"return_target\", \"use_json_null\", or \"raise_exception\"",
        )
    };
    match treatment.ok_or_else(bad)? {
        "raise_exception" => Err(error!(
            sqlstate::NULL_VALUE_NOT_ALLOWED,
            "JSON value must not be null"
        )
        .detail(
            "Exception was raised because null_value_treatment is \"raise_exception\".",
            vec![],
        )
        .hint(
            "To avoid, either change the null_value_treatment argument or ensure that an SQL NULL is not passed.",
            vec![],
        )),
        "use_json_null" => set(v, path, ndim, &Jv::Null, create, enc),
        "delete_key" => delete_path(v, path, ndim, enc),
        "return_target" => Ok(v.clone()),
        _ => Err(bad()),
    }
}

/// `jsonb_delete_path` (`#-`).
pub fn delete_path(v: &Jv, path: &[Option<String>], ndim: usize, enc: &str) -> Result<Jv> {
    set_checks(v, ndim, "cannot delete path in scalar")?;
    if root_count(v) == 0 || path.is_empty() {
        return Ok(v.clone());
    }
    set_path(v, false, path, 0, None, JB_PATH_DELETE, enc)
}

/// `jsonb_insert(target, path, new_value, insert_after)`.
pub fn insert(
    v: &Jv,
    path: &[Option<String>],
    ndim: usize,
    newval: &Jv,
    after: bool,
    enc: &str,
) -> Result<Jv> {
    set_checks(v, ndim, "cannot set path in scalar")?;
    if path.is_empty() {
        return Ok(v.clone());
    }
    set_path(
        v,
        false,
        path,
        0,
        Some(newval),
        if after {
            JB_PATH_INSERT_AFTER
        } else {
            JB_PATH_INSERT_BEFORE
        },
        enc,
    )
}

/// `jsonb_set_element`: subscript assignment `jb[path] = newval`.
pub fn set_element(v: &Jv, path: &[Option<String>], newval: &Jv, enc: &str) -> Result<Jv> {
    let raw = v.is_scalar();
    let root = if raw {
        Jv::Array(vec![v.clone()])
    } else {
        v.clone()
    };
    let out = set_path(
        &root,
        raw,
        path,
        0,
        Some(newval),
        JB_PATH_CREATE | JB_PATH_FILL_GAPS | JB_PATH_CONSISTENT_POSITION,
        enc,
    )?;
    Ok(out)
}

/// `jsonb_exists` (`?`).
pub fn jsonb_exists(v: &Jv, key: &str) -> bool {
    exists(v, key)
}

/// `jsonb_exists_any` (`?|`).
pub fn exists_any(v: &Jv, keys: &[Option<String>]) -> bool {
    keys.iter().flatten().any(|k| exists(v, k))
}

/// `jsonb_exists_all` (`?&`).
pub fn exists_all(v: &Jv, keys: &[Option<String>]) -> bool {
    keys.iter().flatten().all(|k| exists(v, k))
}

/// `jsonb_contains` (`@>`) / `jsonb_contained` (`<@`, arguments swapped).
pub fn jsonb_contains(a: &Jv, b: &Jv) -> bool {
    contains(a, b)
}
