//! contrib/unaccent/unaccent.c: a text search dictionary template that
//! strips accents by a rules file, and the `unaccent()` functions.

use crate::template_stub;
use ext::old::tsearch::{DefElem, DictEnv, TSL_FILTER, TemplateDict, TsLexeme};
use ext::old::{Cx, Datum, Function, Library, Registry, Result, error, sqlstate};
use std::collections::HashMap;

pub const LIBRARY: Library = Library {
    name: "unaccent",
    register: |r: &mut Registry| {
        r.add("unaccent_init", Function::TsInit(init));
        r.add("unaccent_lexize", Function::Strict(template_stub));
        r.add("unaccent_dict", Function::WithCx(unaccent_dict));
    },
};

struct Unaccent {
    /// source string -> replacement
    rules: HashMap<Vec<u8>, Vec<u8>>,
    max_src: usize,
}

/// `unaccent([dictionary,] text)`.
fn unaccent_dict(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    // ponytail: the "unaccent" dictionary on the search path, not the one in
    // the function's own schema
    let (oid, arg) = match a {
        [Some(d), Some(t)] => (d.as_oid(), t),
        [Some(t)] => (cx.ts_dict_oid("unaccent")?, t),
        _ => return Ok(None),
    };
    Ok(Some(match cx.ts_lexize(oid, arg.as_bytes())? {
        None => arg.clone(),
        Some(r) => Datum::from_bytes(r.into_iter().next().unwrap_or_default()),
    }))
}

fn init(opts: &[DefElem], env: &DictEnv) -> Result<Box<dyn TemplateDict>> {
    let mut rules = None;
    for d in opts {
        if d.name == "rules" {
            if rules.is_some() {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "multiple Rules parameters"
                ));
            }
            rules = Some(read_rules(env, &d.get_string()?)?);
        } else {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "unrecognized Unaccent parameter: \"%s\"",
                d.name.clone()
            ));
        }
    }
    let Some(rules) = rules else {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "missing Rules parameter"
        ));
    };
    let max_src = rules.keys().map(Vec::len).max().unwrap_or(0);
    Ok(Box::new(Unaccent { rules, max_src }))
}

/// UTF-8 character length at the start of `s` (clipped).
fn mblen(s: &[u8]) -> usize {
    (match s[0] {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    })
    .min(s.len())
}

/// `initTrie`'s file reading: lines are `src` or `src trg` (trg optionally
/// double-quoted); a duplicate source keeps the first target.
fn read_rules(env: &DictEnv, fname: &str) -> Result<HashMap<Vec<u8>, Vec<u8>>> {
    let sp = |c: u8| b" \t\n\x0b\x0c\r".contains(&c);
    let lines = env.read_file(fname, "rules", "unaccent")?;
    let mut rules: HashMap<Vec<u8>, Vec<u8>> = HashMap::new();
    for l in &lines {
        let line = l.strip_suffix(b"\n").unwrap_or(l);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        // states: 0 before src, 1 in src, 2 after src, 3 in trg, 4 in quoted
        // trg, 5 after trg, -1 two strings, -2 unfinished quote
        let mut state = 0i32;
        let (mut src, mut trg) = (0..0, 0..0);
        let mut trgquoted = false;
        let mut p = 0;
        while p < line.len() {
            let mut n = mblen(&line[p..]);
            if sp(line[p]) {
                if state == 1 {
                    state = 2;
                } else if state == 3 {
                    state = 5;
                }
                if state != 4 {
                    p += n;
                    continue;
                }
            }
            match state {
                0 => {
                    src = p..p + n;
                    state = 1;
                }
                1 => src.end += n,
                2 => {
                    if line[p] == b'"' {
                        trgquoted = true;
                        state = 4;
                    } else {
                        state = 3;
                    }
                    trg = p..p + n;
                }
                3 => trg.end += n,
                4 => {
                    trg.end += n;
                    if line[p] == b'"' {
                        if line.get(p + 1) == Some(&b'"') {
                            n += 1;
                            trg.end += 1;
                        } else {
                            state = 5;
                        }
                    }
                }
                _ => state = -1,
            }
            p += n;
        }
        if state == 1 || state == 2 {
            trg = 0..0;
        }
        if state == 4 {
            state = -2;
        }
        if state > 0 {
            let t = &line[trg];
            let store: Vec<u8> = if trgquoted {
                // drop the first and last quote, unescape ""
                let inner = &t[1..t.len() - 1];
                let mut out = Vec::new();
                let mut i = 0;
                while i < inner.len() {
                    out.push(inner[i]);
                    if inner[i] == b'"' && inner.get(i + 1) == Some(&b'"') {
                        i += 1;
                    }
                    i += 1;
                }
                out
            } else {
                t.to_vec()
            };
            rules.entry(line[src].to_vec()).or_insert(store);
        }
        // ponytail: the WARNINGs for bad rule lines and duplicate sources are not sent
    }
    Ok(rules)
}

impl TemplateDict for Unaccent {
    fn lexize(&self, word: &[u8]) -> Result<Option<Vec<TsLexeme>>> {
        let mut buf: Option<Vec<u8>> = None;
        let mut at = 0;
        while at < word.len() {
            let rest = &word[at..];
            let hit = (1..=rest.len().min(self.max_src))
                .rev()
                .find_map(|l| self.rules.get(&rest[..l]).map(|r| (l, r)));
            let n = match hit {
                Some((l, r)) => {
                    buf.get_or_insert_with(|| word[..at].to_vec())
                        .extend_from_slice(r);
                    l
                }
                None => {
                    let n = mblen(rest);
                    if let Some(b) = &mut buf {
                        b.extend_from_slice(&rest[..n]);
                    }
                    n
                }
            };
            at += n;
        }
        // a result only if something was substituted
        Ok(buf.map(|b| {
            vec![TsLexeme {
                nvariant: 0,
                flags: TSL_FILTER,
                lexeme: b,
            }]
        }))
    }
}
