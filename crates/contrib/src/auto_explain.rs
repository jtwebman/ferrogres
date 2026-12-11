//! contrib/auto_explain: log the plans of slow statements.
//!
//! ponytail: only top-level statements reach the executor hooks (SPI and
//! SQL-function statements don't, so log_nested_statements has no
//! effect); no query parameters (log_parameter_max_length); no JIT
//! summary.

use ext::hooks::{
    ExecutorHook, ExplainFormat, ExplainOptions, GucCheck, GucCheckError, GucContext, GucDef,
    GucEnumOption, GucKind, GucUnit, InstrumentOptions, OptionValue, QueryDesc,
};
use ext::{Cx, Error, Level, Library, Result, args, sqlstate};

pub const LIBRARY: Library = Library {
    name: "auto_explain",
    register: |r| {
        for g in &GUCS {
            r.guc(g);
        }
        r.reserve_guc_prefix("auto_explain");
        r.executor_hook(&AUTO_EXPLAIN);
    },
};

const fn def(name: &'static str, short_desc: &'static str, kind: GucKind) -> GucDef {
    GucDef {
        name,
        short_desc,
        long_desc: None,
        context: GucContext::Suset,
        unit: GucUnit::None,
        flags: 0,
        kind,
    }
}

const fn boolean(name: &'static str, short_desc: &'static str, boot: bool) -> GucDef {
    def(name, short_desc, GucKind::Bool { boot })
}

const fn opt(name: &'static str, val: i32, hidden: bool) -> GucEnumOption {
    GucEnumOption { name, val, hidden }
}

// elog.h levels (loglevel_options)
const DEBUG5: i32 = 10;
const DEBUG4: i32 = 11;
const DEBUG3: i32 = 12;
const DEBUG2: i32 = 13;
const DEBUG1: i32 = 14;
const LOG: i32 = 15;
const INFO: i32 = 17;
const NOTICE: i32 = 18;
const WARNING: i32 = 19;

// matches contrib/auto_explain/auto_explain.c _PG_init
static GUCS: [GucDef; 15] = [
    GucDef {
        long_desc: Some("-1 disables logging plans. 0 means log all plans."),
        unit: GucUnit::Ms,
        flags: 0,
        ..def(
            "auto_explain.log_min_duration",
            "Sets the minimum execution time above which plans will be logged.",
            GucKind::Int {
                boot: -1,
                min: -1,
                max: i32::MAX,
            },
        )
    },
    GucDef {
        long_desc: Some("-1 means log values in full."),
        unit: GucUnit::Byte,
        flags: 0,
        ..def(
            "auto_explain.log_parameter_max_length",
            "Sets the maximum length of query parameter values to log.",
            GucKind::Int {
                boot: -1,
                min: -1,
                max: i32::MAX,
            },
        )
    },
    boolean(
        "auto_explain.log_analyze",
        "Use EXPLAIN ANALYZE for plan logging.",
        false,
    ),
    boolean(
        "auto_explain.log_settings",
        "Log modified configuration parameters affecting query planning.",
        false,
    ),
    boolean(
        "auto_explain.log_verbose",
        "Use EXPLAIN VERBOSE for plan logging.",
        false,
    ),
    boolean("auto_explain.log_buffers", "Log buffers usage.", false),
    boolean("auto_explain.log_io", "Log I/O statistics.", false),
    boolean("auto_explain.log_wal", "Log WAL usage.", false),
    GucDef {
        long_desc: Some("This has no effect unless log_analyze is also set."),
        ..boolean(
            "auto_explain.log_triggers",
            "Include trigger statistics in plans.",
            false,
        )
    },
    def(
        "auto_explain.log_format",
        "EXPLAIN format to be used for plan logging.",
        GucKind::Enum {
            boot: 0,
            options: &[
                opt("text", 0, false),
                opt("xml", 1, false),
                opt("json", 2, false),
                opt("yaml", 3, false),
            ],
        },
    ),
    def(
        "auto_explain.log_level",
        "Log level for the plan.",
        GucKind::Enum {
            boot: LOG,
            options: &[
                opt("debug5", DEBUG5, false),
                opt("debug4", DEBUG4, false),
                opt("debug3", DEBUG3, false),
                opt("debug2", DEBUG2, false),
                opt("debug1", DEBUG1, false),
                opt("debug", DEBUG2, true),
                opt("info", INFO, false),
                opt("notice", NOTICE, false),
                opt("warning", WARNING, false),
                opt("log", LOG, false),
            ],
        },
    ),
    boolean(
        "auto_explain.log_nested_statements",
        "Log nested statements.",
        false,
    ),
    boolean(
        "auto_explain.log_timing",
        "Collect timing data, not just row counts.",
        true,
    ),
    def(
        "auto_explain.log_extension_options",
        "Extension EXPLAIN options to be added.",
        GucKind::Str {
            boot: None,
            check: Some(check_log_extension_options),
        },
    ),
    def(
        "auto_explain.sample_rate",
        "Fraction of queries to process.",
        GucKind::Real {
            boot: 1.0,
            min: 0.0,
            max: 1.0,
        },
    ),
];

fn guc(cx: &dyn Cx, name: &str) -> String {
    cx.guc(name).ok().flatten().unwrap_or_default()
}

fn on(cx: &dyn Cx, name: &str) -> bool {
    guc(cx, name) == "on"
}

fn min_duration(cx: &dyn Cx) -> i64 {
    guc(cx, "auto_explain.log_min_duration")
        .parse()
        .unwrap_or(-1)
}

struct AutoExplain;
static AUTO_EXPLAIN: AutoExplain = AutoExplain;

impl ExecutorHook for AutoExplain {
    // matches contrib/auto_explain/auto_explain.c explain_ExecutorStart
    fn start(&self, cx: &dyn Cx, q: &dyn QueryDesc) -> Result<Option<InstrumentOptions>> {
        if min_duration(cx) < 0
            || q.nesting_level() > 0 && !on(cx, "auto_explain.log_nested_statements")
        {
            return Ok(None);
        }
        // ponytail: nested statements are sampled each on their own (the
        // top level's decision would need per-session state)
        let rate: f64 = guc(cx, "auto_explain.sample_rate").parse().unwrap_or(1.0);
        if rate < 1.0 && cx.random()? >= rate {
            return Ok(None);
        }
        let analyze = on(cx, "auto_explain.log_analyze");
        Ok(Some(InstrumentOptions {
            timer: analyze && on(cx, "auto_explain.log_timing"),
            rows: analyze,
            buffers: analyze && on(cx, "auto_explain.log_buffers"),
            io: analyze && on(cx, "auto_explain.log_io"),
            wal: analyze && on(cx, "auto_explain.log_wal"),
        }))
    }

    // matches contrib/auto_explain/auto_explain.c explain_ExecutorEnd
    fn end(&self, cx: &dyn Cx, q: &dyn QueryDesc) -> Result<()> {
        let msec = q.total_time().as_secs_f64() * 1000.0;
        let min = min_duration(cx);
        if min < 0 || msec < min as f64 {
            return Ok(());
        }
        let b = |n: &str| on(cx, n);
        let instr = q.instrument_options();
        let analyze = (instr.rows || instr.timer) && b("auto_explain.log_analyze");
        let format = match guc(cx, "auto_explain.log_format").as_str() {
            "xml" => ExplainFormat::Xml,
            "json" => ExplainFormat::Json,
            "yaml" => ExplainFormat::Yaml,
            _ => ExplainFormat::Text,
        };
        // apply_extension_options (the check hook validated them)
        let extension =
            split_options(&guc(cx, "auto_explain.log_extension_options")).unwrap_or_default();
        let opts = ExplainOptions {
            analyze,
            verbose: b("auto_explain.log_verbose"),
            buffers: analyze && b("auto_explain.log_buffers"),
            io: analyze && b("auto_explain.log_io"),
            wal: analyze && b("auto_explain.log_wal"),
            timing: analyze && b("auto_explain.log_timing"),
            summary: analyze,
            format,
            settings: b("auto_explain.log_settings"),
            extension,
            ..ExplainOptions::default()
        };
        let mut es = q.explain(&opts);
        es.begin_output();
        es.property_text("Query Text", q.source_text());
        es.print_plan()?;
        if analyze && b("auto_explain.log_triggers") {
            es.print_triggers();
        }
        es.per_plan_hooks()?;
        es.end_output();
        let mut text = es.into_string();
        // Remove last line break
        if text.ends_with('\n') {
            text.pop();
        }
        // Fix JSON to output an object
        if format == ExplainFormat::Json && text.len() >= 2 {
            text.replace_range(..1, "{");
            let n = text.len();
            text.replace_range(n - 1.., "}");
        }
        let level = match guc(cx, "auto_explain.log_level").as_str() {
            "debug5" => Level::Debug5,
            "debug4" => Level::Debug4,
            "debug3" => Level::Debug3,
            "debug2" | "debug" => Level::Debug2,
            "debug1" => Level::Debug1,
            "info" => Level::Info,
            "notice" => Level::Notice,
            "warning" => Level::Warning,
            _ => Level::Log,
        };
        // (errhidestmt: no STATEMENT lines are printed anyway)
        cx.notice(Error::new(
            level,
            sqlstate::SUCCESSFUL_COMPLETION,
            "duration: %.3f ms  plan:\n%s",
            args![msec, text],
        ));
        Ok(())
    }
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// `downcase_truncate_identifier` (ASCII, NAMEDATALEN).
fn downcase_truncate(b: &[u8]) -> String {
    let s = String::from_utf8_lossy(b).to_ascii_lowercase();
    let mut n = s.len().min(63);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    s[..n].to_string()
}

/// varlena.c `scan_identifier` with `,` as separator, downcasing unquoted
/// names; `None` for an empty or unterminated one.
fn scan_identifier(b: &[u8], i: &mut usize) -> Option<String> {
    if b.get(*i) == Some(&b'"') {
        // scan_quoted_identifier: "" is a quote
        let mut out = Vec::new();
        let mut j = *i + 1;
        loop {
            match b.get(j) {
                None => return None,
                Some(b'"') if b.get(j + 1) == Some(&b'"') => {
                    out.push(b'"');
                    j += 2;
                }
                Some(b'"') => break,
                Some(&c) => {
                    out.push(c);
                    j += 1;
                }
            }
        }
        *i = j + 1;
        return Some(String::from_utf8_lossy(&out).into_owned());
    }
    let start = *i;
    while *i < b.len() && b[*i] != b',' && !is_space(b[*i]) {
        *i += 1;
    }
    if *i == start {
        return None;
    }
    Some(downcase_truncate(&b[start..*i]))
}

/// C `strtol(s, &end, 0)` consuming all of `s`.
fn strtol0(s: &str) -> Option<i64> {
    let (neg, t) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let v = if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        i64::from_str_radix(h, 16).ok()?
    } else if t.len() > 1 && t.starts_with('0') {
        i64::from_str_radix(&t[1..], 8).ok()?
    } else {
        if t.is_empty() || !t.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        t.parse().ok()?
    };
    Some(if neg { -v } else { v })
}

type ExtOption = (String, Option<OptionValue>);

/// `auto_explain_split_options`: the options and their values.
// matches contrib/auto_explain/auto_explain.c auto_explain_split_options
fn split_options(s: &str) -> std::result::Result<Vec<ExtOption>, &'static str> {
    let b = s.as_bytes();
    let mut i = 0;
    let skip = |i: &mut usize| {
        while *i < b.len() && is_space(b[*i]) {
            *i += 1;
        }
    };
    let mut out = Vec::new();
    skip(&mut i);
    if i == b.len() {
        return Ok(out);
    }
    loop {
        let name = match scan_identifier(b, &mut i) {
            Some(n) if !n.is_empty() => n,
            _ => return Err("option name missing or empty"),
        };
        skip(&mut i);
        let mut value = None;
        if i < b.len() && b[i] != b',' {
            let digit = |j: usize| b.get(j).is_some_and(u8::is_ascii_digit);
            if b[i] == b'\'' {
                // auto_explain_scan_literal: '' is a quote
                let mut v = Vec::new();
                let mut j = i + 1;
                loop {
                    match b.get(j) {
                        None => return Err("unterminated single-quoted string"),
                        Some(b'\'') if b.get(j + 1) == Some(&b'\'') => {
                            v.push(b'\'');
                            j += 2;
                        }
                        Some(b'\'') => break,
                        Some(&c) => {
                            v.push(c);
                            j += 1;
                        }
                    }
                }
                i = j + 1;
                value = Some(OptionValue::Str(String::from_utf8_lossy(&v).into_owned()));
            } else if digit(i) || (matches!(b[i], b'+' | b'-') && digit(i + 1)) {
                let start = i;
                while i < b.len() && b[i] != b',' && !is_space(b[i]) {
                    i += 1;
                }
                let t = &s[start..i];
                value = Some(match strtol0(t) {
                    Some(n) if n == n as i32 as i64 => OptionValue::Int(n),
                    // strtod (ponytail: no hex floats)
                    _ if t.parse::<f64>().is_ok() => OptionValue::Float(t.to_string()),
                    _ => return Err("invalid numeric value"),
                });
            } else {
                match scan_identifier(b, &mut i) {
                    Some(v) => value = Some(OptionValue::Str(v)),
                    None => return Err("unterminated double-quoted string"),
                }
            }
        }
        skip(&mut i);
        out.push((name, value));
        if i == b.len() {
            return Ok(out);
        }
        if b[i] != b',' {
            return Err("expected comma or end of option list");
        }
        i += 1;
        skip(&mut i);
        if i == b.len() {
            return Err("trailing comma in option list");
        }
    }
}

// matches contrib/auto_explain/auto_explain.c check_log_extension_options
fn check_log_extension_options(c: &GucCheck, s: &str) -> std::result::Result<(), GucCheckError> {
    let opts = split_options(s).map_err(|e| GucCheckError::detail("%s", args![e]))?;
    for (name, value) in &opts {
        c.check_explain_option(name, value.as_ref())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split() {
        let s = |v: &str| Some(OptionValue::Str(v.into()));
        assert_eq!(
            split_options(r#"   debug 1,RAnge_table "off""#).unwrap(),
            vec![
                ("debug".into(), Some(OptionValue::Int(1))),
                ("range_table".into(), s("off"))
            ]
        );
        assert_eq!(split_options("a 'x''y'").unwrap()[0].1, s("x'y"));
        assert_eq!(
            split_options("a 0x1").unwrap()[0].1,
            Some(OptionValue::Int(1))
        );
        assert_eq!(
            split_options("a,").unwrap_err(),
            "trailing comma in option list"
        );
        assert_eq!(
            split_options("a 3.1x").unwrap_err(),
            "invalid numeric value"
        );
    }
}
