//! contrib/amcheck: verify_common.c and verify_heapam.c here,
//! [`verify_nbtree`] and [`verify_gin`].

mod verify_gin;
mod verify_nbtree;

use crate::inspect::{
    ItemId, LP_DEAD, LP_REDIRECT, LP_UNUSED, i32d, i64d, item_id, max_off, open, relkind_detail,
    rows, s, txt, vm_status, xid_precedes,
};
use ext::storage::{Attribute, BLCKSZ, Fork, Page, Relation, Storage, XidStatus};
use ext::{Cx, Datum, Function, Library, Registry, Result, Rows, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "amcheck",
    register,
};

fn register(r: &mut Registry) {
    r.add("verify_heapam", Function::WithCxSet(verify_heapam));
    r.add(
        "bt_index_check",
        Function::WithCx(verify_nbtree::bt_index_check),
    );
    r.add(
        "bt_index_parent_check",
        Function::WithCx(verify_nbtree::bt_index_parent_check),
    );
    r.add(
        "gin_index_check",
        Function::WithCx(verify_gin::gin_index_check),
    );
}

// ---- verify_common.c ----

fn am_name(am: u32) -> &'static str {
    match am {
        403 => "btree",
        405 => "hash",
        783 => "gist",
        2742 => "gin",
        3580 => "brin",
        4000 => "spgist",
        _ => "unknown",
    }
}

/// The index of argument 0, checked as `amcheck_lock_relation_and_check`
/// and `amcheck_index_mainfork_expected` do (an index of access method
/// `am`, valid).
// matches contrib/amcheck/verify_common.c amcheck_lock_relation_and_check
fn open_index<'a>(
    cx: &'a dyn Cx,
    a: &[Option<Datum>],
    am: u32,
) -> Result<(&'a dyn Storage, Relation)> {
    // ponytail: no heavyweight lock (AccessShareLock / ShareLock on the
    // table and index).
    let (st, r) = open(cx, a[0].as_ref().unwrap().as_oid())?;
    if !matches!(r.relkind, b'i' | b'I') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not an index",
            r.name.as_str()
        ));
    }
    if r.relkind == b'I' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "expected index as targets for verification"
        )
        .detail(relkind_detail(r.relkind), vec![]));
    }
    if r.relam != am {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "expected \"%s\" index as targets for verification",
            am_name(am)
        )
        .detail(
            "Relation \"%s\" is a %s index.",
            ext::args![r.name.as_str(), am_name(r.relam)],
        ));
    }
    if !r.index.is_some_and(|i| i.valid) {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot check index \"%s\"",
            r.name.as_str()
        )
        .detail("Index is not valid.", vec![]));
    }
    Ok((st, r))
}

// htup_details.h
const HEAP_HASNULL: u16 = 0x0001;
const HEAP_HASEXTERNAL: u16 = 0x0004;
const HEAP_XMAX_KEYSHR_LOCK: u16 = 0x0010;
const HEAP_XMAX_EXCL_LOCK: u16 = 0x0040;
const HEAP_XMAX_LOCK_ONLY: u16 = 0x0080;
const HEAP_XMIN_COMMITTED: u16 = 0x0100;
const HEAP_XMIN_INVALID: u16 = 0x0200;
const HEAP_XMIN_FROZEN: u16 = HEAP_XMIN_COMMITTED | HEAP_XMIN_INVALID;
const HEAP_XMAX_COMMITTED: u16 = 0x0400;
const HEAP_XMAX_INVALID: u16 = 0x0800;
const HEAP_XMAX_IS_MULTI: u16 = 0x1000;
const HEAP_UPDATED: u16 = 0x2000;
const HEAP_NATTS_MASK: u16 = 0x07FF;
const HEAP_HOT_UPDATED: u16 = 0x4000;
const HEAP_ONLY_TUPLE: u16 = 0x8000;
/// `TOAST_MAX_CHUNK_SIZE` for 8 kB pages.
const TOAST_MAX_CHUNK_SIZE: i32 = 1996;

/// `MultiXactIdPrecedes`.
fn mxid_precedes(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

// ---- verify_heapam.c ----

/// `VARLENA_SIZE_LIMIT`.
const VARLENA_SIZE_LIMIT: i32 = 0x3FFF_FFFF;
/// `MAXALIGN(SizeofHeapTupleHeader)`.
const HEAP_HDR: u16 = 24;

/// `XidBoundsViolation`.
#[derive(Clone, Copy, PartialEq)]
enum Bounds {
    Invalid,
    InFuture,
    PrecedesClusterMin,
    PrecedesRelMin,
    Ok,
}

/// `ToastedAttribute`: an on-disk TOAST pointer to look up after the page.
struct Toasted {
    valueid: u32,
    extsize: i32,
    blkno: u32,
    offnum: u16,
    attnum: i32,
}

/// `HeapCheckContext`.
struct HeapCheck<'a> {
    st: &'a dyn Storage,
    rel: Relation,
    next_fxid: u64,
    oldest_fxid: u64,
    safe_xmin: u32,
    next_mxact: u32,
    oldest_mxact: u32,
    cached: Option<(u32, XidStatus)>,
    relfrozenxid: u32,
    relfrozenfxid: u64,
    relminmxid: u32,
    has_toast_rel: bool,
    /// Check the TOAST table's chunks.
    check_toast: bool,
    desc: Vec<Attribute>,
    blkno: u32,
    page: Page,
    offnum: u16,
    lp_off: usize,
    lp_len: usize,
    natts: usize,
    offset: usize,
    attnum: i32,
    tuple_could_be_pruned: bool,
    toasted: Vec<Toasted>,
    is_corrupt: bool,
    out: Vec<Vec<Option<Datum>>>,
}

fn u16_le(p: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([p[o], p[o + 1]])
}
fn u32_le(p: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([p[o], p[o + 1], p[o + 2], p[o + 3]])
}
/// `HeapTupleHeaderGetXmin` of the tuple at `off`.
fn xmin_at(p: &[u8], off: usize) -> u32 {
    if u16_le(p, off + 20) & HEAP_XMIN_FROZEN == HEAP_XMIN_FROZEN {
        2
    } else {
        u32_le(p, off)
    }
}
fn alignby(align: u8) -> usize {
    match align {
        b'd' => 8,
        b'i' => 4,
        b's' => 2,
        _ => 1,
    }
}
/// `VARSIZE_ANY` of the varlena at `v` (`att_addlength_pointer`, attlen -1).
fn varsize_any(v: &[u8]) -> usize {
    match v.first().copied().unwrap_or(0) {
        0x01 => {
            // VARHDRSZ_EXTERNAL + VARTAG_SIZE
            2 + match v.get(1).copied().unwrap_or(0) {
                1..=3 => 8,
                18 => 16,
                _ => 0,
            }
        }
        b if b & 1 == 1 => (b >> 1) as usize,
        _ if v.len() >= 4 => ((u32_le(v, 0) >> 2) & 0x3FFF_FFFF) as usize,
        _ => 0,
    }
}

impl HeapCheck<'_> {
    /// The tuple header bytes, `lp_len` long (more if corrupt, never past
    /// the page).
    fn hdr(&self) -> &[u8] {
        &self.page[self.lp_off..]
    }
    /// `HeapTupleHeaderGetXmin` (FrozenTransactionId when frozen).
    fn xmin(&self) -> u32 {
        xmin_at(&self.page[..], self.lp_off)
    }
    fn raw_xmax(&self) -> u32 {
        u32_le(self.hdr(), 4)
    }
    fn infomask(&self) -> u16 {
        u16_le(self.hdr(), 20)
    }
    fn infomask2(&self) -> u16 {
        u16_le(self.hdr(), 18)
    }
    fn hoff(&self) -> usize {
        self.hdr()[22] as usize
    }

    /// `report_corruption`.
    fn report(&mut self, msg: String) {
        self.report_at(self.blkno, self.offnum, self.attnum, msg);
    }
    fn report_at(&mut self, blkno: u32, offnum: u16, attnum: i32, msg: String) {
        self.out.push(vec![
            i64d(blkno as i64),
            i32d(offnum as i64),
            (attnum >= 0).then(|| Datum::from_i32(attnum)),
            txt(msg),
        ]);
        self.is_corrupt = true;
    }

    /// `FullTransactionIdFromXidAndCtx`.
    fn fxid(&self, xid: u32) -> u64 {
        if xid < 3 {
            return xid as u64;
        }
        let diff = (self.next_fxid as u32).wrapping_sub(xid) as i32;
        if diff > 0 && (self.next_fxid - 3) < diff as u64 {
            3
        } else {
            (self.next_fxid as i64 - diff as i64) as u64
        }
    }
    fn epoch_xid(f: u64) -> (u32, u32) {
        ((f >> 32) as u32, f as u32)
    }

    /// `update_cached_xid_range`.
    fn update_cached_xid_range(&mut self) -> Result<()> {
        let r = self.st.xid_range()?;
        self.next_fxid = r.next_full_xid;
        self.oldest_fxid = self.fxid(r.oldest_xid);
        Ok(())
    }

    /// `update_cached_mxid_range` (`ReadMultiXactIdRange`).
    fn update_cached_mxid_range(&mut self) -> Result<()> {
        let r = self.st.xid_range()?;
        (self.oldest_mxact, self.next_mxact) = (r.oldest_mxid, r.next_mxid);
        Ok(())
    }

    /// `check_mxid_in_range`.
    fn check_mxid_in_range(&self, mxid: u32) -> Bounds {
        let precedes = mxid_precedes;
        if mxid == 0 {
            Bounds::Invalid
        } else if precedes(mxid, self.relminmxid) {
            Bounds::PrecedesRelMin
        } else if precedes(mxid, self.oldest_mxact) {
            Bounds::PrecedesClusterMin
        } else if !precedes(mxid, self.next_mxact) {
            Bounds::InFuture
        } else {
            Bounds::Ok
        }
    }

    /// `check_mxid_valid_in_rel`.
    fn check_mxid_valid_in_rel(&mut self, mxid: u32) -> Result<Bounds> {
        if self.check_mxid_in_range(mxid) == Bounds::Ok {
            return Ok(Bounds::Ok);
        }
        self.update_cached_mxid_range()?;
        Ok(self.check_mxid_in_range(mxid))
    }

    /// `get_xid_status`.
    fn xid_status(&mut self, xid: u32) -> Result<(Bounds, XidStatus)> {
        if xid == 0 {
            return Ok((Bounds::Invalid, XidStatus::Committed));
        }
        if xid == 1 || xid == 2 {
            return Ok((Bounds::Ok, XidStatus::Committed));
        }
        let mut f = self.fxid(xid);
        if !(self.oldest_fxid <= f && f < self.next_fxid) {
            self.update_cached_xid_range()?;
            f = self.fxid(xid);
        }
        if self.next_fxid <= f {
            return Ok((Bounds::InFuture, XidStatus::Committed));
        }
        if f < self.oldest_fxid {
            return Ok((Bounds::PrecedesClusterMin, XidStatus::Committed));
        }
        if f < self.relfrozenfxid {
            return Ok((Bounds::PrecedesRelMin, XidStatus::Committed));
        }
        if let Some((x, s)) = self.cached
            && x == xid
        {
            return Ok((Bounds::Ok, s));
        }
        let s = self.st.xid_status(xid)?;
        self.cached = Some((xid, s));
        Ok((Bounds::Ok, s))
    }

    /// `HeapTupleHeaderGetUpdateXid`.
    fn update_xid(&self) -> Result<u32> {
        let m = self.infomask();
        if m & HEAP_XMAX_INVALID == 0 && m & HEAP_XMAX_IS_MULTI != 0 && m & HEAP_XMAX_LOCK_ONLY == 0
        {
            return self.st.multixact_update_xid(self.raw_xmax());
        }
        Ok(self.raw_xmax())
    }

    /// `check_tuple_header`.
    fn check_tuple_header(&mut self) -> Result<bool> {
        let infomask = self.infomask();
        let curr_xmax = self.update_xid()?;
        let hoff = self.hoff();
        let mut result = true;
        if hoff > self.lp_len {
            self.report(format!(
                "data begins at offset {hoff} beyond the tuple length {}",
                self.lp_len
            ));
            result = false;
        }
        if infomask & HEAP_XMAX_COMMITTED != 0 && infomask & HEAP_XMAX_IS_MULTI != 0 {
            self.report("multixact should not be marked committed".into());
        }
        if infomask & (HEAP_XMAX_COMMITTED | HEAP_XMAX_INVALID)
            == HEAP_XMAX_COMMITTED | HEAP_XMAX_INVALID
        {
            self.report("tuple marked as datum tuple in table".into());
        }
        if curr_xmax == 0 && self.infomask2() & HEAP_HOT_UPDATED != 0 {
            self.report("tuple has been HOT updated, but xmax is 0".into());
        }
        if self.infomask2() & HEAP_ONLY_TUPLE != 0 && infomask & HEAP_UPDATED == 0 {
            self.report("tuple is heap only, but not the result of an update".into());
        }
        let hasnull = infomask & HEAP_HASNULL != 0;
        let expected_hoff = if hasnull {
            (23 + self.natts.div_ceil(8)).next_multiple_of(8)
        } else {
            HEAP_HDR as usize
        };
        if hoff != expected_hoff {
            let n = self.natts;
            self.report(match (hasnull, n == 1) {
                (true, true) => format!(
                    "tuple data should begin at byte {expected_hoff}, but actually begins at byte {hoff} (1 attribute, has nulls)"
                ),
                (true, false) => format!(
                    "tuple data should begin at byte {expected_hoff}, but actually begins at byte {hoff} ({n} attributes, has nulls)"
                ),
                (false, true) => format!(
                    "tuple data should begin at byte {expected_hoff}, but actually begins at byte {hoff} (1 attribute, no nulls)"
                ),
                (false, false) => format!(
                    "tuple data should begin at byte {expected_hoff}, but actually begins at byte {hoff} ({n} attributes, no nulls)"
                ),
            });
            result = false;
        }
        Ok(result)
    }

    /// The report of an xid out of bounds: `what` (e.g. "xmin 5") and the
    /// limit it broke.
    fn bounds_msg(&self, b: Bounds, what: &str) -> String {
        let (lim, (e, x)) = match b {
            Bounds::InFuture => (
                "equals or exceeds next valid transaction ID",
                Self::epoch_xid(self.next_fxid),
            ),
            Bounds::PrecedesClusterMin => (
                "precedes oldest valid transaction ID",
                Self::epoch_xid(self.oldest_fxid),
            ),
            _ => (
                "precedes relation freeze threshold",
                Self::epoch_xid(self.relfrozenfxid),
            ),
        };
        format!("{what} {lim} {e}:{x}")
    }

    /// `check_tuple_visibility`: whether to check the attributes, and
    /// xmin's status if it is known.
    fn check_tuple_visibility(&mut self) -> Result<(bool, Option<XidStatus>)> {
        self.tuple_could_be_pruned = true;
        let infomask = self.infomask();
        let xmin = self.xmin();
        let (b, xmin_status) = self.xid_status(xmin)?;
        let status_ok = match b {
            Bounds::Invalid => return Ok((false, None)),
            Bounds::Ok => Some(xmin_status),
            b => {
                let m = self.bounds_msg(b, &format!("xmin {xmin}"));
                self.report(m);
                return Ok((false, None));
            }
        };
        if infomask & HEAP_XMIN_COMMITTED == 0 {
            if infomask & (HEAP_XMIN_COMMITTED | HEAP_XMIN_INVALID) == HEAP_XMIN_INVALID {
                return Ok((false, status_ok));
            }
            let moved = if infomask & 0x4000 != 0 {
                Some("off")
            } else if infomask & 0x8000 != 0 {
                Some("in")
            } else {
                None
            };
            if let Some(dir) = moved {
                let xvac = u32_le(self.hdr(), 8);
                let (b, xvac_status) = self.xid_status(xvac)?;
                let what =
                    format!("old-style VACUUM FULL transaction ID {xvac} for moved {dir} tuple");
                match b {
                    Bounds::Invalid => {
                        self.report(format!(
                            "old-style VACUUM FULL transaction ID for moved {dir} tuple is invalid"
                        ));
                        return Ok((false, status_ok));
                    }
                    Bounds::Ok => {}
                    b => {
                        let m = self.bounds_msg(b, &what);
                        self.report(m);
                        return Ok((false, status_ok));
                    }
                }
                match xvac_status {
                    XidStatus::Current => {
                        self.report(format!("{what} matches our current transaction ID"));
                        return Ok((false, status_ok));
                    }
                    XidStatus::InProgress => {
                        self.report(format!("{what} appears to be in progress"));
                        return Ok((false, status_ok));
                    }
                    XidStatus::Committed if dir == "off" => return Ok((true, status_ok)),
                    XidStatus::Aborted if dir == "in" => return Ok((true, status_ok)),
                    _ => {}
                }
            } else if xmin_status != XidStatus::Committed {
                return Ok((false, status_ok));
            }
        }
        if infomask & HEAP_XMAX_IS_MULTI != 0 {
            let xmax = self.raw_xmax();
            match self.check_mxid_valid_in_rel(xmax)? {
                Bounds::Invalid => {
                    self.report("multitransaction ID is invalid".into());
                    return Ok((true, status_ok));
                }
                Bounds::PrecedesRelMin => {
                    self.report(format!(
                        "multitransaction ID {xmax} precedes relation minimum multitransaction ID threshold {}",
                        self.relminmxid
                    ));
                    return Ok((true, status_ok));
                }
                Bounds::PrecedesClusterMin => {
                    self.report(format!(
                        "multitransaction ID {xmax} precedes oldest valid multitransaction ID threshold {}",
                        self.oldest_mxact
                    ));
                    return Ok((true, status_ok));
                }
                Bounds::InFuture => {
                    self.report(format!(
                        "multitransaction ID {xmax} equals or exceeds next valid multitransaction ID {}",
                        self.next_mxact
                    ));
                    return Ok((true, status_ok));
                }
                Bounds::Ok => {}
            }
        }
        if infomask & HEAP_XMAX_INVALID != 0
            || infomask & HEAP_XMAX_LOCK_ONLY != 0
            || infomask & (HEAP_XMAX_IS_MULTI | HEAP_XMAX_EXCL_LOCK | HEAP_XMAX_KEYSHR_LOCK)
                == HEAP_XMAX_EXCL_LOCK
        {
            self.tuple_could_be_pruned = false;
            return Ok((true, status_ok));
        }
        let multi = infomask & HEAP_XMAX_IS_MULTI != 0;
        let xmax = if multi {
            self.st.multixact_update_xid(self.raw_xmax())?
        } else {
            self.raw_xmax()
        };
        let (b, xmax_status) = self.xid_status(xmax)?;
        match b {
            Bounds::Invalid if multi => {
                self.report("update xid is invalid".into());
                return Ok((true, status_ok));
            }
            Bounds::Invalid => {
                self.tuple_could_be_pruned = false;
                return Ok((true, status_ok));
            }
            Bounds::Ok => {}
            b => {
                let what = if multi { "update xid" } else { "xmax" };
                let m = self.bounds_msg(b, &format!("{what} {xmax}"));
                self.report(m);
                return Ok((multi, status_ok));
            }
        }
        self.tuple_could_be_pruned =
            xmax_status == XidStatus::Committed && xid_precedes(xmax, self.safe_xmin);
        Ok((true, status_ok))
    }

    /// `check_tuple_attribute`.
    fn check_tuple_attribute(&mut self) -> bool {
        let infomask = self.infomask();
        let hoff = self.hoff();
        let att = self.desc[self.attnum as usize].clone();
        let tp = self.lp_off + hoff;
        let byte = |o: usize| self.page.get(tp + o).copied().unwrap_or(0);
        if hoff + self.offset > self.lp_len {
            self.report(format!(
                "attribute with length {} starts at offset {} beyond total tuple length {}",
                att.len as u32,
                hoff + self.offset,
                self.lp_len
            ));
            return false;
        }
        if infomask & HEAP_HASNULL != 0 {
            let a = self.attnum as usize;
            if self.hdr()[23 + a / 8] & (1 << (a % 8)) == 0 {
                return true;
            }
        }
        let rest = |s: &Self, o: usize| -> Vec<u8> { s.page[(tp + o).min(BLCKSZ)..].to_vec() };
        if att.len != -1 {
            self.offset = self.offset.next_multiple_of(alignby(att.align));
            self.offset += if att.len > 0 {
                att.len as usize
            } else {
                let r = rest(self, self.offset);
                r.iter().position(|&c| c == 0).map_or(r.len(), |n| n + 1)
            };
            if hoff + self.offset > self.lp_len {
                self.report(format!(
                    "attribute with length {} ends at offset {} beyond total tuple length {}",
                    att.len as u32,
                    hoff + self.offset,
                    self.lp_len
                ));
                return false;
            }
            return true;
        }
        if byte(self.offset) == 0 {
            self.offset = self.offset.next_multiple_of(alignby(att.align));
        }
        let v = rest(self, self.offset);
        let external = v.first() == Some(&0x01);
        if external {
            let tag = v.get(1).copied().unwrap_or(0);
            if tag != 18 {
                self.report(format!("toasted attribute has unexpected TOAST tag {tag}"));
                return false;
            }
        }
        self.offset += varsize_any(&v);
        if hoff + self.offset > self.lp_len {
            self.report(format!(
                "attribute with length {} ends at offset {} beyond total tuple length {}",
                att.len as u32,
                hoff + self.offset,
                self.lp_len
            ));
            return false;
        }
        if !external {
            return true;
        }
        // varatt_external after the two header bytes
        let rawsize = u32_le(&v, 2) as i32;
        let extinfo = u32_le(&v, 6);
        let valueid = u32_le(&v, 10);
        let extsize = (extinfo & 0x3FFF_FFFF) as i32;
        if rawsize > VARLENA_SIZE_LIMIT {
            self.report(format!(
                "toast value {valueid} rawsize {rawsize} exceeds limit {VARLENA_SIZE_LIMIT}"
            ));
        }
        if extsize < rawsize - 4 {
            let cmid = extinfo >> 30;
            if cmid > 1 {
                self.report(format!(
                    "toast value {valueid} has invalid compression method id {cmid}"
                ));
            }
        }
        if infomask & HEAP_HASEXTERNAL == 0 {
            self.report(format!(
                "toast value {valueid} is external but tuple header flag HEAP_HASEXTERNAL not set"
            ));
            return true;
        }
        if !self.has_toast_rel {
            self.report(format!(
                "toast value {valueid} is external but relation has no toast relation"
            ));
            return true;
        }
        if !self.check_toast {
            return true;
        }
        if !self.tuple_could_be_pruned {
            self.toasted.push(Toasted {
                valueid,
                extsize,
                blkno: self.blkno,
                offnum: self.offnum,
                attnum: self.attnum,
            });
        }
        true
    }

    /// `check_tuple`.
    fn check_tuple(&mut self) -> Result<Option<XidStatus>> {
        if !self.check_tuple_header()? {
            return Ok(None);
        }
        let (ok, xmin_status) = self.check_tuple_visibility()?;
        if !ok {
            return Ok(xmin_status);
        }
        if self.desc.len() < self.natts {
            self.report(format!(
                "number of attributes {} exceeds maximum {} expected for table",
                self.natts,
                self.desc.len()
            ));
            return Ok(xmin_status);
        }
        self.offset = 0;
        self.attnum = 0;
        while (self.attnum as usize) < self.natts {
            if !self.check_tuple_attribute() {
                break;
            }
            self.attnum += 1;
        }
        self.attnum = -1;
        Ok(xmin_status)
    }

    /// `check_toasted_attribute` + `check_toast_tuple`.
    fn check_toasted_attribute(&mut self, ta: &Toasted) -> Result<()> {
        let max = TOAST_MAX_CHUNK_SIZE;
        let last_chunk_seq = (ta.extsize - 1) / max;
        let mut expected = 0i32;
        let mut found = false;
        let rep = |s: &mut Self, m: String| s.report_at(ta.blkno, ta.offnum, ta.attnum, m);
        let id = ta.valueid;
        for t in self.st.toast_chunks(&self.rel, ta.valueid)? {
            found = true;
            let d = &t[t[22] as usize..];
            let isnull = |a: usize| {
                u16_le(&t, 20) & HEAP_HASNULL != 0 && t[23 + a / 8] & (1 << (a % 8)) == 0
            };
            if isnull(1) {
                rep(
                    self,
                    format!("toast value {id} has toast chunk with null sequence number"),
                );
                continue;
            }
            let chunk_seq = u32_le(d, 4) as i32;
            if chunk_seq != expected {
                rep(
                    self,
                    format!(
                        "toast value {id} index scan returned chunk {chunk_seq} when expecting chunk {expected}"
                    ),
                );
            }
            expected = chunk_seq + 1;
            if isnull(2) {
                rep(
                    self,
                    format!("toast value {id} chunk {chunk_seq} has null data"),
                );
                continue;
            }
            let chunk = &d[8..];
            let chunksize = if chunk[0] & 0x03 == 0 {
                ((u32_le(chunk, 0) >> 2) & 0x3FFF_FFFF) as i32 - 4
            } else if chunk[0] & 1 == 1 {
                (chunk[0] >> 1) as i32 - 1
            } else {
                rep(
                    self,
                    format!(
                        "toast value {id} chunk {chunk_seq} has invalid varlena header {:x}",
                        u32_le(chunk, 0)
                    ),
                );
                continue;
            };
            if chunk_seq > last_chunk_seq {
                rep(
                    self,
                    format!(
                        "toast value {id} chunk {chunk_seq} follows last expected chunk {last_chunk_seq}"
                    ),
                );
                continue;
            }
            let expected_size = if chunk_seq < last_chunk_seq {
                max
            } else {
                ta.extsize - last_chunk_seq * max
            };
            if chunksize != expected_size {
                rep(
                    self,
                    format!(
                        "toast value {id} chunk {chunk_seq} has size {}, but expected size {}",
                        chunksize as u32, expected_size as u32
                    ),
                );
            }
        }
        if !found {
            rep(self, format!("toast value {id} not found in toast table"));
        } else if expected <= last_chunk_seq {
            rep(
                self,
                format!(
                    "toast value {id} was expected to end at chunk {last_chunk_seq}, but ended while expecting chunk {expected}"
                ),
            );
        }
        Ok(())
    }

    /// One page of `verify_heapam`'s loop.
    fn check_page(&mut self) -> Result<()> {
        let maxoff = max_off(&self.page[..]) as usize;
        let mut predecessor = vec![0u16; maxoff + 2];
        let mut successor = vec![0u16; maxoff + 2];
        let mut lp_valid = vec![false; maxoff + 2];
        let mut xmin_status: Vec<Option<XidStatus>> = vec![None; maxoff + 2];
        for off in 1..=maxoff {
            self.offnum = off as u16;
            let id = item_id(&self.page[..], off as u16);
            if id.flags == LP_UNUSED || id.flags == LP_DEAD {
                continue;
            }
            if id.flags == LP_REDIRECT {
                let rd = id.off as usize;
                if rd < 1 {
                    self.report(format!(
                        "line pointer redirection to item at offset {rd} precedes minimum offset 1"
                    ));
                    continue;
                }
                if rd > maxoff {
                    self.report(format!(
                        "line pointer redirection to item at offset {rd} exceeds maximum offset {maxoff}"
                    ));
                    continue;
                }
                let rdi = item_id(&self.page[..], rd as u16);
                let m = match rdi.flags {
                    LP_UNUSED => "redirected line pointer points to an unused item",
                    LP_DEAD => "redirected line pointer points to a dead item",
                    LP_REDIRECT => {
                        "redirected line pointer points to another redirected line pointer"
                    }
                    _ => "",
                };
                if !m.is_empty() {
                    self.report(format!("{m} at offset {rd}"));
                    continue;
                }
                lp_valid[off] = true;
                successor[off] = rd as u16;
                continue;
            }
            self.lp_len = id.len as usize;
            self.lp_off = id.off as usize;
            if !self.lp_off.is_multiple_of(8) {
                self.report(format!(
                    "line pointer to page offset {} is not maximally aligned",
                    self.lp_off
                ));
                continue;
            }
            if self.lp_len < HEAP_HDR as usize {
                self.report(format!(
                    "line pointer length {} is less than the minimum tuple header size {HEAP_HDR}",
                    self.lp_len
                ));
                continue;
            }
            if self.lp_off + self.lp_len > BLCKSZ {
                self.report(format!(
                    "line pointer to page offset {} with length {} ends beyond maximum page offset {BLCKSZ}",
                    self.lp_off, self.lp_len
                ));
                continue;
            }
            lp_valid[off] = true;
            self.natts = (self.infomask2() & HEAP_NATTS_MASK) as usize;
            xmin_status[off] = self.check_tuple()?;
            let h = self.hdr();
            let (nextblk, nextoff) = (
                (u16_le(h, 12) as u32) << 16 | u16_le(h, 14) as u32,
                u16_le(h, 16) as usize,
            );
            if nextblk == self.blkno && nextoff != off && (1..=maxoff).contains(&nextoff) {
                successor[off] = nextoff as u16;
            }
        }
        // HOT chains
        self.attnum = -1;
        for off in 1..=maxoff {
            self.offnum = off as u16;
            let next = successor[off] as usize;
            if next == 0 || !lp_valid[next] {
                continue;
            }
            let curr_lp = item_id(&self.page[..], off as u16);
            let next_lp = item_id(&self.page[..], next as u16);
            let heap_only =
                |p: &[u8], lp: &ItemId| u16_le(p, lp.off as usize + 18) & HEAP_ONLY_TUPLE != 0;
            if curr_lp.flags == LP_REDIRECT {
                if !heap_only(&self.page[..], &next_lp) {
                    self.report(format!(
                        "redirected line pointer points to a non-heap-only tuple at offset {next}"
                    ));
                }
                if predecessor[next] != 0 {
                    self.report(format!(
                        "redirect line pointer points to offset {next}, but offset {} also points there",
                        predecessor[next]
                    ));
                    continue;
                }
                predecessor[next] = off as u16;
                continue;
            }
            if next_lp.flags == LP_REDIRECT {
                continue;
            }
            self.lp_off = curr_lp.off as usize;
            let curr_xmax = self.update_xid()?;
            let curr_xmin = self.xmin();
            let curr_hot = self.infomask2() & HEAP_HOT_UPDATED != 0;
            let next_xmin = xmin_at(&self.page[..], next_lp.off as usize);
            if curr_xmax == 0 || curr_xmax != next_xmin {
                continue;
            }
            if predecessor[next] != 0 {
                self.report(format!(
                    "tuple points to new version at offset {next}, but offset {} also points there",
                    predecessor[next]
                ));
                continue;
            }
            predecessor[next] = off as u16;
            let next_heap_only = heap_only(&self.page[..], &next_lp);
            if !curr_hot && next_heap_only {
                self.report(format!(
                    "non-heap-only update produced a heap-only tuple at offset {next}"
                ));
            }
            if curr_hot && !next_heap_only {
                self.report(format!(
                    "heap-only update produced a non-heap only tuple at offset {next}"
                ));
            }
            match (xmin_status[off], xmin_status[next]) {
                (Some(XidStatus::InProgress), Some(XidStatus::Committed))
                    if self.st.xid_status(curr_xmin)? == XidStatus::InProgress =>
                {
                    self.report(format!(
                        "tuple with in-progress xmin {curr_xmin} was updated to produce a tuple at offset {off} with committed xmin {next_xmin}"
                    ));
                }
                (Some(XidStatus::Aborted), Some(XidStatus::InProgress)) => {
                    self.report(format!(
                        "tuple with aborted xmin {curr_xmin} was updated to produce a tuple at offset {off} with in-progress xmin {next_xmin}"
                    ));
                }
                (Some(XidStatus::Aborted), Some(XidStatus::Committed)) => {
                    self.report(format!(
                        "tuple with aborted xmin {curr_xmin} was updated to produce a tuple at offset {off} with committed xmin {next_xmin}"
                    ));
                }
                _ => {}
            }
        }
        for off in 1..=maxoff {
            self.offnum = off as u16;
            if matches!(
                xmin_status[off],
                Some(XidStatus::Committed | XidStatus::InProgress)
            ) && predecessor[off] == 0
            {
                let lp = item_id(&self.page[..], off as u16);
                if lp.flags != LP_REDIRECT
                    && u16_le(&self.page[..], lp.off as usize + 18) & HEAP_ONLY_TUPLE != 0
                {
                    self.report("tuple is root of chain but is marked as heap-only tuple".into());
                }
            }
        }
        for ta in std::mem::take(&mut self.toasted) {
            self.check_toasted_attribute(&ta)?;
        }
        Ok(())
    }
}

// matches contrib/amcheck/verify_heapam.c verify_heapam
fn verify_heapam(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    for (i, what) in ["relation", "on_error_stop", "check_toast", "skip"]
        .iter()
        .enumerate()
    {
        if a[i].is_none() {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "%s cannot be null", *what
            ));
        }
    }
    let skip = s(a[3].as_ref().unwrap()).to_ascii_lowercase();
    let skip_bits = match skip.as_str() {
        "all-visible" => 1,
        "all-frozen" => 2,
        "none" => 0,
        _ => {
            return Err(
                error!(sqlstate::INVALID_PARAMETER_VALUE, "invalid skip option").hint(
                    "Valid skip options are \"all-visible\", \"all-frozen\", and \"none\".",
                    vec![],
                ),
            );
        }
    };
    let (st, r) = open(cx, a[0].as_ref().unwrap().as_oid())?;
    let safe_xmin = st.snapshot_xmin()?;
    if !matches!(r.relkind, b'r' | b'm' | b't' | b'S') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot check relation \"%s\"",
            r.name.as_str()
        )
        .detail(relkind_detail(r.relkind), vec![]));
    }
    if r.relkind != b'S' && r.relam != 2 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "only heap AM is supported"
        ));
    }
    let n = st.nblocks(&r, Fork::Main)?;
    if n == 0 {
        return rows(vec![]);
    }
    let range = |i: usize, what: &str, dflt: u32| -> Result<u32> {
        match &a[i] {
            None => Ok(dflt),
            Some(d) => {
                let v = d.as_i64();
                if v < 0 || v >= n as i64 {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "%s block number must be between 0 and %u",
                        what,
                        n - 1
                    ));
                }
                Ok(v as u32)
            }
        }
    };
    let (first, last) = (range(4, "starting", 0)?, range(5, "ending", n - 1)?);
    let stop = a[1].as_ref().unwrap().as_bool();
    let check_toast = a[2].as_ref().unwrap().as_bool();
    let mut hc = HeapCheck {
        st,
        rel: r.clone(),
        next_fxid: 0,
        oldest_fxid: 0,
        safe_xmin,
        next_mxact: 0,
        oldest_mxact: 0,
        cached: None,
        relfrozenxid: r.frozenxid,
        relfrozenfxid: 0,
        relminmxid: r.minmxid,
        has_toast_rel: r.toastrelid != 0,
        check_toast: r.toastrelid != 0 && check_toast,
        desc: st.attributes(&r)?,
        blkno: 0,
        page: Box::new([0; BLCKSZ]),
        offnum: 0,
        lp_off: 0,
        lp_len: 0,
        natts: 0,
        offset: 0,
        attnum: -1,
        tuple_could_be_pruned: false,
        toasted: Vec::new(),
        is_corrupt: false,
        out: Vec::new(),
    };
    hc.update_cached_xid_range()?;
    hc.update_cached_mxid_range()?;
    hc.relfrozenfxid = hc.fxid(hc.relfrozenxid);
    let _ring = st.bulk_read();
    for blk in first..=last {
        if skip_bits != 0 && vm_status(st, &r, blk)? & skip_bits != 0 {
            continue;
        }
        hc.blkno = blk;
        hc.page = st.read_page(&r, Fork::Main, blk)?;
        hc.check_page()?;
        if stop && hc.is_corrupt {
            break;
        }
    }
    rows(hc.out)
}
