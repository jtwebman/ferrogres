//! A sequence's one page, identical to stock's (src/backend/commands/sequence.c
//! `fill_seq_fork_with_data`, `read_seq_tuple`): block 0 has 8 bytes of
//! special space starting with `SEQ_MAGIC`, and one frozen heap tuple
//! `(last_value int8, log_cnt int8, is_called bool)` on line pointer 1.
//!
//! Changes go straight into the shared page, so they are not undone by
//! an abort (nextval is non-transactional); only the transactional
//! operations (ALTER SEQUENCE, RESTART) put a whole new file in place.
//! Every logged change is an `XLOG_SEQ_LOG` record carrying the whole
//! tuple ([`fill`], [`update`]); nextval logs ahead so most fetches log
//! nothing.

use crate::heap::{HEAP_XMAX_INVALID, HEAP_XMIN_FROZEN};
use crate::page;
use crate::xlog::{self, Put, Record};
use crate::{Attr, Cluster, Fork, RelFileLocator, Result, Transaction};
use errors::{error, sqlstate};
use types::Datum;

/// `SEQ_MAGIC`.
pub const SEQ_MAGIC: u32 = 0x1717;
const FROZEN_XID: u32 = 2;
/// `XLOG_SEQ_LOG`.
const XLOG_SEQ_LOG: u8 = 0x00;
/// Offset of the data in the tuple (`t_hoff`).
const HOFF: usize = 24;

/// `FormData_pg_sequence_data`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeqData {
    pub last_value: i64,
    pub log_cnt: i64,
    pub is_called: bool,
}

fn desc() -> Vec<Attr> {
    let a = |name: &str, typid, len, byval, align| Attr {
        name: name.into(),
        typid,
        len,
        byval,
        align,
        storage: b'p',
    };
    vec![
        a("last_value", 20, 8, true, b'd'),
        a("log_cnt", 20, 8, true, b'd'),
        a("is_called", 16, 1, true, b'c'),
    ]
}

/// The tuple `fill_seq_fork_with_data` puts on the page.
fn tuple(d: SeqData) -> Vec<u8> {
    let vals = [
        Some(Datum::from_i64(d.last_value)),
        Some(Datum::from_i64(d.log_cnt)),
        Some(Datum::from_bool(d.is_called)),
    ];
    let mut t = crate::heap::form_tuple(&desc(), &vals).expect("fixed-width tuple");
    t[0..4].copy_from_slice(&FROZEN_XID.to_le_bytes());
    // xmax 0, cmin 0, ctid (0,1)
    t[16..18].copy_from_slice(&1u16.to_le_bytes());
    let m = u16::from_le_bytes([t[20], t[21]]) | HEAP_XMAX_INVALID | HEAP_XMIN_FROZEN;
    t[20..22].copy_from_slice(&m.to_le_bytes());
    t
}

fn init_page(p: &mut [u8], d: SeqData) {
    page::init(p, 8);
    let special = page::header(p).special as usize;
    p[special..special + 4].copy_from_slice(&SEQ_MAGIC.to_le_bytes());
    page::add_heap_item(p, &tuple(d)).expect("sequence tuple fits");
}

/// `fill_seq_with_data`: the relation's (empty) files get the page, each
/// logged as `XLOG_SEQ_LOG` (`fill_seq_fork_with_data`); an unlogged
/// sequence has it in its init fork too (always logged).
pub fn fill(x: &Transaction, rel: RelFileLocator, unlogged: bool, d: SeqData) -> Result<()> {
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    let forks: &[Fork] = if unlogged {
        &[Fork::Main, Fork::Init]
    } else {
        &[Fork::Main]
    };
    for &fork in forks {
        let (blk, p) = pool.extend(&c.smgr, rel, fork, |p| init_page(p, d))?;
        let tup = tuple_on(&p[..], rel)?;
        if pool.needs_wal(&c.smgr, rel, fork) {
            log(x, &mut pool, rel, fork, blk, tup)?;
        }
    }
    Ok(())
}

/// The bytes of the tuple on `p`.
fn tuple_on(p: &[u8], rel: RelFileLocator) -> Result<Vec<u8>> {
    let at = data_at(p, rel)? - HOFF;
    Ok(p[at..at + page::item_id(p, 1).len as usize].to_vec())
}

/// `XLOG_SEQ_LOG` of block 0 (`REGBUF_WILL_INIT`) with `tup`: xl_seq_rec
/// (the locator), then the tuple. Stamps the page's LSN.
fn log(
    x: &Transaction,
    pool: &mut crate::bufmgr::Pool,
    rel: RelFileLocator,
    fork: Fork,
    blk: u32,
    tup: Vec<u8>,
) -> Result<()> {
    let c = x.cluster();
    let mut r = Record::new(xlog::RM_SEQ_ID, XLOG_SEQ_LOG, x.xid_if_any().unwrap_or(0));
    r.block(0, rel, fork, blk, xlog::REGBUF_WILL_INIT);
    r.main.locator(&rel);
    r.main.extend_from_slice(&tup);
    c.buffers.log(pool, &r).map(drop)
}

/// Write `d` into the data of the tuple at `at`.
fn put(p: &mut [u8], at: usize, d: SeqData) {
    p[at..at + 8].copy_from_slice(&d.last_value.to_le_bytes());
    p[at + 8..at + 16].copy_from_slice(&d.log_cnt.to_le_bytes());
    p[at + 16] = d.is_called as u8;
}

/// What a sequence change does to the page: the new tuple, and the tuple
/// to WAL-log if any (nextval logs the state some fetches ahead).
pub struct SeqChange {
    pub data: SeqData,
    pub log: Option<SeqData>,
}

/// Change the tuple in place under the buffer lock (sequence.c's
/// `read_seq_tuple` ... `UnlockReleaseBuffer`). `f` gets the tuple and
/// whether its last WAL record precedes the latest checkpoint's redo point
/// (`PageGetLSN(page) <= GetRedoRecPtr()`). If the change is logged and the
/// relation needs WAL, the top transaction gets an xid first
/// (`GetTopTransactionId`), so its commit flushes the record.
pub fn update(
    x: &Transaction,
    rel: RelFileLocator,
    f: impl FnOnce(SeqData, bool) -> Result<SeqChange>,
) -> Result<()> {
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    let wal = pool.needs_wal(&c.smgr, rel, Fork::Main);
    let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, 0)?;
    let at = data_at(&p[..], rel)?;
    let before_redo =
        wal && xlog::page_lsn(&p[..]) <= c.buffers.with_wal(false, |w, _| Ok(w.redo))?;
    let ch = f(data(&p[..], at), before_redo)?;
    match ch.log.filter(|_| wal) {
        None => {
            put(&mut p[..], at, ch.data);
            pool.skip_wal(rel, Fork::Main, 0);
        }
        Some(l) => {
            x.top_xid()?;
            put(&mut p[..], at, l);
            let tup = tuple_on(&p[..], rel)?;
            put(&mut p[..], at, ch.data);
            log(x, &mut pool, rel, Fork::Main, 0, tup)?;
        }
    }
    Ok(())
}

fn data(p: &[u8], at: usize) -> SeqData {
    let i = |o: usize| i64::from_le_bytes(p[at + o..at + o + 8].try_into().unwrap());
    SeqData {
        last_value: i(0),
        log_cnt: i(8),
        is_called: p[at + 16] != 0,
    }
}

/// Where the data of the tuple on `p` is, after `read_seq_tuple`'s checks.
fn data_at(p: &[u8], rel: RelFileLocator) -> Result<usize> {
    let h = page::header(p);
    let special = h.special as usize;
    let magic = p
        .get(special..special + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if page::is_new(p) || magic != Some(SEQ_MAGIC) {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "bad magic number in sequence \"%s\": %08X",
            rel.path(Fork::Main),
            magic.unwrap_or(0)
        ));
    }
    Ok(page::item_id(p, 1).off as usize + HOFF)
}

/// `read_seq_tuple`.
pub fn read(c: &Cluster, rel: RelFileLocator) -> Result<SeqData> {
    let mut pool = c.buffers.write(&c.io);
    let p = pool.lock_page(&c.smgr, rel, Fork::Main, 0)?;
    let at = data_at(&p[..], rel)?;
    Ok(data(&p[..], at))
}

/// sequence_xlog.c `seq_redo`: `XLOG_SEQ_LOG` (xl_seq_rec {locator}, then
/// the tuple) re-inits block 0 with the logged tuple.
pub fn seq_redo(redo: &mut crate::xlogrecovery::Redo, r: &crate::xlogreader::Rec) -> Result<bool> {
    if r.op() != XLOG_SEQ_LOG || r.main.len() < 12 {
        return Ok(false);
    }
    if let Some(p) = redo.page(r, 0)? {
        page::init(p, 8);
        let special = page::header(p).special as usize;
        p[special..special + 4].copy_from_slice(&SEQ_MAGIC.to_le_bytes());
        if page::add_heap_item(p, &r.main[12..]).is_none() {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "seq_redo: failed to add item to page"
            ));
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_layout() {
        let mut p = vec![0u8; crate::BLCKSZ];
        let d = SeqData {
            last_value: 7,
            log_cnt: 32,
            is_called: true,
        };
        init_page(&mut p, d);
        let h = page::header(&p);
        assert_eq!(h.special as usize, crate::BLCKSZ - 8);
        assert_eq!(h.lower, 28);
        let lp = page::item_id(&p, 1);
        assert_eq!(lp.len, 41);
        assert_eq!(lp.off as usize, crate::BLCKSZ - 8 - 48);
        assert_eq!(p[h.special as usize], 0x17);
    }
}
