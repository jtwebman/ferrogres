//! Loadable modules with hooks (dfmgr.c `load_file` + each module's
//! `_PG_init`): LOAD and `*_preload_libraries` mark a library loaded in
//! the session's [`Guc`], define its parameters and register its EXPLAIN
//! options. The hooks themselves are plain calls guarded by
//! [`Guc::is_loaded`] (no global hook variables).

use errors::args;
use guc::{Context, CustomDef, Def, EnumOpt, Guc, HookErr, Kind, Val};

/// `RegisterExtensionExplainOption`: (library, option), all Boolean
/// (`GUCCheckBooleanExplainOption`).
const EXPLAIN_OPTIONS: &[(&str, &str)] = &[
    ("pg_overexplain", "debug"),
    ("pg_overexplain", "range_table"),
    ("pg_plan_advice", "plan_advice"),
];

/// Whether `name` is an EXPLAIN option of a loaded library.
pub fn explain_option(g: &Guc, name: &str) -> bool {
    EXPLAIN_OPTIONS
        .iter()
        .any(|(lib, o)| *o == name && g.is_loaded(lib))
}

const fn def(
    name: &'static str,
    short_desc: &'static str,
    context: Context,
    flags: u32,
    kind: Kind,
) -> Def {
    Def {
        name,
        context,
        flags,
        short_desc,
        long_desc: None,
        group: "Customized Options",
        kind,
    }
}

const fn custom(def: Def) -> CustomDef {
    CustomDef { def, check: None }
}

const fn boolean(
    name: &'static str,
    desc: &'static str,
    boot: bool,
    context: Context,
) -> CustomDef {
    custom(def(name, desc, context, 0, Kind::Bool { boot }))
}

const fn opt(name: &'static str, val: u16, hidden: bool) -> EnumOpt {
    EnumOpt { name, val, hidden }
}

// matches contrib/auto_explain/auto_explain.c _PG_init
static AUTO_EXPLAIN: &[CustomDef] = &[
    custom(Def {
        long_desc: Some("-1 disables logging plans. 0 means log all plans."),
        ..def(
            "auto_explain.log_min_duration",
            "Sets the minimum execution time above which plans will be logged.",
            Context::Suset,
            guc::GUC_UNIT_MS,
            Kind::Int {
                boot: -1,
                min: -1,
                max: i32::MAX,
            },
        )
    }),
    custom(Def {
        long_desc: Some("-1 means log values in full."),
        ..def(
            "auto_explain.log_parameter_max_length",
            "Sets the maximum length of query parameter values to log.",
            Context::Suset,
            guc::GUC_UNIT_BYTE,
            Kind::Int {
                boot: -1,
                min: -1,
                max: i32::MAX,
            },
        )
    }),
    boolean(
        "auto_explain.log_analyze",
        "Use EXPLAIN ANALYZE for plan logging.",
        false,
        Context::Suset,
    ),
    boolean(
        "auto_explain.log_settings",
        "Log modified configuration parameters affecting query planning.",
        false,
        Context::Suset,
    ),
    boolean(
        "auto_explain.log_verbose",
        "Use EXPLAIN VERBOSE for plan logging.",
        false,
        Context::Suset,
    ),
    boolean(
        "auto_explain.log_buffers",
        "Log buffers usage.",
        false,
        Context::Suset,
    ),
    boolean(
        "auto_explain.log_io",
        "Log I/O statistics.",
        false,
        Context::Suset,
    ),
    boolean(
        "auto_explain.log_wal",
        "Log WAL usage.",
        false,
        Context::Suset,
    ),
    custom(Def {
        long_desc: Some("This has no effect unless log_analyze is also set."),
        ..def(
            "auto_explain.log_triggers",
            "Include trigger statistics in plans.",
            Context::Suset,
            0,
            Kind::Bool { boot: false },
        )
    }),
    custom(def(
        "auto_explain.log_format",
        "EXPLAIN format to be used for plan logging.",
        Context::Suset,
        0,
        Kind::Enum {
            boot: 0,
            options: &[
                opt("text", 0, false),
                opt("xml", 1, false),
                opt("json", 2, false),
                opt("yaml", 3, false),
            ],
        },
    )),
    custom(def(
        "auto_explain.log_level",
        "Log level for the plan.",
        Context::Suset,
        0,
        Kind::Enum {
            boot: 9,
            options: &[
                opt("debug5", 0, false),
                opt("debug4", 1, false),
                opt("debug3", 2, false),
                opt("debug2", 3, false),
                opt("debug1", 4, false),
                opt("debug", 3, true),
                opt("info", 6, false),
                opt("notice", 7, false),
                opt("warning", 8, false),
                opt("log", 9, false),
            ],
        },
    )),
    boolean(
        "auto_explain.log_nested_statements",
        "Log nested statements.",
        false,
        Context::Suset,
    ),
    boolean(
        "auto_explain.log_timing",
        "Collect timing data, not just row counts.",
        true,
        Context::Suset,
    ),
    CustomDef {
        def: def(
            "auto_explain.log_extension_options",
            "Extension EXPLAIN options to be added.",
            Context::Suset,
            0,
            Kind::Str { boot: None },
        ),
        check: Some(check_log_extension_options),
    },
    custom(def(
        "auto_explain.sample_rate",
        "Fraction of queries to process.",
        Context::Suset,
        0,
        Kind::Real {
            boot: 1.0,
            min: 0.0,
            max: 1.0,
        },
    )),
];

// matches contrib/pg_plan_advice/pg_plan_advice.c _PG_init
static PLAN_ADVICE: &[CustomDef] = &[
    CustomDef {
        def: def(
            "pg_plan_advice.advice",
            "advice to apply during query planning",
            Context::Userset,
            0,
            Kind::Str { boot: None },
        ),
        check: Some(crate::plan_advice::check_advice),
    },
    boolean(
        "pg_plan_advice.always_explain_supplied_advice",
        "EXPLAIN output includes supplied advice even without EXPLAIN (PLAN_ADVICE)",
        true,
        Context::Userset,
    ),
    custom(Def {
        long_desc: Some("Use this option to see generated advice for prepared queries."),
        ..def(
            "pg_plan_advice.always_store_advice_details",
            "Generate advice strings even when seemingly not required",
            Context::Userset,
            0,
            Kind::Bool { boot: false },
        )
    }),
    boolean(
        "pg_plan_advice.feedback_warnings",
        "Warn when supplied advice does not apply cleanly",
        false,
        Context::Userset,
    ),
    boolean(
        "pg_plan_advice.trace_mask",
        "Emit debugging messages showing the computed strategy mask for each relation",
        false,
        Context::Userset,
    ),
];

// matches contrib/pg_stash_advice/pg_stash_advice.c _PG_init
// (pg_stash_advice.persist exists only when preloaded; not here)
static STASH_ADVICE: &[CustomDef] = &[
    custom(def(
        "pg_stash_advice.persist_interval",
        "Interval between advice stash saves, in seconds.",
        Context::Sighup,
        guc::GUC_UNIT_S,
        Kind::Int {
            boot: 30,
            min: 0,
            max: 3600,
        },
    )),
    CustomDef {
        def: def(
            "pg_stash_advice.stash_name",
            "Name of the advice stash to be used in this session.",
            Context::Userset,
            0,
            Kind::Str { boot: Some("") },
        ),
        check: Some(crate::stash_advice::check_name_guc),
    },
];

/// Load library `file` into the session: `_PG_init` of the modules that
/// have one.
pub fn load(g: &mut Guc, file: &str) {
    let lib = contrib::library_stem(file);
    if !g.mark_loaded(lib) {
        return;
    }
    let (defs, prefix): (&'static [CustomDef], _) = match lib {
        "auto_explain" => (AUTO_EXPLAIN, lib),
        "pg_plan_advice" => (PLAN_ADVICE, lib),
        "pg_stash_advice" => {
            // _PG_init's load_external_function("pg_plan_advice", ...)
            load(g, "pg_plan_advice");
            (STASH_ADVICE, lib)
        }
        "plpgsql" => (&[], lib),
        _ => return,
    };
    for d in defs {
        g.define_custom(d);
    }
    g.mark_prefix_reserved(prefix);
}

/// One option of `auto_explain.log_extension_options`: name, value and
/// its node type.
#[derive(Clone, Debug, PartialEq)]
pub struct ExtOption {
    pub name: String,
    pub value: Option<OptValue>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum OptValue {
    Str(String),
    Int(i64),
    Float(String),
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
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
    Some(types::datetime::timestamp::downcase_truncate_identifier(
        &b[start..*i],
    ))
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

/// `auto_explain_split_options`.
// matches contrib/auto_explain/auto_explain.c auto_explain_split_options
pub fn split_options(s: &str) -> Result<Vec<ExtOption>, &'static str> {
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
                value = Some(OptValue::Str(String::from_utf8_lossy(&v).into_owned()));
            } else if digit(i) || (matches!(b[i], b'+' | b'-') && digit(i + 1)) {
                let start = i;
                while i < b.len() && b[i] != b',' && !is_space(b[i]) {
                    i += 1;
                }
                let t = &s[start..i];
                value = Some(match strtol0(t) {
                    Some(n) if n == n as i32 as i64 => OptValue::Int(n),
                    // strtod (ponytail: no hex floats)
                    _ if t.parse::<f64>().is_ok() => OptValue::Float(t.to_string()),
                    _ => return Err("invalid numeric value"),
                });
            } else {
                match scan_identifier(b, &mut i) {
                    Some(v) => value = Some(OptValue::Str(v)),
                    None => return Err("unterminated double-quoted string"),
                }
            }
        }
        skip(&mut i);
        out.push(ExtOption { name, value });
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

/// `GUCCheckBooleanExplainOption`, also `defGetBoolean`'s rules.
pub fn boolean_option_ok(v: &Option<OptValue>) -> bool {
    match v {
        None => true,
        Some(OptValue::Str(s)) => ["true", "false", "on", "off"]
            .iter()
            .any(|b| s.eq_ignore_ascii_case(b)),
        Some(OptValue::Int(n)) => *n == 0 || *n == 1,
        Some(OptValue::Float(_)) => false,
    }
}

/// `check_log_extension_options`.
// matches contrib/auto_explain/auto_explain.c check_log_extension_options
fn check_log_extension_options(g: &Guc, v: &mut Val) -> Result<(), HookErr> {
    let Val::Str(Some(s)) = v else {
        return Ok(());
    };
    let opts = split_options(s).map_err(|e| {
        HookErr::detail(errors::Msg {
            id: "%s",
            args: args![e],
        })
    })?;
    // GUCCheckExplainExtensionOption
    for o in opts {
        if !explain_option(g, &o.name) {
            return Err(HookErr::msg(errors::Msg {
                id: "unrecognized %s option \"%s\"",
                args: args!["EXPLAIN", o.name],
            }));
        }
        if !boolean_option_ok(&o.value) {
            return Err(HookErr::msg(errors::Msg {
                id: "%s option \"%s\" requires a Boolean value",
                args: args!["EXPLAIN", o.name],
            }));
        }
    }
    Ok(())
}

/// A statement auto_explain watches (explain_ExecutorStart).
pub(crate) struct AutoExplain {
    start: std::time::Instant,
    pub analyze: bool,
    pub timing: bool,
}

/// explain_ExecutorStart: whether to watch this statement, sampled at
/// `auto_explain.sample_rate`.
// ponytail: top-level statements only (log_nested_statements has no
// effect: SPI and SQL-function statements don't come through here).
pub(crate) fn auto_explain_start(ctx: &crate::QueryCtx) -> Option<AutoExplain> {
    let g = ctx.guc.guc();
    if !g.is_loaded("auto_explain") || g.int("auto_explain.log_min_duration") < 0 {
        return None;
    }
    let rate = g.real("auto_explain.sample_rate");
    if rate < 1.0 {
        let cell = &ctx.session.prng;
        let mut p = crate::exec::funcs::Prng(cell.get().unwrap_or([0x9e37_79b9_7f4a_7c15, 1]));
        let r = p.double();
        cell.set(Some(p.0));
        if r >= rate {
            return None;
        }
    }
    Some(AutoExplain {
        start: std::time::Instant::now(),
        analyze: g.bool("auto_explain.log_analyze"),
        timing: g.bool("auto_explain.log_timing"),
    })
}

/// explain_ExecutorEnd: log the plan if the statement ran at least
/// `auto_explain.log_min_duration`.
// matches contrib/auto_explain/auto_explain.c explain_ExecutorEnd
pub(crate) fn auto_explain_end(
    ctx: &crate::QueryCtx,
    p: &crate::Prepared,
    a: AutoExplain,
    stats: Option<crate::exec::instr::Instrumentation>,
    ext: &[Option<types::Datum>],
) {
    use crate::explain::format::Format;
    let msec = a.start.elapsed().as_secs_f64() * 1000.0;
    let (mut opts, triggers, level) = {
        let g = ctx.guc.guc();
        if msec < g.int("auto_explain.log_min_duration") as f64 {
            return;
        }
        let mut opts = crate::explain::options("", &[], &g).expect("default EXPLAIN options");
        let b = |n: &str| g.bool(n);
        opts.analyze = stats.is_some();
        opts.verbose = b("auto_explain.log_verbose");
        opts.buffers = opts.analyze && b("auto_explain.log_buffers");
        opts.io = opts.analyze && b("auto_explain.log_io");
        opts.wal = opts.analyze && b("auto_explain.log_wal");
        opts.timing = opts.analyze && b("auto_explain.log_timing");
        opts.summary = opts.analyze;
        opts.settings = b("auto_explain.log_settings");
        opts.format = match g.enum_str("auto_explain.log_format") {
            "xml" => Format::Xml,
            "json" => Format::Json,
            "yaml" => Format::Yaml,
            _ => Format::Text,
        };
        // apply_extension_options (the check hook validated them)
        let ext_opts =
            split_options(g.str("auto_explain.log_extension_options")).unwrap_or_default();
        for o in ext_opts {
            let on = match o.value {
                None => true,
                Some(OptValue::Int(n)) => n == 1,
                Some(OptValue::Str(s)) => {
                    s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("on")
                }
                Some(OptValue::Float(_)) => false,
            };
            match o.name.as_str() {
                "debug" => opts.debug = on,
                "range_table" => opts.range_table = on,
                "plan_advice" => opts.plan_advice = on,
                _ => {}
            }
        }
        let level = match g.enum_str("auto_explain.log_level") {
            "debug5" => errors::Severity::Debug5,
            "debug4" => errors::Severity::Debug4,
            "debug3" => errors::Severity::Debug3,
            "debug2" => errors::Severity::Debug2,
            "debug1" => errors::Severity::Debug1,
            "info" => errors::Severity::Info,
            "notice" => errors::Severity::Notice,
            "warning" => errors::Severity::Warning,
            _ => errors::Severity::Log,
        };
        (
            opts,
            stats.is_some() && b("auto_explain.log_triggers"),
            level,
        )
    };
    opts.costs = true;
    let json = opts.format == Format::Json;
    let mut text = crate::explain::auto_explain_text(ctx, &p.plan, &opts, ext, stats, triggers);
    if json && text.len() >= 2 {
        // Fix JSON to output an object
        text.replace_range(..1, "{");
        let n = text.len();
        text.replace_range(n - 1.., "}");
    }
    // (errhidestmt: we print no STATEMENT lines anyway)
    ctx.session.notices.borrow_mut().push(errors::PgError::new(
        level,
        errors::sqlstate::SUCCESSFUL_COMPLETION,
        "duration: %.3f ms  plan:\n%s",
        args![msec, text],
    ));
}
