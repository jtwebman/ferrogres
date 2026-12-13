//! BASE_BACKUP (src/backend/backup/basebackup.c, basebackup_copy.c,
//! backup_manifest.c; src/port/tar.c): the data folder as tar archives
//! over CopyOut, one per tablespace, in the "new" format of PG 15+
//! (CopyData messages `n` new archive, `d` data, `p` progress, `m`
//! manifest), with the backup's WAL (`WAL`) and the backup manifest.
//!
//! ponytail: no server-side compression (stock's answer for a build
//! without zlib/lz4/zstd), no incremental backups, no page checksum
//! verification; SHA manifest checksums buffer each file.

use crate::repl_gram::OptVal;
use crate::session::Conn;
use errors::{PgError, error, sqlstate};
use query::pgstat::{Progress, ProgressCommand, StatsHub};
use std::io::{Read, Write};
use std::time::{Duration, Instant};
use storage::BLCKSZ;
use storage::backup::{self as bk, FileKind, FileStat};
use storage::xlog::{self, Lsn};
use wire::{BackendMessage as B, FieldDescription};

const SINK_BUFFER_LENGTH: usize = 32768;
// progress.h PROGRESS_BASEBACKUP_*
const PROG_PHASE: usize = 0;
const PROG_TOTAL: usize = 1;
const PROG_STREAMED: usize = 2;
const PROG_TBLSPC_TOTAL: usize = 3;
const PROG_TBLSPC_STREAMED: usize = 4;
const PROG_TYPE: usize = 5;
const TAR_BLOCK: usize = 512;
const PROGRESS_BYTES: u64 = 65536;
const TEXTOID: u32 = 25;
const INT8OID: u32 = 20;
const OIDOID: u32 = 26;

const EXCLUDE_DIR_CONTENTS: &[&str] = &[
    "pg_stat_tmp",
    "pg_replslot",
    "pg_dynshmem",
    "pg_notify",
    "pg_serial",
    "pg_snapshots",
    "pg_subtrans",
];
/// `(name, prefix match)`.
const EXCLUDE_FILES: &[(&str, bool)] = &[
    ("postgresql.auto.conf.tmp", false),
    ("current_logfiles.tmp", false),
    ("pg_internal.init", true),
    ("backup_label", false),
    ("tablespace_map", false),
    ("backup_manifest", false),
    ("postmaster.pid", false),
    ("postmaster.opts", false),
];

#[derive(Clone, Copy, PartialEq)]
enum Ck {
    None,
    Crc32c,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
}

impl Ck {
    fn parse(s: &str) -> Option<Ck> {
        Some(match s.to_ascii_lowercase().as_str() {
            "none" => Ck::None,
            "crc32c" => Ck::Crc32c,
            "sha224" => Ck::Sha224,
            "sha256" => Ck::Sha256,
            "sha384" => Ck::Sha384,
            "sha512" => Ck::Sha512,
            _ => return None,
        })
    }
    fn name(self) -> &'static str {
        match self {
            Ck::None => "NONE",
            Ck::Crc32c => "CRC32C",
            Ck::Sha224 => "SHA224",
            Ck::Sha256 => "SHA256",
            Ck::Sha384 => "SHA384",
            Ck::Sha512 => "SHA512",
        }
    }
}

/// `pg_checksum_context`.
enum Sum {
    None,
    Crc(u32),
    Sha(Ck, Vec<u8>),
}

impl Sum {
    fn new(ck: Ck) -> Sum {
        match ck {
            Ck::None => Sum::None,
            Ck::Crc32c => Sum::Crc(!0),
            other => Sum::Sha(other, Vec::new()),
        }
    }
    fn update(&mut self, d: &[u8]) {
        match self {
            Sum::None => {}
            Sum::Crc(c) => *c = storage::crc32c_update(*c, d),
            Sum::Sha(_, buf) => buf.extend_from_slice(d),
        }
    }
    fn finish(self) -> Option<(Ck, Vec<u8>)> {
        use types::digest::*;
        Some(match self {
            Sum::None => return None,
            Sum::Crc(c) => (Ck::Crc32c, (!c).to_le_bytes().to_vec()),
            Sum::Sha(ck, b) => (
                ck,
                match ck {
                    Ck::Sha224 => sha224(&b),
                    Ck::Sha256 => sha256(&b),
                    Ck::Sha384 => sha384(&b),
                    _ => sha512(&b),
                },
            ),
        })
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `escape_json`.
fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => o += "\\\"",
            '\\' => o += "\\\\",
            '\n' => o += "\\n",
            '\r' => o += "\\r",
            '\t' => o += "\\t",
            '\u{8}' => o += "\\b",
            '\u{c}' => o += "\\f",
            c if (c as u32) < 0x20 => o += &format!("\\u{:04x}", c as u32),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// `backup_manifest_info`.
struct Manifest {
    on: bool,
    force_encode: bool,
    ck: Ck,
    text: String,
    first: bool,
}

impl Manifest {
    /// `AddFileToBackupManifest`.
    fn add(&mut self, spcoid: u32, path: &str, size: u64, mtime: i64, sum: Sum) {
        if !self.on {
            return;
        }
        let path = if spcoid != 0 {
            format!("pg_tblspc/{spcoid}/{path}")
        } else {
            path.to_string()
        };
        self.text += if std::mem::replace(&mut self.first, false) {
            "\n"
        } else {
            ",\n"
        };
        if self.force_encode {
            self.text += &format!("{{ \"Encoded-Path\": \"{}\", ", hex(path.as_bytes()));
        } else {
            self.text += &format!("{{ \"Path\": {}, ", json_str(&path));
        }
        let t = types::datetime::tz::gmtime(mtime);
        let time = t.map_or(String::new(), |t| {
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02} GMT",
                t.year + 1900,
                t.mon + 1,
                t.mday,
                t.hour,
                t.min,
                t.sec
            )
        });
        self.text += &format!("\"Size\": {size}, \"Last-Modified\": \"{time}\"");
        if let Some((ck, v)) = sum.finish() {
            self.text += &format!(
                ", \"Checksum-Algorithm\": \"{}\", \"Checksum\": \"{}\"",
                ck.name(),
                hex(&v)
            );
        }
        self.text += " }";
    }
}

struct Opts {
    label: String,
    progress: bool,
    nowait: bool,
    includewal: bool,
    maxrate: u32,
    tblspc_map: bool,
    send: bool,
    manifest: Option<bool>,
    ck: Ck,
    /// TARGET 'server': the folder the archives go to.
    server: Option<String>,
    /// VERIFY_CHECKSUMS false (`noverify_checksums`).
    noverify: bool,
}

fn dup(name: &str) -> PgError {
    error!(
        sqlstate::SYNTAX_ERROR,
        "duplicate option \"%s\"",
        name.to_string()
    )
}

/// `defGetString`.
fn get_str(name: &str, v: &OptVal) -> Result<String, PgError> {
    match v {
        OptVal::Str(s) => Ok(s.clone()),
        OptVal::Int(n) => Ok(n.to_string()),
        OptVal::None => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires a parameter",
            name.to_string()
        )),
    }
}

/// `defGetBoolean`.
fn get_bool(name: &str, v: &OptVal) -> Result<bool, PgError> {
    match v {
        OptVal::None => Some(true),
        OptVal::Int(n) if *n <= 1 => Some(*n == 1),
        OptVal::Str(s) => types::parse_bool(s),
        OptVal::Int(_) => None,
    }
    .ok_or_else(|| {
        error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires a Boolean value",
            name.to_string()
        )
    })
}

/// `parse_basebackup_options`.
fn parse_options(options: &[(String, OptVal)]) -> Result<Opts, PgError> {
    let mut o = Opts {
        label: "base backup".into(),
        progress: false,
        nowait: false,
        includewal: false,
        maxrate: 0,
        tblspc_map: false,
        send: true,
        manifest: None,
        ck: Ck::Crc32c,
        server: None,
        noverify: false,
    };
    let mut seen: Vec<&str> = Vec::new();
    let (mut target, mut target_detail, mut compression, mut compression_detail) =
        (None, None, None, None);
    let mut manifest_checksums = false;
    for (name, v) in options {
        let n = name.as_str();
        if seen.contains(&n) {
            return Err(dup(n));
        }
        seen.push(n);
        match n {
            "label" => o.label = get_str(n, v)?,
            "progress" => o.progress = get_bool(n, v)?,
            "checkpoint" => {
                let s = get_str(n, v)?;
                if !s.eq_ignore_ascii_case("fast") && !s.eq_ignore_ascii_case("spread") {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "unrecognized checkpoint type: \"%s\"", s
                    ));
                }
            }
            "wait" => o.nowait = !get_bool(n, v)?,
            "wal" => o.includewal = get_bool(n, v)?,
            "incremental" => {
                if get_bool(n, v)? {
                    return Err(error!(
                        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        "incremental backups cannot be taken unless WAL summarization is enabled"
                    ));
                }
            }
            "max_rate" => {
                let r = match v {
                    OptVal::Int(n) => *n as i64,
                    OptVal::Str(s) => s.parse().map_err(|_| {
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "%s requires a numeric value",
                            name.clone()
                        )
                    })?,
                    OptVal::None => {
                        return Err(error!(
                            sqlstate::SYNTAX_ERROR,
                            "%s requires a numeric value",
                            name.clone()
                        ));
                    }
                };
                if !(32..=1048576).contains(&r) {
                    return Err(error!(
                        sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                        "%lld is outside the valid range for parameter \"%s\" (%d .. %d)",
                        r,
                        "MAX_RATE",
                        32,
                        1048576
                    ));
                }
                o.maxrate = r as u32;
            }
            "tablespace_map" => o.tblspc_map = get_bool(n, v)?,
            "verify_checksums" => o.noverify = !get_bool(n, v)?,
            "manifest" => {
                let s = get_str(n, v)?;
                o.manifest = Some(match types::parse_bool(&s) {
                    Some(true) => false,
                    Some(false) => {
                        o.manifest = None;
                        continue;
                    }
                    None if s.eq_ignore_ascii_case("force-encode") => true,
                    None => {
                        return Err(error!(
                            sqlstate::SYNTAX_ERROR,
                            "unrecognized manifest option: \"%s\"", s
                        ));
                    }
                });
            }
            "manifest_checksums" => {
                let s = get_str(n, v)?;
                o.ck = Ck::parse(&s).ok_or_else(|| {
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "unrecognized checksum algorithm: \"%s\"", s
                    )
                })?;
                manifest_checksums = true;
            }
            "target" => target = Some(get_str(n, v)?),
            "target_detail" => target_detail = Some(get_str(n, v)?),
            "compression" => {
                let s = get_str(n, v)?;
                if !matches!(s.as_str(), "none" | "gzip" | "lz4" | "zstd") {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "unrecognized compression algorithm: \"%s\"", s
                    ));
                }
                compression = Some(s);
            }
            "compression_detail" => compression_detail = Some(get_str(n, v)?),
            _ => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "unrecognized base backup option: \"%s\"",
                    name.clone()
                ));
            }
        }
    }
    if o.manifest.is_none() {
        if manifest_checksums {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "manifest checksums require a backup manifest"
            ));
        }
        o.ck = Ck::None;
    }
    match target.as_deref() {
        None | Some("client") => {
            if let Some(t) = &target
                && target_detail.is_some()
            {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "target \"%s\" does not accept a target detail",
                    t.clone()
                ));
            }
            if target.is_none() && target_detail.is_some() {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "target detail cannot be used without target"
                ));
            }
        }
        Some("blackhole") => {
            if target_detail.is_some() {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "target \"%s\" does not accept a target detail", "blackhole"
                ));
            }
            o.send = false;
        }
        Some("server") => {
            let Some(d) = target_detail else {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "target \"%s\" requires a target detail", "server"
                ));
            };
            o.server = Some(d);
            o.send = false;
        }
        Some(t) => {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "unrecognized target: \"%s\"",
                t.to_string()
            ));
        }
    }
    if compression_detail.is_some() && compression.is_none() {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "compression detail cannot be specified unless compression is enabled"
        ));
    }
    if let Some(c) = compression
        && let Some(e) = compress_spec_error(&c, compression_detail.as_deref())
    {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "invalid compression specification: %s", e
        ));
    }
    Ok(o)
}

/// `parse_compress_specification` + `validate_compress_specification`
/// (src/common/compression.c) as in a build with zlib, lz4 and zstd, then
/// the unsupported library's error.
fn compress_spec_error(alg: &str, spec: Option<&str>) -> Option<String> {
    use errors::{Arg, printf};
    let (min, max, default) = match alg {
        "gzip" => (1, 9, -1),
        "lz4" => (1, 12, 0),
        "zstd" => (-131072, 22, 3),
        _ => (1, 1, 0),
    };
    let mut level = default;
    let (mut workers, mut long) = (false, false);
    if let Some(spec) = spec {
        if let Ok(l) = spec.trim_start().parse::<i64>() {
            level = l;
        } else {
            for kw in spec.split(',') {
                let (k, v) = match kw.split_once('=') {
                    Some((k, v)) => (k, Some(v)),
                    None => (kw, None),
                };
                let int = || match v {
                    None => Err(printf(
                        "compression option \"%s\" requires a value",
                        &[Arg::from(k)],
                    )),
                    Some(v) => v.trim_start().parse::<i64>().map_err(|_| {
                        printf(
                            "value for compression option \"%s\" must be an integer",
                            &[Arg::from(k)],
                        )
                    }),
                };
                match k {
                    "" => {
                        return Some(printf(
                            "found empty string where a compression option was expected",
                            &[],
                        ));
                    }
                    "level" => match int() {
                        Ok(l) => level = l,
                        Err(e) => return Some(e),
                    },
                    "workers" => match int() {
                        Ok(_) => workers = true,
                        Err(e) => return Some(e),
                    },
                    "long" => {
                        if v.is_some_and(|v| types::parse_bool(v).is_none()) {
                            return Some(printf(
                                "value for compression option \"%s\" must be a Boolean value",
                                &[Arg::from(k)],
                            ));
                        }
                        long = true;
                    }
                    _ => {
                        return Some(printf(
                            "unrecognized compression option: \"%s\"",
                            &[Arg::from(k)],
                        ));
                    }
                }
            }
        }
    }
    if alg == "none" {
        return (level != 0).then(|| {
            printf(
                "compression algorithm \"%s\" does not accept a compression level",
                &[Arg::from(alg)],
            )
        });
    }
    if (level < min || level > max) && level != default {
        return Some(printf(
            "compression algorithm \"%s\" expects a compression level between %d and %d (default at %d)",
            &[
                Arg::from(alg),
                Arg::from(min),
                Arg::from(max),
                Arg::from(default),
            ],
        ));
    }
    if workers && alg != "zstd" {
        return Some(printf(
            "compression algorithm \"%s\" does not accept a worker count",
            &[Arg::from(alg)],
        ));
    }
    if long && alg != "zstd" {
        return Some(printf(
            "compression algorithm \"%s\" does not support long-distance mode",
            &[Arg::from(alg)],
        ));
    }
    // ponytail: no server-side compression library linked
    let name = match alg {
        "lz4" => "LZ4",
        "zstd" => "ZSTD",
        _ => "gzip",
    };
    Some(printf(
        "this build does not support compression with %s",
        &[Arg::from(name)],
    ))
}

/// `print_tar_number`.
fn tar_number(s: &mut [u8], val: u64) {
    let len = s.len();
    if val < 1u64 << ((len - 1) * 3) {
        s[len - 1] = b' ';
        let mut v = val;
        for i in (0..len - 1).rev() {
            s[i] = b'0' + (v & 7) as u8;
            v >>= 3;
        }
    } else {
        s[0] = 0x80;
        let mut v = val;
        for i in (1..len).rev() {
            s[i] = v as u8;
            v >>= 8;
        }
    }
}

/// `tarCreateHeader`.
fn tar_header(name: &str, link: Option<&str>, st: &FileStat) -> Result<[u8; TAR_BLOCK], PgError> {
    if name.len() > 99 {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "file name too long for tar format: \"%s\"",
            name.to_string()
        ));
    }
    if let Some(l) = link
        && l.len() > 99
    {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "symbolic link target too long for tar format: file name \"%s\", target \"%s\"",
            name.to_string(),
            l.to_string()
        ));
    }
    let dir = st.kind == FileKind::Dir;
    let mut h = [0u8; TAR_BLOCK];
    h[..name.len()].copy_from_slice(name.as_bytes());
    if link.is_some() || dir {
        h[name.len()] = b'/';
    }
    tar_number(&mut h[100..108], (st.mode & 0o7777) as u64);
    tar_number(&mut h[108..116], st.uid as u64);
    tar_number(&mut h[116..124], st.gid as u64);
    let size = if link.is_some() || dir { 0 } else { st.size };
    tar_number(&mut h[124..136], size);
    tar_number(&mut h[136..148], st.mtime as u64);
    h[156] = if let Some(l) = link {
        h[157..157 + l.len()].copy_from_slice(l.as_bytes());
        b'2'
    } else if dir {
        b'5'
    } else {
        b'0'
    };
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[265..273].copy_from_slice(b"postgres");
    h[297..305].copy_from_slice(b"postgres");
    tar_number(&mut h[329..337], 0);
    tar_number(&mut h[337..345], 0);
    let sum: u32 = 8 * b' ' as u32
        + (h.iter().enumerate())
            .filter(|(i, _)| !(148..156).contains(i))
            .map(|(_, &b)| b as u32)
            .sum::<u32>();
    tar_number(&mut h[148..156], sum as u64);
    Ok(h)
}

fn io_err(e: std::io::Error) -> PgError {
    let (code, m) = storage::smgr::file_error(&e);
    error!(code, "could not send data to client: %m", m)
}

/// The CopyOut stream (`bbsink_copystream` with progress and throttling).
struct Sink<'a, S: Read + Write> {
    c: &'a mut Conn<S>,
    buf: Vec<u8>,
    send: bool,
    done: u64,
    checked: u64,
    reported: Instant,
    /// MAX_RATE in bytes/s, from when.
    rate: Option<(u64, Instant)>,
    sizeonly: bool,
    /// TARGET 'server': the folder, and the archive being written there.
    server: Option<(std::path::PathBuf, Option<std::fs::File>)>,
    /// pg_stat_progress_basebackup.
    prog: Progress,
    /// A cancel request came (pg_cancel_backend).
    canceled: &'a dyn Fn() -> bool,
}

impl<S: Read + Write> Sink<'_, S> {
    fn data(&mut self, d: &[u8]) -> Result<(), PgError> {
        if self.sizeonly {
            return Ok(());
        }
        self.buf.extend_from_slice(d);
        self.done += d.len() as u64;
        if self.buf.len() >= SINK_BUFFER_LENGTH {
            self.flush_data()?;
        }
        Ok(())
    }

    fn flush_data(&mut self) -> Result<(), PgError> {
        if self.buf.is_empty() {
            return Ok(());
        }
        self.check_cancel()?;
        self.prog.set(PROG_STREAMED, self.done as i64);
        if let Some((_, Some(f))) = &mut self.server {
            f.write_all(&self.buf).map_err(io_err)?;
        } else if self.send {
            let mut m = Vec::with_capacity(self.buf.len() + 1);
            m.push(b'd');
            m.extend_from_slice(&self.buf);
            self.c.send(B::CopyData(m));
        }
        self.buf.clear();
        if self.checked + PROGRESS_BYTES <= self.done {
            self.checked = self.done;
            if self.reported.elapsed() >= Duration::from_secs(1) {
                self.reported = Instant::now();
                self.progress();
            }
        }
        self.c.flush().map_err(io_err)?;
        // basebackup_throttle.c: sleep off what was sent too fast
        if let Some((rate, since)) = self.rate {
            let due = Duration::from_secs_f64(self.done as f64 / rate as f64);
            // (in slices: a cancel ends the wait)
            while let Some(wait) = due.checked_sub(since.elapsed()) {
                std::thread::sleep(wait.min(Duration::from_millis(50)));
                self.check_cancel()?;
            }
        }
        Ok(())
    }

    fn check_cancel(&self) -> Result<(), PgError> {
        if (self.canceled)() {
            return Err(error!(
                sqlstate::QUERY_CANCELED,
                "canceling statement due to user request"
            ));
        }
        Ok(())
    }

    fn progress(&mut self) {
        let mut m = vec![b'p'];
        m.extend_from_slice(&self.done.to_be_bytes());
        self.c.send(B::CopyData(m));
    }

    fn begin_archive(&mut self, name: &str, path: &str) -> Result<(), PgError> {
        self.flush_data()?;
        let mut m = vec![b'n'];
        m.extend_from_slice(name.as_bytes());
        m.push(0);
        m.extend_from_slice(path.as_bytes());
        m.push(0);
        self.c.send(B::CopyData(m));
        self.server_create(name)
    }

    /// `bbsink_server_begin_archive`/`_begin_manifest`.
    fn server_create(&mut self, name: &str) -> Result<(), PgError> {
        if let Some((dir, f)) = &mut self.server {
            let path = dir.join(name);
            *f = Some(
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .map_err(|e| {
                        let (code, m) = storage::smgr::file_error(&e);
                        error!(
                            code,
                            "could not create file \"%s\": %m",
                            path.display().to_string(),
                            m
                        )
                    })?,
            );
        }
        Ok(())
    }

    /// `bbsink_server_end_archive`: fsync and close.
    fn server_close(&mut self) -> Result<(), PgError> {
        if let Some((_, f)) = &mut self.server
            && let Some(f) = f.take()
        {
            f.sync_all().map_err(io_err)?;
        }
        Ok(())
    }

    fn end_archive(&mut self) -> Result<(), PgError> {
        self.data(&[0u8; 2 * TAR_BLOCK])?;
        self.flush_data()?;
        self.checked = self.done;
        self.reported = Instant::now();
        self.progress();
        self.prog.add(PROG_TBLSPC_STREAMED, 1);
        self.server_close()?;
        self.c.flush().map_err(io_err)
    }

    fn header(&mut self, name: &str, link: Option<&str>, st: &FileStat) -> Result<u64, PgError> {
        if !self.sizeonly {
            let h = tar_header(name, link, st)?;
            self.data(&h)?;
        }
        Ok(TAR_BLOCK as u64)
    }

    fn padding(&mut self, len: u64) -> Result<(), PgError> {
        let pad = (TAR_BLOCK as u64 - len % TAR_BLOCK as u64) % TAR_BLOCK as u64;
        self.data(&vec![0u8; pad as usize])
    }
}

fn row_desc(cols: &[(&str, u32)]) -> B {
    B::RowDescription(
        cols.iter()
            .map(|(n, t)| FieldDescription {
                name: n.as_bytes().to_vec(),
                table_oid: 0,
                column: 0,
                type_oid: *t,
                type_size: match *t {
                    INT8OID => 8,
                    OIDOID => 4,
                    _ => -1,
                },
                type_modifier: -1,
                format: 0,
            })
            .collect(),
    )
}

/// `SendXlogRecPtrResult`.
fn send_recptr<S: Read + Write>(c: &mut Conn<S>, lsn: Lsn, tli: u32) {
    c.send(row_desc(&[("recptr", TEXTOID), ("tli", INT8OID)]));
    c.send(B::DataRow(vec![
        Some(format!("{:X}/{:08X}", lsn >> 32, lsn as u32).into_bytes()),
        Some(tli.to_string().into_bytes()),
    ]));
    c.send(B::CommandComplete(b"SELECT".to_vec()));
}

/// What the walk needs besides the sink.
struct Walk<'a> {
    smgr: &'a storage::Smgr,
    tablespaces: &'a [bk::Tablespace],
    manifest: &'a mut Manifest,
    owner: (u32, u32),
    /// The folder has group access: `pg_file_create_mode` 0640 and
    /// `pg_dir_create_mode` 0750, else 0600 and 0700.
    group: bool,
    /// Verify relation pages written before this LSN (the backup start),
    /// if checksums are on and not VERIFY_CHECKSUMS false.
    verify: Option<u64>,
    stats: &'a StatsHub,
    /// `total_checksum_failures`.
    failures: u64,
}

/// `verify_page_checksum`: `None` if `page` (block `blkno`) is new, changed
/// since `start` or its checksum matches, else the calculated checksum.
fn bad_checksum(page: &[u8], start: u64, blkno: u32) -> Option<u16> {
    use storage::page;
    if page::is_new(page) || page::header(page).lsn >= start {
        return None;
    }
    let c = page::checksum(page, blkno);
    (c != page::header(page).checksum).then_some(c)
}

/// `parse_filename_for_nontemp_relation`: (relfilenumber, fork) of a
/// relation file name.
fn relation_file(name: &str) -> Option<(&str, &str)> {
    let digits = name.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || name.starts_with('0') {
        return None;
    }
    let (num, rest) = name.split_at(digits);
    let (fork, rest) = ["_fsm", "_vm", "_init"]
        .iter()
        .find_map(|f| rest.strip_prefix(f).map(|r| (*f, r)))
        .unwrap_or(("", rest));
    match rest.strip_prefix('.') {
        None if rest.is_empty() => Some((num, fork)),
        Some(seg) if !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()) => {
            Some((num, fork))
        }
        _ => None,
    }
}

/// `looks_like_temp_rel_name`: `t<backend>_<relfilenumber>[_fork][.seg]`.
fn temp_rel_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix('t') else {
        return false;
    };
    let d = rest.bytes().take_while(u8::is_ascii_digit).count();
    d > 0
        && rest[d..]
            .strip_prefix('_')
            .is_some_and(|r| relation_file(r).is_some())
}

impl<S: Read + Write> Sink<'_, S> {
    /// `sendDir`: `path` as the walk sees it ("./base", or a tablespace's
    /// absolute path), named in the tar without its first `basepathlen`
    /// bytes and the separator.
    fn send_dir(
        &mut self,
        w: &mut Walk,
        path: &str,
        basepathlen: usize,
        send_links: bool,
        spcoid: u32,
    ) -> Result<u64, PgError> {
        let mut size = 0;
        let last = path.rsplit('/').next().unwrap_or("");
        let parent = &path[..path.len() - last.len()];
        let db_dir = !last.is_empty()
            && last.bytes().all(|b| b.is_ascii_digit())
            && (parent == "./base/"
                || parent.ends_with(&format!("{}/", bk::TABLESPACE_VERSION_DIRECTORY)));
        let relation_dir = db_dir || path == "./global";
        let mut names = bk::read_dir(w.smgr, path)?;
        names.sort();
        for name in names {
            if name.starts_with("pgsql_tmp") || name == ".DS_Store" {
                continue;
            }
            if EXCLUDE_FILES.iter().any(|(n, prefix)| {
                if *prefix {
                    name.starts_with(n)
                } else {
                    name == *n
                }
            }) {
                continue;
            }
            if relation_dir
                && let Some((num, fork)) = relation_file(&name)
                && fork != "_init"
                && bk::lstat(w.smgr, &format!("{path}/{num}_init")).is_ok()
            {
                continue; // unlogged relation
            }
            if db_dir && temp_rel_name(&name) {
                continue;
            }
            let pathbuf = format!("{path}/{name}");
            if pathbuf == "./global/pg_control" {
                continue;
            }
            let Ok(mut st) = bk::lstat(w.smgr, &pathbuf) else {
                continue;
            };
            let tarname = &pathbuf[basepathlen + 1..];
            // convert_link_to_directory
            let as_dir = |st: &mut FileStat| {
                if st.kind == FileKind::Link {
                    st.kind = FileKind::Dir;
                    st.mode = if w.group { 0o750 } else { 0o700 };
                }
            };
            if EXCLUDE_DIR_CONTENTS.contains(&name.as_str()) {
                as_dir(&mut st);
                size += self.header(tarname, None, &st)?;
                continue;
            }
            if pathbuf == "./pg_wal" {
                as_dir(&mut st);
                size += self.header(tarname, None, &st)?;
                size += self.header("./pg_wal/archive_status", None, &st)?;
                size += self.header("./pg_wal/summaries", None, &st)?;
                continue;
            }
            match st.kind {
                FileKind::Link if path == "./pg_tblspc" => {
                    let target = bk::read_link(w.smgr, &pathbuf)?;
                    size += self.header(tarname, Some(&target), &st)?;
                }
                FileKind::Dir => {
                    size += self.header(tarname, None, &st)?;
                    let skip = (w.tablespaces.iter())
                        .any(|t| t.rpath.as_deref() == pathbuf.get(2..))
                        || (pathbuf == "./pg_tblspc" && !send_links);
                    if !skip {
                        size += self.send_dir(w, &pathbuf, basepathlen, send_links, spcoid)?;
                    }
                }
                FileKind::File => {
                    // a relation file: (database, first block of the segment)
                    let rel = (relation_dir && relation_file(&name).is_some()).then(|| {
                        let seg = name
                            .split_once('.')
                            .map_or(0, |(_, s)| s.parse().unwrap_or(0));
                        (last.parse().unwrap_or(0), seg * storage::RELSEG_SIZE)
                    });
                    if self.sizeonly || self.send_file(w, &pathbuf, tarname, &st, spcoid, rel)? {
                        size += st.size + (TAR_BLOCK as u64 - st.size % TAR_BLOCK as u64) % 512;
                        size += TAR_BLOCK as u64;
                    }
                }
                _ => {
                    self.c.send(B::from_error(&errors::report!(
                        Warning,
                        sqlstate::WARNING,
                        "skipping special file \"%s\"",
                        pathbuf.clone()
                    )));
                }
            }
        }
        Ok(size)
    }

    /// `sendFile`: `false` if it is gone. `rel`: (database, first block)
    /// of a relation segment, whose pages' checksums are verified.
    fn send_file(
        &mut self,
        w: &mut Walk,
        path: &str,
        tarname: &str,
        st: &FileStat,
        spcoid: u32,
        rel: Option<(u32, u32)>,
    ) -> Result<bool, PgError> {
        let mut chunk = vec![0u8; SINK_BUFFER_LENGTH];
        let mut sum = Sum::new(w.manifest.ck);
        let mut len = 0u64;
        let mut first = true;
        let mut verify = w.verify.zip(rel);
        let mut failures = 0u32;
        while len < st.size {
            let want = (st.size - len).min(chunk.len() as u64) as usize;
            let n = match w.smgr.read_at(path, len, &mut chunk[..want]) {
                Ok(n) => n,
                Err(e) if first && e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Err(e) => {
                    let (code, m) = storage::smgr::file_error(&e);
                    return Err(error!(
                        code,
                        "could not read file \"%s\": %m",
                        path.to_string(),
                        m
                    ));
                }
            };
            if first {
                self.header(tarname, None, st)?;
                first = false;
            }
            if n == 0 {
                break; // truncated meanwhile: zeros follow
            }
            let mut n = n;
            let blkno = (len / BLCKSZ as u64) as u32;
            if let Some((_, (_, base))) = verify
                && n % BLCKSZ != 0
            {
                self.c.send(B::from_error(&errors::report!(
                    Warning,
                    sqlstate::WARNING,
                    "could not verify checksum in file \"%s\", block %u: read buffer size %d and page size %d differ",
                    path.to_string(),
                    base + blkno,
                    n as i32,
                    BLCKSZ as i32
                )));
                verify = None;
            }
            if let Some((start, (_, base))) = verify {
                for i in 0..n / BLCKSZ {
                    let blk = base + blkno + i as u32;
                    let page = &mut chunk[i * BLCKSZ..(i + 1) * BLCKSZ];
                    if bad_checksum(page, start, blk).is_none() {
                        continue;
                    }
                    // retry once: the read may have raced a write of the block
                    match w.smgr.read_at(path, len + (i * BLCKSZ) as u64, page) {
                        Ok(0) => {
                            n = i * BLCKSZ; // truncated meanwhile
                            break;
                        }
                        Ok(_) => {}
                        Err(e) => {
                            let (code, m) = storage::smgr::file_error(&e);
                            return Err(error!(
                                code,
                                "could not read file \"%s\": %m",
                                path.to_string(),
                                m
                            ));
                        }
                    }
                    let Some(expected) = bad_checksum(page, start, blk) else {
                        continue;
                    };
                    failures += 1;
                    if failures <= 5 {
                        self.c.send(B::from_error(&errors::report!(
                            Warning,
                            sqlstate::WARNING,
                            "checksum verification failed in file \"%s\", block %u: calculated %X but expected %X",
                            path.to_string(),
                            blk,
                            expected as u32,
                            storage::page::header(page).checksum as u32
                        )));
                    }
                    if failures == 5 {
                        self.c.send(B::from_error(&errors::report!(
                            Warning,
                            sqlstate::WARNING,
                            "further checksum verification failures in file \"%s\" will not be reported",
                            path.to_string()
                        )));
                    }
                }
                if n == 0 {
                    break;
                }
            }
            sum.update(&chunk[..n]);
            self.data(&chunk[..n])?;
            len += n as u64;
        }
        if first {
            self.header(tarname, None, st)?;
        }
        // a file that shrank is padded with zeros to its stat size
        while len < st.size {
            let n = (st.size - len).min(chunk.len() as u64) as usize;
            chunk[..n].fill(0);
            sum.update(&chunk[..n]);
            self.data(&chunk[..n])?;
            len += n as u64;
        }
        self.padding(len)?;
        if failures > 0 {
            let mut e = errors::report!(Warning, sqlstate::WARNING, "");
            e.message = errors::Msg::plural(
                "file \"%s\" has a total of %d checksum verification failure",
                "file \"%s\" has a total of %d checksum verification failures",
                failures as u64,
                errors::args![path.to_string(), failures as i32],
            );
            self.c.send(B::from_error(&e));
            let db = rel.map_or(0, |(db, _)| db);
            w.stats.report_checksum_failures(db, failures);
        }
        w.failures += failures as u64;
        w.manifest.add(spcoid, tarname, len, st.mtime, sum);
        Ok(true)
    }

    /// `sendFileWithContent`.
    fn send_content(&mut self, w: &mut Walk, name: &str, content: &[u8]) -> Result<(), PgError> {
        let st = FileStat {
            kind: FileKind::File,
            size: content.len() as u64,
            mode: if w.group { 0o640 } else { 0o600 },
            mtime: now(),
            uid: w.owner.0,
            gid: w.owner.1,
        };
        self.header(name, None, &st)?;
        let mut sum = Sum::new(w.manifest.ck);
        sum.update(content);
        self.data(content)?;
        self.padding(content.len() as u64)?;
        w.manifest.add(0, name, content.len() as u64, st.mtime, sum);
        Ok(())
    }

    /// `sendTablespace`.
    fn send_tablespace(&mut self, w: &mut Walk, path: &str, oid: u32) -> Result<u64, PgError> {
        let pathbuf = format!("{path}/{}", bk::TABLESPACE_VERSION_DIRECTORY);
        let Ok(st) = bk::lstat(w.smgr, &pathbuf) else {
            return Ok(0);
        };
        let mut size = self.header(bk::TABLESPACE_VERSION_DIRECTORY, None, &st)?;
        size += self.send_dir(w, &pathbuf, path.len(), true, oid)?;
        Ok(size)
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// `SendBaseBackup` / `perform_base_backup`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn base_backup<S: Read + Write>(
    c: &mut Conn<S>,
    cluster: &storage::Cluster,
    guc: &guc::Guc,
    pid: i32,
    stats: &std::sync::Arc<StatsHub>,
    canceled: &dyn Fn() -> bool,
    options: &[(String, OptVal)],
    may_write_files: &dyn Fn() -> Result<bool, PgError>,
) -> Result<(), PgError> {
    let opt = parse_options(options)?;
    let server = match &opt.server {
        Some(d) => Some((server_dir(d, may_write_files()?)?, None)),
        None => None,
    };
    cluster.walsnds.update(pid, |w| w.state = "backup");
    let smgr = &cluster.smgr;
    let top = bk::lstat(smgr, ".").map_err(io_err)?;
    let mut manifest = Manifest {
        on: opt.manifest.is_some(),
        force_encode: opt.manifest == Some(true),
        ck: opt.ck,
        text: String::new(),
        first: true,
    };
    if manifest.on {
        manifest.text = format!(
            "{{ \"PostgreSQL-Backup-Manifest-Version\": 2,\n\"System-Identifier\": {},\n\"Files\": [",
            cluster.control.system_identifier
        );
    }
    // basebackup_progress.c
    let prog = Progress::start(&Some(stats.clone()), pid, ProgressCommand::Basebackup, 0);
    prog.set(PROG_PHASE, 1); // waiting for checkpoint to finish
    prog.set(PROG_TOTAL, -1);
    prog.set(PROG_TYPE, 1); // full
    let (mut state, tablespaces, map) = cluster.backup_start(&opt.label)?;
    let seg = cluster.seg_size();
    let time = |t| query::exec::backupfuncs::log_time(guc, t);
    let mut sink = Sink {
        c,
        buf: Vec::new(),
        send: opt.send,
        done: 0,
        checked: 0,
        reported: Instant::now(),
        rate: (opt.maxrate > 0).then(|| (opt.maxrate as u64 * 1024, Instant::now())),
        sizeonly: false,
        server,
        prog,
        canceled,
    };
    let mut w = Walk {
        smgr,
        tablespaces: &tablespaces,
        manifest: &mut manifest,
        owner: (top.uid, top.gid),
        group: top.mode & 0o040 != 0,
        verify: (!opt.noverify && cluster.checksums()).then_some(state.start),
        stats,
        failures: 0,
    };
    // the tablespaces, then the main one (path None) last
    let mut sizes: Vec<Option<u64>> = vec![None; tablespaces.len() + 1];
    if opt.progress {
        sink.prog.set(PROG_PHASE, 2); // estimating backup size
        sink.sizeonly = true;
        for (i, t) in tablespaces.iter().enumerate() {
            sizes[i] = Some(sink.send_tablespace(&mut w, &t.path, t.oid)?);
        }
        sizes[tablespaces.len()] = Some(sink.send_dir(&mut w, ".", 1, true, 0)?);
        sink.sizeonly = false;
    }
    sink.prog.set(PROG_PHASE, 3); // streaming database files
    if opt.progress {
        sink.prog
            .set(PROG_TOTAL, sizes.iter().flatten().sum::<u64>() as i64);
    }
    sink.prog.set(PROG_TBLSPC_TOTAL, sizes.len() as i64);
    // bbsink_copystream_begin_backup
    send_recptr(sink.c, state.start, state.start_tli);
    sink.c.send(row_desc(&[
        ("spcoid", OIDOID),
        ("spclocation", TEXTOID),
        ("size", INT8OID),
    ]));
    for (i, sz) in sizes.iter().enumerate() {
        let t = tablespaces.get(i);
        sink.c.send(B::DataRow(vec![
            t.map(|t| t.oid.to_string().into_bytes()),
            t.map(|t| t.path.clone().into_bytes()),
            sz.map(|s| (s / 1024).to_string().into_bytes()),
        ]));
    }
    sink.c.send(B::CommandComplete(b"SELECT".to_vec()));
    sink.c.send(B::CopyOutResponse(wire::CopyResponse {
        format: 0,
        column_formats: vec![],
    }));
    sink.c.flush().map_err(io_err)?;
    for t in &tablespaces {
        cluster.check_backup_promotion(&state)?;
        sink.begin_archive(&format!("{}.tar", t.oid), &t.path)?;
        sink.send_tablespace(&mut w, &t.path, t.oid)?;
        sink.end_archive()?;
    }
    sink.begin_archive("base.tar", "")?;
    let label = bk::label_content(&state, false, seg, &time);
    sink.send_content(&mut w, bk::BACKUP_LABEL, label.as_bytes())?;
    if opt.tblspc_map {
        sink.send_content(&mut w, bk::TABLESPACE_MAP, map.as_bytes())?;
    }
    sink.send_dir(&mut w, ".", 1, !opt.tblspc_map, 0)?;
    cluster.check_backup_promotion(&state)?;
    // pg_control last; a standby's minRecoveryPoint first covers what
    // the copied files may hold (the backup's end)
    cluster.update_min_recovery_point()?;
    let mut control =
        smgr.read_file(storage::control::PATH, storage::control::CONTROL_DATA_SIZE)?;
    control.resize(xlog::PG_CONTROL_FILE_SIZE, 0);
    sink.send_content(&mut w, storage::control::PATH, &control)?;
    if !opt.includewal {
        sink.end_archive()?;
    }
    // do_pg_backup_stop
    cluster.backup_stop(&mut state, &time)?;
    sink.prog.set(PROG_PHASE, 4); // waiting for wal archiving to finish
    if !opt.nowait {
        let mut notices = Vec::new();
        cluster.backup_wait_archived(&state, &mut |n| notices.push(n), &|| Ok(()))?;
        for n in notices {
            sink.c.send(B::from_error(&n));
        }
    }
    let (end, end_tli) = (state.stop, state.stop_tli);
    if opt.includewal {
        sink.prog.set(PROG_PHASE, 5); // transferring wal files
        send_wal(&mut sink, &mut w, &state, seg)?;
        sink.end_archive()?;
    }
    let failures = w.failures;
    if manifest.on {
        wal_ranges(&mut manifest, smgr, &state)?;
        let sum = types::digest::sha256(manifest.text.as_bytes());
        manifest.text += &format!("\"Manifest-Checksum\": \"{}\"}}\n", hex(&sum));
        sink.flush_data()?;
        sink.c.send(B::CopyData(vec![b'm']));
        sink.server_create("backup_manifest.tmp")?;
        if let Some((dir, Some(f))) = &mut sink.server {
            f.write_all(manifest.text.as_bytes()).map_err(io_err)?;
            f.sync_all().map_err(io_err)?;
            std::fs::rename(dir.join("backup_manifest.tmp"), dir.join("backup_manifest"))
                .map_err(io_err)?;
            sink.server_close()?;
        } else if opt.send {
            for chunk in manifest.text.as_bytes().chunks(SINK_BUFFER_LENGTH) {
                let mut m = vec![b'd'];
                m.extend_from_slice(chunk);
                sink.c.send(B::CopyData(m));
            }
        }
    }
    sink.c.send(B::CopyDone);
    send_recptr(sink.c, end, end_tli);
    if failures > 0 {
        let mut e = errors::report!(Warning, sqlstate::WARNING, "");
        e.message = errors::Msg::plural(
            "%lld total checksum verification failure",
            "%lld total checksum verification failures",
            failures,
            errors::args![failures as i64],
        );
        sink.c.send(B::from_error(&e));
        return Err(error!(
            sqlstate::DATA_CORRUPTED,
            "checksum verification failure during base backup"
        ));
    }
    Ok(())
}

/// `bbsink_server_new`: the privilege check, then the folder, created if
/// missing, which must be empty.
fn server_dir(path: &str, may_write: bool) -> Result<std::path::PathBuf, PgError> {
    if !may_write {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to create backup stored on server"
        )
        .detail(
            "Only roles with privileges of the \"%s\" role may create a backup stored on the server.",
            errors::args!["pg_write_server_files"],
        ));
    }
    if !path.starts_with('/') {
        return Err(error!(
            sqlstate::INVALID_NAME,
            "relative path not allowed for backup stored on server"
        ));
    }
    let access = |e: std::io::Error, msg: &'static str| {
        let (code, m) = storage::smgr::file_error(&e);
        PgError::new(
            errors::Severity::Error,
            code,
            msg,
            errors::args![path.to_string(), m],
        )
    };
    // pg_check_dir
    match std::fs::read_dir(path) {
        Ok(mut d) => {
            if d.next().is_some() {
                return Err(error!(
                    sqlstate::DUPLICATE_FILE,
                    "directory \"%s\" exists but is not empty",
                    path.to_string()
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(path)
                .map_err(|e| access(e, "could not create directory \"%s\": %m"))?;
        }
        Err(e) => return Err(access(e, "could not access directory \"%s\": %m")),
    }
    Ok(path.into())
}

/// The WAL part of `perform_base_backup`: the segments from the start's
/// to the end's, and the timeline history files, each with `.done`.
fn send_wal<S: Read + Write>(
    sink: &mut Sink<S>,
    w: &mut Walk,
    state: &bk::BackupState,
    seg: u64,
) -> Result<(), PgError> {
    let first = xlog::seg_file_name(state.start_tli, state.start / seg, seg);
    let endseg = (state.stop - 1) / seg;
    let last = xlog::seg_file_name(state.stop_tli, endseg, seg);
    let is_seg =
        |n: &str| n.len() == 24 && n.bytes().all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'));
    let mut wal = Vec::new();
    let mut hist = Vec::new();
    for n in bk::read_dir(w.smgr, "pg_wal")? {
        if is_seg(&n) && n[8..] >= first[8..] && n[8..] <= last[8..] {
            wal.push(n);
        } else if n.len() == 16 && n.ends_with(".history") {
            hist.push(n);
        }
    }
    wal.sort_by(|a, b| a[8..].cmp(&b[8..]));
    let segno = |n: &str| {
        let per = 0x1_0000_0000 / seg;
        u64::from_str_radix(&n[8..16], 16).unwrap_or(0) * per
            + u64::from_str_radix(&n[16..24], 16).unwrap_or(0)
    };
    let missing = |s: u64, tli: u32| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "could not find WAL file \"%s\"",
            xlog::seg_file_name(tli, s, seg)
        )
    };
    let Some(f) = wal.first() else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "could not find any WAL files"
        ));
    };
    if segno(f) != state.start / seg {
        return Err(missing(state.start / seg, state.start_tli));
    }
    let mut cur = segno(f);
    for n in &wal {
        let s = segno(n);
        if s != cur && s != cur + 1 {
            return Err(missing(cur + 1, state.start_tli));
        }
        cur = s;
    }
    if cur != endseg {
        return Err(missing(endseg, state.stop_tli));
    }
    let mut chunk = vec![0u8; SINK_BUFFER_LENGTH];
    for n in &wal {
        let path = format!("pg_wal/{n}");
        let bad_size = || {
            error!(
                sqlstate::INTERNAL_ERROR,
                "unexpected WAL file size \"%s\"",
                n.clone()
            )
        };
        let st = bk::lstat(w.smgr, &path).map_err(|e| {
            let (code, m) = storage::smgr::file_error(&e);
            error!(code, "could not stat file \"%s\": %m", path.clone(), m)
        })?;
        if st.size != seg {
            return Err(bad_size());
        }
        sink.header(&path, None, &st)?;
        let mut len = 0;
        while len < seg {
            let k = w.smgr.read_at(&path, len, &mut chunk).map_err(|e| {
                let (code, m) = storage::smgr::file_error(&e);
                error!(code, "could not read file \"%s\": %m", path.clone(), m)
            })?;
            if k == 0 {
                return Err(bad_size());
            }
            sink.data(&chunk[..k])?;
            len += k as u64;
        }
        sink.send_content(w, &format!("pg_wal/archive_status/{n}.done"), b"")?;
    }
    for n in &hist {
        let path = format!("pg_wal/{n}");
        if let Ok(st) = bk::lstat(w.smgr, &path) {
            sink.send_file(w, &path, &path, &st, 0, None)?;
        }
        sink.send_content(w, &format!("pg_wal/archive_status/{n}.done"), b"")?;
    }
    Ok(())
}

/// `AddWALInfoToBackupManifest`.
fn wal_ranges(m: &mut Manifest, smgr: &storage::Smgr, s: &bk::BackupState) -> Result<(), PgError> {
    m.text += "\n],\n\"WAL-Ranges\": [\n";
    // readTimeLineHistory(endtli), newest first: (tli, begin, end)
    let hist = storage::standby::read_history(smgr, s.stop_tli);
    let mut entries = vec![(s.stop_tli, hist.last().map_or(0, |h| h.1), 0)];
    for (i, &(tli, end)) in hist.iter().enumerate().rev() {
        let begin = if i == 0 { 0 } else { hist[i - 1].1 };
        entries.push((tli, begin, end));
    }
    let mut endptr = s.stop;
    let (mut first, mut found) = (true, false);
    for (tli, begin, end) in entries {
        if end != 0 && end < s.start {
            continue;
        }
        if first && tli != s.stop_tli {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "expected end timeline %u but found timeline %u", s.stop_tli, tli
            ));
        }
        let b = if tli == s.start_tli {
            s.start
        } else if begin == 0 {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "expected start timeline %u but found timeline %u", s.start_tli, tli
            ));
        } else {
            begin
        };
        m.text += &format!(
            "{}{{ \"Timeline\": {tli}, \"Start-LSN\": \"{:X}/{:08X}\", \"End-LSN\": \"{:X}/{:08X}\" }}",
            if first { "" } else { ",\n" },
            b >> 32,
            b as u32,
            endptr >> 32,
            endptr as u32
        );
        if tli == s.start_tli {
            found = true;
            break;
        }
        endptr = begin;
        first = false;
    }
    if !found {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "start timeline %u not found in history of timeline %u", s.start_tli, s.stop_tli
        ));
    }
    m.text += "\n],\n";
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compress_spec() {
        let e = |a, s| compress_spec_error(a, s).unwrap_or_default();
        assert_eq!(e("none", None), "");
        assert_eq!(
            e("none", Some("1")),
            "compression algorithm \"none\" does not accept a compression level"
        );
        assert_eq!(
            e("gzip", Some("level=9,")),
            "found empty string where a compression option was expected"
        );
        assert_eq!(
            e("gzip", Some("level")),
            "compression option \"level\" requires a value"
        );
        assert_eq!(
            e("gzip", Some("level=high")),
            "value for compression option \"level\" must be an integer"
        );
        assert_eq!(
            e("gzip", Some("236")),
            "compression algorithm \"gzip\" expects a compression level between 1 and 9 (default at -1)"
        );
        assert_eq!(
            e("gzip", Some("long")),
            "compression algorithm \"gzip\" does not support long-distance mode"
        );
        assert_eq!(
            e("zstd", Some("level=5,workers=2,long")),
            "this build does not support compression with ZSTD"
        );
    }

    #[test]
    fn tar_and_names() {
        let st = FileStat {
            kind: FileKind::File,
            size: 10,
            mode: 0o100600,
            mtime: 0,
            uid: 501,
            gid: 20,
        };
        let h = tar_header("base/1/1259", None, &st).unwrap();
        assert_eq!(&h[124..136], b"00000000012 ");
        assert_eq!(&h[100..108], b"0000600 ");
        assert_eq!(h[156], b'0');
        assert!(tar_header(&"x".repeat(100), None, &st).is_err());
        assert_eq!(relation_file("1259"), Some(("1259", "")));
        assert_eq!(relation_file("1259_vm.2"), Some(("1259", "_vm")));
        assert_eq!(relation_file("1259_init"), Some(("1259", "_init")));
        assert_eq!(relation_file("pg_filenode.map"), None);
        assert!(temp_rel_name("t3_16384"));
        assert!(!temp_rel_name("16384"));
        assert_eq!(json_str("a\"b\n"), "\"a\\\"b\\n\"");
    }
}
