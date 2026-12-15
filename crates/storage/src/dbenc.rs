//! Text stored in the database encoding (P1-346b, design in
//! crates/server/src/clientenc.rs): text-like values are UTF8 in memory and
//! in `pg_database.encoding` on disk, converted where heap and btree tuples
//! are formed and deformed, so pages match stock's. Shared catalogs
//! (database 0) use the cluster encoding (P9-45).
//!
//! P1-350a: heap tuples also convert text nested in arrays, composites
//! (records) and domains over text, and jsonb and tsvector values. What a
//! column's type holds is a [`Shape`], read from `pg_type` / `pg_attribute`
//! of the relation's database through the cluster (cached in
//! `Cluster::type_shapes`; a missing row is simply left UTF8).
//! P1-350b: catalog rows of a running transaction count (a type created or
//! altered in an open transaction: only that one has values of it); a
//! composite datum with more columns than its cached shape re-reads it.
//
// P1-350b: btree keys of such columns too ([`index_shapes`]).
// P1-350c: tsquery, and extension types of the string category (citext).
// ponytail: the keys of GIN, GiST, SP-GiST and BRIN indexes stay UTF8 (tsvector GiST signatures hash UTF8).

use crate::heap::{HEAP_XMAX_COMMITTED, HEAP_XMAX_INVALID, HeapTuple};
use crate::{Attr, Cluster, Oid, Result};
use std::borrow::Cow;
use std::sync::Arc;
use types::Datum;

/// name, text, json, xml, pg_node_tree, bpchar, varchar, cstring (name_ops index keys).
fn is_text(typid: Oid) -> bool {
    matches!(typid, 19 | 25 | 114 | 142 | 194 | 1042 | 1043 | 2275)
}

const RECORD: Oid = 2249;
const JSONB: Oid = 3802;
const TSVECTOR: Oid = 3614;
const TSQUERY: Oid = 3615;

/// What holds text inside a value of some type.
#[derive(Debug)]
pub enum Kind {
    /// Nothing that depends on the encoding.
    Plain,
    /// A text-like string.
    Text,
    Jsonb,
    TsVector,
    TsQuery,
    /// An array of this element type (also in its header).
    Array(Oid),
    /// A composite: its columns, or `None` for `record` (blessed typmod).
    Row(Option<Arc<[Attr]>>),
}

/// A type's [`Kind`] and storage properties.
#[derive(Debug)]
pub struct Shape {
    pub kind: Kind,
    pub len: i16,
    pub byval: bool,
    pub align: u8,
}

/// Looks up the [`Shape`] of a type of the relation's database (`true`:
/// re-read, not cached); `None`: unknown (left as is).
pub type Types<'a> = &'a dyn Fn(Oid, bool) -> Option<Arc<Shape>>;

/// For callers whose values have no nested types.
pub fn no_types(_: Oid, _: bool) -> Option<Arc<Shape>> {
    None
}

/// The shapes of the index columns `atts` of database `db` and of the
/// types nested in them, for [`index_types`]; `None` when no column needs
/// them (top-level text converts without).
pub type Shapes = Option<Arc<std::collections::HashMap<Oid, Arc<Shape>>>>;

/// [`Shapes`] for an index of database `db` (P1-350b: btree keys of
/// array/composite/jsonb columns stored in the database encoding).
pub fn index_shapes(c: &Cluster, db: Oid, atts: &[Attr]) -> Shapes {
    if !types::mb::stored_differently(of(c, db)) {
        return None;
    }
    let mut m = std::collections::HashMap::new();
    let mut todo: Vec<Oid> = (atts.iter())
        .filter(|a| !a.byval && !is_text(a.typid) && a.typid != 0)
        .map(|a| a.typid)
        .collect();
    while let Some(t) = todo.pop() {
        if m.contains_key(&t) {
            continue;
        }
        let Some(s) = shape(c, db, t, false) else {
            continue;
        };
        match &s.kind {
            Kind::Array(e) => todo.push(*e),
            Kind::Row(Some(a)) => todo.extend(a.iter().map(|a| a.typid).filter(|&t| t != 0)),
            _ => {}
        }
        m.insert(t, s);
    }
    m.values()
        .any(|s| !matches!(s.kind, Kind::Plain))
        .then(|| Arc::new(m))
}

/// The type resolver of [`Shapes`].
pub fn shapes_types(s: &Shapes) -> impl Fn(Oid, bool) -> Option<Arc<Shape>> + '_ {
    move |t, _| s.as_ref()?.get(&t).cloned()
}

/// The type resolver for database `db`.
pub fn types(c: &Cluster, db: Oid) -> impl Fn(Oid, bool) -> Option<Arc<Shape>> + '_ {
    move |t, fresh| shape(c, db, t, fresh)
}

fn shape(c: &Cluster, db: Oid, typid: Oid, fresh: bool) -> Option<Arc<Shape>> {
    if db == 0 {
        return None;
    }
    if !fresh && let Some(s) = c.type_shapes.read().unwrap().get(&(db, typid)) {
        return Some(s.clone());
    }
    let s = Arc::new(read_shape(c, db, typid, 0)?);
    c.type_shapes
        .write()
        .unwrap()
        .insert((db, typid), s.clone());
    Some(s)
}

/// The `pg_type` row of `typid` and, for a composite, its columns, scanned
/// raw (no encoding conversion: this runs inside it).
fn read_shape(c: &Cluster, db: Oid, typid: Oid, depth: u32) -> Option<Shape> {
    use crate::bootstrap::{self, PG_ATTRIBUTE, PG_TYPE};
    if depth > 8 {
        return None;
    }
    // the database's default tablespace, from pg_database
    let dbrow = {
        let loc = c
            .locator(None, bootstrap::PG_DATABASE, "pg_database", 0, 0)
            .ok()?;
        let desc = bootstrap::desc(bootstrap::PG_DATABASE)?;
        let ts = desc.iter().position(|a| a.name == "dattablespace")?;
        let mut found = None;
        for t in c.scan(loc).ok()? {
            let v = t
                .ok()?
                .deform_with(&desc[..=ts], &mut |_| Ok(Vec::new()))
                .ok()?;
            if v[0].as_ref().map(|d| d.as_oid()) == Some(db) {
                found = Some(crate::Db {
                    oid: db,
                    tablespace: v[ts].as_ref()?.as_oid(),
                });
            }
        }
        found?
    };
    type Pick<'a> = &'a dyn Fn(&[Attr], &[Option<Datum>]) -> bool;
    let rows = |relid: Oid, name: &str, pick: Pick| {
        let loc = c.locator(Some(dbrow), relid, name, 0, 0).ok()?;
        let desc = bootstrap::desc(relid)?;
        let mut out = Vec::new();
        for t in crate::heap::HeapScan::new(c, loc, crate::heap::Vis::Raw).ok()? {
            let t = t.ok()?;
            if !live(&t, c).ok()? {
                continue;
            }
            let v = t.deform_with(&desc, &mut |_| Ok(Vec::new())).ok()?;
            if pick(&desc, &v) {
                out.push(v);
            }
        }
        Some((desc, out))
    };
    let col = |desc: &[Attr], n: &str| desc.iter().position(|a| a.name == n).unwrap();
    let (desc, mut r) = rows(PG_TYPE, "pg_type", &|_, v| {
        v[0].as_ref().map(|d| d.as_oid()) == Some(typid)
    })?;
    let v = r.pop()?;
    let get = |n: &str| v[col(&desc, n)].as_ref();
    let len = get("typlen")?.as_i16();
    let (byval, align) = (get("typbyval")?.as_bool(), get("typalign")?.as_char());
    let (typtype, elem) = (get("typtype")?.as_char(), get("typelem")?.as_oid());
    let base = |kind| {
        Some(Shape {
            kind,
            len,
            byval,
            align,
        })
    };
    match (typid, typtype) {
        (RECORD, _) => return base(Kind::Row(None)),
        (JSONB, _) => return base(Kind::Jsonb),
        (TSVECTOR, _) => return base(Kind::TsVector),
        (TSQUERY, _) => return base(Kind::TsQuery),
        (t, _) if is_text(t) => return base(Kind::Text),
        (_, b'd') => return read_shape(c, db, get("typbasetype")?.as_oid(), depth + 1),
        (_, b'c') => {
            let relid = get("typrelid")?.as_oid();
            let (ad, mut cols) = rows(PG_ATTRIBUTE, "pg_attribute", &|d, v| {
                v[0].as_ref().map(|x| x.as_oid()) == Some(relid)
                    && v[col(d, "attnum")].as_ref().is_some_and(|x| x.as_i16() > 0)
            })?;
            let g = |v: &[Option<Datum>], n: &str| v[col(&ad, n)].clone().unwrap();
            cols.sort_by_key(|v| g(v, "attnum").as_i16());
            let attrs: Vec<Attr> = cols
                .iter()
                .map(|v| {
                    let dropped = g(v, "attisdropped").as_bool();
                    Attr {
                        name: String::from_utf8_lossy(g(v, "attname").as_bytes())
                            .trim_end_matches('\0')
                            .to_string(),
                        typid: if dropped {
                            0
                        } else {
                            g(v, "atttypid").as_oid()
                        },
                        len: g(v, "attlen").as_i16(),
                        byval: g(v, "attbyval").as_bool(),
                        align: g(v, "attalign").as_char(),
                        storage: g(v, "attstorage").as_char(),
                    }
                })
                .collect();
            return base(Kind::Row(Some(attrs.into())));
        }
        _ => {}
    }
    // an extension type of the string category (citext's CATEGORY = 'S') holds text
    if len == -1 && elem == 0 && typtype == b'b' && get("typcategory")?.as_char() == b'S' {
        return base(Kind::Text);
    }
    base(if len == -1 && elem != 0 && typtype == b'b' {
        Kind::Array(elem)
    } else {
        Kind::Plain
    })
}

/// A catalog row as values being converted see it: inserted by a committed
/// or still running transaction (a type created or altered in an open
/// transaction: only that one has values of it), deleted by neither.
fn live(t: &HeapTuple, c: &Cluster) -> Result<bool> {
    use crate::clog::{FIRST_NORMAL_XID, INVALID_XID, XidStatus};
    use crate::heap::{HEAP_XMIN_COMMITTED, HEAP_XMIN_INVALID};
    let counts = |x| -> Result<bool> {
        if x < FIRST_NORMAL_XID {
            return Ok(x != INVALID_XID);
        }
        Ok(match c.clog.status(&c.smgr, x)? {
            XidStatus::Committed => true,
            XidStatus::Aborted => false,
            _ => c.xid_in_progress(x),
        })
    };
    let m = t.infomask;
    let xmin = if m & HEAP_XMIN_COMMITTED != 0 {
        true
    } else {
        m & HEAP_XMIN_INVALID == 0 && counts(t.xmin)?
    };
    if !xmin {
        return Ok(false);
    }
    if m & HEAP_XMAX_INVALID != 0 || t.xmax == INVALID_XID || crate::heap::xmax_locked_only(m) {
        return Ok(true);
    }
    Ok(!counts(crate::heap::update_xid(t, c)?)?)
}

/// Conversion state: one direction, one database encoding.
struct Cx<'a> {
    c: Option<&'a Cluster>,
    enc: &'static str,
    disk: bool,
    ty: Types<'a>,
}

impl Cx<'_> {
    fn text(&self, f: &[u8]) -> Result<Vec<u8>> {
        if self.disk {
            types::mb::to_server(self.enc, f)
        } else {
            types::mb::from_server(self.enc, f)
        }
    }

    /// The converted value of type `typid` (stored as `len`), `None` if
    /// unchanged.
    fn value(&self, typid: Oid, len: i16, d: &Datum) -> Result<Option<Vec<u8>>> {
        if matches!(d, Datum::ByVal(_)) || d.as_bytes().is_ascii() {
            return Ok(None);
        }
        let b = d.as_bytes();
        if is_text(typid) {
            return self.string(len, b).map(Some);
        }
        let Some(sh) = (self.ty)(typid, false) else {
            return Ok(None);
        };
        Ok(Some(match &sh.kind {
            Kind::Plain => return Ok(None),
            Kind::Text => self.string(sh.len, b)?,
            Kind::Jsonb => types::jsonb::transcode(
                b,
                self.disk,
                &|s| types::mb::to_server(self.enc, s.as_bytes()),
                &|s| {
                    String::from_utf8(types::mb::from_server(self.enc, s)?).map_err(|_| {
                        errors::error!(errors::sqlstate::DATA_CORRUPTED, "invalid jsonb value")
                    })
                },
            )?,
            Kind::TsVector => types::tsearch::tsvector::transcode(b, &|w| self.text(w))?,
            Kind::TsQuery => types::tsearch::tsquery::transcode(b, &|w| self.text(w))?,
            Kind::Array(_) => return self.array(b),
            Kind::Row(attrs) => return self.row(b, attrs.as_deref()),
        }))
    }

    /// A string stored with `attlen` `len`; a `name` (`len` 64) stays
    /// NUL-padded, exactly 64 bytes on disk.
    fn string(&self, len: i16, b: &[u8]) -> Result<Vec<u8>> {
        if len > 0 {
            let len = len as usize;
            let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
            let mut v = self.text(&b[..n])?;
            // ponytail: a name whose UTF8 form exceeds NAMEDATALEN stays longer
            // in memory (namein truncates UTF8 bytes, stock database bytes)
            if self.disk {
                v.truncate(len - 1);
            }
            if v.len() < len {
                v.resize(len, 0);
            }
            Ok(v)
        } else if len == -2 {
            // cstring index keys of name_ops get the heap's NUL-padded name
            self.text(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())])
        } else {
            self.text(b)
        }
    }

    fn array(&self, b: &[u8]) -> Result<Option<Vec<u8>>> {
        use types::array::{Array, Elem};
        if b.len() < 12 || types::array::ndim(b) == 0 {
            return Ok(None);
        }
        let et = types::array::elemtype(b);
        let Some(es) = (self.ty)(et, false) else {
            return Ok(None);
        };
        if matches!(es.kind, Kind::Plain) {
            return Ok(None);
        }
        let e = Elem {
            typ: et,
            len: es.len,
            byval: es.byval,
            align: es.align,
            delim: b',',
        };
        let mut a = Array::decode(b, &e)?;
        for it in a.items.iter_mut().flatten() {
            if let Some(v) = self.value(et, es.len, it)? {
                *it = Datum::from_bytes(v);
            }
        }
        Ok(Some(a.encode(&e).as_bytes().to_vec()))
    }

    fn row(&self, b: &[u8], attrs: Option<&[Attr]>) -> Result<Option<Vec<u8>>> {
        // header: typmod, typid, t_ctid, natts, infomask (after the varlena header)
        if b.len() < 18 {
            return Ok(None);
        }
        let typid = u32::from_le_bytes(b[4..8].try_into().unwrap());
        let natts = (u16::from_le_bytes([b[14], b[15]]) & 0x07FF) as usize;
        let row_of = |fresh| match (self.ty)(typid, fresh).as_deref() {
            Some(Shape {
                kind: Kind::Row(Some(a)),
                ..
            }) => Some(a.clone()),
            _ => None,
        };
        let owned: Arc<[Attr]>;
        let desc: &[Attr] = if typid == RECORD {
            let typmod = i32::from_le_bytes(b[0..4].try_into().unwrap());
            let Some(d) = self.c.and_then(|c| c.record_types.lookup(typmod)) else {
                return Ok(None);
            };
            owned = d;
            &owned
        } else {
            // more columns than cached: ALTER TYPE ADD ATTRIBUTE since
            match row_of(false)
                .filter(|a| a.len() >= natts)
                .or_else(|| row_of(true))
            {
                Some(a) => {
                    owned = a;
                    &owned
                }
                _ => match attrs {
                    Some(a) => a,
                    None => return Ok(None),
                },
            }
        };
        // never drop columns the datum has (left as is), never add any
        let Some(desc) = desc.get(..natts) else {
            return Ok(None);
        };
        let mut tup = vec![0u8; 4];
        tup.extend_from_slice(b);
        let t = HeapTuple::parse(tup, (0, 0), 0)?;
        let mut vals = t.deform_with(desc, &mut |_| Ok(Vec::new()))?;
        let mut changed = false;
        for (a, v) in desc.iter().zip(vals.iter_mut()) {
            if a.typid == 0 {
                continue;
            }
            if let Some(d) = v.as_ref()
                && let Some(n) = self.value(a.typid, a.len, d)?
            {
                *v = Some(Datum::from_bytes(n));
                changed = true;
            }
        }
        if !changed {
            return Ok(None);
        }
        let mut new = crate::heap::form_tuple(desc, &vals)?;
        new[4..18].copy_from_slice(&b[0..14]);
        let im = u16::from_le_bytes([new[20], new[21]]) | HEAP_XMAX_COMMITTED | HEAP_XMAX_INVALID;
        new[20..22].copy_from_slice(&im.to_le_bytes());
        Ok(Some(new[4..].to_vec()))
    }
}

/// `name` values (and name_ops cstring keys) clipped to 63 bytes of `enc`,
/// as `namein` would. Only a name typed in a database of another encoding
/// than a shared catalog's is longer (P9-45: 63 LATIN1 bytes of a LATIN1
/// database are up to 126 bytes of a UTF8 cluster).
fn clip_names<'a>(
    enc: &str,
    desc: &[Attr],
    values: &'a [Option<Datum>],
) -> Cow<'a, [Option<Datum>]> {
    let mut out = Cow::Borrowed(values);
    for (i, (a, v)) in desc.iter().zip(values).enumerate() {
        let (19 | 2275, Some(d)) = (a.typid, v) else {
            continue;
        };
        let b = types::name_str(d.as_bytes());
        let Ok(s) = std::str::from_utf8(b) else {
            continue;
        };
        let keep = types::mb::clip_stored(s, types::NAMEDATALEN - 1, enc).0;
        if keep.len() < s.len() {
            out.to_mut()[i] = Some(Datum::from_bytes(if a.typid == 19 {
                types::name_padded(keep)
            } else {
                keep.as_bytes().to_vec()
            }));
        }
    }
    out
}

/// Whether `a`'s value `v` may hold text to convert.
fn needs(a: &Attr, v: &Option<Datum>) -> bool {
    (is_text(a.typid) || (!a.byval && a.typid != 0))
        && v.as_ref().is_some_and(|d| !d.as_bytes().is_ascii())
}

fn rebuild(d: &Datum, out: Vec<u8>) -> Datum {
    match d {
        Datum::Toasted(t) => Datum::Toasted(Arc::new(types::Toasted {
            bytes: out.into(),
            size: t.size,
            method: t.method,
            chunk_id: t.chunk_id,
            toastrelid: t.toastrelid,
        })),
        _ => Datum::from_bytes(out),
    }
}

fn run(cx: &Cx, desc: &[Attr], values: &mut [Option<Datum>]) -> Result<()> {
    for (a, v) in desc.iter().zip(values.iter_mut()) {
        if needs(a, v) {
            let d = v.as_ref().unwrap();
            if let Some(out) = cx.value(a.typid, a.len, d)? {
                *v = Some(rebuild(d, out));
            }
        }
    }
    Ok(())
}

/// The encoding text of relations in database `db` is stored in.
/// Database 0 (shared catalogs): the cluster's, [`Cluster::db_encoding`].
pub fn of(c: &Cluster, db: Oid) -> &'static str {
    c.db_encoding(db)
}

/// Text of relations in database `db` is stored in another encoding than
/// UTF8 ([`from_disk`] has work to do): a scan asks once.
pub fn converts(c: &Cluster, db: Oid) -> bool {
    types::mb::stored_differently(of(c, db))
}

/// `values` with text in encoding `enc()`, for forming a tuple (`enc` is
/// only asked when some text value isn't ASCII).
pub fn to_disk<'a>(
    enc: impl FnOnce() -> &'static str,
    c: Option<&Cluster>,
    ty: Types,
    desc: &[Attr],
    values: &'a [Option<Datum>],
) -> Result<Cow<'a, [Option<Datum>]>> {
    if !desc.iter().zip(values).any(|(a, v)| needs(a, v)) {
        return Ok(Cow::Borrowed(values));
    }
    let enc = enc();
    let values = clip_names(enc, desc, values);
    if !types::mb::stored_differently(enc) {
        return Ok(values);
    }
    let mut out = values.into_owned();
    let cx = Cx {
        c,
        enc,
        disk: true,
        ty,
    };
    run(&cx, desc, &mut out)?;
    Ok(Cow::Owned(out))
}

/// Deformed `values` with text in encoding `enc()` back in UTF8.
pub fn from_disk(
    enc: impl FnOnce() -> &'static str,
    c: Option<&Cluster>,
    ty: Types,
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
    let cx = Cx {
        c,
        enc,
        disk: false,
        ty,
    };
    run(&cx, desc, values)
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
        let disk = to_disk(|| "WIN1252", None, &no_types, &desc, &vals)
            .unwrap()
            .into_owned();
        assert_eq!(disk[0].as_ref().unwrap().as_bytes(), b"\x80uro \xe9");
        let n = disk[1].as_ref().unwrap().as_bytes();
        assert_eq!((n.len(), &n[..6]), (64, &b"na\xefve\0"[..]));
        assert_eq!(disk[2].as_ref().unwrap().as_bytes(), b"na\xefve");
        assert_eq!(disk[3], vals[3], "bytea is not text");
        let mut back = disk.clone();
        from_disk(|| "WIN1252", None, &no_types, &desc, &mut back).unwrap();
        assert_eq!(back[..2], vals[..2]);
        assert!(
            to_disk(|| "LATIN1", None, &no_types, &desc, &vals).is_err(),
            "€ is not LATIN1"
        );
        let ascii = [Some(Datum::from_bytes(&b"abc"[..]))];
        let r = to_disk(
            || panic!("ASCII needs no encoding"),
            None,
            &no_types,
            &desc[..1],
            &ascii,
        );
        assert!(matches!(r, Ok(Cow::Borrowed(_))));
    }
}
