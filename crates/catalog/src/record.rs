//! Composite datums (htup_details.h `DatumTupleFields`, heaptuple.c
//! `heap_form_tuple` / `heap_tuple_set_datum` / `heap_datum_check`,
//! typcache.c `lookup_rowtype_tupdesc`), stock's on-disk format.
//!
//! A composite `Datum` holds the bytes of a stock composite datum after
//! its 4-byte varlena header (`datum_len_`): `datum_typmod`,
//! `datum_typeid`, `t_ctid`, the rest of the tuple header, then the null
//! bitmap and the column data (offsets are a heap tuple's minus 4).
//! `t_infomask` has `HEAP_IS_DATUM`. A named composite carries the
//! attribute version (README.attver.md) of its last column: the low half
//! in `datum_typmod`, the high half in `t_ctid`'s block, offset
//! `VersionedDatumOffsetNumber`. An anonymous `record` carries the typmod
//! of its blessed column list ([`RecordTypes`]) and an invalid `t_ctid`.

use crate::CatalogSnapshot;
use crate::pseudo::RECORD;
use errors::{PgError, Result, error, sqlstate};
use storage::Oid;
pub use storage::heap::RecordTypes;
use storage::heap::{
    Attr, HEADER_LEN, HEAP_XMAX_COMMITTED, HEAP_XMAX_INVALID, HeapTuple,
};
use types::Datum;

/// `HEAP_IS_DATUM`.
pub const HEAP_IS_DATUM: u16 = HEAP_XMAX_COMMITTED | HEAP_XMAX_INVALID;
/// `VersionedDatumOffsetNumber` (itemptr.h).
const VERSIONED_DATUM_OFFSET: u16 = 0xfffc;

/// A row type's columns (dropped ones as `typid` 0) and, for a named
/// composite, each column's attribute version (`pg_attver`).
#[derive(Clone, Debug, Default)]
pub struct RowDesc {
    pub attrs: Vec<Attr>,
    pub versions: Vec<u64>,
}

impl RowDesc {
    /// `TupleDescGetVersion`: the last column's version.
    fn version(&self) -> u64 {
        self.versions.last().copied().unwrap_or(0)
    }

    /// The header of composites of named type `typid` formed with this
    /// descriptor (`heap_tuple_set_datum` with the descriptor's version).
    pub fn stamp(&self, typid: Oid) -> Stamp {
        Stamp {
            typid,
            typmod: -1,
            version: self.version(),
        }
    }

    /// Same descriptor version (`er_tupdesc_id` equal, as far as layouts go).
    pub fn same_version(&self, o: &RowDesc) -> bool {
        self.versions == o.versions
    }

    /// pl_exec.c `compatible_tupdescs`: may a tuple of `self` be stored
    /// as one of `dst`?
    // matches src/pl/plpgsql/src/pl_exec.c compatible_tupdescs
    pub fn compatible_with(&self, dst: &RowDesc) -> bool {
        self.attrs.len() == dst.attrs.len()
            && self.attrs.iter().zip(&dst.attrs).all(|(s, d)| {
                (s.typid == 0) == (d.typid == 0)
                    && if d.typid != 0 {
                        s.typid == d.typid
                    } else {
                        s.len == d.len && s.align == d.align
                    }
            })
    }
}

/// A deformed composite datum.
pub struct Record {
    pub typid: Oid,
    /// One entry per column, dropped ones included (`typid` 0).
    pub desc: Vec<Attr>,
    pub vals: Vec<Option<Datum>>,
}

/// What `heap_tuple_set_datum` writes into a composite datum's header.
#[derive(Clone, Copy, Debug)]
pub struct Stamp {
    pub typid: Oid,
    /// `record`: the blessed typmod; else the attribute version.
    typmod: i32,
    version: u64,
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

/// `attoptions_get_version`: the `pg_attver` attribute option, 0 if none.
pub fn attr_version(opts: Option<&[String]>) -> u64 {
    opts.into_iter()
        .flatten()
        .find_map(|o| o.strip_prefix("pg_attver="))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

fn not_composite(cat: &CatalogSnapshot, typid: Oid) -> PgError {
    error!(
        sqlstate::WRONG_OBJECT_TYPE,
        "type %s is not composite",
        cat.typ(typid).map_or("???", |t| t.typname.as_str())
    )
}

/// The columns and attribute versions of named composite type `typid`.
pub fn row_desc(cat: &CatalogSnapshot, typid: Oid) -> Result<RowDesc> {
    let relid = cat.typ(typid).map_or(0, |t| t.typrelid);
    if relid == 0 {
        return Err(not_composite(cat, typid));
    }
    let cols = cat.columns(relid);
    Ok(RowDesc {
        attrs: cols
            .iter()
            .map(|a| {
                let mut at = a.attr();
                if a.attisdropped {
                    at.typid = 0;
                }
                at
            })
            .collect(),
        versions: cols
            .iter()
            .map(|a| attr_version(a.attoptions.as_deref()))
            .collect(),
    })
}

/// The columns of composite type `typid`, dropped ones as `typid` 0.
pub fn named_desc(cat: &CatalogSnapshot, typid: Oid) -> Result<Vec<Attr>> {
    Ok(row_desc(cat, typid)?.attrs)
}

/// `lookup_rowtype_tupdesc` from a blessed-record registry.
pub fn lookup_record(records: &RecordTypes, typmod: i32) -> Result<RowDesc> {
    match records.lookup(typmod) {
        Some(d) => Ok(RowDesc {
            attrs: d.to_vec(),
            versions: Vec::new(),
        }),
        None => Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "record type has not been registered"
        )),
    }
}

/// `lookup_rowtype_tupdesc`: a named composite type's columns, or the
/// blessed columns of anonymous record typmod `typmod`.
pub fn lookup_rowtype(cat: &CatalogSnapshot, typid: Oid, typmod: i32) -> Result<RowDesc> {
    if typid == RECORD {
        lookup_record(&cat.rows.record_types, typmod)
    } else {
        row_desc(cat, typid)
    }
}

/// The header of composites of type `typid` (a domain stands for its base
/// type) with columns `desc`: an anonymous record's columns (names
/// included) are blessed (`BlessTupleDesc`), a named type is stamped with
/// its current attribute version.
pub fn stamp(cat: &CatalogSnapshot, typid: Oid, desc: &[Attr]) -> Result<Stamp> {
    let typid = cat.base_type(typid);
    if typid == RECORD {
        return Ok(Stamp {
            typid,
            typmod: cat.rows.record_types.bless(desc),
            version: 0,
        });
    }
    let d = row_desc(cat, typid)?;
    Ok(Stamp {
        typid,
        typmod: -1,
        version: d.version(),
    })
}

/// `heap_form_tuple` of `vals` (columns `desc`) as a composite datum with
/// header `st` (`heap_tuple_set_datum`). The values are plain (detoasted),
/// so the datum needs no `toast_flatten_tuple_to_datum`.
pub fn form(st: &Stamp, desc: &[Attr], vals: &[Option<Datum>]) -> Result<Datum> {
    form_datum(st, desc, vals, false)
}

/// [`form`], `whole_row` for a table's whole-row value (see
/// `storage::heap::form_datum_tuple`).
pub fn form_datum(
    st: &Stamp,
    desc: &[Attr],
    vals: &[Option<Datum>],
    whole_row: bool,
) -> Result<Datum> {
    let mut t = storage::heap::form_datum_tuple(desc, vals, whole_row)?;
    t[8..12].copy_from_slice(&st.typid.to_le_bytes());
    if st.typid == RECORD {
        t[4..8].copy_from_slice(&st.typmod.to_le_bytes());
        // ItemPointerSetInvalid
        t[12..18].copy_from_slice(&[0xff, 0xff, 0xff, 0xff, 0, 0]);
    } else {
        // HeapTupleHeaderSetVersion
        t[4..8].copy_from_slice(&(st.version as u32).to_le_bytes());
        let hi = (st.version >> 32) as u32;
        t[12..14].copy_from_slice(&((hi >> 16) as u16).to_le_bytes());
        t[14..16].copy_from_slice(&(hi as u16).to_le_bytes());
        t[16..18].copy_from_slice(&VERSIONED_DATUM_OFFSET.to_le_bytes());
    }
    let im = u16::from_le_bytes([t[20], t[21]]) | HEAP_IS_DATUM;
    t[20..22].copy_from_slice(&im.to_le_bytes());
    Ok(Datum::from_bytes(&t[4..]))
}

/// [`stamp`] and [`form`] in one.
pub fn form_as(
    cat: &CatalogSnapshot,
    typid: Oid,
    desc: &[Attr],
    vals: &[Option<Datum>],
) -> Result<Datum> {
    form(&stamp(cat, typid, desc)?, desc, vals)
}

pub fn corrupt() -> PgError {
    error!(sqlstate::DATA_CORRUPTED, "invalid record value")
}

/// The type OID in a composite datum's header.
pub fn type_of(d: &Datum) -> Option<Oid> {
    let b = d.as_bytes();
    (b.len() >= HEADER_LEN - 4).then(|| u32::from_le_bytes([b[4], b[5], b[6], b[7]]))
}

/// A composite datum's type OID and typmod.
pub fn type_and_typmod(d: &Datum) -> Option<(Oid, i32)> {
    let b = d.as_bytes();
    (b.len() >= HEADER_LEN - 4).then(|| {
        (
            u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            i32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        )
    })
}

/// The row type of a composite datum from its header's type OID and typmod.
pub type DescOf<'a> = &'a dyn Fn(Oid, i32) -> Result<RowDesc>;

/// `heap_datum_check`: may a datum of `natts` columns stamped `version`
/// be deformed with `d`? (`datum_attribute_version_ok`)
// matches src/backend/access/common/heaptuple.c heap_datum_check
fn check_version(d: &RowDesc, natts: usize, version: u64) -> Result<()> {
    let desc_version = d.version();
    if version == desc_version || natts == 0 {
        return Ok(());
    }
    let cmp = if d.versions.len() > natts {
        d.versions[natts - 1]
    } else {
        desc_version
    };
    if version == cmp {
        return Ok(());
    }
    let e = if version < cmp {
        error!(
            sqlstate::DATUM_VERSION_MISMATCH,
            "row type of datum tuple was altered after the datum's creation"
        )
    } else {
        error!(
            sqlstate::DATUM_VERSION_MISMATCH,
            "using outdated tuple descriptor when deforming row type"
        )
    };
    Err(e.hint("See server log for additional details.", vec![]))
}

/// `composite_type_mismatch`: what a datum version mismatch does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mismatch {
    #[default]
    Error,
    Warn,
    Disabled,
}

impl Mismatch {
    /// From the GUC's value.
    pub fn from_guc(v: Option<&str>) -> Mismatch {
        match v {
            Some("warn") => Mismatch::Warn,
            Some("disabled") => Mismatch::Disabled,
            _ => Mismatch::Error,
        }
    }
}

/// `DatumGetHeapTupleHeader` + `heap_deform_tuple` of a composite datum
/// with the row type `desc_of` finds for its header.
pub fn deform_with(d: &Datum, desc_of: DescOf) -> Result<Record> {
    deform_mode(d, desc_of, Mismatch::Error).map(|(r, _)| r)
}

/// [`deform_with`] under `composite_type_mismatch` = `mode`; with `warn`
/// the mismatch comes back as a WARNING to report.
pub fn deform_mode(
    d: &Datum,
    desc_of: DescOf,
    mode: Mismatch,
) -> Result<(Record, Option<PgError>)> {
    let mut warning = None;
    let b = d.as_bytes();
    let (typid, typmod) = type_and_typmod(d).ok_or_else(corrupt)?;
    let mut tup = vec![0u8; 4];
    tup.extend_from_slice(b);
    let natts = (u16::from_le_bytes([tup[18], tup[19]]) & storage::heap::HEAP_NATTS_MASK) as usize;
    let infomask = u16::from_le_bytes([tup[20], tup[21]]);
    let rd = desc_of(typid, typmod)?;
    if typid != RECORD && mode != Mismatch::Disabled {
        // An unmarked (pre-versioning) datum counts as version 0; a marked
        // one whose t_ctid isn't a version isn't checked.
        let is_datum = infomask & HEAP_IS_DATUM == HEAP_IS_DATUM;
        let versioned = u16::from_le_bytes([tup[16], tup[17]]) == VERSIONED_DATUM_OFFSET;
        let checked = if !is_datum {
            check_version(&rd, natts, 0)
        } else if versioned {
            let hi = (u16::from_le_bytes([tup[12], tup[13]]) as u64) << 16
                | u16::from_le_bytes([tup[14], tup[15]]) as u64;
            let lo = u32::from_le_bytes([tup[4], tup[5], tup[6], tup[7]]) as u64;
            check_version(&rd, natts, hi << 32 | lo)
        } else {
            Ok(())
        };
        if let Err(mut e) = checked {
            if mode == Mismatch::Error {
                return Err(e);
            }
            e.severity = errors::Severity::Warning;
            warning = Some(e);
        }
    }
    let t = HeapTuple::parse(tup, (0, 0), 0)?;
    let vals = t.deform_with(&rd.attrs, &mut |_| {
        Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "out-of-line TOAST values are not supported here"
        ))
    })?;
    Ok((
        Record {
            typid,
            desc: rd.attrs,
            vals,
        },
        warning,
    ))
}

/// `lookup_rowtype_tupdesc` + `heap_deform_tuple`.
pub fn deform(cat: &CatalogSnapshot, d: &Datum) -> Result<Record> {
    deform_with(d, &|typid, typmod| lookup_rowtype(cat, typid, typmod))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int4(name: &str) -> Attr {
        Attr {
            name: name.into(),
            typid: 23,
            len: 4,
            byval: true,
            align: b'i',
            storage: b'p',
        }
    }

    #[test]
    fn header_and_versions() {
        let desc = vec![int4("a"), int4("b")];
        let vals = [Some(Datum::from_i32(7)), None];
        let rd = RowDesc {
            attrs: desc.clone(),
            versions: vec![5, 0x1_0000_0009],
        };
        let st = Stamp {
            typid: 99999,
            typmod: -1,
            version: 0x1_0000_0009,
        };
        let d = form(&st, &desc, &vals).unwrap();
        let b = d.as_bytes();
        // datum_typmod = low half, ctid = (block 1, 0xfffc), HEAP_IS_DATUM
        assert_eq!(&b[0..4], &9u32.to_le_bytes());
        assert_eq!(&b[8..14], &[0, 0, 1, 0, 0xfc, 0xff]);
        assert_eq!(
            u16::from_le_bytes([b[16], b[17]]) & HEAP_IS_DATUM,
            HEAP_IS_DATUM
        );
        let r = deform_with(&d, &|_, _| Ok(rd.clone())).unwrap();
        assert_eq!(r.vals, vals);
        // the type changed after the datum was formed
        let newer = RowDesc {
            versions: vec![5, 0x1_0000_000a],
            ..rd.clone()
        };
        let e = deform_with(&d, &|_, _| Ok(newer.clone())).err().unwrap();
        assert_eq!(e.code, sqlstate::DATUM_VERSION_MISMATCH);
        // a column added later: the datum's columns still match
        let added = RowDesc {
            attrs: vec![int4("a"), int4("b"), int4("c")],
            versions: vec![5, 0x1_0000_0009, 0x2_0000_0000],
        };
        let r = deform_with(&d, &|_, _| Ok(added.clone())).unwrap();
        assert_eq!(r.vals, [vals[0].clone(), None, None]);
        // anonymous records come from the registry
        let reg = RecordTypes::default();
        let m = reg.bless(&desc);
        assert_eq!(reg.bless(&desc), m);
        let st = Stamp {
            typid: RECORD,
            typmod: m,
            version: 0,
        };
        let d = form(&st, &desc, &vals).unwrap();
        let r = deform_with(&d, &|_, tm| lookup_record(&reg, tm)).unwrap();
        assert_eq!((r.desc, r.vals), (desc, vals.to_vec()));
        let bad = form(&Stamp { typmod: 7, ..st }, &[int4("a")], &[None]).unwrap();
        assert!(deform_with(&bad, &|_, tm| lookup_record(&reg, tm)).is_err());
    }
}
