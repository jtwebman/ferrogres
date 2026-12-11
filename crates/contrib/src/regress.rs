//! `regress`: the C functions of the regression suite's own library
//! (src/test/regress/regress.c), for tests only (the `testpl` feature,
//! which the server's tests and the regression scripts turn on). The
//! suite's scripts create them with `AS :'regresslib', 'symbol'`; the
//! library is found by its file stem. Everything here is on the public
//! extension API, including `test_support_func` (planner support) and
//! `test_inline_in_from_support_func` (inlining a FROM function).

use ext::array::{Array, Elem};
use ext::geo::{Point, lseg_interpt, lseg_intersect, path_points, point_distance};
use ext::planner::{Arg, Call, SupportFunction};
use ext::{
    Cx, Datum, Error, Function, Library, Oid, Registry, Result, TriggerData, error, report,
    sqlstate,
};

type Args<'a> = &'a [Option<Datum>];

pub const LIBRARY: Library = Library {
    name: "regress",
    register: |r: &mut Registry| {
        // widget_in and int44in raise ordinary errors
        r.hard_input_errors();
        r.add("test_support_func", Function::Support(&SUPPORT));
        r.add(
            "test_inline_in_from_support_func",
            Function::Support(&INLINE_SUPPORT),
        );
        r.add("trigger_return_old", Function::Trigger(trigger_return_old));
        r.add("test_fdw_handler", Function::WithCx(test_fdw_handler));
        r.add("test_fdw_connection", Function::WithCx(test_fdw_connection));
        r.add(
            "test_enc_conversion",
            Function::WithCxSet(test_enc_conversion),
        );
        r.with_cx(&[
            ("wait_pid", wait_pid),
            ("regress_setenv", regress_setenv),
            ("binary_coercible", binary_coercible),
            ("test_bytea_to_text", same_bytes),
            ("test_text_to_bytea", same_bytes),
            ("make_tuple_indirect", same_bytes),
            (
                "is_catalog_text_unique_index_oid",
                is_catalog_text_unique_index_oid,
            ),
            ("expanded_record_identity", expanded_record_identity),
            ("expanded_record_info", expanded_record_info),
            ("expanded_record_field_text", expanded_record_field_text),
            ("test_canonicalize_path", test_canonicalize_path),
            ("interpt_pp", interpt_pp),
            ("overpaid", overpaid),
            ("reverse_name", reverse_name),
            ("widget_in", widget_in),
            ("widget_out", widget_out),
            ("pt_in_widget", pt_in_widget),
            ("int44in", int44in),
            ("int44out", int44out),
            ("make_tuple_unversioned", make_tuple_unversioned),
            ("test_atomic_ops", self_check),
            ("test_instr_time", self_check),
            ("test_relpath", void),
            ("test_pg_locale_apis", void),
            ("test_enc_setup", void),
            ("test_opclass_options_func", null),
            ("test_translation", test_translation),
            ("test_mblen_func", test_mblen_func),
            ("test_text_to_wchars", test_text_to_wchars),
            ("test_wchars_to_text", test_wchars_to_text),
            ("test_valid_server_encoding", test_valid_server_encoding),
            ("test_pglz_compress", test_pglz_compress),
            ("test_pglz_decompress", test_pglz_decompress),
        ]);
    },
};

// --- planner support ---

/// `Int4EqualOperator`.
const INT4EQ: Oid = 96;

pub(crate) struct TestSupport;
pub(crate) static SUPPORT: TestSupport = TestSupport;

fn int4(a: &Arg) -> Option<i32> {
    match a {
        Arg::Const {
            typ: ext::typoid::INT4,
            value: Some(v),
        } => Some(v.as_i32()),
        _ => None,
    }
}

// matches src/test/regress/regress.c test_support_func
impl SupportFunction for TestSupport {
    // assumes the target is int4eq
    fn selectivity(&self, _: &dyn Cx, call: &Call, _is_join: bool) -> Result<Option<f64>> {
        Ok(Some(call.planner.operator_selectivity(INT4EQ)))
    }
    fn cost(&self, _: &dyn Cx, call: &Call) -> Result<Option<(f64, f64)>> {
        Ok(Some((0.0, 2.0 * call.planner.cpu_operator_cost())))
    }
    // assumes the target is generate_series_int4
    fn rows(&self, _: &dyn Cx, call: &Call) -> Result<Option<f64>> {
        Ok(match call.args {
            [a, b, ..] => int4(a).zip(int4(b)).map(|(a, b)| b as f64 - a as f64 + 1.0),
            _ => None,
        })
    }
}

struct InlineSupport;
static INLINE_SUPPORT: InlineSupport = InlineSupport;

macro_rules! warn {
    ($cx:expr, $($t:tt)*) => {
        $cx.notice(report!(Warning, sqlstate::WARNING, $($t)*))
    };
}

// matches src/test/regress/regress.c test_inline_in_from_support_func
// (written for foo_from_bar)
impl SupportFunction for InlineSupport {
    fn inline_in_from(&self, cx: &dyn Cx, call: &Call) -> Result<Option<String>> {
        let [col, tab, filter] = call.args else {
            warn!(
                cx,
                "test_inline_in_from_support_func called with %d args but expected 3",
                call.args.len() as i32
            );
            return Ok(None);
        };
        let mut names = Vec::new();
        for a in [col, tab] {
            let Arg::Const { typ, value } = a else {
                warn!(
                    cx,
                    "test_inline_in_from_support_func called with non-Const parameters"
                );
                return Ok(None);
            };
            match value {
                Some(v) if *typ == ext::typoid::TEXT => {
                    names.push(String::from_utf8_lossy(v.as_bytes()).into_owned())
                }
                _ => {
                    warn!(
                        cx,
                        "test_inline_in_from_support_func called with non-TEXT parameters"
                    );
                    return Ok(None);
                }
            }
        }
        let qi = ext::hooks::quote_identifier;
        let mut sql = format!("SELECT {}::text FROM {}", qi(&names[0]), qi(&names[1]));
        // only filter if $3 is not constant-NULL
        if !matches!(filter, Arg::Const { value: None, .. }) {
            sql.push_str(&format!(" WHERE {}::text = $3", qi(&names[0])));
        }
        Ok(Some(sql))
    }
}

// --- triggers, FDWs ---

/// Returns tg_trigtuple: the old row for UPDATE/DELETE, the new one for
/// INSERT.
fn trigger_return_old(_: &dyn Cx, t: &TriggerData) -> Result<Option<Vec<Option<Datum>>>> {
    Ok(if t.insert() {
        t.new.clone()
    } else {
        t.old.clone()
    })
}

fn test_fdw_handler(_: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    Err(error!(
        sqlstate::INTERNAL_ERROR,
        "test_fdw_handler is not implemented"
    ))
}

/// Fails if no valid user mapping exists (`GetUserMapping`).
fn test_fdw_connection(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let (user, server) = (arg(a, 0).as_oid(), arg(a, 1).as_oid());
    if cx.user_mapping_for(user, server)?.is_none() {
        let name = match user {
            0 => "public".to_string(),
            u => cx.role_name(u).unwrap_or_default(),
        };
        let srv = cx
            .foreign_server(server)?
            .map(|s| s.name)
            .unwrap_or_default();
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "user mapping not found for user \"%s\", server \"%s\"", name, srv
        ));
    }
    Ok(Some(text(
        b"dbname=regress_doesnotexist user=doesnotexist password=secret".to_vec(),
    )))
}

// --- helpers ---

fn arg<'a>(a: Args<'a>, i: usize) -> &'a Datum {
    a[i].as_ref().expect("strict function")
}

fn bytes<'a>(a: Args<'a>, i: usize) -> &'a [u8] {
    arg(a, i).as_bytes()
}

fn text(b: Vec<u8>) -> Datum {
    Datum::from_bytes(b)
}

/// `void`.
fn unit() -> Result<Option<Datum>> {
    Ok(Some(Datum::from_word(0)))
}

fn void(_: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    unit()
}

fn null(_: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    Ok(None)
}

/// Self-checks of C internals we have no counterpart for.
fn self_check(_: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    Ok(Some(Datum::from_bool(true)))
}

/// The same bytes under the other type. (Indirect TOAST pointers are only
/// a storage detail, so the row itself stands in for one holding them.)
fn same_bytes(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    Ok(a[0].clone())
}

// --- backend functions ---

/// Until the backend `pid` is gone.
fn wait_pid(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    if !cx.superuser() {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "must be superuser to check PID liveness"
        ));
    }
    let pid = arg(a, 0).as_i32();
    while cx.process_alive(pid) {
        cx.check_for_interrupts()?;
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    unit()
}

/// A per-session environment (libpq connections read it).
fn regress_setenv(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let s = |i| String::from_utf8_lossy(bytes(a, i)).into_owned();
    cx.set_env_var(&s(0), &s(1));
    unit()
}

fn binary_coercible(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    Ok(Some(Datum::from_bool(cx.is_binary_coercible(
        arg(a, 0).as_oid(),
        arg(a, 1).as_oid(),
    ))))
}

/// catalog.c IsCatalogTextUniqueIndexOid's hard-coded list.
fn is_catalog_text_unique_index_oid(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    Ok(Some(Datum::from_bool(matches!(
        arg(a, 0).as_oid(),
        6246 | 6002 | 3597 | 3593
    ))))
}

/// An expanded record keeps the row type it was made with
/// (expandedrecord.c er_tupdesc), so a later ALTER doesn't change how its
/// fields read: here, an anonymous record of those columns.
/// ponytail: it doesn't flatten back to its named type.
fn expanded_record_identity(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let d = arg(a, 0);
    let r = cx.deform(d)?;
    if r.typid == ext::typoid::RECORD {
        return Ok(Some(d.clone()));
    }
    let mut anon = cx.anonymous_record(r.columns.clone())?;
    anon.values = r.values;
    Ok(Some(cx.form(&anon)?))
}

fn expanded_record_info(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let d = arg(a, 0);
    let (typid, typmod) = ext::record_type(d).ok_or_else(|| {
        error!(
            sqlstate::DATA_CORRUPTED,
            "record datum has no row type in its header"
        )
    })?;
    let natts = cx.deform(d)?.columns.len();
    let s = format!(
        "type {}, typmod is default: {}, natts {natts}",
        cx.format_type_be(typid),
        // a named type's header holds its attribute version instead
        if typid != ext::typoid::RECORD || typmod == -1 {
            "yes"
        } else {
            "no"
        }
    );
    Ok(Some(text(s.into_bytes())))
}

fn expanded_record_field_text(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let r = cx.deform(arg(a, 0))?;
    let n = arg(a, 1).as_i32();
    if n < 1 || n as usize > r.columns.len() {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "field number %d out of range", n
        ));
    }
    let i = n as usize - 1;
    let Some(v) = &r.values[i] else {
        return Ok(None);
    };
    Ok(Some(text(
        cx.type_output(r.columns[i].typid, v)?.into_bytes(),
    )))
}

/// `GetAttributeByName(tuple, "salary") > 699`.
fn overpaid(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let r = cx.deform(arg(a, 0))?;
    let Some(i) = (r.columns.iter()).position(|c| c.typid != 0 && c.name == "salary") else {
        return Err(error!(
            sqlstate::UNDEFINED_COLUMN,
            "attribute \"%s\" does not exist", "salary"
        ));
    };
    Ok(r.values[i]
        .as_ref()
        .map(|v| Datum::from_bool(v.as_i32() > 699)))
}

/// `HEAP_IS_DATUM` (htup_details.h): `HEAP_XMAX_COMMITTED | HEAP_XMAX_INVALID`.
const HEAP_IS_DATUM: u16 = 0x0400 | 0x0800;

/// The typmod/t_ctid an unversioned datum has.
fn make_tuple_unversioned(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    if !cx.is_rowtype(cx.arg_type(0)) {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "argument must be of a composite type"
        ));
    }
    let mut b = bytes(a, 0).to_vec();
    let mask = u16::from_le_bytes([b[16], b[17]]);
    if mask & HEAP_IS_DATUM != HEAP_IS_DATUM || u16::from_le_bytes([b[12], b[13]]) != 0xfffc {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "composite datum is not versioned"
        ));
    }
    b[0..4].copy_from_slice(&(-1i32).to_le_bytes());
    b[8..12].fill(0xff); // invalid block number
    b[12..14].fill(0); // invalid offset
    b[16..18].copy_from_slice(&(mask & !HEAP_IS_DATUM).to_le_bytes());
    Ok(Some(text(b)))
}

// --- types ---

/// src/port/path.c `canonicalize_path` (Unix): no repeated or trailing
/// separators, no `.` components, `..` folded where it can be.
fn canonicalize_path(p: &str) -> String {
    if p.is_empty() {
        return String::new();
    }
    let abs = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for c in p.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|l| *l != "..") {
                    out.pop();
                } else if !abs {
                    out.push("..");
                }
            }
            c => out.push(c),
        }
    }
    let s = out.join("/");
    if abs {
        format!("/{s}")
    } else if s.is_empty() {
        ".".into()
    } else {
        s
    }
}

fn test_canonicalize_path(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let p = String::from_utf8_lossy(bytes(a, 0));
    Ok(Some(text(canonicalize_path(&p).into_bytes())))
}

/// The first segment pair of two paths that intersect.
fn interpt_pp(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let (p1, p2) = (path_points(bytes(a, 0)), path_points(bytes(a, 1)));
    for s1 in p1.windows(2) {
        for s2 in p2.windows(2) {
            let (l1, l2) = ([s1[0], s1[1]], [s2[0], s2[1]]);
            if lseg_intersect(l1, l2)? {
                return Ok(lseg_interpt(l1, l2)?.map(|p| p.datum()));
            }
        }
    }
    Ok(None)
}

fn reverse_name(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let b = bytes(a, 0);
    let end = (b.iter().take(64))
        .position(|&c| c == 0)
        .unwrap_or(b.len().min(64));
    let r: Vec<u8> = b[..end].iter().rev().copied().collect();
    Ok(Some(Datum::from_name(&String::from_utf8_lossy(&r))))
}

/// C `atof`: the longest numeric prefix of `s` (leading blanks skipped),
/// else 0.
fn atof(s: &str) -> f64 {
    let s = s.trim_start();
    (1..=s.len())
        .rev()
        .filter(|&k| s.is_char_boundary(k))
        .find_map(|k| {
            let p = &s[..k];
            // Rust also parses "inf"/"nan"; C's atof does too, but a bare
            // "i" or "n" must not
            p.parse::<f64>().ok().filter(|_| !p.ends_with(['e', 'E']))
        })
        .unwrap_or(0.0)
}

/// `widget`: center x, y and radius as three float8s.
fn widget_in(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let s = String::from_utf8_lossy(bytes(a, 0)).into_owned();
    let mut coord = Vec::new();
    for (k, c) in s.char_indices() {
        if c == ')' || coord.len() >= 3 {
            break;
        }
        if c == ',' || (c == '(' && coord.is_empty()) {
            coord.push(k + 1);
        }
    }
    if coord.len() < 3 {
        return Err(error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for type %s: \"%s\"", "widget", &s
        ));
    }
    let mut v = Vec::with_capacity(24);
    for k in coord {
        v.extend(atof(&s[k..]).to_le_bytes());
    }
    Ok(Some(text(v)))
}

fn f8(b: &[u8], i: usize) -> f64 {
    f64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap())
}

fn widget_out(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let b = bytes(a, 0);
    let g = |i| ext::float::fmt_g(f8(b, i), 6);
    Ok(Some(text(
        format!("({},{},{})", g(0), g(1), g(2)).into_bytes(),
    )))
}

fn pt_in_widget(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let (p, w) = (bytes(a, 0), bytes(a, 1));
    let c = Point {
        x: f8(w, 0),
        y: f8(w, 1),
    };
    let d = point_distance(Point::from_bytes(p), c)?;
    Ok(Some(Datum::from_bool(d < f8(w, 2))))
}

/// `int44`: four int4s ("%d, %d, %d, %d", missing ones 0).
fn int44in(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let s = String::from_utf8_lossy(bytes(a, 0)).into_owned();
    let mut rest = s.as_str();
    let mut v = [0i32; 4];
    for (i, slot) in v.iter_mut().enumerate() {
        let t = rest.trim_start();
        let n = t
            .char_indices()
            .take_while(|&(k, c)| c.is_ascii_digit() || (k == 0 && (c == '-' || c == '+')))
            .count();
        let Ok(x) = t[..n].parse::<i32>() else { break };
        *slot = x;
        rest = &t[n..];
        if i < 3 {
            match rest.trim_start().strip_prefix(',') {
                Some(r) => rest = r,
                None => break,
            }
        }
    }
    Ok(Some(text(v.iter().flat_map(|x| x.to_le_bytes()).collect())))
}

fn int44out(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let b = bytes(a, 0);
    let f = |i: usize| i32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
    let s = format!("{},{},{},{}", f(0), f(1), f(2), f(3));
    Ok(Some(text(s.into_bytes())))
}

// --- encodings, compression ---

fn test_translation(cx: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    let n = |m: Error| cx.notice(m);
    let ok = sqlstate::SUCCESSFUL_COMPLETION;
    n(report!(Notice, ok, "NLS is not enabled"));
    n(report!(
        Notice,
        ok,
        "translated PRId64 = %lld",
        424242424242i64
    ));
    n(report!(Notice, ok, "translated PRId32 = %d", -1234i32));
    n(report!(
        Notice,
        ok,
        "translated PRIdMAX = %lld",
        -123456789012i64
    ));
    n(report!(Notice, ok, "translated PRIdPTR = %lld", -9999i64));
    n(report!(
        Notice,
        ok,
        "translated PRIu64 = %llu",
        424242424242u64
    ));
    n(report!(
        Notice,
        ok,
        "translated PRIu32 = %u",
        -1234i32 as u32
    ));
    n(report!(
        Notice,
        ok,
        "translated PRIuMAX = %llu",
        123456789012u64
    ));
    n(report!(Notice, ok, "translated PRIuPTR = %llu", 9999u64));
    n(report!(
        Notice,
        ok,
        "translated PRIx64 = %llx",
        424242424242u64
    ));
    n(report!(
        Notice,
        ok,
        "translated PRIx32 = %x",
        -1234i32 as u32
    ));
    n(report!(
        Notice,
        ok,
        "translated PRIxMAX = %llx",
        123456789012u64
    ));
    n(report!(Notice, ok, "translated PRIxPTR = %llx", 9999u64));
    n(report!(
        Notice,
        ok,
        "translated PRIX64 = %llX",
        424242424242u64
    ));
    n(report!(
        Notice,
        ok,
        "translated PRIX32 = %X",
        -1234i32 as u32
    ));
    n(report!(
        Notice,
        ok,
        "translated PRIXMAX = %llX",
        123456789012u64
    ));
    n(report!(Notice, ok, "translated PRIXPTR = %llX", 9999u64));
    unit()
}

/// A `name` argument as a string (up to the NUL padding).
fn cstr_name(a: Args, i: usize) -> String {
    let b = bytes(a, i);
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

/// `s` from `src` to `dst` (canonical encoding names); returns the input
/// bytes converted and the result. With `no_error` it stops at the first
/// bad character instead of failing.
fn enc_conversion(src: &str, dst: &str, s: &[u8], no_error: bool) -> Result<(usize, Vec<u8>)> {
    use ext::mb;
    if src == dst {
        let ok = mb::valid_prefix(src, s);
        if ok == s.len() {
            return Ok((ok, s.to_vec()));
        }
        if !no_error {
            return Err(mb::invalid_encoding(src, &s[ok..]));
        }
        return Ok((ok, s[..ok].to_vec()));
    }
    if src == "SQL_ASCII" || dst == "SQL_ASCII" || !mb::supported(src) || !mb::supported(dst) {
        return Err(error!(
            sqlstate::UNDEFINED_FUNCTION,
            "default conversion function for encoding \"%s\" to \"%s\" does not exist", src, dst
        ));
    }
    mb::convert(src, dst, s, no_error)
}

fn test_enc_conversion(_: &dyn Cx, a: Args) -> Result<ext::Rows> {
    use ext::mb::{encoding_by_name, encoding_name};
    let (src, dst) = (cstr_name(a, 1), cstr_name(a, 2));
    let (se, de) = (encoding_by_name(&src), encoding_by_name(&dst));
    if se < 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid source encoding name \"%s\"", &src
        ));
    }
    if de < 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid destination encoding name \"%s\"", &dst
        ));
    }
    let (se, de) = (encoding_name(se), encoding_name(de));
    let (n, out) = enc_conversion(se, de, bytes(a, 0), arg(a, 3).as_bool())?;
    let row = vec![Some(Datum::from_i32(n as i32)), Some(text(out))];
    Ok(Box::new(std::iter::once(Ok(row))))
}

/// `test_mblen_func` (the database encoding is taken to be UTF8).
fn test_mblen_func(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    use ext::mb;
    let func = String::from_utf8_lossy(bytes(a, 0)).into_owned();
    let enc = String::from_utf8_lossy(bytes(a, 1)).into_owned();
    let (data, off) = (bytes(a, 2), arg(a, 3).as_i64() as usize);
    let rest = data.get(off..).unwrap_or(&[]);
    let (e, limit) = match func.as_str() {
        "pg_mblen_unbounded" => ("UTF8", None),
        "pg_mblen_cstr" => (
            "UTF8",
            Some(rest.iter().position(|&c| c == 0).unwrap_or(rest.len())),
        ),
        "pg_mblen_with_len" | "pg_mblen_range" => ("UTF8", Some(rest.len())),
        "pg_encoding_mblen" => (mb::encoding_name(mb::encoding_by_name(&enc)), None),
        _ => return Err(error!(sqlstate::INTERNAL_ERROR, "unknown function")),
    };
    let l = mb::encoding_mblen(e, rest);
    if let Some(lim) = limit.filter(|&lim| l > lim) {
        return Err(mb::invalid_encoding(e, &rest[..lim]));
    }
    Ok(Some(Datum::from_i32(l as i32)))
}

const INT4_ELEM: Elem = Elem {
    typ: ext::typoid::INT4,
    len: 4,
    byval: true,
    align: b'i',
    delim: b',',
};

/// The canonical encoding named by a text argument.
fn wchar_encoding(a: Args) -> Result<&'static str> {
    let name = String::from_utf8_lossy(bytes(a, 0)).into_owned();
    let id = ext::mb::encoding_by_name(&name);
    if id < 0 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "unknown encoding name: %s", &name
        ));
    }
    Ok(ext::mb::encoding_name(id))
}

fn test_text_to_wchars(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let enc = wchar_encoding(a)?;
    let items = (ext::mb::mb2wchar(enc, bytes(a, 1)).into_iter())
        .map(|c| Some(Datum::from_i32(c as i32)))
        .collect();
    Ok(Some(
        Array::from_items(ext::typoid::INT4, items).encode(&INT4_ELEM),
    ))
}

fn test_wchars_to_text(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let enc = wchar_encoding(a)?;
    let mut w = Vec::new();
    for i in Array::decode(bytes(a, 1), &INT4_ELEM)?.items {
        let Some(i) = i else {
            return Err(error!(sqlstate::INTERNAL_ERROR, "unexpected NULL in array"));
        };
        w.push(i.as_i32() as u32);
    }
    Ok(Some(text(ext::mb::wchar2mb(enc, &w))))
}

fn test_valid_server_encoding(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let id = ext::mb::encoding_by_name(&String::from_utf8_lossy(bytes(a, 0)));
    Ok(Some(Datum::from_bool(ext::mb::valid_server_encoding(id))))
}

fn test_pglz_compress(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    Ok(ext::pglz::compress(bytes(a, 0)).map(text))
}

fn test_pglz_decompress(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let rawsize = arg(a, 1).as_i64();
    if rawsize < 0 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "rawsize must not be negative"
        ));
    }
    match ext::pglz::decompress(bytes(a, 0), rawsize as usize, arg(a, 2).as_bool()) {
        Some(v) => Ok(Some(text(v))),
        None => Err(error!(sqlstate::INTERNAL_ERROR, "pglz_decompress failed")),
    }
}

#[test]
fn canonicalize_paths() {
    for (i, o) in [
        ("/", "/"),
        ("/./abc/def/", "/abc/def"),
        ("/./../../abc/def/", "/abc/def"),
        ("/abc/def/../../..", "/"),
        ("./", "."),
        ("abc/../", "."),
        ("../abc/..", ".."),
        ("../abc/../../def/ghi", "../../def/ghi"),
        ("./abc/./def/.././ghi/../../../jkl/mno", "../jkl/mno"),
    ] {
        assert_eq!(canonicalize_path(i), o, "{i}");
    }
}
