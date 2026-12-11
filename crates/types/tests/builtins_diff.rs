//! Randomized differential test of the P1-21 builtins (LIKE, string,
//! bytea, float math, hash) against the shared stock 19.0 server: random
//! arguments through each function on both sides, comparing output text, or
//! SQLSTATE plus message (and hint) on error.
//!
//! Skips quietly when the stock server (`scripts/stock-server.sh start`) is
//! not running. `BUILTINS_DIFF_N` sets the cases per function (default 40),
//! `BUILTINS_DIFF_SEED` the seed.

use difftest::client::{Client, Config};
use types::*;
use wire::BackendMessage as B;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len() as u64) as usize]
    }
    fn string(&mut self, alphabet: &[&str], max: u64) -> String {
        (0..self.below(max + 1))
            .map(|_| self.pick(alphabet))
            .collect()
    }
}

/// Argument kinds: how to generate a value and what SQL type it has.
#[derive(Clone, Copy)]
enum K {
    /// text with LIKE/regex metacharacters and multibyte characters
    T,
    /// text of 0-2 characters (escape strings, trim sets)
    T2,
    /// text over a hex/base64/base32 alphabet, for decode()
    Enc,
    /// an encode()/decode() format name
    Fmt,
    /// text full of unistr() escapes
    Uni,
    /// pg_size_bytes() input
    Size,
    Num,
    Name,
    Bytea,
    /// int4 anywhere in range, biased to edges and code points
    I,
    /// small int4 (lengths, positions, counts)
    S,
    /// repeat() count: small, or an extreme (never a huge successful result)
    R,
    /// small int8 (bit indexes)
    S8,
    I8,
    I2,
    F,
    F4,
    Bool,
    Char,
}

const ALPHA: &[&str] = &[
    "a", "b", "A", "B", "%", "_", "\\", "é", "日", " ", "x", "'", "\"", "1", "[", "]", "(", ")",
    "^", "$", ".", "|", "*", "+", "?", "{", "}", "#", "z", "-", "ß", "😀",
];
const ENC: &[&str] = &[
    "0", "1", "9", "a", "f", "F", "g", "A", "V", "W", "Z", "z", "+", "/", "-", "_", "=", " ", "\n",
    "\\", "é", "*", "4", "2", "7",
];

fn arg(r: &mut Rng, k: K) -> (String, Oid, &'static str) {
    use typoid::*;
    match k {
        K::T => (r.string(ALPHA, 8), TEXT_OID, "text"),
        K::T2 => (r.string(ALPHA, 2), TEXT_OID, "text"),
        K::Enc => (r.string(ENC, 12), TEXT_OID, "text"),
        K::Fmt => (
            r.pick(&[
                "hex",
                "base64",
                "base64url",
                "base32hex",
                "escape",
                "HEX",
                "bogus",
            ])
            .into(),
            TEXT_OID,
            "text",
        ),
        K::Uni => {
            let pick = &[
                "\\",
                "\\",
                "0",
                "1",
                "D",
                "d",
                "8",
                "C",
                "F",
                "u",
                "U",
                "+",
                "0",
                "0",
                "a",
                "é",
                "\\D83D",
                "\\DE00",
                "\\u00e9",
                "\\+01F600",
                "\\U0001F600",
                "\\0000",
                "\\+110000",
            ];
            (r.string(pick, 6), TEXT_OID, "text")
        }
        K::Size => {
            let pick = &[
                " ", "1", "2", "9", "0", ".", "-", "+", "e", "E", "k", "B", "M", "G", "T", "P",
                "bytes", "kB", "mb", " 10", "x", "5",
            ];
            (r.string(pick, 6), TEXT_OID, "text")
        }
        K::Num => {
            let digits = &["0", "1", "2", "5", "9"];
            let mut v = format!("{}{}", r.pick(&["", "-"]), r.string(digits, 22));
            if v.trim_start_matches('-').is_empty() {
                v.push('7');
            }
            if r.below(3) == 0 {
                v += &format!(".{}", r.string(digits, 3));
            }
            (v, typoid::NUMERIC, "numeric")
        }
        K::Name => (r.string(ALPHA, 8), NAME, "name"),
        K::Bytea => {
            let n = r.below(9);
            let pool = [0u8, 0xff, b'%', b'_', b'\\', b'a', b'b', 0x80, 7, b'x'];
            let s: String = (0..n)
                .map(|_| {
                    let b = if r.below(2) == 0 {
                        pool[r.below(pool.len() as u64) as usize]
                    } else {
                        r.below(256) as u8
                    };
                    format!("{b:02x}")
                })
                .collect();
            (format!("\\x{s}"), BYTEA, "bytea")
        }
        K::I => {
            let v: i64 = match r.below(6) {
                0 => r.below(20) as i64 - 5,
                1 => r.below(400) as i64,
                2 => r.below(0x110010) as i64,
                3 => *[i32::MIN as i64, i32::MAX as i64, 0xD800, 0x10FFFF, 0x110000]
                    .get(r.below(5) as usize)
                    .unwrap(),
                _ => r.next() as i32 as i64,
            };
            (v.to_string(), INT4, "int4")
        }
        K::S => {
            let v: i64 = if r.below(15) == 0 {
                *[i32::MIN as i64, i32::MAX as i64, 268435455, -1]
                    .get(r.below(4) as usize)
                    .unwrap()
            } else {
                r.below(24) as i64 - 4
            };
            (v.to_string(), INT4, "int4")
        }
        K::R => {
            let v: i64 = match r.below(15) {
                0 => i32::MAX as i64,
                1 => i32::MIN as i64,
                _ => r.below(24) as i64 - 4,
            };
            (v.to_string(), INT4, "int4")
        }
        K::S8 => ((r.below(90) as i64 - 4).to_string(), INT8, "int8"),
        K::I8 => {
            let v = match r.below(3) {
                0 => r.below(40) as i64 - 20,
                1 => *[i64::MIN, i64::MAX, -1, 1 << 32]
                    .get(r.below(4) as usize)
                    .unwrap(),
                _ => r.next() as i64,
            };
            (v.to_string(), INT8, "int8")
        }
        K::I2 => ((r.next() as i16).to_string(), INT2, "int2"),
        K::F | K::F4 => {
            let v = if r.below(2) == 0 {
                r.pick(&[
                    "0",
                    "-0",
                    "1",
                    "-1",
                    "0.5",
                    "-0.5",
                    "2",
                    "3",
                    "30",
                    "45",
                    "60",
                    "90",
                    "120",
                    "135",
                    "150",
                    "180",
                    "210",
                    "270",
                    "360",
                    "-45",
                    "-90",
                    "1e308",
                    "-1e308",
                    "1e-308",
                    "5e-324",
                    "Infinity",
                    "-Infinity",
                    "NaN",
                    "0.1",
                    "1.5",
                    "-2.5",
                    "100",
                    "1e10",
                    "720",
                    "-720",
                    "0.25",
                    "0.75",
                    "1.0000001",
                    "710",
                    "-746",
                    "1e-200",
                    "1e200",
                    "0.9999",
                    "-0.9999",
                ])
                .to_string()
            } else {
                let m = (r.next() % 2_000_000) as f64 / 1000.0 - 1000.0;
                let e = r.below(9) as i32 - 4;
                format!("{}", m * 10f64.powi(e))
            };
            if matches!(k, K::F) {
                (v, FLOAT8, "float8")
            } else {
                (v, FLOAT4, "float4")
            }
        }
        K::Bool => (r.pick(&["true", "false"]).into(), BOOL, "bool"),
        K::Char => (
            r.pick(&["a", "Z", "", "é", "\x7f"]).into(),
            CHAR,
            "\"char\"",
        ),
    }
}

const TEXT_OID: Oid = typoid::TEXT;

fn stock() -> Option<Client> {
    let dirs = ["../../../../../build/sock", "../../build/sock"];
    dirs.iter().find_map(|d| {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(d);
        let cfg = Config {
            host: std::fs::canonicalize(dir).ok()?.to_str()?.to_string(),
            port: 54320,
            user: "postgres".into(),
            dbname: "postgres".into(),
            params: vec![],
            timeout: Some(std::time::Duration::from_secs(60)),
        };
        Client::connect(&cfg).ok()
    })
}

/// One value, or `ERROR <sqlstate>: <message> [HINT: ..]`, from stock.
fn query(c: &mut Client, sql: &str) -> String {
    let o = c.run(sql, None, false, false);
    assert!(o.lost.is_none(), "lost connection on {sql}: {:?}", o.lost);
    for m in o.msgs {
        match m {
            B::DataRow(cols) => {
                return cols
                    .into_iter()
                    .map(|c| c.map_or("NULL".into(), |v| String::from_utf8(v).unwrap()))
                    .collect::<Vec<_>>()
                    .join("|");
            }
            B::ErrorResponse(f) => {
                let get = |k: u8| {
                    f.iter()
                        .find(|x| x.0 == k)
                        .map(|x| String::from_utf8_lossy(&x.1).into_owned())
                };
                let mut s = format!("ERROR {}: {}", get(b'C').unwrap(), get(b'M').unwrap());
                if let Some(h) = get(b'H') {
                    s += &format!(" HINT: {h}");
                }
                return s;
            }
            _ => {}
        }
    }
    String::new()
}

fn show_err(e: &PgError) -> String {
    let mut s = format!("ERROR {}: {}", e.code.as_str(), e.message.render());
    if let Some(h) = &e.hint {
        s += &format!(" HINT: {}", h.render());
    }
    s
}

/// `'lit'::type`, with quotes doubled.
fn sql_lit(v: &str, typ: &str) -> String {
    format!("'{}'::{typ}", v.replace('\'', "''"))
}

/// Functions whose libm (Apple's, on the reference platform) we can't call
/// and only approximate to the last ulp.
const APPROX: &[&str] = &["dasinh", "dacosh", "datanh"];

fn within_ulp(a: &str, b: &str) -> bool {
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(x), Ok(y)) => (x.to_bits() as i64 - y.to_bits() as i64).abs() <= 4,
        _ => false,
    }
}

/// Replace `$1`..`$9` in one pass (values may contain `$n` themselves).
fn subst(template: &str, args: &[(String, Oid, &str)]) -> String {
    let mut out = String::new();
    let mut it = template.chars().peekable();
    while let Some(c) = it.next() {
        match (c, it.peek().and_then(|d| d.to_digit(10))) {
            ('$', Some(d)) => {
                it.next();
                let (v, _, t) = &args[d as usize - 1];
                out += &sql_lit(v, t);
            }
            _ => out.push(c),
        }
    }
    out
}

struct Case {
    sql: &'static str,
    prosrc: &'static str,
    args: &'static [K],
    ret: Oid,
}

fn cases() -> Vec<Case> {
    use K::*;
    use typoid::*;
    macro_rules! c {
        ($($sql:literal, $p:literal, [$($k:ident),*], $ret:ident;)*) => {
            vec![$(Case { sql: $sql, prosrc: $p, args: &[$($k),*], ret: $ret }),*]
        };
    }
    c! {
        "$1 LIKE $2", "textlike", [T, T], BOOL;
        "$1 NOT LIKE $2", "textnlike", [T, T], BOOL;
        "$1 ILIKE $2", "texticlike", [T, T], BOOL;
        "$1 NOT ILIKE $2", "texticnlike", [T, T], BOOL;
        "$1 LIKE $2", "namelike", [Name, T], BOOL;
        "$1 ILIKE $2", "nameiclike", [Name, T], BOOL;
        "$1 LIKE $2", "bytealike", [Bytea, Bytea], BOOL;
        "like_escape($1, $2)", "like_escape", [T, T2], TEXT;
        "like_escape($1, $2)", "like_escape_bytea", [Bytea, Bytea], BYTEA;
        "similar_to_escape($1)", "similar_to_escape_1", [T], TEXT;
        "similar_to_escape($1, $2)", "similar_to_escape_2", [T, T2], TEXT;
        "lower($1)", "lower", [T], TEXT;
        "upper($1)", "upper", [T], TEXT;
        "initcap($1)", "initcap", [T], TEXT;
        "casefold($1)", "casefold", [T], TEXT;
        "lpad($1, $2, $3)", "lpad", [T, S, T2], TEXT;
        "rpad($1, $2, $3)", "rpad", [T, S, T2], TEXT;
        "btrim($1, $2)", "btrim", [T, T2], TEXT;
        "btrim($1)", "btrim1", [T], TEXT;
        "ltrim($1, $2)", "ltrim", [T, T2], TEXT;
        "ltrim($1)", "ltrim1", [T], TEXT;
        "rtrim($1, $2)", "rtrim", [T, T2], TEXT;
        "translate($1, $2, $3)", "translate", [T, T2, T2], TEXT;
        "ascii($1)", "ascii", [T], INT4;
        "chr($1)", "chr", [I], TEXT;
        "repeat($1, $2)", "repeat", [T2, R], TEXT;
        "substr($1, $2, $3)", "text_substr", [T, S, S], TEXT;
        "substr($1, $2)", "text_substr_no_len", [T, S], TEXT;
        "overlay($1 placing $2 from $3 for $4)", "textoverlay", [T, T2, S, S], TEXT;
        "overlay($1 placing $2 from $3)", "textoverlay_no_len", [T, T2, S], TEXT;
        "position($2 in $1)", "textpos", [T, T2], INT4;
        "replace($1, $2, $3)", "replace_text", [T, T2, T2], TEXT;
        "split_part($1, $2, $3)", "split_part", [T, T2, S], TEXT;
        "left($1, $2)", "text_left", [T, S], TEXT;
        "right($1, $2)", "text_right", [T, S], TEXT;
        "reverse($1)", "text_reverse", [T], TEXT;
        "starts_with($1, $2)", "text_starts_with", [T, T2], BOOL;
        "to_hex($1)", "to_hex32", [I], TEXT;
        "to_hex($1)", "to_hex64", [I8], TEXT;
        "to_bin($1)", "to_bin32", [I], TEXT;
        "to_oct($1)", "to_oct64", [I8], TEXT;
        "quote_ident($1)", "quote_ident", [T], TEXT;
        "quote_literal($1)", "quote_literal", [T], TEXT;
        "unistr($1)", "unistr", [Uni], TEXT;
        "pg_size_pretty($1)", "pg_size_pretty", [I8], TEXT;
        "pg_size_pretty($1)", "pg_size_pretty_numeric", [Num], TEXT;
        "pg_size_bytes($1)", "pg_size_bytes", [Size], INT8;
        "$1 ~<~ $2", "text_pattern_lt", [T, T], BOOL;
        "$1 ~>=~ $2", "text_pattern_ge", [T, T], BOOL;
        "bttext_pattern_cmp($1, $2)", "bttext_pattern_cmp", [T, T], INT4;
        "md5($1)", "md5_text", [T], TEXT;
        "md5($1)", "md5_bytea", [Bytea], TEXT;
        "sha224($1)", "sha224_bytea", [Bytea], BYTEA;
        "sha256($1)", "sha256_bytea", [Bytea], BYTEA;
        "sha384($1)", "sha384_bytea", [Bytea], BYTEA;
        "sha512($1)", "sha512_bytea", [Bytea], BYTEA;
        "crc32($1)", "crc32_bytea", [Bytea], INT8;
        "crc32c($1)", "crc32c_bytea", [Bytea], INT8;
        "encode($1, $2)", "binary_encode", [Bytea, Fmt], TEXT;
        "decode($1, $2)", "binary_decode", [Enc, Fmt], BYTEA;
        "decode($1, $2)", "binary_decode", [T, Fmt], BYTEA;
        "$1::bytea", "", [T], BYTEA;
        "$1::bytea", "", [Enc], BYTEA;
        "octet_length($1)", "byteaoctetlen", [Bytea], INT4;
        "$1 || $2", "byteacat", [Bytea, Bytea], BYTEA;
        "$1 < $2", "bytealt", [Bytea, Bytea], BOOL;
        "byteacmp($1, $2)", "byteacmp", [Bytea, Bytea], INT4;
        "btnamecmp($1, $2)", "btnamecmp", [Name, Name], INT4;
        "bttextcmp($1, $2)", "bttextcmp", [T, T], INT4;
        "bpcharcmp($1, $2)", "bpcharcmp", [T, T], INT4;
        "substring($1 from $2 for $3)", "bytea_substr", [Bytea, S, S], BYTEA;
        "substring($1 from $2)", "bytea_substr_no_len", [Bytea, S], BYTEA;
        "overlay($1 placing $2 from $3 for $4)", "byteaoverlay", [Bytea, Bytea, S, S], BYTEA;
        "position($2 in $1)", "byteapos", [Bytea, Bytea], INT4;
        "get_byte($1, $2)", "byteaGetByte", [Bytea, S], INT4;
        "set_byte($1, $2, $3)", "byteaSetByte", [Bytea, S, I], BYTEA;
        "get_bit($1, $2)", "byteaGetBit", [Bytea, S8], INT4;
        "set_bit($1, $2, $3)", "byteaSetBit", [Bytea, S8, S], BYTEA;
        "bit_count($1)", "bytea_bit_count", [Bytea], INT8;
        "reverse($1)", "bytea_reverse", [Bytea], BYTEA;
        "btrim($1, $2)", "byteatrim", [Bytea, Bytea], BYTEA;
        "ltrim($1, $2)", "bytealtrim", [Bytea, Bytea], BYTEA;
        "rtrim($1, $2)", "byteartrim", [Bytea, Bytea], BYTEA;
        "$1::int2", "bytea_int2", [Bytea], INT2;
        "$1::int4", "bytea_int4", [Bytea], INT4;
        "$1::int8", "bytea_int8", [Bytea], INT8;
        "$1::bytea", "int4_bytea", [I], BYTEA;
        "$1::bytea", "int8_bytea", [I8], BYTEA;
        "float8send($1)", "float8send", [F], BYTEA;
        "textsend($1)", "textsend", [T], BYTEA;
        "power($1, $2)", "dpow", [F, F], FLOAT8;
        "exp($1)", "dexp", [F], FLOAT8;
        "ln($1)", "dlog1", [F], FLOAT8;
        "log($1)", "dlog10", [F], FLOAT8;
        "acos($1)", "dacos", [F], FLOAT8;
        "asin($1)", "dasin", [F], FLOAT8;
        "atan($1)", "datan", [F], FLOAT8;
        "atan2($1, $2)", "datan2", [F, F], FLOAT8;
        "cos($1)", "dcos", [F], FLOAT8;
        "sin($1)", "dsin", [F], FLOAT8;
        "tan($1)", "dtan", [F], FLOAT8;
        "cot($1)", "dcot", [F], FLOAT8;
        "acosd($1)", "dacosd", [F], FLOAT8;
        "asind($1)", "dasind", [F], FLOAT8;
        "atand($1)", "datand", [F], FLOAT8;
        "atan2d($1, $2)", "datan2d", [F, F], FLOAT8;
        "cosd($1)", "dcosd", [F], FLOAT8;
        "sind($1)", "dsind", [F], FLOAT8;
        "tand($1)", "dtand", [F], FLOAT8;
        "cotd($1)", "dcotd", [F], FLOAT8;
        "degrees($1)", "degrees", [F], FLOAT8;
        "radians($1)", "radians", [F], FLOAT8;
        "sinh($1)", "dsinh", [F], FLOAT8;
        "cosh($1)", "dcosh", [F], FLOAT8;
        "tanh($1)", "dtanh", [F], FLOAT8;
        "asinh($1)", "dasinh", [F], FLOAT8;
        "acosh($1)", "dacosh", [F], FLOAT8;
        "atanh($1)", "datanh", [F], FLOAT8;
        "pi()", "dpi", [], FLOAT8;
        "width_bucket($1, $2, $3, $4)", "width_bucket_float8", [F, F, F, S], INT4;
        "in_range($1, $2, $3, $4, $5)", "in_range_float8_float8", [F, F, F, Bool, Bool], BOOL;
        "in_range($1, $2, $3, $4, $5)", "in_range_float4_float8", [F4, F4, F, Bool, Bool], BOOL;
        "in_range($1, $2, $3, $4, $5)", "in_range_int4_int8", [I, I, I8, Bool, Bool], BOOL;
        "in_range($1, $2, $3, $4, $5)", "in_range_int8_int8", [I8, I8, I8, Bool, Bool], BOOL;
        "in_range($1, $2, $3, $4, $5)", "in_range_int2_int4", [I2, I2, I, Bool, Bool], BOOL;
        "int4inc($1)", "int4inc", [I], INT4;
        "int8inc($1)", "int8inc", [I8], INT8;
        "hashint2($1)", "hashint2", [I2], INT4;
        "hashint4($1)", "hashint4", [I], INT4;
        "hashint4extended($1, $2)", "hashint4extended", [I, I8], INT8;
        "hashint8($1)", "hashint8", [I8], INT4;
        "hashint8extended($1, $2)", "hashint8extended", [I8, I8], INT8;
        "hashfloat8($1)", "hashfloat8", [F], INT4;
        "hashfloat4extended($1, $2)", "hashfloat4extended", [F4, I8], INT8;
        "hashtext($1)", "hashtext", [T], INT4;
        "hashtextextended($1, $2)", "hashtextextended", [T, I8], INT8;
        "hashname($1)", "hashname", [Name], INT4;
        "hashbpchar($1::bpchar)", "hashbpchar", [T], INT4;
        "hashbytea($1)", "hashbytea", [Bytea], INT4;
        "hashbool($1)", "hashbool", [Bool], INT4;
        "hashchar($1)", "hashchar", [Char], INT4;
        "hashoid($1::oid)", "hashoid", [I], INT4;
    }
}

/// Our result for `case` on literal arguments, rendered like stock's.
fn ours(case: &Case, args: &[(String, Oid)], cfg: &OutputConfig) -> String {
    let datums: Result<Vec<Datum>> = args
        .iter()
        .map(|(v, t)| (type_io(*t).unwrap().input)(v, -1))
        .collect();
    let r = datums.and_then(|d| {
        if case.prosrc.is_empty() {
            // A cast through text I/O: the argument is the input string.
            return (type_io(case.ret).unwrap().input)(&args[0].0, -1);
        }
        let f = builtin(case.prosrc).unwrap_or_else(|| panic!("no builtin {}", case.prosrc));
        f(&d)
    });
    match r {
        Ok(d) => (type_io(case.ret).unwrap().output)(&d, cfg),
        Err(e) => show_err(&e),
    }
}

/// `format()` with random format strings over three text arguments (one
/// sometimes NULL) and an int4.
#[test]
fn format_against_stock() {
    let Some(mut c) = stock() else { return };
    let mut r = Rng(7);
    let spec = &[
        "%", "s", "I", "L", "1", "2", "3", "4", "$", "*", "-", "x", " ", "0", "d", "é",
    ];
    let (mut fails, mut ok) = (vec![], 0);
    for _ in 0..3000 {
        let fmt = match r.below(3) {
            0 => r.string(spec, 8),
            _ => (0..1 + r.below(3))
                .map(|_| {
                    format!(
                        "%{}{}",
                        r.string(&["1$", "-", "*", "5", "2$", "*4$", ""], 2),
                        r.pick(&["s", "I", "L"])
                    )
                })
                .collect(),
        };
        let texts: Vec<Option<String>> = (0..3)
            .map(|_| (r.below(5) != 0).then(|| r.string(ALPHA, 4)))
            .collect();
        let width = r.below(14) as i32 - 7;
        let sql_arg = |t: &Option<String>| {
            t.as_ref()
                .map_or("NULL::text".into(), |v| sql_lit(v, "text"))
        };
        let sql = format!(
            "select format({}, {}, {}, {}, {width})",
            sql_lit(&fmt, "text"),
            sql_arg(&texts[0]),
            sql_arg(&texts[1]),
            sql_arg(&texts[2])
        );
        let theirs = query(&mut c, &sql);
        let mut args: Vec<FormatArg> = texts
            .iter()
            .map(|t| FormatArg {
                text: t.as_ref().map(|v| v.as_bytes().to_vec()),
                int: None,
            })
            .collect();
        args.push(FormatArg {
            text: Some(width.to_string().into_bytes()),
            int: Some(width),
        });
        let mine = match text_format(fmt.as_bytes(), &args, false) {
            Ok(v) => String::from_utf8(v).unwrap(),
            Err(e) => show_err(&e),
        };
        ok += !theirs.starts_with("ERROR") as usize;
        if mine != theirs {
            fails.push(format!("{sql}\n  stock: {theirs}\n  ours:  {mine}"));
        }
    }
    eprintln!(
        "format: 3000 cases, {ok} without error, {} differ",
        fails.len()
    );
    assert!(ok > 1000);
    assert!(
        fails.is_empty(),
        "{} differ:\n{}",
        fails.len(),
        fails[..fails.len().min(30)].join("\n")
    );
}

#[test]
fn random_against_stock() {
    let Some(mut c) = stock() else {
        eprintln!("stock server not running on port 54320; skipping");
        return;
    };
    let n: usize = std::env::var("BUILTINS_DIFF_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(40);
    let seed = std::env::var("BUILTINS_DIFF_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x2545F4914F6CDD1Du64);
    let mut r = Rng(seed);
    let mut cfg = OutputConfig::default();
    let mut fails = vec![];
    let mut checked = 0;
    for (round, output) in [ByteaOutput::Hex, ByteaOutput::Escape]
        .into_iter()
        .enumerate()
    {
        cfg.bytea_output = output;
        let set = if round == 0 { "hex" } else { "escape" };
        query(&mut c, &format!("set bytea_output = {set}"));
        for case in cases() {
            // Escape output only matters for bytea results.
            if round == 1 && case.ret != typoid::BYTEA {
                continue;
            }
            let reps = if case.args.is_empty() { 1 } else { n };
            for _ in 0..reps {
                let args: Vec<(String, Oid, &str)> =
                    case.args.iter().map(|&k| arg(&mut r, k)).collect();
                let sql = format!("select {}", subst(case.sql, &args));
                let theirs = query(&mut c, &sql);
                let plain: Vec<(String, Oid)> =
                    args.iter().map(|(v, t, _)| (v.clone(), *t)).collect();
                let mine = ours(&case, &plain, &cfg);
                checked += 1;
                if mine != theirs && !(APPROX.contains(&case.prosrc) && within_ulp(&mine, &theirs))
                {
                    fails.push(format!("{sql}\n  stock: {theirs}\n  ours:  {mine}"));
                }
            }
        }
    }
    eprintln!("{checked} cases checked, {} differ", fails.len());
    assert!(
        fails.is_empty(),
        "{} of {checked} differ:\n{}",
        fails.len(),
        fails[..fails.len().min(200)].join("\n")
    );
}
