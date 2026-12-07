//! Text stored in the database encoding (P1-346b, design in
//! crates/server/src/clientenc.rs): text-like values are UTF8 in memory and
//! in `pg_database.encoding` on disk, converted where heap and btree tuples
//! are formed and deformed, so pages match stock's. Shared catalogs
//! (database 0) stay UTF8.
// ponytail: only the top-level text types below; text inside arrays,
// composites, jsonb, tsvector, domains over text and extension types
// (citext) stays UTF8 on disk (it round-trips, but isn't stock's bytes).

use crate::{Attr, Cluster, Oid, Result};
use std::borrow::Cow;
use types::Datum;

/// name, text, json, xml, pg_node_tree, bpchar, varchar, cstring (name_ops index keys).
fn is_text(typid: Oid) -> bool {
    matches!(typid, 19 | 25 | 114 | 142 | 194 | 1042 | 1043 | 2275)
}

fn needs(a: &Attr, v: &Option<Datum>) -> bool {
    is_text(a.typid) && v.as_ref().is_some_and(|d| !d.as_bytes().is_ascii())
}

/// `d` with its bytes passed through `f`; a `name` (`len` 64) stays
/// NUL-padded, exactly 64 bytes on disk.
fn convert(a: &Attr, d: &Datum, disk: bool, f: impl Fn(&[u8]) -> Result<Vec<u8>>) -> Result<Datum> {
    let b = d.as_bytes();
    let out = if a.len > 0 {
        let len = a.len as usize;
        let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        let mut v = f(&b[..n])?;
        // ponytail: a name whose UTF8 form exceeds NAMEDATALEN stays longer
        // in memory (namein truncates UTF8 bytes, stock database bytes)
        if disk {
            v.truncate(len - 1);
        }
        if v.len() < len {
            v.resize(len, 0);
        }
        v
    } else if a.len == -2 {
        // cstring index keys of name_ops get the heap's NUL-padded name
        f(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())])?
    } else {
        f(b)?
    };
    Ok(match d {
        Datum::Toasted(t) => Datum::Toasted(std::sync::Arc::new(types::Toasted {
            bytes: out.into(),
            size: t.size,
            method: t.method,
            chunk_id: t.chunk_id,
            toastrelid: t.toastrelid,
        })),
        _ => Datum::from_bytes(out),
    })
}

/// The encoding text of relations in database `db` is stored in.
pub fn of(c: &Cluster, db: Oid) -> &'static str {
    if db == 0 { "UTF8" } else { c.db_encoding(db) }
}

/// `values` with text in encoding `enc()`, for forming a tuple (`enc` is
/// only asked when some text value isn't ASCII).
pub fn to_disk<'a>(
    enc: impl FnOnce() -> &'static str,
    desc: &[Attr],
    values: &'a [Option<Datum>],
) -> Result<Cow<'a, [Option<Datum>]>> {
    if !desc.iter().zip(values).any(|(a, v)| needs(a, v)) {
        return Ok(Cow::Borrowed(values));
    }
    let enc = enc();
    if !types::mb::stored_differently(enc) {
        return Ok(Cow::Borrowed(values));
    }
    let mut out = values.to_vec();
    for (a, v) in desc.iter().zip(out.iter_mut()) {
        if needs(a, v) {
            let d = v.as_ref().unwrap();
            *v = Some(convert(a, d, true, |b| types::mb::to_server(enc, b))?);
        }
    }
    Ok(Cow::Owned(out))
}

/// Deformed `values` with text in encoding `enc()` back in UTF8.
pub fn from_disk(
    enc: impl FnOnce() -> &'static str,
    desc: &[Attr],
    values: &mut [Option<Datum>],
) -> Result<()> {
    if !desc.iter().zip(values.iter()).any(|(a, v)| needs(a, v)) {
        return Ok(());
    }
    let enc = enc();
    if !types::mb::stored_differently(enc) {
        return Ok(());
    }
    for (a, v) in desc.iter().zip(values.iter_mut()) {
        if needs(a, v) {
            let d = v.as_ref().unwrap();
            *v = Some(convert(a, d, false, |b| types::mb::from_server(enc, b))?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn att(typid: Oid, len: i16) -> Attr {
        Attr {
            name: "a".into(),
            typid,
            len,
            byval: false,
            align: b'c',
            storage: b'x',
        }
    }

    #[test]
    fn round_trip() {
        let desc = [att(25, -1), att(19, 64), att(2275, -2), att(17, -1)];
        let mut name = "naïve".as_bytes().to_vec();
        name.resize(64, 0);
        let vals = [
            Some(Datum::from_bytes("€uro é".as_bytes())),
            Some(Datum::from_bytes(name.clone())),
            Some(Datum::from_bytes(name.clone())),
            Some(Datum::from_bytes(&b"\xc3\xa9"[..])),
        ];
        let disk = to_disk(|| "WIN1252", &desc, &vals).unwrap().into_owned();
        assert_eq!(disk[0].as_ref().unwrap().as_bytes(), b"\x80uro \xe9");
        let n = disk[1].as_ref().unwrap().as_bytes();
        assert_eq!((n.len(), &n[..6]), (64, &b"na\xefve\0"[..]));
        assert_eq!(disk[2].as_ref().unwrap().as_bytes(), b"na\xefve");
        assert_eq!(disk[3], vals[3], "bytea is not text");
        let mut back = disk.clone();
        from_disk(|| "WIN1252", &desc, &mut back).unwrap();
        assert_eq!(back[..2], vals[..2]);
        assert!(
            to_disk(|| "LATIN1", &desc, &vals).is_err(),
            "€ is not LATIN1"
        );
        let ascii = [Some(Datum::from_bytes(&b"abc"[..]))];
        let r = to_disk(|| panic!("ASCII needs no encoding"), &desc[..1], &ascii);
        assert!(matches!(r, Ok(Cow::Borrowed(_))));
    }
}
