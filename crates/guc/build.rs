// Generates the GUC parameter table from upstream's guc_parameters.dat (a
// Perl data file, parsed here without Perl), the enum option lists from
// guc_tables.c and friends, and the encoding names from encnames.c.
//
// Boot/min/max values that are C macros or expressions are evaluated with
// the hand-kept `symbol` map below (values for this build: 8kB blocks,
// 16MB WAL segments, OpenSSL/lz4/zstd, and OS-specific defaults keyed by
// target OS). The stock-server test compares every boot/min/max with
// `pg_settings`, so a wrong entry here fails the tests.
use std::collections::HashMap;
use std::{env, fs, path::Path};

fn main() {
    let up = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../upstream");
    let read = |p: &str| {
        let f = up.join(p);
        println!("cargo:rerun-if-changed={}", f.display());
        fs::read_to_string(&f).unwrap_or_else(|e| panic!("read {}: {e} (submodule?)", f.display()))
    };
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let version = read("meson.build")
        .lines()
        .find_map(|l| {
            Some(
                l.trim()
                    .strip_prefix("version: '")?
                    .split('\'')
                    .next()?
                    .to_string(),
            )
        })
        .expect("version in meson.build");

    let dat = read("src/backend/utils/misc/guc_parameters.dat");
    let mut entries = parse_dat(&dat);
    // Ferrogres-only (DEVIATIONS.md): the client's message language, apart
    // from the server log's `lc_messages`. Empty = follow lc_messages.
    {
        let e: HashMap<String, String> = [
            ("name", "client_lc_messages"),
            ("type", "string"),
            ("context", "PGC_USERSET"),
            ("group", "CLIENT_CONN_LOCALE"),
            (
                "short_desc",
                "Sets the language in which messages are sent to the client.",
            ),
            ("long_desc", "An empty string means use lc_messages."),
            ("boot_val", "\"\""),
            ("flags", "GUC_NO_SHOW_ALL | GUC_NOT_IN_SAMPLE"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let at = entries.partition_point(|x| x["name"].as_str() < "client_lc_messages");
        entries.insert(at, e);
    }
    // Ferrogres-only (DEVIATIONS.md, plan.md "Post-quantum only"): classical
    // crypto (md5 passwords, later TLS/pg_hba items) is refused unless on.
    {
        let e: HashMap<String, String> = [
            ("name", "ferrogres.allow_classical_crypto"),
            ("type", "bool"),
            ("context", "PGC_POSTMASTER"),
            ("group", "CONN_AUTH_AUTH"),
            (
                "short_desc",
                "Allows classical (not post-quantum safe) cryptography such as md5 passwords.",
            ),
            ("boot_val", "false"),
            ("flags", "GUC_NO_SHOW_ALL | GUC_NOT_IN_SAMPLE"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let at = entries.partition_point(|x| {
            x["name"].to_lowercase().as_str() < "ferrogres.allow_classical_crypto"
        });
        entries.insert(at, e);
    }
    let csrc: String = [
        "src/backend/utils/misc/guc_tables.c",
        "src/backend/access/transam/xlogrecovery.c",
        "src/backend/access/transam/xlog.c",
        "src/backend/access/rmgrdesc/xlogdesc.c",
        "src/backend/storage/aio/aio.c",
        "src/backend/storage/ipc/dsm_impl.c",
    ]
    .iter()
    .map(|p| read(p))
    .collect();

    // config_group_names (pg_settings.category).
    let groups: HashMap<&str, String> = {
        let start = csrc
            .find("config_group_names[] =")
            .expect("config_group_names");
        let body = &csrc[start..start + csrc[start..].find("};").unwrap()];
        body.lines()
            .filter_map(|l| {
                let (k, v) = l
                    .trim()
                    .strip_prefix('[')?
                    .split_once("] = gettext_noop(\"")?;
                Some((k, c_unescape(v.rsplit_once("\")")?.0)))
            })
            .collect()
    };
    // Ferrogres defaults (DEVIATIONS.md, plan.md "Post-quantum only"): TLS
    // 1.3 with the hybrid ML-KEM groups our provider has.
    for e in entries.iter_mut() {
        let boot = match e["name"].as_str() {
            "ssl_groups" => "\"X25519MLKEM768:SecP256r1MLKEM768\"",
            "ssl_min_protocol_version" => "PG_TLS1_3_VERSION",
            _ => continue,
        };
        e.insert("boot_val".into(), boot.into());
    }
    let mut out = String::new();
    let mut opts_done = HashMap::new();
    let mut defs = String::new();
    for e in &entries {
        if let Some(sym) = e.get("ifdef")
            && !defined(sym, &os)
        {
            continue;
        }
        let name = &e["name"];
        let ty = e["type"].as_str();
        let boot = e["boot_val"].as_str();
        let kind = match ty {
            "bool" => format!(
                "Kind::Bool {{ boot: {} }}",
                eval(boot, &os, &version).bool()
            ),
            "int" => format!(
                "Kind::Int {{ boot: {}, min: {}, max: {} }}",
                eval(boot, &os, &version).int(),
                eval(&e["min"], &os, &version).int(),
                eval(&e["max"], &os, &version).int()
            ),
            "real" => format!(
                "Kind::Real {{ boot: {:?}, min: {:?}, max: {:?} }}",
                eval(boot, &os, &version).real(),
                eval(&e["min"], &os, &version).real(),
                eval(&e["max"], &os, &version).real()
            ),
            "string" => {
                let v = if boot == "NULL" {
                    "None".to_string()
                } else if let Some(s) = boot.strip_prefix('"') {
                    format!("Some({:?})", c_unescape(s.strip_suffix('"').unwrap()))
                } else {
                    format!("Some({:?})", string_symbol(boot, &version))
                };
                format!("Kind::Str {{ boot: {v} }}")
            }
            "enum" => {
                let spec = e["options"].as_str();
                let (arr, skip) = match spec.split_once('+') {
                    Some((a, n)) => (a.trim(), n.trim().parse::<usize>().unwrap()),
                    None => (spec.trim(), 0),
                };
                let key = format!("{arr}_{skip}");
                let opts: &Vec<(String, String, bool)> =
                    opts_done.entry(key.clone()).or_insert_with(|| {
                        let mut v = enum_options(&csrc, arr, &os);
                        v.drain(..skip);
                        v
                    });
                let canon = |c: &str| {
                    let c = alias(c);
                    opts.iter().position(|o| alias(&o.1) == c)
                };
                let bootc = enum_symbol(boot, &os);
                let bootv = canon(&bootc)
                    .unwrap_or_else(|| panic!("{name}: boot {boot} not among {arr} options"));
                format!(
                    "Kind::Enum {{ boot: {bootv}, options: Cow::Borrowed(OPT_{}) }}",
                    key.to_uppercase()
                )
            }
            t => panic!("unknown GUC type {t}"),
        };
        let flags = e.get("flags").map_or("0", |s| s.as_str());
        defs += &format!(
            "    Def {{ name: {name:?}, context: Context::{}, flags: {flags}, short_desc: {:?}, long_desc: {:?}, group: {:?}, kind: {kind} }},\n",
            context(&e["context"]),
            c_unescape(&e["short_desc"]),
            e.get("long_desc").map(|s| c_unescape(s)),
            groups[e["group"].as_str()],
        );
    }
    let mut keys: Vec<_> = opts_done.keys().cloned().collect();
    keys.sort();
    for k in keys {
        let opts = &opts_done[&k];
        out += &format!("static OPT_{}: &[EnumOpt] = &[\n", k.to_uppercase());
        for (n, c, hidden) in opts {
            let val = opts.iter().position(|o| alias(&o.1) == alias(c)).unwrap();
            out += &format!("    EnumOpt {{ name: {n:?}, val: {val}, hidden: {hidden} }},\n");
        }
        out += "];\n";
    }
    out += &format!(
        "/// Every built-in parameter, sorted by lower-cased name.\npub static DEFS: &[Def] = &[\n{defs}];\n"
    );

    // Encoding aliases (clean_encoding_name form) -> canonical names.
    let enc = read("src/common/encnames.c");
    let mut aliases = Vec::new();
    let mut rest = enc.as_str();
    while let Some(i) = rest.find("{\n\t\t\"") {
        rest = &rest[i + 5..];
        let q = rest.find('"').unwrap();
        let alias = &rest[..q];
        let after = &rest[q..];
        let p = after.find("PG_").unwrap();
        let c: String = after[p + 3..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        aliases.push(format!("({alias:?}, {c:?})"));
    }
    out += &format!(
        "/// `pg_encname_tbl`: encoding alias -> canonical name.\npub static ENCODINGS: &[(&str, &str)] = &[{}];\n",
        aliases.join(", ")
    );
    fs::write(
        Path::new(&env::var("OUT_DIR").unwrap()).join("tables.rs"),
        out,
    )
    .unwrap();
}

/// Constants that are `#define`d to another option's constant.
fn alias(c: &str) -> &str {
    match c {
        "WAL_COMPRESSION_ON" => "WAL_COMPRESSION_ZSTD", // USE_ZSTD
        c => c,
    }
}

/// Preprocessor symbols this build defines (pg_config.h of the stock build).
fn defined(sym: &str, os: &str) -> bool {
    let linux = os == "linux";
    match sym {
        "HAVE_SYSLOG" | "USE_LZ4" | "USE_ZSTD" | "O_SYNC" | "O_DSYNC" | "USE_DSM_POSIX"
        | "USE_DSM_SYSV" | "USE_DSM_MMAP" => true,
        "HAVE_FSYNC_WRITETHROUGH" => os == "macos",
        "HAVE_SYNCFS" | "HAVE_POSIX_FALLOCATE" => linux,
        "defined(HAVE_COPYFILE) && defined(COPYFILE_CLONE_FORCE) || defined(HAVE_COPY_FILE_RANGE)" => {
            os == "macos" || linux
        }
        "WIN32"
        | "EXEC_BACKEND"
        | "PG_INSTR_TSC_CLOCK"
        | "IOMETHOD_IO_URING_ENABLED"
        | "USE_DSM_WINDOWS"
        | "DEBUG_NODE_TESTS_ENABLED"
        | "LOCK_DEBUG"
        | "BTREE_BUILD_STATS"
        | "DEBUG_BOUNDED_SORT"
        | "TRACE_SYNCSCAN"
        | "WAL_DEBUG" => false,
        s => panic!("unknown preprocessor symbol {s:?}: add it to build.rs"),
    }
}

fn context(c: &str) -> &'static str {
    match c {
        "PGC_INTERNAL" => "Internal",
        "PGC_POSTMASTER" => "Postmaster",
        "PGC_SIGHUP" => "Sighup",
        "PGC_SU_BACKEND" => "SuBackend",
        "PGC_BACKEND" => "Backend",
        "PGC_SUSET" => "Suset",
        "PGC_USERSET" => "Userset",
        c => panic!("context {c}"),
    }
}

/// The list of `{ key => 'value', ... }` records in a Catalog.pm data file.
fn parse_dat(s: &str) -> Vec<HashMap<String, String>> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    let mut cur: Option<HashMap<String, String>> = None;
    let mut key = String::new();
    while i < b.len() {
        match b[i] {
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'{' => cur = Some(HashMap::new()),
            b'}' => out.extend(cur.take()),
            b'\'' => {
                let mut v = String::new();
                i += 1;
                while b[i] != b'\'' {
                    if b[i] == b'\\' && matches!(b[i + 1], b'\\' | b'\'') {
                        i += 1;
                    }
                    let ch = s[i..].chars().next().unwrap();
                    v.push(ch);
                    i += ch.len_utf8();
                }
                if let Some(m) = cur.as_mut() {
                    m.insert(std::mem::take(&mut key), v);
                }
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let st = i;
                while b[i].is_ascii_alphanumeric() || b[i] == b'_' {
                    i += 1;
                }
                key = s[st..i].to_string();
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// Undo C string-literal escapes.
fn c_unescape(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next().unwrap() {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                c => out.push(c),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// `config_enum_entry NAME[]` from the C sources: (name, constant, hidden),
/// honouring `#if`/`#ifdef`/`#ifndef`/`#else`.
fn enum_options(src: &str, name: &str, os: &str) -> Vec<(String, String, bool)> {
    let pat = format!("config_enum_entry {name}[] = {{");
    let start = src.find(&pat).unwrap_or_else(|| panic!("options {name}")) + pat.len();
    let body = &src[start..start + src[start..].find("};").unwrap()];
    let mut on = vec![true];
    let mut out = Vec::new();
    for line in body.lines().map(str::trim) {
        if let Some(sym) = line.strip_prefix("#ifdef ") {
            on.push(defined(sym.trim(), os));
        } else if let Some(sym) = line.strip_prefix("#ifndef ") {
            on.push(!defined(sym.trim(), os));
        } else if let Some(sym) = line.strip_prefix("#if ") {
            on.push(defined(sym.trim(), os));
        } else if line.starts_with("#else") {
            let v = on.pop().unwrap();
            on.push(!v);
        } else if line.starts_with("#endif") {
            on.pop();
        } else if on.iter().all(|&b| b)
            && let Some(rest) = line.strip_prefix("{\"")
        {
            let (n, rest) = rest.split_once('"').unwrap();
            let f: Vec<&str> = rest[..rest.find('}').unwrap()]
                .trim_start_matches(',')
                .split(',')
                .map(str::trim)
                .collect();
            out.push((n.to_string(), f[0].to_string(), f.get(1) == Some(&"true")));
        }
    }
    out
}

/// Enum boot values that are macros for another constant.
fn enum_symbol(s: &str, os: &str) -> String {
    match s {
        "DEFAULT_DYNAMIC_SHARED_MEMORY_TYPE" => "DSM_IMPL_POSIX",
        "DEFAULT_SHARED_MEMORY_TYPE" => "SHMEM_TYPE_MMAP",
        "DEFAULT_IO_METHOD" => "IOMETHOD_WORKER",
        "DEFAULT_TOAST_COMPRESSION" => "TOAST_LZ4_COMPRESSION",
        "DEFAULT_SYSLOG_FACILITY" => "LOG_LOCAL0",
        "DEFAULT_FILE_EXTEND_METHOD" if os == "linux" => "FILE_EXTEND_METHOD_POSIX_FALLOCATE",
        "DEFAULT_FILE_EXTEND_METHOD" => "FILE_EXTEND_METHOD_WRITE_ZEROS",
        "DEFAULT_WAL_SYNC_METHOD" if os == "linux" => "WAL_SYNC_METHOD_FDATASYNC",
        "DEFAULT_WAL_SYNC_METHOD" => "WAL_SYNC_METHOD_OPEN_DSYNC",
        s => s,
    }
    .to_string()
}

fn string_symbol(s: &str, version: &str) -> String {
    match s {
        "DEFAULT_PGSOCKET_DIR" => "/tmp",
        "PG_KRB_SRVTAB" => "",
        "DEFAULT_TABLE_ACCESS_METHOD" => "heap",
        "DEFAULT_SSL_CIPHERS" => "HIGH:MEDIUM:+3DES:!aNULL",
        "DEFAULT_SSL_GROUPS" => "X25519:prime256v1",
        "SSL_LIBRARY" => "OpenSSL",
        "DEFAULT_EVENT_SOURCE" => "PostgreSQL",
        "PG_VERSION" => version,
        s => panic!("unknown string macro {s}: add it to build.rs"),
    }
    .to_string()
}

#[derive(Clone, Copy)]
enum Num {
    I(i128),
    F(f64),
}

impl Num {
    fn int(self) -> i32 {
        match self {
            Num::I(v) => i32::try_from(v).expect("int GUC value out of range"),
            Num::F(v) => v as i32,
        }
    }
    fn real(self) -> f64 {
        match self {
            Num::I(v) => v as f64,
            Num::F(v) => v,
        }
    }
    fn bool(self) -> bool {
        matches!(self, Num::I(v) if v != 0)
    }
}

/// Numeric macros (values for this build).
fn symbol(s: &str, os: &str, version: &str) -> Num {
    let linux = os == "linux";
    let i = Num::I;
    match s {
        "true" => i(1),
        "false" => i(0),
        "BLCKSZ" | "XLOG_BLCKSZ" => i(8192),
        "RELSEG_SIZE" => i(131072),
        "DEFAULT_XLOG_SEG_SIZE" => i(16 * 1024 * 1024),
        "DEF_PGPORT" => i(5432),
        "NAMEDATALEN" => i(64),
        "FUNC_MAX_ARGS" => i(100),
        "INDEX_MAX_KEYS" => i(32),
        "INT_MAX" | "MAX_KILOBYTES" => i(i32::MAX as i128),
        "INT_MIN" => i(i32::MIN as i128),
        "SIZE_MAX" => i(u64::MAX as i128),
        "MaxAllocSize" => i(0x3fffffff),
        "MAX_BACKENDS" => i((1 << 18) - 1),
        "SLRU_MAX_ALLOWED_BUFFERS" => i(1024 * 1024 * 1024 / 8192),
        "MAX_PARALLEL_WORKER_LIMIT" => i(1024),
        "WRITEBACK_MAX_PENDING_FLUSHES" => i(256),
        "MAX_IO_WORKERS" => i(32),
        "MAX_IO_CONCURRENCY" => i(1000),
        "MAX_IO_COMBINE_LIMIT" => i(128), // PG_IOV_MAX = Min(IOV_MAX, 128)
        "DEFAULT_IO_COMBINE_LIMIT" => i(16), // Min(MAX_IO_COMBINE_LIMIT, 128kB / BLCKSZ)
        "SECS_PER_MINUTE" | "MINS_PER_HOUR" => i(60),
        "HOURS_PER_DAY" => i(24),
        "MAX_STATISTICS_TARGET" => i(10000),
        "MIN_GEQO_EFFORT" => i(1),
        "MAX_GEQO_EFFORT" => i(10),
        "DEFAULT_GEQO_EFFORT" => i(5),
        "MIN_GEQO_SELECTION_BIAS" => Num::F(1.5),
        "MAX_GEQO_SELECTION_BIAS" | "DEFAULT_GEQO_SELECTION_BIAS" => Num::F(2.0),
        // No DISCARD_CACHES_ENABLED in a non-assert build.
        "MIN_DEBUG_DISCARD_CACHES"
        | "MAX_DEBUG_DISCARD_CACHES"
        | "DEFAULT_DEBUG_DISCARD_CACHES" => i(0),
        "MAX_BAS_VAC_RING_SIZE_KB" => i(16 * 1024 * 1024),
        "WalSegMinSize" => i(1024 * 1024),
        "WalSegMaxSize" => i(1024 * 1024 * 1024),
        "FirstNormalObjectId" => i(16384),
        "SCRAM_SHA_256_DEFAULT_ITERATIONS" => i(4096),
        "PG_VERSION_NUM" => {
            let (maj, min) = version.split_once('.').unwrap();
            i(maj.parse::<i128>().unwrap() * 10000 + min.parse::<i128>().unwrap())
        }
        "DEFAULT_BACKEND_FLUSH_AFTER" => i(0),
        "DEFAULT_BGWRITER_FLUSH_AFTER" => i(if linux { 64 } else { 0 }),
        "DEFAULT_CHECKPOINT_FLUSH_AFTER" => i(if linux { 32 } else { 0 }),
        "DEFAULT_WAL_WRITER_FLUSH_AFTER" => i(1024 * 1024 / 8192),
        "DEFAULT_EFFECTIVE_CACHE_SIZE" => i(524288),
        "DEFAULT_EFFECTIVE_IO_CONCURRENCY" | "DEFAULT_MAINTENANCE_IO_CONCURRENCY" => i(16),
        "DEFAULT_MIN_WAL_SEGS" => i(5),
        "DEFAULT_MAX_WAL_SEGS" => i(64),
        "DEFAULT_ASSERT_ENABLED"
        | "EXEC_BACKEND_ENABLED"
        | "DEFAULT_DEBUG_COPY_PARSE_PLAN_TREES"
        | "DEFAULT_DEBUG_WRITE_READ_PARSE_PLAN_TREES"
        | "DEFAULT_DEBUG_RAW_EXPRESSION_COVERAGE_TEST" => i(0),
        "DEFAULT_UPDATE_PROCESS_TITLE" => i(1),
        "DBL_MAX" => Num::F(f64::MAX),
        "DEFAULT_SEQ_PAGE_COST" => Num::F(1.0),
        "DEFAULT_RANDOM_PAGE_COST" => Num::F(4.0),
        "DEFAULT_CPU_TUPLE_COST" => Num::F(0.01),
        "DEFAULT_CPU_INDEX_TUPLE_COST" => Num::F(0.005),
        "DEFAULT_CPU_OPERATOR_COST" => Num::F(0.0025),
        "DEFAULT_PARALLEL_TUPLE_COST" => Num::F(0.1),
        "DEFAULT_PARALLEL_SETUP_COST" => Num::F(1000.0),
        "DEFAULT_RECURSIVE_WORKTABLE_FACTOR" => Num::F(10.0),
        "DEFAULT_CURSOR_TUPLE_FRACTION" => Num::F(0.1),
        s => panic!("unknown numeric macro {s:?}: add it to build.rs"),
    }
}

/// Evaluate a C constant expression: numbers, macros, `+ - * /`, parens,
/// casts, and `Min(a, b)`.
fn eval(expr: &str, os: &str, version: &str) -> Num {
    let mut s = expr.to_string();
    while let Some(a) = s.find("/*") {
        let b = s[a..].find("*/").unwrap() + a + 2;
        s.replace_range(a..b, "");
    }
    for cast in ["(int)", "(size_t)", "(Size)"] {
        s = s.replace(cast, "");
    }
    let toks = tokenize(&s);
    let mut p = 0;
    let v = expr_add(&toks, &mut p, os, version);
    assert_eq!(p, toks.len(), "trailing tokens in {expr:?}");
    v
}

fn tokenize(s: &str) -> Vec<String> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c.is_ascii_alphanumeric() || c == b'_' || c == b'.' {
            let st = i;
            while i < b.len()
                && (b[i].is_ascii_alphanumeric()
                    || b[i] == b'_'
                    || b[i] == b'.'
                    || ((b[i] == b'-' || b[i] == b'+')
                        && matches!(b[i - 1], b'e' | b'E')
                        && b[st].is_ascii_digit()))
            {
                i += 1;
            }
            out.push(s[st..i].to_string());
        } else {
            out.push((c as char).to_string());
            i += 1;
        }
    }
    out
}

fn bin(a: Num, b: Num, op: &str) -> Num {
    match (a, b) {
        (Num::I(x), Num::I(y)) => Num::I(match op {
            "+" => x + y,
            "-" => x - y,
            "*" => x * y,
            _ => x / y,
        }),
        _ => {
            let (x, y) = (a.real(), b.real());
            Num::F(match op {
                "+" => x + y,
                "-" => x - y,
                "*" => x * y,
                _ => x / y,
            })
        }
    }
}

fn expr_add(t: &[String], p: &mut usize, os: &str, v: &str) -> Num {
    let mut a = expr_mul(t, p, os, v);
    while *p < t.len() && (t[*p] == "+" || t[*p] == "-") {
        let op = t[*p].clone();
        *p += 1;
        a = bin(a, expr_mul(t, p, os, v), &op);
    }
    a
}

fn expr_mul(t: &[String], p: &mut usize, os: &str, v: &str) -> Num {
    let mut a = atom(t, p, os, v);
    while *p < t.len() && (t[*p] == "*" || t[*p] == "/") {
        let op = t[*p].clone();
        *p += 1;
        a = bin(a, atom(t, p, os, v), &op);
    }
    a
}

fn atom(t: &[String], p: &mut usize, os: &str, v: &str) -> Num {
    let tok = t[*p].clone();
    *p += 1;
    match tok.as_str() {
        "(" => {
            let r = expr_add(t, p, os, v);
            assert_eq!(t[*p], ")");
            *p += 1;
            r
        }
        "-" => bin(Num::I(0), atom(t, p, os, v), "-"),
        "Min" => {
            assert_eq!(t[*p], "(");
            *p += 1;
            let a = expr_add(t, p, os, v);
            assert_eq!(t[*p], ",");
            *p += 1;
            let b = expr_add(t, p, os, v);
            assert_eq!(t[*p], ")");
            *p += 1;
            if a.real() <= b.real() { a } else { b }
        }
        s if s.as_bytes()[0].is_ascii_digit() || s.starts_with('.') => {
            if let Some(h) = s.strip_prefix("0x") {
                Num::I(i128::from_str_radix(h, 16).unwrap())
            } else if s.contains(['.', 'e', 'E']) {
                Num::F(s.parse().unwrap())
            } else if s.len() > 1 && s.starts_with('0') {
                Num::I(i128::from_str_radix(&s[1..], 8).unwrap())
            } else {
                Num::I(s.parse().unwrap())
            }
        }
        s => symbol(s, os, v),
    }
}
