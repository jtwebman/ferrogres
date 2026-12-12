//! Assorted SQL-callable server functions: session and build information
//! (mbutils.c `pg_client_encoding`, postgres.c `current_query`, jit.c,
//! misc.c `pg_get_keywords`, rmgr.c, dfmgr.c, dsm_registry.c), the WAL
//! summary views (walsummaryfuncs.c), `pg_log_standby_snapshot`,
//! `mxid_age`, `oidvectortypes`, `to_ascii`, `length(bytea, name)`.

use super::funcs::{FnCx, Native, Rows};
use errors::{Result, error, sqlstate};
use parser::KeywordCategory;
use types::Datum;

fn text(s: &str) -> Option<Datum> {
    Some(Datum::from_bytes(s.as_bytes().to_vec()))
}

fn name_arg(d: &Option<Datum>) -> String {
    let b = d.as_ref().unwrap().as_bytes();
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

/// `pg_get_keywords` (misc.c).
fn get_keywords(_: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    Ok(Box::new(parser::all_keywords().map(|(word, cat, bare)| {
        let (code, desc) = match cat {
            KeywordCategory::Unreserved => (b'U', "unreserved"),
            KeywordCategory::ColName => (b'C', "unreserved (cannot be function or type name)"),
            KeywordCategory::TypeFuncName => (b'T', "reserved (can be function or type name)"),
            KeywordCategory::Reserved => (b'R', "reserved"),
        };
        Ok(vec![
            text(word),
            Some(Datum::from_char(code)),
            Some(Datum::from_bool(bare)),
            text(desc),
            text(if bare {
                "can be bare label"
            } else {
                "requires AS"
            }),
        ])
    })))
}

/// `pg_get_wal_resource_managers` (rmgr.c): the built-in ones; there are no
/// custom resource managers.
fn wal_resource_managers(_: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    Ok(Box::new(storage::xlog::RMGR_NAMES.iter().enumerate().map(
        |(i, n)| {
            Ok(vec![
                Some(Datum::from_i32(i as i32)),
                text(n),
                Some(Datum::from_bool(true)),
            ])
        },
    )))
}

/// `pg_available_wal_summaries` (walsummaryfuncs.c): the files in
/// `pg_wal/summaries`. Nothing writes them (no WAL summarizer), so normally none.
fn available_wal_summaries(cx: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    let root = cx.env()?.xact.cluster().smgr.root().to_path_buf();
    let mut rows = Vec::new();
    for e in std::fs::read_dir(root.join("pg_wal/summaries"))
        .into_iter()
        .flatten()
        .flatten()
    {
        // IsWalSummaryFilename: 40 hex digits and ".summary"
        let n = e.file_name().to_string_lossy().into_owned();
        let Some(h) = n.strip_suffix(".summary") else {
            continue;
        };
        if h.len() != 40 || !h.bytes().all(|c| matches!(c, b'0'..=b'9' | b'A'..=b'F')) {
            continue;
        }
        let x = |r: std::ops::Range<usize>| u64::from_str_radix(&h[r], 16).unwrap();
        let lsn = |o: usize| (x(o..o + 8) << 32) | x(o + 8..o + 16);
        rows.push(vec![
            Some(Datum::from_i64(x(0..8) as i64)),
            Some(Datum::from_i64(lsn(8) as i64)),
            Some(Datum::from_i64(lsn(24) as i64)),
        ]);
    }
    Ok(Box::new(rows.into_iter().map(Ok)))
}

/// `pg_wal_summary_contents`: opens the file as stock does.
// ponytail: summary files are never written here, so reading one is only
// ever the open error; a present (foreign) file is refused.
fn wal_summary_contents(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let tli = a[0].as_ref().unwrap().as_i64();
    if !(1..=i32::MAX as i64).contains(&tli) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid timeline %lld", tli
        ));
    }
    let (s, e) = (
        a[1].as_ref().unwrap().as_i64() as u64,
        a[2].as_ref().unwrap().as_i64() as u64,
    );
    let path = format!(
        "pg_wal/summaries/{:08X}{:08X}{:08X}{:08X}{:08X}.summary",
        tli,
        s >> 32,
        s & 0xFFFF_FFFF,
        e >> 32,
        e & 0xFFFF_FFFF
    );
    let root = cx.env()?.xact.cluster().smgr.root().to_path_buf();
    if let Err(err) = std::fs::File::open(root.join(&path)) {
        return Err(error!(
            crate::copy::file_code(&err),
            "could not open file \"%s\": %m",
            path.as_str(),
            crate::copy::strerror(&err)
        ));
    }
    Err(error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "reading WAL summary files is not supported"
    ))
}

/// `pg_log_standby_snapshot` (xlogfuncs.c).
fn log_standby_snapshot(cx: &FnCx, _: &[Option<Datum>]) -> Result<Option<Datum>> {
    let env = cx.env()?;
    let c = env.xact.cluster();
    if c.in_recovery() {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "recovery is in progress"
        )
        .hint(
            "%s cannot be executed during recovery.",
            vec!["pg_log_standby_snapshot()".into()],
        ));
    }
    if env
        .guc
        .guc()
        .show_opt("wal_level")
        .is_some_and(|v| v == "minimal")
    {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "pg_log_standby_snapshot() can only be used if \"wal_level\" >= \"replica\""
        ));
    }
    let (_, end, _) = c.log_standby_snapshot()?;
    Ok(Some(Datum::from_i64(end as i64)))
}

/// `oidvectortypes` (format_type.c).
fn oidvectortypes(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let ops = types::array::elem_ops(types::typoid::OID).unwrap();
    let v = types::array::Array::decode(a[0].as_ref().unwrap().as_bytes(), &ops.elem)?;
    let names: Vec<String> = v
        .items
        .iter()
        .flatten()
        .map(|d| match d.as_oid() {
            0 => "-".to_string(), // FORMAT_TYPE_ALLOW_INVALID
            o => crate::analyze::format_type_be(cx.io.cat, cx.io.sp, o),
        })
        .collect();
    Ok(Some(Datum::from_bytes(names.join(", ").into_bytes())))
}

/// `pg_to_ascii` (ascii.c).
fn to_ascii(cx: &FnCx, data: &Datum, enc: i32) -> Result<Option<Datum>> {
    let (table, range): (&[u8], u8) = match enc {
        8 => (
            b"  cL Y  \"Ca  -R     'u .,      ?AAAAAAACEEEEIIII NOOOOOxOUUUUYTBaaaaaaaceeeeiiii nooooo/ouuuuyty",
            160,
        ),
        9 => (
            b" A L LS \"SSTZ-ZZ a,l'ls ,sstz\"zzRAAAALCCCEEEEIIDDNNOOOOxRUUUUYTBraaaalccceeeeiiddnnoooo/ruuuuyt.",
            160,
        ),
        16 => (
            b"  cL YS sCa  -R     Zu .z   EeY?AAAAAAACEEEEIIII NOOOOOxOUUUUYTBaaaaaaaceeeeiiii nooooo/ouuuuyty",
            160,
        ),
        29 => (
            b"  ' \"    %S<STZZ `'\"\".--  s>stzz   L A  \"CS  -RZ  ,l'u .,as L\"lzRAAAALCCCEEEEIIDDNNOOOOxRUUUUYTBraaaalccceeeeiiddnnoooo/ruuuuyt ",
            128,
        ),
        _ => {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "encoding conversion from %s to ASCII not supported",
                types::mb::encoding_name(enc)
            ));
        }
    };
    // the text is held as UTF8 in memory; the table is over the stored bytes
    let raw = types::mb::to_server(cx.io.cat.encoding(), data.as_bytes())?;
    let out: Vec<u8> = raw
        .iter()
        .map(|&x| match x {
            0..=127 => x,
            _ if x < range => b' ',
            _ => table[(x - range) as usize],
        })
        .collect();
    Ok(Some(Datum::from_bytes(out)))
}

/// `length_in_encoding` (mbutils.c).
fn length_in_encoding(_: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let n = name_arg(&a[1]);
    let enc = types::mb::encoding_by_name(&n);
    if enc < 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid encoding name \"%s\"",
            n.as_str()
        ));
    }
    let e = types::mb::encoding_name(enc);
    let s = a[0].as_ref().unwrap().as_bytes();
    types::mb::verify(e, s)?;
    let (mut p, mut chars) = (0, 0);
    while p < s.len() {
        p += types::mb::encoding_mblen(e, &s[p..]).max(1);
        chars += 1;
    }
    Ok(Some(Datum::from_i32(chars)))
}

/// `ArrayGetIntegerTypmods` (arrayutils.c): the integers of a `cstring[]`.
fn typmods(a: &[Option<Datum>]) -> Result<Vec<i32>> {
    let d = a[0].as_ref().unwrap();
    let b = d.as_bytes();
    if types::array::elemtype(b) != 2275 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "typmod array must be type cstring[]"
        ));
    }
    let elem = types::array::Elem {
        typ: 2275,
        len: -2,
        byval: false,
        align: b'c',
        delim: b',',
    };
    let arr = types::array::Array::decode(b, &elem)?;
    if arr.dims.len() != 1 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "typmod array must be one-dimensional"
        ));
    }
    arr.items
        .iter()
        .map(|i| match i {
            None => Err(error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "typmod array must not contain nulls"
            )),
            Some(d) => types::int4in(String::from_utf8_lossy(d.as_bytes()).trim_end_matches('\0')),
        })
        .collect()
}

fn typmod_out(f: fn(i32) -> String, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    Ok(Some(Datum::from_bytes(
        f(a[0].as_ref().unwrap().as_i32()).into_bytes(),
    )))
}

fn ts_typmodin(tz: bool, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (m, _warn) = types::datetime::timestamp::anytimestamp_typmodin(tz, &typmods(a)?)?;
    Ok(Some(Datum::from_i32(m)))
}

fn time_typmodin(tz: bool, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let m = typmods(a)?;
    let &[p] = m.as_slice() else {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid type modifier"
        ));
    };
    let (m, _warn) = types::datetime::date::anytime_typmod_check(tz, p)?;
    Ok(Some(Datum::from_i32(m)))
}

/// A type's output function called by name (`int4send(1)`): `typsend` of the argument's type.
pub fn io_send(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let typ = cx.argtypes[0];
    // voidsend sends nothing
    if typ == 2278 {
        return Ok(Some(Datum::from_bytes(Vec::new())));
    }
    // int2vector and oidvector send like arrays of their element type
    if let Some(elem) = match typ {
        22 => Some(21),
        30 => Some(26),
        _ => None,
    } {
        let e = super::typeio::elem_info(cx.io.cat, elem)?;
        let d = a[0].as_ref().unwrap();
        let b = types::array::array_send(d.as_bytes(), &e, &mut |v| {
            crate::copy::bin_send(cx.io, elem, v)
        })?;
        return Ok(Some(Datum::from_bytes(b)));
    }
    crate::copy::bin_send(cx.io, typ, a[0].as_ref().unwrap()).map(|b| Some(Datum::from_bytes(b)))
}

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::*;
    Some(match prosrc {
        "pg_client_encoding" => Scalar(|cx, _| {
            let e = cx.env()?.guc.guc().str("client_encoding").to_string();
            Ok(Some(Datum::from_bytes(types::name_padded(&e))))
        }),
        "current_query" => Scalar(|cx, _| {
            let q = cx.env()?.session.debug_query_string.borrow().clone();
            Ok((!q.is_empty()).then(|| Datum::from_bytes(q.as_bytes().to_vec())))
        }),
        // no JIT provider; stock built without LLVM says the same
        "pg_jit_available" => Scalar(|_, _| Ok(Some(Datum::from_bool(false)))),
        // the ICU of the collation version (153.144) that initdb records
        "icu_unicode_version" => Scalar(|_, _| Ok(text("18.0"))),
        "pg_get_keywords" => Set(get_keywords),
        "pg_get_wal_resource_managers" => Set(wal_resource_managers),
        // dfmgr.c: no loadable modules (extensions are built in)
        "pg_get_loaded_modules" => Set(|_, _| Ok(Box::new(std::iter::empty()))),
        // dsm_registry.c: nothing registers DSM segments
        "pg_get_dsm_registry_allocations" => Set(|_, _| Ok(Box::new(std::iter::empty()))),
        "pg_available_wal_summaries" => Set(available_wal_summaries),
        "pg_wal_summary_contents" => Set(wal_summary_contents),
        // walsummarizer.c GetWalSummarizerState: no summarizer
        "pg_get_wal_summarizer_state" => Set(|_, _| {
            Ok(Box::new(std::iter::once(Ok(vec![
                Some(Datum::from_i64(0)),
                Some(Datum::from_i64(0)),
                Some(Datum::from_i64(0)),
                None,
            ]))))
        }),
        "pg_log_standby_snapshot" => Scalar(log_standby_snapshot),
        // xid.c mxid_age
        "mxid_age" => Scalar(|cx, a| {
            let x = a[0].as_ref().unwrap().as_oid();
            if x == 0 {
                return Ok(Some(Datum::from_i32(i32::MAX)));
            }
            let now = cx.env()?.xact.cluster().multixact_counters().next;
            Ok(Some(Datum::from_i32(now.wrapping_sub(x) as i32)))
        }),
        "oidvectortypes" => Scalar(oidvectortypes),
        "to_ascii_default" => Scalar(|cx, a| {
            let enc = types::mb::encoding_by_name(cx.io.cat.encoding());
            to_ascii(cx, a[0].as_ref().unwrap(), enc)
        }),
        "to_ascii_enc" => Scalar(|cx, a| {
            let enc = a[1].as_ref().unwrap().as_i32();
            if !(0..42).contains(&enc) {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "%d is not a valid encoding code", enc
                ));
            }
            to_ascii(cx, a[0].as_ref().unwrap(), enc)
        }),
        "to_ascii_encname" => Scalar(|cx, a| {
            let n = name_arg(&a[1]);
            let enc = types::mb::encoding_by_name(&n);
            if enc < 0 {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "%s is not a valid encoding name",
                    n.as_str()
                ));
            }
            to_ascii(cx, a[0].as_ref().unwrap(), enc)
        }),
        // varchar.c, varbit.c, date.c, timestamp.c, numeric.c typmod functions
        "bpchartypmodin" => {
            Scalar(|_, a| Ok(Some(Datum::from_i32(types::bpchartypmodin(&typmods(a)?)?))))
        }
        "varchartypmodin" => {
            Scalar(|_, a| Ok(Some(Datum::from_i32(types::varchartypmodin(&typmods(a)?)?))))
        }
        "bittypmodin" => Scalar(|_, a| {
            Ok(Some(Datum::from_i32(types::varbit::anybit_typmodin(
                &typmods(a)?,
                "bit",
            )?)))
        }),
        "varbittypmodin" => Scalar(|_, a| {
            Ok(Some(Datum::from_i32(types::varbit::anybit_typmodin(
                &typmods(a)?,
                "varbit",
            )?)))
        }),
        "numerictypmodin" => {
            Scalar(|_, a| Ok(Some(Datum::from_i32(types::numerictypmodin(&typmods(a)?)?))))
        }
        "intervaltypmodin" => Scalar(|_, a| {
            Ok(Some(Datum::from_i32(
                types::datetime::timestamp::intervaltypmodin(&typmods(a)?)?,
            )))
        }),
        "timestamptypmodin" => Scalar(|_, a| ts_typmodin(false, a)),
        "timestamptztypmodin" => Scalar(|_, a| ts_typmodin(true, a)),
        "timetypmodin" => Scalar(|_, a| time_typmodin(false, a)),
        "timetztypmodin" => Scalar(|_, a| time_typmodin(true, a)),
        "timestamptypmodout" => Scalar(|_, a| {
            typmod_out(
                |m| types::datetime::timestamp::anytimestamp_typmodout(false, m),
                a,
            )
        }),
        "timestamptztypmodout" => Scalar(|_, a| {
            typmod_out(
                |m| types::datetime::timestamp::anytimestamp_typmodout(true, m),
                a,
            )
        }),
        "timetypmodout" => {
            Scalar(|_, a| typmod_out(|m| types::datetime::date::anytime_typmodout(false, m), a))
        }
        "timetztypmodout" => {
            Scalar(|_, a| typmod_out(|m| types::datetime::date::anytime_typmodout(true, m), a))
        }
        "bpchartypmodout" | "varchartypmodout" => {
            Scalar(|_, a| typmod_out(types::anychar_typmodout, a))
        }
        "bittypmodout" | "varbittypmodout" => Scalar(|_, a| typmod_out(|m| format!("({m})"), a)),
        "numerictypmodout" => Scalar(|_, a| typmod_out(types::numerictypmodout, a)),
        "intervaltypmodout" => Scalar(|_, a| {
            let t = types::datetime::timestamp::intervaltypmodout_checked(
                a[0].as_ref().unwrap().as_i32(),
            )?;
            Ok(Some(Datum::from_bytes(t.into_bytes())))
        }),
        "length_in_encoding" => Scalar(length_in_encoding),
        // varlena.c btvarstrequalimage: deduplication needs a deterministic collation
        "btvarstrequalimage" => Scalar(|cx, _| {
            if cx.collation == 0 {
                return Err(error!(
                    sqlstate::INDETERMINATE_COLLATION,
                    "could not determine which collation to use for string comparison"
                )
                .hint(
                    "Use the COLLATE clause to set the collation explicitly.",
                    vec![],
                ));
            }
            let det = cx
                .io
                .cat
                .collation(cx.collation)
                .is_none_or(|c| c.collisdeterministic);
            Ok(Some(Datum::from_bool(det)))
        }),
        // acl.c: both are stubs that error
        "aclinsert" => Scalar(|_, _| {
            Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "aclinsert is no longer supported"
            ))
        }),
        "aclremove" => Scalar(|_, _| {
            Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "aclremove is no longer supported"
            ))
        }),
        _ => return None,
    })
}
