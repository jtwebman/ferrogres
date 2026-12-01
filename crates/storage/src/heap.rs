//! Heap tuples: header and infomask bits (src/include/access/htup_details.h),
//! null bitmap and attribute deforming (src/backend/access/common/
//! heaptuple.c `heap_deform_tuple`, src/include/access/tupmacs.h
//! `align_fetch_then_add`), simple visibility, and a sequential scan.

use crate::clog::{self, FIRST_NORMAL_XID, INVALID_XID, XidStatus};
use crate::page::{self, HEADER_SIZE, LP_NORMAL};
use crate::{BLCKSZ, Cluster, Fork, Oid, RelFileLocator, Smgr, TransactionId, u16_at, u32_at};
use errors::{PgError, Result, error, sqlstate};
use types::Datum;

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
const HEAP_LOCK_MASK: u16 = HEAP_XMAX_EXCL_LOCK | HEAP_XMAX_KEYSHR_LOCK;
// t_infomask2
pub const HEAP_NATTS_MASK: u16 = 0x07FF;
pub const HEAP_KEYS_UPDATED: u16 = 0x2000;
pub const HEAP_HOT_UPDATED: u16 = 0x4000;
pub const HEAP_ONLY_TUPLE: u16 = 0x8000;

/// One column of a tuple descriptor: the `pg_attribute` fields that
/// deforming (and later forming) needs.
#[derive(Clone, Debug, PartialEq, Eq)]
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

fn alignby(align: u8) -> usize {
    match align {
        b's' => 2,
        b'i' => 4,
        b'd' => 8,
        _ => 1,
    }
}

/// A heap tuple copied out of its page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeapTuple {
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
    pub data: Vec<u8>,
    /// `lp_off`, for error messages.
    lp_off: u16,
}

impl HeapTuple {
    /// Check and parse the header of a tuple found at `lp_off` on a page.
    pub fn parse(data: Vec<u8>, tid: (u32, u16), lp_off: u16) -> Result<HeapTuple> {
        let corrupt = || corrupted(lp_off, data.len());
        if data.len() < HEADER_LEN {
            return Err(corrupt());
        }
        let infomask2 = u16_at(&data, 18);
        let infomask = u16_at(&data, 20);
        let hoff = data[22];
        let natts = (infomask2 & HEAP_NATTS_MASK) as usize;
        let bitmap = if infomask & HEAP_HASNULL != 0 {
            natts.div_ceil(8)
        } else {
            0
        };
        if (hoff as usize) < HEADER_LEN + bitmap || hoff as usize > data.len() {
            return Err(corrupt());
        }
        Ok(HeapTuple {
            tid,
            xmin: u32_at(&data, 0),
            xmax: u32_at(&data, 4),
            cid: u32_at(&data, 8),
            ctid: (
                (u16_at(&data, 12) as u32) << 16 | u16_at(&data, 14) as u32,
                u16_at(&data, 16),
            ),
            infomask2,
            infomask,
            hoff,
            data,
            lp_off,
        })
    }

    /// Attributes physically present (`HeapTupleHeaderGetNatts`).
    pub fn natts(&self) -> usize {
        (self.infomask2 & HEAP_NATTS_MASK) as usize
    }

    /// `att_isnull` for a present attribute (0-based).
    fn is_null(&self, i: usize) -> bool {
        self.infomask & HEAP_HASNULL != 0 && self.data[HEADER_LEN + (i >> 3)] & (1 << (i & 7)) == 0
    }

    /// `heap_deform_tuple`: one value per `desc` entry, `None` for NULL.
    /// `desc` may be a prefix of the relation's columns (later ones are
    /// never touched, so e.g. a TOASTed `relacl` doesn't matter if you stop
    /// before it). Columns past the tuple's `natts` read as NULL.
    pub fn deform(&self, desc: &[Attr]) -> Result<Vec<Option<Datum>>> {
        let corrupt = || corrupted(self.lp_off, self.data.len());
        let tp = &self.data[self.hoff as usize..];
        let mut off = 0usize;
        let mut out = Vec::with_capacity(desc.len());
        for (i, a) in desc.iter().enumerate() {
            if i >= self.natts() || self.is_null(i) {
                out.push(None);
                continue;
            }
            let v = if a.len > 0 {
                off = off.next_multiple_of(alignby(a.align));
                let n = a.len as usize;
                let b = tp.get(off..off + n).ok_or_else(corrupt)?;
                off += n;
                if a.byval {
                    if !matches!(n, 1 | 2 | 4 | 8) {
                        return Err(corrupt());
                    }
                    let mut w = [0u8; 8];
                    w[..n].copy_from_slice(b);
                    Datum::ByVal(u64::from_le_bytes(w))
                } else {
                    Datum::from_bytes(b)
                }
            } else if a.len == -1 {
                // A pad byte is 0 and a 1-byte header has its low bit set.
                if tp.get(off).ok_or_else(corrupt)? & 1 == 0 {
                    off = off.next_multiple_of(alignby(a.align));
                }
                let rest = tp.get(off..).ok_or_else(corrupt)?;
                let n = types::varlena::total_size(rest).ok_or_else(corrupt)?;
                let (payload, _) = types::varlena::decode(rest)?;
                off += n;
                Datum::from_bytes(payload)
            } else if a.len == -2 {
                off = off.next_multiple_of(alignby(a.align));
                let rest = tp.get(off..).ok_or_else(corrupt)?;
                let n = rest.iter().position(|&c| c == 0).ok_or_else(corrupt)?;
                off += n + 1;
                Datum::from_bytes(&rest[..n])
            } else {
                return Err(corrupt());
            };
            out.push(Some(v));
        }
        Ok(out)
    }
}

fn corrupted(lp_off: u16, len: usize) -> PgError {
    error!(
        sqlstate::DATA_CORRUPTED,
        "corrupted line pointer: offset = %u, size = %zu", lp_off, len
    )
}

/// `HEAP_XMAX_IS_LOCKED_ONLY`.
fn xmax_locked_only(infomask: u16) -> bool {
    infomask & HEAP_XMAX_LOCK_ONLY != 0
        || infomask & (HEAP_XMAX_IS_MULTI | HEAP_LOCK_MASK) == HEAP_XMAX_EXCL_LOCK
}

fn committed(smgr: &Smgr, xid: TransactionId) -> Result<bool> {
    // Bootstrap and frozen xids are always committed; invalid never.
    if xid < FIRST_NORMAL_XID {
        return Ok(xid != INVALID_XID);
    }
    Ok(clog::status(smgr, xid)? == XidStatus::Committed)
}

/// Simple visibility: the tuple's inserter committed (hint bits, frozen,
/// or `pg_xact`) and its xmax is invalid, aborted, or only a locker.
///
/// Not MVCC: no snapshot, so this is "the latest committed version", which
/// is right for a stopped cluster only. In-progress and sub-committed xids
/// count as not committed (true after a clean shutdown; after a crash they
/// are aborted anyway). An updating MultiXact xmax is an error. Hint bits
/// are read, never set.
pub fn visible(t: &HeapTuple, smgr: &Smgr) -> Result<bool> {
    let m = t.infomask;
    let xmin_ok = if m & HEAP_XMIN_COMMITTED != 0 {
        true // also covers HEAP_XMIN_FROZEN
    } else if m & HEAP_XMIN_INVALID != 0 {
        false
    } else {
        committed(smgr, t.xmin)?
    };
    if !xmin_ok {
        return Ok(false);
    }
    if m & HEAP_XMAX_INVALID != 0 || t.xmax == INVALID_XID || xmax_locked_only(m) {
        return Ok(true);
    }
    if m & HEAP_XMAX_IS_MULTI != 0 {
        // ponytail: no pg_multixact reader yet; add with multixacts (phase 2).
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "MultiXact updaters are not supported yet"
        ));
    }
    if m & HEAP_XMAX_COMMITTED != 0 {
        return Ok(false);
    }
    Ok(!committed(smgr, t.xmax)?)
}

/// Sequential scan over a heap's main fork, yielding visible tuples in
/// physical order. After an `Err` the scan is finished.
pub struct HeapScan<'a> {
    cluster: &'a Cluster,
    rel: RelFileLocator,
    nblocks: u32,
    next_block: u32,
    page: Box<[u8; BLCKSZ]>,
    off: u16,
    max_off: u16,
    done: bool,
    /// WARNINGs raised while reading (checksum failures), for the caller to
    /// pass on to the client and log.
    pub notices: Vec<PgError>,
}

impl<'a> HeapScan<'a> {
    pub(crate) fn new(cluster: &'a Cluster, rel: RelFileLocator) -> Result<HeapScan<'a>> {
        let nblocks = cluster.smgr.nblocks(&rel, Fork::Main)?;
        Ok(HeapScan {
            cluster,
            rel,
            nblocks,
            next_block: 0,
            page: Box::new([0; BLCKSZ]),
            off: 0,
            max_off: 0,
            done: false,
            notices: Vec::new(),
        })
    }

    fn load(&mut self, blkno: u32) -> Result<()> {
        let smgr = &self.cluster.smgr;
        smgr.read_block(&self.rel, Fork::Main, blkno, &mut self.page)?;
        if let Err(warning) = page::verify(&self.page[..], blkno, self.cluster.checksums()) {
            self.notices.extend(warning);
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "invalid page in block %u of relation \"%s\"",
                blkno,
                self.rel.path(Fork::Main)
            ));
        }
        self.max_off = if page::is_new(&self.page[..]) {
            0
        } else {
            page::max_offset(&self.page[..])
        };
        self.off = 0;
        Ok(())
    }

    fn step(&mut self) -> Result<Option<HeapTuple>> {
        loop {
            if self.off >= self.max_off {
                if self.next_block >= self.nblocks {
                    return Ok(None);
                }
                self.next_block += 1;
                self.load(self.next_block - 1)?;
                continue;
            }
            self.off += 1;
            let lp = page::item_id(&self.page[..], self.off);
            if lp.flags != LP_NORMAL {
                continue;
            }
            let (start, len) = (lp.off as usize, lp.len as usize);
            if start < HEADER_SIZE || start + len > BLCKSZ || len < HEADER_LEN {
                return Err(corrupted(lp.off, len));
            }
            let t = HeapTuple::parse(
                self.page[start..start + len].to_vec(),
                (self.next_block - 1, self.off),
                lp.off,
            )?;
            if visible(&t, &self.cluster.smgr)? {
                return Ok(Some(t));
            }
        }
    }
}

impl Iterator for HeapScan<'_> {
    type Item = Result<HeapTuple>;

    fn next(&mut self) -> Option<Result<HeapTuple>> {
        if self.done {
            return None;
        }
        let r = self.step().transpose();
        if !matches!(r, Some(Ok(_))) {
            self.done = true;
        }
        r
    }
}
