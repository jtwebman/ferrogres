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
use storage::Oid;
use storage::buffile::{BufFile, TempFiles};
use types::{Datum, Toasted};

/// The session's temporary files, made on first use; `None` without a
/// session (nothing spills then).
pub(crate) fn space(cx: &ExecCx) -> Option<Rc<TempFiles>> {
    let env = cx.io.env.as_ref()?;
    let s = env.session;
    let mut slot = s.temp_files.borrow_mut();
    let (t, log_kb) = slot.get_or_insert_with(|| {
        let hub = s.stats_hub.clone();
        let db = cx.io.cat.db.oid;
        let log_kb = Rc::new(Cell::new(-1));
        let l = log_kb.clone();
        let t = TempFiles::new(
            cx.cluster.smgr.root(),
            s.backend_pid,
            Box::new(move |path, size| {
                if let Some(h) = &hub {
                    h.report_tempfile(db, size);
                }
                // matches src/backend/storage/file/fd.c ReportTemporaryFileUsage
                if l.get() >= 0 && size / 1024 >= l.get() as u64 {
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
            }),
        );
        (t, log_kb)
    });
    let g = env.guc.guc();
    t.set_limit(g.int("temp_file_limit"));
    log_kb.set(g.int("log_temp_files"));
    Some(t.clone())
}

/// `OpenTemporaryFile`: a new file in the next `temp_tablespaces` entry
/// the user may create in, else the database's tablespace.
// matches src/backend/commands/tablespace.c PrepareTempTablespaces,
// src/backend/storage/file/fd.c GetNextTempTableSpace
pub(crate) fn temp_file(cx: &ExecCx, t: &Rc<TempFiles>) -> Result<BufFile> {
    let mut spc: Oid = 0;
    if let Some(env) = cx.io.env.as_ref() {
        let names = env.guc.guc().str("temp_tablespaces").to_string();
        let names = guc::split_identifier_string(&names, b',').unwrap_or_default();
        let mut oids = Vec::new();
        for n in &names {
            if n.is_empty() {
                oids.push(0);
                continue;
            }
            let Some(ts) = cx.io.cat.tablespace_by_name(cx.xact, n)? else {
                continue;
            };
            if ts.oid == cx.io.cat.db.tablespace {
                oids.push(0);
            } else if cx.io.cat.tablespace_create_ok(&ts, env.role) {
                oids.push(ts.oid);
            }
        }
        if !oids.is_empty() {
            // ponytail: round robin from the first, not a random start
            let next = &env.session.temp_spc_next;
            spc = oids[next.get() % oids.len()];
            next.set(next.get() + 1);
        }
    }
    if spc == 0 {
        spc = cx.io.cat.db.tablespace;
    }
    t.create(spc)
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
            Some(Datum::ByRef(v)) => {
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
    f.write(&b)
}

/// The next row [`write_row`] wrote with a `prefix` of `N` bytes, or
/// `None` at the end of the file.
pub(crate) fn read_row<const N: usize>(f: &mut BufFile) -> Result<Option<([u8; N], Row)>> {
    let mut len = [0; 4];
    if !f.read(&mut len)? {
        return Ok(None);
    }
    let mut b = vec![0; u32::from_le_bytes(len) as usize];
    f.read(&mut b)?;
    let mut prefix = [0; N];
    prefix.copy_from_slice(&b[..N]);
    let mut c = Cursor(&b, N);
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
    Ok(Some((prefix, row)))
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
