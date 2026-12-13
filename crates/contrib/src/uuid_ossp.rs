//! contrib/uuid-ossp (uuid-ossp.c), without a UUID library: the generators
//! are written out here (RFC 4122), not OSSP's or e2fsprogs'.
//!
//! ponytail: version 1 UUIDs use a random node (multicast and
//! local-admin bits set, as OSSP does when it finds no MAC address), the
//! same for every one made since the cluster started; no MAC lookup.

use ext::{Cx, Datum, Function, Library, Registry, Result, error, sqlstate};
use sha1::Digest;
use std::sync::{Arc, Mutex};

pub const LIBRARY: Library = Library {
    name: "uuid-ossp",
    register: |r: &mut Registry| {
        r.add("uuid_nil", Function::WithCx(|_, _| Ok(uuid([0; 16]))));
        r.add("uuid_ns_dns", Function::WithCx(|_, _| Ok(uuid(NS_DNS))));
        r.add("uuid_ns_url", Function::WithCx(|_, _| Ok(uuid(NS_URL))));
        r.add("uuid_ns_oid", Function::WithCx(|_, _| Ok(uuid(NS_OID))));
        r.add("uuid_ns_x500", Function::WithCx(|_, _| Ok(uuid(NS_X500))));
        r.add("uuid_generate_v1", Function::WithCx(|cx, _| v1(cx, false)));
        r.add("uuid_generate_v1mc", Function::WithCx(|cx, _| v1(cx, true)));
        r.add("uuid_generate_v3", Function::WithCx(|_, a| named(a, 3)));
        r.add("uuid_generate_v5", Function::WithCx(|_, a| named(a, 5)));
        r.add(
            "uuid_generate_v4",
            Function::WithCx(|_, _| Ok(uuid(ext::uuid::gen_random_uuid()?))),
        );
    },
};

// RFC 4122 appendix C
const NS_DNS: [u8; 16] = [
    0x6b, 0xa7, 0xb8, 0x10, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30, 0xc8,
];
const NS_URL: [u8; 16] = [
    0x6b, 0xa7, 0xb8, 0x11, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30, 0xc8,
];
const NS_OID: [u8; 16] = [
    0x6b, 0xa7, 0xb8, 0x12, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30, 0xc8,
];
const NS_X500: [u8; 16] = [
    0x6b, 0xa7, 0xb8, 0x14, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30, 0xc8,
];

fn uuid(b: [u8; 16]) -> Option<Datum> {
    Some(Datum::from_bytes(b.to_vec()))
}

/// What version 1 UUIDs share: the last timestamp (kept increasing), the
/// clock sequence and the node.
struct Clock {
    last: u64,
    seq: u16,
    node: [u8; 6],
}

fn clock(cx: &dyn Cx) -> Result<Arc<Mutex<Clock>>> {
    cx.shared_state("uuid-ossp", &mut || {
        let mut r = [0u8; 8];
        let _ = ext::uuid::strong_random(&mut r);
        let mut node = [r[2], r[3], r[4], r[5], r[6], r[7]];
        node[0] |= 0x03;
        Arc::new(Mutex::new(Clock {
            last: 0,
            seq: u16::from_be_bytes([r[0], r[1]]) & 0x3fff,
            node,
        }))
    })?
    .downcast::<Mutex<Clock>>()
    .map_err(|_| error!(sqlstate::INTERNAL_ERROR, "uuid-ossp state"))
}

// RFC 4122 4.2.2; `mc`: a fresh random node with the multicast and
// local-admin bits set (uuid-ossp.c's UUID_MAKE_MC)
fn v1(cx: &dyn Cx, mc: bool) -> Result<Option<Datum>> {
    let c = clock(cx)?;
    let mut c = c.lock().unwrap_or_else(|e| e.into_inner());
    let unix_100ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        / 100;
    // 100ns intervals from 1582-10-15 to 1970-01-01
    let mut t = unix_100ns as u64 + 0x01B2_1DD2_1381_4000;
    if t <= c.last {
        t = c.last + 1;
    }
    c.last = t;
    let mut node = c.node;
    if mc {
        let mut r = [0u8; 6];
        ext::uuid::strong_random(&mut r)?;
        node = r;
        node[0] |= 0x03;
    }
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&(t as u32).to_be_bytes());
    b[4..6].copy_from_slice(&((t >> 32) as u16).to_be_bytes());
    b[6..8].copy_from_slice(&(((t >> 48) as u16 & 0x0fff) | 0x1000).to_be_bytes());
    b[8..10].copy_from_slice(&(c.seq | 0x8000).to_be_bytes());
    b[10..].copy_from_slice(&node);
    Ok(uuid(b))
}

// RFC 4122 4.3: hash of namespace and name (v3 MD5, v5 SHA-1)
fn named(a: &[Option<Datum>], version: u8) -> Result<Option<Datum>> {
    let ns = a[0].as_ref().unwrap().as_bytes();
    let name = a[1].as_ref().unwrap().as_bytes();
    let mut m = ns.to_vec();
    m.extend_from_slice(name);
    let h: Vec<u8> = if version == 3 {
        ext::digest::md5(&m).to_vec()
    } else {
        sha1::Sha1::digest(&m).to_vec()
    };
    let mut b = [0u8; 16];
    b.copy_from_slice(&h[..16]);
    b[6] = (b[6] & 0x0f) | (version << 4);
    b[8] = (b[8] & 0x3f) | 0x80;
    Ok(uuid(b))
}
