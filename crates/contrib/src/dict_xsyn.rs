//! contrib/dict_xsyn/dict_xsyn.c: a text search dictionary template that
//! expands a word to its synonyms from a rules file.

use crate::template_stub;
use ext::old::tsearch::{DefElem, DictEnv, TemplateDict, TsLexeme};
use ext::old::{Function, Library, Registry, Result, error, sqlstate, util};

pub const LIBRARY: Library = Library {
    name: "dict_xsyn",
    register: |r: &mut Registry| {
        r.add("dxsyn_init", Function::TsInit(init));
        r.add("dxsyn_lexize", Function::Strict(template_stub));
    },
};

struct Dxsyn {
    /// (key, whole rules line lower-cased), sorted by key.
    syn: Vec<(Vec<u8>, Vec<u8>)>,
    keeporig: bool,
    keepsynonyms: bool,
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

fn init(opts: &[DefElem], env: &DictEnv) -> Result<Box<dyn TemplateDict>> {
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
        for l in &env.read_file(&f, "rules", "syn")? {
            let line = l.strip_suffix(b"\n").unwrap_or(l);
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            let value = util::str_tolower(line);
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
        util::pg_qsort(&mut syn, &mut |a, b| a.0.cmp(&b.0) as i32);
    }
    Ok(Box::new(Dxsyn {
        syn,
        keeporig,
        keepsynonyms,
    }))
}

impl TemplateDict for Dxsyn {
    fn lexize(&self, word: &[u8]) -> Result<Option<Vec<TsLexeme>>> {
        if word.is_empty() || self.syn.is_empty() {
            return Ok(None);
        }
        let key = util::str_tolower(word);
        let Some(i) = util::c_bsearch(&self.syn, |x| key.as_slice().cmp(&x.0) as i32) else {
            return Ok(None);
        };
        let value = &self.syn[i].1;
        let mut res = Vec::new();
        let mut pos = 0;
        while let Some((s, e)) = find_word(value, pos) {
            // the first word is output only if keeporig
            if pos != 0 || self.keeporig {
                res.push(TsLexeme::new(value[s..e].to_vec()));
            }
            pos = e;
            if !self.keepsynonyms {
                break;
            }
        }
        Ok(Some(res))
    }
}
