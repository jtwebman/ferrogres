//! Composite datum layout and deforming (the part of the executor's
//! `exec/record.rs` the comparison path needs): see there for the layout.

use crate::CatalogSnapshot;
use crate::pseudo::RECORD;
use errors::{PgError, Result, error, sqlstate};
use storage::Oid;
use storage::heap::{Attr, HEADER_LEN, HeapTuple};
use types::Datum;

/// Set in the trailer's column type for a composite (or `record`) column.
pub const COMPOSITE: u32 = 0x8000_0000;
/// Set in the first column's trailer entry of an anonymous `record` that
/// carries its column names (stock keeps them in the typmod registry):
/// `\0name1\0name2...` sits between the column data and the trailer.
pub const NAMES: u32 = 0x4000_0000;

/// A deformed composite datum.
pub struct Record {
    pub typid: Oid,
    /// One entry per column, dropped ones included (`typid` 0).
    pub desc: Vec<Attr>,
    pub comp: Vec<bool>,
    pub vals: Vec<Option<Datum>>,
}

/// The storage properties of a built-in column type (no catalog).
pub fn builtin_attr(typid: u32) -> Result<Attr> {
    let typid = typid & !NAMES;
    let mk = |len, byval, align| Attr {
        name: String::new(),
        typid: typid & !(COMPOSITE | NAMES),
        len,
        byval,
        align,
        storage: b'x',
    };
    if typid == 0 {
        // dropped: always NULL
        Ok(mk(-1, false, b'i'))
    } else if typid == 705 {
        Ok(mk(-2, false, b'c'))
    } else if typid & COMPOSITE != 0 {
        Ok(mk(-1, false, b'd'))
    } else if let Some(o) = types::array::elem_ops(typid) {
        Ok(mk(o.elem.len, o.elem.byval, o.elem.align))
    } else {
        Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "comparing record columns of type %u is not supported yet", typid
        ))
    }
}

/// The storage properties of a column of type `typid`.
pub fn attr_of_type(cat: &CatalogSnapshot, typid: Oid) -> Attr {
    match cat.typ(typid) {
        Some(t) => Attr {
            name: String::new(),
            typid,
            len: t.typlen,
            byval: t.typbyval,
            align: t.typalign,
            storage: t.typstorage,
        },
        None => Attr {
            name: String::new(),
            typid,
            len: -1,
            byval: false,
            align: b'i',
            storage: b'x',
        },
    }
}

/// The columns of composite type `typid`, dropped ones as `typid` 0.
pub fn named_desc(cat: &CatalogSnapshot, typid: Oid) -> Result<Vec<Attr>> {
    let relid = cat.typ(typid).map_or(0, |t| t.typrelid);
    if relid == 0 {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "type %s is not composite",
            cat.typ(typid).map_or("???", |t| t.typname.as_str())
        ));
    }
    Ok(cat
        .columns(relid)
        .iter()
        .map(|a| {
            let mut at = a.attr();
            if a.attisdropped {
                at.typid = 0;
            }
            at
        })
        .collect())
}

pub fn corrupt() -> PgError {
    error!(sqlstate::DATA_CORRUPTED, "invalid record value")
}

/// The type OID in a composite datum's header.
pub fn type_of(d: &Datum) -> Option<Oid> {
    let b = d.as_bytes();
    (b.len() >= HEADER_LEN - 4).then(|| u32::from_le_bytes([b[4], b[5], b[6], b[7]]))
}

/// `heap_deform_tuple` of a composite datum; `desc_of` makes the column
/// descriptors from the type and the trailer's column types.
pub type DescOf<'a> = &'a dyn Fn(Oid, &[u32]) -> Result<Vec<Attr>>;

pub fn deform_with(d: &Datum, desc_of: DescOf) -> Result<Record> {
    let b = d.as_bytes();
    let typid = type_of(d).ok_or_else(corrupt)?;
    let mut tup = vec![0u8; 4];
    tup.extend_from_slice(b);
    let natts = (u16::from_le_bytes([tup[18], tup[19]]) & storage::heap::HEAP_NATTS_MASK) as usize;
    let tail = b.len().checked_sub(natts * 4).ok_or_else(corrupt)?;
    let ids: Vec<u32> = b[tail..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let mut desc = desc_of(typid, &ids)?;
    if typid == RECORD && ids.first().is_some_and(|i| i & NAMES != 0) {
        let (mut end, mut names) = (tail, Vec::new());
        for _ in 0..natts {
            let start = b[..end].iter().rposition(|&c| c == 0).ok_or_else(corrupt)?;
            names.push(String::from_utf8_lossy(&b[start + 1..end]).into_owned());
            end = start;
        }
        for (a, n) in desc.iter_mut().zip(names.into_iter().rev()) {
            a.name = n;
        }
    }
    let t = HeapTuple::parse(tup, (0, 0), 0)?;
    let vals = t.deform_with(&desc, &mut |_| {
        Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "out-of-line TOAST values are not supported here"
        ))
    })?;
    let comp = ids.iter().map(|i| i & COMPOSITE != 0).collect();
    Ok(Record {
        typid,
        desc,
        comp,
        vals,
    })
}

/// `lookup_rowtype_tupdesc` + `heap_deform_tuple`.
pub fn deform(cat: &CatalogSnapshot, d: &Datum) -> Result<Record> {
    deform_with(d, &|typid, ids| {
        if typid == RECORD {
            Ok(ids
                .iter()
                .map(|&t| attr_of_type(cat, t & !(COMPOSITE | NAMES)))
                .collect())
        } else {
            named_desc(cat, typid)
        }
    })
}

/// [`deform`] without a catalog, for built-in column types.
pub fn deform_builtin(d: &Datum) -> Result<Record> {
    deform_with(d, &|_, ids| ids.iter().map(|&t| builtin_attr(t)).collect())
}
