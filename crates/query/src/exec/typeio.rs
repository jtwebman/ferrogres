//! Text I/O for every type: `types::type_io` where it has the type, plus
//! the output functions that need the catalog (`regclass`, `regproc`,
//! `regtype`, `aclitem`) and the small catalog-column types (`oidvector`,
//! `xid`, `tid`, arrays, ...) that the types crate doesn't have yet.
//!
//! ponytail: the catalog-free ones here (arrays, oidvector, int2vector, xid,
//! cid, tid, pg_lsn, pg_node_tree) belong in `crates/types`; move them when
//! types grows arrays properly (Phase 3).

use catalog::{CatalogSnapshot, SearchPath};
use errors::{Result, error, sqlstate};
use storage::Oid;
use types::{Datum, OutputConfig};

pub mod oid {
    use storage::Oid;
    pub const INT2VECTOR: Oid = 22;
    pub const REGPROC: Oid = 24;
    pub const TID: Oid = 27;
    pub const XID: Oid = 28;
    pub const CID: Oid = 29;
    pub const OIDVECTOR: Oid = 30;
    pub const PG_NODE_TREE: Oid = 194;
    pub const UNKNOWN: Oid = 705;
    pub const ACLITEM: Oid = 1033;
    pub const NUMERIC: Oid = 1700;
    pub const REGPROCEDURE: Oid = 2202;
    pub const REGCLASS: Oid = 2205;
    pub const REGTYPE: Oid = 2206;
    pub const PG_LSN: Oid = 3220;
    pub const XID8: Oid = 5069;
    pub const VOID: Oid = 2278;
}

/// What a session's I/O needs besides the value. Functions that read
/// session state find it in `env` (`None` during parse analysis, which
/// evaluates nothing).
pub struct IoCx<'a> {
    pub cat: &'a CatalogSnapshot,
    pub sp: &'a SearchPath,
    pub cfg: OutputConfig,
    pub env: Option<Env<'a>>,
}

/// The session behind a running query.
#[derive(Clone, Copy)]
pub struct Env<'a> {
    pub guc: &'a dyn crate::GucCell,
    pub session: &'a crate::Session,
    /// The current user.
    pub role: Oid,
}

fn not_supported(cat: &CatalogSnapshot, what: &'static str, typ: Oid) -> errors::PgError {
    let name = cat.typ(typ).map_or(typ.to_string(), |t| t.typname.clone());
    match what {
        "input" => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "input of type %s is not supported yet", name
        ),
        _ => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "output of type %s is not supported yet", name
        ),
    }
}

/// The input function (`typinput`) of `typ` applied to `s`.
pub fn input(cx: &IoCx, typ: Oid, s: &str, typmod: i32) -> Result<Datum> {
    use oid::*;
    if let Some(io) = cx.cat.type_io(typ) {
        return (io.input)(s, typmod);
    }
    match typ {
        // ponytail: numeric is kept as its literal text; only casts to
        // float4/float8 work (see exec::expr). Real numeric is Phase 3.
        NUMERIC => Ok(Datum::from_bytes(s.as_bytes())),
        REGCLASS => regclassin(cx, s).map(Datum::from_oid),
        PG_NODE_TREE => Ok(Datum::from_bytes(s.as_bytes())),
        _ => Err(not_supported(cx.cat, "input", typ)),
    }
}

/// The output function (`typoutput`) of `typ`.
pub fn output(cx: &IoCx, typ: Oid, d: &Datum) -> Result<String> {
    use oid::*;
    if let Some(io) = cx.cat.type_io(typ) {
        return Ok((io.output)(d, &cx.cfg));
    }
    Ok(match typ {
        XID | CID => d.as_oid().to_string(),
        VOID => String::new(),
        // An unknown-type literal passed to an "any" argument (unknownout).
        UNKNOWN => String::from_utf8_lossy(d.as_bytes()).into_owned(),
        XID8 => (d.word()).to_string(),
        TID => {
            let b = d.as_bytes();
            let w = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]) as u32;
            format!("({},{})", (w(0) << 16) | w(2), w(4))
        }
        PG_LSN => {
            let v = d.word();
            format!("{:X}/{:08X}", v >> 32, v as u32)
        }
        PG_NODE_TREE => String::from_utf8_lossy(d.as_bytes()).into_owned(),
        OIDVECTOR => vector(d, 4, b'i', |e| e.as_oid().to_string())?,
        INT2VECTOR => vector(d, 2, b's', |e| e.as_i16().to_string())?,
        REGCLASS => regclassout(cx, d.as_oid()),
        REGPROC | REGPROCEDURE => regprocout(cx, d.as_oid()),
        REGTYPE => match d.as_oid() {
            0 => "-".into(),
            t if cx.cat.typ(t).is_some() => crate::analyze::format_type_be(cx.cat, cx.sp, t),
            t => t.to_string(),
        },
        ACLITEM => aclitemout(cx.cat, d.as_bytes()),
        NUMERIC => return Err(not_supported(cx.cat, "output", typ)),
        _ => {
            let elem = cx.cat.element_type(typ);
            if elem == 0 {
                return Err(not_supported(cx.cat, "output", typ));
            }
            array_out(cx, elem, d)?
        }
    })
}

fn malformed() -> errors::PgError {
    error!(sqlstate::DATA_CORRUPTED, "invalid array value")
}

/// `oidvectorout` / `int2vectorout`: elements separated by spaces.
fn vector(d: &Datum, len: i16, align: u8, f: impl Fn(&Datum) -> String) -> Result<String> {
    let elems = catalog::array_elems(d.as_bytes(), len, align).ok_or_else(malformed)?;
    let v: Vec<String> = elems
        .iter()
        .map(|e| e.as_ref().map_or(String::new(), &f))
        .collect();
    Ok(v.join(" "))
}

/// `array_out` (arrayfuncs.c).
fn array_out(cx: &IoCx, elem: Oid, d: &Datum) -> Result<String> {
    let t = cx.cat.typ(elem).ok_or_else(malformed)?;
    let b = d.as_bytes();
    let word = |off: usize| -> Option<i32> {
        Some(i32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
    };
    let ndim = word(0).ok_or_else(malformed)? as usize;
    if ndim == 0 {
        return Ok("{}".into());
    }
    let dims: Vec<i32> = (0..ndim)
        .map(|i| word(12 + 4 * i))
        .collect::<Option<_>>()
        .ok_or_else(malformed)?;
    let lbs: Vec<i32> = (0..ndim)
        .map(|i| word(12 + 4 * ndim + 4 * i))
        .collect::<Option<_>>()
        .ok_or_else(malformed)?;
    let elems = catalog::array_elems(b, t.typlen, t.typalign).ok_or_else(malformed)?;
    let delim = t.typdelim as char;
    let mut strs = Vec::with_capacity(elems.len());
    for e in &elems {
        strs.push(match e {
            None => "NULL".to_string(),
            Some(v) => {
                let s = output(cx, elem, v)?;
                let needs = s.is_empty()
                    || s.eq_ignore_ascii_case("NULL")
                    || s.chars().any(|c| {
                        matches!(
                            c,
                            '"' | '\\' | '{' | '}' | ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c'
                        ) || c == delim
                    });
                if needs {
                    let mut q = String::from("\"");
                    for c in s.chars() {
                        if c == '"' || c == '\\' {
                            q.push('\\');
                        }
                        q.push(c);
                    }
                    q.push('"');
                    q
                } else {
                    s
                }
            }
        });
    }
    let mut out = String::new();
    if lbs.iter().any(|&l| l != 1) {
        for (d, l) in dims.iter().zip(&lbs) {
            out.push_str(&format!("[{}:{}]", l, l + d - 1));
        }
        out.push('=');
    }
    // Nested braces, row-major.
    fn emit(out: &mut String, dims: &[i32], strs: &mut std::slice::Iter<String>, delim: char) {
        out.push('{');
        for i in 0..dims[0] {
            if i > 0 {
                out.push(delim);
            }
            if dims.len() == 1 {
                out.push_str(strs.next().map_or("", |s| s.as_str()));
            } else {
                emit(out, &dims[1..], strs, delim);
            }
        }
        out.push('}');
    }
    emit(&mut out, &dims, &mut strs.iter(), delim);
    Ok(out)
}

/// `regclassin` (regproc.c).
fn regclassin(cx: &IoCx, s: &str) -> Result<Oid> {
    if s == "-" {
        return Ok(0);
    }
    if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) {
        return types::oidin(s);
    }
    let names = guc::split_identifier_string(s, b'.')
        .filter(|n| !n.is_empty())
        .ok_or_else(|| error!(sqlstate::INVALID_NAME, "invalid name syntax"))?;
    let (cat, schema, rel) = match names.as_slice() {
        [r] => (None, None, r),
        [s, r] => (None, Some(s.as_str()), r),
        [c, s, r] => (Some(c.as_str()), Some(s.as_str()), r),
        _ => {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "improper relation name (too many dotted names): %s",
                names.join(".")
            ));
        }
    };
    match cx.cat.range_var_get_relid(cx.sp, cat, schema, rel, true)? {
        Some(r) => Ok(r),
        None => Err(error!(
            sqlstate::UNDEFINED_TABLE,
            "relation \"%s\" does not exist",
            names.join(".")
        )),
    }
}

fn quote_qualified(nsp: Option<&str>, name: &str) -> String {
    let q = |s| guc::quote_identifier(s, false);
    match nsp {
        Some(n) => format!("{}.{}", q(n), q(name)),
        None => q(name),
    }
}

/// `regclassout`.
fn regclassout(cx: &IoCx, relid: Oid) -> String {
    if relid == 0 {
        return "-".into();
    }
    let Some(r) = cx.cat.rel(relid) else {
        return relid.to_string();
    };
    let nsp = (!cx.cat.relation_is_visible(cx.sp, relid))
        .then(|| cx.cat.namespace(r.relnamespace).map(|n| n.nspname.as_str()))
        .flatten();
    quote_qualified(nsp, &r.relname)
}

/// `regprocout`: the name, qualified unless it alone is found by it.
fn regprocout(cx: &IoCx, proid: Oid) -> String {
    if proid == 0 {
        return "-".into();
    }
    let Some(p) = cx.cat.proc(proid) else {
        return proid.to_string();
    };
    let unique = cx
        .cat
        .func_candidates(cx.sp, &[p.proname.as_str()], None, Default::default())
        .is_ok_and(|(c, _)| c.len() == 1 && c[0].oid == proid);
    let nsp = (!unique)
        .then(|| cx.cat.namespace(p.pronamespace).map(|n| n.nspname.as_str()))
        .flatten();
    quote_qualified(nsp, &p.proname)
}

/// `aclitemout` (acl.c): `grantee=privs/grantor`.
fn aclitemout(cat: &CatalogSnapshot, b: &[u8]) -> String {
    const RIGHTS: &[u8] = b"arwdDxtXUCTcsAm";
    let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let (grantee, grantor) = (u32_at(0), u32_at(4));
    let privs = u64::from_le_bytes(b[8..16].try_into().unwrap());
    let putid = |out: &mut String, role: Oid| match cat.authid(role) {
        Some(a) => {
            let safe = a
                .rolname
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80);
            if !safe {
                out.push('"');
            }
            out.push_str(&a.rolname.replace('"', "\"\""));
            if !safe {
                out.push('"');
            }
        }
        None => out.push_str(&role.to_string()),
    };
    let mut out = String::new();
    if grantee != 0 {
        putid(&mut out, grantee);
    }
    out.push('=');
    for (i, &c) in RIGHTS.iter().enumerate() {
        if privs & (1 << i) != 0 {
            out.push(c as char);
        }
        if (privs >> 32) & (1 << i) != 0 {
            out.push('*');
        }
    }
    out.push('/');
    putid(&mut out, grantor);
    out
}
