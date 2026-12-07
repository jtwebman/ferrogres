//! Message catalogs from upstream's gettext `.po` files (hand-written parser,
//! no dependency). msgid -> msgstr, `msgctxt`, plural forms with the
//! `Plural-Forms` expression; fuzzy entries are skipped like `msgfmt` does.
//!
//! Catalogs are immutable once loaded. One write-once `OnceLock` per language
//! caches them (justified against "no global mutable state": nothing in it can
//! change after first use, and it holds no per-session data; which language a
//! session uses is session state, a plain `Arc<Catalog>`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

/// Languages upstream ships (`LINGUAS`).
const LANGS: [&str; 16] = [
    "de", "es", "fr", "id", "it", "ja", "ka", "ko", "pl", "pt_BR", "ru", "sv", "tr", "uk", "zh_CN",
    "zh_TW",
];

/// `.po` directories of the server, relative to `upstream/`: backend, PL/pgSQL.
// ponytail: read from the source tree; ship them next to the binary
// (share/locale) when there is an installer.
const PO_DIRS: [&str; 2] = ["src/backend/po", "src/pl/plpgsql/src/po"];

#[derive(Debug, Default)]
pub struct Catalog {
    /// key is `msgid`, or `msgctxt \x04 msgid`.
    entries: HashMap<String, Vec<String>>,
    plural: Option<Expr>,
    nplurals: usize,
}

impl Catalog {
    /// Parses the text of a `.po` file.
    pub fn parse(text: &str) -> Catalog {
        let mut cat = Catalog::default();
        let mut cur = Entry::default();
        let mut field: Option<Field> = None;
        let flush = |cur: &mut Entry, cat: &mut Catalog| {
            let e = std::mem::take(cur);
            if e.seen_msgid {
                cat.add(e);
            }
        };
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                flush(&mut cur, &mut cat);
                field = None;
            } else if let Some(c) = line.strip_prefix("#,") {
                flush(&mut cur, &mut cat);
                cur.fuzzy = c.split(',').any(|f| f.trim() == "fuzzy");
            } else if line.starts_with('#') {
                // translator/reference comments, obsolete `#~` entries
            } else if let Some(r) = line.strip_prefix("msgctxt") {
                if cur.seen_msgid {
                    flush(&mut cur, &mut cat);
                }
                cur.ctxt = Some(unquote(r));
                field = Some(Field::Ctxt);
            } else if let Some(r) = line.strip_prefix("msgid_plural") {
                cur.plural_id = unquote(r);
                field = Some(Field::PluralId);
            } else if let Some(r) = line.strip_prefix("msgid") {
                if cur.seen_msgid {
                    flush(&mut cur, &mut cat);
                }
                cur.seen_msgid = true;
                cur.id = unquote(r);
                field = Some(Field::Id);
            } else if let Some(r) = line.strip_prefix("msgstr") {
                let (idx, rest) = match r.strip_prefix('[') {
                    Some(r) => {
                        let (n, rest) = r.split_once(']').unwrap_or(("0", ""));
                        (n.trim().parse().unwrap_or(0), rest)
                    }
                    None => (0, r),
                };
                if cur.strs.len() <= idx {
                    cur.strs.resize(idx + 1, String::new());
                }
                cur.strs[idx] = unquote(rest);
                field = Some(Field::Str(idx));
            } else if line.starts_with('"') {
                let s = unquote(line);
                match field {
                    Some(Field::Ctxt) => cur.ctxt.get_or_insert_with(String::new).push_str(&s),
                    Some(Field::Id) => cur.id.push_str(&s),
                    Some(Field::PluralId) => cur.plural_id.push_str(&s),
                    Some(Field::Str(i)) => cur.strs[i].push_str(&s),
                    None => {}
                }
            }
        }
        flush(&mut cur, &mut cat);
        cat
    }

    fn add(&mut self, e: Entry) {
        if e.id.is_empty() && e.ctxt.is_none() {
            // The header (kept even when marked fuzzy): Plural-Forms.
            if let Some(h) = e.strs.first()
                && let Some(i) = h.find("Plural-Forms:")
            {
                let line = h[i + 13..].lines().next().unwrap_or("");
                for part in line.split(';') {
                    let part = part.trim();
                    if let Some(n) = part.strip_prefix("nplurals=") {
                        self.nplurals = n.trim().parse().unwrap_or(0);
                    } else if let Some(x) = part.strip_prefix("plural=") {
                        self.plural = Expr::parse(x);
                    }
                }
            }
            return;
        }
        // Untranslated (all msgstr empty) entries fall back to the msgid.
        if e.fuzzy || e.strs.iter().all(|s| s.is_empty()) {
            return;
        }
        let key = match &e.ctxt {
            Some(c) => format!("{c}\x04{}", e.id),
            None => e.id,
        };
        self.entries.insert(key, e.strs);
    }

    /// Translation of `msgid`, or `msgid` itself (gettext).
    pub fn gettext<'a>(&'a self, msgid: &'a str) -> &'a str {
        match self.entries.get(msgid).and_then(|v| v.first()) {
            Some(s) if !s.is_empty() => s,
            _ => msgid,
        }
    }

    /// `pgettext`: the same with a `msgctxt`.
    pub fn pgettext<'a>(&'a self, ctxt: &str, msgid: &'a str) -> &'a str {
        match self
            .entries
            .get(&format!("{ctxt}\x04{msgid}"))
            .and_then(|v| v.first())
        {
            Some(s) if !s.is_empty() => s,
            _ => msgid,
        }
    }

    /// `ngettext`: the form for count `n`; English rules when untranslated.
    pub fn ngettext<'a>(&'a self, singular: &'a str, plural: &'a str, n: u64) -> &'a str {
        if let Some(v) = self.entries.get(singular) {
            let idx = self
                .plural
                .as_ref()
                .map_or((n != 1) as usize, |e| e.eval(n));
            let idx = idx.min(self.nplurals.max(1) - 1);
            if let Some(s) = v.get(idx).filter(|s| !s.is_empty()) {
                return s;
            }
        }
        if n == 1 { singular } else { plural }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Default)]
struct Entry {
    ctxt: Option<String>,
    id: String,
    plural_id: String,
    strs: Vec<String>,
    fuzzy: bool,
    seen_msgid: bool,
}

#[derive(Clone, Copy)]
enum Field {
    Ctxt,
    Id,
    PluralId,
    Str(usize),
}

/// The contents of a `"..."` string literal, unescaped.
fn unquote(s: &str) -> String {
    let s = s.trim();
    let s = s.strip_prefix('"').unwrap_or(s);
    let s = s.strip_suffix('"').unwrap_or(s);
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// A `Plural-Forms` expression (C subset over `n`).
#[derive(Debug)]
enum Expr {
    N,
    Num(u64),
    Not(Box<Expr>),
    Bin(&'static str, Box<Expr>, Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
}

impl Expr {
    fn parse(s: &str) -> Option<Expr> {
        let toks = tokenize(s);
        let mut p = (toks.as_slice(), 0usize);
        let e = parse_cond(&mut p)?;
        (p.1 == p.0.len()).then_some(e)
    }

    fn eval(&self, n: u64) -> usize {
        self.ev(n) as usize
    }

    fn ev(&self, n: u64) -> u64 {
        match self {
            Expr::N => n,
            Expr::Num(v) => *v,
            Expr::Not(e) => (e.ev(n) == 0) as u64,
            Expr::Cond(c, a, b) => {
                if c.ev(n) != 0 {
                    a.ev(n)
                } else {
                    b.ev(n)
                }
            }
            Expr::Bin(op, a, b) => {
                let (x, y) = (a.ev(n), b.ev(n));
                match *op {
                    "||" => (x != 0 || y != 0) as u64,
                    "&&" => (x != 0 && y != 0) as u64,
                    "==" => (x == y) as u64,
                    "!=" => (x != y) as u64,
                    "<" => (x < y) as u64,
                    ">" => (x > y) as u64,
                    "<=" => (x <= y) as u64,
                    ">=" => (x >= y) as u64,
                    "%" => x.checked_rem(y).unwrap_or(0),
                    _ => 0,
                }
            }
        }
    }
}

fn tokenize(s: &str) -> Vec<String> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c.is_ascii_digit() {
            let st = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            out.push(s[st..i].to_string());
        } else if s
            .get(i..i + 2)
            .is_some_and(|t| matches!(t, "||" | "&&" | "==" | "!=" | "<=" | ">="))
        {
            out.push(s[i..i + 2].to_string());
            i += 2;
        } else {
            out.push((c as char).to_string());
            i += 1;
        }
    }
    out
}

type P<'a> = (&'a [String], usize);

fn peek<'a>(p: &P<'a>) -> Option<&'a str> {
    p.0.get(p.1).map(|s| s.as_str())
}

fn parse_cond(p: &mut P) -> Option<Expr> {
    let c = parse_bin(p, 0)?;
    if peek(p) == Some("?") {
        p.1 += 1;
        let a = parse_cond(p)?;
        if peek(p) != Some(":") {
            return None;
        }
        p.1 += 1;
        let b = parse_cond(p)?;
        return Some(Expr::Cond(Box::new(c), Box::new(a), Box::new(b)));
    }
    Some(c)
}

/// Binary operators by precedence level, loosest first.
const LEVELS: [&[&str]; 5] = [
    &["||"],
    &["&&"],
    &["==", "!="],
    &["<", ">", "<=", ">="],
    &["%"],
];

fn parse_bin(p: &mut P, lvl: usize) -> Option<Expr> {
    if lvl == LEVELS.len() {
        return parse_unary(p);
    }
    let mut l = parse_bin(p, lvl + 1)?;
    while let Some(op) = peek(p).and_then(|t| LEVELS[lvl].iter().find(|o| **o == t)) {
        p.1 += 1;
        let r = parse_bin(p, lvl + 1)?;
        l = Expr::Bin(op, Box::new(l), Box::new(r));
    }
    Some(l)
}

fn parse_unary(p: &mut P) -> Option<Expr> {
    let t = peek(p)?;
    p.1 += 1;
    match t {
        "n" => Some(Expr::N),
        "!" => Some(Expr::Not(Box::new(parse_unary(p)?))),
        "(" => {
            let e = parse_cond(p)?;
            if peek(p) != Some(")") {
                return None;
            }
            p.1 += 1;
            Some(e)
        }
        d => d.parse().ok().map(Expr::Num),
    }
}

fn load(lang: &str) -> Option<Arc<Catalog>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../upstream");
    let mut cat = Catalog::default();
    for d in PO_DIRS {
        let Ok(text) = std::fs::read_to_string(root.join(d).join(format!("{lang}.po"))) else {
            continue;
        };
        let c = Catalog::parse(&text);
        if cat.plural.is_none() {
            cat.plural = c.plural;
            cat.nplurals = c.nplurals;
        }
        for (k, v) in c.entries {
            cat.entries.entry(k).or_insert(v);
        }
    }
    (!cat.is_empty()).then(|| Arc::new(cat))
}

/// The catalog for a locale name such as `de_DE.UTF-8`, `pt_BR` or `de`;
/// `None` for English (`C`, `POSIX`, empty, or a language we have no file for).
pub fn catalog_for(locale: &str) -> Option<Arc<Catalog>> {
    static CACHE: [OnceLock<Option<Arc<Catalog>>>; LANGS.len()] =
        [const { OnceLock::new() }; LANGS.len()];
    let name = locale.split(['.', '@']).next().unwrap_or("");
    let lang = name.split('_').next().unwrap_or("");
    let i = LANGS
        .iter()
        .position(|l| *l == name)
        .or_else(|| LANGS.iter().position(|l| *l == lang))?;
    CACHE[i].get_or_init(|| load(LANGS[i])).clone()
}

/// Stable message ID: 64-bit FNV-1a of the English msgid (for plural messages,
/// the singular), as 16 lower-case hex digits. Sent in ErrorResponse field `I`.
pub fn message_id(msgid: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in msgid.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}
