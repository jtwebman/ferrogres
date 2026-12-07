//! The text search dictionary templates of contrib modules: dict_int
//! (`dintdict_*`), dict_xsyn (`dxsyn_*`) and unaccent (`unaccent_*`).
//! They live here, not in the contrib crate, because [`Dictionary`] is
//! this crate's; contrib's script symbols for them are stubs.

use super::dict::{DataFile, DefElem, DictEnv, Dictionary, TSL_FILTER, TsLexeme};
use super::{c_bsearch, pg_qsort, str_tolower};
use crate::Result;
use errors::{error, sqlstate};
use std::collections::HashMap;

/// An initialized contrib dictionary.
#[derive(Debug)]
pub enum ContribDict {
    Int {
        maxlen: usize,
        rejectlong: bool,
        absval: bool,
    },
    Xsyn {
        /// (key, whole rules line lower-cased), sorted by key.
        syn: Vec<(Vec<u8>, Vec<u8>)>,
        keeporig: bool,
        keepsynonyms: bool,
    },
    Unaccent {
        /// source string -> replacement
        rules: HashMap<Vec<u8>, Vec<u8>>,
        max_src: usize,
    },
}

/// `Dictionary::init` for a contrib template's init function.
pub(crate) fn init(tmplinit: &str, opts: &[DefElem], env: &DictEnv) -> Option<Result<Dictionary>> {
    Some(
        match tmplinit {
            "dintdict_init" => int_init(opts),
            "dxsyn_init" => xsyn_init(opts, env),
            "unaccent_init" => unaccent_init(opts, env),
            _ => return None,
        }
        .map(Dictionary::Contrib),
    )
}

/// `atoi`.
fn atoi(s: &str) -> i32 {
    let t = s.trim_start();
    let (neg, t) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let n = t
        .bytes()
        .take_while(u8::is_ascii_digit)
        .fold(0i64, |a, d| (a * 10 + (d - b'0') as i64).min(i64::MAX / 20));
    (if neg { -n } else { n }).clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

fn int_init(opts: &[DefElem]) -> Result<ContribDict> {
    let (mut maxlen, mut rejectlong, mut absval) = (6usize, false, false);
    for d in opts {
        match d.name.as_str() {
            "maxlen" => {
                let n = atoi(&d.get_string()?);
                if n < 1 {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "maxlen value has to be >= 1"
                    ));
                }
                maxlen = n as usize;
            }
            "rejectlong" => rejectlong = d.get_bool()?,
            "absval" => absval = d.get_bool()?,
            _ => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "unrecognized intdict parameter: \"%s\"",
                    d.name.clone()
                ));
            }
        }
    }
    Ok(ContribDict::Int {
        maxlen,
        rejectlong,
        absval,
    })
}

/// `find_word`: the next whitespace-delimited word at or after `pos`
/// (`#` starts a comment): (start, end).
fn find_word(s: &[u8], mut pos: usize) -> Option<(usize, usize)> {
    let sp = |c: u8| b" \t\n\x0b\x0c\r".contains(&c);
    while pos < s.len() && sp(s[pos]) {
        pos += 1;
    }
    if pos >= s.len() || s[pos] == b'#' {
        return None;
    }
    let start = pos;
    while pos < s.len() && !sp(s[pos]) {
        pos += 1;
    }
    Some((start, pos))
}

fn xsyn_init(opts: &[DefElem], env: &DictEnv) -> Result<ContribDict> {
    let (mut matchorig, mut keeporig, mut matchsynonyms, mut keepsynonyms) =
        (true, true, false, true);
    let mut filename = None;
    for d in opts {
        match d.name.as_str() {
            "matchorig" => matchorig = d.get_bool()?,
            "keeporig" => keeporig = d.get_bool()?,
            "matchsynonyms" => matchsynonyms = d.get_bool()?,
            "keepsynonyms" => keepsynonyms = d.get_bool()?,
            // the rules can't be read before all options are parsed
            "rules" => filename = Some(d.get_string()?),
            _ => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "unrecognized xsyn parameter: \"%s\"",
                    d.name.clone()
                ));
            }
        }
    }
    let mut syn: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    if let Some(f) = filename {
        let file = DataFile::open(&env.config_filename(&f, "rules")?, "syn")?;
        for l in &file.lines {
            let line = l.strip_suffix(b"\n").unwrap_or(l);
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            let value = str_tolower(line);
            let mut pos = 0;
            while let Some((s, e)) = find_word(&value, pos) {
                // the first word is saved only if we will match it
                if pos != 0 || matchorig {
                    syn.push((value[s..e].to_vec(), value.clone()));
                }
                pos = e;
                if !matchsynonyms {
                    break;
                }
            }
        }
        pg_qsort(&mut syn, &mut |a, b| a.0.cmp(&b.0) as i32);
    }
    Ok(ContribDict::Xsyn {
        syn,
        keeporig,
        keepsynonyms,
    })
}

fn unaccent_init(opts: &[DefElem], env: &DictEnv) -> Result<ContribDict> {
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
    Ok(ContribDict::Unaccent { rules, max_src })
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
    let file = DataFile::open(&env.config_filename(fname, "rules")?, "unaccent")?;
    let mut rules: HashMap<Vec<u8>, Vec<u8>> = HashMap::new();
    for l in &file.lines {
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

impl ContribDict {
    /// The template's lexize function: `None` = not recognized.
    pub fn lexize(&self, word: &[u8]) -> Option<Vec<TsLexeme>> {
        match self {
            ContribDict::Int {
                maxlen,
                rejectlong,
                absval,
            } => {
                if word.is_empty() {
                    return None;
                }
                let txt = if *absval && (word[0] == b'+' || word[0] == b'-') {
                    &word[1..]
                } else {
                    word
                };
                Some(if txt.len() > *maxlen {
                    if *rejectlong {
                        vec![]
                    } else {
                        vec![TsLexeme::new(txt[..*maxlen].to_vec())]
                    }
                } else {
                    vec![TsLexeme::new(txt.to_vec())]
                })
            }
            ContribDict::Xsyn {
                syn,
                keeporig,
                keepsynonyms,
            } => {
                if word.is_empty() || syn.is_empty() {
                    return None;
                }
                let key = str_tolower(word);
                let i = c_bsearch(syn, |x| key.as_slice().cmp(&x.0) as i32)?;
                let value = &syn[i].1;
                let mut res = Vec::new();
                let mut pos = 0;
                while let Some((s, e)) = find_word(value, pos) {
                    // the first word is output only if keeporig
                    if pos != 0 || *keeporig {
                        res.push(TsLexeme::new(value[s..e].to_vec()));
                    }
                    pos = e;
                    if !*keepsynonyms {
                        break;
                    }
                }
                Some(res)
            }
            ContribDict::Unaccent { rules, max_src } => {
                let mut buf: Option<Vec<u8>> = None;
                let mut at = 0;
                while at < word.len() {
                    let rest = &word[at..];
                    let hit = (1..=rest.len().min(*max_src))
                        .rev()
                        .find_map(|l| rules.get(&rest[..l]).map(|r| (l, r)));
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
                buf.map(|b| {
                    vec![TsLexeme {
                        nvariant: 0,
                        flags: TSL_FILTER,
                        lexeme: b,
                    }]
                })
            }
        }
    }
}
