//! Text search dictionaries: the templates `simple` (dict_simple.c),
//! `snowball` (dict_snowball.c), `synonym` (dict_synonym.c), `thesaurus`
//! (dict_thesaurus.c) and `ispell` (dict_ispell.c, spell.rs), stop-word
//! lists and data files (ts_utils.c, ts_locale.c), `ts_lexize` (dict.c),
//! and dictionary option lists (tsearchcmds.c `deserialize_deflist`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use errors::{PgError, error, sqlstate};

use super::*;
use crate::Result;

/// `TSL_ADDPOS`.
pub const TSL_ADDPOS: u16 = 0x01;
/// `TSL_PREFIX`.
pub const TSL_PREFIX: u16 = 0x02;
/// `TSL_FILTER`.
pub const TSL_FILTER: u16 = 0x04;

/// `TSLexeme`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TsLexeme {
    pub nvariant: u16,
    pub flags: u16,
    pub lexeme: Vec<u8>,
}

impl TsLexeme {
    pub fn new(lexeme: Vec<u8>) -> TsLexeme {
        TsLexeme {
            nvariant: 0,
            flags: 0,
            lexeme,
        }
    }
}

/// `DictSubState`: multi-word dictionaries (thesaurus) keep state here.
#[derive(Clone, Debug, Default)]
pub struct DictSubState {
    pub isend: bool,
    pub getnext: bool,
    /// Thesaurus: the matching entries so far (`private_state`).
    pub private_state: Vec<usize>,
}

// ---------- option lists ----------

/// A `DefElem` value as `deserialize_deflist` builds it.
#[derive(Clone, Debug, PartialEq)]
pub enum DefArg {
    Str(String),
    Int(i32),
    /// The literal text of a float.
    Float(String),
    Bool(bool),
}

/// A dictionary/parser option (`DefElem`).
#[derive(Clone, Debug, PartialEq)]
pub struct DefElem {
    pub name: String,
    pub arg: Option<DefArg>,
}

impl DefElem {
    pub fn new(name: &str, arg: DefArg) -> DefElem {
        DefElem {
            name: name.to_string(),
            arg: Some(arg),
        }
    }
    /// `defGetString`.
    pub fn get_string(&self) -> Result<String> {
        match &self.arg {
            None => Err(error!(
                sqlstate::SYNTAX_ERROR,
                "%s requires a parameter",
                self.name.clone()
            )),
            Some(DefArg::Str(s)) | Some(DefArg::Float(s)) => Ok(s.clone()),
            Some(DefArg::Int(i)) => Ok(i.to_string()),
            Some(DefArg::Bool(b)) => Ok(if *b { "true" } else { "false" }.into()),
        }
    }
    /// `defGetBoolean`.
    pub fn get_bool(&self) -> Result<bool> {
        match &self.arg {
            None => return Ok(true),
            Some(DefArg::Int(0)) => return Ok(false),
            Some(DefArg::Int(1)) => return Ok(true),
            Some(DefArg::Int(_)) => {}
            _ => {
                let s = self.get_string()?;
                for (k, v) in [
                    ("true", true),
                    ("false", false),
                    ("on", true),
                    ("off", false),
                ] {
                    if s.eq_ignore_ascii_case(k) {
                        return Ok(v);
                    }
                }
            }
        }
        Err(error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires a Boolean value",
            self.name.clone()
        ))
    }
}

/// `buildDefItem`.
fn build_def_item(name: &[u8], val: &[u8], quoted: bool) -> DefElem {
    let name = lossy(name);
    let v = lossy(val);
    if !quoted && !val.is_empty() {
        // strtoint: optional sign, digits, nothing after, fits in int
        let (neg, d) = match v.as_bytes()[0] {
            b'+' => (false, &v[1..]),
            b'-' => (true, &v[1..]),
            _ => (false, &v[..]),
        };
        if !d.is_empty()
            && d.bytes().all(|c| c.is_ascii_digit())
            && let Ok(x) = d.parse::<i64>()
            && let Ok(i) = i32::try_from(if neg { -x } else { x })
        {
            return DefElem::new(&name, DefArg::Int(i));
        }
        if crate::float8in(&v).is_ok() {
            return DefElem::new(&name, DefArg::Float(v));
        }
        if v == "true" {
            return DefElem::new(&name, DefArg::Bool(true));
        }
        if v == "false" {
            return DefElem::new(&name, DefArg::Bool(false));
        }
    }
    DefElem::new(&name, DefArg::Str(v))
}

/// `deserialize_deflist`: parses `pg_ts_dict.dictinitoption` (or a
/// headline option string).
pub fn deserialize_deflist(txt: &[u8]) -> Result<Vec<DefElem>> {
    #[derive(PartialEq)]
    enum S {
        WaitKey,
        InKey,
        InQKey,
        WaitEq,
        WaitValue,
        InSqValue,
        InDqValue,
        InWValue,
    }
    let bad = || {
        error!(
            sqlstate::SYNTAX_ERROR,
            "invalid parameter list format: \"%s\"",
            lossy(txt)
        )
    };
    let mut out = Vec::new();
    let mut state = S::WaitKey;
    let mut key: Vec<u8> = Vec::new();
    let mut val: Vec<u8> = Vec::new();
    let mut i = 0;
    let n = txt.len();
    while i < n {
        let c = txt[i];
        match state {
            S::WaitKey => {
                if crate::is_space(c) || c == b',' {
                    i += 1;
                    continue;
                }
                key.clear();
                if c == b'"' {
                    state = S::InQKey;
                } else {
                    key.push(c);
                    state = S::InKey;
                }
            }
            S::InKey => {
                if crate::is_space(c) {
                    state = S::WaitEq;
                } else if c == b'=' {
                    state = S::WaitValue;
                } else {
                    key.push(c);
                }
            }
            S::InQKey => {
                if c == b'"' {
                    if i + 1 < n && txt[i + 1] == b'"' {
                        key.push(c);
                        i += 1;
                    } else {
                        state = S::WaitEq;
                    }
                } else {
                    key.push(c);
                }
            }
            S::WaitEq => {
                if c == b'=' {
                    state = S::WaitValue;
                } else if !crate::is_space(c) {
                    return Err(bad());
                }
            }
            S::WaitValue => {
                val.clear();
                if c == b'\'' {
                    state = S::InSqValue;
                } else if c == b'E' && i + 1 < n && txt[i + 1] == b'\'' {
                    i += 1;
                    state = S::InSqValue;
                } else if c == b'"' {
                    state = S::InDqValue;
                } else if !crate::is_space(c) {
                    val.push(c);
                    state = S::InWValue;
                }
            }
            S::InSqValue => {
                if c == b'\'' {
                    if i + 1 < n && txt[i + 1] == b'\'' {
                        val.push(c);
                        i += 1;
                    } else {
                        out.push(build_def_item(&key, &val, true));
                        state = S::WaitKey;
                    }
                } else if c == b'\\' {
                    if i + 1 < n && txt[i + 1] == b'\\' {
                        val.push(c);
                        i += 1;
                    } else {
                        val.push(c);
                    }
                } else {
                    val.push(c);
                }
            }
            S::InDqValue => {
                if c == b'"' {
                    if i + 1 < n && txt[i + 1] == b'"' {
                        val.push(c);
                        i += 1;
                    } else {
                        out.push(build_def_item(&key, &val, true));
                        state = S::WaitKey;
                    }
                } else {
                    val.push(c);
                }
            }
            S::InWValue => {
                if c == b',' || crate::is_space(c) {
                    out.push(build_def_item(&key, &val, false));
                    state = S::WaitKey;
                } else {
                    val.push(c);
                }
            }
        }
        i += 1;
    }
    if state == S::InWValue {
        out.push(build_def_item(&key, &val, false));
    } else if state != S::WaitKey {
        return Err(bad());
    }
    Ok(out)
}

/// `serialize_deflist`: the `dictinitoption` text for options.
pub fn serialize_deflist(opts: &[DefElem]) -> Result<String> {
    let mut out = String::new();
    for (i, d) in opts.iter().enumerate() {
        let val = d.get_string()?;
        out.push_str(&lossy(&crate::quote_identifier(d.name.as_bytes())));
        out.push_str(" = ");
        if matches!(d.arg, Some(DefArg::Int(_)) | Some(DefArg::Float(_))) {
            out.push_str(&val);
        } else {
            if val.contains('\\') {
                out.push('E');
            }
            out.push('\'');
            for ch in val.chars() {
                if ch == '\'' || ch == '\\' {
                    out.push(ch);
                }
                out.push(ch);
            }
            out.push('\'');
        }
        if i + 1 < opts.len() {
            out.push_str(", ");
        }
    }
    Ok(out)
}

// ---------- data files ----------

/// Where dictionaries read their files (`share/tsearch_data`), and how a
/// thesaurus finds its subdictionary.
pub struct DictEnv<'a> {
    pub tsearch_data: PathBuf,
    /// Looks up an initialized dictionary by (possibly qualified) name
    /// (`get_ts_dict_oid` + `lookup_ts_dictionary_cache`).
    pub lookup_dict: &'a dyn Fn(&str) -> Result<Arc<Dictionary>>,
}

impl DictEnv<'_> {
    /// `get_tsearch_config_filename`.
    pub fn config_filename(&self, basename: &str, ext: &str) -> Result<PathBuf> {
        if !basename
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid text search configuration file name \"%s\"", basename
            ));
        }
        Ok(self.tsearch_data.join(format!("{basename}.{ext}")))
    }

    /// The lines of data file `basename.ext` (`tsearch_readline`), for
    /// extension templates; `what` picks the open error's wording.
    pub fn read_file(&self, basename: &str, ext: &str, what: &'static str) -> Result<Vec<Vec<u8>>> {
        Ok(DataFile::open(&self.config_filename(basename, ext)?, what)?.lines)
    }

    /// The stock installation's `share/tsearch_data`, if found (tests).
    pub fn find_stock_dir() -> Option<PathBuf> {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"));
        for up in ["../..", "../../../..", "../../../../.."] {
            let p = base
                .join(up)
                .join("build/pg-install/share/postgresql/tsearch_data");
            if p.join("english.stop").exists() {
                return Some(p);
            }
        }
        None
    }
}

/// `tsearch_readline` over a whole file: lines with their newline, each
/// checked as UTF-8; errors get stock's "line %d of configuration file"
/// context.
pub(crate) struct DataFile {
    pub path: String,
    pub lines: Vec<Vec<u8>>,
}

impl DataFile {
    pub fn open(path: &Path, what: &'static str) -> Result<DataFile> {
        let b = std::fs::read(path).map_err(|e| {
            let msg = match e.kind() {
                std::io::ErrorKind::NotFound => "No such file or directory".to_string(),
                std::io::ErrorKind::PermissionDenied => "Permission denied".to_string(),
                _ => e.to_string(),
            };
            let p = path.display().to_string();
            match what {
                "stop" => error!(
                    sqlstate::CONFIG_FILE_ERROR,
                    "could not open stop-word file \"%s\": %m", p, msg
                ),
                "syn" => error!(
                    sqlstate::CONFIG_FILE_ERROR,
                    "could not open synonym file \"%s\": %m", p, msg
                ),
                "ths" => error!(
                    sqlstate::CONFIG_FILE_ERROR,
                    "could not open thesaurus file \"%s\": %m", p, msg
                ),
                "dict" => error!(
                    sqlstate::CONFIG_FILE_ERROR,
                    "could not open dictionary file \"%s\": %m", p, msg
                ),
                "unaccent" => error!(
                    sqlstate::CONFIG_FILE_ERROR,
                    "could not open unaccent file \"%s\": %m", p, msg
                ),
                _ => error!(
                    sqlstate::CONFIG_FILE_ERROR,
                    "could not open affix file \"%s\": %m", p, msg
                ),
            }
        })?;
        let path = path.display().to_string();
        let mut lines = Vec::new();
        for (n, l) in b.split_inclusive(|&c| c == b'\n').enumerate() {
            if let Err(mut e) = crate::getmsgtext(&mut &l[..]) {
                e.context = Some(errors::Msg {
                    id: "line %d of configuration file \"%s\"",
                    args: errors::args![(n + 1) as i32, path.clone()],
                });
                return Err(e);
            }
            lines.push(l.to_vec());
        }
        Ok(DataFile { path, lines })
    }

    /// Adds the "line N of configuration file" context to an error raised
    /// while processing line `n` (0-based).
    pub fn context(&self, n: usize, mut e: PgError) -> PgError {
        if e.context.is_none() {
            e.context = Some(errors::Msg {
                id: "line %d of configuration file \"%s\": \"%s\"",
                args: errors::args![(n + 1) as i32, self.path.clone(), lossy(&self.lines[n])],
            });
        }
        e
    }
}

/// `StopList`: sorted lower-cased words.
#[derive(Clone, Debug, Default)]
pub struct StopList(Vec<Vec<u8>>);

impl StopList {
    /// `readstoplist` with `str_tolower`.
    pub fn read(env: &DictEnv, fname: &str) -> Result<StopList> {
        let mut v = Vec::new();
        if !fname.is_empty() {
            let path = env.config_filename(fname, "stop")?;
            let f = DataFile::open(&path, "stop")?;
            for l in &f.lines {
                let end = l
                    .iter()
                    .position(|&c| crate::is_space(c))
                    .unwrap_or(l.len());
                if end == 0 {
                    continue;
                }
                v.push(str_tolower(&l[..end]));
            }
        }
        v.sort();
        Ok(StopList(v))
    }
    /// `searchstoplist`.
    pub fn contains(&self, w: &[u8]) -> bool {
        self.0.binary_search_by(|x| x.as_slice().cmp(w)).is_ok()
    }
}

// ---------- dictionaries ----------

/// An initialized dictionary (`TSDictionaryCacheEntry.dictData` + its
/// lexize function).
pub enum Dictionary {
    Simple {
        stop: StopList,
        accept: bool,
    },
    Snowball {
        stem: super::snowball::Stemmer,
        stop: StopList,
    },
    Synonym {
        /// (in, out, flags), sorted by `in`.
        syn: Vec<(Vec<u8>, Vec<u8>, u16)>,
        case_sensitive: bool,
    },
    Thesaurus(Box<Thesaurus>),
    Ispell {
        stop: StopList,
        dict: Box<super::spell::IspellDict>,
    },
    /// A template an extension provides (dict_int, dict_xsyn, unaccent).
    Ext(Box<dyn TemplateDict>),
}

/// An extension template's lexize function on its initialized state.
/// `None` = word not recognized, `Some(vec![])` = stop word.
pub trait TemplateDict: Send + Sync {
    fn lexize(&self, word: &[u8]) -> Result<Option<Vec<TsLexeme>>>;
}

/// An extension template's init function (`dxsyn_init`, ...): the
/// dictionary's options to its initialized state.
pub type TemplateInit = fn(&[DefElem], &DictEnv) -> Result<Box<dyn TemplateDict>>;

/// An extension's template init function as the host resolved it (its
/// arguments and result converted from the extension API's types).
#[derive(Clone)]
pub struct ExtInit(pub ExtInitFn);

pub type ExtInitFn =
    Arc<dyn Fn(&[DefElem], &DictEnv) -> Result<Box<dyn TemplateDict>> + Send + Sync>;

impl std::fmt::Debug for ExtInit {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("ExtInit")
    }
}

impl std::fmt::Debug for Dictionary {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Dictionary::Simple { .. } => "simple",
            Dictionary::Snowball { .. } => "snowball",
            Dictionary::Synonym { .. } => "synonym",
            Dictionary::Thesaurus(_) => "thesaurus",
            Dictionary::Ispell { .. } => "ispell",
            Dictionary::Ext(_) => "ext",
        })
    }
}

fn multiple(what: &'static str) -> PgError {
    PgError::new(
        errors::Severity::Error,
        sqlstate::INVALID_PARAMETER_VALUE,
        what,
        vec![],
    )
}

impl Dictionary {
    /// Runs a template's init function (`pg_ts_template.tmplinit`'s
    /// prosrc: `dsimple_init`, `dsnowball_init`, `dsynonym_init`,
    /// `thesaurus_init`, `dispell_init`) on the dictionary's options; any
    /// other template is `ext_init`, the host's lookup of its function.
    pub fn init(
        tmplinit: &str,
        opts: &[DefElem],
        env: &DictEnv,
        ext_init: Option<ExtInit>,
    ) -> Result<Dictionary> {
        match tmplinit {
            "dsimple_init" => dsimple_init(opts, env),
            "dsnowball_init" => dsnowball_init(opts, env),
            "dsynonym_init" => dsynonym_init(opts, env),
            "thesaurus_init" => thesaurus_init(opts, env),
            "dispell_init" => dispell_init(opts, env),
            _ => match ext_init {
                Some(f) => (f.0)(opts, env).map(Dictionary::Ext),
                None => Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "text search template function %s is not supported", tmplinit
                )),
            },
        }
    }

    /// The template's lexize function. `None` = word not recognized,
    /// `Some(vec![])` = stop word.
    pub fn lexize(
        &self,
        word: &[u8],
        state: Option<&mut DictSubState>,
    ) -> Result<Option<Vec<TsLexeme>>> {
        match self {
            Dictionary::Simple { stop, accept } => {
                let txt = str_tolower(word);
                if txt.is_empty() || stop.contains(&txt) {
                    Ok(Some(vec![]))
                } else if *accept {
                    Ok(Some(vec![TsLexeme::new(txt)]))
                } else {
                    Ok(None)
                }
            }
            Dictionary::Snowball { stem, stop } => {
                let txt = str_tolower(word);
                if word.len() > 1000 {
                    Ok(Some(vec![TsLexeme::new(txt)]))
                } else if txt.is_empty() || stop.contains(&txt) {
                    Ok(Some(vec![]))
                } else {
                    Ok(Some(vec![TsLexeme::new(stem(&txt))]))
                }
            }
            Dictionary::Synonym {
                syn,
                case_sensitive,
            } => {
                if word.is_empty() || syn.is_empty() {
                    return Ok(None);
                }
                let key = if *case_sensitive {
                    word.to_vec()
                } else {
                    str_tolower(word)
                };
                Ok(
                    c_bsearch(syn, |x| key.as_slice().cmp(&x.0) as i32).map(|i| {
                        vec![TsLexeme {
                            nvariant: 0,
                            flags: syn[i].2,
                            lexeme: syn[i].1.clone(),
                        }]
                    }),
                )
            }
            Dictionary::Thesaurus(t) => t.lexize(word, state),
            Dictionary::Ext(d) => d.lexize(word),
            Dictionary::Ispell { stop, dict } => {
                if word.is_empty() {
                    return Ok(None);
                }
                let txt = str_tolower(word);
                Ok(dict.normalize_word(&txt).map(|res| {
                    res.into_iter()
                        .filter(|l| !stop.contains(&l.lexeme))
                        .collect()
                }))
            }
        }
    }
}

/// `ts_lexize(dict, word)`: the lexemes, or `None` for NULL.
pub fn ts_lexize(d: &Dictionary, word: &[u8]) -> Result<Option<Vec<Vec<u8>>>> {
    let mut st = DictSubState::default();
    let mut res = d.lexize(word, Some(&mut st))?;
    if st.getnext {
        st.isend = true;
        if let Some(r) = d.lexize(word, Some(&mut st))? {
            res = Some(r);
        }
    }
    Ok(res.map(|r| r.into_iter().map(|l| l.lexeme).collect()))
}

fn dsimple_init(opts: &[DefElem], env: &DictEnv) -> Result<Dictionary> {
    let mut stop = None;
    let mut accept = None;
    for d in opts {
        match d.name.as_str() {
            "stopwords" => {
                if stop.is_some() {
                    return Err(multiple("multiple StopWords parameters"));
                }
                stop = Some(StopList::read(env, &d.get_string()?)?);
            }
            "accept" => {
                if accept.is_some() {
                    return Err(multiple("multiple Accept parameters"));
                }
                accept = Some(d.get_bool()?);
            }
            _ => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "unrecognized simple dictionary parameter: \"%s\"",
                    d.name.clone()
                ));
            }
        }
    }
    Ok(Dictionary::Simple {
        stop: stop.unwrap_or_default(),
        accept: accept.unwrap_or(true),
    })
}

fn dsnowball_init(opts: &[DefElem], env: &DictEnv) -> Result<Dictionary> {
    let mut stop = None;
    let mut stem = None;
    for d in opts {
        match d.name.as_str() {
            "stopwords" => {
                if stop.is_some() {
                    return Err(multiple("multiple StopWords parameters"));
                }
                stop = Some(StopList::read(env, &d.get_string()?)?);
            }
            "language" => {
                if stem.is_some() {
                    return Err(multiple("multiple Language parameters"));
                }
                let lang = d.get_string()?;
                stem = Some(super::snowball::stemmer(&lang).ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "no Snowball stemmer available for language \"%s\" and encoding \"%s\"",
                        lang,
                        "UTF8"
                    )
                })?);
            }
            _ => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "unrecognized Snowball parameter: \"%s\"",
                    d.name.clone()
                ));
            }
        }
    }
    let Some(stem) = stem else {
        return Err(multiple("missing Language parameter"));
    };
    Ok(Dictionary::Snowball {
        stem,
        stop: stop.unwrap_or_default(),
    })
}

/// `findwrd`: (start, end) of the next word at or after `i`; with
/// `prefix`, a trailing `*` is cut off and reported.
fn findwrd(l: &[u8], mut i: usize, prefix: bool) -> Option<(usize, usize, u16)> {
    let at = |i: usize| l.get(i).copied().unwrap_or(0);
    while at(i) != 0 && crate::is_space(at(i)) {
        i += mblen_at(l, i).max(1);
    }
    if at(i) == 0 {
        return None;
    }
    let start = i;
    let mut last = i;
    while at(i) != 0 && !crate::is_space(at(i)) {
        last = i;
        i += mblen_at(l, i).max(1);
    }
    if i - last == 1 && at(last) == b'*' && prefix {
        Some((start, last, TSL_PREFIX))
    } else {
        Some((start, i, 0))
    }
}

fn dsynonym_init(opts: &[DefElem], env: &DictEnv) -> Result<Dictionary> {
    let mut filename = None;
    let mut case_sensitive = false;
    for d in opts {
        match d.name.as_str() {
            "synonyms" => filename = Some(d.get_string()?),
            "casesensitive" => case_sensitive = d.get_bool()?,
            _ => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "unrecognized synonym parameter: \"%s\"",
                    d.name.clone()
                ));
            }
        }
    }
    let Some(filename) = filename else {
        return Err(multiple("missing Synonyms parameter"));
    };
    let path = env.config_filename(&filename, "syn")?;
    let f = DataFile::open(&path, "syn")?;
    let mut syn = Vec::new();
    for l in &f.lines {
        let Some((si, ei, _)) = findwrd(l, 0, false) else {
            continue;
        };
        if ei >= l.len() {
            continue;
        }
        let Some((so, eo, flags)) = findwrd(l, ei + 1, true) else {
            continue;
        };
        let (a, b) = (&l[si..ei], &l[so..eo]);
        if case_sensitive {
            syn.push((a.to_vec(), b.to_vec(), flags));
        } else {
            syn.push((str_tolower(a), str_tolower(b), flags));
        }
    }
    pg_qsort(&mut syn, &mut |a, b| a.0.cmp(&b.0) as i32);
    Ok(Dictionary::Synonym {
        syn,
        case_sensitive,
    })
}

fn dispell_init(opts: &[DefElem], env: &DictEnv) -> Result<Dictionary> {
    let mut dict = super::spell::IspellDict::default();
    let (mut aff, mut dic, mut stop) = (false, false, None);
    for d in opts {
        match d.name.as_str() {
            "dictfile" => {
                if dic {
                    return Err(multiple("multiple DictFile parameters"));
                }
                let p = env.config_filename(&d.get_string()?, "dict")?;
                dict.import_dictionary(&p)?;
                dic = true;
            }
            "afffile" => {
                if aff {
                    return Err(multiple("multiple AffFile parameters"));
                }
                let p = env.config_filename(&d.get_string()?, "affix")?;
                dict.import_affixes(&p)?;
                aff = true;
            }
            "stopwords" => {
                if stop.is_some() {
                    return Err(multiple("multiple StopWords parameters"));
                }
                stop = Some(StopList::read(env, &d.get_string()?)?);
            }
            _ => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "unrecognized Ispell parameter: \"%s\"",
                    d.name.clone()
                ));
            }
        }
    }
    if aff && dic {
        dict.sort_dictionary()?;
        dict.sort_affixes()?;
    } else if !aff {
        return Err(multiple("missing AffFile parameter"));
    } else {
        return Err(multiple("missing DictFile parameter"));
    }
    dict.finish_build();
    Ok(Dictionary::Ispell {
        stop: stop.unwrap_or_default(),
        dict: Box::new(dict),
    })
}

// ---------- thesaurus ----------

/// `LexemeInfo` (without `nextvariant`: variant chains live in the
/// caller's `DictSubState`, so the dictionary stays immutable).
#[derive(Clone, Copy, Debug)]
struct LexemeInfo {
    idsubst: u32,
    posinsubst: u16,
    tnvariant: u16,
    nextentry: Option<usize>,
}

/// `TheSubstitute`.
struct TheSubstitute {
    lastlexeme: u16,
    res: Vec<TsLexeme>,
}

/// `DictThesaurus`.
pub struct Thesaurus {
    subdict: Arc<Dictionary>,
    /// (lexeme or None for the stop-word marker, first entry), sorted.
    wrds: Vec<(Option<Vec<u8>>, usize)>,
    infos: Vec<LexemeInfo>,
    subst: Vec<TheSubstitute>,
}

fn thesaurus_init(opts: &[DefElem], env: &DictEnv) -> Result<Dictionary> {
    let mut file: Option<ThesaurusFile> = None;
    let mut subdictname = None;
    for d in opts {
        match d.name.as_str() {
            "dictfile" => {
                if file.is_some() {
                    return Err(multiple("multiple DictFile parameters"));
                }
                file = Some(thesaurus_read(&d.get_string()?, env)?);
            }
            "dictionary" => {
                if subdictname.is_some() {
                    return Err(multiple("multiple Dictionary parameters"));
                }
                subdictname = Some(d.get_string()?);
            }
            _ => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "unrecognized Thesaurus parameter: \"%s\"",
                    d.name.clone()
                ));
            }
        }
    }
    let Some((wrds, subst, raw)) = file else {
        return Err(multiple("missing DictFile parameter"));
    };
    let Some(subdictname) = subdictname else {
        return Err(multiple("missing Dictionary parameter"));
    };
    let subdict = (env.lookup_dict)(&subdictname)?;
    let mut t = Thesaurus {
        subdict,
        wrds: Vec::new(),
        infos: Vec::new(),
        subst,
    };
    t.compile_lexemes(wrds)?;
    t.compile_substitutes(raw)?;
    Ok(Dictionary::Thesaurus(Box::new(t)))
}

/// A thesaurus file: sample words (lexeme, idsubst, posinsubst),
/// substitutes, substitute words (word, useasis) per rule.
type ThesaurusFile = (
    Vec<(Vec<u8>, u32, u16)>,
    Vec<TheSubstitute>,
    Vec<Vec<(Vec<u8>, bool)>>,
);

/// `thesaurusRead`: (sample words (lexeme, idsubst, posinsubst),
/// substitutes, substitute words (word, useasis) per rule).
#[allow(clippy::type_complexity)]
fn thesaurus_read(filename: &str, env: &DictEnv) -> Result<ThesaurusFile> {
    const WAITLEX: u8 = 1;
    const INLEX: u8 = 2;
    const WAITSUBS: u8 = 3;
    const INSUBS: u8 = 4;
    let path = env.config_filename(filename, "ths")?;
    let f = DataFile::open(&path, "ths")?;
    let mut wrds = Vec::new();
    let mut subst = Vec::new();
    let mut raw = Vec::new();
    let mut idsubst: u32 = 0;
    let mut useasis = false;
    let cfg = |m: &'static str| {
        PgError::new(
            errors::Severity::Error,
            sqlstate::CONFIG_FILE_ERROR,
            m,
            vec![],
        )
    };
    for (n, l) in f.lines.iter().enumerate() {
        let at = |i: usize| l.get(i).copied().unwrap_or(0);
        let mut p = 0;
        while at(p) != 0 && crate::is_space(at(p)) {
            p += mblen_at(l, p).max(1);
        }
        if matches!(at(p), b'#' | 0 | b'\n' | b'\r') {
            continue;
        }
        let mut state = WAITLEX;
        let mut begin = 0;
        let mut posinsubst: u32 = 0;
        let mut nwrd: u32 = 0;
        let mut words: Vec<(Vec<u8>, bool)> = Vec::new();
        let mut lastlexeme = 0u16;
        while at(p) != 0 {
            let c = at(p);
            match state {
                WAITLEX => {
                    if c == b':' {
                        if posinsubst == 0 {
                            return Err(f.context(n, cfg("unexpected delimiter")));
                        }
                        state = WAITSUBS;
                    } else if !crate::is_space(c) {
                        begin = p;
                        state = INLEX;
                    }
                }
                INLEX => {
                    if c == b':' || crate::is_space(c) {
                        wrds.push((l[begin..p].to_vec(), idsubst, posinsubst as u16));
                        posinsubst += 1;
                        state = if c == b':' { WAITSUBS } else { WAITLEX };
                    }
                }
                WAITSUBS => {
                    if c == b'*' {
                        useasis = true;
                        state = INSUBS;
                        begin = p + mblen_at(l, p).max(1);
                    } else if c == b'\\' {
                        useasis = false;
                        state = INSUBS;
                        begin = p + mblen_at(l, p).max(1);
                    } else if !crate::is_space(c) {
                        useasis = false;
                        begin = p;
                        state = INSUBS;
                    }
                }
                _ => {
                    if crate::is_space(c) {
                        if p == begin {
                            return Err(f.context(n, cfg("unexpected end of line or lexeme")));
                        }
                        words.push((l[begin..p].to_vec(), useasis));
                        lastlexeme = (posinsubst as u16).wrapping_sub(1);
                        nwrd += 1;
                        state = WAITSUBS;
                    }
                }
            }
            p += mblen_at(l, p).max(1);
        }
        if state == INSUBS {
            if p == begin {
                return Err(f.context(n, cfg("unexpected end of line or lexeme")));
            }
            words.push((l[begin..p].to_vec(), useasis));
            lastlexeme = (posinsubst as u16).wrapping_sub(1);
            nwrd += 1;
        }
        idsubst += 1;
        if !(nwrd != 0 && posinsubst != 0) {
            return Err(f.context(n, cfg("unexpected end of line")));
        }
        if nwrd > u16::MAX as u32 || posinsubst > u16::MAX as u32 {
            return Err(f.context(n, cfg("too many lexemes in thesaurus entry")));
        }
        subst.push(TheSubstitute {
            lastlexeme,
            res: Vec::new(),
        });
        raw.push(words);
    }
    Ok((wrds, subst, raw))
}

fn cmp_info(a: &LexemeInfo, b: &LexemeInfo) -> i32 {
    if a.idsubst == b.idsubst {
        if a.posinsubst == b.posinsubst {
            if a.tnvariant == b.tnvariant {
                return 0;
            }
            return if a.tnvariant > b.tnvariant { 1 } else { -1 };
        }
        return if a.posinsubst > b.posinsubst { 1 } else { -1 };
    }
    if a.idsubst > b.idsubst { 1 } else { -1 }
}

fn cmp_lexeme(a: &Option<Vec<u8>>, b: &Option<Vec<u8>>) -> i32 {
    match (a, b) {
        (None, None) => 0,
        (None, Some(_)) => 1,
        (Some(_), None) => -1,
        (Some(a), Some(b)) => a.cmp(b) as i32,
    }
}

impl Thesaurus {
    fn sub_lexize(&self, w: &[u8]) -> Result<Option<Vec<TsLexeme>>> {
        self.subdict.lexize(w, None)
    }

    /// `compileTheLexeme`.
    fn compile_lexemes(&mut self, wrds: Vec<(Vec<u8>, u32, u16)>) -> Result<()> {
        // (lexeme, info)
        let mut neww: Vec<(Option<Vec<u8>>, LexemeInfo)> = Vec::new();
        for (w, idsubst, pos) in wrds {
            let src = LexemeInfo {
                idsubst,
                posinsubst: pos,
                tnvariant: 1,
                nextentry: None,
            };
            if w == b"?" {
                neww.push((None, src));
                continue;
            }
            match self.sub_lexize(&w)? {
                None => {
                    return Err(error!(
                        sqlstate::CONFIG_FILE_ERROR,
                        "thesaurus sample word \"%s\" isn't recognized by subdictionary (rule %d)",
                        lossy(&w),
                        (idsubst + 1) as i32
                    ));
                }
                Some(r) if r.is_empty() => {
                    return Err(error!(
                        sqlstate::CONFIG_FILE_ERROR,
                        "thesaurus sample word \"%s\" is a stop word (rule %d)",
                        lossy(&w),
                        (idsubst + 1) as i32
                    )
                    .hint(
                        "Use \"?\" to represent a stop word within a sample phrase.",
                        vec![],
                    ));
                }
                Some(r) => {
                    let mut i = 0;
                    while i < r.len() {
                        let curvar = r[i].nvariant;
                        let mut tnvar = 1;
                        let mut k = i + 1;
                        while k < r.len() && r[k].nvariant == r[k - 1].nvariant {
                            tnvar += 1;
                            k += 1;
                        }
                        let mut j = i;
                        while j < r.len() && r[j].nvariant == curvar {
                            neww.push((
                                Some(r[j].lexeme.clone()),
                                LexemeInfo {
                                    tnvariant: tnvar,
                                    ..src
                                },
                            ));
                            j += 1;
                        }
                        i = j;
                    }
                }
            }
        }
        if neww.len() > 1 {
            pg_qsort(&mut neww, &mut |a, b| {
                let r = cmp_lexeme(&a.0, &b.0);
                if r != 0 { r } else { -cmp_info(&a.1, &b.1) }
            });
        }
        // uniq: build entry lists (newest first)
        let mut out: Vec<(Option<Vec<u8>>, usize)> = Vec::new();
        for (lex, info) in neww {
            match out.last_mut() {
                Some(last) if cmp_lexeme(&last.0, &lex) == 0 => {
                    let head = self.infos[last.1];
                    if cmp_info(&info, &head) != 0 {
                        self.infos.push(LexemeInfo {
                            nextentry: Some(last.1),
                            ..info
                        });
                        last.1 = self.infos.len() - 1;
                    }
                }
                _ => {
                    self.infos.push(info);
                    out.push((lex, self.infos.len() - 1));
                }
            }
        }
        self.wrds = out;
        Ok(())
    }

    /// `compileTheSubstitute`.
    fn compile_substitutes(&mut self, raw: Vec<Vec<(Vec<u8>, bool)>>) -> Result<()> {
        for (i, words) in raw.into_iter().enumerate() {
            let mut out: Vec<TsLexeme> = Vec::new();
            for (nw, (w, useasis)) in words.into_iter().enumerate() {
                let lexized = if useasis {
                    Some(vec![TsLexeme {
                        nvariant: nw as u16,
                        flags: 0,
                        lexeme: w.clone(),
                    }])
                } else {
                    self.sub_lexize(&w)?
                };
                match lexized {
                    Some(lx) if !lx.is_empty() => {
                        let toset = if !out.is_empty() {
                            Some(out.len())
                        } else {
                            None
                        };
                        out.extend(lx);
                        if let Some(t) = toset {
                            out[t].flags |= TSL_ADDPOS;
                        }
                    }
                    Some(_) => {
                        return Err(error!(
                            sqlstate::CONFIG_FILE_ERROR,
                            "thesaurus substitute word \"%s\" is a stop word (rule %d)",
                            lossy(&w),
                            (i + 1) as i32
                        ));
                    }
                    None => {
                        return Err(error!(
                            sqlstate::CONFIG_FILE_ERROR,
                            "thesaurus substitute word \"%s\" isn't recognized by subdictionary (rule %d)",
                            lossy(&w),
                            (i + 1) as i32
                        ));
                    }
                }
            }
            if out.is_empty() {
                return Err(error!(
                    sqlstate::CONFIG_FILE_ERROR,
                    "thesaurus substitute phrase is empty (rule %d)",
                    (i + 1) as i32
                ));
            }
            self.subst[i].res = out;
        }
        Ok(())
    }

    /// `findTheLexeme`.
    fn find(&self, lexeme: Option<&[u8]>) -> Option<usize> {
        let key = lexeme.map(<[u8]>::to_vec);
        self.wrds
            .binary_search_by(|x| match cmp_lexeme(&x.0, &key) {
                0 => std::cmp::Ordering::Equal,
                r if r < 0 => std::cmp::Ordering::Less,
                _ => std::cmp::Ordering::Greater,
            })
            .ok()
            .map(|i| self.wrds[i].1)
    }

    /// `matchIdSubst`.
    fn match_id(&self, stored: &[usize], idsubst: u32) -> bool {
        stored.is_empty() || stored.iter().any(|&i| self.infos[i].idsubst == idsubst)
    }

    /// `findVariant`: prepends matches to `chain`.
    fn find_variant(
        &self,
        chain: &mut Vec<usize>,
        stored: &[usize],
        curpos: u16,
        newin: &mut [Option<usize>],
    ) {
        let newn = newin.len();
        loop {
            let Some(mut ptr) = newin[0] else { return };
            let mut i: isize = 0;
            while (i as usize) < newn {
                let iu = i as usize;
                while let Some(x) = newin[iu]
                    && self.infos[x].idsubst < self.infos[ptr].idsubst
                {
                    newin[iu] = self.infos[x].nextentry;
                }
                let Some(x) = newin[iu] else { return };
                if self.infos[x].idsubst > self.infos[ptr].idsubst {
                    ptr = x;
                    i = 0;
                    continue;
                }
                loop {
                    let x = newin[iu].unwrap();
                    if self.infos[x].idsubst != self.infos[ptr].idsubst {
                        break;
                    }
                    if self.infos[x].posinsubst == curpos
                        && self.infos[x].tnvariant as usize == newn
                    {
                        ptr = x;
                        break;
                    }
                    newin[iu] = self.infos[x].nextentry;
                    if newin[iu].is_none() {
                        return;
                    }
                }
                let x = newin[iu].unwrap();
                if self.infos[x].idsubst != self.infos[ptr].idsubst {
                    ptr = x;
                    i = 0;
                    continue;
                }
                i += 1;
            }
            let id = self.infos[ptr].idsubst;
            if self.match_id(stored, id) && (chain.is_empty() || !self.match_id(chain, id)) {
                chain.insert(0, ptr);
            }
            for x in newin.iter_mut() {
                *x = self.infos[x.unwrap()].nextentry;
            }
        }
    }

    /// `thesaurus_lexize`.
    fn lexize(
        &self,
        word: &[u8],
        state: Option<&mut DictSubState>,
    ) -> Result<Option<Vec<TsLexeme>>> {
        let Some(st) = state else {
            return Err(PgError::new(
                errors::Severity::Error,
                sqlstate::INTERNAL_ERROR,
                "forbidden call of thesaurus or nested call",
                vec![],
            ));
        };
        if st.isend {
            return Ok(None);
        }
        let stored = std::mem::take(&mut st.private_state);
        let curpos = match stored.first() {
            Some(&s) => self.infos[s].posinsubst + 1,
            None => 0,
        };
        let res = self.sub_lexize(word)?;
        let mut info: Vec<usize> = Vec::new();
        match res {
            Some(r) if !r.is_empty() => {
                let mut k = 0;
                while k < r.len() {
                    let nv = r[k].nvariant;
                    let base = k;
                    while k < r.len() && r[k].nvariant == nv {
                        k += 1;
                    }
                    let mut infos: Vec<Option<usize>> = Vec::new();
                    let mut ok = true;
                    for l in &r[base..k] {
                        match self.find(Some(&l.lexeme)) {
                            Some(e) => infos.push(Some(e)),
                            None => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if !ok {
                        continue;
                    }
                    self.find_variant(&mut info, &stored, curpos, &mut infos);
                }
            }
            Some(_) => {
                let mut infos = vec![self.find(None)];
                if infos[0].is_some() {
                    self.find_variant(&mut info, &stored, curpos, &mut infos);
                }
            }
            None => {}
        }
        if info.is_empty() {
            st.getnext = false;
            st.private_state = info;
            return Ok(None);
        }
        // checkMatch
        let mut moreres = false;
        let mut found = None;
        for (j, &e) in info.iter().enumerate() {
            if j + 1 < info.len() {
                moreres = true;
            }
            let id = self.infos[e].idsubst as usize;
            if self.subst[id].lastlexeme == curpos {
                found = Some(self.subst[id].res.clone());
                break;
            }
        }
        st.private_state = info;
        if let Some(r) = found {
            st.getnext = moreres;
            return Ok(Some(r));
        }
        st.getnext = true;
        Ok(None)
    }
}
