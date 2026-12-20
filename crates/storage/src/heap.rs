//! Heap tuples: header and infomask bits (src/include/access/htup_details.h),
//! null bitmap and attribute deforming (src/backend/access/common/
//! heaptuple.c `heap_deform_tuple`, src/include/access/tupmacs.h
//! `align_fetch_then_add`), tuple forming (`heap_form_tuple`), visibility
//! (heapam_visibility.c), and a sequential scan.

use crate::clog::INVALID_XID;
use crate::page::{self, HEADER_SIZE, LP_NORMAL};
use crate::xact::{CommandId, Snapshot, Transaction};
use crate::{BLCKSZ, Cluster, Fork, Oid, RelFileLocator, TransactionId, u16_at, u32_at};
use errors::{PgError, Result, error, sqlstate};
use types::Datum;

/// Item pointer: (block, 1-based line pointer number) (`ItemPointerData`).
pub type Tid = (u32, u16);

/// `SizeofHeapTupleHeader` (offset of `t_bits`).
pub const HEADER_LEN: usize = 23;

// t_infomask
pub const HEAP_HASNULL: u16 = 0x0001;
pub const HEAP_HASVARWIDTH: u16 = 0x0002;
pub const HEAP_HASEXTERNAL: u16 = 0x0004;
pub const HEAP_XMAX_KEYSHR_LOCK: u16 = 0x0010;
pub const HEAP_COMBOCID: u16 = 0x0020;
pub const HEAP_XMAX_EXCL_LOCK: u16 = 0x0040;
pub const HEAP_XMAX_LOCK_ONLY: u16 = 0x0080;
pub const HEAP_XMIN_COMMITTED: u16 = 0x0100;
pub const HEAP_XMIN_INVALID: u16 = 0x0200;
pub const HEAP_XMIN_FROZEN: u16 = HEAP_XMIN_COMMITTED | HEAP_XMIN_INVALID;
pub const HEAP_XMAX_COMMITTED: u16 = 0x0400;
pub const HEAP_XMAX_INVALID: u16 = 0x0800;
pub const HEAP_XMAX_IS_MULTI: u16 = 0x1000;
pub const HEAP_UPDATED: u16 = 0x2000;
pub(crate) const HEAP_LOCK_MASK: u16 = HEAP_XMAX_EXCL_LOCK | HEAP_XMAX_KEYSHR_LOCK;
pub const HEAP_XMAX_SHR_LOCK: u16 = HEAP_LOCK_MASK;
pub const HEAP_XMAX_BITS: u16 = HEAP_XMAX_COMMITTED
    | HEAP_XMAX_INVALID
    | HEAP_XMAX_IS_MULTI
    | HEAP_LOCK_MASK
    | HEAP_XMAX_LOCK_ONLY;
pub const HEAP_MOVED: u16 = 0xC000;
// t_infomask2
pub const HEAP_NATTS_MASK: u16 = 0x07FF;
pub const HEAP_KEYS_UPDATED: u16 = 0x2000;
pub const HEAP_HOT_UPDATED: u16 = 0x4000;
pub const HEAP_ONLY_TUPLE: u16 = 0x8000;

/// One column of a tuple descriptor: the `pg_attribute` fields that
/// deforming (and later forming) needs.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Attr {
    pub name: String,
    pub typid: Oid,
    /// `attlen`: > 0 fixed, -1 varlena, -2 cstring.
    pub len: i16,
    pub byval: bool,
    /// `attalign`: `c`, `s`, `i` or `d`.
    pub align: u8,
    /// `attstorage`: `p`, `e`, `m` or `x` (only writers care).
    pub storage: u8,
}

/// The blessed anonymous row types (typcache.c `assign_record_type_typmod`
/// / `lookup_rowtype_tupdesc` for `RECORDOID`): a `record` datum's typmod
/// indexes its column descriptors here. Stock keeps one per backend (and
/// `SharedRecordTypmodRegistry` for parallel workers); this one is shared
/// by the whole cluster, so a typmod stays valid whatever snapshot or
/// session reads it. Entries are deduplicated and never removed.
// ponytail: grows with the distinct row shapes (column names and types,
// no typmods) ever blessed: ~60 B per shape + ~64 B per column, so 1M
// distinct 5-column shapes ~400 MB. Only apps that bless rows with
// generated column aliases get there (stock's per-backend cache grows the
// same way in a pooled backend); shapes shared by sessions are stored
// once here. Per-session registries plus a shared one for parallel
// query (SharedRecordTypmodRegistry) if such an app shows up.
#[derive(Debug, Default)]
pub struct RecordTypes(std::sync::Mutex<RecordTypesInner>);

type RecordTypesInner = (
    Vec<std::sync::Arc<[Attr]>>,
    std::collections::HashMap<std::sync::Arc<[Attr]>, i32>,
);

impl RecordTypes {
    /// `assign_record_type_typmod`: the typmod of row type `desc`.
    pub fn bless(&self, desc: &[Attr]) -> i32 {
        let mut g = self.0.lock().unwrap();
        if let Some(&m) = g.1.get(desc) {
            return m;
        }
        let d: std::sync::Arc<[Attr]> = desc.into();
        let m = g.0.len() as i32;
        g.0.push(d.clone());
        g.1.insert(d, m);
        m
    }
    /// The row type blessed as `typmod`.
    pub fn lookup(&self, typmod: i32) -> Option<std::sync::Arc<[Attr]>> {
        let g = self.0.lock().unwrap();
        usize::try_from(typmod)
            .ok()
            .and_then(|i| g.0.get(i).cloned())
    }
}

/// Where column `i` of `desc` starts in every tuple without NULLs, if it
/// is in the leading run of fixed-width columns (`attcacheoff`); see
/// [`HeapTuple::fixed_i32`].
pub fn fixed_start(desc: &[Attr], i: usize) -> Option<usize> {
    let mut off = 0usize;
    for (k, a) in desc.iter().enumerate().take_while(|(_, a)| a.len > 0) {
        let s = off.next_multiple_of(alignby(a.align));
        if k == i {
            return Some(s);
        }
        off = s + a.len as usize;
    }
    None
}

pub fn alignby(align: u8) -> usize {
    match align {
        b's' => 2,
        b'i' => 4,
        b'd' => 8,
        _ => 1,
    }
}

/// A heap tuple copied out of its page, or (`D = &[u8]`, from
/// [`HeapScan::current`]) a view of it in the scan's page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeapTuple<D = Vec<u8>> {
    /// Item pointer: (block, 1-based line pointer number).
    pub tid: (u32, u16),
    pub xmin: TransactionId,
    pub xmax: TransactionId,
    /// `t_cid` / `t_xvac` (`t_field3`).
    pub cid: u32,
    pub ctid: (u32, u16),
    pub infomask2: u16,
    pub infomask: u16,
    pub hoff: u8,
    /// The whole tuple, header included (`lp_len` bytes).
    pub data: D,
    /// `lp_off`, for error messages.
    lp_off: u16,
    /// The relation it was read from (set by scans and fetches): where
    /// `deform` finds the database whose TOAST tables it reads.
    pub rel: Option<RelFileLocator>,
}

/// `heap_form_tuple`: a tuple for `desc` from `values` (`None` = NULL),
/// header fields zero except natts, `t_hoff` and the HASNULL/HASVARWIDTH
/// bits; the inserter fills in xmin, cid, ctid and the xact bits.
/// Varlenas of packable columns (`attstorage != 'p'`) under 127 bytes get
/// a 1-byte header, as `fill_val` does. Values must be plain (no TOAST
/// pointers, which `Datum` can't hold anyway).
pub fn form_tuple(desc: &[Attr], values: &[Option<Datum>]) -> Result<Vec<u8>> {
    form_tuple_raw(desc, values, &[])
}

/// A composite datum's tuple. `whole_row` (ExecEvalWholeRowVar,
/// toast_build_flattened_tuple): out-of-line values are fetched, values
/// stored compressed (inline or out of line) stay compressed. Otherwise
/// (`heap_form_tuple` + HeapTupleHeaderGetDatum): inline compressed values
/// stay compressed unless one is out of line, when
/// toast_flatten_tuple_to_datum expands them all.
pub fn form_datum_tuple(
    desc: &[Attr],
    values: &[Option<Datum>],
    whole_row: bool,
) -> Result<Vec<u8>> {
    if !whole_row
        && values
            .iter()
            .any(|v| matches!(v, Some(Datum::Toasted(t)) if t.chunk_id.is_some()))
    {
        return form_tuple(desc, values);
    }
    let raw = crate::toast::kept_compressed(desc, values, whole_row)?;
    form_tuple_raw(desc, values, &raw)
}

/// [`form_tuple`] with some varlenas given as stored (compressed or
/// external), see [`fill_data`].
pub(crate) fn form_tuple_raw(
    desc: &[Attr],
    values: &[Option<Datum>],
    raw: &[Option<Vec<u8>>],
) -> Result<Vec<u8>> {
    assert_eq!(desc.len(), values.len(), "form_tuple: one value per column");
    if desc.len() > HEAP_NATTS_MASK as usize {
        return Err(error!(
            sqlstate::TOO_MANY_COLUMNS,
            "number of columns (%d) exceeds limit (%d)",
            desc.len(),
            HEAP_NATTS_MASK as i32
        ));
    }
    let hasnull = values.iter().any(Option::is_none);
    let bitmap = if hasnull { desc.len().div_ceil(8) } else { 0 };
    let hoff = (HEADER_LEN + bitmap).next_multiple_of(8);
    let mut t = vec![0u8; hoff];
    let infomask = fill_data(desc, values, raw, &mut t, hasnull.then_some(HEADER_LEN))?;
    t[18..20].copy_from_slice(&(desc.len() as u16).to_le_bytes());
    t[20..22].copy_from_slice(&infomask.to_le_bytes());
    t[22] = hoff as u8;
    Ok(t)
}

/// `heap_fill_tuple`: append the values of `desc` to `t` (whose data
/// starts at `t.len()`, a MAXALIGNed offset), setting bits in the null
/// bitmap at `bitmap` if given. Returns the HASNULL/HASVARWIDTH bits.
/// Index tuples (`index_form_tuple`) use it too.
///
/// `raw[i]` (if present and `Some`) replaces the value of varlena column
/// `i` with a stored varlena as is: a compressed one (4-byte header,
/// aligned) or an external pointer (unaligned), as TOAST makes them; the
/// value then only marks the column non-null.
pub(crate) fn fill_data(
    desc: &[Attr],
    values: &[Option<Datum>],
    raw: &[Option<Vec<u8>>],
    t: &mut Vec<u8>,
    bitmap: Option<usize>,
) -> Result<u16> {
    let hoff = t.len();
    let mut infomask = 0u16;
    for (i, (a, v)) in desc.iter().zip(values).enumerate() {
        let Some(v) = v else {
            infomask |= HEAP_HASNULL;
            continue;
        };
        if let Some(b) = bitmap {
            t[b + i / 8] |= 1 << (i % 8);
        }
        let pad = |t: &mut Vec<u8>| {
            let off = (t.len() - hoff).next_multiple_of(alignby(a.align));
            t.resize(hoff + off, 0);
        };
        if a.len > 0 {
            pad(t);
            match v {
                Datum::ByVal(w) => {
                    assert!(a.byval, "by-value datum for by-reference column {}", a.name);
                    t.extend_from_slice(&w.to_le_bytes()[..a.len as usize]);
                }
                _ => {
                    let b = v.as_bytes();
                    assert_eq!(
                        b.len(),
                        a.len as usize,
                        "wrong length for column {}",
                        a.name
                    );
                    t.extend_from_slice(b);
                }
            }
        } else if a.len == -1 {
            infomask |= HEAP_HASVARWIDTH;
            if let Some(Some(r)) = raw.get(i) {
                if r[0] == 0x01 {
                    infomask |= HEAP_HASEXTERNAL;
                } else {
                    pad(t);
                }
                t.extend_from_slice(r);
                continue;
            }
            let b = v.as_bytes();
            if a.storage != b'p' && types::varlena::can_make_short(b.len()) {
                types::varlena::write_short(t, b);
            } else {
                pad(t);
                if b.len() + 4 > types::varlena::MAX_SIZE {
                    return Err(error!(sqlstate::PROGRAM_LIMIT_EXCEEDED, "tuple is too big"));
                }
                types::varlena::write_4b(t, b);
            }
        } else {
            // cstring (-2): never aligned. Up to the first NUL: a name
            // stored as cstring (btree name_ops' opckeytype) is NUL-padded.
            infomask |= HEAP_HASVARWIDTH;
            let b = v.as_bytes();
            t.extend_from_slice(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]);
            t.push(0);
        }
    }
    Ok(infomask)
}

impl HeapTuple {
    /// Check and parse the header of a tuple found at `lp_off` on a page.
    pub fn parse(data: Vec<u8>, tid: (u32, u16), lp_off: u16) -> Result<HeapTuple> {
        let mut t = HeapTuple {
            tid,
            data,
            lp_off,
            ..HeapTuple::empty()
        };
        t.read_header()?;
        Ok(t)
    }

    /// A tuple to fill (no data, header fields zero).
    fn empty() -> HeapTuple {
        HeapTuple {
            tid: (0, 0),
            xmin: 0,
            xmax: 0,
            cid: 0,
            ctid: (0, 0),
            infomask2: 0,
            infomask: 0,
            hoff: 0,
            data: Vec::new(),
            lp_off: 0,
            rel: None,
        }
    }

    /// A view of this tuple (no copy).
    pub fn view(&self) -> HeapTuple<&[u8]> {
        self.with_data(&self.data[..])
    }
}

impl<'a> HeapTuple<&'a [u8]> {
    /// [`HeapTuple::parse`] of a tuple on a page, borrowing its bytes (no
    /// copy: pruning reads only headers).
    pub fn parse_ref(data: &'a [u8], tid: (u32, u16), lp_off: u16) -> Result<Self> {
        let mut t = HeapTuple::empty().with_data(data);
        (t.tid, t.lp_off) = (tid, lp_off);
        t.read_header()?;
        Ok(t)
    }

    /// A copy that owns its bytes.
    pub fn to_owned(&self) -> HeapTuple {
        self.with_data(self.data.to_vec())
    }
}

impl<D> HeapTuple<D> {
    /// The same header with other `data`.
    fn with_data<E>(&self, data: E) -> HeapTuple<E> {
        HeapTuple {
            tid: self.tid,
            xmin: self.xmin,
            xmax: self.xmax,
            cid: self.cid,
            ctid: self.ctid,
            infomask2: self.infomask2,
            infomask: self.infomask,
            hoff: self.hoff,
            data,
            lp_off: self.lp_off,
            rel: self.rel,
        }
    }
}

impl<D: AsRef<[u8]>> HeapTuple<D> {
    /// Fill the header fields from `data`.
    fn read_header(&mut self) -> Result<()> {
        let data = self.data.as_ref();
        if data.len() < HEADER_LEN {
            return Err(corrupted(self.lp_off, data.len()));
        }
        let infomask2 = u16_at(data, 18);
        let infomask = u16_at(data, 20);
        let hoff = data[22];
        let natts = (infomask2 & HEAP_NATTS_MASK) as usize;
        let bitmap = if infomask & HEAP_HASNULL != 0 {
            natts.div_ceil(8)
        } else {
            0
        };
        if (hoff as usize) < HEADER_LEN + bitmap || hoff as usize > data.len() {
            return Err(corrupted(self.lp_off, data.len()));
        }
        self.xmin = u32_at(data, 0);
        self.xmax = u32_at(data, 4);
        self.cid = u32_at(data, 8);
        self.ctid = (
            (u16_at(data, 12) as u32) << 16 | u16_at(data, 14) as u32,
            u16_at(data, 16),
        );
        (self.infomask2, self.infomask, self.hoff) = (infomask2, infomask, hoff);
        Ok(())
    }

    /// Attributes physically present (`HeapTupleHeaderGetNatts`).
    pub fn natts(&self) -> usize {
        (self.infomask2 & HEAP_NATTS_MASK) as usize
    }

    /// Column `i` as a 4-byte by-value integer read in place, its start
    /// `start` from [`fixed_start`] (a tuple without NULLs that has the
    /// column; else `None`: deform it): a hash join probe's `int4` key
    /// without a deform (`slot_getattr` through attcacheoff).
    #[inline]
    pub fn fixed_i32(&self, i: usize, start: usize) -> Option<i32> {
        if self.infomask & HEAP_HASNULL != 0 || self.natts() <= i {
            return None;
        }
        let at = self.hoff as usize + start;
        let b = self.data.as_ref().get(at..at + 4)?;
        Some(i32::from_le_bytes(b.try_into().unwrap()))
    }

    /// `att_isnull` for a present attribute (0-based).
    fn is_null(&self, i: usize) -> bool {
        self.infomask & HEAP_HASNULL != 0
            && self.data.as_ref()[HEADER_LEN + (i >> 3)] & (1 << (i & 7)) == 0
    }

    /// `heap_deform_tuple`: one value per `desc` entry, `None` for NULL.
    /// `desc` may be a prefix of the relation's columns (later ones are
    /// never touched). Columns past the tuple's `natts` read as NULL.
    ///
    /// Values come out plain, like `heap_deform_tuple` + `detoast_attr` on
    /// every varlena: compressed ones are decompressed and external ones
    /// fetched from their TOAST table, which `toast` (the caller's catalog
    /// snapshot) finds (see [`crate::toast`]), as `Datum::Toasted` (plain
    /// bytes plus the stored form). Text is converted from the database
    /// encoding if the tuple knows where it came from (`self.rel`, set by
    /// scans and fetches).
    pub fn deform(
        &self,
        c: &Cluster,
        toast: &dyn crate::toast::ToastRels,
        desc: &[Attr],
    ) -> Result<Vec<Option<Datum>>> {
        let mut v = Vec::with_capacity(desc.len());
        self.deform_some(c, toast, desc, None, true, &mut v, None)?;
        Ok(v)
    }

    /// [`HeapTuple::deform`] into `out`, a scan's buffer reused across
    /// tuples. `need`: only the columns it marks are deformed, into their
    /// places in `out` (sized to `desc`); the others keep what they had,
    /// like the attributes `slot_getsomeattrs` leaves alone. `None`: all,
    /// `out` replaced. `convert`: the relation's database stores text in
    /// another encoding ([`crate::dbenc::converts`], asked once per scan;
    /// it converts every value in `out`, so deform all columns at once).
    /// `pos`: where earlier calls on this tuple got to, so the columns
    /// aren't walked again (reset it for each tuple).
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn deform_some(
        &self,
        c: &Cluster,
        toast: &dyn crate::toast::ToastRels,
        desc: &[Attr],
        need: Option<&[bool]>,
        convert: bool,
        out: &mut Vec<Option<Datum>>,
        mut pos: Option<&mut DeformPos>,
    ) -> Result<()> {
        if let (Some(n), Some(p)) = (need, pos.as_deref_mut())
            && !(convert && self.rel.is_some())
            && self.deform_lean(desc, n, out, p)
        {
            return Ok(());
        }
        self.deform_some_general(c, toast, desc, need, convert, out, pos)
    }

    /// [`Self::deform_some`]'s first call on a tuple without NULLs that
    /// has every column `need` reaches, whose columns past the fixed-width
    /// prefix (attcacheoff, [`Self::begin`]) up to the last wanted are
    /// fixed-width or short varlena: one tight walk, no per-call staging
    /// (`slot_deform_heap_tuple`'s `!hasnulls` path). `false`: nothing
    /// usable done (another shape, a long or TOASTed value, a bounds
    /// problem), take the general path, which redoes it all.
    // matches src/backend/executor/execTuples.c slot_deform_heap_tuple
    #[inline(never)]
    fn deform_lean(
        &self,
        desc: &[Attr],
        need: &[bool],
        out: &mut [Option<Datum>],
        p: &mut DeformPos,
    ) -> bool {
        let end = need.len();
        let Some((nfix, fixend)) = p.fixed else {
            return false;
        };
        if self.infomask & HEAP_HASNULL != 0
            || p.valid != 0
            || !p.prefix
            || p.cols.len() != desc.len()
            || out.len() != desc.len()
            || end > desc.len()
            || self.natts() < end.max(nfix)
        {
            return false;
        }
        let Some(tp) = self.data.as_ref().get(self.hoff as usize..) else {
            return false;
        };
        let (cols, starts) = (&p.cols[..end], &mut p.starts[..end]);
        let (need, out) = (&need[..end], &mut out[..end]);
        let fix = nfix.min(end);
        for i in 0..fix {
            if need[i] {
                match lean_fixed(tp, starts[i] as usize, cols[i]) {
                    Some(d) => out[i] = Some(d),
                    None => return false,
                }
            }
        }
        let mut off = fixend;
        for i in fix..end {
            let a = cols[i];
            let (start, len) = if a.len > 0 {
                let m = a.mask as usize;
                ((off + m) & !m, a.len as usize)
            } else {
                // a 1-byte header (not a TOAST pointer's 0x01)
                match tp.get(off) {
                    Some(&h) if a.len == -1 && h & 1 != 0 && h != 0x01 => (off, (h >> 1) as usize),
                    _ => return false,
                }
            };
            starts[i] = start as u32;
            off = start + len;
            if need[i] {
                let d = match a.len > 0 {
                    true => lean_fixed(tp, start, a),
                    false => tp.get(start + 1..off).map(Datum::from_slice),
                };
                match d {
                    Some(d) => out[i] = Some(d),
                    None => return false,
                }
            }
        }
        (p.valid, p.next) = match end > nfix {
            true => (end, off),
            false => (nfix, fixend),
        };
        true
    }

    /// [`Self::deform_some`] in general.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn deform_some_general(
        &self,
        c: &Cluster,
        toast: &dyn crate::toast::ToastRels,
        desc: &[Attr],
        need: Option<&[bool]>,
        convert: bool,
        out: &mut Vec<Option<Datum>>,
        pos: Option<&mut DeformPos>,
    ) -> Result<()> {
        self.deform_into(
            desc,
            need,
            &mut |ptr| crate::toast::detoast(c, toast, ptr),
            out,
            pos,
        )?;
        if convert && let Some(rel) = self.rel {
            convert_from_disk(c, rel.db, desc, out)?;
        }
        Ok(())
    }

    /// [`HeapTuple::deform`] with external TOAST pointers handed to
    /// `detoast` (which returns the plain value).
    pub fn deform_with(
        &self,
        desc: &[Attr],
        detoast: &mut dyn FnMut(&types::varlena::External) -> Result<Vec<u8>>,
    ) -> Result<Vec<Option<Datum>>> {
        let mut out = Vec::with_capacity(desc.len());
        self.deform_into(desc, None, detoast, &mut out, None)?;
        Ok(out)
    }

    /// `heap_deform_tuple` into `out` (see [`Self::deform_some`] for
    /// `need` and `pos`); columns it doesn't mark are stepped over (their
    /// length read, nothing parsed or copied), the walk stops after the
    /// last.
    fn deform_into(
        &self,
        desc: &[Attr],
        need: Option<&[bool]>,
        detoast: &mut dyn FnMut(&types::varlena::External) -> Result<Vec<u8>>,
        out: &mut Vec<Option<Datum>>,
        pos: Option<&mut DeformPos>,
    ) -> Result<()> {
        let tp = &self.data.as_ref()[self.hoff as usize..];
        let end = match need {
            Some(n) => n.iter().rposition(|&b| b).map_or(0, |i| i + 1),
            None => {
                out.clear();
                desc.len()
            }
        };
        if out.len() != desc.len() {
            out.resize(desc.len(), None);
        }
        let natts = self.natts();
        let hasnull = self.infomask & HEAP_HASNULL != 0;
        let wanted = |i: usize| need.is_none_or(|n| n[i]);
        let Some(p) = pos else {
            // one pass: each column's start is needed only once
            let mut off = 0usize;
            for (i, a) in desc[..end].iter().enumerate() {
                if i >= natts || hasnull && self.is_null(i) {
                    out[i] = None;
                    continue;
                }
                let (a, start) = (Col::of(a), off);
                let start = self.step(tp, start, a)?;
                off = start.1;
                if wanted(i) {
                    out[i] = Some(self.fetch(tp, start.0, a, detoast)?);
                }
            }
            return Ok(());
        };
        // Stages (slot_getsomeattrs): walk on from where earlier calls on
        // this tuple got to, reading the columns wanted past there as it
        // goes; then the wanted ones before it, from the starts kept.
        let known = self.begin(desc, p);
        let lo = known.min(end);
        if lo < end && lo < p.fixed.map_or(0, |f| f.0) {
            // the walk overwrites the prefix's starts
            p.prefix = false;
        }
        let mut off = p.next;
        // (slices of length `end`: no bounds checks in the loop; columns
        // past the tuple's natts are NULL, after it)
        let stop = end.min(natts).max(lo);
        let (cols, starts, vals) = (&p.cols[..end], &mut p.starts[..end], &mut out[..end]);
        let want = need.map(|n| &n[..end]);
        let nulls = match hasnull {
            true => &self.data.as_ref()[HEADER_LEN..self.hoff as usize],
            false => &[][..],
        };
        let walk = Walk {
            tp,
            nulls,
            cols,
            want: want.unwrap_or(&[]),
        };
        off = match (hasnull, want.is_some()) {
            (false, true) => {
                self.walk::<false, true>(&walk, lo..stop, off, starts, vals, detoast)?
            }
            (true, true) => self.walk::<true, true>(&walk, lo..stop, off, starts, vals, detoast)?,
            (false, false) => {
                self.walk::<false, false>(&walk, lo..stop, off, starts, vals, detoast)?
            }
            (true, false) => {
                self.walk::<true, false>(&walk, lo..stop, off, starts, vals, detoast)?
            }
        };
        for i in stop..end {
            starts[i] = off as u32;
            if want.is_none_or(|n| n[i]) {
                vals[i] = None;
            }
        }
        if end > known {
            (p.valid, p.next) = (end, off);
        }
        let mut one = |i: usize| {
            out[i] = match i >= natts || hasnull && self.is_null(i) {
                true => None,
                false => Some(self.fetch(tp, p.starts[i] as usize, p.cols[i], detoast)?),
            };
            Ok(())
        };
        match need {
            Some(n) => {
                // eight flags at a time: most columns aren't needed
                let (words, rest) = n[..lo].as_chunks::<8>();
                for (k, w) in words.iter().enumerate() {
                    let mut bits = u64::from_le_bytes(w.map(u8::from));
                    while bits != 0 {
                        one(k * 8 + bits.trailing_zeros() as usize / 8)?;
                        bits &= bits - 1;
                    }
                }
                let base = words.len() * 8;
                (rest.iter().enumerate())
                    .filter(|(_, b)| **b)
                    .try_for_each(|(i, _)| one(base + i))
            }
            None => (0..lo).try_for_each(one),
        }
    }

    /// Column `i`'s value (`None`: NULL, or past the tuple's natts: the
    /// caller has the missing value) when earlier
    /// [`Self::deform_some`] calls on this tuple with `pos` walked past it
    /// (`i < pos.walked()`): no walk and no flags to look through, a
    /// slot's `tts_values[i]` (a seq scan's later stages, a probe's fill).
    #[inline]
    pub fn walked_value(
        &self,
        c: &Cluster,
        toast: &dyn crate::toast::ToastRels,
        i: usize,
        pos: &DeformPos,
    ) -> Result<Option<Datum>> {
        debug_assert!(i < pos.valid);
        if i >= self.natts() || self.is_null(i) {
            return Ok(None);
        }
        let tp = &self.data.as_ref()[self.hoff as usize..];
        let detoast = &mut |ptr: &types::varlena::External| crate::toast::detoast(c, toast, ptr);
        self.fetch(tp, pos.starts[i] as usize, pos.cols[i], detoast)
            .map(Some)
    }

    /// The staged deform's walk over present columns `range` from `off`:
    /// each one's start into `starts`, the wanted ones' values into
    /// `vals`; where the walk ends. Monomorphized on whether the tuple has
    /// NULLs and whether only some columns are wanted (the loop tests
    /// neither per column).
    #[inline(always)]
    fn walk<const NULLS: bool, const SOME: bool>(
        &self,
        w: &Walk,
        range: std::ops::Range<usize>,
        mut off: usize,
        starts: &mut [u32],
        vals: &mut [Option<Datum>],
        detoast: &mut dyn FnMut(&types::varlena::External) -> Result<Vec<u8>>,
    ) -> Result<usize> {
        for i in range {
            let wanted = !SOME || w.want[i];
            if NULLS && w.nulls[i >> 3] & (1 << (i & 7)) == 0 {
                starts[i] = off as u32;
                if wanted {
                    vals[i] = None;
                }
                continue;
            }
            let start;
            (start, off) = self.step(w.tp, off, w.cols[i])?;
            starts[i] = start as u32;
            if wanted {
                vals[i] = Some(self.fetch(w.tp, start, w.cols[i], detoast)?);
            }
        }
        Ok(off)
    }

    /// How many columns' starts `p` already holds for this tuple (a slot's
    /// `tts_nvalid`), sizing it for `desc`. At a tuple's first call: with
    /// no NULLs, the leading fixed-width columns' starts, the same in
    /// every tuple (attcacheoff), kept in `p.starts` while no tuple with
    /// NULLs overwrites them.
    #[inline]
    fn begin(&self, desc: &[Attr], p: &mut DeformPos) -> usize {
        if p.starts.len() < desc.len() {
            p.starts.resize(desc.len(), 0);
            p.cols = desc.iter().map(Col::of).collect();
            p.fixed = None;
        }
        if p.valid == 0 && self.infomask & HEAP_HASNULL == 0 {
            let prefix = |starts: &mut [u32]| {
                let mut off = 0usize;
                let mut n = 0;
                for (a, s) in desc.iter().take_while(|a| a.len > 0).zip(starts) {
                    *s = off.next_multiple_of(alignby(a.align)) as u32;
                    off = *s as usize + a.len as usize;
                    n += 1;
                }
                (n, off)
            };
            let (n, next) = *p.fixed.get_or_insert_with(|| {
                p.prefix = true;
                prefix(&mut p.starts)
            });
            if self.natts() >= n {
                if !p.prefix {
                    prefix(&mut p.starts);
                    p.prefix = true;
                }
                (p.valid, p.next) = (n, next);
            }
        }
        p.valid
    }

    /// A present column at `off` (after the one before it): where it starts
    /// (`att_align_pointer`) and where the next one may (`att_addlength_pointer`).
    /// Unchecked against the tuple's end: reading a value checks.
    #[inline(always)]
    fn step(&self, tp: &[u8], off: usize, a: Col) -> Result<(usize, usize)> {
        let align = |off: usize| {
            let m = a.mask as usize;
            (off + m) & !m
        };
        if a.len > 0 {
            let start = align(off);
            return Ok((start, start + a.len as usize));
        }
        let corrupt = || corrupted(self.lp_off, self.data.as_ref().len());
        let h = *tp.get(off).ok_or_else(corrupt)?;
        // A pad byte is 0 and a 1-byte header has its low bit set (0x01:
        // a TOAST pointer's).
        if a.len == -1 && h & 1 != 0 && h != 0x01 {
            return Ok((off, off + (h >> 1) as usize));
        }
        let start = match a.len {
            -1 if h & 1 != 0 => off,
            -1 | -2 => align(off),
            _ => return Err(corrupt()),
        };
        let rest = tp.get(start..).ok_or_else(corrupt)?;
        let n = match a.len {
            -1 => types::varlena::total_size(rest).ok_or_else(corrupt)?,
            _ => rest.iter().position(|&c| c == 0).ok_or_else(corrupt)? + 1,
        };
        Ok((start, start + n))
    }

    /// [`Self::value_at`], with the usual cases (by value, fixed width, a
    /// short varlena) inline.
    #[inline(always)]
    fn fetch(
        &self,
        tp: &[u8],
        start: usize,
        a: Col,
        detoast: &mut dyn FnMut(&types::varlena::External) -> Result<Vec<u8>>,
    ) -> Result<Datum> {
        let corrupt = || corrupted(self.lp_off, self.data.as_ref().len());
        if a.len > 0 {
            let b = tp.get(start..start + a.len as usize).ok_or_else(corrupt)?;
            if !a.byval {
                return Ok(Datum::from_slice(b));
            }
            return Ok(Datum::ByVal(match *b {
                [x] => x as u64,
                [x, y] => u16::from_le_bytes([x, y]) as u64,
                [x, y, z, w] => u32::from_le_bytes([x, y, z, w]) as u64,
                _ => u64::from_le_bytes(b.try_into().map_err(|_| corrupt())?),
            }));
        }
        // a 1-byte header (not a TOAST pointer's 0x01): the length, then
        // the bytes
        if a.len == -1
            && let Some(&h) = tp.get(start)
            && h & 1 != 0
            && h != 0x01
        {
            let b = tp
                .get(start + 1..start + (h >> 1) as usize)
                .ok_or_else(corrupt)?;
            return Ok(Datum::from_slice(b));
        }
        self.value_at(tp, start, a, detoast)
    }

    /// The value of a present column starting at `start` (`fetchatt`, then
    /// detoasted).
    #[inline(never)]
    fn value_at(
        &self,
        tp: &[u8],
        start: usize,
        a: Col,
        detoast: &mut dyn FnMut(&types::varlena::External) -> Result<Vec<u8>>,
    ) -> Result<Datum> {
        use types::varlena::Varlena;
        let corrupt = || corrupted(self.lp_off, self.data.as_ref().len());
        if a.len > 0 {
            let n = a.len as usize;
            let b = tp.get(start..start + n).ok_or_else(corrupt)?;
            if !a.byval {
                return Ok(Datum::from_slice(b));
            }
            return Ok(Datum::ByVal(match *b {
                [x] => x as u64,
                [x, y] => u16::from_le_bytes([x, y]) as u64,
                [x, y, z, w] => u32::from_le_bytes([x, y, z, w]) as u64,
                _ => u64::from_le_bytes(b.try_into().map_err(|_| corrupt())?),
            }));
        }
        let rest = tp.get(start..).ok_or_else(corrupt)?;
        if a.len == -2 {
            let n = rest.iter().position(|&c| c == 0).ok_or_else(corrupt)?;
            return Ok(Datum::from_slice(&rest[..n]));
        }
        let (v, n) = types::varlena::parse(rest)?;
        // Detoasted, but remembering the stored form (Datum::Toasted)
        // for varlena.c pg_column_compression / pg_column_size.
        let toasted = |bytes: Vec<u8>, size, method, ext: Option<(Oid, Oid)>| {
            Datum::Toasted(std::sync::Arc::new(types::Toasted {
                bytes: bytes.into(),
                size: size as u32,
                method,
                chunk_id: ext.map(|e| e.0),
                toastrelid: ext.map_or(0, |e| e.1),
            }))
        };
        let method = |info: u32| Some((info >> types::varlena::EXTSIZE_BITS) as u8);
        Ok(match v {
            Varlena::Plain(p) => Datum::from_slice(p),
            Varlena::Compressed { tcinfo, data } => toasted(
                types::varlena::decompress(tcinfo, data)?,
                n,
                method(tcinfo),
                None,
            ),
            Varlena::External(ptr) => toasted(
                detoast(&ptr)?,
                ptr.extsize(),
                ptr.is_compressed().then(|| method(ptr.extinfo)).flatten(),
                Some((ptr.valueid, ptr.toastrelid)),
            ),
        })
    }
}

/// How far [`HeapTuple::deform_some`] walked a tuple (a slot's
/// `tts_nvalid` and `off`): the starts of its first `valid` columns, and
/// the offset after the last.
#[derive(Debug, Default)]
pub struct DeformPos {
    starts: Vec<u32>,
    /// The descriptor's columns, packed ([`Col`]).
    cols: Vec<Col>,
    valid: usize,
    next: usize,
    /// How many leading columns are fixed-width, and the end of the last,
    /// in a tuple without NULLs (the same for every tuple of a scan: keep
    /// one `DeformPos` per tuple descriptor).
    fixed: Option<(usize, usize)>,
    /// `starts` begins with those columns' starts.
    prefix: bool,
}

impl DeformPos {
    /// For the next tuple.
    #[inline]
    pub fn reset(&mut self) {
        (self.valid, self.next) = (0, 0);
    }

    /// How many columns' starts earlier calls on this tuple know
    /// ([`HeapTuple::walked_value`] reads those).
    #[inline]
    pub fn walked(&self) -> usize {
        self.valid
    }
}

/// What [`HeapTuple::walk`] reads: the tuple's data, its null bitmap,
/// the columns and which are wanted.
struct Walk<'a> {
    tp: &'a [u8],
    nulls: &'a [u8],
    cols: &'a [Col],
    want: &'a [bool],
}

/// A column as the deform walk reads it (stock's `CompactAttribute`):
/// `attlen`, the alignment less one, by value. 4 bytes against `Attr`'s 40.
#[derive(Clone, Copy, Debug, Default)]
struct Col {
    len: i16,
    mask: u8,
    byval: bool,
}

impl Col {
    fn of(a: &Attr) -> Col {
        Col {
            len: a.len,
            mask: (alignby(a.align) - 1) as u8,
            byval: a.byval,
        }
    }
}

/// A fixed-width column's value at `start` (`fetchatt`), `None` out of
/// bounds or an odd by-value width ([`HeapTuple::deform_lean`]).
#[inline(always)]
fn lean_fixed(tp: &[u8], start: usize, a: Col) -> Option<Datum> {
    let b = tp.get(start..start + a.len as usize)?;
    if !a.byval {
        return Some(Datum::from_slice(b));
    }
    Some(Datum::ByVal(match *b {
        [x] => x as u64,
        [x, y] => u16::from_le_bytes([x, y]) as u64,
        [x, y, z, w] => u32::from_le_bytes([x, y, z, w]) as u64,
        [..] => u64::from_le_bytes(b.try_into().ok()?),
    }))
}

/// [`HeapTuple::deform_some`]'s encoding conversion (out of its way).
#[inline(never)]
fn convert_from_disk(c: &Cluster, db: Oid, desc: &[Attr], out: &mut [Option<Datum>]) -> Result<()> {
    crate::dbenc::from_disk(
        || crate::dbenc::of(c, db),
        Some(c),
        &crate::dbenc::types(c, db),
        desc,
        out,
    )
}

#[cold]
fn corrupted(lp_off: u16, len: usize) -> PgError {
    error!(
        sqlstate::DATA_CORRUPTED,
        "corrupted line pointer: offset = %u, size = %zu", lp_off, len
    )
}

/// `HEAP_XMAX_IS_LOCKED_ONLY`.
pub(crate) fn xmax_locked_only(infomask: u16) -> bool {
    infomask & HEAP_XMAX_LOCK_ONLY != 0
        || infomask & (HEAP_XMAX_IS_MULTI | HEAP_LOCK_MASK) == HEAP_XMAX_EXCL_LOCK
}

/// `MultiXactIdGetUpdateXid` for a tuple whose xmax is a multixact and
/// not lock-only, else the plain xmax (`HeapTupleHeaderGetUpdateXid`
/// once lock-only xmaxes are ruled out): the updater, 0 if none.
pub fn update_xid(t: &HeapTuple<impl Sized>, c: &Cluster) -> Result<TransactionId> {
    if t.infomask & HEAP_XMAX_IS_MULTI == 0 || xmax_locked_only(t.infomask) {
        return Ok(t.xmax);
    }
    multi_update_xid(c, t.xmax)
}

/// `MultiXactIdGetUpdateXid`: the updating member of `multi`, 0 if none.
pub fn multi_update_xid(c: &Cluster, multi: u32) -> Result<TransactionId> {
    Ok((c.multi_members(multi)?.into_iter())
        .find(|m| m.1.is_update())
        .map_or(INVALID_XID, |m| m.0))
}

/// `HeapTupleHeaderGetUpdateXid`: the xid a `TmFailure` names.
pub(crate) fn header_update_xid(t: &HeapTuple<impl Sized>, c: &Cluster) -> Result<TransactionId> {
    if t.infomask & HEAP_XMAX_INVALID == 0 {
        update_xid(t, c)
    } else {
        Ok(t.xmax)
    }
}

/// Visibility for a scan outside any transaction ([`Vis::Latest`]): the
/// tuple's inserter committed (hint bits, frozen, or `pg_xact`) and its
/// xmax is invalid, aborted, or only a locker, as of `snap`, taken when
/// the scan started. Not "committed as of each tuple's check": a commit
/// midway through the scan would show both the old and the new version
/// of a row it updated (P1-393), or neither. Sub-committed xids count as
/// not committed. Hint bits are read, never set.
// matches src/backend/access/heap/heapam_visibility.c HeapTupleSatisfiesMVCC
// (with no current transaction)
pub fn visible(t: &HeapTuple<impl Sized>, snap: &Snapshot, c: &Cluster) -> Result<bool> {
    let m = t.infomask;
    let xmin_ok = if m & HEAP_XMIN_FROZEN == HEAP_XMIN_FROZEN {
        true
    } else if m & HEAP_XMIN_INVALID != 0 || snap.xid_in_snapshot(c, t.xmin) {
        false
    } else {
        m & HEAP_XMIN_COMMITTED != 0 || c.xid_did_commit(t.xmin)?
    };
    if !xmin_ok {
        return Ok(false);
    }
    if m & HEAP_XMAX_INVALID != 0 || t.xmax == INVALID_XID || xmax_locked_only(m) {
        return Ok(true);
    }
    let xmax = update_xid(t, c)?;
    if snap.xid_in_snapshot(c, xmax) {
        return Ok(true);
    }
    Ok(m & HEAP_XMAX_COMMITTED == 0 && !c.xid_did_commit(xmax)?)
}

impl<D> HeapTuple<D> {
    /// `HeapTupleHeaderGetCmin` (only meaningful to the inserting xact).
    pub fn cmin(&self, x: &Transaction) -> CommandId {
        if self.infomask & HEAP_COMBOCID != 0 {
            x.combo_parts(self.cid).0
        } else {
            self.cid
        }
    }
    /// `HeapTupleHeaderGetCmax` (only meaningful to the deleting xact).
    pub fn cmax(&self, x: &Transaction) -> CommandId {
        if self.infomask & HEAP_COMBOCID != 0 {
            x.combo_parts(self.cid).1
        } else {
            self.cid
        }
    }
}

fn xmin_committed(m: u16) -> bool {
    m & HEAP_XMIN_COMMITTED != 0
}
fn xmin_invalid(m: u16) -> bool {
    m & HEAP_XMIN_FROZEN == HEAP_XMIN_INVALID
}

/// The hint bits (`HEAP_XMIN_COMMITTED` .. `HEAP_XMAX_INVALID`).
const HINT_BITS: u16 = 0x0F00;

/// `SetHintBits` on `t` in its relation's buffer, for a tuple a scan or
/// fetch read (`t.rel` set) whose page isn't held for change: see
/// [`crate::bufmgr::Buffers::set_hint`].
pub(crate) fn set_hint_bits(c: &Cluster, t: &HeapTuple<impl Sized>, bits: u16) -> Result<()> {
    let Some(rel) = t.rel else {
        return Ok(());
    };
    let bits = durable_hints(c, t, bits);
    if bits & !t.infomask == 0 {
        return Ok(());
    }
    (c.buffers)
        .set_hint(&c.io, rel, Fork::Main, t.tid.0, true, |p| {
            hint_tuple(p, t, bits)
        })
        .map(drop)
}

/// `bits` without the "committed" hints whose transaction committed
/// asynchronously and whose commit record isn't flushed yet: such a hint
/// could reach disk before the commit does (`SetHintBits`' `XLogNeedsFlush`
/// check; ponytail: without its page-LSN exception, which only lets a few
/// more hints through sooner).
// matches src/backend/access/heap/heapam_visibility.c SetHintBits
pub(crate) fn durable_hints(c: &Cluster, t: &HeapTuple<impl Sized>, mut bits: u16) -> u16 {
    if bits & (HEAP_XMIN_COMMITTED | HEAP_XMAX_COMMITTED) == 0 {
        return bits;
    }
    let flushed = (c.buffers.wakeup.flushed).load(std::sync::atomic::Ordering::Acquire);
    let pending = |xid| c.clog.commit_lsn(xid) > flushed;
    if bits & HEAP_XMIN_FROZEN == HEAP_XMIN_COMMITTED && pending(t.xmin) {
        bits &= !HEAP_XMIN_COMMITTED;
    }
    if bits & HEAP_XMAX_COMMITTED != 0 && pending(t.xmax) {
        bits &= !HEAP_XMAX_COMMITTED;
    }
    bits
}

/// Set `bits` in the header of `t` on its page `p`, if it's still there
/// (same line pointer, xmin, xmax and infomask but for hints): whether
/// that changed the page.
pub(crate) fn hint_tuple(p: &mut [u8; BLCKSZ], t: &HeapTuple<impl Sized>, bits: u16) -> bool {
    let s = t.lp_off as usize;
    if page::is_new(&p[..]) || t.tid.1 == 0 || page::max_offset(&p[..]) < t.tid.1 {
        return false;
    }
    let lp = page::item_id(&p[..], t.tid.1);
    if lp.flags != LP_NORMAL || lp.off != t.lp_off || s + HEADER_LEN > BLCKSZ {
        return false;
    }
    let m = u16_at(&p[..], s + 20);
    if u32_at(&p[..], s) != t.xmin
        || u32_at(&p[..], s + 4) != t.xmax
        || (m ^ t.infomask) & !HINT_BITS != 0
        || m | bits == m
    {
        return false;
    }
    p[s + 20..s + 22].copy_from_slice(&(m | bits).to_le_bytes());
    true
}

/// `HeapTupleSatisfiesMVCC`, setting its hint bits.
pub fn satisfies_mvcc(t: &HeapTuple<impl Sized>, snap: &Snapshot, x: &Transaction) -> Result<bool> {
    let mut hint = 0;
    let r = mvcc(t, snap, x, &mut hint)?;
    set_hint_bits(x.cluster(), t, hint)?;
    Ok(r)
}

/// [`satisfies_mvcc`] when it would set no hint bits, `None` when it
/// would: for a reader holding the page's frame lock (`set_hint_bits`
/// takes it again), which then goes the long way.
pub(crate) fn satisfies_mvcc_no_hints(
    t: &HeapTuple<impl Sized>,
    snap: &Snapshot,
    x: &Transaction,
) -> Result<Option<bool>> {
    let mut hint = 0;
    let r = mvcc(t, snap, x, &mut hint)?;
    let quiet = t.rel.is_none() || durable_hints(x.cluster(), t, hint) & !t.infomask == 0;
    Ok(quiet.then_some(r))
}

// matches src/backend/access/heap/heapam_visibility.c HeapTupleSatisfiesMVCC
fn mvcc(
    t: &HeapTuple<impl Sized>,
    snap: &Snapshot,
    x: &Transaction,
    hint: &mut u16,
) -> Result<bool> {
    let m = t.infomask;
    let c = x.cluster();
    if !xmin_committed(m) {
        if xmin_invalid(m) {
            return Ok(false);
        }
        if x.is_current(t.xmin) {
            if t.cmin(x) >= snap.curcid {
                return Ok(false); // inserted after scan started
            }
            if m & HEAP_XMAX_INVALID != 0 || xmax_locked_only(m) {
                return Ok(true);
            }
            if !x.is_current(update_xid(t, c)?) {
                if m & HEAP_XMAX_IS_MULTI == 0 {
                    *hint |= HEAP_XMAX_INVALID;
                }
                return Ok(true); // deleting subtransaction aborted
            }
            return Ok(t.cmax(x) >= snap.curcid); // deleted after scan started?
        }
        if snap.xid_in_snapshot(c, t.xmin) {
            return Ok(false);
        }
        if !c.xid_did_commit(t.xmin)? {
            *hint |= HEAP_XMIN_INVALID;
            return Ok(false);
        }
        *hint |= HEAP_XMIN_COMMITTED;
    } else if m & HEAP_XMIN_FROZEN != HEAP_XMIN_FROZEN && snap.xid_in_snapshot(c, t.xmin) {
        return Ok(false);
    }
    // xmin is committed and visible to us.
    if m & HEAP_XMAX_INVALID != 0 || xmax_locked_only(m) {
        return Ok(true);
    }
    if m & HEAP_XMAX_COMMITTED == 0 {
        let xmax = update_xid(t, c)?;
        if x.is_current(xmax) {
            return Ok(t.cmax(x) >= snap.curcid);
        }
        if snap.xid_in_snapshot(c, xmax) {
            return Ok(true);
        }
        let committed = c.xid_did_commit(xmax)?;
        if m & HEAP_XMAX_IS_MULTI == 0 {
            *hint |= if committed {
                HEAP_XMAX_COMMITTED
            } else {
                HEAP_XMAX_INVALID
            };
        }
        return Ok(!committed); // aborted or crashed deleter
    }
    Ok(snap.xid_in_snapshot(c, t.xmax))
}

/// Why an update or delete could not go ahead (upstream `TM_Result`
/// minus `TM_Ok`; `TM_Invisible` is an error).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TmFailure {
    /// Already updated or deleted by this transaction, by the current
    /// command or a later one than `curcid`.
    SelfModified { cmax: CommandId },
    /// Updated by a committed transaction; the new version is at `ctid`.
    Updated { ctid: Tid, xmax: TransactionId },
    /// Deleted by a committed transaction.
    Deleted { xmax: TransactionId },
    /// A running transaction (maybe this one, as a locker) updated,
    /// deleted or locked it: wait for `xmax` unless the lock doesn't
    /// conflict.
    BeingModified { xmax: TransactionId },
    /// `TM_WouldBlock`: a lock with NOWAIT / SKIP LOCKED isn't free.
    WouldBlock,
}

/// `HeapTupleSatisfiesUpdate` for `curcid`: `Ok(Ok(()))` = free to update.
/// A running locker (this transaction included) is `BeingModified`, as in
/// stock: the caller decides whether its lock conflicts. `hint`: the hint
/// bits it sets, for the caller holding the page to set.
// matches src/backend/access/heap/heapam_visibility.c HeapTupleSatisfiesUpdate
pub(crate) fn satisfies_update(
    t: &HeapTuple,
    curcid: CommandId,
    x: &Transaction,
    hint: &mut u16,
) -> Result<Result<(), TmFailure>> {
    let m = t.infomask;
    let c = x.cluster();
    let invisible = || {
        error!(
            sqlstate::INTERNAL_ERROR,
            "attempted to update invisible tuple"
        )
    };
    let self_modified = |cmax: CommandId| {
        if cmax >= curcid {
            Ok(Err(TmFailure::SelfModified { cmax }))
        } else {
            Err(invisible())
        }
    };
    let being = || Ok(Err(TmFailure::BeingModified { xmax: t.xmax }));
    if !xmin_committed(m) {
        if xmin_invalid(m) {
            return Err(invisible());
        }
        if x.is_current(t.xmin) {
            if t.cmin(x) >= curcid {
                return Err(invisible());
            }
            if m & HEAP_XMAX_INVALID != 0 {
                return Ok(Ok(()));
            }
            let multi = m & HEAP_XMAX_IS_MULTI != 0;
            if xmax_locked_only(m) {
                let running = if multi {
                    c.multi_is_running(t.xmax)?
                } else {
                    c.xid_in_progress(t.xmax) || x.is_current(t.xmax)
                };
                return if running { being() } else { Ok(Ok(())) };
            }
            if !x.is_current(update_xid(t, c)?) {
                if multi && c.multi_is_running(t.xmax)? {
                    return being();
                }
                if !multi {
                    *hint |= HEAP_XMAX_INVALID;
                }
                return Ok(Ok(()));
            }
            return self_modified(t.cmax(x));
        }
        if c.xid_in_progress(t.xmin) {
            return Err(invisible());
        }
        if !c.xid_did_commit(t.xmin)? {
            *hint |= HEAP_XMIN_INVALID;
            return Err(invisible());
        }
        *hint |= HEAP_XMIN_COMMITTED;
    }
    if m & HEAP_XMAX_INVALID != 0 || t.xmax == INVALID_XID {
        return Ok(Ok(()));
    }
    let gone = |xmax| {
        if t.ctid != t.tid {
            TmFailure::Updated { ctid: t.ctid, xmax }
        } else {
            TmFailure::Deleted { xmax }
        }
    };
    if m & HEAP_XMAX_COMMITTED != 0 {
        if xmax_locked_only(m) {
            return Ok(Ok(()));
        }
        return Ok(Err(gone(t.xmax)));
    }
    if m & HEAP_XMAX_IS_MULTI != 0 {
        if xmax_locked_only(m) {
            if c.multi_is_running(t.xmax)? {
                return being();
            }
            *hint |= HEAP_XMAX_INVALID;
            return Ok(Ok(()));
        }
        let xmax = update_xid(t, c)?;
        if x.is_current(xmax) {
            return self_modified(t.cmax(x));
        }
        if c.multi_is_running(t.xmax)? {
            return being();
        }
        if c.xid_did_commit(xmax)? {
            return Ok(Err(gone(xmax)));
        }
        *hint |= HEAP_XMAX_INVALID;
        return Ok(Ok(())); // updater aborted, lockers gone
    }
    if x.is_current(t.xmax) {
        if xmax_locked_only(m) {
            return being();
        }
        return self_modified(t.cmax(x));
    }
    if c.xid_in_progress(t.xmax) {
        return being();
    }
    if !c.xid_did_commit(t.xmax)? || xmax_locked_only(m) {
        *hint |= HEAP_XMAX_INVALID;
        return Ok(Ok(())); // deleter aborted, or a locker that's gone
    }
    *hint |= HEAP_XMAX_COMMITTED;
    Ok(Err(gone(t.xmax)))
}

/// Whether `snap` sees `t` and `HeapTupleSatisfiesUpdate` (for the current
/// command) says a running transaction updated, deleted or locked it
/// (`TM_BeingModified`): what pgrowlocks looks for.
pub fn locked_or_modified(t: &HeapTuple, snap: &Snapshot, x: &Transaction) -> Result<bool> {
    if !satisfies_mvcc(t, snap, x)? {
        return Ok(false);
    }
    let mut hint = 0;
    Ok(matches!(
        satisfies_update(t, x.command_id(false), x, &mut hint)?,
        Err(TmFailure::BeingModified { .. })
    ))
}

/// `HeapTupleSatisfiesVacuum` results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VacStatus {
    Dead,
    Live,
    RecentlyDead,
    InsertInProgress,
    DeleteInProgress,
}

/// `HeapTupleSatisfiesVacuum` against `oldest_xmin`, setting its hint
/// bits ([`vacuum_hints`]) on a tuple a scan or fetch read.
pub fn satisfies_vacuum(
    t: &HeapTuple<impl Sized>,
    c: &Cluster,
    oldest_xmin: TransactionId,
) -> Result<VacStatus> {
    if t.rel.is_some() {
        set_hint_bits(c, t, vacuum_hints(t, c)?)?;
    }
    let m = t.infomask;
    let xmax_live = m & HEAP_XMAX_INVALID != 0 || t.xmax == INVALID_XID || xmax_locked_only(m);
    if !xmin_committed(m) {
        if xmin_invalid(m) {
            return Ok(VacStatus::Dead);
        }
        if c.xid_in_progress(t.xmin) {
            return Ok(if xmax_live || t.xmax != t.xmin {
                VacStatus::InsertInProgress
            } else {
                VacStatus::DeleteInProgress
            });
        }
        if !c.xid_did_commit(t.xmin)? {
            return Ok(VacStatus::Dead);
        }
    }
    if xmax_live {
        return Ok(VacStatus::Live);
    }
    let xmax = update_xid(t, c)?;
    if m & HEAP_XMAX_COMMITTED == 0 {
        if c.xid_in_progress(xmax) {
            return Ok(VacStatus::DeleteInProgress);
        }
        if !c.xid_did_commit(xmax)? {
            return Ok(VacStatus::Live); // deleter aborted
        }
    }
    Ok(if crate::xact::xid_precedes(xmax, oldest_xmin) {
        VacStatus::Dead
    } else {
        VacStatus::RecentlyDead
    })
}

/// The hint bits `HeapTupleSatisfiesVacuumHorizon` sets on `t` (its
/// `SetHintBits` calls; the result is the `t_infomask` bits to add).
/// ponytail: no hints for multixact xmax (stock's `MultiXactIdIsRunning`
/// checks), they stay unset.
pub fn vacuum_hints(t: &HeapTuple<impl Sized>, c: &Cluster) -> Result<u16> {
    let m = t.infomask;
    let mut bits = 0;
    if !xmin_committed(m) {
        if xmin_invalid(m) || c.xid_in_progress(t.xmin) {
            return Ok(0);
        }
        if !c.xid_did_commit(t.xmin)? {
            return Ok(HEAP_XMIN_INVALID);
        }
        bits |= HEAP_XMIN_COMMITTED;
    }
    if m & (HEAP_XMAX_INVALID | HEAP_XMAX_COMMITTED | HEAP_XMAX_IS_MULTI) != 0
        || t.xmax == INVALID_XID
    {
        return Ok(bits);
    }
    if c.xid_in_progress(t.xmax) {
        return Ok(bits);
    }
    if xmax_locked_only(m) || !c.xid_did_commit(t.xmax)? {
        return Ok(bits | HEAP_XMAX_INVALID);
    }
    Ok(bits | HEAP_XMAX_COMMITTED)
}

/// `HeapTupleSatisfiesDirty`: `None` if invisible, else the xids of a
/// still-running inserter and deleter (`SnapshotDirty.xmin`/`.xmax`).
/// Its hint bits are [`vacuum_hints`]' (the same checks).
pub fn satisfies_dirty(
    t: &HeapTuple,
    x: &Transaction,
) -> Result<Option<(Option<TransactionId>, Option<TransactionId>)>> {
    let m = t.infomask;
    let c = x.cluster();
    if t.rel.is_some() {
        set_hint_bits(c, t, vacuum_hints(t, c)?)?;
    }
    let xmax_live = m & HEAP_XMAX_INVALID != 0 || t.xmax == INVALID_XID || xmax_locked_only(m);
    let mut xmin_wait = None;
    if !xmin_committed(m) {
        if xmin_invalid(m) {
            return Ok(None);
        }
        if x.is_current(t.xmin) {
            if xmax_live {
                return Ok(Some((None, None)));
            }
            return Ok((!x.is_current(update_xid(t, c)?)).then_some((None, None)));
        }
        if c.xid_in_progress(t.xmin) {
            xmin_wait = Some(t.xmin);
        } else if !c.xid_did_commit(t.xmin)? {
            return Ok(None);
        }
    }
    if xmax_live {
        return Ok(Some((xmin_wait, None)));
    }
    let xmax = update_xid(t, c)?;
    if m & HEAP_XMAX_COMMITTED != 0 || x.is_current(xmax) {
        return Ok(None);
    }
    if c.xid_in_progress(xmax) {
        return Ok(Some((xmin_wait, Some(xmax))));
    }
    if c.xid_did_commit(xmax)? {
        return Ok(None);
    }
    Ok(Some((xmin_wait, None))) // deleter aborted
}

/// `heap_get_root_tuples`: for each line pointer (1-based, index `n - 1`)
/// of a heap page holding a tuple, the line pointer of the root of its HOT
/// chain (itself unless it's a heap-only tuple); 0 for the others.
pub fn root_offsets(p: &[u8]) -> Vec<u16> {
    let max = if page::is_new(p) {
        0
    } else {
        page::max_offset(p)
    };
    let mut root = vec![0u16; max as usize];
    let tuple = |n: u16| -> Option<&[u8]> {
        let lp = page::item_id(p, n);
        let (s, l) = (lp.off as usize, lp.len as usize);
        (lp.flags == LP_NORMAL && l >= HEADER_LEN && s + l <= BLCKSZ).then(|| &p[s..s + l])
    };
    // A HOT update's new version is on the same page: t_ctid's offset.
    let next_in_chain = |t: &[u8]| (u16_at(t, 18) & HEAP_HOT_UPDATED != 0).then(|| u16_at(t, 16));
    for n in 1..=max {
        let lp = page::item_id(p, n);
        let mut cur = match lp.flags {
            LP_NORMAL => match tuple(n) {
                Some(t) if u16_at(t, 18) & HEAP_ONLY_TUPLE == 0 => n,
                _ => continue,
            },
            crate::page::LP_REDIRECT => lp.off,
            _ => continue,
        };
        if lp.flags == LP_NORMAL {
            root[n as usize - 1] = n;
        }
        // Follow the chain: each member must be heap-only with xmin = the
        // previous xmax (heap_get_root_tuples' checks).
        let mut prev_xmax: Option<TransactionId> = None;
        for _ in 0..max {
            if cur == 0 || cur > max {
                break;
            }
            let Some(t) = tuple(cur) else { break };
            if let Some(x) = prev_xmax {
                if u16_at(t, 18) & HEAP_ONLY_TUPLE == 0 || u32_at(t, 0) != x {
                    break;
                }
                root[cur as usize - 1] = n;
            } else if lp.flags == crate::page::LP_REDIRECT {
                if u16_at(t, 18) & HEAP_ONLY_TUPLE == 0 {
                    break;
                }
                root[cur as usize - 1] = n;
            }
            match next_in_chain(t) {
                Some(next) if next != cur => {
                    prev_xmax = Some(u32_at(t, 4));
                    cur = next;
                }
                _ => break,
            }
        }
    }
    root
}

/// `HeapTupleSatisfiesToast` (matches heapam_visibility.c): the inserter
/// isn't known aborted; xmax is ignored.
pub fn satisfies_toast(t: &HeapTuple<impl Sized>) -> bool {
    t.infomask & HEAP_XMIN_COMMITTED != 0
        || t.infomask & HEAP_XMIN_INVALID == 0 && t.xmin != INVALID_XID
}

/// Which tuples a scan returns.
pub enum Vis<'a> {
    /// [`visible`]: what had committed when the scan started (a
    /// snapshot of its own, [`HeapScan::latest`]).
    Latest,
    /// [`satisfies_mvcc`].
    Mvcc(&'a Transaction, Snapshot),
    /// `HeapTupleSatisfiesToast` (TOAST chunks): every tuple whose
    /// inserter isn't known aborted; xmax is ignored, since the value's
    /// pointer is what decides whether a chunk is still wanted.
    Toast,
    /// Every normal tuple: the caller checks visibility (a scan that
    /// outlives its borrows, see [`HeapScan::shared`]).
    Raw,
    /// [`satisfies_historic`]: catalog rows as logical decoding sees them.
    Historic(std::sync::Arc<crate::logical::HistoricSnapshot>),
}

/// `HeapTupleSatisfiesHistoricMVCC`: `t` of relation `rel` as the catalog
/// was when the change being decoded was made (no hint bits are set).
// matches src/backend/access/heap/heapam_visibility.c HeapTupleSatisfiesHistoricMVCC
pub fn satisfies_historic(
    t: &HeapTuple<impl Sized>,
    rel: RelFileLocator,
    s: &crate::logical::HistoricSnapshot,
    c: &Cluster,
) -> Result<bool> {
    let m = t.infomask;
    let tid = (rel.spc, rel.db, rel.rel, t.tid.0, t.tid.1);
    if xmin_invalid(m) {
        return Ok(false);
    }
    if s.own.contains(&t.xmin) {
        // cmin and cmax come from the transaction's NEW_CID records
        let Some(&(cmin, _)) = s.tuplecids.get(&tid) else {
            return Ok(false);
        };
        if cmin == u32::MAX || cmin >= s.curcid {
            return Ok(false);
        }
    } else if crate::xact::xid_precedes(t.xmin, s.xmin) {
        if !xmin_committed(m) && !c.xid_did_commit(t.xmin)? {
            return Ok(false);
        }
    } else if !s.committed.contains(&t.xmin) {
        return Ok(false);
    }
    if m & HEAP_XMAX_INVALID != 0 || xmax_locked_only(m) {
        return Ok(true);
    }
    let xmax = if m & HEAP_XMAX_IS_MULTI != 0 {
        update_xid(t, c)?
    } else {
        t.xmax
    };
    if s.own.contains(&xmax) {
        return Ok(match s.tuplecids.get(&tid) {
            Some(&(_, cmax)) if cmax != u32::MAX => cmax >= s.curcid,
            _ => true,
        });
    }
    if crate::xact::xid_precedes(xmax, s.xmin) {
        return Ok(m & HEAP_XMAX_COMMITTED == 0 && !c.xid_did_commit(xmax)?);
    }
    Ok(!s.committed.contains(&xmax))
}

/// Sequential scan over a heap's main fork, yielding visible tuples in
/// physical order. After an `Err` the scan is finished.
pub struct HeapScan<'a> {
    cluster: crate::ClusterRef<'a>,
    vis: Vis<'a>,
    rel: RelFileLocator,
    nblocks: u32,
    next_block: u32,
    /// The current page, copied out of its frame (see the bufmgr design
    /// note on reading in place).
    page: ScanPage,
    /// The current page's normal tuples as [`Self::load`] found them
    /// (`rs_vistuples`), the next one to look at, and the one
    /// [`Self::advance`] reached (index + 1; 0: none).
    items: Vec<Item>,
    next_item: usize,
    cur: usize,
    /// A corrupt line pointer or tuple header after `items` on the page
    /// (`lp_off`, length): the error the scan reports on reaching it.
    bad: Option<(u16, usize)>,
    max_off: u16,
    done: bool,
    /// Blocks read since `take_blocks`: from our modified pages (hits) and
    /// from disk.
    hits: u32,
    reads: u32,
    /// Prune pages on reaching them ([`Self::prune_on_access`]), and the
    /// dead tuples that removed since [`Self::take_pruned`].
    prune: Option<crate::vacuumlazy::PruneOpt>,
    pruned: u64,
    /// A temporary relation's current page stays pinned in its local
    /// buffer while the scan is on it (`rs_cbuf`), also between a
    /// cursor's FETCHes.
    pin: Option<crate::bufmgr::LocalPin>,
    /// The block we hold a pin on (the page being read).
    pinned: Option<crate::BufPin>,
    /// The blocks after it, read ahead and pinned (a read stream's), with
    /// whether each was in the pool; with I/O workers, how many it keeps
    /// pinned (`readahead_distance`).
    ahead: std::collections::VecDeque<(crate::BufPin, bool)>,
    distance: u32,
    /// `BAS_BULKREAD` for a big table ([`crate::bufmgr::Buffers::scan_strategy`]).
    strategy: Option<crate::bufmgr::Strategy>,
    /// A parallel scan's share of the blocks ([`Self::set_parallel`]).
    parallel: Option<ParallelChunk>,
    /// [`Vis::Latest`]'s snapshot and the lock owner it is registered
    /// under ([`Cluster::scan_snapshot`]).
    latest: Option<(Snapshot, u64)>,
    /// The current page was all-visible when read, and the scan didn't
    /// start during recovery ([`Self::page_all_visible`]).
    all_visible: bool,
    in_recovery: bool,
}

/// A scan's page buffer, handed on to the thread's next scan when the scan
/// drops: allocating and zeroing 8 kB per SeqScan was ~5% of executor startup
/// per statement. Every read copies a whole page in before looking at it, so
/// the stale contents are never seen.
struct ScanPage(Option<Box<[u8; BLCKSZ]>>);

thread_local!(static SPARE_PAGE: std::cell::Cell<Option<Box<[u8; BLCKSZ]>>> = const { std::cell::Cell::new(None) });

impl ScanPage {
    fn new() -> Self {
        ScanPage(Some(
            SPARE_PAGE.take().unwrap_or_else(|| Box::new([0; BLCKSZ])),
        ))
    }
}

impl Drop for ScanPage {
    fn drop(&mut self) {
        SPARE_PAGE.set(self.0.take());
    }
}

impl std::ops::Deref for ScanPage {
    type Target = [u8; BLCKSZ];
    // (inline: a scan's per-tuple `current` goes through it)
    #[inline]
    fn deref(&self) -> &[u8; BLCKSZ] {
        self.0.as_deref().expect("scan page")
    }
}

impl std::ops::DerefMut for ScanPage {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8; BLCKSZ] {
        self.0.as_deref_mut().expect("scan page")
    }
}

/// A normal tuple of a scan's current page as [`HeapScan::load`] found
/// it: its line pointer and header fields (`page_collect_tuples`), parsed
/// once per page rather than per call.
#[derive(Clone, Copy, Debug)]
struct Item {
    off: u16,
    start: u16,
    len: u16,
    infomask2: u16,
    infomask: u16,
    hoff: u8,
    xmin: TransactionId,
    xmax: TransactionId,
    cid: u32,
    ctid: (u32, u16),
}

/// The normal tuples of `page` (line pointers `1..=max_off`) into `items`
/// (`page_collect_tuples` without its visibility test). A corrupt line
/// pointer or tuple header stops it: its `lp_off` and length, for the
/// error the scan reports when it gets there.
fn collect(page: &[u8], max_off: u16, items: &mut Vec<Item>) -> Option<(u16, usize)> {
    items.clear();
    for off in 1..=max_off {
        let lp = page::item_id(page, off);
        if lp.flags != LP_NORMAL {
            continue;
        }
        let (start, len) = (lp.off as usize, lp.len as usize);
        if start < HEADER_SIZE || start + len > BLCKSZ || len < HEADER_LEN {
            return Some((lp.off, len));
        }
        // (read_header's checks)
        let d = &page[start..start + len];
        let (infomask2, infomask, hoff) = (u16_at(d, 18), u16_at(d, 20), d[22]);
        let natts = (infomask2 & HEAP_NATTS_MASK) as usize;
        let bitmap = match infomask & HEAP_HASNULL {
            0 => 0,
            _ => natts.div_ceil(8),
        };
        if (hoff as usize) < HEADER_LEN + bitmap || hoff as usize > len {
            return Some((lp.off, len));
        }
        items.push(Item {
            off,
            start: lp.off,
            len: lp.len,
            infomask2,
            infomask,
            hoff,
            xmin: u32_at(d, 0),
            xmax: u32_at(d, 4),
            cid: u32_at(d, 8),
            ctid: (
                (u16_at(d, 12) as u32) << 16 | u16_at(d, 14) as u32,
                u16_at(d, 16),
            ),
        });
    }
    None
}

/// A parallel heap scan's shared state (`ParallelBlockTableScanDescData`):
/// the blocks it scans (the first participant's first block and count:
/// `phs_startblock`, `phs_numblock`) and how many are handed out. Shared by
/// the leader and its workers.
#[derive(Debug, Default)]
pub struct ParallelBlocks {
    nblocks: std::sync::OnceLock<(u32, u32)>,
    nallocated: std::sync::atomic::AtomicU64,
}

// matches src/backend/access/table/tableam.c
const PARALLEL_SEQSCAN_NCHUNKS: u32 = 2048;
const PARALLEL_SEQSCAN_RAMPDOWN_CHUNKS: u32 = 64;
const PARALLEL_SEQSCAN_MAX_CHUNK_SIZE: u32 = 8192;

/// One participant's chunk of a parallel scan
/// (`ParallelBlockTableScanWorkerData`).
struct ParallelChunk {
    shared: std::sync::Arc<ParallelBlocks>,
    start: u32,
    chunk_size: u32,
    remaining: u32,
    nallocated: u64,
    /// The chunk after this one, claimed early by the scan's look-ahead
    /// ([`Self::queued`]): its first block and size.
    queued: Option<(u64, u32)>,
}

impl ParallelChunk {
    /// `table_block_parallelscan_nextpage` (start block 0, no syncscan):
    /// consecutive blocks a chunk at a time, chunks halving near the end.
    // matches src/backend/access/table/tableam.c table_block_parallelscan_nextpage
    fn next(&mut self, nblocks: u32) -> Option<u32> {
        let n = nblocks as u64;
        let allocated = if self.remaining > 0 {
            self.remaining -= 1;
            self.nallocated += 1;
            self.nallocated
        } else {
            let (first, size) = self.queued.take().unwrap_or_else(|| self.claim(nblocks));
            self.nallocated = first;
            self.remaining = size - 1;
            self.nallocated
        };
        (allocated < n).then_some(allocated as u32)
    }

    /// The next chunk: its first block and size.
    fn claim(&mut self, nblocks: u32) -> (u64, u32) {
        // (uint32 arithmetic, wrapping as in C)
        let ramp = nblocks.wrapping_sub(
            self.chunk_size
                .wrapping_mul(PARALLEL_SEQSCAN_RAMPDOWN_CHUNKS),
        );
        if self.chunk_size > 1 && self.nallocated > ramp as u64 {
            self.chunk_size >>= 1;
        }
        let first = (self.shared.nallocated)
            .fetch_add(self.chunk_size as u64, std::sync::atomic::Ordering::Relaxed);
        (first, self.chunk_size)
    }

    /// The chunk [`Self::next`] goes on with after this one, claimed now
    /// for a read stream looking past this one's end (stock's read stream
    /// callback calls `table_block_parallelscan_nextpage` ahead of use):
    /// its blocks as `first..end`, empty past the end of the scan.
    fn queued(&mut self, nblocks: u32) -> (u32, u32) {
        let (first, size) = match self.queued {
            Some(q) => q,
            None => {
                let q = self.claim(nblocks);
                *self.queued.insert(q)
            }
        };
        let n = nblocks as u64;
        (first.min(n) as u32, (first + size as u64).min(n) as u32)
    }
}

impl<'a> HeapScan<'a> {
    pub(crate) fn new(
        cluster: &'a Cluster,
        rel: RelFileLocator,
        vis: Vis<'a>,
    ) -> Result<HeapScan<'a>> {
        Self::with(crate::ClusterRef::Borrowed(cluster), rel, vis)
    }

    fn with(cluster: crate::ClusterRef<'a>, rel: RelFileLocator, vis: Vis<'a>) -> Result<Self> {
        // before the length: what it sees committed is in those blocks
        let latest = matches!(vis, Vis::Latest).then(|| cluster.scan_snapshot(rel.db));
        let forget = |o| cluster.forget_scan_snapshot(o);
        let nblocks = (cluster.buffers)
            .nblocks(&cluster.smgr, rel, Fork::Main)
            .inspect_err(|_| latest.iter().for_each(|l| forget(l.1)))?;
        let strategy = match rel.backend {
            None => cluster.buffers.scan_strategy(nblocks),
            Some(_) => None,
        };
        let in_recovery = cluster.in_recovery();
        Ok(HeapScan {
            cluster,
            vis,
            rel,
            nblocks,
            next_block: 0,
            page: ScanPage::new(),
            items: Vec::new(),
            next_item: 0,
            cur: 0,
            bad: None,
            max_off: 0,
            done: false,
            hits: 0,
            reads: 0,
            prune: None,
            pruned: 0,
            pin: None,
            pinned: None,
            ahead: Default::default(),
            distance: 0,
            strategy,
            parallel: None,
            latest,
            all_visible: false,
            in_recovery,
        })
    }

    /// Scan only this participant's share of a parallel scan's blocks
    /// (`table_block_parallelscan_startblock_init`), of those in the
    /// [`Self::set_block_range`] set first if any.
    // matches src/backend/access/table/tableam.c table_block_parallelscan_startblock_init
    pub fn set_parallel(&mut self, shared: std::sync::Arc<ParallelBlocks>) {
        let (start, count) = *(shared.nblocks).get_or_init(|| {
            let start = self.next_block.min(self.nblocks);
            (start, self.nblocks - start)
        });
        (self.next_block, self.nblocks) = (start, start + count);
        let chunk_size = (count / PARALLEL_SEQSCAN_NCHUNKS)
            .max(1)
            .next_power_of_two()
            .min(PARALLEL_SEQSCAN_MAX_CHUNK_SIZE);
        self.parallel = Some(ParallelChunk {
            shared,
            start,
            chunk_size,
            remaining: 0,
            nallocated: 0,
            queued: None,
        });
    }

    /// `heap_rescan`: start over at the first block, the relation's length
    /// read again (`initscan`). `false` (nothing done) for a parallel scan
    /// or one with its own snapshot; not for one with a block range.
    // matches src/backend/access/heap/heapam.c heap_rescan
    pub fn rescan(&mut self) -> Result<bool> {
        if self.parallel.is_some() || self.latest.is_some() {
            return Ok(false);
        }
        self.release();
        self.unpin();
        self.unpin_ahead();
        let c = &self.cluster;
        self.nblocks = c.buffers.nblocks(&c.smgr, self.rel, Fork::Main)?;
        self.strategy = match self.rel.backend {
            None => c.buffers.scan_strategy(self.nblocks),
            Some(_) => None,
        };
        (self.next_block, self.max_off, self.distance) = (0, 0, 0);
        self.done = false;
        self.all_visible = false;
        Ok(true)
    }

    /// The relation scanned.
    #[inline]
    pub fn rel(&self) -> RelFileLocator {
        self.rel
    }

    /// `heap_set_tidrange`: only blocks `start..end` are read.
    pub fn set_block_range(&mut self, start: u32, end: u32) {
        self.next_block = start;
        self.nblocks = self.nblocks.min(end);
    }

    fn release(&mut self) {
        if let Some(p) = self.pin.take() {
            self.cluster.buffers.unpin(p);
        }
    }

    /// Prune each page as it's reached (`heap_prepare_pagescan`'s
    /// `heap_page_prune_opt`).
    pub fn prune_on_access(&mut self, o: crate::vacuumlazy::PruneOpt) {
        self.prune = Some(o);
    }

    /// Let go of the page we were on (`ReleaseBuffer`), and its tuples.
    fn unpin(&mut self) {
        self.items.clear();
        (self.next_item, self.cur, self.bad) = (0, 0, None);
        if let Some(p) = self.pinned.take() {
            self.cluster.unpin(p);
        }
    }

    /// Let go of the blocks read ahead.
    fn unpin_ahead(&mut self) {
        while let Some((p, _)) = self.ahead.pop_front() {
            self.cluster.unpin(p);
        }
    }

    /// Copy block `blk` of the frame `pin` holds into our page and take
    /// in its tuples ([`Self::take_copy`]); `None` if the frame no longer
    /// holds it.
    fn take_frame(&mut self, pin: &crate::BufPin) -> Option<Option<TransactionId>> {
        let (c, page) = (&*self.cluster, &mut self.page);
        let i = pin.frame.expect("pinned frame");
        let copy = |p: &[u8]| page.copy_from_slice(p);
        (c.buffers).read_frame(i, pin.rel, Fork::Main, pin.blk, copy)?;
        Some(self.take_copy())
    }

    /// The highest line pointer of `page` and its flags, its tuples into
    /// `items` ([`collect`]).
    fn scan_page(page: &[u8], items: &mut Vec<Item>) -> (u16, u16, Option<(u16, usize)>) {
        if page::is_new(page) {
            items.clear();
            return (0, 0, None);
        }
        let max_off = page::max_offset(page);
        let bad = collect(page, max_off, items);
        (max_off, page::header(page).flags, bad)
    }

    /// Take in the tuples of the page in `self.page`; its prune hint if
    /// it is worth pruning ([`crate::vacuumlazy::prune_wanted_page`]).
    fn take_copy(&mut self) -> Option<TransactionId> {
        let (max_off, flags, bad) = Self::scan_page(&self.page[..], &mut self.items);
        (self.max_off, self.bad) = (max_off, bad);
        self.all_visible = !self.in_recovery && flags & page::PD_ALL_VISIBLE != 0;
        (self.prune.as_ref()).and_then(|o| crate::vacuumlazy::prune_wanted_page(&self.page[..], o))
    }

    /// Make block `blkno` the current page, pinned (`read_stream_next_buffer`);
    /// the scan goes on with the `left` blocks after it. A shared
    /// relation's scan reads blocks after it along with it when it isn't
    /// in the pool, or with I/O workers keeps reads of the next ones going
    /// ([`Self::look_ahead`]).
    fn load(&mut self, blkno: u32, left: u32) -> Result<()> {
        self.release();
        self.unpin();
        let mut pin = None;
        if self.rel.backend.is_none() {
            let aio = (left > 0 || self.parallel.is_some()) && self.cluster.buffers.async_reads();
            if self.ahead.front().is_some_and(|p| p.0.blk == blkno) {
                pin = self.ahead.pop_front();
            } else {
                self.unpin_ahead();
                let (c, st) = (&*self.cluster, self.strategy.as_ref());
                // (with workers, only this block now; the rest come behind)
                let ahead = if aio {
                    0
                } else {
                    left.min(c.buffers.read_ahead_limit())
                };
                c.pin_run(self.rel, blkno, ahead, st, &mut self.ahead)?;
                pin = self.ahead.pop_front();
            }
            if let Some((_, hit)) = pin {
                *if hit { &mut self.hits } else { &mut self.reads } += 1;
            }
            if aio && let Err(e) = self.look_ahead(blkno, left) {
                if let Some((p, _)) = pin {
                    self.cluster.unpin(p);
                }
                return Err(e);
            }
        }
        let pin = pin.map(|p| p.0);
        let mut hint = None;
        if let Some(p) = pin {
            match self.take_frame(&p) {
                Some(h) => {
                    hint = h;
                    self.pinned = Some(p);
                }
                None => self.cluster.unpin(p),
            }
        }
        let c = &*self.cluster;
        if self.pinned.is_none() {
            let (ours, pin) = (c.buffers).read_pinned(
                &c.io,
                &c.smgr,
                self.rel,
                Fork::Main,
                blkno,
                &mut self.page,
                true,
            )?;
            self.pin = pin;
            if ours {
                self.hits += 1;
            } else {
                self.reads += 1;
            }
            hint = self.take_copy();
        }
        // heap_page_prune_opt: the horizon (which takes a lock) last
        let c = &*self.cluster;
        if let (Some(o), Some(x)) = (&self.prune, hint)
            && crate::xact::xid_precedes(x, c.removable_horizon(self.rel, o.top_xid))
        {
            let ours = self.pinned.is_some() as u32;
            if let Some(n) = crate::vacuumlazy::prune_opt_ours(c, self.rel, blkno, o, ours)? {
                self.pruned += n;
                // read it again, pruned
                let pin = self.pinned.take();
                let again = (pin.as_ref())
                    .is_some_and(|p| p.frame.is_some() && self.take_frame(p).is_some());
                self.pinned = pin;
                if !again {
                    let c = &*self.cluster;
                    (c.buffers).read(
                        &c.io,
                        &c.smgr,
                        self.rel,
                        Fork::Main,
                        blkno,
                        &mut self.page,
                    )?;
                    self.take_copy();
                }
            }
        }
        if self.pinned.is_none() {
            self.pinned = Some(self.cluster.pin(self.rel, blkno));
        }
        Ok(())
    }

    /// `read_stream_look_ahead`: keep up to `distance` blocks after `blkno`
    /// (of the `left` the scan goes on with) pinned, those not in the pool
    /// being read by the I/O workers meanwhile, in combined reads. The
    /// distance doubles when a read was needed and shrinks over cached
    /// blocks, between one combined read and
    /// [`crate::bufmgr::Buffers::read_stream_max`].
    // matches src/backend/storage/aio/read_stream.c read_stream_look_ahead
    fn look_ahead(&mut self, blkno: u32, left: u32) -> Result<()> {
        let c = &*self.cluster;
        let combine = c.buffers.read_ahead_limit() + 1;
        if combine == 1 {
            return Ok(());
        }
        let st = self.strategy.as_ref();
        let max = c.buffers.read_stream_max(st);
        self.distance = self.distance.clamp(combine, max);
        let mut end = blkno as u64 + 1 + left as u64;
        let mut next = self.ahead.back().map_or(blkno + 1, |p| p.0.blk + 1);
        // (whole combined reads, two at a time when the distance allows:
        // one worker wakeup for both)
        let room = self.distance.saturating_sub(self.ahead.len() as u32);
        let want = (2 * combine).min(self.distance / 2).max(combine);
        if room < want {
            return Ok(());
        }
        if next as u64 >= end {
            // past a parallel scan's chunk: on into the next one
            let Some(p) = &mut self.parallel else {
                return Ok(());
            };
            let (first, last) = p.queued(self.nblocks - p.start);
            let (first, last) = (p.start + first, p.start + last);
            next = next.max(first);
            end = last as u64;
            if next as u64 >= end {
                return Ok(());
            }
        }
        let n = ((room / combine * combine) as u64).min(end - next as u64) as u32;
        let misses = c.start_reads(self.rel, next, n, st, &mut self.ahead)?;
        self.distance = match misses {
            0 => self.distance.saturating_sub(n).max(combine),
            _ => (self.distance * 2).min(max),
        };
        Ok(())
    }

    /// The blocks read since the last call as (hits, reads), for the
    /// statistics (`pgstat_count_buffer_hit` / `_read`).
    #[inline]
    pub fn take_blocks(&mut self) -> (u32, u32) {
        (
            std::mem::take(&mut self.hits),
            std::mem::take(&mut self.reads),
        )
    }

    /// The dead tuples pruning removed since the last call.
    #[inline]
    pub fn take_pruned(&mut self) -> u64 {
        std::mem::take(&mut self.pruned)
    }

    /// The number of blocks the scan covers.
    pub fn nblocks(&self) -> u32 {
        self.nblocks
    }

    /// Read block `blk` and make it the current page, for a scan that
    /// picks its blocks itself (a sample scan); [`Self::tuple_at`] reads
    /// its tuples.
    pub fn goto_block(&mut self, blk: u32) -> Result<()> {
        self.next_block = blk + 1;
        self.load(blk, 0)
    }

    /// Every tuple of the current page is visible to every MVCC snapshot:
    /// the page was all-visible when read (`page_collect_tuples`' shortcut;
    /// not for snapshots taken during recovery, nor here for scans begun
    /// in it).
    // matches src/backend/access/heap/heapam.c heap_prepare_pagescan
    #[inline]
    pub fn page_all_visible(&self) -> bool {
        self.all_visible
    }

    /// The highest line pointer of the current page.
    pub fn max_offset(&self) -> u16 {
        self.max_off
    }

    /// The tuple at line pointer `off` of the current page (no visibility
    /// check), `None` if it is not a normal one.
    pub fn tuple_at(&self, off: u16) -> Result<Option<HeapTuple>> {
        let at = (self.next_block - 1, off);
        Ok(Self::view_at(&self.page[..], self.rel, at)?.map(|t| t.to_owned()))
    }

    /// The tuple at line pointer `off` of `page` (block `blk` of `rel`),
    /// in place; `None` if it is not a normal one.
    #[inline]
    fn view_at(
        page: &[u8],
        rel: RelFileLocator,
        (blk, off): (u32, u16),
    ) -> Result<Option<HeapTuple<&[u8]>>> {
        let lp = page::item_id(page, off);
        if lp.flags != LP_NORMAL {
            return Ok(None);
        }
        let (start, len) = (lp.off as usize, lp.len as usize);
        if start < HEADER_SIZE || start + len > BLCKSZ || len < HEADER_LEN {
            return Err(corrupted(lp.off, len));
        }
        let mut t = HeapTuple {
            tid: (blk, off),
            xmin: 0,
            xmax: 0,
            cid: 0,
            ctid: (0, 0),
            infomask2: 0,
            infomask: 0,
            hoff: 0,
            data: &page[start..start + len],
            lp_off: lp.off,
            rel: Some(rel),
        };
        t.read_header()?;
        Ok(Some(t))
    }

    /// Move to the next visible tuple ([`Self::current`]); `false` at
    /// the end. After an `Err` the scan is finished.
    #[inline]
    pub fn advance(&mut self) -> Result<bool> {
        // (the next tuple of the page, for a scan checking no visibility)
        if matches!(self.vis, Vis::Raw) && self.next_item < self.items.len() {
            self.next_item += 1;
            self.cur = self.next_item;
            return Ok(true);
        }
        self.advance_slow()
    }

    #[inline(never)]
    fn advance_slow(&mut self) -> Result<bool> {
        if self.done {
            return Ok(false);
        }
        match self.step() {
            Ok(true) => Ok(true),
            r => {
                self.done = true;
                self.items.clear();
                (self.next_item, self.cur) = (0, 0);
                r
            }
        }
    }

    /// The tuple the last successful [`Self::advance`] reached, in its
    /// page: valid until the next `advance` (copy it with
    /// [`HeapTuple::to_owned`] to keep it).
    #[inline]
    pub fn current(&self) -> HeapTuple<&[u8]> {
        let it = (self.cur.checked_sub(1))
            .and_then(|i| self.items.get(i))
            .expect("HeapScan::current before advance");
        self.view(it)
    }

    #[inline]
    fn view(&self, it: &Item) -> HeapTuple<&[u8]> {
        let (start, len) = (it.start as usize, it.len as usize);
        let data = &self.page[start..start + len];
        HeapTuple {
            tid: (self.next_block - 1, it.off),
            xmin: it.xmin,
            xmax: it.xmax,
            cid: it.cid,
            ctid: it.ctid,
            infomask2: it.infomask2,
            infomask: it.infomask,
            hoff: it.hoff,
            data,
            lp_off: it.start,
            rel: Some(self.rel),
        }
    }

    fn step(&mut self) -> Result<bool> {
        loop {
            let Some(it) = self.items.get(self.next_item).copied() else {
                if let Some((off, len)) = self.bad.take() {
                    return Err(corrupted(off, len));
                }
                // (the blocks to read ahead: the rest of a parallel
                // scan's chunk, which are consecutive)
                let next = match &mut self.parallel {
                    Some(p) => (p.next(self.nblocks - p.start)).map(|b| (p.start + b, p.remaining)),
                    None => (self.next_block < self.nblocks).then_some((self.next_block, u32::MAX)),
                };
                let Some((blk, left)) = next else {
                    self.release();
                    self.unpin();
                    self.unpin_ahead();
                    return Ok(false);
                };
                self.next_block = blk + 1;
                self.load(blk, left.min(self.nblocks - blk - 1))?;
                continue;
            };
            self.next_item += 1;
            let ok = match &self.vis {
                Vis::Raw => true,
                Vis::Mvcc(..) if self.all_visible => true,
                vis => {
                    let t = &self.view(&it);
                    match vis {
                        Vis::Latest => {
                            let snap = &self.latest.as_ref().expect("Latest scan snapshot").0;
                            visible(t, snap, &self.cluster)?
                        }
                        Vis::Mvcc(x, snap) => satisfies_mvcc(t, snap, x)?,
                        Vis::Toast => satisfies_toast(t),
                        Vis::Historic(h) => satisfies_historic(t, self.rel, h, &self.cluster)?,
                        Vis::Raw => true,
                    }
                }
            };
            if ok {
                self.cur = self.next_item;
                return Ok(true);
            }
        }
    }
}

impl HeapScan<'static> {
    /// A scan returning every normal tuple (no visibility check) that
    /// owns its hold on the cluster, so it can live across calls (a
    /// cursor's executor); the caller checks `satisfies_mvcc`.
    pub fn shared(cluster: std::sync::Arc<Cluster>, rel: RelFileLocator) -> Result<Self> {
        Self::with(crate::ClusterRef::Shared(cluster), rel, Vis::Raw)
    }
}

impl Drop for HeapScan<'_> {
    fn drop(&mut self) {
        self.release();
        self.unpin();
        self.unpin_ahead();
        if let Some((_, owner)) = self.latest.take() {
            self.cluster.forget_scan_snapshot(owner);
        }
    }
}

impl Iterator for HeapScan<'_> {
    type Item = Result<HeapTuple>;

    fn next(&mut self) -> Option<Result<HeapTuple>> {
        match self.advance() {
            Ok(true) => Some(Ok(self.current().to_owned())),
            Ok(false) => None,
            Err(e) => Some(Err(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Participants of a parallel scan get every block exactly once.
    #[test]
    fn parallel_chunks_cover_blocks_once() {
        for nblocks in [0u32, 1, 7, 3000, 20000] {
            let shared = std::sync::Arc::new(ParallelBlocks::default());
            let size = (nblocks / PARALLEL_SEQSCAN_NCHUNKS)
                .max(1)
                .next_power_of_two();
            let mut ps: Vec<ParallelChunk> = (0..3)
                .map(|_| ParallelChunk {
                    shared: shared.clone(),
                    start: 0,
                    chunk_size: size,
                    remaining: 0,
                    nallocated: 0,
                    queued: None,
                })
                .collect();
            let mut seen = vec![0u8; nblocks as usize];
            let mut done = [false; 3];
            let mut i = 0;
            while done.contains(&false) {
                if !done[i % 3] {
                    // (a look-ahead claiming the next chunk early, now and then)
                    if i % 7 == 0 {
                        let (first, end) = ps[i % 3].queued(nblocks);
                        assert!(first <= end && end <= nblocks);
                    }
                    match ps[i % 3].next(nblocks) {
                        Some(b) => seen[b as usize] += 1,
                        None => done[i % 3] = true,
                    }
                }
                i += 1;
            }
            assert!(seen.iter().all(|&n| n == 1), "nblocks {nblocks}");
        }
    }

    fn att(name: &str, typid: Oid, len: i16, byval: bool, align: u8, storage: u8) -> Attr {
        Attr {
            name: name.into(),
            typid,
            len,
            byval,
            align,
            storage,
        }
    }

    fn desc() -> Vec<Attr> {
        vec![
            att("b", 16, 1, true, b'c', b'p'),
            att("i8", 20, 8, true, b'd', b'p'),
            att("t", 25, -1, false, b'i', b'x'),
            att("i2", 21, 2, true, b's', b'p'),
            att("nm", 19, 64, false, b'c', b'p'),
            att("vec", 22, -1, false, b'i', b'p'), // int2vector: never short
            att("i4", 23, 4, true, b'i', b'p'),
        ]
    }

    fn first_row() -> Vec<Option<Datum>> {
        vec![
            Some(Datum::from_bool(true)),
            Some(Datum::from_i64(-5)),
            Some(Datum::from_bytes(&b"hi"[..])),
            Some(Datum::from_i16(7)),
            Some(Datum::from_bytes(types::namein("abc"))),
            Some(Datum::from_bytes(&[1u8, 2, 3][..])),
            Some(Datum::from_i32(-1)),
        ]
    }

    fn tuple(data: Vec<u8>) -> HeapTuple {
        HeapTuple::parse(data, (0, 1), 100).unwrap()
    }

    #[test]
    fn form_deform_round_trip() {
        let d = desc();
        let long = vec![b'x'; 300];
        for vals in [
            first_row(),
            vec![
                None,
                None,
                Some(Datum::from_bytes(long)),
                None,
                None,
                None,
                Some(Datum::from_i32(9)),
            ],
            vec![None; 7],
        ] {
            let t = tuple(form_tuple(&d, &vals).unwrap());
            assert_eq!(t.deform_with(&d, &mut |_| unreachable!()).unwrap(), vals);
            assert_eq!(t.natts(), 7);
            assert_eq!(t.hoff, 24); // 7 atts: the bitmap fits in byte 23
            assert_eq!(
                t.infomask & HEAP_HASNULL != 0,
                vals.iter().any(Option::is_none)
            );
            let varwidth = vals[2].is_some() || vals[5].is_some();
            assert_eq!(t.infomask & HEAP_HASVARWIDTH != 0, varwidth);
        }
    }

    /// Deforming in stages with one `DeformPos` for a whole scan (the
    /// fixed-width prefix kept across tuples, overwritten by ones with
    /// NULLs) gives what deforming all at once does.
    #[test]
    fn staged_deform_matches_whole() {
        // two copies of the columns: more than eight
        let d = [desc(), desc()].concat();
        let row = || [first_row(), first_row()].concat();
        let mut nulls = row();
        nulls[1] = None;
        nulls[11] = None;
        let rows = [row(), nulls, row(), vec![None; 14], row()];
        let mut pos = DeformPos::default();
        let mut out = Vec::new();
        for vals in &rows {
            let t = tuple(form_tuple(&d, vals).unwrap());
            pos.reset();
            for stage in [
                &[4][..],
                &[1, 2, 9],
                &[13, 6, 0],
                &[3, 5, 8, 10, 12],
                &[7, 11],
            ] {
                let mut need = [false; 14];
                stage.iter().for_each(|&i| need[i] = true);
                t.deform_into(
                    &d,
                    Some(&need),
                    &mut |_| unreachable!(),
                    &mut out,
                    Some(&mut pos),
                )
                .unwrap();
                stage
                    .iter()
                    .for_each(|&i| assert_eq!(out[i], vals[i], "column {i}"));
            }
        }
    }

    /// The lean deform gives what the general path does: the same values,
    /// and the same walk state for later stages, over tuples with and
    /// without NULLs, long values, fewer attributes than the descriptor
    /// (a column added later), and needs ending in the fixed prefix or
    /// past it; and it is taken for the common shape.
    #[test]
    fn lean_deform_matches_general() {
        let num = |s: &str| Some(Datum::from_bytes(s.as_bytes()));
        let d = vec![
            att("a", 23, 4, true, b'i', b'p'),
            att("b", 20, 8, true, b'd', b'p'),
            att("c", 21, 2, true, b's', b'p'),
            att("n1", 1700, -1, false, b'i', b'm'),
            att("ch", 1042, -1, false, b'i', b'x'),
            att("dt", 1082, 4, true, b'i', b'p'),
            att("f8", 701, 8, true, b'd', b'p'),
            att("nm", 19, 64, false, b'c', b'p'),
            att("t", 25, -1, false, b'i', b'x'),
            att("bo", 16, 1, true, b'c', b'p'),
        ];
        let row = |t: Option<Datum>| {
            vec![
                Some(Datum::from_i32(-7)),
                Some(Datum::from_i64(1 << 40)),
                Some(Datum::from_i16(3)),
                num("12.50"),
                num("R"),
                Some(Datum::from_i32(9000)),
                Some(Datum::from_i64(0x4024_0000_0000_0000)),
                Some(Datum::from_bytes(types::namein("abc"))),
                t,
                Some(Datum::from_bool(true)),
            ]
        };
        let mut nulls = row(num("x"));
        nulls[4] = None;
        let short = row(num("hello"));
        let rows = [
            (d.len(), short.clone()),
            (d.len(), row(Some(Datum::from_bytes(vec![b'y'; 300])))),
            (d.len(), nulls),
            (d.len(), short.clone()),
            (6, short[..6].to_vec()),
            (d.len(), row(num(""))),
        ];
        let needs: [&[usize]; 6] = [&[5], &[1], &[0, 2], &[3, 6], &[8], &[4, 9]];
        let (mut pl, mut pg) = (DeformPos::default(), DeformPos::default());
        let (mut ol, mut og) = (Vec::new(), Vec::new());
        let mut lean = 0;
        for _ in 0..2 {
            for (natts, vals) in &rows {
                let t = tuple(form_tuple(&d[..*natts], vals).unwrap());
                for stage in needs {
                    let mut need = vec![false; stage.iter().max().unwrap() + 1];
                    stage.iter().for_each(|&i| need[i] = true);
                    let general = |out: &mut Vec<_>, p: &mut DeformPos| {
                        t.deform_into(&d, Some(&need), &mut |_| unreachable!(), out, Some(p))
                            .unwrap()
                    };
                    pl.reset();
                    pg.reset();
                    if t.deform_lean(&d, &need, &mut ol, &mut pl) {
                        lean += 1;
                    } else {
                        general(&mut ol, &mut pl);
                    }
                    general(&mut og, &mut pg);
                    for &i in stage.iter().filter(|&&i| i < *natts) {
                        assert_eq!(ol[i], vals[i], "column {i}");
                        assert_eq!(og[i], vals[i], "column {i}");
                    }
                    assert_eq!((pl.valid, pl.next), (pg.valid, pg.next));
                    assert_eq!(pl.starts[..pl.valid], pg.starts[..pg.valid]);
                }
            }
        }
        assert!(lean >= 40, "lean path taken {lean} times");
    }

    /// Byte layout of `first_row`, as heap_fill_tuple writes it.
    #[test]
    fn layout_matches_fill_val() {
        let t = form_tuple(&desc(), &first_row()).unwrap();
        let data = &t[24..];
        assert_eq!(data[0], 1); // bool
        assert_eq!(&data[1..8], &[0; 7]); // pad to 8 for int8
        assert_eq!(&data[8..16], &(-5i64).to_le_bytes());
        assert_eq!(&data[16..19], &[0x07, b'h', b'i']); // short varlena, unaligned
        assert_eq!(data[19], 0); // pad to 2
        assert_eq!(&data[20..22], &7i16.to_le_bytes());
        assert_eq!(&data[22..25], b"abc"); // name, char-aligned
        // int2vector is plain storage: 4-byte header, aligned to 4.
        assert_eq!(&data[86..88], &[0, 0]);
        assert_eq!(&data[88..92], &(7u32 << 2).to_le_bytes());
        assert_eq!(&data[92..95], &[1, 2, 3]);
        assert_eq!(&data[96..100], &(-1i32).to_le_bytes());
        assert_eq!(data.len(), 100);
    }

    #[test]
    fn many_columns_bitmap() {
        let d: Vec<Attr> = (0..20)
            .map(|i| att(&format!("c{i}"), 23, 4, true, b'i', b'p'))
            .collect();
        let vals: Vec<Option<Datum>> = (0..20)
            .map(|i| (i % 3 != 0).then(|| Datum::from_i32(i)))
            .collect();
        let raw = form_tuple(&d, &vals).unwrap();
        assert_eq!(raw[22], 32); // 23 + 3 bitmap bytes, MAXALIGNed
        assert_eq!(
            tuple(raw).deform_with(&d, &mut |_| unreachable!()).unwrap(),
            vals
        );
    }
}
