//! Text I/O for every type: `types::type_io` where it has the type, plus
//! the output functions that need the catalog (`regclass`, `regproc`,
//! `regtype`, `aclitem`) and the small catalog-column types (`oidvector`,
//! `xid`, `tid`, arrays, ...) that the types crate doesn't have yet.
//!
//! Arrays go through `types::array` with their element type's I/O.
//!
//! ponytail: the catalog-free ones here (oidvector, int2vector, xid, cid,
//! tid, pg_lsn, pg_node_tree) belong in `crates/types`.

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
    pub const REGROLE: Oid = 4096;
    pub const REGNAMESPACE: Oid = 4089;
    pub const REGCOLLATION: Oid = 4191;
    pub const REGTYPE: Oid = 2206;
    pub const REGCONFIG: Oid = 3734;
    pub const REGDICTIONARY: Oid = 3769;
    pub const PG_LSN: Oid = 3220;
    pub const XID8: Oid = 5069;
    pub const VOID: Oid = 2278;
    pub const RECORD: Oid = 2249;
}

/// What a session's I/O needs besides the value. Functions that read
/// session state find it in `env` (`None` during parse analysis, which
/// evaluates nothing).
pub struct IoCx<'a> {
    pub cat: &'a CatalogSnapshot,
    pub sp: &'a SearchPath,
    pub cfg: OutputConfig,
    /// DateStyle, TimeZone, statement start time.
    pub dt: &'a types::DateTimeConfig,
    pub env: Option<Env<'a>>,
}

/// A `DateTimeConfig` with the defaults, for callers with no session.
pub fn default_dt() -> &'static types::DateTimeConfig {
    static D: std::sync::LazyLock<types::DateTimeConfig> =
        std::sync::LazyLock::new(types::DateTimeConfig::default);
    &D
}

/// The session behind a running query.
#[derive(Clone, Copy)]
pub struct Env<'a> {
    pub guc: &'a dyn crate::GucCell,
    pub session: &'a crate::Session,
    /// The current user.
    pub role: Oid,
    pub superuser: bool,
    /// The session's transaction (sequence pages, `pg_sequence`).
    pub xact: &'a storage::Transaction,
    /// `transaction_read_only`.
    pub read_only: bool,
    /// The cancel flag (`CHECK_FOR_INTERRUPTS`).
    pub cancel: &'a std::sync::atomic::AtomicBool,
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
    // domain_in: the base type's input, then the domain's constraints
    if let Some(t) = cx.cat.typ(typ).filter(|t| t.typtype == b'd') {
        let d = input(cx, t.typbasetype, s, t.typtypmod)?;
        super::expr::domain_check(cx, typ, Some(d.clone()))?;
        return Ok(d);
    }
    if let Some(io) = cx.cat.type_io(typ) {
        return io.input_with(s, typmod, cx.dt);
    }
    match typ {
        REGCLASS => regclassin(cx, s).map(Datum::from_oid),
        REGCONFIG | REGDICTIONARY => regtsin(cx, typ, s).map(Datum::from_oid),
        REGTYPE => regtypein(cx, s).map(Datum::from_oid),
        REGCOLLATION => {
            if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) {
                return types::oidin(s).map(Datum::from_oid);
            }
            let n = guc::split_identifier_string(s, b'.')
                .ok_or_else(|| error!(sqlstate::INVALID_NAME, "invalid name syntax"))?;
            crate::indexcmds::collation_oid(cx.cat, cx.sp, &n).map(Datum::from_oid)
        }
        REGROLE | REGNAMESPACE => {
            if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) {
                return types::oidin(s).map(Datum::from_oid);
            }
            let n = guc::split_identifier_string(s, b'.')
                .filter(|n| n.len() == 1)
                .ok_or_else(|| error!(sqlstate::INVALID_NAME, "invalid name syntax"))?;
            if typ == REGROLE {
                match cx.cat.authid_by_name(&n[0]) {
                    Some(a) => Ok(Datum::from_oid(a.oid)),
                    None => Err(error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "role \"%s\" does not exist",
                        n[0].as_str()
                    )),
                }
            } else {
                match cx.cat.namespace_by_name(&n[0]) {
                    Some(a) => Ok(Datum::from_oid(a.oid)),
                    None => Err(error!(
                        sqlstate::UNDEFINED_SCHEMA,
                        "schema \"%s\" does not exist",
                        n[0].as_str()
                    )),
                }
            }
        }
        // int2vectorin / oidvectorin: space-separated, lower bound 0.
        // ponytail: errors quote the bad number, not the rest of the string.
        INT2VECTOR => {
            let v = s
                .split_ascii_whitespace()
                .map(|t| types::int2in(t).map(Datum::from_i16))
                .collect::<Result<Vec<_>>>()?;
            Ok(catalog::make_array(types::typoid::INT2, 0, &v, 2, b's'))
        }
        OIDVECTOR => {
            let v = s
                .split_ascii_whitespace()
                .map(|t| types::oidin(t).map(Datum::from_oid))
                .collect::<Result<Vec<_>>>()?;
            Ok(catalog::make_array(types::typoid::OID, 0, &v, 4, b'i'))
        }
        PG_NODE_TREE => Ok(Datum::from_bytes(s.as_bytes())),
        ACLITEM => catalog::aclitem_in(cx.cat, s).map(|a| a.to_datum()),
        RECORD => super::record::record_in(cx, typ, s),
        _ => match cx.cat.typ(typ) {
            Some(t) if t.typtype == b'r' => super::rangefuncs::range_input(cx, typ, s),
            Some(t) if t.typtype == b'm' => super::rangefuncs::multirange_input(cx, typ, s),
            Some(t) if t.typtype == b'e' => super::rangefuncs::enum_input(cx, typ, s),
            Some(t) if t.typtype == b'c' => super::record::record_in(cx, typ, s),
            Some(t) if t.typelem != 0 && is_array_io(cx, t.typinput, "array_in") => {
                array_input(cx, t.typelem, s, typmod)
            }
            _ => Err(not_supported(cx.cat, "input", typ)),
        },
    }
}

/// `domain_in` of a NULL: a NOT NULL domain refuses it.
pub fn input_null(cx: &IoCx, typ: Oid) -> Result<()> {
    if cx.cat.typ(typ).is_some_and(|t| t.typtype == b'd') {
        super::expr::domain_check(cx, typ, None)?;
    }
    Ok(())
}

/// The output function (`typoutput`) of `typ`.
pub fn output(cx: &IoCx, typ: Oid, d: &Datum) -> Result<String> {
    use oid::*;
    // a domain prints as its base type
    if cx.cat.typ(typ).is_some_and(|t| t.typtype == b'd') {
        return output(cx, cx.cat.base_type(typ), d);
    }
    if let Some(io) = cx.cat.type_io(typ) {
        return Ok(io.output_with(d, &cx.cfg, cx.dt));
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
        OIDVECTOR => vector(d, types::typoid::OID, 4, b'i', |e| e.as_oid().to_string())?,
        INT2VECTOR => vector(d, types::typoid::INT2, 2, b's', |e| e.as_i16().to_string())?,
        REGCLASS => regclassout(cx, d.as_oid()),
        REGCOLLATION => match d.as_oid() {
            0 => "-".into(),
            o if cx.cat.collation(o).is_some() => {
                crate::ruleutils::generate_collation_name(cx.cat, cx.sp, o)
            }
            o => o.to_string(),
        },
        REGCONFIG | REGDICTIONARY => regtsout(cx, typ, d.as_oid()),
        REGROLE | REGNAMESPACE => match d.as_oid() {
            0 => "-".into(),
            o => {
                let name = if typ == REGROLE {
                    cx.cat.authid(o).map(|a| a.rolname.clone())
                } else {
                    cx.cat.namespace(o).map(|a| a.nspname.clone())
                };
                match name {
                    Some(n) => guc::quote_identifier(&n, false),
                    None => o.to_string(),
                }
            }
        },
        REGPROC | REGPROCEDURE => regprocout(cx, d.as_oid()),
        REGTYPE => match d.as_oid() {
            0 => "-".into(),
            t if cx.cat.typ(t).is_some() => crate::analyze::format_type_be(cx.cat, cx.sp, t),
            t => t.to_string(),
        },
        ACLITEM => match catalog::AclItem::from_bytes(d.as_bytes()) {
            Some(a) => catalog::aclitem_out(cx.cat, &a),
            None => return Err(not_supported(cx.cat, "output", typ)),
        },
        RECORD => super::record::record_out(cx, d)?,
        _ => match cx.cat.typ(typ) {
            Some(t) if t.typtype == b'r' => super::rangefuncs::range_output(cx, typ, d)?,
            Some(t) if t.typtype == b'm' => super::rangefuncs::multirange_output(cx, typ, d)?,
            Some(t) if t.typtype == b'e' => super::rangefuncs::enum_output(cx, d)?,
            Some(t) if t.typtype == b'c' => super::record::record_out(cx, d)?,
            Some(t) if t.typelem != 0 && is_array_io(cx, t.typoutput, "array_out") => {
                array_out(cx, t.typelem, d)?
            }
            _ => return Err(not_supported(cx.cat, "output", typ)),
        },
    })
}

fn malformed() -> errors::PgError {
    error!(sqlstate::DATA_CORRUPTED, "invalid array value")
}

/// `oidvectorout` / `int2vectorout`: elements separated by spaces.
fn vector(
    d: &Datum,
    elem: Oid,
    len: i16,
    align: u8,
    f: impl Fn(&Datum) -> String,
) -> Result<String> {
    // check_valid_oidvector / check_valid_int2vector
    let b = d.as_bytes();
    if types::array::ndim(b) != 1
        || types::array::has_null_bitmap(b)
        || types::array::elemtype(b) != elem
    {
        let name = if elem == types::typoid::OID {
            "array is not a valid oidvector"
        } else {
            "array is not a valid int2vector"
        };
        return Err(errors::PgError::new(
            errors::Severity::Error,
            sqlstate::DATATYPE_MISMATCH,
            name,
            vec![],
        ));
    }
    let elems = catalog::array_elems(d.as_bytes(), len, align).ok_or_else(malformed)?;
    let v: Vec<String> = elems
        .iter()
        .map(|e| e.as_ref().map_or(String::new(), &f))
        .collect();
    Ok(v.join(" "))
}

/// `typ`'s storage properties as an array element (`get_typlenbyvalalign`
/// and `typdelim`).
pub fn elem_info(cat: &CatalogSnapshot, typ: Oid) -> Result<types::array::Elem> {
    let t = cat.typ(typ).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for type %u", typ
        )
    })?;
    Ok(types::array::Elem {
        typ,
        len: t.typlen,
        byval: t.typbyval,
        align: t.typalign,
        delim: t.typdelim,
    })
}

/// Whether I/O function `f` is the array one (`array_in`/`array_out`):
/// true arrays, not `oidvector`.
fn is_array_io(cx: &IoCx, f: Oid, prosrc: &str) -> bool {
    cx.cat.proc(f).is_some_and(|p| p.prosrc == prosrc)
}

/// `array_in` for elements of type `elem` (with typmod `typmod`).
fn array_input(cx: &IoCx, elem: Oid, s: &str, typmod: i32) -> Result<Datum> {
    let e = elem_info(cx.cat, elem)?;
    types::array::array_in(s, &e, &mut |v| input(cx, elem, v, typmod))
}

/// `array_out`.
fn array_out(cx: &IoCx, elem: Oid, d: &Datum) -> Result<String> {
    let e = elem_info(cx.cat, elem)?;
    types::array::array_out(d.as_bytes(), &e, &mut |v| output(cx, elem, v))
}

/// `regtypein` (regproc.c): a type OID, or a name as `parseTypeString` reads it.
fn regtypein(cx: &IoCx, s: &str) -> Result<Oid> {
    if s == "-" {
        return Ok(0);
    }
    let t = s.trim();
    if !t.is_empty() && t.bytes().all(|c| c.is_ascii_digit()) {
        return types::oidin(t);
    }
    let tn = parser::raw_parse_type_name(t, Default::default())?;
    let names: Vec<&str> = tn.names.iter().map(String::as_str).collect();
    match cx
        .cat
        .lookup_type_name(cx.sp, &names, !tn.array_bounds.is_empty(), true)?
    {
        Some(o) => Ok(o),
        None => Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "type \"%s\" does not exist", t
        )),
    }
}

/// `regclassin` (regproc.c).
pub(crate) fn regclassin(cx: &IoCx, s: &str) -> Result<Oid> {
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

/// `stringToQualifiedNameList`.
pub(crate) fn qualified_name_list(s: &str) -> Result<Vec<String>> {
    guc::split_identifier_string(s, b'.')
        .filter(|n| !n.is_empty())
        .ok_or_else(|| error!(sqlstate::INVALID_NAME, "invalid name syntax"))
}

/// `regconfigin` / `regdictionaryin` (regproc.c).
fn regtsin(cx: &IoCx, typ: Oid, s: &str) -> Result<Oid> {
    if s == "-" {
        return Ok(0);
    }
    if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) {
        return types::oidin(s);
    }
    let names = qualified_name_list(s)?;
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    if typ == oid::REGCONFIG {
        match cx.cat.ts_config_oid_by_names(cx.sp, &refs)? {
            Some(o) => Ok(o),
            None => Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "text search configuration \"%s\" does not exist",
                names.join(".")
            )),
        }
    } else {
        match cx.cat.ts_dict_oid_by_names(cx.sp, &refs)? {
            Some(o) => Ok(o),
            None => Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "text search dictionary \"%s\" does not exist",
                names.join(".")
            )),
        }
    }
}

/// `regconfigout` / `regdictionaryout`.
fn regtsout(cx: &IoCx, typ: Oid, o: Oid) -> String {
    if o == 0 {
        return "-".into();
    }
    let (found, visible) = if typ == oid::REGCONFIG {
        (
            cx.cat.ts_config_name(o),
            cx.cat.ts_config_is_visible(cx.sp, o),
        )
    } else {
        (cx.cat.ts_dict_name(o), cx.cat.ts_dict_is_visible(cx.sp, o))
    };
    let Some((nsp, name)) = found else {
        return o.to_string();
    };
    let nsp = (!visible)
        .then(|| cx.cat.namespace(nsp).map(|n| n.nspname.as_str()))
        .flatten();
    quote_qualified(nsp, name)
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
