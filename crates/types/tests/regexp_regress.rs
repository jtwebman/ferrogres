//! The regular-expression statements of upstream's strings test, replayed
//! from expected/strings.out: every statement using `~`, `SIMILAR`,
//! `SUBSTRING(.. FROM/SIMILAR ..)` or a `regexp_*` function is evaluated
//! with a tiny evaluator over `types::regexp` (literal arguments only) and
//! its rows or error compared with the expected block.

use types::regexp::*;
use types::*;

#[derive(Clone, Debug, PartialEq)]
enum V {
    Null,
    T(Vec<u8>),
    I(i64),
    B(bool),
    A(Vec<Option<Vec<u8>>>),
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Str(Vec<u8>),
    Num(i64),
    Id(String),
    P(&'static str),
}

fn lex(sql: &str) -> Option<Vec<Tok>> {
    let s = sql.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < s.len() {
        let c = s[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c == b'-' && s.get(i + 1) == Some(&b'-') {
            while i < s.len() && s[i] != b'\n' {
                i += 1;
            }
        } else if c == b'\'' || ((c == b'E' || c == b'e') && s.get(i + 1) == Some(&b'\'')) {
            let esc = c != b'\'';
            i += if esc { 2 } else { 1 };
            let mut v = Vec::new();
            loop {
                let c = *s.get(i)?;
                i += 1;
                if c == b'\'' {
                    if s.get(i) == Some(&b'\'') {
                        v.push(b'\'');
                        i += 1;
                        continue;
                    }
                    break;
                }
                if esc && c == b'\\' {
                    let d = s[i];
                    i += 1;
                    v.push(match d {
                        b'n' => b'\n',
                        b't' => b'\t',
                        b'r' => b'\r',
                        b'b' => 8,
                        b'f' => 12,
                        d => d,
                    });
                    continue;
                }
                v.push(c);
            }
            out.push(Tok::Str(v));
        } else if c == b'$' {
            let end = i + 1 + s[i + 1..].iter().position(|&b| b == b'$')?;
            let tag = &s[i..=end];
            let body = end + 1;
            let close = body + s[body..].windows(tag.len()).position(|w| w == tag)?;
            out.push(Tok::Str(s[body..close].to_vec()));
            i = close + tag.len();
        } else if c.is_ascii_digit() {
            let st = i;
            while i < s.len() && s[i].is_ascii_digit() {
                i += 1;
            }
            out.push(Tok::Num(sql[st..i].parse().ok()?));
        } else if c.is_ascii_alphabetic() || c == b'_' || c == b'"' {
            let st = i;
            if c == b'"' {
                i += 1 + s[i + 1..].iter().position(|&b| b == b'"')? + 1;
                out.push(Tok::Id(sql[st + 1..i - 1].to_string()));
                continue;
            }
            while i < s.len() && (s[i].is_ascii_alphanumeric() || s[i] == b'_') {
                i += 1;
            }
            out.push(Tok::Id(sql[st..i].to_ascii_lowercase()));
        } else {
            let ps = ["!~*", "!~", "~*", "||", "~", "(", ")", ",", ";", "=", "-"];
            let p = ps.iter().find(|p| sql[i..].starts_with(*p))?;
            out.push(Tok::P(p));
            i += p.len();
        }
    }
    Some(out)
}

struct Ev<'a> {
    t: &'a [Tok],
    i: usize,
    cache: RegexCache,
    /// Column values of the FROM item, by alias.
    row: Option<(String, V)>,
}

type Res<T> = Result<T, PgError>;

fn tb(v: &V) -> &[u8] {
    match v {
        V::T(b) => b,
        _ => panic!("not text: {v:?}"),
    }
}

impl Ev<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn kw(&mut self, k: &str) -> bool {
        if self.peek() == Some(&Tok::Id(k.into())) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn p(&mut self, p: &str) -> bool {
        if matches!(self.peek(), Some(Tok::P(x)) if *x == p) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    /// expr := concat [op concat] [IS [NOT] NULL]
    fn expr(&mut self) -> Option<Res<V>> {
        let a = self.concat()?;
        let mut r = (|| -> Option<Res<V>> {
            for (op, neg, icase) in [
                ("~", false, false),
                ("~*", false, true),
                ("!~", true, false),
                ("!~*", true, true),
            ] {
                if self.p(op) {
                    let b = self.concat()?;
                    return Some((|| {
                        let (a, b) = (a?, b?);
                        if a == V::Null || b == V::Null {
                            return Ok(V::Null);
                        }
                        let m = if icase {
                            texticregexeq(&mut self.cache, tb(&a), tb(&b))?
                        } else {
                            textregexeq(&mut self.cache, tb(&a), tb(&b))?
                        };
                        Ok(V::B(m != neg))
                    })());
                }
            }
            if self.p("=") {
                let b = self.concat()?;
                return Some((|| Ok(V::B(a? == b?)))());
            }
            let not = self.kw("not");
            if self.kw("similar") {
                if !self.kw("to") {
                    return None;
                }
                let p = self.concat()?;
                let e = if self.kw("escape") {
                    Some(self.concat()?)
                } else {
                    None
                };
                return Some((|| {
                    let (a, p) = (a?, p?);
                    let e = e.transpose()?;
                    if a == V::Null || p == V::Null || e == Some(V::Null) {
                        return Ok(V::Null);
                    }
                    let re = similar_escape(tb(&p), e.as_ref().map(tb))?;
                    Ok(V::B(textregexeq(&mut self.cache, tb(&a), &re)? != not))
                })());
            }
            if not {
                return None;
            }
            Some(a)
        })()?;
        if self.kw("is") {
            let not = self.kw("not");
            if !self.kw("null") {
                return None;
            }
            r = r.map(|v| V::B((v == V::Null) != not));
        }
        Some(r)
    }

    fn concat(&mut self) -> Option<Res<V>> {
        let mut a = self.primary()?;
        while self.p("||") {
            let b = self.primary()?;
            a = (|| {
                let (a, b) = (a?, b?);
                Ok(match (a, b) {
                    (V::T(mut x), V::T(y)) => {
                        x.extend(y);
                        V::T(x)
                    }
                    _ => V::Null,
                })
            })();
        }
        Some(a)
    }

    fn primary(&mut self) -> Option<Res<V>> {
        let t = self.peek()?.clone();
        self.i += 1;
        match t {
            Tok::Str(s) => Some(Ok(V::T(s))),
            Tok::Num(n) => Some(Ok(V::I(n))),
            Tok::P("-") => match self.primary()? {
                Ok(V::I(n)) => Some(Ok(V::I(-n))),
                _ => None,
            },
            Tok::Id(id) if id == "null" => Some(Ok(V::Null)),
            Tok::Id(id) if self.p("(") => {
                if id == "substring" {
                    return self.substring();
                }
                let mut args = Vec::new();
                if !self.p(")") {
                    loop {
                        args.push(self.expr()?);
                        if self.p(")") {
                            break;
                        }
                        if !self.p(",") {
                            return None;
                        }
                    }
                }
                let args: Res<Vec<V>> = args.into_iter().collect();
                Some(match args {
                    Err(e) => Err(e),
                    Ok(a) => self.call(&id, a)?,
                })
            }
            Tok::Id(id) => match &self.row {
                Some((alias, v)) if *alias == id => Some(Ok(v.clone())),
                _ => None,
            },
            _ => None,
        }
    }

    /// SUBSTRING(x SIMILAR p ESCAPE e) / (x FROM p [FOR e]).
    fn substring(&mut self) -> Option<Res<V>> {
        let x = self.concat()?;
        let similar = if self.kw("similar") {
            true
        } else if self.kw("from") {
            false
        } else {
            return None;
        };
        let p = self.expr()?;
        let e = if self.kw("escape") || self.kw("for") {
            Some(self.expr()?)
        } else {
            None
        };
        if !self.p(")") {
            return None;
        }
        if !similar && e.is_none() {
            // substring(x from pattern): a POSIX regexp
            let (x, p) = match (x, p) {
                (Ok(x), Ok(p)) => (x, p),
                (Err(e), _) | (_, Err(e)) => return Some(Err(e)),
            };
            if matches!(p, V::I(_)) {
                return None;
            }
            return Some(
                textregexsubstr(&mut self.cache, tb(&x), tb(&p)).map(|r| r.map_or(V::Null, V::T)),
            );
        }
        Some((|| {
            let (x, p, e) = (x?, p?, e.unwrap()?);
            if x == V::Null || p == V::Null || e == V::Null {
                return Ok(V::Null);
            }
            let re = similar_escape(tb(&p), Some(tb(&e)))?;
            Ok(textregexsubstr(&mut self.cache, tb(&x), &re)?.map_or(V::Null, V::T))
        })())
    }

    /// A function call; SRFs return their rows as `V::A`-less `Vec`s via
    /// `srf` instead.
    fn call(&mut self, f: &str, a: Vec<V>) -> Option<Res<V>> {
        let c = &mut self.cache;
        let t = |i: usize| a.get(i).map(tb);
        let n = |i: usize| {
            a.get(i).map(|v| match v {
                V::I(n) => *n as i32,
                _ => panic!(),
            })
        };
        let text = |r: Res<Option<Vec<u8>>>| r.map(|x| x.map_or(V::Null, V::T));
        if a.contains(&V::Null) {
            return Some(Ok(V::Null));
        }
        Some(match (f, a.len()) {
            ("chr", 1) => Ok(V::T(vec![n(0)? as u8])),
            ("repeat", 2) => Ok(V::T(tb(&a[0]).repeat(n(1)? as usize))),
            ("length", 1) => Ok(V::I(
                String::from_utf8_lossy(tb(&a[0])).chars().count() as i64
            )),
            ("regexp_replace", 3) => textregexreplace_noopt(c, t(0)?, t(1)?, t(2)?).map(V::T),
            ("regexp_replace", 4) if matches!(a[3], V::T(_)) => {
                textregexreplace(c, t(0)?, t(1)?, t(2)?, t(3)?).map(V::T)
            }
            ("regexp_replace", 4..=6) => {
                textregexreplace_extended(c, t(0)?, t(1)?, t(2)?, n(3)?, n(4), t(5)).map(V::T)
            }
            ("regexp_count", _) => {
                regexp_count(c, t(0)?, t(1)?, n(2), t(3)).map(|x| V::I(x as i64))
            }
            ("regexp_instr", _) => {
                regexp_instr(c, t(0)?, t(1)?, n(2), n(3), n(4), t(5), n(6)).map(|x| V::I(x as i64))
            }
            ("regexp_like", _) => regexp_like(c, t(0)?, t(1)?, t(2)).map(V::B),
            ("regexp_substr", _) => text(regexp_substr(c, t(0)?, t(1)?, n(2), n(3), t(4), n(5))),
            ("regexp_match", _) => {
                regexp_match(c, t(0)?, t(1)?, t(2)).map(|r| r.map_or(V::Null, V::A))
            }
            ("regexp_split_to_array", _) => {
                regexp_split(c, t(0)?, t(1)?, t(2), "regexp_split_to_array()")
                    .map(|v| V::A(v.into_iter().map(Some).collect()))
            }
            _ => return None,
        })
    }
}

fn array_out(e: &[Option<Vec<u8>>]) -> String {
    let parts: Vec<String> = e
        .iter()
        .map(|x| match x {
            None => "NULL".into(),
            Some(b) => {
                let s = String::from_utf8_lossy(b).into_owned();
                if s.is_empty()
                    || s.eq_ignore_ascii_case("null")
                    || s.chars().any(|c| "{}\",\\ \t\n\r\x0b\x0c".contains(c))
                {
                    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
                } else {
                    s
                }
            }
        })
        .collect();
    format!("{{{}}}", parts.join(","))
}

fn cell(v: &V) -> String {
    match v {
        V::Null => String::new(),
        V::T(b) => String::from_utf8_lossy(b).into_owned(),
        V::I(n) => n.to_string(),
        V::B(b) => (if *b { "t" } else { "f" }).into(),
        V::A(a) => array_out(a),
    }
}

fn show_err(e: &PgError) -> Vec<String> {
    let mut v = vec![format!("ERROR:  {}", e.message.render())];
    if let Some(h) = &e.hint {
        v.push(format!("HINT:  {}", h.render()));
    }
    v
}

/// Evaluate one statement: rows of cells, or error lines. `None` if the
/// evaluator doesn't handle it.
fn eval(sql: &str) -> Option<Result<Vec<Vec<String>>, Vec<String>>> {
    let toks = lex(sql)?;
    let mut ev = Ev {
        t: &toks,
        i: 0,
        cache: RegexCache::new(),
        row: None,
    };
    if !ev.kw("select") {
        return None;
    }
    // SRF in the select list: regexp_matches(...) alone.
    if ev.peek() == Some(&Tok::Id("regexp_matches".into())) {
        ev.i += 1;
        ev.p("(").then_some(())?;
        let mut args = Vec::new();
        loop {
            args.push(ev.expr()?);
            if ev.p(")") {
                break;
            }
            ev.p(",").then_some(())?;
        }
        ev.p(";").then_some(())?;
        let args: Res<Vec<V>> = args.into_iter().collect();
        return Some(
            match args
                .and_then(|a| regexp_matches(&mut ev.cache, tb(&a[0]), tb(&a[1]), a.get(2).map(tb)))
            {
                Ok(rows) => Ok(rows.iter().map(|r| vec![array_out(r)]).collect()),
                Err(e) => Err(show_err(&e)),
            },
        );
    }
    // SELECT foo, length(foo) FROM regexp_split_to_table(...) AS foo;
    let start = ev.i;
    let from = toks.iter().position(|t| {
        *t == Tok::Id("from".into()) && matches!(toks.get(1), Some(Tok::Id(x)) if x == "foo")
    });
    if let Some(f) = from {
        ev.i = f + 1;
        if !ev.kw("regexp_split_to_table") || !ev.p("(") {
            return None;
        }
        let mut args = Vec::new();
        loop {
            args.push(ev.expr()?);
            if ev.p(")") {
                break;
            }
            ev.p(",").then_some(())?;
        }
        let args: Res<Vec<V>> = args.into_iter().collect();
        let pieces = match args.and_then(|a| {
            regexp_split(
                &mut ev.cache,
                tb(&a[0]),
                tb(&a[1]),
                a.get(2).map(tb),
                "regexp_split_to_table()",
            )
        }) {
            Ok(p) => p,
            Err(e) => return Some(Err(show_err(&e))),
        };
        let mut rows = Vec::new();
        for p in pieces {
            ev.row = Some(("foo".into(), V::T(p)));
            ev.i = start;
            let mut r = Vec::new();
            loop {
                match ev.expr()? {
                    Ok(v) => r.push(cell(&v)),
                    Err(e) => return Some(Err(show_err(&e))),
                }
                if !ev.p(",") {
                    break;
                }
            }
            rows.push(r);
        }
        return Some(Ok(rows));
    }
    let mut r = Vec::new();
    loop {
        match ev.expr()? {
            Ok(v) => r.push(cell(&v)),
            Err(e) => return Some(Err(show_err(&e))),
        }
        if ev.kw("as") {
            ev.i += 1;
        }
        if !ev.p(",") {
            break;
        }
    }
    ev.p(";").then_some(())?;
    (ev.i == toks.len()).then_some(())?;
    Some(Ok(vec![r]))
}

/// Statements and their output blocks from a psql expected file.
fn blocks(text: &str) -> Vec<(String, Vec<String>)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        if l.is_empty()
            || l.starts_with("--")
            || l.starts_with(' ')
            || l.starts_with('(')
            || l.starts_with('\\')
        {
            i += 1;
            continue;
        }
        let mut stmt = String::new();
        loop {
            stmt.push_str(lines[i]);
            stmt.push('\n');
            i += 1;
            let code = lines[i - 1].split(" -- ").next().unwrap();
            if code.trim_end().ends_with(';') || i >= lines.len() {
                break;
            }
        }
        let mut res = Vec::new();
        while i < lines.len() {
            let l = lines[i];
            if l.starts_with("ERROR:") || l.starts_with("HINT:") || l.starts_with("DETAIL:") {
                res.push(l.to_string());
                i += 1;
                continue;
            }
            // CONTEXT comes from SQL-function wrappers (substring .. similar)
            if l.starts_with("CONTEXT:") {
                i += 1;
                continue;
            }
            if !res.is_empty() && res[0].starts_with("ERROR:") {
                break;
            }
            if res.is_empty() && !l.starts_with(' ') {
                break;
            }
            res.push(l.to_string());
            i += 1;
            if l.starts_with('(') && l.ends_with(')') {
                break;
            }
        }
        out.push((stmt, res));
    }
    out
}

/// Data rows of a result block, cells trimmed (multi-line cells joined).
fn expected_rows(block: &[String]) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut cont = false;
    for l in block.iter().skip(2) {
        if l.starts_with('(') {
            break;
        }
        let cells: Vec<String> = l.split(" | ").map(|c| c.trim().to_string()).collect();
        let more = l.ends_with('+');
        let cells: Vec<String> = cells
            .into_iter()
            .map(|c| c.trim_end_matches('+').trim_end().to_string())
            .collect();
        if cont {
            let last = rows.last_mut().unwrap();
            for (a, b) in last.iter_mut().zip(cells) {
                a.push('\n');
                a.push_str(&b);
            }
        } else {
            rows.push(cells);
        }
        cont = more;
    }
    rows
}

/// Replay `expected/<file>`'s regex statements; returns (pass, fail, skipped).
fn replay(file: &str) -> (usize, usize, Vec<String>) {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../upstream/src/test/regress/expected")
        .join(file);
    let text = std::fs::read_to_string(p).unwrap();
    let (mut pass, mut fail, mut skipped) = (0, 0, Vec::new());
    for (stmt, block) in blocks(&text) {
        let u = stmt.to_ascii_lowercase();
        let relevant = u.contains("regexp_")
            || u.contains(" ~")
            || u.contains("!~")
            || u.contains("similar")
            || (u.contains("substring(") && u.contains(" from '"));
        if !relevant || u.contains("explain") || u.contains("text_tbl") {
            continue;
        }
        let Some(got) = eval(&stmt) else {
            skipped.push(stmt.trim_end().to_string());
            continue;
        };
        let ok = match &got {
            Err(lines) => *lines == block,
            Ok(rows) => {
                let exp = expected_rows(&block);
                let got: Vec<Vec<String>> = rows
                    .iter()
                    .map(|r| r.iter().map(|c| c.trim().to_string()).collect())
                    .collect();
                exp == got
            }
        };
        if ok {
            pass += 1;
        } else {
            fail += 1;
            eprintln!("FAIL: {}expected: {block:?}\ngot: {got:?}\n", stmt);
        }
    }
    eprintln!(
        "{file} regex statements: {pass} passed, {fail} failed, {} skipped",
        skipped.len()
    );
    (pass, fail, skipped)
}

#[test]
fn strings_regex_cases() {
    let (_, fail, skipped) = replay("strings.out");
    assert_eq!(fail, 0);
    assert!(skipped.is_empty(), "{skipped:#?}");
}

/// regex.sql; statements over tables or needing EXPLAIN are not here.
#[test]
fn regex_cases() {
    let (_, fail, skipped) = replay("regex.out");
    for s in &skipped {
        eprintln!("skipped: {s}");
    }
    assert_eq!(fail, 0);
}
