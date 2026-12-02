//! A sequence's one page, identical to stock's (src/backend/commands/sequence.c
//! `fill_seq_fork_with_data`, `read_seq_tuple`): block 0 has 8 bytes of
//! special space starting with `SEQ_MAGIC`, and one frozen heap tuple
//! `(last_value int8, log_cnt int8, is_called bool)` on line pointer 1.
//!
//! Changes go straight into the shared page, so they are not undone by
//! an abort (nextval is non-transactional); only the transactional
//! operations (ALTER SEQUENCE, RESTART) put a whole new file in place.

use crate::heap::{HEAP_XMAX_INVALID, HEAP_XMIN_FROZEN};
use crate::page;
use crate::{Attr, Cluster, Fork, RelFileLocator, Result};
use errors::{error, sqlstate};
use types::Datum;

/// `SEQ_MAGIC`.
pub const SEQ_MAGIC: u32 = 0x1717;
const FROZEN_XID: u32 = 2;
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

/// `fill_seq_with_data`: the relation's (empty) files get the page; an
/// unlogged sequence has it in its init fork too.
pub fn fill(c: &Cluster, rel: RelFileLocator, unlogged: bool, d: SeqData) -> Result<()> {
    let mut pool = c.buffers.lock();
    pool.extend(&c.smgr, rel, Fork::Main, |p| init_page(p, d))?;
    if unlogged {
        pool.extend(&c.smgr, rel, Fork::Init, |p| init_page(p, d))?;
    }
    Ok(())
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
    let mut pool = c.buffers.lock();
    let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, 0)?;
    let at = data_at(&p[..], rel)?;
    let i = |o: usize| i64::from_le_bytes(p[at + o..at + o + 8].try_into().unwrap());
    Ok(SeqData {
        last_value: i(0),
        log_cnt: i(8),
        is_called: p[at + 16] != 0,
    })
}

/// Change the tuple in place.
pub fn write(c: &Cluster, rel: RelFileLocator, d: SeqData) -> Result<()> {
    let mut pool = c.buffers.lock();
    let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, 0)?;
    let at = data_at(&p[..], rel)?;
    p[at..at + 8].copy_from_slice(&d.last_value.to_le_bytes());
    p[at + 8..at + 16].copy_from_slice(&d.log_cnt.to_le_bytes());
    p[at + 16] = d.is_called as u8;
    Ok(())
}

/// sequence_xlog.c `seq_redo`: `XLOG_SEQ_LOG` (xl_seq_rec {locator}, then
/// the tuple) re-inits block 0 with the logged tuple.
pub fn seq_redo(redo: &mut crate::xlogrecovery::Redo, r: &crate::xlogreader::Rec) -> Result<bool> {
    if r.op() != 0x00 || r.main.len() < 12 {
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
