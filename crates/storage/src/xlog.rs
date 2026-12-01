//! Just enough WAL to hand a data folder back to stock Postgres: find the
//! end of WAL after stock's clean shutdown, and append one new
//! `XLOG_CHECKPOINT_SHUTDOWN` record carrying our `nextXid`/`nextOid`, then
//! point `pg_control` at it.
//!
//! Stock takes `nextXid`/`nextOid` from the checkpoint *record*, not from
//! `pg_control`'s copy (xlog.c `StartupXLOG`), and `TrimCLOG` zeroes commit
//! bits past `nextXid`; so without a new record stock would reuse our xids
//! and lose our commits. Layouts: src/include/access/xlogrecord.h,
//! xlog_internal.h (page headers), pg_control.h (`CheckPoint`).
//!
//! We copy stock's last checkpoint record as a template (same rmgr, info,
//! `wal_level`, timelines, oldest* horizons) and patch `redo`, `nextXid`,
//! `nextOid`, `time`, `xl_prev` and the CRC.

use crate::control::{self, CONTROL_DATA_SIZE, CRC_OFFSET};
use crate::{Oid, Smgr, crc32c, u16_at, u32_at, u64_at};
use errors::{Result, error, sqlstate};

const XLOG_BLCKSZ: u64 = 8192;
const SHORT_PHD: u64 = 24;
const LONG_PHD: u64 = 40;
const XLP_FIRST_IS_CONTRECORD: u16 = 0x0001;
const XLP_LONG_HEADER: u16 = 0x0002;
/// `SizeOfXLogRecord`.
const RECORD_HEADER: usize = 24;
const RM_XLOG_ID: u8 = 0;
const XLOG_CHECKPOINT_SHUTDOWN: u8 = 0x00;
/// `XLR_BLOCK_ID_DATA_SHORT` + 1 length byte, then the `CheckPoint`.
const CHECKPOINT_DATA: usize = RECORD_HEADER + 2;
const SIZEOF_CHECKPOINT: usize = 96;
/// `offsetof(ControlFileData, checkPointCopy)`.
const CONTROL_CHECKPOINT_COPY: usize = 40;
pub const PG_CONTROL_FILE_SIZE: usize = 8192;

pub const DB_SHUTDOWNED: u32 = 1;
pub const DB_IN_PRODUCTION: u32 = 6;

fn bad_wal(lsn: u64) -> errors::PgError {
    error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "invalid checkpoint record at %X/%08X",
        (lsn >> 32) as u32,
        lsn as u32
    )
}

/// The write position in WAL and the state to write the next checkpoint.
#[derive(Debug)]
pub struct Wal {
    seg_size: u64,
    tli: u32,
    sysid: u64,
    magic: u16,
    /// The last checkpoint record, header included.
    template: Vec<u8>,
    /// Its LSN (`xl_prev` of the next record).
    prev: u64,
    /// Where the next record goes (MAXALIGNed end of WAL; may be a page start).
    insert: u64,
    /// `pg_control` as last written.
    pub control: Vec<u8>,
}

impl Wal {
    /// Read the last checkpoint and check it is the end of WAL. `control`
    /// is `ControlFile.raw`.
    pub fn open(smgr: &Smgr, control: &[u8]) -> Result<Wal> {
        let ckpt = u64_at(control, 32);
        let mut w = Wal {
            seg_size: u32_at(control, 240) as u64,
            tli: u32_at(control, CONTROL_CHECKPOINT_COPY + 8),
            sysid: u64_at(control, 0),
            magic: 0,
            template: Vec::new(),
            prev: ckpt,
            insert: 0,
            control: control[..CONTROL_DATA_SIZE].to_vec(),
        };
        let page = w.read_page(smgr, ckpt - ckpt % XLOG_BLCKSZ)?;
        w.magic = u16_at(&page, 0);
        let head = w.read_bytes(smgr, ckpt, RECORD_HEADER)?.0;
        let len = u32_at(&head, 0) as usize;
        if len != CHECKPOINT_DATA + SIZEOF_CHECKPOINT {
            return Err(bad_wal(ckpt));
        }
        let (rec, end) = w.read_bytes(smgr, ckpt, len)?;
        let ok = rec[17] == RM_XLOG_ID
            && rec[16] & 0xF0 == XLOG_CHECKPOINT_SHUTDOWN
            && rec[24] == 255
            && rec[25] as usize == SIZEOF_CHECKPOINT
            && record_crc(&rec) == u32_at(&rec, 20)
            && rec[CHECKPOINT_DATA..]
                == control[CONTROL_CHECKPOINT_COPY..CONTROL_CHECKPOINT_COPY + SIZEOF_CHECKPOINT];
        if !ok {
            return Err(bad_wal(ckpt));
        }
        w.template = rec;
        w.insert = end.next_multiple_of(8);
        // Nothing may follow the checkpoint: zeros, or a stale page.
        let next = w.insert;
        let after = if next.is_multiple_of(XLOG_BLCKSZ) {
            w.read_page(smgr, next)
                .map(|p| u16_at(&p, 0) == w.magic && u64_at(&p, 8) == next)
                .unwrap_or(false)
        } else {
            w.read_bytes(smgr, next, 4).map(|b| u32_at(&b.0, 0) != 0)?
        };
        if after {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "WAL continues after the last checkpoint at %X/%08X",
                (ckpt >> 32) as u32,
                ckpt as u32
            ));
        }
        Ok(w)
    }

    /// `GetXLogInsertRecPtr`: the LSN the next record will get.
    pub fn insert_lsn(&self) -> u64 {
        self.record_lsn(self.insert)
    }

    fn record_lsn(&self, pos: u64) -> u64 {
        if pos.is_multiple_of(XLOG_BLCKSZ) {
            pos + self.page_header_len(pos)
        } else {
            pos
        }
    }

    fn page_header_len(&self, page: u64) -> u64 {
        if page.is_multiple_of(self.seg_size) {
            LONG_PHD
        } else {
            SHORT_PHD
        }
    }

    /// `XLogFilePath` of the segment holding `lsn`.
    fn seg_path(&self, lsn: u64) -> String {
        let segno = lsn / self.seg_size;
        let per_id = 0x1_0000_0000 / self.seg_size;
        format!(
            "pg_wal/{:08X}{:08X}{:08X}",
            self.tli,
            segno / per_id,
            segno % per_id
        )
    }

    fn read_page(&self, smgr: &Smgr, page: u64) -> Result<Vec<u8>> {
        let path = self.seg_path(page);
        let mut buf = vec![0u8; XLOG_BLCKSZ as usize];
        let n = smgr
            .read_at(&path, page % self.seg_size, &mut buf)
            .map_err(|e| {
                let (code, m) = crate::smgr::file_error(&e);
                error!(code, "could not open file \"%s\": %m", &path, m)
            })?;
        if n != buf.len() {
            return Err(bad_wal(page));
        }
        Ok(buf)
    }

    /// `n` record bytes from `pos`, skipping page headers; and the end.
    fn read_bytes(&self, smgr: &Smgr, mut pos: u64, n: usize) -> Result<(Vec<u8>, u64)> {
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            if pos.is_multiple_of(XLOG_BLCKSZ) {
                pos += self.page_header_len(pos);
            }
            let page = self.read_page(smgr, pos - pos % XLOG_BLCKSZ)?;
            let at = (pos % XLOG_BLCKSZ) as usize;
            let take = (n - out.len()).min(page.len() - at);
            out.extend_from_slice(&page[at..at + take]);
            pos += take as u64;
        }
        Ok((out, pos))
    }

    /// Write a record at `self.insert`, with page headers where it crosses
    /// pages (`CopyXLogRecordToWAL`); new pages are zero past the record.
    fn write_record(&mut self, smgr: &Smgr, rec: &[u8]) -> Result<()> {
        let mut pos = self.insert;
        let mut done = 0;
        let mut synced = Vec::new();
        while done < rec.len() {
            let page_start = pos - pos % XLOG_BLCKSZ;
            let mut page = if pos.is_multiple_of(XLOG_BLCKSZ) {
                let mut p = vec![0u8; XLOG_BLCKSZ as usize];
                let long = page_start.is_multiple_of(self.seg_size);
                let mut info = if done > 0 { XLP_FIRST_IS_CONTRECORD } else { 0 };
                if long {
                    info |= XLP_LONG_HEADER;
                }
                p[0..2].copy_from_slice(&self.magic.to_le_bytes());
                p[2..4].copy_from_slice(&info.to_le_bytes());
                p[4..8].copy_from_slice(&self.tli.to_le_bytes());
                p[8..16].copy_from_slice(&page_start.to_le_bytes());
                p[16..20].copy_from_slice(&((rec.len() - done) as u32).to_le_bytes());
                if long {
                    p[24..32].copy_from_slice(&self.sysid.to_le_bytes());
                    p[32..36].copy_from_slice(&(self.seg_size as u32).to_le_bytes());
                    p[36..40].copy_from_slice(&(XLOG_BLCKSZ as u32).to_le_bytes());
                }
                pos += self.page_header_len(pos);
                p
            } else {
                self.read_page(smgr, page_start)?
            };
            let at = (pos % XLOG_BLCKSZ) as usize;
            let take = (rec.len() - done).min(page.len() - at);
            page[at..at + take].copy_from_slice(&rec[done..done + take]);
            let path = self.seg_path(page_start);
            smgr.extend_file(&path, self.seg_size)?;
            smgr.write_at(&path, page_start % self.seg_size, &page)?;
            if !synced.contains(&path) {
                synced.push(path);
            }
            done += take;
            pos += take as u64;
        }
        for p in &synced {
            smgr.sync(p)?;
        }
        self.prev = self.record_lsn(self.insert);
        self.insert = pos.next_multiple_of(8);
        Ok(())
    }

    /// Append a shutdown checkpoint with our counters and write a
    /// `pg_control` saying "shut down" that points at it
    /// (xlog.c `CreateCheckPoint(CHECKPOINT_IS_SHUTDOWN)`). Data pages and
    /// `pg_xact` must be flushed first.
    pub fn shutdown_checkpoint(&mut self, smgr: &Smgr, next_xid: u64, next_oid: Oid) -> Result<()> {
        let lsn = self.insert_lsn();
        let now = unix_now();
        let mut rec = self.template.clone();
        rec[4..8].copy_from_slice(&0u32.to_le_bytes()); // xl_xid
        rec[8..16].copy_from_slice(&self.prev.to_le_bytes());
        let cp = CHECKPOINT_DATA;
        rec[cp..cp + 8].copy_from_slice(&lsn.to_le_bytes()); // redo = this record
        rec[cp + 32..cp + 40].copy_from_slice(&next_xid.to_le_bytes());
        rec[cp + 40..cp + 44].copy_from_slice(&next_oid.to_le_bytes());
        rec[cp + 72..cp + 80].copy_from_slice(&now.to_le_bytes());
        let crc = record_crc(&rec);
        rec[20..24].copy_from_slice(&crc.to_le_bytes());
        self.write_record(smgr, &rec)?;
        self.template = rec;

        let c = &mut self.control;
        c[32..40].copy_from_slice(&lsn.to_le_bytes());
        c[CONTROL_CHECKPOINT_COPY..CONTROL_CHECKPOINT_COPY + SIZEOF_CHECKPOINT]
            .copy_from_slice(&self.template[cp..]);
        self.set_state(smgr, DB_SHUTDOWNED)
    }

    /// Rewrite `pg_control` with a new `state` (`UpdateControlFile`).
    pub fn set_state(&mut self, smgr: &Smgr, state: u32) -> Result<()> {
        let c = &mut self.control;
        c[16..20].copy_from_slice(&state.to_le_bytes());
        c[24..32].copy_from_slice(&unix_now().to_le_bytes());
        let crc = crc32c(&c[..CRC_OFFSET]);
        c[CRC_OFFSET..CRC_OFFSET + 4].copy_from_slice(&crc.to_le_bytes());
        let mut file = vec![0u8; PG_CONTROL_FILE_SIZE];
        file[..CONTROL_DATA_SIZE].copy_from_slice(c);
        smgr.write_at(control::PATH, 0, &file)?;
        smgr.sync(control::PATH)
    }
}

/// `xl_crc`: CRC-32C of the data after the header, then the header up to
/// `xl_crc` (xloginsert.c `XLogRecordAssemble`).
fn record_crc(rec: &[u8]) -> u32 {
    crc32c(&[&rec[RECORD_HEADER..], &rec[..20]].concat())
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
