//! COPY (src/backend/commands/copy.c `DoCopy`, `ProcessCopyOptions`,
//! `CopyGetAttnums`; copyfrom.c `BeginCopyFrom`/`CopyFrom`;
//! copyfromparse.c `CopyReadLineText`, `CopyReadAttributesText/CSV`;
//! copyto.c `BeginCopyTo`/`CopyAttributeOutText/CSV`).
//!
//! Text, CSV, BINARY and JSON (output only) formats, `COPY rel FROM/TO
//! file|PROGRAM|STDIN|STDOUT` and `COPY (query) TO`, FREEZE's checks,
//! ENCODING for UTF8/SQL_ASCII/LATIN1, partitioned targets. The client side
//! of the wire protocol (CopyInResponse and friends) is the caller's
//! [`Frontend`].
//!
//! Not here yet: other ENCODINGs, row-level security, privilege checks other
//! than "superuser for files and programs", binary I/O for composites,
//! ranges and enums.

use crate::analyze::{Cx, ParseState};
use crate::exec::expr::{ExprState, Layout, Row, compile};
use crate::exec::typeio::{self, IoCx};
use crate::exec::{ExecCx, modify};
use crate::nodes::{Expr, RteKind};
use crate::{QueryCtx, utility::UtilityResult};
use catalog::{PgAttribute, PgClass};
use errors::{Msg, PgError, Result, error, report, sqlstate};
use parser::ast::{CopyStmt, DefElem, Node, RangeVar, RawStmt, Stmt};
use std::io::{Read, Write};
use storage::{Attr, heapam};

/// What COPY needs from the client connection. `copy_in_read` returns the
/// next CopyData body, `None` at CopyDone; a CopyFail is an error.
pub trait Frontend {
    fn copy_in_start(&mut self, binary: bool, natts: usize) -> Result<()>;
    fn copy_in_read(&mut self) -> Result<Option<Vec<u8>>>;
    fn copy_out_start(&mut self, binary: bool, natts: usize) -> Result<()>;
    fn copy_out_data(&mut self, data: &[u8]) -> Result<()>;
    fn copy_out_end(&mut self) -> Result<()>;
    /// Send a NOTICE/WARNING now (before the next row), if the client wants it.
    fn notice(&mut self, _e: &PgError) {}
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fmt {
    Text,
    Csv,
    Binary,
    Json,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OnError {
    Stop,
    Ignore,
    SetNull,
}

/// HEADER values: 0 false, 1 true, n lines, `MATCH` is a flag.
#[derive(Default, Clone, Copy)]
struct Header {
    lines: i32,
    matching: bool,
}

#[derive(Default, Clone)]
enum ColSel {
    #[default]
    None,
    All,
    List(Vec<String>),
}

/// `CopyFormatOptions`.
#[derive(Clone)]
struct Opts {
    format: Fmt,
    freeze: bool,
    delim: u8,
    null_print: String,
    default_print: Option<String>,
    header: Header,
    quote: u8,
    escape: u8,
    force_quote: ColSel,
    force_notnull: ColSel,
    force_null: ColSel,
    convert_select: ColSel,
    encoding: Option<String>,
    /// The file's encoding when it is transcoded (not UTF8 or SQL_ASCII).
    conv: Option<&'static str>,
    /// The database encoding COPY FROM data must exist in ([`db_check`]).
    db: Option<&'static str>,
    force_array: bool,
    on_error: OnError,
    /// 0 = silent, 1 = default, 2 = verbose
    log_verbosity: u8,
    reject_limit: i64,
}

fn def_string(d: &DefElem) -> Result<String> {
    Ok(match &d.arg {
        Some(Node::String(s)) => s.clone(),
        Some(Node::Integer(i)) => i.to_string(),
        Some(Node::Float(s)) => s.clone(),
        Some(Node::Boolean(b)) => b.to_string(),
        _ => {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "%s requires a parameter", &d.defname
            ));
        }
    })
}

/// `defGetBoolean`.
pub(crate) fn def_bool(d: &DefElem) -> Result<bool> {
    let bad = || {
        error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires a Boolean value", &d.defname
        )
    };
    match &d.arg {
        None => Ok(true),
        Some(Node::Boolean(b)) => Ok(*b),
        Some(Node::Integer(0)) => Ok(false),
        Some(Node::Integer(1)) => Ok(true),
        Some(Node::String(s)) => match s.to_ascii_lowercase().as_str() {
            "true" | "on" => Ok(true),
            "false" | "off" => Ok(false),
            _ => Err(bad()),
        },
        _ => Err(bad()),
    }
}

fn col_sel(d: &DefElem) -> Result<ColSel> {
    match &d.arg {
        Some(Node::AStar) => Ok(ColSel::All),
        Some(Node::List(l)) => Ok(ColSel::List(
            l.iter()
                .filter_map(|n| match n {
                    Node::String(s) => Some(s.clone()),
                    _ => None,
                })
                .collect(),
        )),
        _ => Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "argument to option \"%s\" must be a list of column names", &d.defname
        )),
    }
}

fn is_set(c: &ColSel) -> bool {
    !matches!(c, ColSel::None)
}

/// `ProcessCopyOptions`.
fn process_options(cx: Option<&Cx>, is_from: bool, options: &[DefElem]) -> Result<Opts> {
    let pos = |e: PgError, d: &DefElem| match cx {
        Some(cx) => cx.pos(e, d.location),
        None => e,
    };
    let conflicting = |d: &DefElem| {
        pos(
            error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options"),
            d,
        )
    };
    let mut format: Option<Fmt> = None;
    let (mut freeze, mut header_set, mut on_error_set, mut verb_set, mut reject_set) =
        (None, false, false, false, false);
    let mut force_array_set = false;
    let (mut delim, mut null_print, mut default_print, mut quote, mut escape) = (
        None::<String>,
        None::<String>,
        None::<String>,
        None::<String>,
        None::<String>,
    );
    let mut o = Opts {
        format: Fmt::Text,
        freeze: false,
        delim: b'\t',
        null_print: String::new(),
        default_print: None,
        header: Header::default(),
        quote: b'"',
        escape: b'"',
        force_quote: ColSel::None,
        force_notnull: ColSel::None,
        force_null: ColSel::None,
        convert_select: ColSel::None,
        encoding: None,
        conv: None,
        db: None,
        force_array: false,
        on_error: OnError::Stop,
        log_verbosity: 1,
        reject_limit: 0,
    };
    for d in options {
        match d.defname.as_str() {
            "format" => {
                let f = def_string(d)?;
                if format.is_some() {
                    return Err(conflicting(d));
                }
                format = Some(match f.as_str() {
                    "text" => Fmt::Text,
                    "csv" => Fmt::Csv,
                    "binary" => Fmt::Binary,
                    "json" => Fmt::Json,
                    _ => {
                        return Err(pos(
                            error!(
                                sqlstate::INVALID_PARAMETER_VALUE,
                                "COPY format \"%s\" not recognized", f
                            ),
                            d,
                        ));
                    }
                });
            }
            "freeze" => {
                if freeze.is_some() {
                    return Err(conflicting(d));
                }
                freeze = Some(def_bool(d)?);
            }
            "delimiter" | "null" | "default" | "quote" | "escape" => {
                let slot = match d.defname.as_str() {
                    "delimiter" => &mut delim,
                    "null" => &mut null_print,
                    "default" => &mut default_print,
                    "quote" => &mut quote,
                    _ => &mut escape,
                };
                if slot.is_some() {
                    return Err(conflicting(d));
                }
                *slot = Some(def_string(d)?);
            }
            "header" => {
                if header_set {
                    return Err(conflicting(d));
                }
                header_set = true;
                o.header = def_header(d, is_from)?;
            }
            "force_quote" | "force_not_null" | "force_null" => {
                let slot = match d.defname.as_str() {
                    "force_quote" => &mut o.force_quote,
                    "force_not_null" => &mut o.force_notnull,
                    _ => &mut o.force_null,
                };
                if is_set(slot) {
                    return Err(conflicting(d));
                }
                *slot = col_sel(d).map_err(|e| pos(e, d))?;
            }
            "convert_selectively" => {
                if is_set(&o.convert_select) {
                    return Err(conflicting(d));
                }
                o.convert_select = match &d.arg {
                    None => ColSel::List(Vec::new()),
                    _ => col_sel(d).map_err(|e| pos(e, d))?,
                };
            }
            "encoding" => {
                if o.encoding.is_some() {
                    return Err(conflicting(d));
                }
                let name = def_string(d)?;
                match catalog::encoding_by_name(&name) {
                    e if e < 0 => {
                        return Err(pos(
                            error!(
                                sqlstate::INVALID_PARAMETER_VALUE,
                                "argument to option \"%s\" must be a valid encoding name",
                                "encoding"
                            ),
                            d,
                        ));
                    }
                    0 | 6 => {}
                    e if types::mb::supported(catalog::encoding_name(e)) => {
                        o.conv = Some(catalog::encoding_name(e));
                    }
                    e => {
                        return Err(error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "COPY encoding %s is not supported yet",
                            catalog::encoding_name(e)
                        ));
                    }
                }
                o.encoding = Some(name);
            }
            "force_array" => {
                if force_array_set {
                    return Err(conflicting(d));
                }
                force_array_set = true;
                o.force_array = def_bool(d)?;
            }
            "on_error" => {
                if on_error_set {
                    return Err(conflicting(d));
                }
                on_error_set = true;
                let s = def_string(d)?;
                if !is_from {
                    return Err(pos(
                        error!(
                            sqlstate::INVALID_PARAMETER_VALUE,
                            "COPY %s cannot be used with %s", "ON_ERROR", "COPY TO"
                        ),
                        d,
                    ));
                }
                o.on_error = match s.to_ascii_lowercase().as_str() {
                    "stop" => OnError::Stop,
                    "ignore" => OnError::Ignore,
                    "set_null" => OnError::SetNull,
                    _ => {
                        return Err(pos(
                            error!(
                                sqlstate::INVALID_PARAMETER_VALUE,
                                "COPY %s \"%s\" not recognized", "ON_ERROR", s
                            ),
                            d,
                        ));
                    }
                };
            }
            "log_verbosity" => {
                if verb_set {
                    return Err(conflicting(d));
                }
                verb_set = true;
                let s = def_string(d)?;
                o.log_verbosity = match s.to_ascii_lowercase().as_str() {
                    "silent" => 0,
                    "default" => 1,
                    "verbose" => 2,
                    _ => {
                        return Err(pos(
                            error!(
                                sqlstate::INVALID_PARAMETER_VALUE,
                                "COPY %s \"%s\" not recognized", "LOG_VERBOSITY", s
                            ),
                            d,
                        ));
                    }
                };
            }
            "reject_limit" => {
                if reject_set {
                    return Err(conflicting(d));
                }
                reject_set = true;
                let n = match &d.arg {
                    None => {
                        return Err(error!(
                            sqlstate::SYNTAX_ERROR,
                            "%s requires a numeric value", &d.defname
                        ));
                    }
                    Some(Node::Integer(i)) => *i as i64,
                    Some(Node::String(s) | Node::Float(s)) => s.trim().parse().unwrap_or(0),
                    _ => 0,
                };
                if n <= 0 {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "REJECT_LIMIT (%lld) must be greater than zero", n
                    ));
                }
                o.reject_limit = n;
            }
            _ => {
                return Err(pos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "option \"%s\" not recognized", &d.defname
                    ),
                    d,
                ));
            }
        }
    }
    o.format = format.unwrap_or(Fmt::Text);
    o.freeze = freeze.unwrap_or(false);
    let nonbin = |what: &'static str, has: bool| -> Result<()> {
        if has && matches!(o.format, Fmt::Binary | Fmt::Json) {
            return Err(if o.format == Fmt::Binary {
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "cannot specify %s in BINARY mode", what
                )
            } else {
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "cannot specify %s in JSON mode", what
                )
            });
        }
        Ok(())
    };
    nonbin("DELIMITER", delim.is_some())?;
    nonbin("NULL", null_print.is_some())?;
    nonbin("DEFAULT", default_print.is_some())?;
    let csv = o.format == Fmt::Csv;
    let delim = delim.unwrap_or_else(|| if csv { "," } else { "\t" }.into());
    o.null_print = null_print.unwrap_or_else(|| if csv { "" } else { "\\N" }.into());
    let quote_given = quote.is_some();
    let escape_given = escape.is_some();
    let quote = quote.unwrap_or_else(|| "\"".into());
    let escape = escape.unwrap_or_else(|| quote.clone());
    if delim.len() != 1 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "COPY delimiter must be a single one-byte character"
        ));
    }
    let has_eol = |s: &str| s.contains('\r') || s.contains('\n');
    if has_eol(&delim) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "COPY delimiter cannot be newline or carriage return"
        ));
    }
    if has_eol(&o.null_print) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "COPY null representation cannot use newline or carriage return"
        ));
    }
    if let Some(d) = &default_print
        && has_eol(d)
    {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "COPY default representation cannot use newline or carriage return"
        ));
    }
    let dc = delim.as_bytes()[0];
    if !csv && b"\\.abcdefghijklmnopqrstuvwxyz0123456789".contains(&dc) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "COPY delimiter cannot be \"%s\"", delim
        ));
    }
    if (o.header.lines != 0 || o.header.matching) && matches!(o.format, Fmt::Binary | Fmt::Json) {
        return Err(if o.format == Fmt::Binary {
            error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot specify %s in BINARY mode", "HEADER"
            )
        } else {
            error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot specify %s in JSON mode", "HEADER"
            )
        });
    }
    let requires_csv = |what: &'static str| {
        error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "COPY %s requires CSV mode", what
        )
    };
    if !csv && quote_given {
        return Err(requires_csv("QUOTE"));
    }
    if csv && quote.len() != 1 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "COPY quote must be a single one-byte character"
        ));
    }
    if csv && dc == quote.as_bytes()[0] {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "COPY delimiter and quote must be different"
        ));
    }
    if !csv && escape_given {
        return Err(requires_csv("ESCAPE"));
    }
    if csv && escape.len() != 1 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "COPY escape must be a single one-byte character"
        ));
    }
    if !csv && is_set(&o.force_quote) {
        return Err(requires_csv("FORCE_QUOTE"));
    }
    let cannot = |code, what: &'static str, dir: &'static str| {
        error!(code, "COPY %s cannot be used with %s", what, dir)
    };
    if is_set(&o.force_quote) && is_from {
        return Err(cannot(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "FORCE_QUOTE",
            "COPY FROM",
        ));
    }
    if !csv && is_set(&o.force_notnull) {
        return Err(requires_csv("FORCE_NOT_NULL"));
    }
    if is_set(&o.force_notnull) && !is_from {
        return Err(cannot(
            sqlstate::INVALID_PARAMETER_VALUE,
            "FORCE_NOT_NULL",
            "COPY TO",
        ));
    }
    if !csv && is_set(&o.force_null) {
        return Err(requires_csv("FORCE_NULL"));
    }
    if is_set(&o.force_null) && !is_from {
        return Err(cannot(
            sqlstate::INVALID_PARAMETER_VALUE,
            "FORCE_NULL",
            "COPY TO",
        ));
    }
    if o.null_print.as_bytes().contains(&dc) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "COPY delimiter character must not appear in the %s specification", "NULL"
        ));
    }
    if csv && o.null_print.as_bytes().contains(&quote.as_bytes()[0]) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "CSV quote character must not appear in the %s specification", "NULL"
        ));
    }
    if o.freeze && !is_from {
        return Err(cannot(
            sqlstate::INVALID_PARAMETER_VALUE,
            "FREEZE",
            "COPY TO",
        ));
    }
    if o.format != Fmt::Json && o.force_array {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "COPY %s can only be used with JSON mode", "FORCE_ARRAY"
        ));
    }
    if o.format == Fmt::Json && is_from {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "COPY %s is not supported for %s", "FORMAT JSON", "COPY FROM"
        ));
    }
    if let Some(d) = &default_print {
        if !is_from {
            return Err(cannot(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "DEFAULT",
                "COPY TO",
            ));
        }
        if d.as_bytes().contains(&dc) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "COPY delimiter character must not appear in the %s specification", "DEFAULT"
            ));
        }
        if csv && d.as_bytes().contains(&quote.as_bytes()[0]) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "CSV quote character must not appear in the %s specification", "DEFAULT"
            ));
        }
        if *d == o.null_print {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "NULL specification and DEFAULT specification cannot be the same"
            ));
        }
    }
    if o.format == Fmt::Binary && o.on_error != OnError::Stop {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "only ON_ERROR STOP is allowed in BINARY mode"
        ));
    }
    if o.reject_limit != 0 && o.on_error != OnError::Ignore {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "COPY %s requires %s to be set to %s", "REJECT_LIMIT", "ON_ERROR", "IGNORE"
        ));
    }
    o.delim = dc;
    o.default_print = default_print;
    if csv {
        o.quote = quote.as_bytes()[0];
        o.escape = escape.as_bytes()[0];
    }
    Ok(o)
}

/// `ProcessCopyOptions(NULL, NULL, true, options)`: file_fdw's validator.
pub(crate) fn check_copy_from_options(options: &[DefElem]) -> Result<()> {
    process_options(None, true, options).map(|_| ())
}

/// `defGetCopyHeaderOption`.
fn def_header(d: &DefElem, is_from: bool) -> Result<Header> {
    let t = Header {
        lines: 1,
        matching: false,
    };
    let ival = match &d.arg {
        None => return Ok(t),
        Some(Node::Integer(i)) => *i,
        _ => {
            let s = def_string(d)?;
            match s.to_ascii_lowercase().as_str() {
                "true" | "on" => return Ok(t),
                "false" | "off" => return Ok(Header::default()),
                "match" => {
                    if !is_from {
                        return Err(error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "cannot use \"%s\" with HEADER in COPY TO", s
                        ));
                    }
                    return Ok(Header {
                        lines: 1,
                        matching: true,
                    });
                }
                _ => s.trim().parse::<i32>().map_err(|_| {
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "%s requires a Boolean value, an integer value greater than or equal to zero, or the string \"%s\"",
                        &d.defname,
                        "match"
                    )
                })?,
            }
        }
    };
    if ival < 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "a negative integer value cannot be specified for %s", &d.defname
        ));
    }
    if !is_from && ival > 1 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot use multi-line header in COPY TO"
        ));
    }
    Ok(Header {
        lines: ival,
        matching: false,
    })
}

/// `CopyGetAttnums`: the 0-based column positions to copy.
fn get_attnums(attrs: &[PgAttribute], rel: &str, list: &[String]) -> Result<Vec<usize>> {
    if list.is_empty() {
        return Ok(attrs
            .iter()
            .enumerate()
            .filter(|(_, a)| !a.attisdropped && a.attgenerated == 0)
            .map(|(i, _)| i)
            .collect());
    }
    let mut out: Vec<usize> = Vec::new();
    for name in list {
        let Some((i, a)) = attrs
            .iter()
            .enumerate()
            .find(|(_, a)| !a.attisdropped && a.attname == *name)
        else {
            return Err(error!(
                sqlstate::UNDEFINED_COLUMN,
                "column \"%s\" of relation \"%s\" does not exist", name, rel
            ));
        };
        if a.attgenerated != 0 {
            return Err(error!(
                sqlstate::INVALID_COLUMN_REFERENCE,
                "column \"%s\" is a generated column", name
            )
            .detail("Generated columns cannot be used in COPY.", errors::args![]));
        }
        if out.contains(&i) {
            return Err(error!(
                sqlstate::DUPLICATE_COLUMN,
                "column \"%s\" specified more than once", name
            ));
        }
        out.push(i);
    }
    Ok(out)
}

/// The per-column flags of FORCE_QUOTE / FORCE_NOT_NULL / FORCE_NULL
/// (`CopyFromStateBuildFlags`-style), checking the names are copied.
fn force_flags(
    sel: &ColSel,
    what: &'static str,
    attrs: &[PgAttribute],
    attnums: &[usize],
) -> Result<Vec<bool>> {
    let mut flags = vec![false; attrs.len()];
    match sel {
        ColSel::None => {}
        ColSel::All => attnums.iter().for_each(|&i| flags[i] = true),
        ColSel::List(l) => {
            for name in l {
                let found = attrs
                    .iter()
                    .position(|a| !a.attisdropped && a.attname == *name);
                match found {
                    Some(i) if attnums.contains(&i) => flags[i] = true,
                    Some(_) => {
                        return Err(error!(
                            sqlstate::INVALID_COLUMN_REFERENCE,
                            "%s column \"%s\" not referenced by COPY", what, name
                        ));
                    }
                    None => {
                        return Err(error!(
                            sqlstate::UNDEFINED_COLUMN,
                            "column \"%s\" does not exist", name
                        ));
                    }
                }
            }
        }
    }
    Ok(flags)
}

/// `%m` text of an I/O error, without Rust's " (os error N)".
pub(crate) fn strerror(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

/// `errcode_for_file_access`.
pub(crate) fn file_code(e: &std::io::Error) -> errors::SqlState {
    use std::io::ErrorKind as K;
    if matches!(e.raw_os_error(), Some(20 | 21)) {
        return sqlstate::WRONG_OBJECT_TYPE;
    }
    match e.kind() {
        K::NotFound => sqlstate::UNDEFINED_FILE,
        K::PermissionDenied => sqlstate::INSUFFICIENT_PRIVILEGE,
        K::AlreadyExists => sqlstate::DUPLICATE_FILE,
        _ => sqlstate::IO_ERROR,
    }
}

const HINT_FILE_FROM: &str = "COPY FROM instructs the PostgreSQL server process to read a file. You may want a client-side facility such as psql's \\copy.";
const HINT_FILE_TO: &str = "COPY TO instructs the PostgreSQL server process to write a file. You may want a client-side facility such as psql's \\copy.";

/// The permission checks of `DoCopy` for files and programs.
fn check_file_privs(stmt: &CopyStmt, ctx: &QueryCtx) -> Result<()> {
    if stmt.filename.is_none() || ctx.superuser {
        return Ok(());
    }
    // ponytail: only superusers pass; pg_read_server_files and friends
    // need role membership checks.
    let hint =
        "Anyone can COPY to stdout or from stdin. psql's \\copy command also works for anyone.";
    Err(if stmt.is_program {
        error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to COPY to or from an external program"
        )
        .detail(
            "Only roles with privileges of the \"%s\" role may COPY to or from an external program.",
            errors::args!["pg_execute_server_program"],
        )
        .hint(hint, errors::args![])
    } else if stmt.is_from {
        error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to COPY from a file"
        )
        .detail(
            "Only roles with privileges of the \"%s\" role may COPY from a file.",
            errors::args!["pg_read_server_files"],
        )
        .hint(hint, errors::args![])
    } else {
        error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to COPY to a file"
        )
        .detail(
            "Only roles with privileges of the \"%s\" role may COPY to a file.",
            errors::args!["pg_write_server_files"],
        )
        .hint(hint, errors::args![])
    })
}

/// `wait_result_to_str` for a failed program.
fn program_failed(cmd: &str, st: std::process::ExitStatus) -> PgError {
    let detail = match st.code() {
        Some(127) => "command not found".to_string(),
        Some(126) => "command not executable".to_string(),
        Some(c) => format!("child process exited with exit code {c}"),
        None => "child process was terminated by signal".to_string(),
    };
    error!(
        sqlstate::EXTERNAL_ROUTINE_EXCEPTION,
        "program \"%s\" failed", cmd
    )
    .detail("%s", errors::args![detail])
}

fn spawn_program(cmd: &str, input: bool) -> Result<std::process::Child> {
    use std::process::{Command, Stdio};
    let mut c = Command::new("/bin/sh");
    c.arg("-c").arg(cmd);
    if input {
        c.stdin(Stdio::piped());
    } else {
        c.stdout(Stdio::piped());
    }
    c.spawn().map_err(|e| {
        error!(
            file_code(&e),
            "could not execute command \"%s\": %m",
            cmd,
            strerror(&e)
        )
    })
}

// ---------------------------------------------------------------------
// COPY FROM

enum Src<'a> {
    File(std::fs::File),
    Prog(std::process::Child),
    Fe(&'a mut dyn Frontend),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Eol {
    Unknown,
    Nl,
    Cr,
    CrNl,
}

/// The input stream with the line splitter (`CopyReadLineText`).
struct Input<'a> {
    src: Src<'a>,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
    eol: Eol,
    /// The current line without its terminator.
    line: Vec<u8>,
    lineno: u64,
    /// The file's encoding if not UTF8, and the bytes read but not yet
    /// converted (an incomplete character at the end of a chunk).
    conv: Option<&'static str>,
    pending: Vec<u8>,
    /// Bytes read so far (`bytes_processed`).
    bytes: u64,
}

impl Input<'_> {
    fn fill(&mut self) -> Result<()> {
        if self.pos > 1 << 16 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        let start = self.buf.len();
        match &mut self.src {
            Src::Fe(fe) => match fe.copy_in_read()? {
                Some(d) => self.buf.extend_from_slice(&d),
                None => self.eof = true,
            },
            Src::File(f) => read_chunk(f, &mut self.buf, &mut self.eof)?,
            Src::Prog(c) => read_chunk(c.stdout.as_mut().unwrap(), &mut self.buf, &mut self.eof)?,
        }
        self.bytes += (self.buf.len() - start) as u64;
        if let Some(enc) = self.conv {
            // CopyConvertBuf: to UTF8, holding back a split character
            let mut tail = std::mem::take(&mut self.pending);
            tail.extend(self.buf.split_off(start));
            let n = if self.eof {
                tail.len()
            } else {
                types::mb::complete_prefix(enc, &tail)
            };
            self.pending = tail.split_off(n);
            self.buf.extend(types::mb::to_utf8(enc, &tail)?);
        }
        Ok(())
    }

    /// `CopyReadBinaryData`: up to `n` bytes, fewer only at the end of data.
    fn bin_read(&mut self, n: usize) -> Result<Vec<u8>> {
        while self.buf.len() - self.pos < n && !self.eof {
            self.fill()?;
        }
        let k = n.min(self.buf.len() - self.pos);
        let v = self.buf[self.pos..self.pos + k].to_vec();
        self.pos += k;
        Ok(v)
    }

    /// The byte `i` past the read position, loading data as needed.
    fn at(&mut self, i: usize) -> Result<Option<u8>> {
        while self.pos + i >= self.buf.len() {
            if self.eof {
                return Ok(None);
            }
            self.fill()?;
        }
        Ok(Some(self.buf[self.pos + i]))
    }

    /// After `\.`: ignore anything the frontend still sends up to CopyDone.
    fn drain(&mut self) -> Result<()> {
        if !self.eof
            && let Src::Fe(fe) = &mut self.src
        {
            while fe.copy_in_read()?.is_some() {}
            self.eof = true;
        }
        self.buf.clear();
        self.pos = 0;
        Ok(())
    }

    /// `CopyReadLineText`: the next line into `self.line`. True at EOF
    /// (end of data or the `\.` marker).
    fn read_line(&mut self, csv: bool, o: &Opts) -> Result<bool> {
        let quotec = o.quote;
        let escapec = if o.quote == o.escape { 0 } else { o.escape };
        let (mut n, mut in_quote, mut last_esc) = (0usize, false, false);
        let cr_error = |csv: bool| {
            if csv {
                error!(
                    sqlstate::BAD_COPY_FILE_FORMAT,
                    "unquoted carriage return found in data"
                )
                .hint(
                    "Use quoted CSV field to represent carriage return.",
                    errors::args![],
                )
            } else {
                error!(
                    sqlstate::BAD_COPY_FILE_FORMAT,
                    "literal carriage return found in data"
                )
                .hint("Use \"\\r\" to represent carriage return.", errors::args![])
            }
        };
        let (line_len, at_eof) = loop {
            // skip the bytes that mean nothing here, as many as are loaded
            let avail = &self.buf[(self.pos + n).min(self.buf.len())..];
            let skip = avail
                .iter()
                .position(|&c| {
                    c == b'\n' || c == b'\r' || c == b'\\' || (csv && (c == quotec || c == escapec))
                })
                .unwrap_or(avail.len());
            if skip > 0 {
                n += skip;
                last_esc = false;
            }
            let Some(c) = self.at(n)? else {
                break (n, true);
            };
            let start = n;
            n += 1;
            if csv {
                if in_quote && c == escapec {
                    last_esc = !last_esc;
                }
                if c == quotec && !last_esc {
                    in_quote = !in_quote;
                }
                if c != escapec {
                    last_esc = false;
                }
                if in_quote && c == if self.eol == Eol::Nl { b'\n' } else { b'\r' } {
                    self.lineno += 1;
                }
            }
            if c == b'\r' && (!csv || !in_quote) {
                if matches!(self.eol, Eol::Unknown | Eol::CrNl) {
                    if self.at(n)? == Some(b'\n') {
                        n += 1;
                        self.eol = Eol::CrNl;
                    } else {
                        if self.eol == Eol::CrNl {
                            return Err(cr_error(csv));
                        }
                        self.eol = Eol::Cr;
                    }
                } else if self.eol == Eol::Nl {
                    return Err(cr_error(csv));
                }
                break (start, false);
            }
            if c == b'\n' && (!csv || !in_quote) {
                if matches!(self.eol, Eol::Cr | Eol::CrNl) {
                    return Err(if csv {
                        error!(
                            sqlstate::BAD_COPY_FILE_FORMAT,
                            "unquoted newline found in data"
                        )
                        .hint(
                            "Use quoted CSV field to represent newline.",
                            errors::args![],
                        )
                    } else {
                        error!(
                            sqlstate::BAD_COPY_FILE_FORMAT,
                            "literal newline found in data"
                        )
                        .hint("Use \"\\n\" to represent newline.", errors::args![])
                    });
                }
                self.eol = Eol::Nl;
                break (start, false);
            }
            if c == b'\\' && !csv {
                match self.at(n)? {
                    None => break (n, true),
                    Some(b'.') => {
                        n += 1;
                        let alone = || {
                            error!(
                                sqlstate::BAD_COPY_FILE_FORMAT,
                                "end-of-copy marker is not alone on its line"
                            )
                        };
                        let mismatch = || {
                            error!(
                                sqlstate::BAD_COPY_FILE_FORMAT,
                                "end-of-copy marker does not match previous newline style"
                            )
                        };
                        if self.eol == Eol::CrNl {
                            let c2 = self.at(n)?.unwrap_or(0);
                            n += 1;
                            if c2 == b'\n' {
                                return Err(mismatch());
                            } else if c2 != b'\r' {
                                return Err(alone());
                            }
                        }
                        let c2 = self.at(n)?.unwrap_or(0);
                        n += 1;
                        if c2 != b'\r' && c2 != b'\n' {
                            return Err(alone());
                        }
                        if (self.eol == Eol::Nl && c2 != b'\n')
                            || (self.eol == Eol::CrNl && c2 != b'\n')
                            || (self.eol == Eol::Cr && c2 != b'\r')
                        {
                            return Err(mismatch());
                        }
                        if start > 0 {
                            return Err(alone());
                        }
                        self.line.clear();
                        self.pos += n;
                        return Ok(true);
                    }
                    Some(_) => n += 1,
                }
            }
        };
        self.line.clear();
        self.line
            .extend_from_slice(&self.buf[self.pos..self.pos + line_len]);
        self.pos += n.min(self.buf.len() - self.pos);
        Ok(at_eof)
    }
}

fn read_chunk(r: &mut impl Read, buf: &mut Vec<u8>, eof: &mut bool) -> Result<()> {
    let mut tmp = [0u8; 1 << 16];
    match r.read(&mut tmp) {
        Ok(0) => *eof = true,
        Ok(n) => buf.extend_from_slice(&tmp[..n]),
        Err(e) => {
            return Err(error!(
                file_code(&e),
                "could not read from COPY file: %m",
                strerror(&e)
            ));
        }
    }
    Ok(())
}

/// A field of a line: its value is `buf[start..end]` of the reader's
/// attribute buffer (`attribute_buf` / `raw_fields`).
#[derive(Clone, Copy)]
enum Field {
    Null,
    Default,
    Val(usize, usize),
}

fn octal(c: u8) -> bool {
    (b'0'..=b'7').contains(&c)
}

/// The fields of a line with no columns: none, or an error.
fn no_fields(line: &[u8]) -> Result<()> {
    if !line.is_empty() {
        return Err(error!(
            sqlstate::BAD_COPY_FILE_FORMAT,
            "extra data after last expected column"
        ));
    }
    Ok(())
}

/// What a field is, from its raw text (`raw`) and de-escaped value.
fn field_kind(
    raw: &[u8],
    o: &Opts,
    idx: usize,
    ncols: usize,
    quoted: bool,
    val: (usize, usize),
) -> Field {
    if !quoted && raw == o.null_print.as_bytes() {
        Field::Null
    } else if idx < ncols
        && o.default_print
            .as_deref()
            .is_some_and(|d| raw == d.as_bytes())
    {
        Field::Default
    } else {
        Field::Val(val.0, val.1)
    }
}

/// `CopyReadAttributesText`: the fields of `line` into `out`, their
/// values into `buf`.
fn attrs_text(
    line: &[u8],
    o: &Opts,
    ncols: usize,
    buf: &mut Vec<u8>,
    out: &mut Vec<Field>,
) -> Result<()> {
    buf.clear();
    out.clear();
    if ncols == 0 {
        return no_fields(line);
    }
    buf.reserve(line.len());
    let mut cur = 0usize;
    loop {
        let start = cur;
        let vs = buf.len();
        let mut found_delim = false;
        let mut end;
        loop {
            // the plain bytes up to the next delimiter or backslash at once
            let rest = &line[cur..];
            let k = rest
                .iter()
                .position(|&c| c == o.delim || c == b'\\')
                .unwrap_or(rest.len());
            buf.extend_from_slice(&rest[..k]);
            cur += k;
            end = cur;
            if cur >= line.len() {
                break;
            }
            let mut c = line[cur];
            cur += 1;
            if c == o.delim {
                found_delim = true;
                break;
            }
            // a backslash
            if cur >= line.len() {
                break;
            }
            c = line[cur];
            cur += 1;
            match c {
                b'0'..=b'7' => {
                    let mut v = (c - b'0') as u32;
                    if cur < line.len() && octal(line[cur]) {
                        v = (v << 3) + (line[cur] - b'0') as u32;
                        cur += 1;
                        if cur < line.len() && octal(line[cur]) {
                            v = (v << 3) + (line[cur] - b'0') as u32;
                            cur += 1;
                        }
                    }
                    c = (v & 0xff) as u8;
                }
                b'x' => {
                    if cur < line.len() && line[cur].is_ascii_hexdigit() {
                        let h = |b: u8| (b as char).to_digit(16).unwrap();
                        let mut v = h(line[cur]);
                        cur += 1;
                        if cur < line.len() && line[cur].is_ascii_hexdigit() {
                            v = (v << 4) + h(line[cur]);
                            cur += 1;
                        }
                        c = (v & 0xff) as u8;
                    }
                }
                b'b' => c = 8,
                b'f' => c = 12,
                b'n' => c = b'\n',
                b'r' => c = b'\r',
                b't' => c = b'\t',
                b'v' => c = 11,
                _ => {}
            }
            buf.push(c);
        }
        out.push(field_kind(
            &line[start..end],
            o,
            out.len(),
            ncols,
            false,
            (vs, buf.len()),
        ));
        if !found_delim {
            break;
        }
    }
    Ok(())
}

/// `CopyReadAttributesCSV`: the fields of `line` into `out`, their values
/// into `buf`.
fn attrs_csv(
    line: &[u8],
    o: &Opts,
    ncols: usize,
    buf: &mut Vec<u8>,
    out: &mut Vec<Field>,
) -> Result<()> {
    buf.clear();
    out.clear();
    if ncols == 0 {
        return no_fields(line);
    }
    buf.reserve(line.len());
    let (delimc, quotec, escapec) = (o.delim, o.quote, o.escape);
    let mut cur = 0usize;
    loop {
        let start = cur;
        let vs = buf.len();
        let (mut found_delim, mut saw_quote) = (false, false);
        let end;
        'field: loop {
            // Not in quote: the bytes up to the next delimiter or quote at once
            let rest = &line[cur..];
            match rest.iter().position(|&c| c == delimc || c == quotec) {
                None => {
                    buf.extend_from_slice(rest);
                    cur = line.len();
                    end = cur;
                    break 'field;
                }
                Some(k) => {
                    buf.extend_from_slice(&rest[..k]);
                    cur += k + 1;
                    if rest[k] == delimc {
                        end = cur - 1;
                        found_delim = true;
                        break 'field;
                    }
                    saw_quote = true;
                }
            }
            // In quote
            loop {
                if cur >= line.len() {
                    return Err(error!(
                        sqlstate::BAD_COPY_FILE_FORMAT,
                        "unterminated CSV quoted field"
                    ));
                }
                let c = line[cur];
                cur += 1;
                if c == escapec && cur < line.len() && (line[cur] == escapec || line[cur] == quotec)
                {
                    buf.push(line[cur]);
                    cur += 1;
                    continue;
                }
                if c == quotec {
                    break;
                }
                buf.push(c);
            }
        }
        out.push(field_kind(
            &line[start..end],
            o,
            out.len(),
            ncols,
            saw_quote,
            (vs, buf.len()),
        ));
        if !found_delim {
            break;
        }
    }
    Ok(())
}

/// The database encoding COPY FROM data in encoding `file` must exist in,
/// when text is stored in another encoding than the data's (P1-346b; stock
/// converts the data to it, `pg_any_to_server`).
fn db_check(server: &str, file: &str) -> Option<&'static str> {
    let db = catalog::encoding_name(catalog::encoding_by_name(server));
    let file = catalog::encoding_name(catalog::encoding_by_name(file));
    (types::mb::stored_differently(db) && file != db && file != "SQL_ASCII").then_some(db)
}

/// `CopyLimitPrintoutLength`.
fn limit_len(s: &str) -> String {
    if s.len() <= 100 {
        return s.to_string();
    }
    let mut n = 100;
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    format!("{}...", &s[..n])
}

fn to_utf8(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|u| {
        let from = u.valid_up_to();
        let to = from + u.error_len().unwrap_or(bytes.len() - from);
        let hex: Vec<String> = bytes[from..to]
            .iter()
            .map(|b| format!("0x{b:02x}"))
            .collect();
        error!(
            sqlstate::CHARACTER_NOT_IN_REPERTOIRE,
            "invalid byte sequence for encoding \"%s\": %s",
            "UTF8",
            hex.join(" ")
        )
    })
}

/// What `CopyFromErrorCallback` reports.
struct Where {
    rel: String,
    lineno: u64,
    attname: Option<String>,
    attval: Option<String>,
    /// The line shown when no column is (`line_buf`), if `show_line`.
    line: Vec<u8>,
    show_line: bool,
    binary: bool,
}

/// The notices a trigger raised (from `from` on) while COPY processed a
/// row carry its context line too.
fn tag_notices(session: &crate::Session, from: usize, wh: &Where) {
    let mut n = session.notices.borrow_mut();
    for e in n.iter_mut().skip(from) {
        add_context(e, wh.context());
    }
}

/// `errcontext`: `m` below the context lines `e` has.
fn add_context(e: &mut PgError, m: Msg) {
    e.context = Some(match e.context.take() {
        Some(c) => Msg {
            id: "%s\n%s",
            args: vec![errors::Arg::Msg(c), errors::Arg::Msg(m)],
        },
        None => m,
    });
}

/// An error of a foreign table's wrapper (`ExecForeignInsert`) with
/// COPY's context line; a batch's (`relname_only`): the table's name only.
fn foreign_error(mut e: PgError, wh: &Where, batched: bool) -> PgError {
    let m = match batched {
        true => Msg {
            id: "COPY %s",
            args: errors::args![wh.rel.clone()],
        },
        false => wh.context(),
    };
    add_context(&mut e, m);
    e
}

impl Where {
    fn context(&self) -> Msg {
        let a = |v: Vec<errors::Arg>| v;
        if self.binary {
            // can't usefully display the data
            return match &self.attname {
                Some(n) => Msg {
                    id: "COPY %s, line %llu, column %s",
                    args: errors::args![self.rel.clone(), self.lineno, n.clone()],
                },
                None => Msg {
                    id: "COPY %s, line %llu",
                    args: errors::args![self.rel.clone(), self.lineno],
                },
            };
        }
        let line = self.show_line.then(|| String::from_utf8_lossy(&self.line));
        let (id, args) = match (&self.attname, &self.attval, line) {
            (Some(n), Some(v), _) => (
                "COPY %s, line %llu, column %s: \"%s\"",
                a(errors::args![
                    self.rel.clone(),
                    self.lineno,
                    n.clone(),
                    limit_len(v)
                ]),
            ),
            (Some(n), None, _) => (
                "COPY %s, line %llu, column %s: null input",
                a(errors::args![self.rel.clone(), self.lineno, n.clone()]),
            ),
            (None, _, Some(l)) => (
                "COPY %s, line %llu: \"%s\"",
                a(errors::args![self.rel.clone(), self.lineno, limit_len(&l)]),
            ),
            _ => (
                "COPY %s, line %llu",
                a(errors::args![self.rel.clone(), self.lineno]),
            ),
        };
        Msg { id, args }
    }
}

fn open_input<'a>(stmt: &CopyStmt, fe: &'a mut dyn Frontend) -> Result<Src<'a>> {
    match &stmt.filename {
        None => Ok(Src::Fe(fe)),
        Some(name) => open_source(name, stmt.is_program),
    }
}

/// `BeginCopyFrom`'s opening of a file or a program to read.
fn open_source<'a>(name: &str, is_program: bool) -> Result<Src<'a>> {
    if is_program {
        return Ok(Src::Prog(spawn_program(name, false)?));
    }
    let f = std::fs::File::open(name).map_err(|e| {
        let mut err = error!(
            file_code(&e),
            "could not open file \"%s\" for reading: %m",
            name,
            strerror(&e)
        );
        if matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
        ) {
            err = err.hint(HINT_FILE_FROM, errors::args![]);
        }
        err
    })?;
    if f.metadata().is_ok_and(|m| m.is_dir()) {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is a directory", name
        ));
    }
    Ok(Src::File(f))
}

/// `ExecCx` for evaluating expressions outside any plan.
pub(crate) fn bare_cx<'a>(ctx: &'a QueryCtx) -> ExecCx<'a> {
    let io = IoCx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        cfg: ctx.output,
        dt: ctx.dt,
        env: Some(typeio::Env {
            guc: ctx.guc,
            session: ctx.session,
            role: ctx.role,
            superuser: ctx.superuser,
            xact: ctx.xact,
            read_only: ctx.read_only,
            cancel: ctx.cancel,
            snapshot: None,
        }),
    };
    ExecCx {
        cluster: ctx.xact.cluster(),
        xact: ctx.xact,
        snapshot: ctx.snapshot,
        xact_snapshot: ctx.xact_snapshot,
        read_only: ctx.read_only,
        io,
        cancel: ctx.cancel,
        notices: Default::default(),
        params: Default::default(),
        ext_params: Vec::new(),
        root: std::ptr::null(),
        scan_read_only: false,
        epq: Default::default(),
        crosscheck: None,
        pscans: Default::default(),
        queues: Default::default(),
        cte_plans: &[],
        cte_params: &[],
        ctes: Vec::new(),
        worktables: Default::default(),
        instr: None,
        cte_after: Default::default(),
        cte_runs: Default::default(),
        select_after: Default::default(),
        modified_cols: Default::default(),
        direct_row: Default::default(),
        held: Default::default(),
        param_gen: Default::default(),
        subplans_cached: Default::default(),
        subplan_nodes: Default::default(),
        procs: Default::default(),
        fn_cache: Default::default(),
        initplans: Default::default(),
    }
}

fn relation_check_from(rel: &PgClass, instead: bool) -> Result<()> {
    let name = &rel.relname;
    match rel.relkind {
        b'r' | b'p' | b'f' => Ok(()),
        b'v' if instead => Ok(()),
        b'v' => Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot copy to view \"%s\"", name
        )
        .hint(
            "To enable copying to a view, provide an INSTEAD OF INSERT trigger.",
            errors::args![],
        )),
        b'm' => Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot copy to materialized view \"%s\"", name
        )),
        b'S' => Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot copy to sequence \"%s\"", name
        )),
        _ => Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot copy to non-table relation \"%s\"", name
        )),
    }
}

/// The reading half of `CopyFromStateData` (copyfrom.c `BeginCopyFrom`,
/// copyfromparse.c `NextCopyFrom`): the rows of a COPY FROM source as
/// rows of the table, the columns not in the file at their defaults.
/// COPY FROM and file_fdw read through it.
pub(crate) struct CopyReader<'a> {
    inp: Input<'a>,
    o: Opts,
    attrs: Vec<PgAttribute>,
    /// The 0-based columns in the data (`attnumlist`).
    attnums: Vec<usize>,
    force_notnull: Vec<bool>,
    force_null: Vec<bool>,
    convert: Option<Vec<bool>>,
    defexprs: Vec<Option<ExprState>>,
    /// The error context (`CopyFromErrorCallback`'s state).
    wh: Where,
    /// The current line's fields and their values (`attribute_buf`).
    fields: Vec<Field>,
    attr_buf: Vec<u8>,
    /// Per column, the input functions to call directly (set at the first row).
    plain_io: Vec<Option<types::TypeIo>>,
    pub(crate) num_errors: u64,
    /// LOG_VERBOSITY VERBOSE notices of soft errors, not yet sent.
    pub(crate) notices: Vec<PgError>,
}

/// What [`CopyReader::next`] read.
pub(crate) enum Next {
    Row(Row),
    /// A row ON_ERROR IGNORE skipped.
    Skipped,
    Eof,
}

impl<'a> CopyReader<'a> {
    /// `BeginCopyFrom` from its parts: reads a binary file's header.
    #[allow(clippy::too_many_arguments)]
    fn new(
        src: Src<'a>,
        o: Opts,
        relname: &str,
        attrs: Vec<PgAttribute>,
        attnums: Vec<usize>,
        force_notnull: Vec<bool>,
        force_null: Vec<bool>,
        convert: Option<Vec<bool>>,
        defexprs: Vec<Option<ExprState>>,
    ) -> Result<Self> {
        let binary = o.format == Fmt::Binary;
        let mut rd = CopyReader {
            inp: Input {
                src,
                buf: Vec::new(),
                pos: 0,
                eof: false,
                eol: Eol::Unknown,
                line: Vec::new(),
                lineno: 0,
                conv: o.conv.filter(|_| !binary),
                pending: Vec::new(),
                bytes: 0,
            },
            o,
            attrs,
            attnums,
            force_notnull,
            force_null,
            convert,
            defexprs,
            wh: Where {
                rel: relname.to_string(),
                lineno: 0,
                attname: None,
                attval: None,
                line: Vec::new(),
                show_line: false,
                binary,
            },
            fields: Vec::new(),
            attr_buf: Vec::new(),
            plain_io: Vec::new(),
            num_errors: 0,
            notices: Vec::new(),
        };
        if binary {
            read_bin_header(&mut rd.inp)?;
        }
        Ok(rd)
    }

    /// `NextCopyFrom`.
    pub(crate) fn next(&mut self, ecx: &ExecCx) -> Result<Next> {
        let (binary, csv) = (self.o.format == Fmt::Binary, self.o.format == Fmt::Csv);
        // Header lines.
        if self.inp.lineno == 0 && self.o.header.lines > 0 {
            let mut done = false;
            for _ in 0..self.o.header.lines {
                self.inp.lineno += 1;
                self.wh.lineno = self.inp.lineno;
                if self.inp.read_line(csv, &self.o)? {
                    done = true;
                    break;
                }
            }
            self.wh.line.clone_from(&self.inp.line);
            self.wh.show_line = true;
            if self.o.header.matching {
                let (f, buf) = (&mut self.fields, &mut self.attr_buf);
                if csv {
                    attrs_csv(&self.inp.line, &self.o, self.attnums.len(), buf, f)?
                } else {
                    attrs_text(&self.inp.line, &self.o, self.attnums.len(), buf, f)?
                };
                if f.len() != self.attnums.len() {
                    return Err(error!(
                        sqlstate::BAD_COPY_FILE_FORMAT,
                        "wrong number of fields in header line: got %d, expected %d",
                        f.len(),
                        self.attnums.len()
                    ));
                }
                for (n, (&fld, &i)) in f.iter().zip(&self.attnums).enumerate() {
                    let name = &self.attrs[i].attname;
                    match fld {
                        Field::Val(s, e) if &buf[s..e] == name.as_bytes() => {}
                        Field::Val(s, e) => {
                            let v = &buf[s..e];
                            return Err(error!(
                                sqlstate::BAD_COPY_FILE_FORMAT,
                                "column name mismatch in header line field %d: got \"%s\", expected \"%s\"",
                                n + 1,
                                String::from_utf8_lossy(v).into_owned(),
                                name
                            ));
                        }
                        _ => {
                            return Err(error!(
                                sqlstate::BAD_COPY_FILE_FORMAT,
                                "column name mismatch in header line field %d: got null value (\"%s\"), expected \"%s\"",
                                n + 1,
                                &self.o.null_print,
                                name
                            ));
                        }
                    }
                }
            }
            if done {
                return Ok(Next::Eof);
            }
        }
        self.inp.lineno += 1;
        self.wh.lineno = self.inp.lineno;
        self.wh.attname = None;
        self.wh.attval = None;
        self.wh.show_line = false;
        if binary {
            // CopyFromBinaryOneRow
            let c = self.inp.bin_read(2)?;
            if c.len() < 2 {
                return Ok(Next::Eof);
            }
            let n = i16::from_be_bytes([c[0], c[1]]);
            if n == -1 {
                if !self.inp.bin_read(1)?.is_empty() {
                    return Err(error!(
                        sqlstate::BAD_COPY_FILE_FORMAT,
                        "received copy data after EOF marker"
                    ));
                }
                return Ok(Next::Eof);
            }
            if n as usize != self.attnums.len() || n < 0 {
                return Err(error!(
                    sqlstate::BAD_COPY_FILE_FORMAT,
                    "row field count is %d, expected %d",
                    n as i32,
                    self.attnums.len()
                ));
            }
        }
        let done = !binary && self.inp.read_line(csv, &self.o)?;
        self.wh.lineno = self.inp.lineno;
        if let Some(db) = self.o.db.filter(|_| !binary && !self.inp.line.is_ascii()) {
            types::mb::to_server(db, &self.inp.line)?;
        }
        if !binary {
            self.wh.line.clone_from(&self.inp.line);
            self.wh.show_line = true;
        }
        if done {
            self.inp.drain()?;
            if self.inp.line.is_empty() {
                return Ok(Next::Eof);
            }
        }
        if !binary {
            let (f, buf) = (&mut self.fields, &mut self.attr_buf);
            if csv {
                attrs_csv(&self.inp.line, &self.o, self.attnums.len(), buf, f)?;
            } else {
                attrs_text(&self.inp.line, &self.o, self.attnums.len(), buf, f)?;
            }
            if !self.attnums.is_empty() && f.len() > self.attnums.len() {
                return Err(error!(
                    sqlstate::BAD_COPY_FILE_FORMAT,
                    "extra data after last expected column"
                ));
            }
        }
        if self.plain_io.len() != self.attrs.len() {
            self.plain_io = (self.attrs.iter())
                .map(|a| typeio::plain_input(&ecx.io, a.atttypid))
                .collect();
        }
        // Convert. (A value is valid if the whole buffer is and it starts
        // and ends at character boundaries; else it is checked alone.)
        let whole = std::str::from_utf8(&self.attr_buf).ok().filter(|_| !binary);
        let mut row: Row = vec![None; self.attrs.len()];
        let mut binv = Vec::new();
        let mut skip = false;
        let mut row_erroneous = false;
        for (k, &m) in self.attnums.iter().enumerate() {
            let a = &self.attrs[m];
            let fld = if binary {
                match read_bin_field(&mut self.inp, &mut binv) {
                    Ok(f) => f,
                    Err(e) => {
                        self.wh.attname = Some(a.attname.clone());
                        return Err(e);
                    }
                }
            } else {
                let Some(&fld) = self.fields.get(k) else {
                    return Err(error!(
                        sqlstate::BAD_COPY_FILE_FORMAT,
                        "missing data for column \"%s\"", &a.attname
                    ));
                };
                fld
            };
            if self.convert.as_ref().is_some_and(|c| !c[m]) {
                continue;
            }
            let mut is_default = false;
            let mut bin: Option<&[u8]> = None;
            let mut string: Option<&str> = match fld {
                Field::Null => None,
                Field::Default => {
                    if self.defexprs[m].is_none() {
                        return Err(error!(
                            sqlstate::BAD_COPY_FILE_FORMAT,
                            "unexpected default marker in COPY data"
                        )
                        .detail(
                            "Column \"%s\" has no default value.",
                            errors::args![a.attname.clone()],
                        ));
                    }
                    is_default = true;
                    Some("")
                }
                Field::Val(s, e) if binary => {
                    bin = Some(&binv[s..e]);
                    None
                }
                Field::Val(s, e) => match whole.and_then(|w| w.get(s..e)) {
                    Some(v) => Some(v),
                    None => Some(to_utf8(&self.attr_buf[s..e])?),
                },
            };
            if csv {
                if string.is_none() && self.force_notnull[m] {
                    string = Some(&self.o.null_print);
                } else if string == Some(self.o.null_print.as_str()) && self.force_null[m] {
                    string = None;
                }
            }
            // (the error context names the column only when converting it
            // failed: it is set below, not for every value)
            let r = if is_default {
                self.defexprs[m].as_ref().unwrap().eval(&[], ecx, None)
            } else {
                match string {
                    _ if binary => match bin {
                        Some(b) => bin_recv_full(&ecx.io, a.atttypid, a.atttypmod, b).map(Some),
                        None => typeio::input_null(&ecx.io, a.atttypid).map(|_| None),
                    },
                    Some(s) => match &self.plain_io[m] {
                        Some(io) => io.input_with(s, a.atttypmod, ecx.io.dt).map(Some),
                        None => typeio::input(&ecx.io, a.atttypid, s, a.atttypmod).map(Some),
                    },
                    None => typeio::input_null(&ecx.io, a.atttypid).map(|_| None),
                }
            };
            let e = match r {
                Ok(d) => {
                    row[m] = d;
                    continue;
                }
                Err(e) => e,
            };
            self.wh.attname = Some(a.attname.clone());
            self.wh.attval = string.map(str::to_owned);
            if is_default || self.o.on_error == OnError::Stop {
                return Err(e);
            }
            // matches fmgr.c InputFunctionCallSafe: C-language input
            // functions without errsave (a library may say so) raise ordinary errors
            if ecx.io.cat.typ(a.atttypid).is_some_and(|t| {
                ecx.io.cat.proc(t.typinput).is_some_and(|p| {
                    p.prolang == 13
                        && !crate::funccmds::c_input_is_soft(
                            &ecx.io.cat.rows.libraries,
                            p.probin.as_deref(),
                        )
                })
            }) {
                return Err(e);
            }
            // matches copyfromparse.c: a domain rejecting NULL
            // makes ON_ERROR SET_NULL an error
            if self.o.on_error == OnError::SetNull
                && typeio::input_null(&ecx.io, a.atttypid).is_err()
            {
                let io = &ecx.io;
                let tn = crate::analyze::format_type_be(io.cat, io.sp, a.atttypid);
                let mut e = error!(
                    sqlstate::NOT_NULL_VIOLATION,
                    "domain %s does not allow null values",
                    &tn
                )
                .detail(
                    "ON_ERROR SET_NULL cannot be applied because column \"%s\" (domain %s) does not accept null values.",
                    errors::args![a.attname.clone(), tn],
                );
                if let Some(t) = io.cat.typ(a.atttypid) {
                    e.schema = io.cat.namespace(t.typnamespace).map(|n| n.nspname.clone());
                    e.datatype = Some(t.typname.clone());
                }
                return Err(e);
            }
            soft_error(
                &self.o,
                &self.wh,
                &mut self.num_errors,
                &mut row_erroneous,
                &mut self.notices,
            );
            self.wh.attname = None;
            self.wh.attval = None;
            if self.o.on_error == OnError::Ignore {
                skip = true;
                break;
            }
        }
        if skip {
            return Ok(Next::Skipped);
        }
        // Defaults for the columns not in the file.
        for (i, d) in self.defexprs.iter().enumerate() {
            if let Some(d) = d
                && !self.attnums.contains(&i)
            {
                row[i] = d.eval(&[], ecx, None)?;
            }
        }
        Ok(Next::Row(row))
    }

    /// CopyFrom's (and fileIterateForeignScan's) REJECT_LIMIT check after a
    /// skipped row.
    pub(crate) fn check_reject_limit(&self) -> Result<()> {
        if self.o.reject_limit > 0 && self.num_errors as i64 > self.o.reject_limit {
            return Err(error!(
                sqlstate::INVALID_TEXT_REPRESENTATION,
                "skipped more than REJECT_LIMIT (%lld) rows due to data type incompatibility",
                self.o.reject_limit
            ));
        }
        Ok(())
    }

    /// The error context of the current line (`CopyFromErrorCallback`).
    pub(crate) fn context(&self) -> Msg {
        self.wh.context()
    }

    /// `EndCopyFrom` after file_fdw's scan or sample: the NOTICE of skipped
    /// rows (fileEndForeignScan: ON_ERROR IGNORE only), and the error of a
    /// program `cmd` that failed.
    pub(crate) fn end(&mut self, cmd: &str) -> Result<Option<PgError>> {
        if let Some(st) = self.wait_program() {
            return Err(program_failed(cmd, st));
        }
        Ok(match self.o.on_error {
            OnError::Ignore => skipped_notice(&self.o, self.num_errors),
            _ => None,
        })
    }

    /// `ClosePipeFromProgram`'s wait: a program that failed.
    fn wait_program(&mut self) -> Option<std::process::ExitStatus> {
        match &mut self.inp.src {
            Src::Prog(c) => {
                drop(c.stdout.take());
                c.wait().ok().filter(|s| !s.success())
            }
            _ => None,
        }
    }
}

/// BeginCopyFrom's defaults: the expressions of the columns not in the
/// list and, with DEFAULT, of those that are; whether one is volatile.
fn default_exprs(
    cx: &Cx,
    ecx: &ExecCx,
    attrs: &[PgAttribute],
    attnums: &[usize],
    o: &Opts,
) -> Result<(Vec<Option<ExprState>>, bool)> {
    let empty = Layout::new();
    let mut defexprs: Vec<Option<ExprState>> = Vec::new();
    let mut volatile_defexprs = false;
    for (i, a) in attrs.iter().enumerate() {
        let listed = attnums.contains(&i);
        let mut d = None;
        if !a.attisdropped && (!listed || o.default_print.is_some()) {
            let e: Option<Expr> = match cx.column_default(a) {
                Ok(e) => e,
                Err(_) if listed => None,
                Err(e) => return Err(e),
            };
            // expression_planner folds a coercion of a constant (an
            // overlong varchar default fails here, even with no rows).
            // ponytail: only a one-level cast of constants.
            let folds = matches!(&e, Some(Expr::Func(f))
                if f.args.iter().all(|x| matches!(x, Expr::Const(_)))
                    && ecx.io.cat.proc(f.funcid).is_some_and(|p| p.provolatile == b'i'));
            volatile_defexprs |= e
                .as_ref()
                .is_some_and(|e| crate::tablecmds::is_volatile(ecx.io.cat, e));
            // BeginCopyFrom's ExecInitExpr: EXECUTE on what it calls
            if let (Some(e), Some(env)) = (&e, ecx.io.env) {
                crate::aclchk::check_expr_funcs(ecx.io.cat, env.role, env.superuser, e)?;
            }
            d = e.map(|e| compile(ecx.io.cat, &e, &empty)).transpose()?;
            if let (true, Some(st)) = (folds, &d) {
                st.eval(&[], ecx, None)?;
            }
        }
        defexprs.push(d);
    }
    Ok((defexprs, volatile_defexprs))
}

/// BeginCopyFrom's per-column flags: FORCE_NOT_NULL, FORCE_NULL and the
/// columns to convert (`convert_selectively`, `None`: all).
type ColFlags = (Vec<bool>, Vec<bool>, Option<Vec<bool>>);

fn col_flags(o: &Opts, attrs: &[PgAttribute], attnums: &[usize]) -> Result<ColFlags> {
    let force_notnull = force_flags(&o.force_notnull, "FORCE_NOT_NULL", attrs, attnums)?;
    let force_null = force_flags(&o.force_null, "FORCE_NULL", attrs, attnums)?;
    let convert: Option<Vec<bool>> = match &o.convert_select {
        ColSel::None => None,
        sel => {
            let mut f = vec![false; attrs.len()];
            if let ColSel::List(l) = sel {
                for name in l {
                    match attnums.iter().find(|&&i| attrs[i].attname == *name) {
                        Some(&i) => f[i] = true,
                        None => {
                            return Err(error!(
                                sqlstate::INVALID_COLUMN_REFERENCE,
                                "selected column \"%s\" not referenced by COPY", name
                            ));
                        }
                    }
                }
            }
            Some(f)
        }
    };
    Ok((force_notnull, force_null, convert))
}

/// `BeginCopyFrom(NULL, rel, NULL, filename, is_program, NULL, NIL,
/// options)` as file_fdw calls it: every column of `relid` (but generated
/// ones), the COPY options (`ProcessCopyOptions` without a parse state).
pub(crate) fn begin_copy_from(
    ecx: &ExecCx,
    relid: storage::Oid,
    filename: &str,
    is_program: bool,
    options: &[DefElem],
) -> Result<CopyReader<'static>> {
    let cat = ecx.io.cat;
    let cx = Cx {
        cat,
        sp: ecx.io.sp,
        dt: ecx.io.dt,
        sql: "",
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let mut o = process_options(None, true, options)?;
    if let Some(env) = &ecx.io.env {
        o.db = {
            let g = env.guc.guc();
            db_check(
                g.str("server_encoding"),
                o.encoding.as_deref().unwrap_or(g.str("client_encoding")),
            )
        };
    }
    if o.encoding.is_none()
        && let Some(env) = &ecx.io.env
    {
        let e = catalog::encoding_by_name(env.guc.guc().str("client_encoding"));
        if e > 0 && e != 6 && types::mb::supported(catalog::encoding_name(e)) {
            o.conv = Some(catalog::encoding_name(e));
        }
    }
    let rel = cat.rel(relid).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for relation %u", relid
        )
    })?;
    let attrs = cat.columns(relid);
    let attnums = get_attnums(attrs, &rel.relname, &[])?;
    if o.format == Fmt::Binary {
        for &i in &attnums {
            bin_support(cat, attrs[i].atttypid, false)?;
        }
    }
    let (force_notnull, force_null, convert) = col_flags(&o, attrs, &attnums)?;
    let (defexprs, _) = default_exprs(&cx, ecx, attrs, &attnums, &o)?;
    CopyReader::new(
        open_source(filename, is_program)?,
        o,
        &rel.relname,
        attrs.to_vec(),
        attnums,
        force_notnull,
        force_null,
        convert,
        defexprs,
    )
}

fn copy_from(
    cx: &Cx,
    ctx: &QueryCtx,
    stmt: &CopyStmt,
    rv: &RangeVar,
    o: &Opts,
    fe: &mut dyn Frontend,
    notices: &mut Vec<PgError>,
) -> Result<u64> {
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction", "COPY FROM"
        ));
    }
    let cat = ctx.catalog;
    let mut ps = ParseState::new(cx);
    // DoCopy opens the relation with table_openrv: no error position.
    let nsitem = ps.add_relation(&RangeVar {
        location: -1,
        ..rv.clone()
    })?;
    ps.namespace.push(nsitem.clone());
    let RteKind::Relation { relid, .. } = ps.rtable[nsitem.rtindex - 1].kind else {
        unreachable!()
    };
    // matches src/backend/commands/copy.c DoCopy: table_openrv(RowExclusiveLock)
    crate::lockcmds::lock_rel(ctx, relid, storage::lmgr::ROW_EXCLUSIVE)?;
    let rel = cat.rel(relid).unwrap();
    use crate::trigger::{BEFORE, INSERT, INSTEAD, ROW};
    let ins = ROW | INSTEAD | INSERT;
    let view = rel.relkind == b'v';
    let instead = (cat.triggers(relid).iter()).any(|t| t.tgtype & ins == ins);
    if rel.relkind == b'f' {
        // CopyFrom's errors come after the CopyInResponse
        let attnums = get_attnums(cat.columns(relid), &rel.relname, &stmt.attlist)?;
        if stmt.filename.is_none() {
            fe.copy_in_start(o.format == Fmt::Binary, attnums.len())?;
        }
        if o.freeze {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot perform COPY FREEZE on a foreign table"
            ));
        }
        // CheckValidResultRel: the wrapper's routine
        if !crate::fdw::routine_by_relid(cat, relid)?.can_modify() {
            return Err(crate::fdw::result_rel_error(
                cat,
                relid,
                crate::nodes::CmdType::Insert,
            ));
        }
    }
    relation_check_from(rel, instead)?;
    let partitioned = rel.relkind == b'p';
    if !view && !partitioned && rel.relkind != b'f' {
        modify::check_writable(rel)?;
    }
    if rel.relkind != b'r' && rel.relkind != b'f' && !view && !partitioned {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot write to table \"%s\": %s are not supported yet",
            &rel.relname,
            "partitioned tables"
        ));
    }
    if o.format == Fmt::Json {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "COPY %s is not supported yet", "JSON"
        ));
    }
    let binary = o.format == Fmt::Binary;
    let attrs = cat.columns(relid);
    let attnums = get_attnums(attrs, &rel.relname, &stmt.attlist)?;
    crate::aclchk::check_insert_cols(ctx, relid, attnums.iter().map(|&i| attrs[i].attnum))?;
    let rls = crate::rowsecurity::RlsEnv::of(ctx.guc, ctx.role);
    if crate::rowsecurity::check_enable_rls(cat, relid, 0, rls, false)?
        == crate::rowsecurity::RlsStatus::Enabled
    {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "COPY FROM not supported with row-level security"
        )
        .hint("Use INSERT statements instead.", vec![]));
    }
    if binary {
        for &i in &attnums {
            bin_support(cat, attrs[i].atttypid, false)?;
        }
    }
    let (force_notnull, force_null, convert) = col_flags(o, attrs, &attnums)?;
    // WHERE
    let layout: Layout = attrs
        .iter()
        .enumerate()
        .map(|(i, a)| ((nsitem.rtindex, a.attnum), i))
        .collect();
    let where_expr = match &stmt.where_clause {
        Some(w) => {
            let e = ps.transform_where_clause(Some(w), "COPY FROM WHERE")?;
            if let Some(e) = &e {
                for v in e.vars() {
                    let name = if v.varattno < 0 {
                        "system"
                    } else if attrs[v.varattno as usize - 1].attgenerated != 0 {
                        "generated"
                    } else {
                        continue;
                    };
                    let a = cat.attribute(relid, v.varattno);
                    let colname = a.map_or("", |a| a.attname.as_str()).to_string();
                    return Err(if name == "system" {
                        error!(
                            sqlstate::INVALID_COLUMN_REFERENCE,
                            "system columns are not supported in COPY FROM WHERE conditions"
                        )
                        .detail("Column \"%s\" is a system column.", errors::args![colname])
                    } else {
                        error!(
                            sqlstate::INVALID_COLUMN_REFERENCE,
                            "generated columns are not supported in COPY FROM WHERE conditions"
                        )
                        .detail(
                            "Column \"%s\" is a generated column.",
                            errors::args![colname],
                        )
                    });
                }
            }
            if let Some(e) = &e {
                // CopyFrom's ExecInitQual
                crate::aclchk::check_expr_funcs(cat, ctx.role, ctx.superuser, e)?;
            }
            e.map(|e| compile(cat, &e, &layout)).transpose()?
        }
        None => None,
    };
    let ecx = bare_cx(ctx);
    let (defexprs, volatile_defexprs) = default_exprs(cx, &ecx, attrs, &attnums, o)?;
    let checks = modify_checks(&ecx, rel, attrs)?;
    let gens = if view || partitioned {
        Vec::new()
    } else {
        modify::stored_generated(&ecx, relid, attrs)?
    };
    let desc: Vec<Attr> = attrs.iter().map(PgAttribute::attr).collect();
    let foreign = rel.relkind == b'f';
    let (loc, indexes) = match view || partitioned || foreign {
        true => (None, Vec::new()),
        false => (
            Some(cat.locator(ctx.xact.cluster(), relid)?),
            crate::indexcmds::open_indexes(cat, ctx.xact.cluster(), relid)?,
        ),
    };
    if let Some(l) = loc {
        modify::note_fillfactor(ctx.xact, l, rel);
        cat.open_toast(ctx.xact, l, relid)?;
    }
    let trigs = crate::trigger::RelTriggers::load(&ecx, relid)?;
    let mut after = crate::trigger::AfterQueue::default();
    // Tuple routing (CopyFrom → ExecFindPartition), the partitions opened
    // as rows reach them; a partition copied into directly checks its
    // constraint.
    let router = match partitioned {
        true => Some(crate::partition::Router::for_insert(cat, relid)?),
        false => None,
    };
    let mut fdw = match foreign {
        true => Some(crate::fdw::begin_insert(&ecx, relid, false)?),
        false => None,
    };
    let mut leaves: Vec<(storage::Oid, LeafRel)> = Vec::new();
    let own_check = crate::partition::partition_check_as(&ecx, relid)?;

    // (a foreign table's went out already)
    if stmt.filename.is_none() && !foreign {
        fe.copy_in_start(binary, attnums.len())?;
    }
    let mut rd = CopyReader::new(
        open_input(stmt, fe)?,
        o.clone(),
        &rel.relname,
        attrs.to_vec(),
        attnums.clone(),
        force_notnull,
        force_null,
        convert,
        defexprs,
    )?;
    let prog = crate::pgstat::Progress::start(
        &ctx.session.stats_hub,
        ctx.session.backend_pid,
        crate::pgstat::ProgressCommand::Copy,
        relid,
    );
    prog.set(4, 1);
    prog.set(
        5,
        match (stmt.filename.as_deref(), stmt.is_program) {
            (None, _) => 3,
            (Some(_), true) => 2,
            (Some(n), false) => {
                prog.set(1, std::fs::metadata(n).map_or(0, |m| m.len() as i64));
                1
            }
        },
    );
    let mut excluded = 0i64;
    let mut last_bytes = 0u64;
    if o.freeze {
        // CopyFrom's checks. ponytail: "prior transaction activity" is
        // only an open cursor (the one registered snapshot a statement
        // can leave behind here); rows that go one at a time (BEFORE ROW
        // triggers) aren't frozen.
        if partitioned {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot perform COPY FREEZE on a partitioned table"
            ));
        }
        if crate::portalcmds::cursors_hold_snapshot(ctx.session) {
            return Err(error!(
                sqlstate::INVALID_TRANSACTION_STATE,
                "cannot perform COPY FREEZE because of prior transaction activity"
            ));
        }
        if loc.is_none_or(|l| !ctx.xact.storage_made_here(l)) {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot perform COPY FREEZE because the table was not created or truncated in the current subtransaction"
            ));
        }
    }
    let mut processed = 0u64;
    // the columns in the data whose type we can't write yet
    let unwritable: Vec<usize> = (attrs.iter().enumerate())
        .filter(|&(i, a)| {
            !a.attbyval
                && cat.type_io(a.atttypid).is_none()
                && cat
                    .typ(cat.base_type(a.atttypid))
                    .is_none_or(|t| !crate::exec::typeio::user_base_type(t))
                && cat.element_type(cat.base_type(a.atttypid)) == 0
                && !modify::is_range_type(cat, cat.base_type(a.atttypid))
                && attnums.contains(&i)
        })
        .map(|(i, _)| i)
        .collect();
    // CopyFrom: a BulkInsertState always; the FSM is skipped for storage
    // made in this transaction; rows are buffered for heap_multi_insert
    // (CIM_MULTI) unless a BEFORE/INSTEAD row trigger or a volatile default
    // could look at the table.
    // ponytail: partitioned targets insert one row at a time, with no
    // bulk state (stock buffers per partition).
    let mut bi = heapam::BulkInsert::new(loc.is_some_and(|l| ctx.xact.storage_made_in_xact(l)));
    let multi = !view
        && !partitioned
        && !foreign
        && !volatile_defexprs
        && trigs.as_ref().is_none_or(|t| !t.has_insert_before_row());
    let mut pend: Vec<Row> = Vec::new();
    let mut pend_bytes = 0usize;
    let mut pend_lines: Vec<u64> = Vec::new();
    if let Some(rt) = &trigs {
        rt.before_statement(&ecx, INSERT, None)?;
    }
    let result = (|| -> Result<()> {
        macro_rules! after_insert {
            ($row:expr, $tid:expr) => {{
                let (row, tid) = (&$row, $tid);
                ecx.stat(|s, n| s.count_insert(rel.oid, n, 1));
                if !indexes.is_empty() {
                    // Stock indexes the rows when it flushes its multi-insert
                    // buffer, where the line is no longer at hand.
                    rd.wh.show_line = false;
                    crate::indexcmds::insert_entries(&ecx, loc.unwrap(), &indexes, &row, tid)?;
                }
                if let Some(rt) = &trigs {
                    after.add(
                        &ecx,
                        rt,
                        ROW,
                        INSERT,
                        None,
                        Some(&row),
                        None,
                        (None, Some(tid)),
                    )?;
                }
                if let Some(rt) = &trigs {
                    after.capture(rt, INSERT, None, Some(&row));
                }
                processed += 1;
                prog.set(2, processed as i64);
            }};
        }
        macro_rules! flush {
            () => {{
                if !pend.is_empty() {
                    let tids = heapam::insert_multi(
                        ctx.xact,
                        loc.unwrap(),
                        &desc,
                        &pend,
                        &mut bi,
                        o.freeze,
                    )?;
                    // CopyMultiInsertBufferFlush: cur_lineno = linenos[i]
                    for ((row, tid), ln) in pend.drain(..).zip(tids).zip(pend_lines.drain(..)) {
                        rd.wh.lineno = ln;
                        after_insert!(row, tid);
                    }
                    pend_bytes = 0;
                }
            }};
        }
        loop {
            cancel_check(ctx)?;
            if rd.inp.bytes != last_bytes {
                last_bytes = rd.inp.bytes;
                prog.set(0, last_bytes as i64);
            }
            let mut row = match rd.next(&ecx)? {
                Next::Eof => break,
                Next::Skipped => {
                    prog.set(6, rd.num_errors as i64);
                    rd.check_reject_limit()?;
                    continue;
                }
                Next::Row(r) => r,
            };
            if let Some(w) = &where_expr
                && !w.eval(&row, &ecx, None)?.is_some_and(|v| v.as_bool())
            {
                excluded += 1;
                prog.set(3, excluded);
                continue;
            }
            // ExecConstraints and the writability of each value's type.
            if let Some(&i) = unwritable.iter().find(|&&i| row[i].is_some()) {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "writing values of type %s is not supported yet",
                    cat.typ(attrs[i].atttypid)
                        .map_or("?", |t| t.typname.as_str())
                ));
            }
            if let Some(rt) = &trigs {
                let n0 = ctx.session.notices.borrow().len();
                let r = rt.before_row(&ecx, BEFORE, INSERT, None, Some(&mut row), None);
                tag_notices(ctx.session, n0, &rd.wh);
                if !r? {
                    continue;
                }
                if view {
                    let n0 = ctx.session.notices.borrow().len();
                    let r = rt.before_row(&ecx, INSTEAD, INSERT, None, Some(&mut row), None);
                    tag_notices(ctx.session, n0, &rd.wh);
                    r?;
                    processed += 1;
                    prog.set(2, processed as i64);
                    continue;
                }
            }
            if let Some(r) = &router {
                let (leaf, mut lrow) = r.route(&ecx, &row)?;
                if !leaves.iter().any(|l| l.0 == leaf) {
                    leaves.push((leaf, LeafRel::open(&ecx, relid, leaf)?));
                }
                let l = &mut leaves.iter_mut().find(|l| l.0 == leaf).unwrap().1;
                if let Some(rt) = &l.trigs {
                    let n0 = ctx.session.notices.borrow().len();
                    let r = rt.before_row(&ecx, BEFORE, INSERT, None, Some(&mut lrow), None);
                    tag_notices(ctx.session, n0, &rd.wh);
                    if !r? {
                        continue;
                    }
                }
                modify::compute_generated(&ecx, l.rel, l.attrs, &l.gens, &mut lrow)?;
                let rr = modify::to_root(&l.map, &lrow);
                let shown = |e| modify::in_root(&ecx, e, attrs, &rr);
                if l.fdw.is_none() {
                    modify::check_not_null(&ecx, l.rel, l.attrs, &lrow).map_err(shown)?;
                    modify::check_checks(&ecx, l.rel, l.attrs, &l.checks, &lrow).map_err(shown)?;
                }
                let tid = match &mut l.fdw {
                    Some(f) => {
                        let batched = f.batched();
                        let res = f.exec(&ecx, crate::nodes::CmdType::Insert, None, &lrow);
                        if res
                            .map_err(|e| foreign_error(e, &rd.wh, batched))?
                            .is_none()
                        {
                            continue;
                        }
                        // matches commands/trigger.c ExecARInsertTriggers
                        if trigs.as_ref().is_some_and(|rt| rt.wants_transition(INSERT)) {
                            return Err(error!(
                                sqlstate::FEATURE_NOT_SUPPORTED,
                                "cannot collect transition tuples from child foreign tables"
                            ));
                        }
                        (u32::MAX, 0)
                    }
                    None => {
                        let tid = heapam::insert(ctx.xact, l.loc, &l.desc, &lrow)?;
                        ecx.stat(|s, n| s.count_insert(leaf, n, 1));
                        tid
                    }
                };
                if !l.indexes.is_empty() {
                    rd.wh.show_line = false;
                    crate::indexcmds::insert_entries(&ecx, l.loc, &l.indexes, &lrow, tid)?;
                }
                if let Some(rt) = &l.trigs {
                    after.add(
                        &ecx,
                        rt,
                        ROW,
                        INSERT,
                        None,
                        Some(&lrow),
                        None,
                        (None, Some(tid)),
                    )?;
                }
                if let Some(rt) = &trigs {
                    after.capture(rt, INSERT, None, Some(&rr));
                }
                processed += 1;
                prog.set(2, processed as i64);
                continue;
            }
            modify::compute_generated(&ecx, rel, attrs, &gens, &mut row)?;
            if let Some(f) = &mut fdw {
                // ExecForeignInsert: AFTER ROW triggers see the row the
                // wrapper returns (the remote's, after its triggers)
                let batched = f.batched();
                let res = f.exec(&ecx, crate::nodes::CmdType::Insert, None, &row);
                if let Some(row) = res.map_err(|e| foreign_error(e, &rd.wh, batched))? {
                    if let Some(rt) = &trigs {
                        after.add(&ecx, rt, ROW, INSERT, None, Some(&row), None, (None, None))?;
                        after.capture(rt, INSERT, None, Some(&row));
                    }
                    processed += 1;
                    prog.set(2, processed as i64);
                }
                continue;
            }
            modify::check_not_null(&ecx, rel, attrs, &row)?;
            modify::check_checks(&ecx, rel, attrs, &checks, &row)?;
            let loc = loc.unwrap();
            if let Some(c) = &own_check
                && c.eval(&row, &ecx, None)?.is_some_and(|v| !v.as_bool())
            {
                return Err(modify::partition_error(&ecx, rel, attrs, &row)?);
            }
            if multi {
                // CopyMultiInsertInfoStore: bufferedBytes counts the input line
                pend_bytes += if binary { 0 } else { rd.inp.line.len() };
                pend.push(row);
                pend_lines.push(rd.inp.lineno);
                if pend.len() >= 1000 || pend_bytes >= 65535 {
                    flush!();
                }
                continue;
            }
            let tid = heapam::insert_bulk(ctx.xact, loc, &desc, &row, &mut bi)?;
            after_insert!(row, tid);
        }
        rd.wh.show_line = false;
        flush!();
        Ok(())
    })();
    let ended = result.and_then(|()| {
        // EndForeignInsert
        // (a batch's last rows go here)
        let end = |f: &mut Box<dyn crate::fdw::ForeignModifyState>| {
            let batched = f.batched();
            f.end(&ecx).map_err(|e| match batched {
                true => foreign_error(e, &rd.wh, true),
                false => e,
            })
        };
        for f in leaves.iter_mut().filter_map(|l| l.1.fdw.as_mut()) {
            end(f)?;
        }
        fdw.as_mut().map_or(Ok(()), end)
    });
    let result = ended;
    let wait = rd.wait_program();
    if let Err(mut e) = result {
        if e.context.is_none() && e.code != sqlstate::QUERY_CANCELED {
            e.context = Some(rd.wh.context());
        }
        return Err(e);
    }
    if let Some(st) = wait {
        return Err(program_failed(stmt.filename.as_deref().unwrap_or(""), st));
    }
    if let Some(rt) = &trigs {
        after.add(&ecx, rt, 0, INSERT, None, None, None, (None, None))?;
    }
    prog.set(0, rd.inp.bytes as i64);
    after.fire(&ecx)?;
    notices.append(&mut rd.notices);
    if let Some(n) = skipped_notice(o, rd.num_errors) {
        notices.push(n);
    }
    Ok(processed)
}

/// The NOTICE of rows skipped (or columns set to null) after a COPY FROM
/// or a file_fdw scan.
fn skipped_notice(o: &Opts, num_errors: u64) -> Option<PgError> {
    (num_errors > 0 && o.log_verbosity >= 1).then(|| match (o.on_error, num_errors) {
        (OnError::Ignore, 1) => report!(
            Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            "%llu row was skipped due to data type incompatibility",
            num_errors
        ),
        (OnError::Ignore, _) => report!(
            Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            "%llu rows were skipped due to data type incompatibility",
            num_errors
        ),
        (_, 1) => report!(
            Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            "in %llu row, columns were set to null due to data type incompatibility",
            num_errors
        ),
        _ => report!(
            Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            "in %llu rows, columns were set to null due to data type incompatibility",
            num_errors
        ),
    })
}

/// ON_ERROR handling after an input function failed (copyfromparse.c).
fn soft_error(
    o: &Opts,
    wh: &Where,
    num_errors: &mut u64,
    row_erroneous: &mut bool,
    notices: &mut Vec<PgError>,
) {
    if o.on_error == OnError::Ignore {
        *num_errors += 1;
    } else if !*row_erroneous {
        *row_erroneous = true;
        *num_errors += 1;
    }
    if o.log_verbosity >= 2 {
        // relname_only: the context is just the relation.
        let rel = wh.rel.clone();
        let (name, lineno) = (wh.attname.clone().unwrap_or_default(), wh.lineno);
        let mut n = match (&wh.attval, o.on_error) {
            (Some(v), OnError::Ignore) => report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "skipping row due to data type incompatibility at line %llu for column \"%s\": \"%s\"",
                lineno,
                name,
                limit_len(v)
            ),
            (Some(v), _) => report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "setting to null due to data type incompatibility at line %llu for column \"%s\": \"%s\"",
                lineno,
                name,
                limit_len(v)
            ),
            (None, _) => report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "skipping row due to data type incompatibility at line %llu for column \"%s\": null input",
                lineno,
                name
            ),
        };
        n.context = Some(Msg {
            id: "COPY %s",
            args: errors::args![rel],
        });
        notices.push(n);
    }
}

/// A partition COPY routes rows to (its `ResultRelInfo`).
struct LeafRel<'c> {
    rel: &'c PgClass,
    attrs: &'c [PgAttribute],
    desc: Vec<Attr>,
    loc: storage::RelFileLocator,
    checks: Vec<(String, ExprState)>,
    gens: Vec<(usize, ExprState)>,
    indexes: Vec<crate::indexcmds::IndexInfo>,
    trigs: Option<std::rc::Rc<crate::trigger::RelTriggers>>,
    /// Per root column: this partition's attnum.
    map: Vec<i16>,
    /// A foreign partition's wrapper (`BeginForeignInsert`).
    fdw: Option<Box<dyn crate::fdw::ForeignModifyState>>,
}

impl<'c> LeafRel<'c> {
    fn open(cx: &ExecCx<'c>, root: storage::Oid, relid: storage::Oid) -> Result<LeafRel<'c>> {
        let cat = cx.io.cat;
        let rel = cat.rel(relid).unwrap();
        let foreign = rel.relkind == b'f';
        if !foreign {
            modify::check_writable(rel)?;
        }
        let attrs = cat.columns(relid);
        let loc = match foreign {
            true => storage::RelFileLocator {
                spc: 0,
                db: 0,
                rel: 0,
                backend: None,
            },
            false => cat.locator(cx.cluster, relid)?,
        };
        if !foreign {
            modify::note_fillfactor(cx.xact, loc, rel);
            cat.open_toast(cx.xact, loc, relid)?;
        }
        Ok(LeafRel {
            rel,
            attrs,
            desc: attrs.iter().map(PgAttribute::attr).collect(),
            loc,
            checks: modify::check_constraints(cx, rel, attrs)?,
            gens: modify::stored_generated(cx, relid, attrs)?,
            indexes: match foreign {
                true => Vec::new(),
                false => crate::indexcmds::open_indexes_as(cx, relid)?,
            },
            trigs: crate::trigger::RelTriggers::load(cx, relid)?,
            map: crate::plan::inherit::translation(cat, root, relid)?,
            fdw: match foreign {
                true => Some(crate::fdw::begin_insert(cx, relid, false)?),
                false => None,
            },
        })
    }
}

fn modify_checks(
    cx: &ExecCx,
    rel: &PgClass,
    attrs: &[PgAttribute],
) -> Result<Vec<(String, ExprState)>> {
    modify::check_constraints(cx, rel, attrs)
}

fn cancel_check(ctx: &QueryCtx) -> Result<()> {
    if ctx.cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(error!(
            sqlstate::QUERY_CANCELED,
            "canceling statement due to user request"
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------
// COPY TO

enum Sink<'a> {
    Fe(&'a mut dyn Frontend),
    File(std::io::BufWriter<std::fs::File>),
    Prog(std::process::Child),
}

impl Sink<'_> {
    fn send(&mut self, prog: &crate::pgstat::Progress, data: &[u8]) -> Result<()> {
        prog.add(0, data.len() as i64);
        match self {
            Sink::Fe(fe) => fe.copy_out_data(data),
            Sink::File(f) => f.write_all(data).map_err(|e| {
                error!(
                    file_code(&e),
                    "could not write to COPY file: %m",
                    strerror(&e)
                )
            }),
            Sink::Prog(c) => c.stdin.as_mut().unwrap().write_all(data).map_err(|e| {
                error!(
                    file_code(&e),
                    "could not write to COPY program: %m",
                    strerror(&e)
                )
            }),
        }
    }
}

/// `CopyAttributeOutText`.
fn out_text(s: &str, delim: u8, out: &mut Vec<u8>) {
    for &c in s.as_bytes() {
        if c < 0x20 {
            let e = match c {
                8 => b'b',
                12 => b'f',
                b'\n' => b'n',
                b'\r' => b'r',
                b'\t' => b't',
                11 => b'v',
                _ if c == delim => c,
                _ => {
                    out.push(c);
                    continue;
                }
            };
            out.push(b'\\');
            out.push(e);
        } else {
            if c == b'\\' || c == delim {
                out.push(b'\\');
            }
            out.push(c);
        }
    }
}

/// `CopyAttributeOutCSV`.
fn out_csv(s: &str, o: &Opts, mut use_quote: bool, single_attr: bool, out: &mut Vec<u8>) {
    if !use_quote && s == o.null_print {
        use_quote = true;
    }
    if !use_quote {
        use_quote = if single_attr && s == "\\." {
            true
        } else {
            s.bytes()
                .any(|c| c == o.delim || c == o.quote || c == b'\n' || c == b'\r')
        };
    }
    if use_quote {
        out.push(o.quote);
        for &c in s.as_bytes() {
            if c == o.quote || c == o.escape {
                out.push(o.escape);
            }
            out.push(c);
        }
        out.push(o.quote);
    } else {
        out.extend_from_slice(s.as_bytes());
    }
}

/// `escape_json`.
fn json_str(s: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    for ch in s.chars() {
        match ch {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\u{8}' => out.extend_from_slice(b"\\b"),
            '\u{c}' => out.extend_from_slice(b"\\f"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            c if (c as u32) < 0x20 => {
                out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes())
            }
            c => out.extend_from_slice(c.to_string().as_bytes()),
        }
    }
    out.push(b'"');
}

/// `composite_to_json` for one row of text values: each through the
/// column type's input function and `datum_to_json` (arrays, composites,
/// timestamps and the rest as `to_json` makes them).
fn json_row(
    io: &IoCx,
    names: &[String],
    types: &[storage::Oid],
    row: &[Option<String>],
    out: &mut Vec<u8>,
) -> Result<()> {
    out.push(b'{');
    for (i, (n, v)) in names.iter().zip(row).enumerate() {
        if i > 0 {
            out.push(b',');
        }
        json_str(n, out);
        out.push(b':');
        let Some(v) = v else {
            out.extend_from_slice(b"null");
            continue;
        };
        // ponytail: a type with no input function here is sent as a string.
        match typeio::input(io, types[i], v, -1) {
            Ok(d) => {
                let h = crate::exec::jsonfuncs::Hooks(io);
                out.extend_from_slice(types::json::to_json(&d, types[i], &h)?.as_bytes());
            }
            Err(_) => json_str(v, out),
        }
    }
    out.push(b'}');
    Ok(())
}

fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn copy_to(
    cx: &Cx,
    ctx: &QueryCtx,
    stmt: &CopyStmt,
    o: &Opts,
    fe: &mut dyn Frontend,
) -> Result<u64> {
    let cat = ctx.catalog;
    // The rows as text, from the relation or the query.
    let mut progress_rel = 0;
    let (names, prep, no_cols, force_quote, types) = if let Some(rv) = &stmt.relation {
        let mut ps = ParseState::new(cx);
        let nsitem = ps.add_relation(&RangeVar {
            location: -1,
            ..rv.clone()
        })?;
        let RteKind::Relation { relid, .. } = ps.rtable[nsitem.rtindex - 1].kind else {
            unreachable!()
        };
        progress_rel = relid;
        let rel = cat.rel(relid).unwrap();
        let name = &rel.relname;
        match rel.relkind {
            b'r' => {}
            b'p' => {
                // matches src/backend/commands/copyto.c BeginCopyTo
                let foreign = (cat.find_all_inheritors(relid).into_iter())
                    .filter_map(|c| cat.rel(c))
                    .find(|c| c.relkind == b'f');
                if let Some(c) = foreign {
                    return Err(error!(
                        sqlstate::WRONG_OBJECT_TYPE,
                        "cannot copy from foreign table \"%s\"",
                        c.relname.clone()
                    )
                    .detail(
                        "Partition \"%s\" is a foreign table in partitioned table \"%s\".",
                        errors::args![c.relname.clone(), name.clone()],
                    )
                    .hint("Try the COPY (SELECT ...) TO variant.", errors::args![]));
                }
                // unlogged partitions are inaccessible during recovery
                let unlogged = (cat.find_all_inheritors(relid).into_iter())
                    .filter_map(|c| cat.rel(c))
                    .find(|c| c.relpersistence == b'u');
                if let Some(c) = unlogged
                    && ctx.xact.cluster().in_recovery()
                {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot access temporary or unlogged relations during recovery"
                    )
                    .detail(
                        "Partition \"%s\" is an unlogged table in partitioned table \"%s\".",
                        errors::args![c.relname.clone(), name.clone()],
                    ));
                }
            }
            b'v' => {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "cannot copy from view \"%s\"", name
                )
                .hint("Try the COPY (SELECT ...) TO variant.", errors::args![]));
            }
            b'm' => {
                // matches src/backend/commands/copyto.c BeginCopyTo
                if !rel.relispopulated {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot copy from unpopulated materialized view \"%s\"", name
                    )
                    .hint(
                        "Use the REFRESH MATERIALIZED VIEW command.",
                        errors::args![],
                    ));
                }
            }
            b'f' => {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "cannot copy from foreign table \"%s\"", name
                )
                .hint("Try the COPY (SELECT ...) TO variant.", errors::args![]));
            }
            b'S' => {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "cannot copy from sequence \"%s\"", name
                ));
            }
            _ => {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "cannot copy from non-table relation \"%s\"", name
                ));
            }
        }
        let attrs = cat.columns(relid);
        let attnums = get_attnums(attrs, name, &stmt.attlist)?;
        let fq = force_flags(&o.force_quote, "FORCE_QUOTE", attrs, &attnums)?;
        let nsp = cat
            .namespace(rel.relnamespace)
            .map_or("", |n| n.nspname.as_str());
        let cols: Vec<String> = attnums
            .iter()
            .map(|&i| quote_ident(&attrs[i].attname))
            .collect();
        let sql = format!(
            "SELECT {} FROM {}{}.{}",
            if cols.is_empty() {
                "1".into()
            } else {
                cols.join(",")
            },
            if rel.relkind == b'p' { "" } else { "ONLY " },
            quote_ident(nsp),
            quote_ident(name)
        );
        // DoCopy checks permissions before row-level security
        crate::aclchk::check_select_cols(ctx, relid, attnums.iter().map(|&i| attrs[i].attnum))?;
        let mut notices = Vec::new();
        let mut raws = parser::raw_parser(&sql, Default::default(), &mut notices)?;
        let prep = crate::prepare(&sql, &raws.remove(0), ctx)?;
        let names = attnums.iter().map(|&i| attrs[i].attname.clone()).collect();
        let types: Vec<storage::Oid> = attnums.iter().map(|&i| attrs[i].atttypid).collect();
        let fq: Vec<bool> = attnums.iter().map(|&i| fq[i]).collect();
        (names, prep, attnums.is_empty(), fq, types)
    } else {
        let q = stmt.query.as_ref().unwrap();
        // (BeginCopyTo: the COPY statement's place in the string)
        let (stmt_location, stmt_len) = ctx.session.stmt_span.get();
        let raw = RawStmt {
            stmt: (**q).clone(),
            stmt_location,
            stmt_len,
        };
        if matches!(&raw.stmt, Stmt::CreateTableAs(_))
            || crate::tablecmds::select_into(&raw.stmt).is_some()
        {
            // matches src/backend/commands/copyto.c BeginCopy
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "COPY (SELECT INTO) is not supported"
            ));
        }
        if !crate::handles(&raw.stmt) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "COPY query must not be a utility command"
            ));
        }
        if matches!(
            raw.stmt,
            Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_) | Stmt::Merge(_)
        ) {
            let acx = Cx {
                cat: ctx.catalog,
                sp: ctx.search_path,
                dt: ctx.dt,
                sql: cx.sql,
                params: None,
                warnings: Default::default(),
                opened: Default::default(),
            };
            let q = crate::analyze::analyze(&acx, &raw.stmt)?;
            crate::rewrite::copy_rule_check(ctx.catalog, ctx.search_path, q)?;
        }
        let p = crate::prepare(cx.sql, &raw, ctx)?;
        let Some(cols) = p.columns() else {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "COPY query must have a RETURNING clause"
            ));
        };
        let names: Vec<String> = cols.iter().map(|c| c.name.clone()).collect();
        let types: Vec<storage::Oid> = cols.iter().map(|c| c.type_oid).collect();
        let fq = force_flags_query(&o.force_quote, &names)?;
        (names, p, false, fq, types)
    };
    let csv = o.format == Fmt::Csv;
    let binary = o.format == Fmt::Binary;
    let json = o.format == Fmt::Json;
    crate::aclchk::check(ctx, &prep.perms)?;
    let mut sink = match &stmt.filename {
        None => {
            fe.copy_out_start(binary, if json { 1 } else { names.len() })?;
            Sink::Fe(fe)
        }
        Some(f) if stmt.is_program => Sink::Prog(spawn_program(f, true)?),
        Some(f) => {
            if !std::path::Path::new(f).is_absolute() {
                return Err(error!(
                    sqlstate::INVALID_NAME,
                    "relative path not allowed for COPY to file"
                ));
            }
            let file = std::fs::File::create(f).map_err(|e| {
                let mut err = error!(
                    file_code(&e),
                    "could not open file \"%s\" for writing: %m",
                    f,
                    strerror(&e)
                );
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                ) {
                    err = err.hint(HINT_FILE_TO, errors::args![]);
                }
                err
            })?;
            if file.metadata().is_ok_and(|m| m.is_dir()) {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is a directory", f
                ));
            }
            Sink::File(std::io::BufWriter::new(file))
        }
    };
    // DoCopyTo: the output functions after the copy began (the client
    // sees CopyOutResponse first)
    if binary {
        for &t in &types {
            bin_support(cat, t, true)?;
        }
    }
    let prog = crate::pgstat::Progress::start(
        &ctx.session.stats_hub,
        ctx.session.backend_pid,
        crate::pgstat::ProgressCommand::Copy,
        progress_rel,
    );
    prog.set(4, 2);
    prog.set(
        5,
        match (stmt.filename.as_ref(), stmt.is_program) {
            (None, _) => 3,
            (Some(_), true) => 2,
            (Some(_), false) => 1,
        },
    );
    let single = names.len() == 1;
    let mut line = Vec::new();
    if json && o.force_array {
        sink.send(&prog, b"[\n")?;
    }
    if o.header.lines > 0 {
        for (i, n) in names.iter().enumerate() {
            if i > 0 {
                line.push(o.delim);
            }
            if csv {
                out_csv(n, o, false, single, &mut line);
            } else {
                out_text(n, o.delim, &mut line);
            }
        }
        line.push(b'\n');
        if let Some(enc) = o.conv {
            line = types::mb::from_utf8(enc, &line)?;
        }
        sink.send(&prog, &line)?;
    }
    let mut count = 0u64;
    // The binary header goes out with the first row (or the trailer).
    let mut bin_head = binary;
    let bcx = bare_cx(ctx);
    let mut emit = |r: &[Option<String>], raised: Vec<PgError>| -> Result<()> {
        cancel_check(ctx)?;
        // what the query raised so far goes out before its next row
        if let Sink::Fe(fe) = &mut sink {
            for n in &raised {
                fe.notice(n);
            }
        }
        line.clear();
        if binary {
            if std::mem::take(&mut bin_head) {
                line.extend_from_slice(BINARY_SIGNATURE);
                line.extend_from_slice(&[0; 8]);
            }
            line.extend_from_slice(&(r.len() as i16).to_be_bytes());
            for (v, &t) in r.iter().zip(&types) {
                match v {
                    None => line.extend_from_slice(&(-1i32).to_be_bytes()),
                    Some(s) => {
                        let d = typeio::input(&bcx.io, t, s, -1)?;
                        let b = bin_send(&bcx.io, cat.base_type(t), &d)?;
                        line.extend_from_slice(&(b.len() as i32).to_be_bytes());
                        line.extend_from_slice(&b);
                    }
                }
            }
            sink.send(&prog, &line)?;
            count += 1;
            prog.set(2, count as i64);
            return Ok(());
        }
        if json {
            if o.force_array {
                line.push(if count == 0 { b' ' } else { b',' });
            }
            json_row(&bcx.io, &names, &types, r, &mut line)?;
            line.push(b'\n');
            if let Some(enc) = o.conv {
                line = types::mb::from_utf8(enc, &line)?;
            }
            sink.send(&prog, &line)?;
            count += 1;
            prog.set(2, count as i64);
            return Ok(());
        }
        for (i, v) in r.iter().enumerate() {
            if i > 0 {
                line.push(o.delim);
            }
            match v {
                None => line.extend_from_slice(o.null_print.as_bytes()),
                Some(s) if csv => out_csv(s, o, force_quote[i], single, &mut line),
                Some(s) => out_text(s, o.delim, &mut line),
            }
        }
        line.push(b'\n');
        if let Some(enc) = o.conv {
            line = types::mb::from_utf8(enc, &line)?;
        }
        sink.send(&prog, &line)?;
        count += 1;
        prog.set(2, count as i64);
        Ok(())
    };
    let (_, late) = crate::execute_copy(&prep, ctx, &mut |r, mine| {
        let mut raised = std::mem::take(&mut *ctx.session.notices.borrow_mut());
        raised.splice(0..0, mine);
        if no_cols {
            emit(&[], raised)
        } else {
            emit(&r, raised)
        }
    })?;
    // raised after the last row (AFTER triggers)
    if let Sink::Fe(fe) = &mut sink {
        for n in &late {
            fe.notice(n);
        }
    }
    if json && o.force_array {
        sink.send(&prog, b"]\n")?;
    }
    if binary {
        line.clear();
        if bin_head {
            line.extend_from_slice(BINARY_SIGNATURE);
            line.extend_from_slice(&[0; 8]);
        }
        line.extend_from_slice(&(-1i16).to_be_bytes());
        sink.send(&prog, &line)?;
    }
    match sink {
        Sink::Fe(fe) => fe.copy_out_end()?,
        Sink::File(mut f) => f.flush().map_err(|e| {
            error!(
                file_code(&e),
                "could not write to COPY file: %m",
                strerror(&e)
            )
        })?,
        Sink::Prog(mut c) => {
            drop(c.stdin.take());
            let st = c.wait().map_err(|e| {
                error!(
                    sqlstate::IO_ERROR,
                    "could not close pipe to external command: %m",
                    strerror(&e)
                )
            })?;
            if !st.success() {
                return Err(program_failed(stmt.filename.as_deref().unwrap_or(""), st));
            }
        }
    }
    Ok(count)
}

// --- binary format (copyfromparse.c, copyto.c) -------------------------

const BINARY_SIGNATURE: &[u8; 11] = b"PGCOPY\n\xff\r\n\0";

fn type_name(cat: &catalog::CatalogSnapshot, typ: storage::Oid) -> String {
    cat.typ(typ).map_or(typ.to_string(), |t| t.typname.clone())
}

/// The element type when `typ` is a true array (`array_in`/`array_out`).
fn array_elem(cat: &catalog::CatalogSnapshot, typ: storage::Oid) -> Option<storage::Oid> {
    let t = cat.typ(cat.base_type(typ))?;
    (t.typelem != 0 && cat.proc(t.typinput).is_some_and(|p| p.prosrc == "array_in"))
        .then_some(t.typelem)
}

/// int2vector and oidvector send and receive like arrays of their element type.
fn vector_elem(typ: storage::Oid) -> Option<storage::Oid> {
    match typ {
        22 => Some(21),
        30 => Some(26),
        _ => None,
    }
}

/// Types sent as rows (`record_send`) or enum labels.
fn is_row(cat: &catalog::CatalogSnapshot, typ: storage::Oid) -> bool {
    typ == catalog::pseudo::RECORD || cat.typ(typ).is_some_and(|t| t.typtype == b'c')
}

fn is_enum(cat: &catalog::CatalogSnapshot, typ: storage::Oid) -> bool {
    cat.typ(typ).is_some_and(|t| t.typtype == b'e')
}

/// The subtype when `typ` is a range or multirange type.
fn range_sub(cat: &catalog::CatalogSnapshot, typ: storage::Oid) -> Option<storage::Oid> {
    match cat.typ(typ)?.typtype {
        b'r' => cat.range(typ).map(|r| r.rngsubtype),
        b'm' => cat
            .range(cat.get_multirange_range(typ))
            .map(|r| r.rngsubtype),
        _ => None,
    }
}

/// `getTypeBinaryOutputInfo`/`getTypeBinaryInputInfo`: whether `typ` has
/// the send (`out`) or receive function.
// ponytail: built-in scalar types, arrays of them and the OID aliases;
// composites, ranges and enums have no binary I/O here yet.
fn bin_support(cat: &catalog::CatalogSnapshot, typ: storage::Oid, out: bool) -> Result<()> {
    // (a type made without RECEIVE/SEND borrows only a built-in's text I/O)
    let none = (cat.typ(cat.base_type(typ))).is_some_and(|t| match out {
        true => t.typsend == 0,
        false => t.typreceive == 0,
    });
    if !none && (cat.type_io(typ).is_some() || crate::is_alias_type(typ)) {
        return Ok(());
    }
    if let Some(e) = array_elem(cat, typ) {
        return bin_support(cat, e, out);
    }
    let b = cat.base_type(typ);
    if let Some(r) = range_sub(cat, b) {
        return bin_support(cat, r, out);
    }
    // ponytail: no record_recv, so composites and record only send
    if vector_elem(b).is_some() || is_enum(cat, b) || (out && is_row(cat, b)) {
        return Ok(());
    }
    Err(if out {
        error!(
            sqlstate::UNDEFINED_FUNCTION,
            "no binary output function available for type %s",
            type_name(cat, typ)
        )
    } else {
        error!(
            sqlstate::UNDEFINED_FUNCTION,
            "no binary input function available for type %s",
            type_name(cat, typ)
        )
    })
}

/// `typsend` of a value.
pub(crate) fn bin_send(cx: &IoCx, typ: storage::Oid, d: &types::Datum) -> Result<Vec<u8>> {
    if let Some(io) = cx.cat.type_io(typ) {
        return Ok((io.send)(d));
    }
    if crate::is_alias_type(typ) {
        return Ok(d.as_oid().to_be_bytes().to_vec());
    }
    let bt = cx.cat.base_type(typ);
    if is_row(cx.cat, bt) {
        return crate::exec::sysviewfuncs::record_send(cx, d);
    }
    // matches enum.c enum_send: the label
    if is_enum(cx.cat, bt) {
        return Ok(typeio::output(cx, bt, d)?.into_bytes());
    }
    if let Some(elem) = vector_elem(bt) {
        let e = typeio::elem_info(cx.cat, elem)?;
        return types::array::array_send(d.as_bytes(), &e, &mut |v| bin_send(cx, elem, v));
    }
    // matches rangetypes.c range_send, multirangetypes.c multirange_send
    if let Some(sub) = range_sub(cx.cat, cx.cat.base_type(typ)) {
        let bt = cx.cat.base_type(typ);
        let multi = cx.cat.typ(bt).is_some_and(|t| t.typtype == b'm');
        let rt = if multi {
            cx.cat.get_multirange_range(bt)
        } else {
            bt
        };
        let rc = crate::exec::rangefuncs::range_cx(cx.cat, rt)?;
        let info = rc.info();
        let mut one = |v: &types::Datum| {
            types::range::range_send(v.as_bytes(), &info, &mut |x| bin_send(cx, sub, x))
        };
        return if multi {
            types::multirange::multirange_send(d.as_bytes(), &info, &mut one)
        } else {
            one(d)
        };
    }
    let elem = array_elem(cx.cat, typ).ok_or_else(|| {
        error!(
            sqlstate::UNDEFINED_FUNCTION,
            "no binary output function available for type %s",
            type_name(cx.cat, typ)
        )
    })?;
    let e = typeio::elem_info(cx.cat, elem)?;
    types::array::array_send(d.as_bytes(), &e, &mut |v| bin_send(cx, elem, v))
}

/// `typreceive` from `buf`, then the domain's constraints.
pub(crate) fn bin_recv(
    cx: &IoCx,
    typ: storage::Oid,
    typmod: i32,
    buf: &mut &[u8],
) -> Result<types::Datum> {
    let d = if let Some(io) = cx.cat.type_io(typ) {
        (io.recv)(buf, typmod)?
    } else if crate::is_alias_type(typ) {
        let Some((b, rest)) = buf.split_first_chunk::<4>() else {
            return Err(error!(
                sqlstate::PROTOCOL_VIOLATION,
                "insufficient data left in message"
            ));
        };
        *buf = rest;
        types::Datum::from_oid(u32::from_be_bytes(*b))
    } else if is_enum(cx.cat, cx.cat.base_type(typ)) {
        // matches enum.c enum_recv: a label
        let bt = cx.cat.base_type(typ);
        let s = std::mem::take(buf);
        // ponytail: assumes a UTF8 server encoding
        let label = String::from_utf8_lossy(s);
        crate::exec::rangefuncs::enum_input(cx, bt, &label)?
    } else if let Some(elem) = vector_elem(cx.cat.base_type(typ)) {
        let e = typeio::elem_info(cx.cat, elem)?;
        types::array::array_recv(buf, &e, &mut |b| bin_recv(cx, elem, typmod, b), &|o| {
            type_name(cx.cat, o)
        })?
    } else if let Some(sub) = range_sub(cx.cat, cx.cat.base_type(typ)) {
        // matches rangetypes.c range_recv, multirangetypes.c multirange_recv
        let bt = cx.cat.base_type(typ);
        let multi = cx.cat.typ(bt).is_some_and(|t| t.typtype == b'm');
        let rt = if multi {
            cx.cat.get_multirange_range(bt)
        } else {
            bt
        };
        let rc = crate::exec::rangefuncs::range_cx(cx.cat, rt)?;
        let info = rc.info();
        let mut one =
            |b: &mut &[u8]| types::range::range_recv(b, &info, &mut |x| bin_recv(cx, sub, -1, x));
        if multi {
            types::multirange::multirange_recv(buf, bt, &info, &mut one)?
        } else {
            one(buf)?
        }
    } else {
        let elem = array_elem(cx.cat, typ).ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_FUNCTION,
                "no binary input function available for type %s",
                type_name(cx.cat, typ)
            )
        })?;
        let e = typeio::elem_info(cx.cat, elem)?;
        types::array::array_recv(buf, &e, &mut |b| bin_recv(cx, elem, typmod, b), &|o| {
            type_name(cx.cat, o)
        })?
    };
    if cx.cat.typ(typ).is_some_and(|t| t.typtype == b'd') {
        crate::exec::expr::domain_check(cx, typ, Some(d.clone()))?;
    }
    Ok(d)
}

/// A binary Bind parameter (`exec_bind_message`): `typreceive`, which must
/// use up the whole value.
pub(crate) fn bind_recv(cx: &IoCx, typ: storage::Oid, b: &[u8], n: i32) -> Result<types::Datum> {
    let mut buf = b;
    let d = bin_recv(cx, typ, -1, &mut buf)?;
    if !buf.is_empty() {
        return Err(error!(
            sqlstate::INVALID_BINARY_REPRESENTATION,
            "incorrect binary data format in bind parameter %d", n
        ));
    }
    Ok(d)
}

/// `bin_recv` that must use up the field (`incorrect binary data format`).
fn bin_recv_full(cx: &IoCx, typ: storage::Oid, typmod: i32, b: &[u8]) -> Result<types::Datum> {
    let mut buf = b;
    let d = bin_recv(cx, typ, typmod, &mut buf)?;
    if !buf.is_empty() {
        return Err(error!(
            sqlstate::INVALID_BINARY_REPRESENTATION,
            "incorrect binary data format"
        ));
    }
    Ok(d)
}

/// `ReceiveCopyBinaryHeader`.
fn read_bin_header(inp: &mut Input) -> Result<()> {
    if inp.bin_read(11)? != BINARY_SIGNATURE {
        return Err(error!(
            sqlstate::BAD_COPY_FILE_FORMAT,
            "COPY file signature not recognized"
        ));
    }
    let int32 = |inp: &mut Input| -> Result<Option<i32>> {
        let b = inp.bin_read(4)?;
        Ok((b.len() == 4).then(|| i32::from_be_bytes([b[0], b[1], b[2], b[3]])))
    };
    let Some(mut flags) = int32(inp)? else {
        return Err(error!(
            sqlstate::BAD_COPY_FILE_FORMAT,
            "invalid COPY file header (missing flags)"
        ));
    };
    if flags & (1 << 16) != 0 {
        return Err(error!(
            sqlstate::BAD_COPY_FILE_FORMAT,
            "invalid COPY file header (WITH OIDS)"
        ));
    }
    flags &= !(1 << 16);
    if flags >> 16 != 0 {
        return Err(error!(
            sqlstate::BAD_COPY_FILE_FORMAT,
            "unrecognized critical flags in COPY file header"
        ));
    }
    let len = match int32(inp)? {
        Some(l) if l >= 0 => l as usize,
        _ => {
            return Err(error!(
                sqlstate::BAD_COPY_FILE_FORMAT,
                "invalid COPY file header (missing length)"
            ));
        }
    };
    if inp.bin_read(len)?.len() != len {
        return Err(error!(
            sqlstate::BAD_COPY_FILE_FORMAT,
            "invalid COPY file header (wrong length)"
        ));
    }
    Ok(())
}

/// `CopyReadBinaryAttribute`'s framing: one field's bytes, `Null` for -1.
fn read_bin_field(inp: &mut Input, buf: &mut Vec<u8>) -> Result<Field> {
    let eof = || {
        error!(
            sqlstate::BAD_COPY_FILE_FORMAT,
            "unexpected EOF in COPY data"
        )
    };
    let b = inp.bin_read(4)?;
    if b.len() != 4 {
        return Err(eof());
    }
    let n = i32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    if n == -1 {
        return Ok(Field::Null);
    }
    if n < 0 {
        return Err(error!(sqlstate::BAD_COPY_FILE_FORMAT, "invalid field size"));
    }
    let v = inp.bin_read(n as usize)?;
    if v.len() != n as usize {
        return Err(eof());
    }
    *buf = v;
    Ok(Field::Val(0, n as usize))
}

fn force_flags_query(sel: &ColSel, names: &[String]) -> Result<Vec<bool>> {
    Ok(match sel {
        ColSel::None => vec![false; names.len()],
        ColSel::All => vec![true; names.len()],
        ColSel::List(l) => {
            let mut f = vec![false; names.len()];
            for n in l {
                match names.iter().position(|x| x == n) {
                    Some(i) => f[i] = true,
                    None => {
                        return Err(error!(
                            sqlstate::INVALID_COLUMN_REFERENCE,
                            "%s column \"%s\" not referenced by COPY", "FORCE_QUOTE", n
                        ));
                    }
                }
            }
            f
        }
    })
}

/// Whether [`run`] runs `stmt`.
pub fn handles(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Copy(_))
}

/// `DoCopy`: run a COPY statement. Notices come back in the result.
pub fn run(
    sql: &str,
    stmt: &CopyStmt,
    ctx: &QueryCtx,
    fe: &mut dyn Frontend,
) -> Result<UtilityResult> {
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    check_file_privs(stmt, ctx)?;
    let mut o = process_options(Some(&cx), stmt.is_from, &stmt.options)?;
    o.db = {
        let g = ctx.guc.guc();
        db_check(
            g.str("server_encoding"),
            o.encoding.as_deref().unwrap_or(g.str("client_encoding")),
        )
    };
    if o.encoding.is_none() {
        // the file is in the client encoding
        let e = catalog::encoding_by_name(ctx.guc.guc().str("client_encoding"));
        if e > 0 && e != 6 && types::mb::supported(catalog::encoding_name(e)) {
            o.conv = Some(catalog::encoding_name(e));
        }
    }
    let mut notices = Vec::new();
    let n = match (&stmt.relation, stmt.is_from) {
        (Some(rv), true) => copy_from(&cx, ctx, stmt, rv, &o, fe, &mut notices)?,
        _ => copy_to(&cx, ctx, stmt, &o, fe)?,
    };
    Ok(UtilityResult {
        tag: format!("COPY {n}"),
        catalog: None,
        notices,
        rows: None,
    })
}
