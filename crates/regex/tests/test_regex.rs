//! Upstream's `src/test/modules/test_regex` suite, replayed from its
//! expected output: each `select * from test_regex(pattern, string, flags)`
//! statement is evaluated with a port of test_regex.c and rendered the way
//! psql prints it, then compared with the expected block.
//!
//! Statements that aren't plain `test_regex` calls (a few SQL-function
//! calls, `COLLATE pg_c_utf8` cases needing a Unicode ctype) are skipped
//! and counted.

use regex::*;

#[derive(Default)]
struct Flags {
    cflags: i32,
    eflags: i32,
    info: i64,
    glob: bool,
    indices: bool,
    partial: bool,
}

const REG_PROGRESS: i32 = 0o20000;
const REG_DUMP: i32 = 0o4000;
const REG_MTRACE: i32 = 0o20;
const REG_FTRACE: i32 = 0o10;

/// `parse_test_flags`.
fn parse_flags(opts: &str) -> Result<Flags, String> {
    let mut f = Flags {
        cflags: REG_ADVANCED,
        ..Default::default()
    };
    for c in opts.chars() {
        match c {
            '-' | '*' => {}
            '!' => f.partial = true,
            '0' => f.indices = true,
            'g' => f.glob = true,
            'i' => f.cflags |= REG_ICASE,
            'n' => f.cflags |= REG_NEWLINE,
            'p' => {
                f.cflags |= REG_NLSTOP;
                f.cflags &= !REG_NLANCH;
            }
            'w' => {
                f.cflags &= !REG_NLSTOP;
                f.cflags |= REG_NLANCH;
            }
            'x' => f.cflags |= REG_EXPANDED,
            'a' => f.cflags |= REG_ADVF,
            'b' => f.cflags &= !REG_ADVANCED,
            'c' => {
                f.cflags |= REG_EXPECT;
                f.partial = true;
                f.indices = true;
            }
            'e' => {
                f.cflags &= !REG_ADVANCED;
                f.cflags |= REG_EXTENDED;
            }
            'q' => {
                f.cflags &= !REG_ADVANCED;
                f.cflags |= REG_QUOTE;
            }
            'o' => f.cflags |= REG_NOSUB,
            's' => f.cflags |= REG_BOSONLY,
            '+' => f.cflags |= REG_FAKE,
            ',' => f.cflags |= REG_PROGRESS,
            '.' => f.cflags |= REG_DUMP,
            ':' => f.eflags |= REG_MTRACE,
            ';' => f.eflags |= REG_FTRACE,
            '^' => f.eflags |= REG_NOTBOL,
            '$' => f.eflags |= REG_NOTEOL,
            't' => f.cflags |= REG_EXPECT,
            '%' => f.eflags |= REG_SMALL,
            'A' => f.info |= REG_UBSALNUM,
            'B' => f.info |= REG_UBRACES,
            'E' => f.info |= REG_UBBS,
            'H' => f.info |= REG_ULOOKAROUND,
            'I' => f.info |= REG_UIMPOSSIBLE,
            'L' => f.info |= REG_ULOCALE,
            'M' => f.info |= REG_UUNPORT,
            'N' => f.info |= REG_UEMPTYMATCH,
            'P' => f.info |= REG_UNONPOSIX,
            'Q' => f.info |= REG_UBOUNDS,
            'R' => f.info |= REG_UBACKREF,
            'S' => f.info |= REG_UUNSPEC,
            'T' => f.info |= REG_USHORTEST,
            'U' => f.info |= REG_UPBOTCH,
            _ => {
                return Err(format!(
                    "ERROR:  invalid regular expression test option: \"{c}\""
                ));
            }
        }
    }
    Ok(f)
}

const INFONAMES: &[(i64, &str)] = &[
    (REG_UBACKREF, "REG_UBACKREF"),
    (REG_ULOOKAROUND, "REG_ULOOKAROUND"),
    (REG_UBOUNDS, "REG_UBOUNDS"),
    (REG_UBRACES, "REG_UBRACES"),
    (REG_UBSALNUM, "REG_UBSALNUM"),
    (REG_UPBOTCH, "REG_UPBOTCH"),
    (REG_UBBS, "REG_UBBS"),
    (REG_UNONPOSIX, "REG_UNONPOSIX"),
    (REG_UUNSPEC, "REG_UUNSPEC"),
    (REG_UUNPORT, "REG_UUNPORT"),
    (REG_ULOCALE, "REG_ULOCALE"),
    (REG_UEMPTYMATCH, "REG_UEMPTYMATCH"),
    (REG_UIMPOSSIBLE, "REG_UIMPOSSIBLE"),
    (REG_USHORTEST, "REG_USHORTEST"),
];

/// `array_out` for a text[].
fn array_out(elems: &[Option<String>]) -> String {
    let mut s = String::from("{");
    for (i, e) in elems.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        match e {
            None => s.push_str("NULL"),
            Some(e) => {
                let quote = e.is_empty()
                    || e.eq_ignore_ascii_case("NULL")
                    || e.chars().any(|c| "{}\",\\ \t\n\r\x0b\x0c".contains(c));
                if quote {
                    s.push('"');
                    for c in e.chars() {
                        if c == '"' || c == '\\' {
                            s.push('\\');
                        }
                        s.push(c);
                    }
                    s.push('"');
                } else {
                    s.push_str(e);
                }
            }
        }
    }
    s.push('}');
    s
}

/// `test_regex(pattern, string, flags)`: rows of text[] or an error line.
fn test_regex(pattern: &str, string: &str, opts: &str) -> Result<Vec<String>, String> {
    let f = parse_flags(opts)?;
    let pat: Vec<Chr> = pattern.chars().map(|c| c as Chr).collect();
    let re = Regex::new(&pat, f.cflags)
        .map_err(|e| format!("ERROR:  invalid regular expression: {}", e.message()))?;

    let mut info = vec![Some(re.nsub().to_string())];
    for &(bit, name) in INFONAMES {
        match (re.info() & bit != 0, f.info & bit != 0) {
            (true, true) => info.push(Some(name.to_string())),
            (true, false) => info.push(Some(format!("unexpected {name}!"))),
            (false, true) => info.push(Some(format!("missing {name}!"))),
            (false, false) => {}
        }
    }
    let mut rows = vec![array_out(&info)];

    let s: Vec<Chr> = string.chars().map(|c| c as Chr).collect();
    let npatterns = re.nsub() + 1;
    let mut pmatch = vec![RegMatch::UNSET; npatterns];
    let mut details = RegMatch::UNSET;
    let mut matches: Vec<Vec<RegMatch>> = Vec::new();
    let mut start = 0;
    loop {
        for m in &mut pmatch {
            *m = RegMatch::UNSET;
        }
        details = RegMatch::UNSET;
        let ok = re
            .exec(&s, start, &mut pmatch, f.eflags, Some(&mut details))
            .map_err(|e| format!("ERROR:  regular expression failed: {}", e.message()))?;
        if !ok {
            break;
        }
        matches.push(pmatch.clone());
        if !f.glob {
            break;
        }
        start = pmatch[0].eo as usize;
        if pmatch[0].so == pmatch[0].eo {
            start += 1;
        }
        if start > s.len() {
            break;
        }
    }
    // Every row reports the details of the last exec call.
    let last_details = details;
    if matches.is_empty() && f.partial && f.indices {
        let mut m = vec![RegMatch::UNSET; npatterns];
        m[0] = details;
        matches.push(m);
    }
    for m in &matches {
        let mut elems: Vec<Option<String>> = m
            .iter()
            .map(|x| {
                if f.indices {
                    Some(format!(
                        "{} {}",
                        x.so,
                        if x.so < 0 { x.eo } else { x.eo - 1 }
                    ))
                } else if x.so < 0 || x.eo < 0 {
                    None
                } else {
                    Some(
                        s[x.so as usize..x.eo as usize]
                            .iter()
                            .map(|&c| char::from_u32(c).unwrap())
                            .collect(),
                    )
                }
            })
            .collect();
        if f.indices && f.cflags & REG_EXPECT != 0 {
            let d = last_details;
            elems.push(Some(format!(
                "{} {}",
                d.so,
                if d.so < 0 { d.eo } else { d.eo - 1 }
            )));
        }
        rows.push(array_out(&elems));
    }
    Ok(rows)
}

/// psql's display form of a cell (`pg_wcsformat`): tabs to 8-column
/// stops, `\r` and other control characters spelled out.
fn display(cell: &str) -> String {
    let mut out = String::new();
    let mut col = 0;
    for c in cell.chars() {
        match c {
            '\n' => {
                out.push('\n');
                col = 0;
                continue;
            }
            '\t' => {
                let n = 8 - col % 8;
                out.push_str(&" ".repeat(n));
                col += n;
                continue;
            }
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02X}", c as u32))
            }
            c => out.push(c),
        }
        col = out.rsplit('\n').next().unwrap().chars().count();
    }
    out
}

/// psql's aligned output of a one-column result.
fn render(header: &str, rows: &[String]) -> Vec<String> {
    let rows: Vec<String> = rows.iter().map(|r| display(r)).collect();
    let rows = &rows[..];
    let w = |s: &str| s.chars().count();
    let mut width = w(header);
    for r in rows {
        for l in r.split('\n') {
            width = width.max(w(l));
        }
    }
    let left = (width - w(header)) / 2;
    let right = width - w(header) - left;
    let mut out = vec![
        format!(" {}{}{} ", " ".repeat(left), header, " ".repeat(right)),
        "-".repeat(width + 2),
    ];
    for r in rows {
        let lines: Vec<&str> = r.split('\n').collect();
        for (i, l) in lines.iter().enumerate() {
            if i + 1 < lines.len() {
                out.push(format!(" {}{}+", l, " ".repeat(width - w(l))));
            } else {
                out.push(format!(" {l}"));
            }
        }
    }
    out.push(if rows.len() == 1 {
        "(1 row)".to_string()
    } else {
        format!("({} rows)", rows.len())
    });
    out
}

/// A tiny SQL argument parser: string literals ('...', E'...', $$...$$),
/// `repeat(lit, n)`, separated by commas.
struct P<'a> {
    s: &'a [char],
    i: usize,
}

impl P<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_whitespace() {
            self.i += 1;
        }
    }
    fn eat(&mut self, t: &str) -> bool {
        self.ws();
        let t: Vec<char> = t.chars().collect();
        if self.s[self.i..].len() >= t.len()
            && self.s[self.i..self.i + t.len()]
                .iter()
                .zip(&t)
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            self.i += t.len();
            true
        } else {
            false
        }
    }
    fn arg(&mut self) -> Option<String> {
        self.ws();
        if self.eat("repeat(") {
            let a = self.arg()?;
            self.eat(",").then_some(())?;
            self.ws();
            let st = self.i;
            while self.s[self.i].is_ascii_digit() {
                self.i += 1;
            }
            let n: usize = self.s[st..self.i].iter().collect::<String>().parse().ok()?;
            self.eat(")").then_some(())?;
            return Some(a.repeat(n));
        }
        let v = if self.eat("$$") {
            let st = self.i;
            while !(self.s[self.i] == '$' && self.s[self.i + 1] == '$') {
                self.i += 1;
            }
            let v = self.s[st..self.i].iter().collect();
            self.i += 2;
            v
        } else if self.eat("E'") {
            self.estring()?
        } else if self.eat("'") {
            let mut v = String::new();
            loop {
                let c = self.s[self.i];
                self.i += 1;
                if c == '\'' {
                    if self.s.get(self.i) == Some(&'\'') {
                        self.i += 1;
                        v.push('\'');
                        continue;
                    }
                    break;
                }
                v.push(c);
            }
            v
        } else {
            return None;
        };
        self.ws();
        if self.eat("COLLATE") {
            return None;
        }
        Some(v)
    }
    fn estring(&mut self) -> Option<String> {
        let mut v = String::new();
        let hex = |p: &mut Self, n: usize| -> Option<u32> {
            let st = p.i;
            while p.i < st + n && p.s[p.i].is_ascii_hexdigit() {
                p.i += 1;
            }
            u32::from_str_radix(&p.s[st..p.i].iter().collect::<String>(), 16).ok()
        };
        loop {
            let c = self.s[self.i];
            self.i += 1;
            match c {
                '\'' => {
                    if self.s.get(self.i) == Some(&'\'') {
                        self.i += 1;
                        v.push('\'');
                        continue;
                    }
                    return Some(v);
                }
                '\\' => {
                    let d = self.s[self.i];
                    self.i += 1;
                    match d {
                        'b' => v.push('\x08'),
                        'f' => v.push('\x0c'),
                        'n' => v.push('\n'),
                        'r' => v.push('\r'),
                        't' => v.push('\t'),
                        'x' => v.push(char::from_u32(hex(self, 2)?)?),
                        'u' => v.push(char::from_u32(hex(self, 4)?)?),
                        'U' => v.push(char::from_u32(hex(self, 8)?)?),
                        '0'..='7' => {
                            let mut n = d as u32 - '0' as u32;
                            for _ in 0..2 {
                                match self.s[self.i] {
                                    c @ '0'..='7' => {
                                        n = n * 8 + (c as u32 - '0' as u32);
                                        self.i += 1;
                                    }
                                    _ => break,
                                }
                            }
                            v.push(char::from_u32(n)?);
                        }
                        d => v.push(d),
                    }
                }
                c => v.push(c),
            }
        }
    }
}

/// Split an expected-output file into (statement, output lines).
fn blocks(text: &str) -> Vec<(String, Vec<String>)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        if l.is_empty() || l.starts_with("--") || l.starts_with('\\') {
            i += 1;
            continue;
        }
        // statement: until a line ending in ';' outside quotes
        let mut stmt = String::new();
        let (mut inq, mut inesc, mut indollar) = (false, false, false);
        loop {
            let l = lines[i];
            i += 1;
            let cs: Vec<char> = l.chars().collect();
            let mut k = 0;
            while k < cs.len() {
                if indollar {
                    if cs[k] == '$' && cs.get(k + 1) == Some(&'$') {
                        indollar = false;
                        k += 1;
                    }
                } else if inq {
                    if inesc && cs[k] == '\\' {
                        k += 1;
                    } else if cs[k] == '\'' {
                        inq = false;
                    }
                } else if cs[k] == '\'' {
                    inq = true;
                    inesc = k > 0 && cs[k - 1] == 'E';
                } else if cs[k] == '$' && cs.get(k + 1) == Some(&'$') {
                    indollar = true;
                    k += 1;
                }
                k += 1;
            }
            stmt.push_str(l);
            stmt.push('\n');
            if !inq && !indollar && l.trim_end().ends_with(';') || i >= lines.len() {
                break;
            }
        }
        // output: until a blank line (after a row count) or the error line
        let mut res = Vec::new();
        while i < lines.len() {
            let l = lines[i];
            if l.starts_with("ERROR:") {
                res.push(l.to_string());
                i += 1;
                break;
            }
            if res.is_empty() && (l.is_empty() || l.starts_with("--") || l.starts_with("select")) {
                break;
            }
            res.push(l.to_string());
            i += 1;
            if l.starts_with('(') && l.ends_with(" rows)") || l == "(1 row)" {
                break;
            }
        }
        out.push((stmt, res));
    }
    out
}

fn run_file(name: &str) -> (usize, usize, usize, Vec<String>) {
    let path = format!(
        "{}/../../upstream/src/test/modules/test_regex/expected/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    let text =
        std::fs::read_to_string(&path).expect("read expected file (git submodule update --init?)");
    let (mut pass, mut fail, mut skip) = (0, 0, 0);
    let mut failures = Vec::new();
    for (stmt, expected) in blocks(&text) {
        let Some(rest) = stmt.strip_prefix("select * from test_regex(") else {
            eprintln!("skipped: {}", stmt.trim_end());
            skip += 1;
            continue;
        };
        let cs: Vec<char> = rest.chars().collect();
        let mut p = P { s: &cs, i: 0 };
        let args = (|| {
            let a = p.arg()?;
            p.eat(",").then_some(())?;
            let b = p.arg()?;
            p.eat(",").then_some(())?;
            let c = p.arg()?;
            p.eat(");").then_some(())?;
            Some((a, b, c))
        })();
        let Some((pat, s, opts)) = args else {
            eprintln!("skipped: {}", stmt.trim_end());
            skip += 1;
            continue;
        };
        let got = match std::panic::catch_unwind(|| test_regex(&pat, &s, &opts)) {
            Ok(Ok(rows)) => render("test_regex", &rows),
            Ok(Err(e)) => vec![e],
            Err(_) => vec!["PANIC".to_string()],
        };
        if got == expected {
            pass += 1;
        } else {
            fail += 1;
            failures.push(format!(
                "{stmt}expected:\n{}\ngot:\n{}\n",
                expected.join("\n"),
                got.join("\n")
            ));
        }
    }
    (pass, fail, skip, failures)
}

#[test]
fn test_regex_suite() {
    let mut total_fail = 0;
    for f in ["test_regex.out", "test_regex_utf8.out"] {
        let (pass, fail, skip, failures) = run_file(f);
        eprintln!("{f}: {pass} passed, {fail} failed, {skip} skipped");
        for x in failures.iter().take(15) {
            eprintln!("{x}");
        }
        total_fail += fail;
    }
    assert_eq!(total_fail, 0);
}
