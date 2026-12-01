//! `uuid` (16 bytes, by reference); matches src/backend/utils/adt/uuid.c and
//! the uuid/bytea casts in bytea.c.
//!
//! `gen_random_uuid` reads the OS random source. `uuidv7` keeps upstream's
//! per-backend "previous timestamp" in a [`UuidV7Clock`] the session owns, so
//! it is not in the strict builtin registry; the executor calls
//! [`uuidv7`] / [`uuidv7_interval`] with its session's clock.

use std::io::Read;

use crate::datetime::{DateTimeConfig, Interval, timestamp::timestamptz_pl_interval};
use crate::{Result, getbytes};
use errors::{args, error, sqlstate};

pub const UUID_LEN: usize = 16;

/// `string_to_uuid`: 32 hex digits, optionally in braces, with a hyphen
/// allowed after any group of 4.
pub fn uuid_in(s: &str) -> Result<[u8; 16]> {
    let bad = || {
        error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for type %s: \"%s\"", "uuid", s
        )
    };
    let b = s.as_bytes();
    let mut p = 0;
    let braces = b.first() == Some(&b'{');
    p += braces as usize;
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        let (Some(&h), Some(&l)) = (b.get(p), b.get(p + 1)) else {
            return Err(bad());
        };
        if !h.is_ascii_hexdigit() || !l.is_ascii_hexdigit() {
            return Err(bad());
        }
        *o = u8::from_str_radix(&s[p..p + 2], 16).unwrap();
        p += 2;
        if b.get(p) == Some(&b'-') && i % 2 == 1 && i < UUID_LEN - 1 {
            p += 1;
        }
    }
    if braces {
        if b.get(p) != Some(&b'}') {
            return Err(bad());
        }
        p += 1;
    }
    if p != b.len() {
        return Err(bad());
    }
    Ok(out)
}

pub fn uuid_out(u: &[u8]) -> String {
    let mut s = String::with_capacity(36);
    for (i, b) in u.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            s.push('-');
        }
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub fn uuid_recv(buf: &mut &[u8]) -> Result<Vec<u8>> {
    Ok(getbytes(buf, UUID_LEN)?.to_vec())
}

/// `bytea_uuid` (bytea::uuid).
pub fn bytea_uuid(b: &[u8]) -> Result<Vec<u8>> {
    if b.len() != UUID_LEN {
        return Err(error!(
            sqlstate::INVALID_BINARY_REPRESENTATION,
            "invalid input length for type %s", "uuid"
        )
        .detail("Expected %d bytes, got %d.", args![UUID_LEN, b.len()]));
    }
    Ok(b.to_vec())
}

/// `pg_strong_random`.
pub fn strong_random(buf: &mut [u8]) -> Result<()> {
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(buf))
        .map_err(|_| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "could not generate random values"
            )
        })
}

fn set_version(u: &mut [u8; 16], version: u8) {
    u[6] = (u[6] & 0x0f) | (version << 4);
    u[8] = (u[8] & 0x3f) | 0x80;
}

/// `gen_random_uuid` / `uuidv4`.
pub fn gen_random_uuid() -> Result<[u8; 16]> {
    let mut u = [0u8; 16];
    strong_random(&mut u)?;
    set_version(&mut u, 4);
    Ok(u)
}

const NS_PER_MS: i64 = 1_000_000;
const NS_PER_US: i64 = 1_000;
const US_PER_MS: i64 = 1_000;
/// µs from 1970-01-01 to 2000-01-01.
const PG_UNIX_EPOCH_OFFSET_US: i64 = 10957 * 86_400_000_000;
const UUIDV7_MIN_TIMESTAMP: i64 = -PG_UNIX_EPOCH_OFFSET_US;
const UUIDV7_MAX_TIMESTAMP: i64 = ((1 << 48) - 1) * US_PER_MS - PG_UNIX_EPOCH_OFFSET_US;
/// macOS clocks have µs precision: 10 sub-ms bits (12 elsewhere).
const SUBMS_MINIMAL_STEP_BITS: u32 = if cfg!(target_os = "macos") { 10 } else { 12 };
const SUBMS_MINIMAL_STEP_NS: i64 = NS_PER_MS / (1 << SUBMS_MINIMAL_STEP_BITS) + 1;

/// The session's last uuidv7 timestamp (upstream's static `previous_ns`),
/// so a session's v7 UUIDs ascend.
#[derive(Clone, Debug, Default)]
pub struct UuidV7Clock {
    previous_ns: i64,
}

impl UuidV7Clock {
    /// `get_real_time_ns_ascending`.
    fn next_ns(&mut self) -> i64 {
        let d = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let mut ns = d.as_nanos() as i64;
        if cfg!(target_os = "macos") {
            ns -= ns % NS_PER_US;
        }
        if self.previous_ns + SUBMS_MINIMAL_STEP_NS >= ns {
            ns = self.previous_ns + SUBMS_MINIMAL_STEP_NS;
        }
        self.previous_ns = ns;
        ns
    }
}

fn generate_uuidv7(unix_ts_ms: u64, sub_ms: u32) -> Result<[u8; 16]> {
    let mut u = [0u8; 16];
    u[..6].copy_from_slice(&unix_ts_ms.to_be_bytes()[2..]);
    let precision = ((sub_ms as u64 * (1 << 12)) / NS_PER_MS as u64) as u32;
    u[6] = (precision >> 8) as u8;
    u[7] = precision as u8;
    strong_random(&mut u[8..])?;
    if SUBMS_MINIMAL_STEP_BITS == 10 {
        u[7] ^= u[8] >> 6;
    }
    set_version(&mut u, 7);
    Ok(u)
}

/// `uuidv7()`.
pub fn uuidv7(clock: &mut UuidV7Clock) -> Result<[u8; 16]> {
    let ns = clock.next_ns();
    generate_uuidv7((ns / NS_PER_MS) as u64, (ns % NS_PER_MS) as u32)
}

/// `uuidv7(shift interval)`: the timestamp moved by `shift` (in the
/// session time zone, like `timestamptz + interval`).
pub fn uuidv7_interval(
    clock: &mut UuidV7Clock,
    shift: &Interval,
    cfg: &DateTimeConfig,
) -> Result<[u8; 16]> {
    let ns = clock.next_ns();
    if shift.not_finite() {
        return Err(error!(
            sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
            "interval out of range for UUID version 7"
        )
        .detail("UUID version 7 does not support infinite intervals.", args![]));
    }
    let ts = ns / NS_PER_US - PG_UNIX_EPOCH_OFFSET_US;
    let ts = timestamptz_pl_interval(ts, *shift, cfg)?;
    if !(UUIDV7_MIN_TIMESTAMP..=UUIDV7_MAX_TIMESTAMP).contains(&ts) {
        return Err(error!(
            sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
            "timestamp out of range for UUID version 7"
        )
        .detail(
            "UUID version 7 supports timestamps from 1970-01-01 to approximately year 10889.",
            args![],
        ));
    }
    let us = ts + PG_UNIX_EPOCH_OFFSET_US;
    generate_uuidv7(
        (us / US_PER_MS) as u64,
        ((us % US_PER_MS) * NS_PER_US + ns % NS_PER_US) as u32,
    )
}

/// RFC 9562 variant bits.
fn rfc_variant(u: &[u8]) -> bool {
    u[8] & 0xc0 == 0x80
}

/// `uuid_extract_timestamp`: NULL unless an RFC 9562 v1 or v7 UUID.
pub fn uuid_extract_timestamp(u: &[u8]) -> Option<i64> {
    if !rfc_variant(u) {
        return None;
    }
    let b = |i: usize| u[i] as u64;
    match u[6] >> 4 {
        1 => {
            let tms = (b(0) << 24)
                + (b(1) << 16)
                + (b(2) << 8)
                + b(3)
                + (b(4) << 40)
                + (b(5) << 32)
                + ((b(6) & 0xf) << 56)
                + (b(7) << 48);
            // 100-ns units since 1582-10-15 (JD 2299161)
            const GREGORIAN_OFFSET_US: i64 = (2_451_545 - 2_299_161) * 86_400_000_000;
            Some((tms / 10) as i64 - GREGORIAN_OFFSET_US)
        }
        7 => {
            let tms = u64::from_be_bytes([0, 0, u[0], u[1], u[2], u[3], u[4], u[5]]);
            Some((tms * US_PER_MS as u64) as i64 - PG_UNIX_EPOCH_OFFSET_US)
        }
        _ => None,
    }
}

/// `uuid_extract_version`: NULL unless the RFC 9562 variant.
pub fn uuid_extract_version(u: &[u8]) -> Option<i16> {
    rfc_variant(u).then(|| (u[6] >> 4) as i16)
}
