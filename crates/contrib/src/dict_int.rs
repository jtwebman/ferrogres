//! contrib/dict_int/dict_int.c: a text search dictionary template that
//! truncates or rejects long integers.

use crate::template_stub;
use ext::old::tsearch::{DefElem, DictEnv, TemplateDict, TsLexeme};
use ext::old::{Function, Library, Registry, Result, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "dict_int",
    register: |r: &mut Registry| {
        r.add("dintdict_init", Function::TsInit(init));
        r.add("dintdict_lexize", Function::Strict(template_stub));
    },
};

struct Dint {
    maxlen: usize,
    rejectlong: bool,
    absval: bool,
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

fn init(opts: &[DefElem], _: &DictEnv) -> Result<Box<dyn TemplateDict>> {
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
    Ok(Box::new(Dint {
        maxlen,
        rejectlong,
        absval,
    }))
}

impl TemplateDict for Dint {
    fn lexize(&self, word: &[u8]) -> Result<Option<Vec<TsLexeme>>> {
        if word.is_empty() {
            return Ok(None);
        }
        let txt = if self.absval && (word[0] == b'+' || word[0] == b'-') {
            &word[1..]
        } else {
            word
        };
        Ok(Some(if txt.len() > self.maxlen {
            if self.rejectlong {
                vec![]
            } else {
                vec![TsLexeme::new(txt[..self.maxlen].to_vec())]
            }
        } else {
            vec![TsLexeme::new(txt.to_vec())]
        }))
    }
}
