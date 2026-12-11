//! LIKE / ILIKE / SIMILAR TO cases mined from upstream's strings test:
//!
//! - `SELECT 'a' [NOT] [I]LIKE 'p' [ESCAPE 'e'] AS "true";` (and the
//!   multi-column `'a' LIKE 'p' as t, ...` lines): the alias is the answer.
//! - `EXPLAIN ... f1 SIMILAR TO 'p' [ESCAPE 'e']` in strings.out: the plan's
//!   `Filter: (f1 ~ '<regex>'::text)` is `similar_to_escape`'s output.

use types::*;

fn regress(f: &str) -> String {
    let p =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../upstream/src/test/regress");
    std::fs::read_to_string(p.join(f)).unwrap()
}

/// A leading SQL literal `'..''..'`, optional `::type`; -> (value, type, rest).
fn lit(s: &str) -> Option<(String, &str, &str)> {
    let s = s.trim_start();
    let mut out = String::new();
    let b = s.strip_prefix('\'')?;
    let mut chars = b.char_indices().peekable();
    let rest = loop {
        let (i, c) = chars.next()?;
        if c == '\'' {
            if chars.peek().map(|x| x.1) == Some('\'') {
                chars.next();
                out.push('\'');
                continue;
            }
            break &b[i + 1..];
        }
        out.push(c);
    };
    match rest.strip_prefix("::") {
        Some(r) => {
            let n = r.find(|c: char| !c.is_alphanumeric()).unwrap_or(r.len());
            Some((out, &r[..n], &r[n..]))
        }
        None => Some((out, "text", rest)),
    }
}

/// One `'a' [NOT] [I]LIKE 'p' [ESCAPE 'e']` expression -> its value.
fn eval_like(expr: &str) -> Option<bool> {
    let (a, ta, rest) = lit(expr)?;
    let rest = rest.trim_start();
    let (not, rest) = match rest.strip_prefix("NOT ") {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let (ilike, rest) = if let Some(r) = rest.strip_prefix("ILIKE") {
        (true, r)
    } else {
        (false, rest.strip_prefix("LIKE")?)
    };
    let (p, _, rest) = lit(rest)?;
    let p = match rest.trim_start().strip_prefix("ESCAPE") {
        Some(r) => {
            let (e, _, _) = lit(r)?;
            if ta == "bytea" {
                like_escape_bytea(p.as_bytes(), e.as_bytes()).unwrap()
            } else {
                like_escape(p.as_bytes(), e.as_bytes(), false).unwrap()
            }
        }
        None => p.into_bytes(),
    };
    let a = a.into_bytes();
    let r = match (ta, ilike) {
        ("bytea", _) => bytealike(&a, &p),
        (_, true) => texticlike(&a, &p, false),
        (_, false) => textlike(&a, &p, false),
    }
    .unwrap();
    Some(r != not)
}

#[test]
fn like_cases() {
    let sql = regress("sql/strings.sql");
    let mut n = 0;
    for line in sql.lines() {
        let Some(body) = line.strip_prefix("SELECT ") else {
            continue;
        };
        let Some(body) = body.strip_suffix(';') else {
            continue;
        };
        if !body.contains("LIKE") {
            continue;
        }
        // Split "expr AS alias, expr as alias, ..." at top level.
        for item in body.split(", ") {
            let Some(i) = item.rfind(" AS ").or_else(|| item.rfind(" as ")) else {
                continue;
            };
            let (expr, alias) = (&item[..i], item[i + 4..].trim_matches('"'));
            let want = match alias.to_ascii_lowercase().as_str() {
                "true" | "t" => true,
                "false" | "f" => false,
                _ => continue,
            };
            if let Some(got) = eval_like(expr) {
                assert_eq!(got, want, "{expr}");
                n += 1;
            }
        }
    }
    assert!(n >= 70, "only {n} LIKE cases found");
}

#[test]
fn similar_to_escape_cases() {
    let out = regress("expected/strings.out");
    let lines: Vec<&str> = out.lines().collect();
    let mut n = 0;
    for (i, line) in lines.iter().enumerate() {
        let Some(rest) = line.split(" SIMILAR TO ").nth(1) else {
            continue;
        };
        if !line.starts_with("EXPLAIN") {
            continue;
        }
        let (pat, _, rest) = lit(rest).unwrap();
        let esc = rest
            .trim_start()
            .strip_prefix("ESCAPE")
            .map(|r| lit(r).unwrap().0);
        let filter = lines[i + 1..]
            .iter()
            .find_map(|l| l.trim().strip_prefix("Filter: (f1 ~ "))
            .unwrap();
        let (want, _, _) = lit(filter).unwrap();
        let got = similar_escape(pat.as_bytes(), esc.as_deref().map(str::as_bytes)).unwrap();
        assert_eq!(String::from_utf8(got).unwrap(), want, "{line}");
        n += 1;
    }
    assert!(n >= 9, "only {n} SIMILAR TO cases found");
    let e = similar_escape(b"_bcd#%", Some(b"##")).unwrap_err();
    assert_eq!(e.message.render(), "invalid escape string");
    let e = similar_escape(b"a*#\"%#\"g*#\"x", Some(b"#")).unwrap_err();
    assert_eq!(
        e.message.render(),
        "SQL regular expression may not contain more than two escape-double-quote separators"
    );
}
