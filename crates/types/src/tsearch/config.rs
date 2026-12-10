//! Text search configurations: lexizing a parsed text through the
//! configuration's dictionaries (ts_parse.c), `to_tsvector` and the
//! `*to_tsquery` functions (to_tsany.c), `ts_headline` (wparser.c,
//! ts_parse.c) and `ts_debug`'s pieces.

use std::collections::VecDeque;
use std::sync::Arc;

use errors::{PgError, error, sqlstate};

use super::dict::{
    DefElem, DictSubState, Dictionary, TSL_ADDPOS, TSL_FILTER, TSL_PREFIX, TsLexeme,
};
use super::tsquery::{Item, OP_AND, OP_PHRASE, QueryMode, QueryParser, TsQuery, parse_tsquery};
use super::tsvector::{Lexeme, build};
use super::wparser::{HeadlineParsedText, HlWord, generate_headline, prsd_headline};
use super::*;
use crate::Result;

/// The default parser's OID (`pg_ts_parser` "default"), the only parser.
pub const DEFAULT_PARSER_OID: u32 = 3722;

/// A dictionary in a configuration's map: its OID (multi-word
/// dictionaries are matched by it) and the initialized dictionary.
#[derive(Clone, Debug)]
pub struct DictRef {
    pub oid: u32,
    pub dict: Arc<Dictionary>,
}

/// A resolved text search configuration (`TSConfigCacheEntry`): for each
/// token type of the (default) parser, the dictionaries to try in order.
/// `map[t]` is token type `t`'s list; index 0 is unused; types past the
/// end or with an empty list are not indexed.
#[derive(Clone, Debug, Default)]
pub struct TsConfig {
    pub map: Vec<Vec<DictRef>>,
    pub ctx: super::ParseCtx,
}

impl TsConfig {
    fn dicts(&self, typ: i32) -> &[DictRef] {
        if typ <= 0 {
            return &[];
        }
        self.map.get(typ as usize).map_or(&[], |v| v.as_slice())
    }
}

fn too_long_notice() -> PgError {
    errors::report!(
        Notice,
        sqlstate::PROGRAM_LIMIT_EXCEEDED,
        "word is too long to be indexed"
    )
    .detail(
        "Words longer than %d characters are ignored.",
        errors::args![MAXSTRLEN as i32],
    )
}

// ---------- LexizeExec (ts_parse.c) ----------

#[derive(Clone)]
struct ParsedLex<'t> {
    typ: i32,
    lemm: &'t [u8],
    seq: u64,
}

struct LexizeData<'c, 't> {
    cfg: &'c TsConfig,
    cur_dict: Option<DictRef>,
    pos_dict: usize,
    state: DictSubState,
    cur_sub: Option<u64>,
    towork: VecDeque<ParsedLex<'t>>,
    waste: Vec<ParsedLex<'t>>,
    last_res: Option<u64>,
    tmp_res: Option<Vec<TsLexeme>>,
    seq: u64,
}

impl<'c, 't> LexizeData<'c, 't> {
    fn new(cfg: &'c TsConfig) -> Self {
        LexizeData {
            cfg,
            cur_dict: None,
            pos_dict: 0,
            state: DictSubState::default(),
            cur_sub: None,
            towork: VecDeque::new(),
            waste: Vec::new(),
            last_res: None,
            tmp_res: None,
            seq: 0,
        }
    }
    fn add_lemm(&mut self, typ: i32, lemm: &'t [u8]) {
        self.towork.push_back(ParsedLex {
            typ,
            lemm,
            seq: self.seq,
        });
        self.cur_sub = Some(self.seq);
        self.seq += 1;
    }
    fn remove_head(&mut self) {
        if let Some(h) = self.towork.pop_front() {
            self.waste.push(h);
        }
        self.pos_dict = 0;
    }
    fn node(&self, seq: u64) -> Option<&ParsedLex<'t>> {
        let first = self.towork.front()?.seq;
        self.towork.get(seq.checked_sub(first)? as usize)
    }
    fn next_of(&self, seq: u64) -> Option<u64> {
        self.node(seq + 1).map(|n| n.seq)
    }
    fn set_corr_lex(&mut self) -> Vec<ParsedLex<'t>> {
        std::mem::take(&mut self.waste)
    }
    fn move_to_waste(&mut self, stop: Option<u64>) {
        while let Some(h) = self.towork.front() {
            let is_stop = Some(h.seq) == stop;
            if is_stop {
                self.cur_sub = self.next_of(h.seq);
            }
            self.remove_head();
            if is_stop {
                break;
            }
        }
    }

    /// `LexizeExec`: the next normalized lexemes, and the tokens they came
    /// from.
    fn exec(&mut self) -> Result<(Option<Vec<TsLexeme>>, Vec<ParsedLex<'t>>)> {
        'outer: loop {
            match self.cur_dict.clone() {
                None => {
                    while let Some(cur) = self.towork.front().cloned() {
                        let map = self.cfg.dicts(cur.typ);
                        if cur.typ == 0 || map.is_empty() {
                            self.remove_head();
                            continue;
                        }
                        let mut lemm: Vec<u8> = cur.lemm.to_vec();
                        let mut i = self.pos_dict;
                        while i < map.len() {
                            self.state.isend = false;
                            self.state.getnext = false;
                            self.state.private_state.clear();
                            let res = map[i].dict.lexize(&lemm, Some(&mut self.state))?;
                            if self.state.getnext {
                                self.cur_dict = Some(map[i].clone());
                                self.pos_dict = i + 1;
                                self.cur_sub = self.next_of(cur.seq);
                                if let Some(r) = res {
                                    self.tmp_res = Some(r);
                                    self.last_res = Some(cur.seq);
                                }
                                continue 'outer;
                            }
                            i += 1;
                            let Some(res) = res else { continue };
                            if res.first().is_some_and(|l| l.flags & TSL_FILTER != 0) {
                                lemm = res[0].lexeme.clone();
                                continue;
                            }
                            self.remove_head();
                            return Ok((Some(res), self.set_corr_lex()));
                        }
                        self.remove_head();
                    }
                }
                Some(dict) => {
                    while let Some(cs) = self.cur_sub {
                        let cur = self.node(cs).cloned().expect("curSub");
                        if cur.typ != 0 {
                            let map = self.cfg.dicts(cur.typ);
                            if map.is_empty() {
                                self.cur_sub = self.next_of(cs);
                                continue;
                            }
                            if !map.iter().any(|d| d.oid == dict.oid) {
                                self.cur_dict = None;
                                continue 'outer;
                            }
                        }
                        self.state.isend = cur.typ == 0;
                        self.state.getnext = false;
                        let res = dict.dict.lexize(cur.lemm, Some(&mut self.state))?;
                        if self.state.getnext {
                            self.cur_sub = self.next_of(cs);
                            if let Some(r) = res {
                                self.tmp_res = Some(r);
                                self.last_res = Some(cs);
                            }
                            continue;
                        }
                        if res.is_some() || self.tmp_res.is_some() {
                            let res = match res {
                                Some(r) => {
                                    self.move_to_waste(self.cur_sub);
                                    r
                                }
                                None => {
                                    let r = self.tmp_res.take().unwrap();
                                    self.move_to_waste(self.last_res);
                                    r
                                }
                            };
                            self.cur_dict = None;
                            self.pos_dict = 0;
                            self.last_res = None;
                            self.tmp_res = None;
                            return Ok((Some(res), self.set_corr_lex()));
                        }
                        self.cur_dict = None;
                        continue 'outer;
                    }
                }
            }
            return Ok((None, self.set_corr_lex()));
        }
    }
}

/// `ParsedWord`.
#[derive(Clone, Debug)]
pub struct ParsedWord {
    pub word: Vec<u8>,
    pub nvariant: u16,
    pub flags: u16,
    pub pos: u16,
}

/// `ParsedText`.
#[derive(Clone, Debug, Default)]
pub struct ParsedText {
    pub words: Vec<ParsedWord>,
    pub pos: i32,
}

/// The default parser's tokens plus the end marker (type 0).
fn tokens(text: &[u8], ctx: super::ParseCtx) -> Vec<(i32, &[u8])> {
    let mut t = super::wparser::parse(text, ctx);
    t.push((0, &[]));
    t
}

/// `parsetext`.
pub fn parsetext(
    cfg: &TsConfig,
    prs: &mut ParsedText,
    text: &[u8],
    notices: &mut Vec<PgError>,
) -> Result<()> {
    let mut ld = LexizeData::new(cfg);
    for (typ, lemm) in tokens(text, cfg.ctx) {
        if typ > 0 && lemm.len() > MAXSTRLEN {
            notices.push(too_long_notice());
            continue;
        }
        ld.add_lemm(typ, lemm);
        while let (Some(norms), _) = ld.exec()? {
            prs.pos += 1;
            for l in norms {
                if l.lexeme.len() > MAXSTRLEN {
                    notices.push(too_long_notice());
                    continue;
                }
                if l.flags & TSL_ADDPOS != 0 {
                    prs.pos += 1;
                }
                prs.words.push(ParsedWord {
                    nvariant: l.nvariant,
                    flags: l.flags & TSL_PREFIX,
                    pos: limitpos(prs.pos) as u16,
                    word: l.lexeme,
                });
            }
        }
    }
    Ok(())
}

/// `make_tsvector` (with `uniqueWORD`).
pub fn make_tsvector(prs: ParsedText) -> Result<Vec<u8>> {
    let mut words = prs.words;
    if words.len() > 1 {
        pg_qsort(&mut words, &mut |a, b| {
            let r = ts_compare_string(&a.word, &b.word, false);
            if r != 0 {
                r
            } else if a.pos == b.pos {
                0
            } else if a.pos > b.pos {
                1
            } else {
                -1
            }
        });
    }
    let mut out: Vec<Lexeme> = Vec::new();
    for w in words {
        let p = limitpos(w.pos as i32) as u16;
        match out.last_mut() {
            Some(r) if r.word == w.word => {
                let last = *r.pos.last().unwrap();
                if r.pos.len() < MAXNUMPOS - 1 && last as i32 != MAXENTRYPOS - 1 && last != p {
                    r.pos.push(p);
                }
            }
            _ => out.push(Lexeme {
                word: w.word,
                haspos: true,
                pos: vec![p],
            }),
        }
    }
    let mut total = 0usize;
    for l in &out {
        if l.word.is_empty() || l.word.len() > MAXSTRLEN {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "lexeme is too long for tsvector (%zu bytes, max %zu bytes)",
                l.word.len(),
                MAXSTRLEN
            ));
        }
        total += l.word.len();
        total = (total + 1) & !1;
        total += 2 + 2 * l.pos.len();
    }
    if total > MAXSTRPOS {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "string is too long for tsvector (%zu bytes, max %zu bytes)", total, MAXSTRPOS
        ));
    }
    build(&out)
}

/// `to_tsvector_byid`.
pub fn to_tsvector(cfg: &TsConfig, text: &[u8], notices: &mut Vec<PgError>) -> Result<Vec<u8>> {
    let mut prs = ParsedText::default();
    parsetext(cfg, &mut prs, text, notices)?;
    make_tsvector(prs)
}

/// `to_tsvector` over several string values (json/jsonb `to_tsvector`:
/// `add_to_tsvector` bumps the position between values that produced
/// words).
pub fn to_tsvector_values<'a>(
    cfg: &TsConfig,
    values: impl IntoIterator<Item = &'a [u8]>,
    notices: &mut Vec<PgError>,
) -> Result<Vec<u8>> {
    let mut prs = ParsedText::default();
    for v in values {
        let prev = prs.words.len();
        parsetext(cfg, &mut prs, v, notices)?;
        if prs.words.len() > prev {
            prs.pos += 1;
        }
    }
    make_tsvector(prs)
}

/// `pushval_morph`.
fn pushval_morph(
    cfg: &TsConfig,
    qoperator: i8,
    st: &mut QueryParser,
    strval: &[u8],
    weight: i16,
    prefix: bool,
    notices: &mut Vec<PgError>,
) -> Result<()> {
    let mut prs = ParsedText::default();
    parsetext(cfg, &mut prs, strval, notices)?;
    let w = &prs.words;
    if w.is_empty() {
        st.push_stop();
        return Ok(());
    }
    let (mut count, mut pos, mut cntpos) = (0usize, 0u32, 0u32);
    while count < w.len() {
        if pos > 0 && pos + 1 < w[count].pos as u32 {
            while pos + 1 < w[count].pos as u32 {
                st.push_stop();
                if cntpos != 0 {
                    st.push_operator(qoperator, 1);
                }
                cntpos += 1;
                pos += 1;
            }
        }
        pos = w[count].pos as u32;
        let mut cntvar = 0;
        while count < w.len() && pos == w[count].pos as u32 {
            let variant = w[count].nvariant;
            let mut cnt = 0;
            while count < w.len() && pos == w[count].pos as u32 && variant == w[count].nvariant {
                st.push_value(
                    &w[count].word,
                    weight,
                    w[count].flags & TSL_PREFIX != 0 || prefix,
                )?;
                if cnt != 0 {
                    st.push_operator(OP_AND, 0);
                }
                cnt += 1;
                count += 1;
            }
            if cntvar != 0 {
                st.push_operator(super::tsquery::OP_OR, 0);
            }
            cntvar += 1;
        }
        if cntpos != 0 {
            st.push_operator(qoperator, 1);
        }
        cntpos += 1;
    }
    Ok(())
}

fn morph_query(
    cfg: &TsConfig,
    text: &[u8],
    mode: QueryMode,
    qop: i8,
    notices: &mut Vec<PgError>,
) -> Result<Vec<u8>> {
    let mut inner = Vec::new();
    let q = {
        let mut pv = |st: &mut QueryParser, w: &[u8], weight: i16, prefix: bool| {
            pushval_morph(cfg, qop, st, w, weight, prefix, &mut inner)
        };
        parse_tsquery(text, &mut pv, mode, notices)?
    };
    notices.splice(0..0, inner);
    Ok(q.to_bytes())
}

/// `to_tsquery_byid`.
pub fn to_tsquery(cfg: &TsConfig, text: &[u8], notices: &mut Vec<PgError>) -> Result<Vec<u8>> {
    morph_query(cfg, text, QueryMode::Standard, OP_PHRASE, notices)
}
/// `plainto_tsquery_byid`.
pub fn plainto_tsquery(cfg: &TsConfig, text: &[u8], notices: &mut Vec<PgError>) -> Result<Vec<u8>> {
    morph_query(cfg, text, QueryMode::Plain, OP_AND, notices)
}
/// `phraseto_tsquery_byid`.
pub fn phraseto_tsquery(
    cfg: &TsConfig,
    text: &[u8],
    notices: &mut Vec<PgError>,
) -> Result<Vec<u8>> {
    morph_query(cfg, text, QueryMode::Plain, OP_PHRASE, notices)
}
/// `websearch_to_tsquery_byid`.
pub fn websearch_to_tsquery(
    cfg: &TsConfig,
    text: &[u8],
    notices: &mut Vec<PgError>,
) -> Result<Vec<u8>> {
    morph_query(cfg, text, QueryMode::Web, OP_PHRASE, notices)
}

/// `ts_match_tt` (`text @@ text`).
pub fn ts_match_tt(cfg: &TsConfig, a: &[u8], b: &[u8], notices: &mut Vec<PgError>) -> Result<bool> {
    let v = to_tsvector(cfg, a, notices)?;
    let q = plainto_tsquery(cfg, b, notices)?;
    Ok(super::exec::ts_match_vq(&v, &q))
}
/// `ts_match_tq` (`text @@ tsquery`).
pub fn ts_match_tq(cfg: &TsConfig, a: &[u8], q: &[u8], notices: &mut Vec<PgError>) -> Result<bool> {
    let v = to_tsvector(cfg, a, notices)?;
    Ok(super::exec::ts_match_vq(&v, q))
}

// ---------- headline ----------

/// `hlfinditem`.
fn hlfinditem(prs: &mut HeadlineParsedText, q: &TsQuery, pos: i32, buf: &[u8]) {
    let Some(last) = prs.words.len().checked_sub(1) else {
        return;
    };
    prs.words[last].pos = limitpos(pos) as u16;
    for (i, it) in q.items.iter().enumerate() {
        if let Item::Val(o) = it
            && ts_compare_string(q.word(o), buf, o.prefix) == 0
        {
            if prs.words[last].item.is_some() {
                let mut w = prs.words[last].clone();
                w.item = Some(i);
                w.repeated = true;
                prs.words.push(w);
            } else {
                prs.words[last].item = Some(i);
            }
        }
    }
}

/// `addHLParsedLex`.
fn add_hl_parsed_lex(
    prs: &mut HeadlineParsedText,
    q: &TsQuery,
    lexs: Vec<ParsedLex>,
    norms: Option<Vec<TsLexeme>>,
) {
    for l in lexs {
        if l.typ > 0 {
            prs.words.push(HlWord {
                typ: l.typ as u8,
                word: l.lemm.to_vec(),
                ..Default::default()
            });
        }
        let mut savedpos = prs.vectorpos;
        for n in norms.iter().flatten() {
            if n.flags & TSL_ADDPOS != 0 {
                savedpos += 1;
            }
            hlfinditem(prs, q, savedpos, &n.lexeme);
        }
    }
    for n in norms.iter().flatten() {
        if n.flags & TSL_ADDPOS != 0 {
            prs.vectorpos += 1;
        }
    }
}

/// `hlparsetext`: appends the words of `text` to `prs` (whose `vectorpos`
/// carries over, as for json documents).
pub fn hlparsetext(
    cfg: &TsConfig,
    prs: &mut HeadlineParsedText,
    q: &TsQuery,
    text: &[u8],
    notices: &mut Vec<PgError>,
) -> Result<()> {
    let mut ld = LexizeData::new(cfg);
    for (typ, lemm) in tokens(text, cfg.ctx) {
        if typ > 0 && lemm.len() > MAXSTRLEN {
            notices.push(too_long_notice());
            continue;
        }
        ld.add_lemm(typ, lemm);
        loop {
            let (norms, lexs) = ld.exec()?;
            let more = norms.is_some();
            if more {
                prs.vectorpos += 1;
            }
            add_hl_parsed_lex(prs, q, lexs, norms);
            if !more {
                break;
            }
        }
    }
    Ok(())
}

/// `ts_headline_byid_opt`. `opts` is the option text (parsed with
/// `deserialize_deflist`), `None` for the defaults.
pub fn ts_headline(
    cfg: &TsConfig,
    text: &[u8],
    query: &[u8],
    opts: Option<&[u8]>,
    notices: &mut Vec<PgError>,
) -> Result<Vec<u8>> {
    let q = TsQuery::from_bytes(query);
    let mut prs = HeadlineParsedText::default();
    hlparsetext(cfg, &mut prs, &q, text, notices)?;
    let opts: Vec<DefElem> = match opts {
        Some(o) => super::dict::deserialize_deflist(o)?,
        None => Vec::new(),
    };
    prsd_headline(&mut prs, &opts, &q)?;
    Ok(generate_headline(&prs))
}

// ---------- ts_debug ----------

/// One row of `ts_debug`: (alias, description, token, dictionaries,
/// dictionary, lexemes). `dictionary`/`lexemes` are NULL (None) when no
/// dictionary recognized the token. Stock's ts_debug is a SQL function
/// over ts_parse/ts_token_type/pg_ts_config_map/ts_lexize; this computes
/// the same rows given the configuration and the dictionaries' names.
pub type DebugRow = (
    String,
    String,
    Vec<u8>,
    Vec<String>,
    Option<String>,
    Option<Vec<Vec<u8>>>,
);

/// `ts_debug(config, text)`; `name` gives a dictionary's (regdictionary
/// output) name.
pub fn ts_debug(
    cfg: &TsConfig,
    text: &[u8],
    name: &dyn Fn(u32) -> String,
) -> Result<Vec<DebugRow>> {
    let mut rows = Vec::new();
    for (typ, tok) in super::wparser::parse(text, cfg.ctx) {
        let dicts = cfg.dicts(typ);
        let mut dictionary = None;
        let mut lexemes = None;
        for d in dicts {
            if let Some(l) = super::dict::ts_lexize(&d.dict, tok)? {
                dictionary = Some(name(d.oid));
                lexemes = Some(l);
                break;
            }
        }
        // ORDER BY ts_lexize(...) IS NULL, mapseqno LIMIT 1
        if dictionary.is_none() && !dicts.is_empty() {
            dictionary = Some(name(dicts[0].oid));
        }
        rows.push((
            super::wparser::TOK_ALIAS[typ as usize].to_string(),
            super::wparser::LEX_DESCR[typ as usize].to_string(),
            tok.to_vec(),
            dicts.iter().map(|d| name(d.oid)).collect(),
            dictionary,
            lexemes,
        ));
    }
    Ok(rows)
}

// ---------- catalog data and cache ----------

/// A `pg_ts_template` row; `init`/`lexize` are the functions' prosrc.
#[derive(Clone, Debug)]
pub struct TemplateRow {
    pub oid: u32,
    pub name: String,
    pub schema: String,
    pub init: Option<String>,
    /// The init function when an extension provides it.
    pub ext_init: Option<super::dict::ExtInit>,
    pub lexize: String,
}

/// A `pg_ts_dict` row.
#[derive(Clone, Debug)]
pub struct DictRow {
    pub oid: u32,
    pub name: String,
    pub schema: String,
    pub template: u32,
    /// `dictinitoption` (serialized options), NULL = none.
    pub options: Option<String>,
}

/// A `pg_ts_config` row.
#[derive(Clone, Debug)]
pub struct ConfigRow {
    pub oid: u32,
    pub name: String,
    pub schema: String,
    pub parser: u32,
}

/// A `pg_ts_config_map` row.
#[derive(Clone, Copy, Debug)]
pub struct MapRow {
    pub cfg: u32,
    pub tokentype: i32,
    pub seqno: i32,
    pub dict: u32,
}

/// The text search catalogs as plain data (the caller reads them from
/// pg_ts_template/pg_ts_dict/pg_ts_config/pg_ts_config_map).
#[derive(Clone, Debug, Default)]
pub struct TsCatalogData {
    pub templates: Vec<TemplateRow>,
    pub dicts: Vec<DictRow>,
    pub configs: Vec<ConfigRow>,
    pub maps: Vec<MapRow>,
}

/// Snowball languages initdb creates configurations for
/// (snowball_create.pl), and whether a stop-word file ships for them.
pub const SNOWBALL_CONFIGS: &[(&str, bool)] = &[
    ("arabic", false),
    ("armenian", false),
    ("basque", false),
    ("catalan", false),
    ("danish", true),
    ("dutch", true),
    ("english", true),
    ("esperanto", false),
    ("estonian", false),
    ("finnish", true),
    ("french", true),
    ("german", true),
    ("greek", false),
    ("hindi", false),
    ("hungarian", true),
    ("indonesian", false),
    ("irish", false),
    ("italian", true),
    ("lithuanian", false),
    ("nepali", true),
    ("norwegian", true),
    ("polish", false),
    ("portuguese", true),
    ("romanian", false),
    ("russian", true),
    ("serbian", false),
    ("spanish", true),
    ("swedish", true),
    ("tamil", false),
    ("turkish", true),
    ("yiddish", false),
];

impl TsCatalogData {
    /// The rows a fresh stock cluster has: the built-in `simple` objects
    /// plus what snowball_create.sql adds (with made-up OIDs from 20000
    /// for the latter; a real cluster's differ).
    pub fn stock() -> TsCatalogData {
        let pc = "pg_catalog".to_string();
        let mut d = TsCatalogData::default();
        for (oid, name, init, lexize) in [
            (3727, "simple", "dsimple_init", "dsimple_lexize"),
            (3730, "synonym", "dsynonym_init", "dsynonym_lexize"),
            (3733, "ispell", "dispell_init", "dispell_lexize"),
            (3742, "thesaurus", "thesaurus_init", "thesaurus_lexize"),
            (20000, "snowball", "dsnowball_init", "dsnowball_lexize"),
        ] {
            d.templates.push(TemplateRow {
                oid,
                name: name.into(),
                schema: pc.clone(),
                init: Some(init.into()),
                ext_init: None,
                lexize: lexize.into(),
            });
        }
        d.dicts.push(DictRow {
            oid: 3765,
            name: "simple".into(),
            schema: pc.clone(),
            template: 3727,
            options: None,
        });
        d.configs.push(ConfigRow {
            oid: 3748,
            name: "simple".into(),
            schema: pc.clone(),
            parser: DEFAULT_PARSER_OID,
        });
        for t in (1..=11).chain(15..=22) {
            d.maps.push(MapRow {
                cfg: 3748,
                tokentype: t,
                seqno: 1,
                dict: 3765,
            });
        }
        let mut stem_oid = std::collections::HashMap::new();
        for (i, &(lang, stop)) in SNOWBALL_CONFIGS.iter().enumerate() {
            let opts = if stop {
                format!("language = '{lang}', stopwords = '{lang}'")
            } else {
                format!("language = '{lang}'")
            };
            let oid = 20001 + 2 * i as u32;
            d.dicts.push(DictRow {
                oid,
                name: format!("{lang}_stem"),
                schema: pc.clone(),
                template: 20000,
                options: Some(opts),
            });
            stem_oid.insert(lang, oid);
        }
        for (i, &(lang, _)) in SNOWBALL_CONFIGS.iter().enumerate() {
            let cfg = 20002 + 2 * i as u32;
            d.configs.push(ConfigRow {
                oid: cfg,
                name: lang.into(),
                schema: pc.clone(),
                parser: DEFAULT_PARSER_OID,
            });
            let asc = if lang == "hindi" || lang == "russian" {
                "english"
            } else {
                lang
            };
            let mut add = |types: &[i32], dict: u32| {
                for &t in types {
                    d.maps.push(MapRow {
                        cfg,
                        tokentype: t,
                        seqno: 1,
                        dict,
                    });
                }
            };
            add(&[4, 5, 18, 6, 19, 8, 7, 20, 21, 22, 3, 9, 15], 3765);
            add(&[1, 11, 16], stem_oid[asc]);
            add(&[2, 10, 17], stem_oid[lang]);
        }
        d
    }

    fn find<'a, T>(rows: &'a [T], name: &str, key: impl Fn(&T) -> (&str, &str)) -> Option<&'a T> {
        match name.split_once('.') {
            Some((s, n)) => rows.iter().find(|r| key(r) == (s, n)),
            None => ["pg_catalog", "public"]
                .iter()
                .find_map(|s| rows.iter().find(|r| key(r) == (*s, name))),
        }
    }
    /// A dictionary's OID by (optionally qualified) name.
    pub fn dict_oid(&self, name: &str) -> Option<u32> {
        Self::find(&self.dicts, name, |r| (&r.schema, &r.name)).map(|r| r.oid)
    }
    /// A configuration's OID by (optionally qualified) name.
    pub fn config_oid(&self, name: &str) -> Option<u32> {
        Self::find(&self.configs, name, |r| (&r.schema, &r.name)).map(|r| r.oid)
    }
}

/// Initialized dictionaries and resolved configurations (ts_cache.c's
/// caches). Call [`TsCache::invalidate`] after text search DDL.
pub struct TsCache {
    pub data: TsCatalogData,
    pub tsearch_data: std::path::PathBuf,
    /// The database's ctype and encoding (default parser character classes).
    pub ctx: super::ParseCtx,
    dicts: std::sync::Mutex<std::collections::HashMap<u32, Arc<Dictionary>>>,
}

impl TsCache {
    pub fn new(data: TsCatalogData, tsearch_data: std::path::PathBuf) -> TsCache {
        TsCache {
            data,
            tsearch_data,
            ctx: Default::default(),
            dicts: Default::default(),
        }
    }
    pub fn invalidate(&self) {
        self.dicts.lock().unwrap().clear();
    }

    /// `lookup_ts_dictionary_cache`.
    pub fn dictionary(&self, oid: u32) -> Result<Arc<Dictionary>> {
        if let Some(d) = self.dicts.lock().unwrap().get(&oid) {
            return Ok(d.clone());
        }
        let row = self
            .data
            .dicts
            .iter()
            .find(|r| r.oid == oid)
            .ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for text search dictionary %u", oid
                )
            })?;
        let tmpl = self
            .data
            .templates
            .iter()
            .find(|t| t.oid == row.template)
            .ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for text search template %u", row.template
                )
            })?;
        let opts = match &row.options {
            Some(o) => super::dict::deserialize_deflist(o.as_bytes())?,
            None => Vec::new(),
        };
        let lookup = |name: &str| -> Result<Arc<Dictionary>> {
            let oid = self.data.dict_oid(name).ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "text search dictionary \"%s\" does not exist", name
                )
            })?;
            self.dictionary(oid)
        };
        let env = super::dict::DictEnv {
            tsearch_data: self.tsearch_data.clone(),
            lookup_dict: &lookup,
        };
        let d = Arc::new(Dictionary::init(
            tmpl.init.as_deref().unwrap_or("dsimple_init"),
            &opts,
            &env,
            tmpl.ext_init.clone(),
        )?);
        self.dicts.lock().unwrap().insert(oid, d.clone());
        Ok(d)
    }

    /// `lookup_ts_config_cache`.
    pub fn config(&self, oid: u32) -> Result<TsConfig> {
        if !self.data.configs.iter().any(|c| c.oid == oid) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for text search configuration %u", oid
            ));
        }
        let mut rows: Vec<MapRow> = self
            .data
            .maps
            .iter()
            .filter(|m| m.cfg == oid)
            .copied()
            .collect();
        rows.sort_by_key(|m| (m.tokentype, m.seqno));
        let mut map: Vec<Vec<DictRef>> = Vec::new();
        for m in rows {
            let t = m.tokentype as usize;
            if map.len() <= t {
                map.resize(t + 1, Vec::new());
            }
            map[t].push(DictRef {
                oid: m.dict,
                dict: self.dictionary(m.dict)?,
            });
        }
        Ok(TsConfig {
            map,
            ctx: self.ctx,
        })
    }
}

// ---------- json and jsonb (jsonfuncs.c iterate/transform helpers) ----------

/// `jtiKey` etc.: which json values `json[b]_to_tsvector` indexes.
pub const JTI_KEY: u32 = 0x01;
pub const JTI_STRING: u32 = 0x02;
pub const JTI_NUMERIC: u32 = 0x04;
pub const JTI_BOOL: u32 = 0x08;
pub const JTI_ALL: u32 = JTI_KEY | JTI_STRING | JTI_NUMERIC | JTI_BOOL;

/// `parse_jsonb_index_flags`.
pub fn jsonb_index_flags(jb: &[u8]) -> Result<u32> {
    use crate::jsonb::Jv;
    let v = crate::jsonb::decode(jb)?;
    let elems: Vec<&Jv> = match &v {
        Jv::Array(a) => a.iter().collect(),
        Jv::Object(_) => {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "wrong flag type, only arrays and scalars are allowed"
            ));
        }
        s => vec![s],
    };
    let hint = "Possible values are: \"string\", \"numeric\", \"boolean\", \"key\", and \"all\".";
    let mut flags = 0;
    for e in elems {
        let Jv::String(s) = e else {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "flag array element is not a string"
            )
            .hint(hint, vec![]));
        };
        flags |= match s.to_ascii_lowercase().as_str() {
            "all" => JTI_ALL,
            "key" => JTI_KEY,
            "string" => JTI_STRING,
            "numeric" => JTI_NUMERIC,
            "boolean" => JTI_BOOL,
            _ => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "wrong flag in flag array: \"%s\"",
                    s.clone()
                )
                .hint(hint, vec![]));
            }
        };
    }
    Ok(flags)
}

/// `iterate_jsonb_values`: the indexed values in iteration order.
pub fn jsonb_values(jb: &[u8], flags: u32) -> Result<Vec<Vec<u8>>> {
    use crate::jsonb::Jv;
    fn walk(v: &Jv, flags: u32, out: &mut Vec<Vec<u8>>) {
        match v {
            Jv::String(s) if flags & JTI_STRING != 0 => out.push(s.as_bytes().to_vec()),
            Jv::Numeric(n) if flags & JTI_NUMERIC != 0 => {
                out.push(crate::numeric_out(n).into_bytes())
            }
            Jv::Bool(b) if flags & JTI_BOOL != 0 => out.push(if *b {
                b"true".to_vec()
            } else {
                b"false".to_vec()
            }),
            Jv::Array(a) => a.iter().for_each(|x| walk(x, flags, out)),
            Jv::Object(p) => {
                for (k, x) in p {
                    if flags & JTI_KEY != 0 {
                        out.push(k.as_bytes().to_vec());
                    }
                    walk(x, flags, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(&crate::jsonb::decode(jb)?, flags, &mut out);
    Ok(out)
}

/// `iterate_json_values` over json text.
pub fn json_values(json: &[u8], flags: u32) -> Result<Vec<Vec<u8>>> {
    use crate::json::lex::{Lexer, Sem, Tok, parse_or_error};
    struct It {
        flags: u32,
        out: Vec<Vec<u8>>,
    }
    impl Sem for It {
        fn object_field_start(&mut self, _: &Lexer, fname: &str, _: bool) -> Result<()> {
            if self.flags & JTI_KEY != 0 {
                self.out.push(fname.as_bytes().to_vec());
            }
            Ok(())
        }
        fn scalar(&mut self, _: &Lexer, token: Option<String>, tt: Tok) -> Result<()> {
            let want = match tt {
                Tok::String => JTI_STRING,
                Tok::Number => JTI_NUMERIC,
                Tok::True | Tok::False => JTI_BOOL,
                _ => 0,
            };
            if self.flags & want != 0 {
                self.out.push(token.unwrap_or_default().into_bytes());
            }
            Ok(())
        }
    }
    let s = String::from_utf8_lossy(json);
    let mut it = It {
        flags,
        out: Vec::new(),
    };
    parse_or_error(&mut Lexer::new(&s, true), &mut it)?;
    Ok(it.out)
}

/// `json[b]_to_tsvector`: the indexed values through the configuration.
pub fn values_to_tsvector(
    cfg: &TsConfig,
    values: &[Vec<u8>],
    notices: &mut Vec<PgError>,
) -> Result<Vec<u8>> {
    to_tsvector_values(cfg, values.iter().map(|v| v.as_slice()), notices)
}

/// Headlines of a document's string values, sharing one parse state
/// (`HeadlineJsonState`).
pub struct HeadlineState<'a> {
    cfg: &'a TsConfig,
    q: TsQuery,
    opts: Vec<DefElem>,
    prs: HeadlineParsedText,
    pub notices: Vec<PgError>,
}

impl<'a> HeadlineState<'a> {
    pub fn new(cfg: &'a TsConfig, query: &[u8], opts: Option<&[u8]>) -> Result<Self> {
        Ok(HeadlineState {
            cfg,
            q: TsQuery::from_bytes(query),
            opts: match opts {
                Some(o) => super::dict::deserialize_deflist(o)?,
                None => Vec::new(),
            },
            prs: HeadlineParsedText::default(),
            notices: Vec::new(),
        })
    }
    /// `headline_json_value`.
    pub fn value(&mut self, text: &[u8]) -> Result<Vec<u8>> {
        self.prs.words.clear();
        hlparsetext(self.cfg, &mut self.prs, &self.q, text, &mut self.notices)?;
        prsd_headline(&mut self.prs, &self.opts, &self.q)?;
        Ok(generate_headline(&self.prs))
    }
}

/// `ts_headline(jsonb)`: string values replaced by their headlines.
pub fn jsonb_headline(
    cfg: &TsConfig,
    jb: &[u8],
    query: &[u8],
    opts: Option<&[u8]>,
) -> Result<Vec<u8>> {
    use crate::jsonb::Jv;
    fn walk(v: &mut Jv, st: &mut HeadlineState) -> Result<()> {
        match v {
            Jv::String(s) => {
                let h = st.value(s.as_bytes())?;
                *s = String::from_utf8_lossy(&h).into_owned();
            }
            Jv::Array(a) => {
                for x in a.iter_mut() {
                    walk(x, st)?;
                }
            }
            Jv::Object(p) => {
                for (_, x) in p.iter_mut() {
                    walk(x, st)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut st = HeadlineState::new(cfg, query, opts)?;
    let mut v = crate::jsonb::decode(jb)?;
    walk(&mut v, &mut st)?;
    crate::jsonb::encode(&v)
}

/// `ts_headline(json)`: the text rebuilt (`transform_json_string_values`).
pub fn json_headline(
    cfg: &TsConfig,
    json: &[u8],
    query: &[u8],
    opts: Option<&[u8]>,
) -> Result<Vec<u8>> {
    use crate::json::lex::{Lexer, Sem, Tok, escape_json, parse_or_error};
    struct Tr<'a> {
        st: HeadlineState<'a>,
        out: String,
    }
    impl Sem for Tr<'_> {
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
        fn object_field_start(&mut self, _: &Lexer, fname: &str, _: bool) -> Result<()> {
            if !self.out.ends_with('{') {
                self.out.push(',');
            }
            escape_json(&mut self.out, fname);
            self.out.push(':');
            Ok(())
        }
        fn array_element_start(&mut self, _: &Lexer, _: bool) -> Result<()> {
            if !self.out.ends_with('[') {
                self.out.push(',');
            }
            Ok(())
        }
        fn scalar(&mut self, lex: &Lexer, token: Option<String>, tt: Tok) -> Result<()> {
            if tt == Tok::String {
                let h = self.st.value(token.unwrap_or_default().as_bytes())?;
                escape_json(&mut self.out, &String::from_utf8_lossy(&h));
            } else {
                match token {
                    Some(t) => self.out.push_str(&t),
                    None => self.out.push_str(lex.token()),
                }
            }
            Ok(())
        }
    }
    let s = String::from_utf8_lossy(json);
    let mut tr = Tr {
        st: HeadlineState::new(cfg, query, opts)?,
        out: String::new(),
    };
    parse_or_error(&mut Lexer::new(&s, true), &mut tr)?;
    Ok(tr.out.into_bytes())
}
