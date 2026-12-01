//! json (text) functions of src/backend/utils/adt/jsonfuncs.c, run as
//! semantic actions over the parser: results are slices of the input text
//! (whitespace kept) like stock's.

use super::lex::{self, Lexer, Sem, Tok};
use crate::{PgError, Result};
use errors::{error, sqlstate};

fn param(m: &'static str) -> PgError {
    PgError::new(
        errors::Severity::Error,
        sqlstate::INVALID_PARAMETER_VALUE,
        m,
        vec![],
    )
}

fn slice(lex: &Lexer, start: usize) -> String {
    String::from_utf8_lossy(&lex.input[start..lex.prev_token_terminator]).into_owned()
}

/// `GetState` (`get_worker`).
struct Get {
    npath: usize,
    names: Option<Vec<String>>,
    indexes: Option<Vec<i32>>,
    normalize: bool,
    pathok: Vec<bool>,
    cur_index: Vec<i32>,
    result_start: Option<usize>,
    tresult: Option<String>,
    next_scalar: bool,
}

impl Get {
    fn level(lex: &Lexer) -> usize {
        lex.lex_level as usize
    }
    fn name_match(&self, lvl: usize, fname: &str) -> bool {
        lvl >= 1
            && lvl <= self.npath
            && self.pathok[lvl - 1]
            && self.names.as_ref().is_some_and(|n| n[lvl - 1] == fname)
    }
    fn index_match(&self, lvl: usize) -> bool {
        lvl >= 1
            && lvl <= self.npath
            && self.pathok[lvl - 1]
            && self
                .indexes
                .as_ref()
                .is_some_and(|ix| self.cur_index[lvl - 1] == ix[lvl - 1])
    }
    fn start_result(&mut self, lex: &Lexer) {
        self.tresult = None;
        self.result_start = None;
        if self.normalize && lex.token_type == Tok::String {
            self.next_scalar = true;
        } else {
            self.result_start = lex.token_start;
        }
    }
    fn end_result(&mut self, lex: &Lexer, isnull: bool) {
        if let Some(st) = self.result_start {
            self.tresult = if isnull && self.normalize {
                None
            } else {
                Some(slice(lex, st))
            };
            self.result_start = None;
        }
    }
}

impl Sem for Get {
    fn object_start(&mut self, lex: &Lexer) -> Result<()> {
        if Get::level(lex) == 0 && self.npath == 0 {
            self.result_start = lex.token_start;
        }
        Ok(())
    }
    fn object_end(&mut self, lex: &Lexer) -> Result<()> {
        if Get::level(lex) == 0 && self.npath == 0 {
            self.tresult = Some(slice(lex, self.result_start.unwrap_or(0)));
        }
        Ok(())
    }
    fn object_field_start(&mut self, lex: &Lexer, fname: &str, _: bool) -> Result<()> {
        if self.names.is_none() {
            return Ok(());
        }
        let lvl = Get::level(lex);
        if self.name_match(lvl, fname) {
            if lvl < self.npath {
                self.pathok[lvl] = true;
            } else {
                self.start_result(lex);
            }
        }
        Ok(())
    }
    fn object_field_end(&mut self, lex: &Lexer, fname: &str, isnull: bool) -> Result<()> {
        if self.names.is_none() {
            return Ok(());
        }
        let lvl = Get::level(lex);
        if self.name_match(lvl, fname) {
            if lvl < self.npath {
                self.pathok[lvl] = false;
            } else {
                self.end_result(lex, isnull);
            }
        }
        Ok(())
    }
    fn array_start(&mut self, lex: &Lexer) -> Result<()> {
        if self.npath != 0 && self.indexes.is_none() {
            return Ok(());
        }
        let lvl = Get::level(lex);
        if lvl < self.npath {
            self.cur_index[lvl] = -1;
            let ix = self.indexes.as_mut().unwrap();
            if ix[lvl] < 0 && ix[lvl] != i32::MIN {
                let n = lex::count_array_elements(lex).map_err(|f| lex.error(f))?;
                if -(ix[lvl] as i64) <= n as i64 {
                    ix[lvl] += n;
                }
            }
        } else if lvl == 0 && self.npath == 0 {
            self.result_start = lex.token_start;
        }
        Ok(())
    }
    fn array_end(&mut self, lex: &Lexer) -> Result<()> {
        if Get::level(lex) == 0 && self.npath == 0 {
            self.tresult = Some(slice(lex, self.result_start.unwrap_or(0)));
        }
        Ok(())
    }
    fn array_element_start(&mut self, lex: &Lexer, _: bool) -> Result<()> {
        if self.indexes.is_none() {
            return Ok(());
        }
        let lvl = Get::level(lex);
        if lvl >= 1 && lvl <= self.npath {
            self.cur_index[lvl - 1] += 1;
        }
        if self.index_match(lvl) {
            if lvl < self.npath {
                self.pathok[lvl] = true;
            } else {
                self.start_result(lex);
            }
        }
        Ok(())
    }
    fn array_element_end(&mut self, lex: &Lexer, isnull: bool) -> Result<()> {
        if self.indexes.is_none() {
            return Ok(());
        }
        let lvl = Get::level(lex);
        if self.index_match(lvl) {
            if lvl < self.npath {
                self.pathok[lvl] = false;
            } else {
                self.end_result(lex, isnull);
            }
        }
        Ok(())
    }
    fn scalar(&mut self, lex: &Lexer, token: Option<String>, tt: Tok) -> Result<()> {
        if Get::level(lex) == 0 && self.npath == 0 {
            if self.normalize && tt == Tok::String {
                self.next_scalar = true;
            } else if self.normalize && tt == Tok::Null {
                self.tresult = None;
            } else {
                self.tresult = Some(slice(lex, 0));
            }
        }
        if self.next_scalar {
            self.tresult = token;
            self.next_scalar = false;
        }
        Ok(())
    }
}

/// `get_worker`.
fn get_worker(
    json: &str,
    names: Option<Vec<String>>,
    indexes: Option<Vec<i32>>,
    npath: usize,
    normalize: bool,
) -> Result<Option<String>> {
    let mut lex = Lexer::new(json, true);
    let mut st = Get {
        npath,
        names,
        indexes,
        normalize,
        pathok: vec![false; npath],
        cur_index: vec![0; npath],
        result_start: None,
        tresult: None,
        next_scalar: false,
    };
    if npath > 0 {
        st.pathok[0] = true;
    }
    lex::parse_or_error(&mut lex, &mut st)?;
    Ok(st.tresult)
}

/// `json_object_field` (`->` text) / `json_object_field_text` (`->>`).
pub fn object_field(json: &str, key: &str, as_text: bool) -> Result<Option<String>> {
    get_worker(json, Some(vec![key.to_string()]), None, 1, as_text)
}

/// `json_array_element` / `json_array_element_text`.
pub fn array_element(json: &str, element: i32, as_text: bool) -> Result<Option<String>> {
    get_worker(json, None, Some(vec![element]), 1, as_text)
}

/// `json_extract_path` / `json_extract_path_text` (`#>` / `#>>`); the path
/// has no NULLs (callers return NULL for those).
pub fn extract_path(json: &str, path: &[String], as_text: bool) -> Result<Option<String>> {
    let ipath = path
        .iter()
        .map(|p| {
            if p.is_empty() {
                i32::MIN
            } else {
                crate::jsonb::funcs::strtoint(p).unwrap_or(i32::MIN)
            }
        })
        .collect();
    get_worker(json, Some(path.to_vec()), Some(ipath), path.len(), as_text)
}

/// `json_array_length`.
pub fn array_length(json: &str) -> Result<i32> {
    struct S(i32);
    impl Sem for S {
        fn object_start(&mut self, lex: &Lexer) -> Result<()> {
            if lex.lex_level == 0 {
                return Err(param("cannot get array length of a non-array"));
            }
            Ok(())
        }
        fn scalar(&mut self, lex: &Lexer, _: Option<String>, _: Tok) -> Result<()> {
            if lex.lex_level == 0 {
                return Err(param("cannot get array length of a scalar"));
            }
            Ok(())
        }
        fn array_element_start(&mut self, lex: &Lexer, _: bool) -> Result<()> {
            if lex.lex_level == 1 {
                self.0 += 1;
            }
            Ok(())
        }
    }
    let mut lex = Lexer::new(json, false);
    let mut s = S(0);
    lex::parse_or_error(&mut lex, &mut s)?;
    Ok(s.0)
}

/// `json_each` / `json_each_text` rows (key, value; value NULL for a json
/// null with `as_text`).
pub fn each(json: &str, as_text: bool) -> Result<Vec<(String, Option<String>)>> {
    struct S {
        normalize: bool,
        next_scalar: bool,
        normalized: Option<String>,
        result_start: usize,
        rows: Vec<(String, Option<String>)>,
    }
    impl Sem for S {
        fn object_field_start(&mut self, lex: &Lexer, _: &str, _: bool) -> Result<()> {
            if lex.lex_level == 1 {
                if self.normalize && lex.token_type == Tok::String {
                    self.next_scalar = true;
                } else {
                    self.result_start = lex.token_start.unwrap_or(0);
                }
            }
            Ok(())
        }
        fn object_field_end(&mut self, lex: &Lexer, fname: &str, isnull: bool) -> Result<()> {
            if lex.lex_level != 1 {
                return Ok(());
            }
            let v = if isnull && self.normalize {
                None
            } else if self.next_scalar {
                self.next_scalar = false;
                self.normalized.take()
            } else {
                Some(slice(lex, self.result_start))
            };
            self.rows.push((fname.to_string(), v));
            Ok(())
        }
        fn array_start(&mut self, lex: &Lexer) -> Result<()> {
            if lex.lex_level == 0 {
                return Err(param("cannot deconstruct an array as an object"));
            }
            Ok(())
        }
        fn scalar(&mut self, lex: &Lexer, token: Option<String>, _: Tok) -> Result<()> {
            if lex.lex_level == 0 {
                return Err(param("cannot deconstruct a scalar"));
            }
            if self.next_scalar {
                self.normalized = token;
            }
            Ok(())
        }
    }
    let mut lex = Lexer::new(json, true);
    let mut s = S {
        normalize: as_text,
        next_scalar: false,
        normalized: None,
        result_start: 0,
        rows: vec![],
    };
    lex::parse_or_error(&mut lex, &mut s)?;
    Ok(s.rows)
}

/// `json_array_elements` / `json_array_elements_text` rows.
pub fn array_elements(json: &str, as_text: bool) -> Result<Vec<Option<String>>> {
    struct S {
        fname: &'static str,
        normalize: bool,
        next_scalar: bool,
        normalized: Option<String>,
        result_start: usize,
        rows: Vec<Option<String>>,
    }
    impl Sem for S {
        fn array_element_start(&mut self, lex: &Lexer, _: bool) -> Result<()> {
            if lex.lex_level == 1 {
                if self.normalize && lex.token_type == Tok::String {
                    self.next_scalar = true;
                } else {
                    self.result_start = lex.token_start.unwrap_or(0);
                }
            }
            Ok(())
        }
        fn array_element_end(&mut self, lex: &Lexer, isnull: bool) -> Result<()> {
            if lex.lex_level != 1 {
                return Ok(());
            }
            let v = if isnull && self.normalize {
                None
            } else if self.next_scalar {
                self.next_scalar = false;
                self.normalized.take()
            } else {
                Some(slice(lex, self.result_start))
            };
            self.rows.push(v);
            Ok(())
        }
        fn object_start(&mut self, lex: &Lexer) -> Result<()> {
            if lex.lex_level == 0 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "cannot call %s on a non-array", self.fname
                ));
            }
            Ok(())
        }
        fn scalar(&mut self, lex: &Lexer, token: Option<String>, _: Tok) -> Result<()> {
            if lex.lex_level == 0 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "cannot call %s on a scalar", self.fname
                ));
            }
            if self.next_scalar {
                self.normalized = token;
            }
            Ok(())
        }
    }
    let mut lex = Lexer::new(json, as_text);
    let mut s = S {
        fname: if as_text {
            "json_array_elements_text"
        } else {
            "json_array_elements"
        },
        normalize: as_text,
        next_scalar: false,
        normalized: None,
        result_start: 0,
        rows: vec![],
    };
    lex::parse_or_error(&mut lex, &mut s)?;
    Ok(s.rows)
}

/// `json_object_keys` rows.
pub fn object_keys(json: &str) -> Result<Vec<String>> {
    struct S(Vec<String>);
    impl Sem for S {
        fn object_field_start(&mut self, lex: &Lexer, fname: &str, _: bool) -> Result<()> {
            if lex.lex_level == 1 {
                self.0.push(fname.to_string());
            }
            Ok(())
        }
        fn array_start(&mut self, lex: &Lexer) -> Result<()> {
            if lex.lex_level == 0 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "cannot call %s on an array", "json_object_keys"
                ));
            }
            Ok(())
        }
        fn scalar(&mut self, lex: &Lexer, _: Option<String>, _: Tok) -> Result<()> {
            if lex.lex_level == 0 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "cannot call %s on a scalar", "json_object_keys"
                ));
            }
            Ok(())
        }
    }
    let mut lex = Lexer::new(json, true);
    let mut s = S(vec![]);
    lex::parse_or_error(&mut lex, &mut s)?;
    Ok(s.0)
}

/// `json_strip_nulls(json [, strip_in_arrays])`.
pub fn strip_nulls(json: &str, strip_in_arrays: bool) -> Result<String> {
    struct S {
        out: String,
        skip_next_null: bool,
        strip_in_arrays: bool,
    }
    impl Sem for S {
        fn object_start(&mut self, _: &Lexer) -> Result<()> {
            self.out.push('{');
            Ok(())
        }
        fn object_end(&mut self, _: &Lexer) -> Result<()> {
            self.out.push('}');
            Ok(())
        }
        fn array_start(&mut self, _: &Lexer) -> Result<()> {
            self.out.push('[');
            Ok(())
        }
        fn array_end(&mut self, _: &Lexer) -> Result<()> {
            self.out.push(']');
            Ok(())
        }
        fn object_field_start(&mut self, _: &Lexer, fname: &str, isnull: bool) -> Result<()> {
            if isnull {
                self.skip_next_null = true;
                return Ok(());
            }
            if !self.out.ends_with('{') {
                self.out.push(',');
            }
            lex::escape_json(&mut self.out, fname);
            self.out.push(':');
            Ok(())
        }
        fn array_element_start(&mut self, _: &Lexer, isnull: bool) -> Result<()> {
            if isnull && self.strip_in_arrays {
                self.skip_next_null = true;
                return Ok(());
            }
            if !self.out.is_empty() && !self.out.ends_with('[') {
                self.out.push(',');
            }
            Ok(())
        }
        fn scalar(&mut self, _: &Lexer, token: Option<String>, tt: Tok) -> Result<()> {
            if self.skip_next_null {
                self.skip_next_null = false;
                return Ok(());
            }
            let t = token.unwrap_or_default();
            if tt == Tok::String {
                lex::escape_json(&mut self.out, &t);
            } else {
                self.out.push_str(&t);
            }
            Ok(())
        }
    }
    let mut lex = Lexer::new(json, true);
    let mut s = S {
        out: String::new(),
        skip_next_null: false,
        strip_in_arrays,
    };
    lex::parse_or_error(&mut lex, &mut s)?;
    Ok(s.out)
}
