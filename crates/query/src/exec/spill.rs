//! Spilling past `work_mem`: the session's temporary files
//! ([`storage::buffile`]), the tablespace each goes to
//! (`temp_tablespaces`), and rows in them.
//!
//! Rows are written in our own layout (a length word, then per column a
//! tag and its bytes), not as stock's minimal tuples: no one else reads
//! these files.

use super::ExecCx;
use super::expr::Row;
use errors::{Result, report, sqlstate};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use storage::Oid;
use storage::buffile::{BufFile, SharedFile, TempFiles};
use types::{Datum, Toasted};

/// Where a sort or hash join spills: the session's temporary files and
/// the tablespaces they go to (`PrepareTempTablespaces`, taken when the
/// node starts).
pub(crate) struct Spill {
    space: Rc<TempFiles>,
    /// `tempTableSpaces` (the database's for an empty entry), and the
    /// next one to use.
    spcs: Vec<Oid>,
    next: Cell<usize>,
    /// What a deleted file reports (statistics, `log_temp_files`).
    report: Report,
    log_kb: i32,
}

type Report = Arc<dyn Fn(&str, u64, i32) + Send + Sync>;

impl Spill {
    /// `None` without a session: nothing spills then.
    pub(crate) fn new(cx: &ExecCx) -> Result<Option<Spill>> {
        let Some(env) = cx.io.env.as_ref() else {
            return Ok(None);
        };
        let s = env.session;
        let hub = s.stats_hub.clone();
        let db = cx.io.cat.db.oid;
        let report: Report = Arc::new(move |path: &str, size: u64, log_kb: i32| {
            if let Some(h) = &hub {
                h.report_tempfile(db, size);
            }
            // matches src/backend/storage/file/fd.c ReportTemporaryFileUsage
            if log_kb >= 0 && size / 1024 >= log_kb as u64 {
                // ponytail: the server log is stderr (server::session::log)
                eprintln!(
                    "{}",
                    report!(
                        Log,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "temporary file: path \"%s\", size %lu",
                        path,
                        size
                    )
                );
            }
        });
        let mut slot = s.temp_files.borrow_mut();
        let t = slot.get_or_insert_with(|| {
            let r = report.clone();
            TempFiles::new(
                &cx.cluster.smgr,
                s.backend_pid,
                Box::new(move |path, size, log_kb| r(path, size, log_kb)),
            )
        });
        let g = env.guc.guc();
        t.set_limits(g.int("temp_file_limit"), g.int("log_temp_files"));
        let space = t.clone();
        drop(slot);
        // matches src/backend/commands/tablespace.c PrepareTempTablespaces
        let names = g.str("temp_tablespaces").to_string();
        let mut spcs = Vec::new();
        for n in
            guc::split_identifier_string(&names, b',', g.str("server_encoding")).unwrap_or_default()
        {
            if n.is_empty() {
                spcs.push(0);
                continue;
            }
            let Some(ts) = cx.io.cat.tablespace_by_name(cx.xact, &n)? else {
                continue;
            };
            if ts.oid == cx.io.cat.db.tablespace {
                spcs.push(0);
            } else if cx.io.cat.tablespace_create_ok(&ts, env.role) {
                spcs.push(ts.oid);
            }
        }
        if spcs.is_empty() {
            spcs.push(0);
        }
        for s in &mut spcs {
            if *s == 0 {
                *s = cx.io.cat.db.tablespace;
            }
        }
        Ok(Some(Spill {
            space,
            spcs,
            next: Cell::new(0),
            report,
            log_kb: g.int("log_temp_files"),
        }))
    }

    #[cfg(test)]
    pub(crate) fn for_test(space: Rc<TempFiles>) -> Spill {
        Spill {
            space,
            spcs: vec![0],
            next: Cell::new(0),
            report: Arc::new(|_, _, _| {}),
            log_kb: -1,
        }
    }

    /// `OpenTemporaryFile` in the next temp tablespace.
    // matches src/backend/storage/file/fd.c GetNextTempTableSpace
    // ponytail: round robin from the first entry, not a random one
    pub(crate) fn file(&self) -> Result<BufFile> {
        let n = self.next.get();
        self.next.set(n + 1);
        self.space.create(self.spcs[n % self.spcs.len()])
    }

    /// A temporary file a parallel query's participants share
    /// (`BufFileCreateFileSet`), in the next temp tablespace.
    pub(crate) fn shared_file(&self) -> Result<SharedFile> {
        let n = self.next.get();
        self.next.set(n + 1);
        let (report, log_kb) = (self.report.clone(), self.log_kb);
        let spc = self.spcs[n % self.spcs.len()];
        (self.space).create_shared(spc, Arc::new(move |p, size| report(p, size, log_kb)))
    }
}

/// `work_mem` in bytes (`hash_mem_multiplier` not applied).
pub(crate) fn work_mem(cx: &ExecCx) -> usize {
    crate::ginutil::mem_kb(&cx.io, "work_mem") * 1024
}

fn put_u32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}

/// Append `row` to `f`, after `prefix` (a hash value, say).
pub(crate) fn write_row(f: &mut BufFile, prefix: &[u8], row: &[Option<Datum>]) -> Result<()> {
    f.write(&encode_row(prefix, row))
}

/// `row` after `prefix` as [`write_row`] writes it, length word first.
pub(crate) fn encode_row(prefix: &[u8], row: &[Option<Datum>]) -> Vec<u8> {
    let mut b = Vec::with_capacity(64);
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(prefix);
    b.extend_from_slice(&(row.len() as u16).to_le_bytes());
    for d in row {
        match d {
            None => b.push(0),
            Some(Datum::ByVal(v)) => {
                b.push(1);
                b.extend_from_slice(&v.to_le_bytes());
            }
            Some(v @ (Datum::ByRef(_) | Datum::Inline(_))) => {
                let v = v.as_bytes();
                b.push(2);
                put_u32(&mut b, v.len() as u32);
                b.extend_from_slice(v);
            }
            Some(Datum::Toasted(t)) => {
                b.push(3);
                put_u32(&mut b, t.bytes.len() as u32);
                b.extend_from_slice(&t.bytes);
                put_u32(&mut b, t.size);
                b.push(t.method.unwrap_or(u8::MAX));
                b.push(t.chunk_id.is_some() as u8);
                put_u32(&mut b, t.chunk_id.unwrap_or(0));
                put_u32(&mut b, t.toastrelid);
            }
        }
    }
    let n = (b.len() - 4) as u32;
    b[..4].copy_from_slice(&n.to_le_bytes());
    b
}

/// `markrunend`: what [`read_row`] takes for the end of a run.
pub(crate) fn write_run_end(f: &mut BufFile) -> Result<()> {
    f.write(&[0; 4])
}

/// The next row [`write_row`] wrote with a `prefix` of `N` bytes, or
/// `None` at the end of the file or run.
pub(crate) fn read_row<const N: usize>(f: &mut BufFile) -> Result<Option<([u8; N], Row)>> {
    let mut len = [0; 4];
    if !f.read(&mut len)? || len == [0; 4] {
        return Ok(None);
    }
    let mut b = vec![0; u32::from_le_bytes(len) as usize];
    f.read(&mut b)?;
    Ok(Some(decode_row(&b)))
}

/// A row [`encode_row`] encoded, without its length word.
pub(crate) fn decode_row<const N: usize>(b: &[u8]) -> ([u8; N], Row) {
    let mut prefix = [0; N];
    prefix.copy_from_slice(&b[..N]);
    let mut c = Cursor(b, N);
    let ncols = u16::from_le_bytes(c.take(2).try_into().unwrap()) as usize;
    let mut row = Vec::with_capacity(ncols);
    for _ in 0..ncols {
        row.push(match c.take(1)[0] {
            0 => None,
            1 => Some(Datum::ByVal(u64::from_le_bytes(
                c.take(8).try_into().unwrap(),
            ))),
            2 => {
                let n = c.u32() as usize;
                Some(Datum::ByRef(c.take(n).into()))
            }
            _ => {
                let n = c.u32() as usize;
                let bytes = c.take(n).into();
                let size = c.u32();
                let method = Some(c.take(1)[0]).filter(|&m| m != u8::MAX);
                let has_chunk = c.take(1)[0] != 0;
                let chunk = c.u32();
                Some(Datum::Toasted(std::sync::Arc::new(Toasted {
                    bytes,
                    size,
                    method,
                    chunk_id: has_chunk.then_some(chunk),
                    toastrelid: c.u32(),
                })))
            }
        });
    }
    (prefix, row)
}

struct Cursor<'a>(&'a [u8], usize);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> &'a [u8] {
        self.1 += n;
        &self.0[self.1 - n..self.1]
    }

    fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.take(4).try_into().unwrap())
    }
}
