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
    pub const REFCURSOR: Oid = 1790;
    pub const XID: Oid = 28;
    pub const CID: Oid = 29;
    pub const OIDVECTOR: Oid = 30;
    pub const PG_NODE_TREE: Oid = 194;
    pub const UNKNOWN: Oid = 705;
    pub const CSTRING: Oid = 2275;
    pub const ANYARRAY: Oid = 2277;
    pub const ACLITEM: Oid = 1033;
    pub const NUMERIC: Oid = 1700;
    pub const REGPROCEDURE: Oid = 2202;
    pub const REGOPER: Oid = 2203;
    pub const REGOPERATOR: Oid = 2204;
    pub const REGCLASS: Oid = 2205;
    pub const REGDATABASE: Oid = 6490;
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

impl<'a> IoCx<'a> {
    /// The catalogs a name lookup at execution sees (RangeVarGetRelid reads
    /// the syscache): the session's current ones, not the plan's, which
    /// keep an older snapshot when the plan survived DDL or a function
    /// running it made DDL.
    pub fn current_catalog(&self) -> Option<std::sync::Arc<CatalogSnapshot>> {
        self.env.and_then(|e| e.session.catalog.borrow().clone())
    }

    /// `self` over the session's current catalogs `now` (from
    /// [`Self::current_catalog`]) when they differ from `self.cat`, else
    /// `None`: output and catalog-reading functions see DDL run earlier in
    /// the transaction, as stock's syscache does.
    pub fn refreshed<'x>(&self, now: Option<&'x CatalogSnapshot>) -> Option<IoCx<'x>>
    where
        'a: 'x,
    {
        // only after procedural code changed the catalogs: otherwise `self`
        // may hold newer ones than the session (a utility statement's own)
        if !self.env?.session.catalog_changed.get() {
            return None;
        }
        let c = now.filter(|c| !std::ptr::eq(*c, self.cat))?;
        Some(IoCx {
            cat: c,
            sp: self.sp,
            cfg: self.cfg,
            dt: self.dt,
            env: self.env,
        })
    }
}

/// A `DateTimeConfig` with the defaults, for callers with no session.
pub fn default_dt() -> &'static types::DateTimeConfig {
    static D: std::sync::LazyLock<types::DateTimeConfig> =
        std::sync::LazyLock::new(types::DateTimeConfig::default);
    &D
}

/// [`default_dt`] in a database of encoding `enc` (names, jsonb keys).
pub fn default_dt_in(enc: &'static str) -> &'static types::DateTimeConfig {
    const N: usize = types::mb::ENCODINGS.len();
    static D: [std::sync::OnceLock<types::DateTimeConfig>; N] =
        [const { std::sync::OnceLock::new() }; N];
    let Some(i) = types::mb::ENCODINGS.iter().position(|e| *e == enc) else {
        return default_dt();
    };
    D[i].get_or_init(|| types::DateTimeConfig {
        encoding: enc,
        ..Default::default()
    })
}

/// Move the WARNINGs functions left in the `DateTimeConfig` to the session.
pub fn drain_dt_warnings(io: &IoCx) {
    let mut w = io.dt.warnings.lock().unwrap();
    if w.is_empty() {
        return;
    }
    match &io.env {
        Some(env) => env.session.notices.borrow_mut().extend(w.drain(..)),
        None => w.clear(),
    }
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
    /// The statement's snapshot (`GetActiveSnapshot`), where known.
    pub snapshot: Option<&'a storage::xact::Snapshot>,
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

/// NO_XML_SUPPORT(): ferrogres is built like stock without libxml.
// matches src/backend/utils/adt/xml.c NO_XML_SUPPORT
pub(crate) fn no_xml_support() -> errors::PgError {
    error!(sqlstate::FEATURE_NOT_SUPPORTED, "unsupported XML feature").detail(
        "This functionality requires the server to be built with libxml support.",
        vec![],
    )
}

/// The I/O functions [`input`] ends up calling for `typ` when it is a plain
/// built-in type (no domain, reg* or encoding special case), for callers
/// converting many values (COPY FROM) to look up once.
pub fn plain_input(cx: &IoCx, typ: Oid) -> Option<types::TypeIo> {
    let special = is_reg(typ)
        || matches!(typ, types::typoid::BYTEA | types::typoid::CHAR)
        || cx.cat.typ(typ).is_some_and(|t| t.typtype == b'd');
    if special { None } else { cx.cat.type_io(typ) }
}

/// The input function (`typinput`) of `typ` applied to `s`.
pub fn input(cx: &IoCx, typ: Oid, s: &str, typmod: i32) -> Result<Datum> {
    use oid::*;
    if is_reg(typ) {
        let now = cx.current_catalog();
        if let Some(fresh) = cx.refreshed(now.as_deref()) {
            return input(&fresh, typ, s, typmod);
        }
    }
    // domain_in: the base type's input, then the domain's constraints
    if let Some(t) = cx.cat.typ(typ).filter(|t| t.typtype == b'd') {
        let d = input(cx, t.typbasetype, s, t.typtypmod)?;
        super::expr::domain_check(cx, typ, Some(d.clone()))?;
        return Ok(d);
    }
    // byteain / charin take the bytes of the database encoding (P1-346b)
    if matches!(typ, types::typoid::BYTEA | types::typoid::CHAR)
        && !s.is_ascii()
        && types::mb::stored_differently(cx.cat.encoding())
    {
        let b = types::mb::to_server(cx.cat.encoding(), s.as_bytes())?;
        if typ == types::typoid::CHAR {
            return Ok(Datum::from_char(b[0]));
        }
        if !s.starts_with("\\x") {
            let esc: String = (b.iter())
                .map(|&c| match c {
                    0x80.. => format!("\\{c:03o}"),
                    _ => (c as char).to_string(),
                })
                .collect();
            return types::byteain(&esc).map(Datum::from_bytes);
        }
    }
    if let Some(io) = cx.cat.type_io(typ) {
        return io.input_with(s, typmod, cx.dt);
    }
    match typ {
        REGPROC | REGPROCEDURE | REGOPER | REGOPERATOR | REGCLASS | REGTYPE | REGCOLLATION
        | REGCONFIG | REGDICTIONARY | REGROLE | REGNAMESPACE | REGDATABASE => {
            super::regproc::input(cx, typ, s).map(Datum::from_oid)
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
            // oidvectorin: each number ends where strtoul stops, so errors quote
            // the rest of the string from the bad number on.
            let mut v = Vec::new();
            let mut rest = s.trim_start_matches(|c: char| c.is_ascii_whitespace());
            while !rest.is_empty() {
                let (n, end) = types::uint32in_prefix(rest, "oid")?;
                v.push(Datum::from_oid(n));
                rest = rest[end..].trim_start_matches(|c: char| c.is_ascii_whitespace());
            }
            Ok(catalog::make_array(types::typoid::OID, 0, &v, 4, b'i'))
        }
        PG_NODE_TREE | CSTRING => Ok(Datum::from_bytes(s.as_bytes())),
        ACLITEM => catalog::aclitem_in(cx.cat, s).map(|a| a.to_datum()),
        RECORD => super::record::record_in(cx, typ, s),
        142 => Err(no_xml_support()), // xml_in
        _ => match cx.cat.typ(typ) {
            Some(t) if t.typtype == b'r' => super::rangefuncs::range_input(cx, typ, s),
            Some(t) if t.typtype == b'm' => super::rangefuncs::multirange_input(cx, typ, s),
            Some(t) if t.typtype == b'e' => super::rangefuncs::enum_input(cx, typ, s),
            Some(t) if t.typtype == b'c' => super::record::record_in(cx, typ, s),
            Some(t) if t.typelem != 0 && is_array_io(cx, t.typinput, "array_in") => {
                array_input(cx, t.typelem, s, typmod)
            }
            // CREATE TYPE ... (INPUT = fn): call the function
            Some(t) if user_base_type(t) => {
                let ioparam = if t.typelem != 0 { t.typelem } else { typ };
                let args = [
                    Some(Datum::from_bytes(s.as_bytes())),
                    Some(Datum::from_oid(ioparam)),
                    Some(Datum::from_i32(typmod)),
                ];
                let n = cx.cat.proc(t.typinput).map_or(1, |p| p.proargtypes.len());
                match call_internal(cx, t.typinput, args[..n].to_vec(), typ)? {
                    Some(d) => Ok(d),
                    None => Err(error!(
                        sqlstate::NULL_VALUE_NOT_ALLOWED,
                        "input function %s returned null", &t.typname
                    )),
                }
            }
            // anyrange_in and friends
            Some(t) if t.typtype == b'p' => Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot accept a value of type %s", &t.typname
            )),
            _ => Err(not_supported(cx.cat, "input", typ)),
        },
    }
}

/// A type made by CREATE TYPE with I/O functions of its own.
pub(crate) fn user_base_type(t: &catalog::PgType) -> bool {
    t.typtype == b'b' && t.oid >= 16384 && t.typisdefined && t.typinput != 0 && t.typoutput != 0
}

/// Call the internal-language function `funcid` (a type's I/O function).
fn call_internal(
    cx: &IoCx,
    funcid: Oid,
    args: Vec<Option<Datum>>,
    rettype: Oid,
) -> Result<Option<Datum>> {
    use super::expr::{Impl, implementation};
    use super::funcs::{FnCx, Native};
    let (imp, strict) = implementation(cx.cat, funcid)?;
    if strict && args.iter().any(Option::is_none) {
        return Ok(None);
    }
    let vals = || args.iter().map(|a| a.clone().unwrap()).collect::<Vec<_>>();
    match imp {
        Impl::Builtin(f) => f(&vals()).map(Some),
        Impl::Support(f) => f.call(&vals()).map(Some),
        Impl::Cx(f) => f(&vals(), cx.dt).map(Some),
        Impl::Full(f) => f(&args, cx.dt),
        Impl::Ext(f) => {
            let argtypes = (cx.cat.proc(funcid)).map_or(Vec::new(), |p| p.proargtypes.clone());
            f.call(&crate::funccmds::ExtCx::call(cx, &argtypes, rettype), &args)
        }
        Impl::Native(Native::Scalar(f)) => {
            let mut argtypes = cx
                .cat
                .proc(funcid)
                .map_or(Vec::new(), |p| p.proargtypes.clone());
            let mut rettype = rettype;
            super::funcs::io_retarget(cx.cat, funcid, &mut argtypes, &mut rettype);
            f(
                &FnCx {
                    io: cx,
                    funcid,
                    argtypes: &argtypes,
                    rettype,
                    variadic: false,
                    collation: 0,
                    coldefs: &[],
                    scalar: false,
                },
                &args,
            )
        }
        _ => Err(not_supported(cx.cat, "input", rettype)),
    }
}

/// `domain_in` of a NULL: a NOT NULL domain refuses it.
pub fn input_null(cx: &IoCx, typ: Oid) -> Result<()> {
    if cx.cat.typ(typ).is_some_and(|t| t.typtype == b'd') {
        super::expr::domain_check(cx, typ, None)?;
    }
    Ok(())
}

/// The reg* types: their I/O reads the syscache.
fn is_reg(typ: Oid) -> bool {
    use oid::*;
    matches!(
        typ,
        REGPROC
            | REGPROCEDURE
            | REGOPER
            | REGOPERATOR
            | REGCLASS
            | REGTYPE
            | REGCOLLATION
            | REGCONFIG
            | REGDICTIONARY
            | REGROLE
            | REGNAMESPACE
    )
}

/// The output function (`typoutput`) of `typ`.
pub fn output(cx: &IoCx, typ: Oid, d: &Datum) -> Result<String> {
    use oid::*;
    // reg* output looks names up in the syscache: the current catalogs
    if is_reg(typ) {
        let now = cx.current_catalog();
        if let Some(fresh) = cx.refreshed(now.as_deref()) {
            return output(&fresh, typ, d);
        }
    }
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
        PG_LSN => {
            let v = d.word();
            format!("{:X}/{:08X}", v >> 32, v as u32)
        }
        PG_NODE_TREE | CSTRING => String::from_utf8_lossy(d.as_bytes()).into_owned(),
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
        REGPROC => regprocout(cx, d.as_oid()),
        REGPROCEDURE | REGOPER | REGOPERATOR | REGDATABASE => {
            super::regproc::output(cx, typ, d.as_oid()).unwrap()
        }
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
        // anyarray_out: the element type is in the value
        2277 => array_out(cx, types::array::elemtype(d.as_bytes()), d)?,
        _ => match cx.cat.typ(typ) {
            Some(t) if t.typtype == b'r' => super::rangefuncs::range_output(cx, typ, d)?,
            Some(t) if t.typtype == b'm' => super::rangefuncs::multirange_output(cx, typ, d)?,
            Some(t) if t.typtype == b'e' => super::rangefuncs::enum_output(cx, d)?,
            Some(t) if t.typtype == b'c' => super::record::record_out(cx, d)?,
            Some(t) if t.typelem != 0 && is_array_io(cx, t.typoutput, "array_out") => {
                array_out(cx, t.typelem, d)?
            }
            Some(t) if user_base_type(t) => {
                let r = call_internal(cx, t.typoutput, vec![Some(d.clone())], 2275)?;
                String::from_utf8_lossy(r.as_ref().map_or(&[][..], |d| d.as_bytes())).into_owned()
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
pub(crate) fn array_input(cx: &IoCx, elem: Oid, s: &str, typmod: i32) -> Result<Datum> {
    let e = elem_info(cx.cat, elem)?;
    types::array::array_in(s, &e, &mut |v| input(cx, elem, v, typmod))
}

/// `array_out`.
fn array_out(cx: &IoCx, elem: Oid, d: &Datum) -> Result<String> {
    let e = elem_info(cx.cat, elem)?;
    types::array::array_out(d.as_bytes(), &e, &mut |v| output(cx, elem, v))
}

/// `regclassin` (regproc.c).
pub(crate) fn regclassin(cx: &IoCx, s: &str) -> Result<Oid> {
    if s == "-" {
        return Ok(0);
    }
    if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) {
        return types::oidin(s);
    }
    let names = guc::split_identifier_string(s, b'.', cx.cat.encoding())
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
    let now = cx.current_catalog();
    match now
        .as_deref()
        .unwrap_or(cx.cat)
        .range_var_get_relid(cx.sp, cat, schema, rel, true)?
    {
        Some(r) => Ok(r),
        None => Err(error!(
            sqlstate::UNDEFINED_TABLE,
            "relation \"%s\" does not exist",
            names.join(".")
        )),
    }
}

/// `stringToQualifiedNameList`.
pub(crate) fn qualified_name_list(s: &str, enc: &str) -> Result<Vec<String>> {
    guc::split_identifier_string(s, b'.', enc)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| error!(sqlstate::INVALID_NAME, "invalid name syntax"))
}

/// `regconfigin` / `regdictionaryin` (regproc.c).
pub(super) fn regtsin(cx: &IoCx, typ: Oid, s: &str) -> Result<Oid> {
    if s == "-" {
        return Ok(0);
    }
    if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) {
        return types::oidin(s);
    }
    let names = qualified_name_list(s, cx.cat.encoding())?;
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
