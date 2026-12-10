//! Comparison by a type's btree opclass (typcache.c `lookup_type_cache`
//! with `TYPECACHE_CMP_PROC`): the one path for index builds and scans,
//! partition bounds and routing, and record/array comparison.
//!
//! A support function that needs the type's catalog rows (rowtypes.c
//! `btrecordcmp`, rangetypes.c `range_cmp`, enum.c `enum_cmp`, arrayfuncs.c
//! `btarraycmp`) is resolved here into a [`Support`] that owns what it
//! needs (column types, enum sort order, the range subtype's comparison),
//! so it can sit in a btree descriptor or a partition key.

use crate::CatalogSnapshot;
use crate::pseudo::RECORD;
use crate::record::{Record, RecordTypes, RowDesc, deform_with, lookup_record, row_desc};
use errors::{Result, error, sqlstate};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;
use storage::Oid;
use types::array::{self, Array, Elem};
use types::range::{Canonical, RangeInfo};
use types::{Datum, Support};

/// `BTREE_AM_OID`, `HASH_AM_OID`.
pub const BTREE_AM: Oid = 403;
pub const HASH_AM: Oid = 405;

/// The element hashes of an array combined (`hash_array_extended`).
fn combine_hashes<'a>(
    start: u64,
    items: impl Iterator<Item = Option<&'a Datum>>,
    h: &Support,
    seed: &Datum,
) -> Result<Datum> {
    let mut result = start;
    for it in items {
        let eh = match it {
            None => 0,
            Some(v) => h.call(&[v.clone(), seed.clone()])?.as_i64() as u64,
        };
        result = (result << 5).wrapping_sub(result).wrapping_add(eh);
    }
    Ok(Datum::from_i64(result as i64))
}

/// How [`record_compare`] compares two records.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecordMode {
    /// `record_cmp` (`btrecordcmp`): column by column with each type's btree
    /// comparison.
    Cmp,
    /// `record_eq`: 0 if equal, 1 if not (NULLs equal only NULLs).
    Eq,
    /// `record_image_cmp`: by the columns' stored bytes.
    Image,
}

fn no_type(t: Oid) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "cache lookup failed for type %u", t
    )
}

/// `format_type_be` for the types a comparison error names (built-in
/// ones; others show their OID).
fn type_name(t: Oid) -> String {
    use types::typoid::*;
    match t {
        BOOL => "boolean",
        INT2 => "smallint",
        INT4 => "integer",
        INT8 => "bigint",
        TEXT => "text",
        FLOAT4 => "real",
        FLOAT8 => "double precision",
        705 => "unknown",
        _ => return t.to_string(),
    }
    .into()
}

/// `datumImageEq`'s order: a by-value column's word, else the stored bytes
/// (the length breaks ties after the common prefix).
fn image_cmp(a: &Datum, b: &Datum) -> i32 {
    let o = match (a, b) {
        (Datum::ByVal(x), Datum::ByVal(y)) => x.cmp(y),
        _ => a.as_bytes().cmp(b.as_bytes()),
    };
    o as i32
}

/// rowtypes.c `record_cmp` / `record_eq` / `record_image_cmp` over two
/// deformed records. `cmp_of` is the btree comparison of a column type.
// matches src/backend/utils/adt/rowtypes.c record_cmp
pub fn record_compare(
    r1: &Record,
    r2: &Record,
    mode: RecordMode,
    cmp_of: &dyn Fn(Oid) -> Result<Support>,
) -> Result<i32> {
    let eq = mode == RecordMode::Eq;
    let (n1, n2) = (r1.desc.len(), r2.desc.len());
    let (mut i1, mut i2, mut j) = (0, 0, 0);
    let mut result = 0;
    while i1 < n1 || i2 < n2 {
        if i1 < n1 && r1.desc[i1].typid == 0 {
            i1 += 1;
            continue;
        }
        if i2 < n2 && r2.desc[i2].typid == 0 {
            i2 += 1;
            continue;
        }
        if i1 >= n1 || i2 >= n2 {
            break;
        }
        let (t1, t2) = (r1.desc[i1].typid, r2.desc[i2].typid);
        if t1 != t2 {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "cannot compare dissimilar column types %s and %s at record column %d",
                type_name(t1),
                type_name(t2),
                j + 1
            ));
        }
        match (&r1.vals[i1], &r2.vals[i2]) {
            (None, None) => {}
            (None, _) => {
                result = 1;
                break;
            }
            (_, None) => {
                result = if eq { 1 } else { -1 };
                break;
            }
            (Some(x), Some(y)) => {
                let c = if mode == RecordMode::Image {
                    image_cmp(x, y)
                } else {
                    cmp_of(t1)?.compare(x, y)?
                };
                if c != 0 {
                    result = if eq { 1 } else { c.signum() };
                    break;
                }
            }
        }
        i1 += 1;
        i2 += 1;
        j += 1;
    }
    if result == 0 && (i1 != n1 || i2 != n2) {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "cannot compare record types with different numbers of columns"
        ));
    }
    Ok(result)
}

/// What comparing and hashing records of any type needs without the
/// catalog (see `record_dir`): every named composite type's columns, the
/// blessed anonymous row types, and each other column type's comparison
/// and hash function.
#[derive(Default)]
pub struct RecordDir {
    composites: HashMap<Oid, RowDesc>,
    records: Arc<RecordTypes>,
    cmps: HashMap<Oid, Support>,
    hashes: HashMap<Oid, Support>,
    /// Domains over composite types.
    row_domains: std::collections::HashSet<Oid>,
    /// Array types whose elements are rows (composites or domains over
    /// them), by array type: the element.
    row_arrays: HashMap<Oid, Elem>,
    /// Type names, for errors.
    names: HashMap<Oid, String>,
}

impl RecordDir {
    /// `lookup_rowtype_tupdesc` + `heap_deform_tuple`.
    pub fn deform(&self, d: &Datum) -> Result<Record> {
        deform_with(d, &|typid, typmod| {
            if typid == RECORD {
                lookup_record(&self.records, typmod)
            } else {
                (self.composites.get(&typid).cloned()).ok_or_else(crate::record::corrupt)
            }
        })
    }

    /// Whether values of `t` are rows.
    pub fn is_row(&self, t: Oid) -> bool {
        t == RECORD || self.composites.contains_key(&t) || self.row_domains.contains(&t)
    }

    /// Whether `t` is an array type of rows.
    pub fn is_row_array(&self, t: Oid) -> bool {
        self.row_arrays.contains_key(&t)
    }

    /// The element of an array of rows (by the element type in its
    /// header), `None` for other arrays.
    pub fn row_elem(&self, a: &Datum) -> Option<Elem> {
        let t = array::elemtype(a.as_bytes());
        if t == RECORD {
            return Some(Elem {
                typ: RECORD,
                len: -1,
                byval: false,
                align: b'd',
                delim: b',',
            });
        }
        self.row_arrays.values().find(|e| e.typ == t).cloned()
    }

    /// The btree comparison of column type `t`.
    fn cmp_of(self: &Arc<Self>, t: Oid, mode: RecordMode) -> Result<Support> {
        if let Some(s) = self.cmps.get(&t) {
            return Ok(s.clone());
        }
        if self.is_row(t) {
            return Ok(dir_record_support(self.clone(), mode));
        }
        if self.row_arrays.contains_key(&t) {
            let dir = self.clone();
            return Ok(Support::cmp(move |a, b| {
                dir.compare_row_arrays(a, b, mode).map(|o| o as i32)
            }));
        }
        Err(error!(
            sqlstate::UNDEFINED_FUNCTION,
            "could not identify a comparison function for type %s",
            self.name(t)
        ))
    }

    fn name(&self, t: Oid) -> String {
        self.names.get(&t).cloned().unwrap_or_else(|| t.to_string())
    }

    /// rowtypes.c `hash_record` of `d`.
    // matches src/backend/utils/adt/rowtypes.c hash_record
    pub fn hash_record(&self, d: &Datum) -> Result<u32> {
        let r = self.deform(d)?;
        let mut result: u32 = 0;
        for (at, v) in r.desc.iter().zip(&r.vals).filter(|(at, _)| at.typid != 0) {
            let eh = match v {
                None => 0,
                Some(v) if self.is_row(at.typid) => self.hash_record(v)?,
                Some(v) if self.row_arrays.contains_key(&at.typid) => self.hash_row_array(v)?,
                Some(v) => match self.hashes.get(&at.typid) {
                    Some(h) => h.call(std::slice::from_ref(v))?.as_i32() as u32,
                    None => {
                        return Err(error!(
                            sqlstate::UNDEFINED_FUNCTION,
                            "could not identify a hash function for type %s",
                            self.name(at.typid)
                        ));
                    }
                },
            };
            result = (result << 5).wrapping_sub(result).wrapping_add(eh);
        }
        Ok(result)
    }

    /// arrayfuncs.c `hash_array` of an array of rows.
    pub fn hash_row_array(&self, a: &Datum) -> Result<u32> {
        let e = self.row_elem(a).ok_or_else(crate::record::corrupt)?;
        let x = Array::decode(a.as_bytes(), &e)?;
        let mut r: u32 = 1;
        for it in &x.items {
            let eh = match it {
                None => 0,
                Some(v) => self.hash_record(v)?,
            };
            r = (r << 5).wrapping_sub(r).wrapping_add(eh);
        }
        Ok(r)
    }

    /// `record_cmp` (or `record_eq` / `record_image_cmp` by `mode`).
    pub fn compare(self: &Arc<Self>, a: &Datum, b: &Datum, mode: RecordMode) -> Result<i32> {
        let (r1, r2) = (self.deform(a)?, self.deform(b)?);
        record_compare(&r1, &r2, mode, &|t| self.cmp_of(t, mode))
    }

    /// `array_cmp` of two arrays of rows (`record_cmp` per element).
    pub fn compare_row_arrays(
        self: &Arc<Self>,
        a: &Datum,
        b: &Datum,
        mode: RecordMode,
    ) -> Result<Ordering> {
        let e = self.row_elem(a).ok_or_else(crate::record::corrupt)?;
        array_cmp_with(a, b, &e, &|x, y| self.compare(x, y, mode))
    }
}

/// `record_cmp` over all types, finding each record's columns from its
/// header (a composite type's, or a blessed record's).
fn dir_record_support(dir: Arc<RecordDir>, mode: RecordMode) -> Support {
    Support::cmp(move |a, b| dir.compare(a, b, mode))
}

/// `array_cmp` with the element type's comparison.
// matches src/backend/utils/adt/arrayfuncs.c array_cmp
pub fn array_cmp_with(
    a: &Datum,
    b: &Datum,
    elem: &Elem,
    cmp: &dyn Fn(&Datum, &Datum) -> Result<i32>,
) -> Result<Ordering> {
    let (t1, t2) = (array::elemtype(a.as_bytes()), array::elemtype(b.as_bytes()));
    if t1 != t2 {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "cannot compare arrays of different element types"
        ));
    }
    let x = Array::decode(a.as_bytes(), elem)?;
    let y = Array::decode(b.as_bytes(), elem)?;
    array::cmp_items(&x, &y, cmp)
}

// matches src/backend/utils/adt/enum.c enum_cmp
fn enum_cmp_of(order: HashMap<Oid, f32>) -> Support {
    Support::cmp(move |a, b| {
        let (a, b) = (a.as_oid(), b.as_oid());
        if a == b {
            return Ok(0);
        }
        let key = |o: Oid| {
            order.get(&o).copied().ok_or_else(|| {
                error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "invalid internal value for enum: %u", o
                )
            })
        };
        Ok(key(a)?.total_cmp(&key(b)?) as i32)
    })
}

impl CatalogSnapshot {
    /// The comparison function (btree support function 1) of the default
    /// btree operator class of `typid` (`TYPECACHE_CMP_PROC`), taking and
    /// returning like `BTORDER_PROC` (see [`Support::compare`]).
    pub fn type_cmp(&self, typid: Oid) -> Result<Support> {
        // recurses through composite, array and range column types
        errors::check_stack_depth()?;
        let t = self.base_type(typid);
        // strings and jsonb nested in arrays and rows compare like top-level
        // ones in a database storing another encoding (P1-350b: the stored
        // bytes, through collated_builtin / support)
        let enc = types::mb::stored_differently(self.encoding());
        let coll = (self.typ(t).filter(|_| enc)).map_or(0, |ty| ty.typcollation);
        if let Some(o) = array::elem_ops(t).filter(|_| !enc) {
            return Ok(Support::from(o.cmp));
        }
        let none = || {
            error!(
                sqlstate::UNDEFINED_FUNCTION,
                "could not identify a comparison function for type %s",
                self.typ(typid).map_or(String::new(), |t| t.typname.clone())
            )
        };
        let opc = self
            .default_opclass(t, BTREE_AM)?
            .and_then(|o| self.opclass(o))
            .ok_or_else(none)?;
        let p = self
            .amproc(opc.opcfamily, opc.opcintype, opc.opcintype, 1)
            .ok_or_else(none)?;
        if let Some(s) = self.collated_builtin(p.amproc, coll) {
            return Ok(s);
        }
        self.cmp_support(p.amproc, t)?.ok_or_else(none)
    }

    /// The implementation of comparison function `proc` for values of
    /// `typid`: a built-in as is, one that needs the type's catalog rows
    /// resolved against `typid`. `None` if there is none.
    pub fn cmp_support(&self, proc: Oid, typid: Oid) -> Result<Option<Support>> {
        let Some(p) = self.proc(proc) else {
            return Ok(None);
        };
        let t = self.base_type(typid);
        Ok(match p.prosrc.as_str() {
            "btrecordcmp" => Some(self.record_cmp_support(t, RecordMode::Cmp)?),
            "btrecordimagecmp" => Some(self.record_cmp_support(t, RecordMode::Image)?),
            "btarraycmp" => Some(self.array_cmp_support(t)?),
            "enum_cmp" => Some(self.enum_cmp_support(t)),
            "range_cmp" => Some(self.range_cmp_support(t, false)?),
            "multirange_cmp" => Some(self.range_cmp_support(t, true)?),
            _ => self.support(proc),
        })
    }

    /// Comparison function `proc` when the type isn't known (sort keys name
    /// only the support function): for the ones that need the catalog, a
    /// comparison that finds the type from the values themselves (an enum
    /// label's `pg_enum` row, the type OID in a range, array or record
    /// header), against tables built here for every such type. `None` for
    /// any other function.
    pub fn cmp_support_any(&self, proc: Oid) -> Result<Option<Support>> {
        let Some(p) = self.proc(proc) else {
            return Ok(None);
        };
        Ok(match p.prosrc.as_str() {
            "enum_cmp" => {
                let order: HashMap<Oid, f32> = (self.rows.enums.iter())
                    .map(|e| (e.oid, e.enumsortorder))
                    .collect();
                Some(enum_cmp_of(order))
            }
            "range_cmp" | "multirange_cmp" => {
                let multi = p.prosrc == "multirange_cmp";
                let mut tab = HashMap::new();
                for r in self.rows.range.iter() {
                    let t = if multi { r.rngmultitypid } else { r.rngtypid };
                    if let Ok(s) = self.range_cmp_support(t, multi) {
                        tab.insert(t, s);
                    }
                }
                Some(Support::cmp(move |a, b| {
                    let t = if multi {
                        types::multirange::multirange_typid(a.as_bytes())
                    } else {
                        types::range::range_typid(a.as_bytes())
                    };
                    match tab.get(&t) {
                        Some(s) => s.compare(a, b),
                        None => Err(error!(
                            sqlstate::INTERNAL_ERROR,
                            "type %u is not a range type", t
                        )),
                    }
                }))
            }
            "btarraycmp" => self.array_any_support()?,
            "btrecordcmp" | "btrecordimagecmp" => {
                let mode = if p.prosrc == "btrecordcmp" {
                    RecordMode::Cmp
                } else {
                    RecordMode::Image
                };
                Some(dir_record_support(self.record_dir(), mode))
            }
            _ => None,
        })
    }

    /// Whether comparing values of `t` involves rows (a composite, a
    /// domain over one, arrays or ranges of them).
    fn involves_rows(&self, t: Oid) -> bool {
        let b = self.base_type(t);
        let Some(ty) = self.typ(b) else {
            return false;
        };
        if b == RECORD || ty.typtype == b'c' {
            return true;
        }
        if ty.typtype == b'r' {
            return self
                .range(b)
                .is_some_and(|r| self.involves_rows(r.rngsubtype));
        }
        if ty.typtype == b'm' {
            let r = self.get_multirange_range(b);
            return self
                .range(r)
                .is_some_and(|r| self.involves_rows(r.rngsubtype));
        }
        ty.typcategory == b'A' && ty.typelem != 0 && self.involves_rows(ty.typelem)
    }

    /// Every record a comparison or hash could meet: every composite
    /// type's columns, the blessed records, and every other type's
    /// comparison and hash function. Built once per snapshot.
    pub fn record_dir(&self) -> Arc<RecordDir> {
        self.record_dir
            .get_or_init(|| {
                // Nothing here may come back to `record_dir` (a row type's
                // comparison does): those types are resolved by the dir.
                let mut d = RecordDir {
                    records: self.rows.record_types.clone(),
                    ..RecordDir::default()
                };
                for t in self.rows.typ.iter() {
                    d.names.insert(t.oid, t.typname.clone());
                    if t.typtype == b'c' {
                        if let Ok(desc) = row_desc(self, t.oid) {
                            d.composites.insert(t.oid, desc);
                        }
                        continue;
                    }
                    if t.typtype == b'p' {
                        continue;
                    }
                    if self.involves_rows(t.oid) {
                        let b = self.typ(self.base_type(t.oid));
                        if b.is_some_and(|b| b.typtype == b'c') {
                            d.row_domains.insert(t.oid);
                        } else if let Some(b) = b.filter(|b| b.typcategory == b'A')
                            && let Ok(e) = self.elem_of(b.typelem)
                        {
                            d.row_arrays.insert(t.oid, e);
                        }
                        // ponytail: ranges over rows aren't compared here
                        continue;
                    }
                    if let Ok(s) = self.type_cmp(t.oid) {
                        d.cmps.insert(t.oid, s);
                    }
                    if let Some(h) = self.type_hash(t.oid) {
                        d.hashes.insert(t.oid, h);
                    }
                }
                // anyarray columns (pg_stats): by the array's own element type
                d.cmps.insert(2277, self.array_any_cmp(false));
                Arc::new(d)
            })
            .clone()
    }

    /// `btarraycmp` finding the element type from each array.
    fn array_any_support(&self) -> Result<Option<Support>> {
        Ok(Some(self.array_any_cmp(true)))
    }

    /// `btarraycmp` finding the element type from each array; `rows`:
    /// arrays of rows too.
    fn array_any_cmp(&self, rows: bool) -> Support {
        let mut tab = HashMap::new();
        for t in self.rows.typ.iter() {
            if t.typcategory == b'A'
                && t.typelem != 0
                && array::elem_ops(t.typelem).is_none()
                && !self.involves_rows(t.typelem)
                && let Ok(s) = self.array_cmp_support(t.oid)
            {
                tab.insert(t.typelem, s);
            }
        }
        let dir = rows.then(|| self.record_dir());
        // strings and jsonb by their stored bytes (P1-350b)
        let enc = Some(self.encoding())
            .filter(|e| types::mb::stored_differently(e))
            .and_then(|e| types::encoded_array("btarraycmp", e));
        Support::cmp(move |a, b| {
            if let Some(d) = &dir
                && d.row_elem(a).is_some()
            {
                return d
                    .compare_row_arrays(a, b, RecordMode::Cmp)
                    .map(|o| o as i32);
            }
            match tab.get(&array::elemtype(a.as_bytes())) {
                Some(s) => s.compare(a, b),
                None => match &enc {
                    Some(e) => e.compare(a, b),
                    None => array::array_cmp(a, b).map(|o| o as i32),
                },
            }
        })
    }

    /// `enum_larger` / `enum_smaller` by `enumsortorder` (the transition
    /// functions of `max` and `min`).
    pub fn enum_minmax_support(&self, larger: bool) -> Support {
        let cmp = self.enum_cmp_all();
        Support::new(move |a| {
            let c = cmp.compare(&a[0], &a[1])?;
            Ok(if (c >= 0) == larger {
                a[0].clone()
            } else {
                a[1].clone()
            })
        })
    }

    fn enum_cmp_all(&self) -> Support {
        enum_cmp_of(
            self.rows
                .enums
                .iter()
                .map(|e| (e.oid, e.enumsortorder))
                .collect(),
        )
    }

    /// The hash function (hash support function 1) of the default hash
    /// operator class of `typid`, if it has one and it is a built-in.
    pub fn type_hash(&self, typid: Oid) -> Option<Support> {
        let t = self.base_type(typid);
        let opc = self.default_opclass(t, HASH_AM).ok()??;
        let opc = self.opclass(opc)?;
        let p = self.amproc(opc.opcfamily, opc.opcintype, opc.opcintype, 1)?;
        self.support(p.amproc)
    }

    /// The extended hash function (hash support function 2) of the default
    /// hash operator class of `typid` (`TYPECACHE_HASH_EXTENDED_PROC`):
    /// `(value, seed int8) -> int8`.
    pub fn type_hash_extended(&self, typid: Oid) -> Result<Support> {
        let t = self.base_type(typid);
        let none = || {
            error!(
                sqlstate::UNDEFINED_FUNCTION,
                "could not identify an extended hash function for type %s",
                self.typ(typid).map_or(String::new(), |t| t.typname.clone())
            )
        };
        let opc = self
            .default_opclass(t, HASH_AM)?
            .and_then(|o| self.opclass(o))
            .ok_or_else(none)?;
        let p = self
            .amproc(opc.opcfamily, opc.opcintype, opc.opcintype, 2)
            .ok_or_else(none)?;
        self.hash_support(p.amproc, t)?.ok_or_else(none)
    }

    /// The implementation of extended hash function `proc` for values of
    /// `typid`; see [`cmp_support`](Self::cmp_support).
    pub fn hash_support(&self, proc: Oid, typid: Oid) -> Result<Option<Support>> {
        let Some(p) = self.proc(proc) else {
            return Ok(None);
        };
        let t = self.base_type(typid);
        Ok(match p.prosrc.as_str() {
            // matches src/backend/utils/adt/arrayfuncs.c hash_array_extended
            "hash_array_extended" => {
                let et = self.typ(t).map_or(0, |t| t.typelem);
                let (e, h) = (self.elem_of(et)?, self.type_hash_extended(et)?);
                Some(Support::new(move |a| {
                    let x = Array::decode(a[0].as_bytes(), &e)?;
                    combine_hashes(1, x.items.iter().map(|v| v.as_ref()), &h, &a[1])
                }))
            }
            // matches src/backend/utils/adt/rowtypes.c hash_record_extended
            "hash_record_extended" if t != RECORD => {
                let desc = row_desc(self, t)?;
                let hs: Vec<Option<Support>> = (desc.attrs.iter())
                    .map(|a| {
                        (a.typid != 0)
                            .then(|| self.type_hash_extended(a.typid))
                            .transpose()
                    })
                    .collect::<Result<_>>()?;
                Some(Support::new(move |a| {
                    let r = deform_with(&a[0], &|_, _| Ok(desc.clone()))?;
                    let mut result: u64 = 0;
                    for (v, h) in r.vals.iter().zip(&hs) {
                        let Some(h) = h else { continue };
                        let eh = match v {
                            None => 0,
                            Some(v) => h.call(&[v.clone(), a[1].clone()])?.as_i64() as u64,
                        };
                        result = (result << 5).wrapping_sub(result).wrapping_add(eh);
                    }
                    Ok(Datum::from_i64(result as i64))
                }))
            }
            // matches src/backend/utils/adt/enum.c hashenumextended
            "hashenumextended" => Some(Support::new(|a| {
                Ok(Datum::from_i64(types::hashfn::hash_bytes_extended(
                    &a[0].as_oid().to_le_bytes(),
                    a[1].as_i64() as u64,
                ) as i64))
            })),
            _ => self.support(proc),
        })
    }

    /// `record_cmp` etc. for composite type `t` (or `record`).
    fn record_cmp_support(&self, _t: Oid, mode: RecordMode) -> Result<Support> {
        Ok(dir_record_support(self.record_dir(), mode))
    }

    /// `btarraycmp` for array type `t`.
    fn array_cmp_support(&self, t: Oid) -> Result<Support> {
        let et = self.typ(t).map_or(0, |t| t.typelem);
        let e = self.elem_of(et)?;
        let cmp = self.type_cmp(et)?;
        Ok(Support::cmp(move |a, b| {
            array_cmp_with(a, b, &e, &|x, y| cmp.compare(x, y)).map(|o| o as i32)
        }))
    }

    /// The array element description of type `et`.
    pub fn elem_of(&self, et: Oid) -> Result<Elem> {
        let t = self.typ(et).ok_or_else(|| no_type(et))?;
        Ok(Elem {
            typ: et,
            len: t.typlen,
            byval: t.typbyval,
            align: t.typalign,
            delim: t.typdelim,
        })
    }

    /// `enum_cmp`: by `enumsortorder`.
    fn enum_cmp_support(&self, t: Oid) -> Support {
        enum_cmp_of(self.enums_of(t).map(|e| (e.oid, e.enumsortorder)).collect())
    }

    /// `range_cmp` for range type `t` (`multi`: `multirange_cmp` for a
    /// multirange type).
    // matches src/backend/utils/adt/rangetypes.c range_cmp
    fn range_cmp_support(&self, t: Oid, multi: bool) -> Result<Support> {
        let rngtyp = if multi {
            self.get_multirange_range(t)
        } else {
            t
        };
        let r = self.range(rngtyp).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "type %u is not a range type", rngtyp
            )
        })?;
        let st = self
            .typ(r.rngsubtype)
            .ok_or_else(|| no_type(r.rngsubtype))?;
        let sub = match self.opclass(r.rngsubopc).filter(|_| r.rngsubopc != 0) {
            Some(o) => {
                let p = self.amproc(o.opcfamily, o.opcintype, o.opcintype, 1);
                let coll = r.rngcollation;
                match p.map(|p| match self.collated_builtin(p.amproc, coll) {
                    Some(f) => Ok(Some(f)),
                    None => self.cmp_support(p.amproc, r.rngsubtype),
                }) {
                    Some(s) => s?,
                    None => None,
                }
            }
            None => None,
        };
        let sub = match sub {
            Some(s) => s,
            None => self.type_cmp(r.rngsubtype)?,
        };
        let canonical = self
            .proc(r.rngcanonical)
            .and_then(|p| Canonical::from_prosrc(&p.prosrc))
            .unwrap_or(Canonical::None);
        let (typid, elem, storage) = (
            rngtyp,
            Elem {
                typ: r.rngsubtype,
                len: st.typlen,
                byval: st.typbyval,
                align: st.typalign,
                delim: st.typdelim,
            },
            st.typstorage,
        );
        Ok(Support::cmp(move |a, b| {
            let c = |x: &Datum, y: &Datum| sub.compare(x, y);
            let info = RangeInfo {
                typid,
                elem,
                storage,
                cmp: &c,
                canonical,
                hash: None,
            };
            if multi {
                let (x, y) = (
                    types::multirange::decode(a.as_bytes(), &info)?,
                    types::multirange::decode(b.as_bytes(), &info)?,
                );
                types::multirange::multirange_cmp(&info, &x, &y)
            } else {
                let (x, y) = (
                    types::range::Range::decode(a.as_bytes(), &info)?,
                    types::range::Range::decode(b.as_bytes(), &info)?,
                );
                types::range::range_cmp(&info, &x, &y)
            }
        }))
    }
}
