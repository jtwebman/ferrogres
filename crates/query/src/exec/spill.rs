//! Spilling past `work_mem`: the session's temporary files
//! ([`storage::buffile`]), the tablespace each goes to
//! (`temp_tablespaces`), and rows in them.
//!
//! Rows are written in our own layout (a length word, then per column a
//! tag and its bytes, about as compact as stock's minimal tuples), not as
//! minimal tuples: no one else reads these files.

use super::ExecCx;
use super::expr::Row;
use errors::{Result, report, sqlstate};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use storage::Oid;
use storage::buffile::{BufFile, SharedStore, TempFiles};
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

    /// A file under logical tapes, which count their own temp blocks
    /// ([`LogSet`](super::logtape::LogSet)).
    pub(crate) fn tape_file(&self) -> Result<BufFile> {
        let n = self.next.get();
        self.next.set(n + 1);
        self.space.create_untracked(self.spcs[n % self.spcs.len()])
    }

    pub(crate) fn space(&self) -> Rc<TempFiles> {
        self.space.clone()
    }

    /// A shared tuplestore for a parallel query's participants
    /// (`sts_initialize`); each writes its own files with [`Self::file`].
    pub(crate) fn store(&self) -> SharedStore {
        let (report, log_kb) = (self.report.clone(), self.log_kb);
        (self.space).create_store(Arc::new(move |p, size| report(p, size, log_kb)))
    }
}

/// `work_mem` in bytes (`hash_mem_multiplier` not applied).
pub(crate) fn work_mem(cx: &ExecCx) -> usize {
    crate::ginutil::mem_kb(&cx.io, "work_mem") * 1024
}

fn put_u32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}

/// Column tags of the row format: NULL; a by-value word in 1-8 bytes
/// (the tag is the count, high zero bytes left out); a by-reference value with a
/// length word; a toasted value; else a by-reference value of
/// `tag - SHORT` bytes (most are: no length word, as a short varlena).
const NULL: u8 = 0;
const LONG: u8 = 9;
const TOASTED: u8 = 10;
const SHORT: u8 = 11;

/// Append `row` to `f`, after `prefix` (a hash value, say).
pub(crate) fn write_row(f: &mut BufFile, prefix: &[u8], row: &[Option<Datum>]) -> Result<()> {
    f.append_with(|b| encode_into(b, prefix, row))
}

/// Append the encoding of `row` (length word, `prefix`, column count,
/// columns) to `b`.
pub(crate) fn encode_into(b: &mut Vec<u8>, prefix: &[u8], row: &[Option<Datum>]) {
    let at = b.len();
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(prefix);
    b.extend_from_slice(&(row.len() as u16).to_le_bytes());
    for d in row {
        match d {
            None => b.push(NULL),
            Some(Datum::ByVal(v)) => {
                let n = (8 - v.leading_zeros() as usize / 8).max(1);
                b.push(n as u8);
                // (all 8 bytes, then the high zeros dropped: a fixed-size
                // copy, not a memcpy call per value)
                b.extend_from_slice(&v.to_le_bytes());
                b.truncate(b.len() - (8 - n));
            }
            Some(v @ (Datum::ByRef(_) | Datum::Inline(_))) => {
                let v = v.as_bytes();
                match v.len() {
                    n if n <= (u8::MAX - SHORT) as usize => b.push(SHORT + n as u8),
                    n => {
                        b.push(LONG);
                        put_u32(b, n as u32);
                    }
                }
                b.extend_from_slice(v);
            }
            Some(Datum::Toasted(t)) => {
                b.push(TOASTED);
                put_u32(b, t.bytes.len() as u32);
                b.extend_from_slice(&t.bytes);
                put_u32(b, t.size);
                b.push(t.method.unwrap_or(u8::MAX));
                b.push(t.chunk_id.is_some() as u8);
                put_u32(b, t.chunk_id.unwrap_or(0));
                put_u32(b, t.toastrelid);
            }
        }
    }
    let n = (b.len() - at - 4) as u32;
    b[at..at + 4].copy_from_slice(&n.to_le_bytes());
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
    // (a short record, most are: read on the stack, no allocation per row)
    let n = u32::from_le_bytes(len) as usize;
    let (mut small, mut big) = ([0; 256], Vec::new());
    let b = match n <= small.len() {
        true => &mut small[..n],
        false => {
            big.resize(n, 0);
            &mut big[..]
        }
    };
    f.read(b)?;
    Ok(Some(decode_row(b)))
}

/// Append the next record [`write_row`] wrote, length word included, to
/// `b`; false (`b` as it was) at the end of the file or run.
pub(crate) fn read_record(f: &mut BufFile, b: &mut Vec<u8>) -> Result<bool> {
    let mut len = [0; 4];
    if !f.read(&mut len)? || len == [0; 4] {
        return Ok(false);
    }
    let at = b.len();
    b.extend_from_slice(&len);
    b.resize(at + 4 + u32::from_le_bytes(len) as usize, 0);
    f.read(&mut b[at + 4..])?;
    Ok(true)
}

/// A row [`encode_into`] encoded, without its length word.
pub(crate) fn decode_row<const N: usize>(b: &[u8]) -> ([u8; N], Row) {
    let mut prefix = [0; N];
    prefix.copy_from_slice(&b[..N]);
    let ncols = u16::from_le_bytes(b[N..N + 2].try_into().unwrap()) as usize;
    let mut row = Vec::with_capacity(ncols);
    decode_into(&b[N..], &mut row);
    (prefix, row)
}

/// Append the columns of a row [`encode_into`] encoded (from its column
/// count on) to `row`.
pub(crate) fn decode_into(b: &[u8], row: &mut Row) {
    let mut c = Cursor(b, 0);
    let ncols = u16::from_le_bytes(c.take(2).try_into().unwrap()) as usize;
    row.reserve(ncols);
    for _ in 0..ncols {
        row.push(match c.take(1)[0] {
            NULL => None,
            t @ 1..=8 => {
                // (byte by byte: a variable-length copy is a memcpy call)
                let v = (c.take(t as usize).iter().rev()).fold(0, |v, &b| v << 8 | b as u64);
                Some(Datum::ByVal(v))
            }
            LONG => {
                let n = c.u32() as usize;
                Some(Datum::from_slice(c.take(n)))
            }
            TOASTED => {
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
            t => Some(Datum::from_slice(c.take((t - SHORT) as usize))),
        });
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_round_trip() {
        let long = vec![7u8; 300];
        let row = vec![
            None,
            Some(Datum::ByVal(0)),
            Some(Datum::ByVal(5)),
            Some(Datum::ByVal(u64::MAX)),
            Some(Datum::ByVal(1 << 40)),
            Some(Datum::from_slice(b"")),
            Some(Datum::from_slice(b"short")),
            Some(Datum::from_slice(&[1; 200])),
            Some(Datum::from_slice(&long[..244])),
            Some(Datum::from_slice(&long[..245])),
            Some(Datum::from_slice(&long)),
        ];
        let mut b = Vec::new();
        encode_into(&mut b, &[1, 2, 3], &row);
        assert_eq!(
            u32::from_le_bytes(b[..4].try_into().unwrap()) as usize,
            b.len() - 4
        );
        let (p, r) = decode_row::<3>(&b[4..]);
        assert_eq!(p, [1, 2, 3]);
        assert_eq!(r.len(), row.len());
        for (a, b) in r.iter().zip(&row) {
            match (a, b) {
                (None, None) => {}
                (Some(Datum::ByVal(x)), Some(Datum::ByVal(y))) => assert_eq!(x, y),
                (Some(x), Some(y)) => assert_eq!(x.as_bytes(), y.as_bytes()),
                _ => panic!("{a:?} != {b:?}"),
            }
        }
    }
}
