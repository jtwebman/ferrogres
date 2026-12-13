//! Reading WAL back (src/backend/access/transam/xlogreader.c): page and
//! segment headers (`XLogReaderValidatePageHeader`), records spanning
//! pages (`XLogDecodeNextRecord`), header and CRC checks
//! (`ValidXLogRecordHeader`, `ValidXLogRecord`) and the decoding of block
//! references (`DecodeXLogRecord`). The first record that fails a check is
//! the end of WAL; why is the LOG message stock prints there.

use crate::xlog::{Lsn, RECORD_HEADER, XLOG_BLCKSZ, record_crc};
use crate::{BLCKSZ, ControlFile, Fork, RelFileLocator, Smgr, u16_at, u32_at, u64_at};
use errors::{PgError, Result, error, report, sqlstate};

pub(crate) const XLOG_PAGE_MAGIC: u16 = 0xD122;
const XLP_FIRST_IS_CONTRECORD: u16 = 0x0001;
const XLP_LONG_HEADER: u16 = 0x0002;
const XLP_ALL_FLAGS: u16 = 0x0007;
/// `XLogRecordMaxSize`.
const MAX_RECORD: usize = 1020 * 1024 * 1024;

// xlogrecord.h
const BKPBLOCK_HAS_IMAGE: u8 = 0x10;
const BKPBLOCK_HAS_DATA: u8 = 0x20;
const BKPBLOCK_WILL_INIT: u8 = 0x40;
const BKPBLOCK_SAME_REL: u8 = 0x80;
const BKPIMAGE_HAS_HOLE: u8 = 0x01;
const BKPIMAGE_APPLY: u8 = 0x02;
pub const BKPIMAGE_COMPRESSED: u8 = 0x04 | 0x08 | 0x10;

/// A block image (`XLogRecordBlockImageHeader` and its bytes).
#[derive(Clone, Debug)]
pub struct Image {
    pub bytes: Vec<u8>,
    pub hole_off: usize,
    pub hole_len: usize,
    /// `bimg_info`.
    pub info: u8,
}

impl Image {
    pub fn apply(&self) -> bool {
        self.info & BKPIMAGE_APPLY != 0
    }

    /// `RestoreBlockImage`: the page (decompressed, the hole zeroed), or
    /// `None` if the image can't be decompressed.
    // matches xlogreader.c RestoreBlockImage
    pub fn page(&self) -> Option<Vec<u8>> {
        let (off, len) = (self.hole_off, self.hole_len);
        let raw = BLCKSZ - len;
        let unpacked;
        let bytes = match self.info & BKPIMAGE_COMPRESSED {
            0 => &self.bytes,
            0x04 => {
                unpacked = types::pglz::decompress(&self.bytes, raw, true)?;
                &unpacked
            }
            0x08 => {
                unpacked = types::lz4::decompress_safe(&self.bytes, raw)?;
                &unpacked
            }
            0x10 => {
                use std::io::Read;
                let mut v = Vec::with_capacity(raw);
                ruzstd::decoding::StreamingDecoder::new(&self.bytes[..])
                    .ok()
                    .and_then(|d| d.take(raw as u64 + 1).read_to_end(&mut v).ok())?;
                unpacked = v;
                &unpacked
            }
            _ => return None,
        };
        if bytes.len() != raw {
            return None;
        }
        let mut p = Vec::with_capacity(BLCKSZ);
        p.extend_from_slice(&bytes[..off]);
        p.resize(off + len, 0);
        p.extend_from_slice(&bytes[off..]);
        Some(p)
    }
}

/// A decoded block reference (`DecodedBkpBlock`).
#[derive(Clone, Debug)]
pub struct Block {
    pub id: u8,
    pub rel: RelFileLocator,
    pub fork: Fork,
    pub blk: u32,
    pub will_init: bool,
    pub image: Option<Image>,
    pub data: Vec<u8>,
}

/// A decoded record.
#[derive(Clone, Debug)]
pub struct Rec {
    /// Start (`ReadRecPtr`) and end (`EndRecPtr`, what pages get as LSN).
    pub lsn: Lsn,
    pub end: Lsn,
    pub rmid: u8,
    /// `xl_info`.
    pub info: u8,
    pub xid: u32,
    /// `xl_prev` and `xl_tot_len`.
    pub prev: Lsn,
    pub total_len: u32,
    pub blocks: Vec<Block>,
    pub main: Vec<u8>,
    /// `XLogRecGetOrigin` (0: none).
    pub origin: u16,
}

impl Rec {
    /// `xl_info` without the generic bits (`XLogRecGetInfo & ~XLR_INFO_MASK`).
    pub fn op(&self) -> u8 {
        self.info & 0xF0
    }

    pub fn block(&self, id: u8) -> Option<&Block> {
        self.blocks.iter().find(|b| b.id == id)
    }
}

fn hi(l: Lsn) -> u32 {
    (l >> 32) as u32
}
fn lo(l: Lsn) -> u32 {
    l as u32
}

/// Reads records from a data folder's `pg_wal`.
pub struct Reader<'a> {
    smgr: &'a Smgr,
    seg_size: u64,
    /// `expectedTLEs`: the timelines WAL may come from, newest first,
    /// with where each begins (xlogrecovery.c `XLogFileReadAnyTLI`).
    tles: Vec<(u32, Lsn)>,
    /// The timeline of the segment last read (`curFileTLI`); 0: none yet.
    file_tli: u32,
    /// Page headers' timelines must be in `tles` (archive recovery).
    check_tli: bool,
    /// The newest page read and its `xlp_tli` (`latestPagePtr`,
    /// `latestPageTLI`).
    latest_page: (u64, u32),
    sysid: u64,
    /// The page last read: its address and bytes.
    page: Option<(u64, Vec<u8>)>,
    /// Pages read from `pg_wal` so far (`pg_stat_io` WAL reads).
    pub reads: u64,
}

impl<'a> Reader<'a> {
    pub fn new(smgr: &'a Smgr, control: &ControlFile) -> Reader<'a> {
        Reader {
            smgr,
            seg_size: u32_at(&control.raw, 240) as u64,
            tles: vec![(control.timeline, 0)],
            file_tli: 0,
            check_tli: false,
            latest_page: (0, 0),
            sysid: control.system_identifier,
            page: None,
            reads: 0,
        }
    }

    pub fn seg_size(&self) -> u64 {
        self.seg_size
    }

    /// Drop the cached page: the segment may have grown since (standby).
    pub fn forget(&mut self) {
        self.page = None;
    }

    /// Read from the timelines `tles` (newest first, each with where it
    /// begins) instead of `pg_control`'s alone.
    pub fn set_timelines(&mut self, tles: Vec<(u32, Lsn)>) {
        self.tles = tles;
        self.check_tli = true;
        self.page = None;
    }

    /// The timeline of the segment last read (`EndOfLogTLI`).
    pub fn file_tli(&self) -> u32 {
        self.file_tli
    }

    /// The timelines whose segment may hold `pos`, newest first: begun by
    /// then, and not older than the segment read before.
    pub fn candidates(&self, pos: Lsn) -> Vec<u32> {
        let segno = pos / self.seg_size;
        (self.tles.iter())
            .take_while(|t| t.0 >= self.file_tli)
            .filter(|t| t.1 / self.seg_size <= segno)
            .map(|t| t.0)
            .collect()
    }

    /// The timeline of the segment `pos` is read from.
    pub fn seg_tli(&self, pos: Lsn) -> u32 {
        self.seg_name(pos).1
    }

    /// The segment holding `pos`: of the newest candidate timeline whose
    /// file is in `pg_wal`, else of the newest candidate.
    fn seg_name(&self, pos: u64) -> (String, u32) {
        let segno = pos / self.seg_size;
        let c = self.candidates(pos);
        let name = |t| crate::xlog::seg_file_name(t, segno, self.seg_size);
        let tli = (c.iter().copied())
            .find(|&t| c.len() == 1 || self.smgr.file_exists(&format!("pg_wal/{}", name(t))))
            .or(c.first().copied())
            .unwrap_or(self.tles[0].0);
        (name(tli), tli)
    }

    /// The page at `addr`, checked (`XLogReaderValidatePageHeader`): `Err`
    /// for an I/O error, `Ok(Err(why))` for the end of WAL.
    fn page(&mut self, addr: u64) -> Result<std::result::Result<&[u8], PgError>> {
        if self.page.as_ref().is_none_or(|p| p.0 != addr) {
            self.page = None;
            let (seg, tli) = self.seg_name(addr);
            let mut buf = vec![0u8; XLOG_BLCKSZ as usize];
            self.reads += 1;
            let n =
                match (self.smgr).read_at(&format!("pg_wal/{seg}"), addr % self.seg_size, &mut buf)
                {
                    Ok(n) => n,
                    // A missing segment ends crash recovery quietly.
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
                    Err(e) => {
                        let (code, m) = crate::smgr::file_error(&e);
                        return Err(error!(
                            code,
                            "could not read from WAL segment %s, LSN %X/%08X, offset %u: %m",
                            seg,
                            hi(addr),
                            lo(addr),
                            (addr % self.seg_size) as u32,
                            m
                        ));
                    }
                };
            // what isn't written yet reads as zeros, as in a zero-filled
            // segment (the walreceiver writes them sparse): a record on a
            // page still being filled is readable once its bytes are there
            buf[n..].fill(0);
            let off = (addr % self.seg_size) as u32;
            let bad = |fmt: &'static str, v: u32| {
                PgError::new(
                    errors::Severity::Log,
                    sqlstate::DATA_CORRUPTED,
                    fmt,
                    errors::args![v, seg.as_str(), hi(addr), lo(addr), off],
                )
            };
            let (magic, info) = (u16_at(&buf, 0), u16_at(&buf, 2));
            if magic != XLOG_PAGE_MAGIC {
                return Ok(Err(bad(
                    "invalid magic number %04X in WAL segment %s, LSN %X/%08X, offset %u",
                    magic as u32,
                )));
            }
            let long = addr.is_multiple_of(self.seg_size);
            if info & !XLP_ALL_FLAGS != 0 || (info & XLP_LONG_HEADER != 0) != long {
                return Ok(Err(bad(
                    "invalid info bits %04X in WAL segment %s, LSN %X/%08X, offset %u",
                    info as u32,
                )));
            }
            if long
                && (u64_at(&buf, 24) != self.sysid
                    || u32_at(&buf, 32) as u64 != self.seg_size
                    || u32_at(&buf, 36) as u64 != XLOG_BLCKSZ)
            {
                return Ok(Err(report!(
                    Log,
                    sqlstate::DATA_CORRUPTED,
                    "WAL file is from different database system: incorrect segment size in page header"
                )));
            }
            let pageaddr = u64_at(&buf, 8);
            if pageaddr != addr {
                return Ok(Err(PgError::new(
                    errors::Severity::Log,
                    sqlstate::DATA_CORRUPTED,
                    "unexpected pageaddr %X/%08X in WAL segment %s, LSN %X/%08X, offset %u",
                    errors::args![
                        hi(pageaddr),
                        lo(pageaddr),
                        seg.as_str(),
                        hi(addr),
                        lo(addr),
                        off
                    ],
                )));
            }
            // timelines never go back on later pages
            // (XLogReaderValidatePageHeader), and are in the history
            // (xlogrecovery.c ReadRecord)
            let page_tli = u32_at(&buf, 4);
            let latest = self.latest_page;
            if addr > latest.0 && page_tli < latest.1 {
                return Ok(Err(PgError::new(
                    errors::Severity::Log,
                    sqlstate::DATA_CORRUPTED,
                    "out-of-sequence timeline ID %u (after %u) in WAL segment %s, LSN %X/%08X, offset %u",
                    errors::args![page_tli, latest.1, seg.as_str(), hi(addr), lo(addr), off],
                )));
            }
            if self.check_tli && !self.tles.iter().any(|t| t.0 == page_tli) {
                return Ok(Err(bad(
                    "unexpected timeline ID %u in WAL segment %s, LSN %X/%08X, offset %u",
                    page_tli,
                )));
            }
            if addr > latest.0 {
                self.latest_page = (addr, page_tli);
            }
            self.file_tli = tli;
            self.page = Some((addr, buf));
        }
        Ok(Ok(&self.page.as_ref().unwrap().1))
    }

    /// `XLogFindNextRecord`: the start of the first record at or after `lsn`
    /// (or why WAL can't be read there).
    pub fn find_next(&mut self, lsn: Lsn) -> Result<std::result::Result<Lsn, PgError>> {
        let first = lsn - lsn % XLOG_BLCKSZ;
        let (info, rem) = match self.page(first)? {
            Ok(p) => (u16_at(p, 2), u32_at(p, 16) as u64),
            Err(e) => return Ok(Err(e)),
        };
        let hl = if first.is_multiple_of(self.seg_size) {
            40
        } else {
            24
        };
        let mut pos = first + hl;
        if info & XLP_FIRST_IS_CONTRECORD != 0 {
            pos += rem.next_multiple_of(8);
        }
        // (a record spilling off this page: the next page's first record)
        if pos >= first + XLOG_BLCKSZ {
            pos = first + XLOG_BLCKSZ;
        }
        loop {
            match self.read(pos, None)? {
                Ok(r) if r.lsn >= lsn => return Ok(Ok(r.lsn)),
                Ok(r) => pos = r.end,
                Err(e) => return Ok(Err(e)),
            }
        }
    }

    /// `XLogReadRecord` at `pos` (a record start, or a page start: the
    /// record then follows the page header). `prev`: the previous record's
    /// start, checked against `xl_prev` (`None` for the first record).
    /// Returns the record or why WAL ends here.
    pub fn read(
        &mut self,
        pos: Lsn,
        prev: Option<Lsn>,
    ) -> Result<std::result::Result<Rec, PgError>> {
        let log = |fmt: &'static str, args: Vec<errors::Arg>| {
            PgError::new(errors::Severity::Log, sqlstate::DATA_CORRUPTED, fmt, args)
        };
        let page_of = |p: u64| p - p % XLOG_BLCKSZ;
        let hdr_len = |p: u64, s: &Self| if p.is_multiple_of(s.seg_size) { 40 } else { 24 };
        let mut start = pos;
        let first = page_of(pos);
        let info = match self.page(first)? {
            Ok(p) => u16_at(p, 2),
            Err(e) => return Ok(Err(e)),
        };
        let hl = hdr_len(first, self);
        if pos == first {
            start += hl;
        } else if pos - first < hl {
            return Ok(Err(log(
                "invalid record offset at %X/%08X: expected at least %u, got %u",
                errors::args![hi(pos), lo(pos), hl as u32, (pos - first) as u32],
            )));
        }
        if info & XLP_FIRST_IS_CONTRECORD != 0 && start - first == hl {
            return Ok(Err(log(
                "contrecord is requested by %X/%08X",
                errors::args![hi(start), lo(start)],
            )));
        }
        // Records start MAXALIGNed, so xl_tot_len is on the first page.
        let p = self.page(first)?.unwrap();
        let at = (start - first) as usize;
        let total = u32_at(p, at) as usize;
        if total < RECORD_HEADER {
            return Ok(Err(log(
                "invalid record length at %X/%08X: expected at least %u, got %u",
                errors::args![hi(start), lo(start), RECORD_HEADER as u32, total as u32],
            )));
        }
        if total > MAX_RECORD {
            return Ok(Err(log(
                "record length %u at %X/%08X too long",
                errors::args![total as u32, hi(start), lo(start)],
            )));
        }
        // ValidXLogRecordHeader, as soon as the header is read (before a
        // garbage length sends us reading on).
        let header = |rec: &[u8]| {
            let rmid = rec[17];
            if rmid > crate::xlog::RM_MAX_BUILTIN_ID && rmid < 128 {
                return Some(log(
                    "invalid resource manager ID %u at %X/%08X",
                    errors::args![rmid as u32, hi(start), lo(start)],
                ));
            }
            let xl_prev = u64_at(rec, 8);
            if prev.is_some_and(|p| p != xl_prev) {
                return Some(log(
                    "record with incorrect prev-link %X/%08X at %X/%08X",
                    errors::args![hi(xl_prev), lo(xl_prev), hi(start), lo(start)],
                ));
            }
            None
        };
        let mut rec = Vec::with_capacity(total.min(XLOG_BLCKSZ as usize));
        let take = total.min(XLOG_BLCKSZ as usize - at);
        rec.extend_from_slice(&p[at..at + take]);
        let mut cur = start + take as u64;
        let mut checked = rec.len() >= RECORD_HEADER;
        if checked && let Some(e) = header(&rec) {
            return Ok(Err(e));
        }
        while rec.len() < total {
            // cur is a page start: the record continues there.
            let p = match self.page(cur)? {
                Ok(p) => p,
                Err(e) => return Ok(Err(e)),
            };
            if u16_at(p, 2) & XLP_FIRST_IS_CONTRECORD == 0 {
                return Ok(Err(log(
                    "there is no contrecord flag at %X/%08X",
                    errors::args![hi(cur), lo(cur)],
                )));
            }
            let rem = u32_at(p, 16) as usize;
            if rem == 0 || rem != total - rec.len() {
                return Ok(Err(log(
                    "invalid contrecord length %u (expected %lld) at %X/%08X",
                    errors::args![rem as u32, (total - rec.len()) as i64, hi(cur), lo(cur)],
                )));
            }
            let at = hdr_len(cur, self) as usize;
            let p = &self.page.as_ref().unwrap().1;
            let take = (total - rec.len()).min(XLOG_BLCKSZ as usize - at);
            rec.extend_from_slice(&p[at..at + take]);
            cur += (at + take) as u64;
            if !checked && rec.len() >= RECORD_HEADER {
                checked = true;
                if let Some(e) = header(&rec) {
                    return Ok(Err(e));
                }
            }
        }
        // ValidXLogRecord
        if record_crc(&rec) != u32_at(&rec, 20) {
            return Ok(Err(log(
                "incorrect resource manager data checksum in record at %X/%08X",
                errors::args![hi(start), lo(start)],
            )));
        }
        let end = cur.next_multiple_of(8);
        Ok(decode(&rec, start, end).ok_or_else(|| {
            log(
                "record with invalid length at %X/%08X",
                errors::args![hi(start), lo(start)],
            )
        }))
    }
}

/// `DecodeXLogRecord`; `None` if the record doesn't hang together.
// ponytail: one message for every decoding inconsistency (stock words each).
pub(crate) fn decode(rec: &[u8], lsn: Lsn, end: Lsn) -> Option<Rec> {
    let mut p = RECORD_HEADER;
    let get = |p: &mut usize, n: usize| -> Option<&[u8]> {
        let s = rec.get(*p..*p + n)?;
        *p += n;
        Some(s)
    };
    let mut blocks: Vec<Block> = Vec::new();
    let mut lens: Vec<(usize, usize)> = Vec::new(); // (image, data) per block
    let mut main_len = 0;
    let mut origin = 0;
    let mut datatotal = 0;
    let mut last_rel: Option<RelFileLocator> = None;
    while rec.len() - p > datatotal {
        let id = get(&mut p, 1)?[0];
        match id {
            255 => {
                main_len = get(&mut p, 1)?[0] as usize;
                datatotal += main_len;
                break;
            }
            254 => {
                main_len = u32_at(get(&mut p, 4)?, 0) as usize;
                datatotal += main_len;
                break;
            }
            253 => {
                origin = u16_at(get(&mut p, 2)?, 0); // XLR_BLOCK_ID_ORIGIN
            }
            252 => {
                get(&mut p, 4)?; // XLR_BLOCK_ID_TOPLEVEL_XID
            }
            0..=32 => {
                if blocks.last().is_some_and(|b| b.id >= id) {
                    return None;
                }
                let h = get(&mut p, 3)?;
                let (fork_flags, data_len) = (h[0], u16_at(h, 1) as usize);
                let has_data = fork_flags & BKPBLOCK_HAS_DATA != 0;
                if has_data != (data_len > 0) {
                    return None;
                }
                datatotal += data_len;
                let mut image = None;
                let mut img_len = 0;
                if fork_flags & BKPBLOCK_HAS_IMAGE != 0 {
                    let h = get(&mut p, 5)?;
                    let (len, hole_off, info) =
                        (u16_at(h, 0) as usize, u16_at(h, 2) as usize, h[4]);
                    let hole_len = if info & BKPIMAGE_COMPRESSED != 0 {
                        if info & BKPIMAGE_HAS_HOLE != 0 {
                            u16_at(get(&mut p, 2)?, 0) as usize
                        } else {
                            0
                        }
                    } else {
                        BLCKSZ.checked_sub(len)?
                    };
                    let has_hole = info & BKPIMAGE_HAS_HOLE != 0;
                    if has_hole && (hole_off == 0 || hole_len == 0 || len == BLCKSZ) {
                        return None;
                    }
                    if !has_hole && (hole_off != 0 || hole_len != 0) {
                        return None;
                    }
                    if hole_off + hole_len > BLCKSZ {
                        return None;
                    }
                    datatotal += len;
                    img_len = len;
                    image = Some(Image {
                        bytes: Vec::new(),
                        hole_off,
                        hole_len,
                        info,
                    });
                }
                let rel = if fork_flags & BKPBLOCK_SAME_REL != 0 {
                    last_rel?
                } else {
                    let l = get(&mut p, 12)?;
                    RelFileLocator {
                        spc: u32_at(l, 0),
                        db: u32_at(l, 4),
                        rel: u32_at(l, 8),
                        backend: None,
                    }
                };
                last_rel = Some(rel);
                let blk = u32_at(get(&mut p, 4)?, 0);
                let fork = match fork_flags & 0x0F {
                    0 => Fork::Main,
                    1 => Fork::Fsm,
                    2 => Fork::Vm,
                    3 => Fork::Init,
                    _ => return None,
                };
                blocks.push(Block {
                    id,
                    rel,
                    fork,
                    blk,
                    will_init: fork_flags & BKPBLOCK_WILL_INIT != 0,
                    image,
                    data: Vec::new(),
                });
                lens.push((img_len, data_len));
            }
            _ => return None,
        }
    }
    if rec.len() - p != datatotal {
        return None;
    }
    for (b, (img, data)) in blocks.iter_mut().zip(lens) {
        if let Some(i) = &mut b.image {
            i.bytes = get(&mut p, img)?.to_vec();
        }
        b.data = get(&mut p, data)?.to_vec();
    }
    let main = get(&mut p, main_len)?.to_vec();
    Some(Rec {
        lsn,
        end,
        rmid: rec[17],
        info: rec[16],
        xid: u32_at(rec, 4),
        prev: u64_at(rec, 8),
        total_len: rec.len() as u32,
        blocks,
        main,
        origin,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xlog::{self, Put, Record};

    #[test]
    fn decode_what_assemble_makes() {
        let loc = RelFileLocator {
            spc: 1663,
            db: 5,
            rel: 16384,
            backend: None,
        };
        let mut r = Record::new(xlog::RM_HEAP_ID, 0, 750);
        r.main.u16(1).u8(0);
        r.block(0, loc, Fork::Main, 3, xlog::REGBUF_STANDARD)
            .extend_from_slice(&[1, 2, 3]);
        r.block(1, loc, Fork::Vm, 0, 0);
        let mut page = vec![0u8; BLCKSZ];
        crate::page::init(&mut page, 0);
        let vm = page.clone();
        xlog::set_page_lsn(&mut page, 10);
        // Block 0 without image (LSN past redo), block 1 with one.
        let b = xlog::assemble(&r, &[&page, &vm], 5);
        let d = decode(&b, 100, 200).unwrap();
        assert_eq!(
            (d.rmid, d.xid, d.main.clone()),
            (xlog::RM_HEAP_ID, 750, vec![1, 0, 0])
        );
        assert_eq!(d.blocks.len(), 2);
        assert_eq!(
            (d.blocks[0].blk, d.blocks[0].data.clone()),
            (3, vec![1, 2, 3])
        );
        assert!(d.blocks[0].image.is_none());
        assert_eq!(d.blocks[1].fork, Fork::Vm);
        let img = d.blocks[1].image.as_ref().unwrap();
        assert!(img.apply());
        assert_eq!(img.bytes.len() + img.hole_len, BLCKSZ);
        assert!(decode(&b[..b.len() - 1], 100, 200).is_none());
    }
}
