//! Input/output cases mined from upstream's regression expected files
//! (`src/test/regress/expected/*.out`): single-literal statements whose
//! result depends only on a type's I/O functions.
//!
//! - `SELECT 'lit'::type;` / `SELECT type 'lit';` -> value or ERROR text
//! - `INSERT INTO tbl(f1) VALUES ('lit');` -> ok or ERROR text
//! - `pg_input_is_valid('lit', 'type')`, `pg_input_error_info(...)`
//! - `float4send('lit'::float4)` and the `ibits | flt` bit-pattern tables
//!
//! `SET extra_float_digits` lines are followed.

use std::collections::HashMap;

use types::*;

fn regress_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../upstream/src/test/regress")
}

/// Type name as written in SQL -> (type OID, typmod).
fn parse_type(t: &str) -> Option<(Oid, i32)> {
    let t = t.trim();
    let with_len = |prefixes: &[&str]| {
        prefixes.iter().find_map(|p| {
            let rest = t.strip_prefix(p)?.trim_start();
            let n: i32 = rest
                .strip_prefix('(')?
                .strip_suffix(')')?
                .trim()
                .parse()
                .ok()?;
            Some(n + 4)
        })
    };
    Some(match t {
        "int2" | "smallint" => (typoid::INT2, -1),
        "int4" | "integer" | "int" => (typoid::INT4, -1),
        "int8" | "bigint" => (typoid::INT8, -1),
        "float4" | "real" => (typoid::FLOAT4, -1),
        "float8" | "double precision" => (typoid::FLOAT8, -1),
        "bool" | "boolean" => (typoid::BOOL, -1),
        "text" => (typoid::TEXT, -1),
        "name" => (typoid::NAME, -1),
        "oid" => (typoid::OID, -1),
        "\"char\"" => (typoid::CHAR, -1),
        "char" | "character" => (typoid::BPCHAR, 5),
        "bytea" => (typoid::BYTEA, -1),
        "bpchar" => (typoid::BPCHAR, -1),
        "varchar" | "character varying" => (typoid::VARCHAR, -1),
        _ => {
            if let Some(m) = with_len(&["character varying", "varchar"]) {
                (typoid::VARCHAR, m)
            } else {
                (typoid::BPCHAR, with_len(&["character", "char"])?)
            }
        }
    })
}

/// A leading SQL string literal: `'..''..'`, or `E'..'` with backslash
/// escapes (`\\`, `\'`, octal `\ddd`) -> (contents, rest).
fn literal(s: &str) -> Option<(String, &str)> {
    let (e, s) = match s.strip_prefix('E') {
        Some(r) => (true, r),
        None => (false, s),
    };
    let mut chars = s.strip_prefix('\'')?.char_indices().peekable();
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        if c == '\'' {
            if chars.peek().map(|x| x.1) == Some('\'') {
                chars.next();
                out.push('\'');
            } else {
                return Some((out, &s[i + 2..]));
            }
        } else if e && c == '\\' {
            let (_, n) = chars.next()?;
            let Some(mut v) = n.to_digit(8) else {
                out.push(n);
                continue;
            };
            for _ in 0..2 {
                match chars.peek().and_then(|&(_, d)| d.to_digit(8)) {
                    Some(d) => {
                        v = v * 8 + d;
                        chars.next();
                    }
                    None => break,
                }
            }
            out.push(char::from_u32(v)?);
        } else {
            out.push(c);
        }
    }
    None
}

enum Case {
    /// Input then output, or input error.
    Value(Oid, i32, String),
    /// Input only (INSERT).
    Insert(Oid, i32, String),
    IsValid(Oid, i32, String),
    ErrorInfo(Oid, i32, String),
    Send(Oid, String),
    /// `type 'a' OP type 'b'`, checked through the btree cmp builtin.
    Compare(Oid, i32, String, String, String),
}

fn cmp_builtin(oid: Oid) -> Option<&'static str> {
    Some(match oid {
        typoid::BOOL => "btboolcmp",
        typoid::CHAR => "btcharcmp",
        typoid::NAME => "btnamecmp",
        typoid::INT2 => "btint2cmp",
        typoid::INT4 => "btint4cmp",
        typoid::INT8 => "btint8cmp",
        typoid::OID => "btoidcmp",
        typoid::FLOAT4 => "btfloat4cmp",
        typoid::FLOAT8 => "btfloat8cmp",
        typoid::TEXT | typoid::VARCHAR => "bttextcmp",
        typoid::BPCHAR => "bpcharcmp",
        _ => return None,
    })
}

/// Recognize one statement line.
fn parse_stmt(line: &str, tables: &HashMap<String, (Oid, i32)>) -> Option<Case> {
    let stmt = line.strip_suffix(';')?;
    if let Some(rest) = stmt.strip_prefix("SELECT ") {
        // SELECT 'lit'::type [AS x]
        let strip_as = |r: &str| r.split(" AS ").next().unwrap().trim().to_string();
        if let Some((lit, r)) = literal(rest) {
            let ty = strip_as(r.strip_prefix("::")?);
            if ty.contains("::") {
                return None;
            }
            let (oid, m) = parse_type(&ty)?;
            return Some(Case::Value(oid, m, lit));
        }
        for f in ["float4send(", "float8send("] {
            if let Some(r) = rest.strip_prefix(f) {
                let (lit, r) = literal(r)?;
                let (oid, _) = parse_type(r.strip_prefix("::")?.strip_suffix(')')?)?;
                return Some(Case::Send(oid, lit));
            }
        }
        for (f, valid) in [
            ("pg_input_is_valid(", true),
            ("* FROM pg_input_error_info(", false),
        ] {
            if let Some(r) = rest.strip_prefix(f) {
                let (lit, r) = literal(r)?;
                let (ty, r) = literal(r.strip_prefix(", ")?)?;
                if r != ")" {
                    return None;
                }
                let (oid, m) = parse_type(&ty)?;
                return Some(if valid {
                    Case::IsValid(oid, m, lit)
                } else {
                    Case::ErrorInfo(oid, m, lit)
                });
            }
        }
        // SELECT type 'lit' [AS x]
        let q = rest.find(" '")?;
        let (oid, m) = parse_type(&rest[..q])?;
        let (lit, r) = literal(&rest[q + 1..])?;
        if r.is_empty() || r.starts_with(" AS ") {
            return Some(Case::Value(oid, m, lit));
        }
        // SELECT type 'a' OP type 'b' [AS x]
        let (op, r) = r.trim_start().split_once(' ')?;
        let q = r.find(" '")?;
        if parse_type(&r[..q])? != (oid, m) {
            return None;
        }
        let (lit2, r) = literal(&r[q + 1..])?;
        if !(r.is_empty() || r.starts_with(" AS ")) {
            return None;
        }
        return Some(Case::Compare(oid, m, lit, op.to_string(), lit2));
    }
    if let Some(rest) = stmt.strip_prefix("INSERT INTO ") {
        let p = rest.find('(')?;
        let tbl = rest[..p].trim().to_ascii_lowercase();
        let r = rest[p..]
            .strip_prefix("(f1)")
            .or_else(|| rest[p..].strip_prefix("(q1)"))?;
        let r = r
            .trim_start()
            .strip_prefix("VALUES")?
            .trim_start()
            .strip_prefix('(')?;
        let (lit, r) = literal(r)?;
        if r != ")" {
            return None;
        }
        let &(oid, m) = tables.get(&tbl)?;
        return Some(Case::Insert(oid, m, lit));
    }
    None
}

fn hex(b: &[u8]) -> String {
    let mut s = String::from("\\x");
    for c in b {
        s += &format!("{c:02x}");
    }
    s
}

struct Run {
    checked: usize,
    failures: Vec<String>,
}

impl Run {
    fn check(&mut self, what: &str, got: String, want: &str) {
        self.checked += 1;
        if got.trim() != want.trim() {
            self.failures
                .push(format!("{what}\n    want: {want}\n    got:  {got}"));
        }
    }
}

fn result_of(d: &Result<Datum>, oid: Oid, cfg: &OutputConfig) -> String {
    match d {
        Ok(d) => (type_io(oid).unwrap().output)(d, cfg),
        Err(e) => format!("ERROR:  {}", e.message.render()),
    }
}

fn run_file(name: &str, run: &mut Run) -> usize {
    let text = std::fs::read_to_string(regress_dir().join("expected").join(format!("{name}.out")))
        .unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let defaults: HashMap<String, (Oid, i32)> = [
        ("int2_tbl", (typoid::INT2, -1)),
        ("int4_tbl", (typoid::INT4, -1)),
        ("int8_tbl", (typoid::INT8, -1)),
        ("float4_tbl", (typoid::FLOAT4, -1)),
        ("float8_tbl", (typoid::FLOAT8, -1)),
        ("text_tbl", (typoid::TEXT, -1)),
        ("char_tbl", (typoid::BPCHAR, 8)),
        ("varchar_tbl", (typoid::VARCHAR, 8)),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    let mut tables = defaults.clone();
    let mut cfg = OutputConfig::default();
    let before = run.checked;
    for (i, line) in lines.iter().enumerate() {
        let next = lines.get(i + 1).copied().unwrap_or("");
        // Single-value result: header, dashes, value.
        let value = || lines.get(i + 3).copied().unwrap_or("").to_string();
        let error = next.strip_prefix("ERROR:  ");
        if let Some(v) = line.strip_prefix("SET extra_float_digits = ") {
            cfg.extra_float_digits = v.trim_end_matches(';').parse().unwrap();
            continue;
        }
        if let Some(v) = line.strip_prefix("SET bytea_output TO ") {
            cfg.bytea_output = if v.starts_with("escape") {
                ByteaOutput::Escape
            } else {
                ByteaOutput::Hex
            };
            continue;
        }
        if line.starts_with("RESET extra_float_digits") {
            cfg = OutputConfig::default();
            continue;
        }
        if let Some(r) = line
            .strip_prefix("CREATE TEMP TABLE ")
            .or_else(|| line.strip_prefix("CREATE TABLE "))
        {
            if let Some((tbl, ty)) = r.split_once("(f1 ")
                && let Some(t) = ty.strip_suffix(");").and_then(parse_type)
            {
                tables.insert(tbl.trim().to_ascii_lowercase(), t);
            }
            continue;
        }
        if let Some(tbl) = line
            .strip_prefix("DROP TABLE ")
            .and_then(|r| r.strip_suffix(';'))
        {
            let tbl = tbl.to_ascii_lowercase();
            match defaults.get(&tbl) {
                Some(&t) => tables.insert(tbl, t),
                None => tables.remove(&tbl),
            };
            continue;
        }
        // Bit-pattern tables: " \x3ddb7cdfd9d7bdbb |                   1e-10 | ..."
        if let Some(r) = line
            .strip_prefix(" \\x")
            .filter(|r| r.contains('|') && name.starts_with("float"))
        {
            let cols: Vec<&str> = r.split('|').map(str::trim).collect();
            let (bits, flt) = (cols[0], cols[1]);
            let (got, back) = if bits.len() == 8 {
                let v = f32::from_bits(u32::from_str_radix(bits, 16).unwrap());
                (
                    float4out(v, cfg.extra_float_digits),
                    float4in(flt).map(|f| format!("{:08x}", f.to_bits())),
                )
            } else {
                let v = f64::from_bits(u64::from_str_radix(bits, 16).unwrap());
                (
                    float8out(v, cfg.extra_float_digits),
                    float8in(flt).map(|f| format!("{:016x}", f.to_bits())),
                )
            };
            run.check(&format!("{name}: output of bits {bits}"), got, flt);
            if cols.len() == 5 {
                run.check(
                    &format!("{name}: input of {flt}"),
                    back.unwrap_or_default(),
                    bits,
                );
            }
            continue;
        }
        let Some(case) = parse_stmt(line, &tables) else {
            continue;
        };
        let what = format!("{name}:{}: {line}", i + 1);
        match case {
            Case::Value(oid, m, lit) => {
                let want = error.map_or_else(value, |e| format!("ERROR:  {e}"));
                run.check(
                    &what,
                    result_of(&(type_io(oid).unwrap().input)(&lit, m), oid, &cfg),
                    &want,
                );
            }
            Case::Insert(oid, m, lit) => {
                let want = error.map_or("ok".to_string(), |e| format!("ERROR:  {e}"));
                let got = match (type_io(oid).unwrap().input)(&lit, m) {
                    Ok(_) => "ok".to_string(),
                    Err(e) => format!("ERROR:  {}", e.message.render()),
                };
                run.check(&what, got, &want);
            }
            Case::IsValid(oid, m, lit) => {
                let got = if (type_io(oid).unwrap().input)(&lit, m).is_ok() {
                    "t"
                } else {
                    "f"
                };
                run.check(&what, got.into(), &value());
            }
            Case::ErrorInfo(oid, m, lit) => {
                let got = match (type_io(oid).unwrap().input)(&lit, m) {
                    Ok(_) => "|||".to_string(),
                    Err(e) => format!(
                        "{} | {} | {} | {}",
                        e.message.render(),
                        e.detail.clone().map(|d| d.render()).unwrap_or_default(),
                        e.hint.clone().map(|d| d.render()).unwrap_or_default(),
                        e.code.as_str()
                    ),
                };
                let norm = |s: &str| s.split('|').map(str::trim).collect::<Vec<_>>().join("|");
                run.check(&what, norm(&got), &norm(&value()));
            }
            Case::Compare(oid, m, a, op, b) => {
                let input = type_io(oid).unwrap().input;
                let c = builtin(cmp_builtin(oid).unwrap()).unwrap();
                let r = c(&[input(&a, m).unwrap(), input(&b, m).unwrap()])
                    .unwrap()
                    .as_i32();
                let v = match op.as_str() {
                    "=" => r == 0,
                    "<>" | "!=" => r != 0,
                    "<" => r < 0,
                    "<=" => r <= 0,
                    ">" => r > 0,
                    ">=" => r >= 0,
                    _ => continue,
                };
                run.check(&what, boolout(v), &value());
            }
            Case::Send(oid, lit) => {
                let io = type_io(oid).unwrap();
                let got = match (io.input)(&lit, -1) {
                    Ok(d) => hex(&(io.send)(&d)),
                    Err(e) => format!("ERROR:  {}", e.message.render()),
                };
                run.check(
                    &what,
                    got,
                    &error.map_or_else(value, |e| format!("ERROR:  {e}")),
                );
            }
        }
    }
    run.checked - before
}

#[test]
fn upstream_expected_files() {
    let mut run = Run {
        checked: 0,
        failures: vec![],
    };
    let mut counts = vec![];
    for name in [
        "boolean", "int2", "int4", "int8", "float4", "float8", "text", "char", "varchar", "name",
        "strings",
    ] {
        counts.push((name, run_file(name, &mut run)));
    }
    eprintln!("checked per file: {counts:?}");
    assert!(
        run.failures.is_empty(),
        "{} of {} failed:\n{}",
        run.failures.len(),
        run.checked,
        run.failures.join("\n")
    );
    // Guard against the miner silently matching nothing.
    for (name, n) in counts {
        assert!(n >= 2, "only {n} cases found in {name}.out");
    }
}

/// Binary I/O round trips through the dispatch table.
#[test]
fn send_recv_round_trip() {
    let cases: &[(Oid, &str, i32)] = &[
        (typoid::BOOL, "t", -1),
        (typoid::CHAR, "\\377", -1),
        (typoid::INT2, "-32768", -1),
        (typoid::INT4, "2147483647", -1),
        (typoid::INT8, "-9223372036854775808", -1),
        (typoid::OID, "4294967295", -1),
        (typoid::FLOAT4, "-1.5e-40", -1),
        (typoid::FLOAT8, "NaN", -1),
        (typoid::TEXT, "héllo", -1),
        (typoid::VARCHAR, "abc", 8),
        (typoid::BPCHAR, "ab", 8),
        (typoid::NAME, "pg_class", -1),
    ];
    let cfg = OutputConfig::default();
    for &(oid, s, m) in cases {
        let io = type_io(oid).unwrap();
        let d = (io.input)(s, m).unwrap();
        let wire = (io.send)(&d);
        let mut buf = &wire[..];
        let back = (io.recv)(&mut buf, m).unwrap();
        assert!(buf.is_empty(), "recv left bytes for {s}");
        assert_eq!((io.output)(&back, &cfg), (io.output)(&d, &cfg), "{s}");
    }
    let mut short: &[u8] = &[0, 1];
    let e = (type_io(typoid::INT4).unwrap().recv)(&mut short, -1).unwrap_err();
    assert_eq!(e.message.render(), "insufficient data left in message");
    assert_eq!(e.code, errors::sqlstate::PROTOCOL_VIOLATION);
}
