//! The default text search parser (wparser_def.c): token types, the
//! state-machine tokenizer, and the headline selector (`prsd_headline`).

#![allow(non_upper_case_globals, non_snake_case)]

use errors::{error, sqlstate};

use super::dict::DefElem;
use super::exec::{PhraseData, Ternary, ts_execute, ts_execute_locations};
use super::tsquery::TsQuery;
use super::*;
use crate::Result;

pub const ASCIIWORD: i32 = 1;
pub const WORD_T: i32 = 2;
pub const NUMWORD: i32 = 3;
pub const EMAIL: i32 = 4;
pub const URL_T: i32 = 5;
pub const HOST: i32 = 6;
pub const SCIENTIFIC: i32 = 7;
pub const VERSIONNUMBER: i32 = 8;
pub const NUMPARTHWORD: i32 = 9;
pub const PARTHWORD: i32 = 10;
pub const ASCIIPARTHWORD: i32 = 11;
pub const SPACE: i32 = 12;
pub const TAG_T: i32 = 13;
pub const PROTOCOL: i32 = 14;
pub const NUMHWORD: i32 = 15;
pub const ASCIIHWORD: i32 = 16;
pub const HWORD: i32 = 17;
pub const URLPATH: i32 = 18;
pub const FILEPATH: i32 = 19;
pub const DECIMAL_T: i32 = 20;
pub const SIGNEDINT: i32 = 21;
pub const UNSIGNEDINT: i32 = 22;
pub const XMLENTITY: i32 = 23;
pub const LASTNUM: i32 = 23;

/// `tok_alias`.
pub const TOK_ALIAS: [&str; 24] = [
    "",
    "asciiword",
    "word",
    "numword",
    "email",
    "url",
    "host",
    "sfloat",
    "version",
    "hword_numpart",
    "hword_part",
    "hword_asciipart",
    "blank",
    "tag",
    "protocol",
    "numhword",
    "asciihword",
    "hword",
    "url_path",
    "file",
    "float",
    "int",
    "uint",
    "entity",
];

/// `lex_descr`.
pub const LEX_DESCR: [&str; 24] = [
    "",
    "Word, all ASCII",
    "Word, all letters",
    "Word, letters and digits",
    "Email address",
    "URL",
    "Host",
    "Scientific notation",
    "Version number",
    "Hyphenated word part, letters and digits",
    "Hyphenated word part, all letters",
    "Hyphenated word part, all ASCII",
    "Space symbols",
    "XML tag",
    "Protocol head",
    "Hyphenated word, letters and digits",
    "Hyphenated word, all ASCII",
    "Hyphenated word, all letters",
    "URL path",
    "File or path name",
    "Decimal notation",
    "Signed integer",
    "Unsigned integer",
    "XML entity",
];

/// `prsd_lextype` / `ts_token_type`: (tokid, alias, description).
pub fn token_types() -> impl Iterator<Item = (i32, &'static str, &'static str)> {
    (1..=LASTNUM).map(|i| (i, TOK_ALIAS[i as usize], LEX_DESCR[i as usize]))
}

type St = u8;

const A_NEXT: u16 = 0x0000;
const A_BINGO: u16 = 0x0001;
const A_POP: u16 = 0x0002;
const A_PUSH: u16 = 0x0004;
const A_RERUN: u16 = 0x0008;
const A_CLEAR: u16 = 0x0010;
const A_MERGE: u16 = 0x0020;
const A_CLRALL: u16 = 0x0040;

struct Act {
    class: Option<fn(&mut TParser) -> bool>,
    c: u8,
    flags: u16,
    to: St,
    typ: i32,
    special: Option<fn(&mut TParser)>,
}

/// `TParserPosition`.
#[derive(Clone, Copy)]
struct Position {
    posbyte: usize,
    poschar: usize,
    charlen: usize,
    lenbytetoken: usize,
    lenchartoken: usize,
    state: St,
    /// Index of the action that pushed (in `ACTIONS[state]`).
    pushed_at: Option<usize>,
}

/// `TParser`.
struct TParser<'a> {
    s: &'a [u8],
    /// Code points of `s`, with a trailing 0.
    w: &'a [u32],
    stack: Vec<Position>,
    ignore: bool,
    wanthost: bool,
    c: u8,
    token: usize,
    lenbytetoken: usize,
    lenchartoken: usize,
    typ: i32,
    ctx: super::ParseCtx,
}

fn to_wide(s: &[u8]) -> Vec<u32> {
    let mut w = Vec::with_capacity(s.len() + 1);
    let mut i = 0;
    while i < s.len() {
        let l = mblen_at(s, i);
        w.push(utf8_to_unicode(&s[i..i + l]));
        i += l;
    }
    w.push(0);
    w
}

/// `utf8_to_unicode`.
fn utf8_to_unicode(c: &[u8]) -> u32 {
    let b = |i: usize| c.get(i).copied().unwrap_or(0) as u32;
    if b(0) & 0x80 == 0 {
        b(0)
    } else if b(0) & 0xe0 == 0xc0 {
        ((b(0) & 0x1f) << 6) | (b(1) & 0x3f)
    } else if b(0) & 0xf0 == 0xe0 {
        ((b(0) & 0x0f) << 12) | ((b(1) & 0x3f) << 6) | (b(2) & 0x3f)
    } else if b(0) & 0xf8 == 0xf0 {
        ((b(0) & 0x07) << 18) | ((b(1) & 0x3f) << 12) | ((b(2) & 0x3f) << 6) | (b(3) & 0x3f)
    } else {
        0xffff_ffff
    }
}

/// `ucs_wcwidth` == 0 (the part `p_isspecial` needs).
fn zero_width(ucs: u32) -> bool {
    if ucs == 0 {
        return true;
    }
    if ucs < 0x20 || (0x7f..0xa0).contains(&ucs) || ucs > 0x10ffff {
        return false;
    }
    NONSPACING
        .binary_search_by(|&(lo, hi)| {
            if hi < ucs {
                std::cmp::Ordering::Less
            } else if lo > ucs {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

impl<'a> TParser<'a> {
    fn new(s: &'a [u8], w: &'a [u32], ctx: super::ParseCtx) -> TParser<'a> {
        TParser {
            s,
            w,
            stack: vec![Position {
                posbyte: 0,
                poschar: 0,
                charlen: 0,
                lenbytetoken: 0,
                lenchartoken: 0,
                state: TPS_Base,
                pushed_at: None,
            }],
            ignore: false,
            wanthost: false,
            c: 0,
            token: 0,
            lenbytetoken: 0,
            lenchartoken: 0,
            typ: 0,
            ctx,
        }
    }
    /// `TParserCopyInit`: a parser starting at our current position.
    fn copy(&self) -> TParser<'a> {
        let st = self.top();
        TParser::new(&self.s[st.posbyte..], &self.w[st.poschar..], self.ctx)
    }
    fn top(&self) -> &Position {
        self.stack.last().unwrap()
    }
    fn top_mut(&mut self) -> &mut Position {
        self.stack.last_mut().unwrap()
    }
    fn wc(&self) -> u32 {
        self.w[self.top().poschar]
    }
    fn byte(&self) -> u8 {
        self.s.get(self.top().posbyte).copied().unwrap_or(0)
    }

    /// `TParserGet`.
    fn get(&mut self) -> bool {
        if self.top().posbyte >= self.s.len() {
            return false;
        }
        self.token = self.top().posbyte;
        self.top_mut().pushed_at = None;
        let mut bingo = false;
        while self.top().posbyte <= self.s.len() {
            let pb = self.top().posbyte;
            let cl = if pb == self.s.len() {
                0
            } else {
                mblen_at(self.s, pb)
            };
            self.top_mut().charlen = cl;
            let state = self.top().state;
            let acts = ACTIONS[state as usize];
            let mut k = match self.top_mut().pushed_at.take() {
                Some(p) => p + 1,
                None => 0,
            };
            while let Some(f) = acts[k].class {
                self.c = acts[k].c;
                if f(self) {
                    break;
                }
                k += 1;
            }
            let item = &acts[k];
            if let Some(sp) = item.special {
                sp(self);
            }
            bingo = item.flags & A_BINGO != 0;
            if bingo {
                let t = self.top_mut();
                let (b, c) = (t.lenbytetoken, t.lenchartoken);
                t.lenbytetoken = 0;
                t.lenchartoken = 0;
                self.lenbytetoken = b;
                self.lenchartoken = c;
                self.typ = item.typ;
            }
            if item.flags & A_POP != 0 {
                self.stack.pop();
            } else if item.flags & A_PUSH != 0 {
                self.top_mut().pushed_at = Some(k);
                let mut n = *self.top();
                n.pushed_at = None;
                self.stack.push(n);
            } else if item.flags & A_CLEAR != 0 {
                let l = self.stack.len();
                self.stack.remove(l - 2);
            } else if item.flags & A_CLRALL != 0 {
                let t = *self.top();
                self.stack.clear();
                self.stack.push(t);
            } else if item.flags & A_MERGE != 0 {
                let ptr = self.stack.pop().unwrap();
                let t = self.top_mut();
                t.posbyte = ptr.posbyte;
                t.poschar = ptr.poschar;
                t.charlen = ptr.charlen;
                t.lenbytetoken = ptr.lenbytetoken;
                t.lenchartoken = ptr.lenchartoken;
            }
            if item.to != TPS_Null {
                self.top_mut().state = item.to;
            }
            if bingo || (self.top().posbyte >= self.s.len() && item.flags & A_RERUN == 0) {
                break;
            }
            if item.flags & (A_RERUN | A_POP) != 0 {
                continue;
            }
            let t = self.top_mut();
            if t.charlen != 0 {
                t.posbyte += t.charlen;
                t.lenbytetoken += t.charlen;
                t.poschar += 1;
                t.lenchartoken += 1;
            }
        }
        bingo
    }
}

// character classes (p_iswhat): in a C ctype with a multibyte encoding any
// non-ASCII character is alpha/alnum; otherwise the database ctype decides.

fn p_isw(p: &TParser, cls: usize) -> bool {
    let wc = p.wc();
    if p.ctx.multibyte && p.ctx.mode == crate::CaseMode::C && wc > 0x7f {
        return true;
    }
    (crate::regexp::mode_ctype(p.ctx.mode).is)(cls, wc)
}
fn p_isalnum(p: &mut TParser) -> bool {
    p_isw(p, regex::locale::CC_ALNUM)
}
fn p_isnotalnum(p: &mut TParser) -> bool {
    !p_isalnum(p)
}
fn p_isalpha(p: &mut TParser) -> bool {
    p_isw(p, regex::locale::CC_ALPHA)
}
fn p_isdigit(p: &mut TParser) -> bool {
    let wc = p.wc();
    wc <= 0x7f && (wc as u8).is_ascii_digit()
}
fn p_isspace(p: &mut TParser) -> bool {
    let wc = p.wc();
    wc <= 0x7f && crate::is_space(wc as u8)
}
fn p_isxdigit(p: &mut TParser) -> bool {
    let wc = p.wc();
    wc <= 0x7f && (wc as u8).is_ascii_hexdigit()
}
fn p_iseq(p: &TParser, c: u8) -> bool {
    p.top().charlen == 1 && p.byte() == c
}
fn p_isEOF(p: &mut TParser) -> bool {
    p.top().posbyte == p.s.len() || p.top().charlen == 0
}
fn p_iseqC(p: &mut TParser) -> bool {
    p_iseq(p, p.c)
}
fn p_isascii(p: &TParser) -> bool {
    p.top().charlen == 1 && p.byte().is_ascii()
}
fn p_isasclet(p: &mut TParser) -> bool {
    p_isascii(p) && p_isalpha(p)
}
fn p_isurlchar(p: &mut TParser) -> bool {
    if p.top().charlen != 1 {
        return false;
    }
    let ch = p.byte();
    if ch <= 0x20 || ch >= 0x7f {
        return false;
    }
    !matches!(
        ch,
        b'"' | b'<' | b'>' | b'\\' | b'^' | b'`' | b'{' | b'|' | b'}'
    )
}
fn p_isstophost(p: &mut TParser) -> bool {
    if p.wanthost {
        p.wanthost = false;
        return true;
    }
    false
}
fn p_isignore(p: &mut TParser) -> bool {
    p.ignore
}
fn p_ishost(p: &mut TParser) -> bool {
    let mut t = p.copy();
    t.wanthost = true;
    if t.get() && t.typ == HOST {
        let charlen = t.top().charlen;
        let (b, c) = (t.lenbytetoken, t.lenchartoken);
        let s = p.top_mut();
        s.posbyte += b;
        s.poschar += c;
        s.lenbytetoken += b;
        s.lenchartoken += c;
        s.charlen = charlen;
        return true;
    }
    false
}
fn p_isURLPath(p: &mut TParser) -> bool {
    let mut t = p.copy();
    let mut n = *t.top();
    n.state = TPS_InURLPathFirst;
    t.stack.push(n);
    if t.get() && t.typ == URLPATH {
        let charlen = t.top().charlen;
        let (b, c) = (t.lenbytetoken, t.lenchartoken);
        let s = p.top_mut();
        s.posbyte += b;
        s.poschar += c;
        s.lenbytetoken += b;
        s.lenchartoken += c;
        s.charlen = charlen;
        return true;
    }
    false
}
fn p_isspecial(p: &mut TParser) -> bool {
    let pb = p.top().posbyte;
    let l = mblen_at(p.s, pb).max(1);
    let ucs = utf8_to_unicode(&p.s[pb..(pb + l).min(p.s.len())]);
    if zero_width(ucs) {
        return true;
    }
    STRANGE_LETTER.binary_search(&p.wc()).is_ok()
}

fn SpecialTags(p: &mut TParser) {
    let tok = &p.s[p.token..];
    match p.top().lenchartoken {
        8 if starts_with_ci(tok, "</script") => p.ignore = false,
        7 if starts_with_ci(tok, "</style") => p.ignore = false,
        7 if starts_with_ci(tok, "<script") => p.ignore = true,
        6 if starts_with_ci(tok, "<style") => p.ignore = true,
        _ => {}
    }
}
fn SpecialFURL(p: &mut TParser) {
    p.wanthost = true;
    let s = p.top_mut();
    s.posbyte -= s.lenbytetoken;
    s.poschar -= s.lenchartoken;
}
fn SpecialHyphen(p: &mut TParser) {
    let s = p.top_mut();
    s.posbyte -= s.lenbytetoken;
    s.poschar -= s.lenchartoken;
}
fn SpecialVerVersion(p: &mut TParser) {
    let s = p.top_mut();
    s.posbyte -= s.lenbytetoken;
    s.poschar -= s.lenchartoken;
    s.lenbytetoken = 0;
    s.lenchartoken = 0;
}

/// The default parser over a text: yields (token type, token bytes)
/// (`prsd_start` / `prsd_nexttoken`; also `ts_parse`).
pub fn parse(text: &[u8], ctx: super::ParseCtx) -> Vec<(i32, &[u8])> {
    let w = to_wide(text);
    let mut p = TParser::new(text, &w, ctx);
    let mut out = Vec::new();
    while p.get() {
        out.push((p.typ, &text[p.token..p.token + p.lenbytetoken]));
    }
    out
}

// ---------- headline (prsd_headline) ----------

/// `HeadlineWordEntry`.
#[derive(Clone, Debug, Default)]
pub struct HlWord {
    pub selected: bool,
    pub in_: bool,
    pub replace: bool,
    pub repeated: bool,
    pub skip: bool,
    pub typ: u8,
    pub word: Vec<u8>,
    /// Lexeme position (`WordEntryPos`).
    pub pos: u16,
    /// The query operand (item index) this word matches.
    pub item: Option<usize>,
}

/// `HeadlineParsedText`.
#[derive(Clone, Debug, Default)]
pub struct HeadlineParsedText {
    pub words: Vec<HlWord>,
    pub vectorpos: i32,
    pub startsel: Vec<u8>,
    pub stopsel: Vec<u8>,
    pub fragdelim: Vec<u8>,
}

fn ts_idignore(x: i32) -> bool {
    x == TAG_T || x == PROTOCOL || x == SPACE || x == XMLENTITY
}
fn hlid_replace(x: i32) -> bool {
    x == TAG_T
}
fn hlid_skip(x: i32) -> bool {
    x == URL_T || x == NUMHWORD || x == ASCIIHWORD || x == HWORD
}
fn nonwordtoken(x: i32) -> bool {
    x == SPACE || hlid_replace(x) || hlid_skip(x)
}
fn noendtoken(x: i32) -> bool {
    nonwordtoken(x)
        || x == SCIENTIFIC
        || x == VERSIONNUMBER
        || x == DECIMAL_T
        || x == SIGNEDINT
        || x == UNSIGNEDINT
        || ts_idignore(x)
}

struct Hl<'a> {
    w: &'a mut [HlWord],
    shortword: i32,
}

impl Hl<'_> {
    fn interesting(&self, j: usize) -> bool {
        self.w[j].item.is_some() && !self.w[j].repeated
    }
    fn badend(&self, j: usize) -> bool {
        (noendtoken(self.w[j].typ as i32) || self.w[j].word.len() as i32 <= self.shortword)
            && !self.interesting(j)
    }
    fn nonword(&self, j: usize) -> bool {
        nonwordtoken(self.w[j].typ as i32)
    }
}

/// `checkcondition_HL`.
fn check_hl(words: &[HlWord], item: usize, data: Option<&mut PhraseData>) -> Ternary {
    let mut data = data;
    for w in words {
        if w.item == Some(item) {
            match data.as_deref_mut() {
                None => return Ternary::Yes,
                Some(d) => {
                    if d.pos.is_empty() || *d.pos.last().unwrap() < w.pos {
                        d.pos.push(w.pos);
                    }
                }
            }
        }
    }
    match data {
        Some(d) if !d.pos.is_empty() => Ternary::Yes,
        _ => Ternary::No,
    }
}

/// `hlCover`.
fn hl_cover(
    words: &[HlWord],
    q: &TsQuery,
    locs: &[PhraseData],
    nextpos: &mut i32,
) -> Option<(usize, usize)> {
    let mut pos = *nextpos;
    loop {
        let mut pose = -1;
        for pd in locs {
            let first = pd.pos.iter().map(|&p| p as i32).find(|&e| e >= pos);
            pose = pose.max(first?);
        }
        if pose < 0 {
            return None;
        }
        let mut posb = i32::MAX - 1;
        for pd in locs {
            let mut last = -1;
            for &p in pd.pos.iter().rev() {
                let s = p as i32 - pd.width;
                if s <= pose {
                    last = s;
                    break;
                }
            }
            posb = posb.min(last);
        }
        posb = posb.max(pos);
        if posb <= pose {
            let mut idxb: i64 = -1;
            let mut idxe: i64 = -1;
            for (i, w) in words.iter().enumerate() {
                if w.item.is_none() {
                    continue;
                }
                if idxb < 0 && w.pos as i32 >= posb {
                    idxb = i as i64;
                }
                if w.pos as i32 <= pose {
                    idxe = i as i64;
                } else {
                    break;
                }
            }
            if idxb >= 0 && idxe >= idxb {
                let sub = &words[idxb as usize..=idxe as usize];
                if ts_execute(&q.items, 0, &mut |i, _, d| check_hl(sub, i, d)) {
                    *nextpos = posb + 1;
                    return Some((idxb as usize, idxe as usize));
                }
            }
        }
        pos = posb + 1;
    }
}

/// `mark_fragment`.
fn mark_fragment(w: &mut [HlWord], highlightall: bool, start: i64, end: i64) {
    let mut i = start;
    while i <= end {
        let x = &mut w[i as usize];
        if x.item.is_some() {
            x.selected = true;
        }
        if !highlightall {
            if hlid_replace(x.typ as i32) {
                x.replace = true;
            } else if hlid_skip(x.typ as i32) {
                x.skip = true;
            }
        } else if hlid_skip(x.typ as i32) {
            x.skip = true;
        }
        x.in_ = !x.repeated;
        i += 1;
    }
}

/// `get_next_fragment`: (startpos, endpos, curlen, poslen).
fn get_next_fragment(h: &Hl, startpos: &mut i64, endpos: &mut i64, max_words: i32) -> (i32, i32) {
    let mut i = *startpos;
    while i <= *endpos {
        *startpos = i;
        if h.interesting(i as usize) {
            break;
        }
        i += 1;
    }
    let (mut curlen, mut poslen) = (0, 0);
    i = *startpos;
    while i <= *endpos && curlen < max_words {
        if !h.nonword(i as usize) {
            curlen += 1;
        }
        if h.interesting(i as usize) {
            poslen += 1;
        }
        i += 1;
    }
    if *endpos > i {
        *endpos = i;
        while i >= *startpos {
            *endpos = i;
            if h.interesting(i as usize) {
                break;
            }
            if !h.nonword(i as usize) {
                curlen -= 1;
            }
            i -= 1;
        }
    }
    (curlen, poslen)
}

struct CoverPos {
    startpos: i64,
    endpos: i64,
    poslen: i32,
    curlen: i32,
    chosen: bool,
    excluded: bool,
}

/// `mark_hl_fragments`.
#[allow(clippy::too_many_arguments)]
fn mark_hl_fragments(
    prs: &mut HeadlineParsedText,
    q: &TsQuery,
    locs: &[PhraseData],
    highlightall: bool,
    shortword: i32,
    min_words: i32,
    max_words: i32,
    max_fragments: i32,
) {
    let mut covers: Vec<CoverPos> = Vec::new();
    let mut nextpos = 0;
    while let Some((p, qq)) = hl_cover(&prs.words, q, locs, &mut nextpos) {
        let h = Hl {
            w: &mut prs.words,
            shortword,
        };
        let mut startpos = p as i64;
        let mut endpos = qq as i64;
        while startpos <= endpos {
            let (curlen, poslen) = get_next_fragment(&h, &mut startpos, &mut endpos, max_words);
            covers.push(CoverPos {
                startpos,
                endpos,
                curlen,
                poslen,
                chosen: false,
                excluded: false,
            });
            startpos = endpos + 1;
            endpos = qq as i64;
        }
    }
    let n = prs.words.len() as i64;
    let mut num_f = 0;
    for _ in 0..max_fragments {
        let mut maxitems = 0;
        let mut minwords = i32::MAX;
        let mut min_i: i64 = -1;
        for (i, c) in covers.iter().enumerate() {
            if !c.chosen
                && !c.excluded
                && (maxitems < c.poslen || (maxitems == c.poslen && minwords > c.curlen))
            {
                maxitems = c.poslen;
                minwords = c.curlen;
                min_i = i as i64;
            }
        }
        if min_i < 0 {
            break;
        }
        let mi = min_i as usize;
        covers[mi].chosen = true;
        let mut startpos = covers[mi].startpos;
        let mut endpos = covers[mi].endpos;
        let mut curlen = covers[mi].curlen;
        {
            let h = Hl {
                w: &mut prs.words,
                shortword,
            };
            if curlen < max_words {
                let maxstretch = (max_words - curlen) / 2;
                let mut stretch = 0;
                let mut posmarker = startpos;
                let mut i = startpos - 1;
                while i >= 0 && stretch < maxstretch && !h.w[i as usize].in_ {
                    if !h.nonword(i as usize) {
                        curlen += 1;
                        stretch += 1;
                    }
                    posmarker = i;
                    i -= 1;
                }
                i = posmarker;
                while i < startpos && h.badend(i as usize) {
                    if !h.nonword(i as usize) {
                        curlen -= 1;
                    }
                    i += 1;
                }
                startpos = i;
                posmarker = endpos;
                i = endpos + 1;
                while i < n && curlen < max_words && !h.w[i as usize].in_ {
                    if !h.nonword(i as usize) {
                        curlen += 1;
                    }
                    posmarker = i;
                    i += 1;
                }
                i = posmarker;
                while i > endpos && h.badend(i as usize) {
                    if !h.nonword(i as usize) {
                        curlen -= 1;
                    }
                    i -= 1;
                }
                endpos = i;
            }
        }
        covers[mi].startpos = startpos;
        covers[mi].endpos = endpos;
        covers[mi].curlen = curlen;
        mark_fragment(&mut prs.words, highlightall, startpos, endpos);
        num_f += 1;
        for (i, c) in covers.iter_mut().enumerate() {
            if i != mi
                && ((c.startpos >= startpos && c.startpos <= endpos)
                    || (c.endpos >= startpos && c.endpos <= endpos)
                    || (c.startpos < startpos && c.endpos > endpos))
            {
                c.excluded = true;
            }
        }
    }
    if num_f <= 0 {
        let mut curlen = 0;
        let mut endpos: i64 = -1;
        let mut i = 0;
        while i < n && curlen < min_words {
            if !nonwordtoken(prs.words[i as usize].typ as i32) {
                curlen += 1;
            }
            endpos = i;
            i += 1;
        }
        mark_fragment(&mut prs.words, highlightall, 0, endpos);
    }
}

/// `mark_hl_words`.
fn mark_hl_words(
    prs: &mut HeadlineParsedText,
    q: &TsQuery,
    locs: &[PhraseData],
    highlightall: bool,
    shortword: i32,
    min_words: i32,
    max_words: i32,
) {
    let n = prs.words.len() as i64;
    let (bestb, beste);
    if !highlightall {
        let mut nextpos = 0;
        let mut bb: i64 = -1;
        let mut be: i64 = -1;
        let mut bestlen = -1;
        let mut bestcover = false;
        while let Some((p, qq)) = hl_cover(&prs.words, q, locs, &mut nextpos) {
            let h = Hl {
                w: &mut prs.words,
                shortword,
            };
            let (p, qq) = (p as i64, qq as i64);
            let mut curlen = 0;
            let mut poslen = 0;
            let mut posb = p;
            let mut pose = p;
            let mut i = p;
            while i <= qq && curlen < max_words {
                if !h.nonword(i as usize) {
                    curlen += 1;
                }
                if h.interesting(i as usize) {
                    poslen += 1;
                }
                pose = i;
                i += 1;
            }
            if curlen < max_words {
                i -= 1;
                while i < n && curlen < max_words {
                    if i > qq {
                        if !h.nonword(i as usize) {
                            curlen += 1;
                        }
                        if h.interesting(i as usize) {
                            poslen += 1;
                        }
                    }
                    pose = i;
                    if h.badend(i as usize) {
                        i += 1;
                        continue;
                    }
                    if curlen >= min_words {
                        break;
                    }
                    i += 1;
                }
                if curlen < min_words {
                    i = p - 1;
                    while i >= 0 {
                        if !h.nonword(i as usize) {
                            curlen += 1;
                        }
                        if h.interesting(i as usize) {
                            poslen += 1;
                        }
                        if curlen >= max_words {
                            break;
                        }
                        if h.badend(i as usize) {
                            i -= 1;
                            continue;
                        }
                        if curlen >= min_words {
                            break;
                        }
                        i -= 1;
                    }
                    posb = if i >= 0 { i } else { 0 };
                }
            } else {
                if i > qq {
                    i = qq;
                }
                while curlen > min_words {
                    if !h.badend(i as usize) {
                        break;
                    }
                    if !h.nonword(i as usize) {
                        curlen -= 1;
                    }
                    if h.interesting(i as usize) {
                        poslen -= 1;
                    }
                    pose = i - 1;
                    i -= 1;
                }
            }
            let poscover = posb <= p && pose >= qq;
            if (poscover && !bestcover)
                || (poscover == bestcover && poslen > bestlen)
                || (poscover == bestcover
                    && poslen == bestlen
                    && !h.badend(pose as usize)
                    && h.badend(be as usize))
            {
                bb = posb;
                be = pose;
                bestlen = poslen;
                bestcover = poscover;
            }
        }
        if bestlen < 0 {
            let mut curlen = 0;
            let mut pose: i64 = -1;
            let mut i = 0;
            while i < n && curlen < min_words {
                if !nonwordtoken(prs.words[i as usize].typ as i32) {
                    curlen += 1;
                }
                pose = i;
                i += 1;
            }
            bb = 0;
            be = pose;
        }
        bestb = bb;
        beste = be;
    } else {
        bestb = 0;
        beste = n - 1;
    }
    mark_fragment(&mut prs.words, highlightall, bestb, beste);
}

/// `pg_strtoint32` for headline options.
fn strtoint32(s: &str) -> Result<i32> {
    crate::int4in(s)
}

/// `prsd_headline`: marks the words to show and fills in the selectors.
pub fn prsd_headline(prs: &mut HeadlineParsedText, opts: &[DefElem], q: &TsQuery) -> Result<()> {
    let mut min_words = 15;
    let mut max_words = 35;
    let mut shortword = 3;
    let mut max_fragments = 0;
    let mut highlightall = false;
    let (mut startsel, mut stopsel, mut fragdelim) = (None, None, None);
    for d in opts {
        let val = d.get_string()?;
        let name = d.name.as_str();
        let is = |n: &str| name.eq_ignore_ascii_case(n);
        if is("MaxWords") {
            max_words = strtoint32(&val)?;
        } else if is("MinWords") {
            min_words = strtoint32(&val)?;
        } else if is("ShortWord") {
            shortword = strtoint32(&val)?;
        } else if is("MaxFragments") {
            max_fragments = strtoint32(&val)?;
        } else if is("StartSel") {
            startsel = Some(val.into_bytes());
        } else if is("StopSel") {
            stopsel = Some(val.into_bytes());
        } else if is("FragmentDelimiter") {
            fragdelim = Some(val.into_bytes());
        } else if is("HighlightAll") {
            highlightall = ["1", "on", "true", "t", "y", "yes"]
                .iter()
                .any(|x| val.eq_ignore_ascii_case(x));
        } else {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "unrecognized headline parameter: \"%s\"", name
            ));
        }
    }
    if !highlightall {
        if min_words >= max_words {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "%s must be less than %s", "MinWords", "MaxWords"
            ));
        }
        if min_words <= 0 {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "%s must be positive", "MinWords"
            ));
        }
        if shortword < 0 {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "%s must be >= 0", "ShortWord"
            ));
        }
        if max_fragments < 0 {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "%s must be >= 0", "MaxFragments"
            ));
        }
    }
    let locs = if q.items.is_empty() {
        Vec::new()
    } else {
        let words = &prs.words;
        ts_execute_locations(&q.items, &mut |i, _, d| check_hl(words, i, d))
    };
    if max_fragments == 0 {
        mark_hl_words(prs, q, &locs, highlightall, shortword, min_words, max_words);
    } else {
        mark_hl_fragments(
            prs,
            q,
            &locs,
            highlightall,
            shortword,
            min_words,
            max_words,
            max_fragments,
        );
    }
    prs.startsel = startsel.unwrap_or_else(|| b"<b>".to_vec());
    prs.stopsel = stopsel.unwrap_or_else(|| b"</b>".to_vec());
    prs.fragdelim = fragdelim.unwrap_or_else(|| b" ... ".to_vec());
    for (v, n) in [
        (&prs.startsel, "StartSel"),
        (&prs.stopsel, "StopSel"),
        (&prs.fragdelim, "FragmentDelimiter"),
    ] {
        if v.len() > i16::MAX as usize {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "value for \"%s\" is too long", n
            ));
        }
    }
    Ok(())
}

/// `generateHeadline`.
pub fn generate_headline(prs: &HeadlineParsedText) -> Vec<u8> {
    let mut out = Vec::new();
    let mut numfragments = 0;
    let mut infrag = false;
    for w in &prs.words {
        if w.in_ && !w.repeated {
            if !infrag {
                infrag = true;
                numfragments += 1;
                if numfragments > 1 {
                    out.extend_from_slice(&prs.fragdelim);
                }
            }
            if w.replace {
                out.push(b' ');
            } else if !w.skip {
                if w.selected {
                    out.extend_from_slice(&prs.startsel);
                }
                out.extend_from_slice(&w.word);
                if w.selected {
                    out.extend_from_slice(&prs.stopsel);
                }
            }
        } else if !w.repeated {
            infrag = false;
        }
    }
    out
}

// ---------- tables ----------
// generated from wparser_def.c by a script; do not edit by hand
const TPS_Base: St = 0;
const TPS_InNumWord: St = 1;
const TPS_InAsciiWord: St = 2;
const TPS_InWord: St = 3;
const TPS_InUnsignedInt: St = 4;
const TPS_InSignedIntFirst: St = 5;
const TPS_InSignedInt: St = 6;
const TPS_InSpace: St = 7;
const TPS_InUDecimalFirst: St = 8;
const TPS_InUDecimal: St = 9;
const TPS_InDecimalFirst: St = 10;
const TPS_InDecimal: St = 11;
const TPS_InVerVersion: St = 12;
const TPS_InSVerVersion: St = 13;
const TPS_InVersionFirst: St = 14;
const TPS_InVersion: St = 15;
const TPS_InMantissaFirst: St = 16;
const TPS_InMantissaSign: St = 17;
const TPS_InMantissa: St = 18;
const TPS_InXMLEntityFirst: St = 19;
const TPS_InXMLEntity: St = 20;
const TPS_InXMLEntityNumFirst: St = 21;
const TPS_InXMLEntityNum: St = 22;
const TPS_InXMLEntityHexNumFirst: St = 23;
const TPS_InXMLEntityHexNum: St = 24;
const TPS_InXMLEntityEnd: St = 25;
const TPS_InTagFirst: St = 26;
const TPS_InXMLBegin: St = 27;
const TPS_InTagCloseFirst: St = 28;
const TPS_InTagName: St = 29;
const TPS_InTagBeginEnd: St = 30;
const TPS_InTag: St = 31;
const TPS_InTagEscapeK: St = 32;
const TPS_InTagEscapeKK: St = 33;
const TPS_InTagBackSleshed: St = 34;
const TPS_InTagEnd: St = 35;
const TPS_InCommentFirst: St = 36;
const TPS_InCommentLast: St = 37;
const TPS_InComment: St = 38;
const TPS_InCloseCommentFirst: St = 39;
const TPS_InCloseCommentLast: St = 40;
const TPS_InCommentEnd: St = 41;
const TPS_InHostFirstDomain: St = 42;
const TPS_InHostDomainSecond: St = 43;
const TPS_InHostDomain: St = 44;
const TPS_InPortFirst: St = 45;
const TPS_InPort: St = 46;
const TPS_InHostFirstAN: St = 47;
const TPS_InHost: St = 48;
const TPS_InEmail: St = 49;
const TPS_InFileFirst: St = 50;
const TPS_InFileTwiddle: St = 51;
const TPS_InPathFirst: St = 52;
const TPS_InPathFirstFirst: St = 53;
const TPS_InPathSecond: St = 54;
const TPS_InFile: St = 55;
const TPS_InFileNext: St = 56;
const TPS_InURLPathFirst: St = 57;
const TPS_InURLPathStart: St = 58;
const TPS_InURLPath: St = 59;
const TPS_InFURL: St = 60;
const TPS_InProtocolFirst: St = 61;
const TPS_InProtocolSecond: St = 62;
const TPS_InProtocolEnd: St = 63;
const TPS_InHyphenAsciiWordFirst: St = 64;
const TPS_InHyphenAsciiWord: St = 65;
const TPS_InHyphenWordFirst: St = 66;
const TPS_InHyphenWord: St = 67;
const TPS_InHyphenNumWordFirst: St = 68;
const TPS_InHyphenNumWord: St = 69;
const TPS_InHyphenDigitLookahead: St = 70;
const TPS_InParseHyphen: St = 71;
const TPS_InParseHyphenHyphen: St = 72;
const TPS_InHyphenWordPart: St = 73;
const TPS_InHyphenAsciiWordPart: St = 74;
const TPS_InHyphenNumWordPart: St = 75;
const TPS_InHyphenUnsignedInt: St = 76;
const TPS_Null: St = 77;
static A_TPS_Base: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'<',
        flags: A_PUSH,
        to: TPS_InTagFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isignore),
        c: 0,
        flags: A_NEXT,
        to: TPS_InSpace,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_InAsciiWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isalpha),
        c: 0,
        flags: A_NEXT,
        to: TPS_InWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InUnsignedInt,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_PUSH,
        to: TPS_InSignedIntFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'+',
        flags: A_PUSH,
        to: TPS_InSignedIntFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'&',
        flags: A_PUSH,
        to: TPS_InXMLEntityFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'~',
        flags: A_PUSH,
        to: TPS_InFileTwiddle,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_PUSH,
        to: TPS_InFileFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_PUSH,
        to: TPS_InPathFirstFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_NEXT,
        to: TPS_InSpace,
        typ: 0,
        special: None,
    },
];
static A_TPS_InNumWord: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: NUMWORD,
        special: None,
    },
    Act {
        class: Some(p_isalnum),
        c: 0,
        flags: A_NEXT,
        to: TPS_InNumWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isspecial),
        c: 0,
        flags: A_NEXT,
        to: TPS_InNumWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'@',
        flags: A_PUSH,
        to: TPS_InEmail,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_PUSH,
        to: TPS_InFileFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_PUSH,
        to: TPS_InFileNext,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_PUSH,
        to: TPS_InHyphenNumWordFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: NUMWORD,
        special: None,
    },
];
static A_TPS_InAsciiWord: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: ASCIIWORD,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_PUSH,
        to: TPS_InHostFirstDomain,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_PUSH,
        to: TPS_InFileNext,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_PUSH,
        to: TPS_InHostFirstAN,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_PUSH,
        to: TPS_InHyphenAsciiWordFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'_',
        flags: A_PUSH,
        to: TPS_InHostFirstAN,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'@',
        flags: A_PUSH,
        to: TPS_InEmail,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b':',
        flags: A_PUSH,
        to: TPS_InProtocolFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_PUSH,
        to: TPS_InFileFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_PUSH,
        to: TPS_InHost,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InNumWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isalpha),
        c: 0,
        flags: A_NEXT,
        to: TPS_InWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isspecial),
        c: 0,
        flags: A_NEXT,
        to: TPS_InWord,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: ASCIIWORD,
        special: None,
    },
];
static A_TPS_InWord: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: WORD_T,
        special: None,
    },
    Act {
        class: Some(p_isalpha),
        c: 0,
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isspecial),
        c: 0,
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InNumWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_PUSH,
        to: TPS_InHyphenWordFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: WORD_T,
        special: None,
    },
];
static A_TPS_InUnsignedInt: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: UNSIGNEDINT,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_PUSH,
        to: TPS_InHostFirstDomain,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_PUSH,
        to: TPS_InUDecimalFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'e',
        flags: A_PUSH,
        to: TPS_InMantissaFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'E',
        flags: A_PUSH,
        to: TPS_InMantissaFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_PUSH,
        to: TPS_InHostFirstAN,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'_',
        flags: A_PUSH,
        to: TPS_InHostFirstAN,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'@',
        flags: A_PUSH,
        to: TPS_InEmail,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_PUSH,
        to: TPS_InHost,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isalpha),
        c: 0,
        flags: A_NEXT,
        to: TPS_InNumWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isspecial),
        c: 0,
        flags: A_NEXT,
        to: TPS_InNumWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_PUSH,
        to: TPS_InFileFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: UNSIGNEDINT,
        special: None,
    },
];
static A_TPS_InSignedIntFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT | A_CLEAR,
        to: TPS_InSignedInt,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InSignedInt: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: SIGNEDINT,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_PUSH,
        to: TPS_InDecimalFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'e',
        flags: A_PUSH,
        to: TPS_InMantissaFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'E',
        flags: A_PUSH,
        to: TPS_InMantissaFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: SIGNEDINT,
        special: None,
    },
];
static A_TPS_InSpace: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: SPACE,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'<',
        flags: A_BINGO,
        to: TPS_Base,
        typ: SPACE,
        special: None,
    },
    Act {
        class: Some(p_isignore),
        c: 0,
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_BINGO,
        to: TPS_Base,
        typ: SPACE,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'+',
        flags: A_BINGO,
        to: TPS_Base,
        typ: SPACE,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'&',
        flags: A_BINGO,
        to: TPS_Base,
        typ: SPACE,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_BINGO,
        to: TPS_Base,
        typ: SPACE,
        special: None,
    },
    Act {
        class: Some(p_isnotalnum),
        c: 0,
        flags: A_NEXT,
        to: TPS_InSpace,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: SPACE,
        special: None,
    },
];
static A_TPS_InUDecimalFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_CLEAR,
        to: TPS_InUDecimal,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InUDecimal: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: DECIMAL_T,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InUDecimal,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_PUSH,
        to: TPS_InVersionFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'e',
        flags: A_PUSH,
        to: TPS_InMantissaFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'E',
        flags: A_PUSH,
        to: TPS_InMantissaFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: DECIMAL_T,
        special: None,
    },
];
static A_TPS_InDecimalFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_CLEAR,
        to: TPS_InDecimal,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InDecimal: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: DECIMAL_T,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InDecimal,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_PUSH,
        to: TPS_InVerVersion,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'e',
        flags: A_PUSH,
        to: TPS_InMantissaFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'E',
        flags: A_PUSH,
        to: TPS_InMantissaFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: DECIMAL_T,
        special: None,
    },
];
static A_TPS_InVerVersion: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_RERUN,
        to: TPS_InSVerVersion,
        typ: 0,
        special: Some(SpecialVerVersion),
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InSVerVersion: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_BINGO | A_CLRALL,
        to: TPS_InUnsignedInt,
        typ: SPACE,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InVersionFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_CLEAR,
        to: TPS_InVersion,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InVersion: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: VERSIONNUMBER,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InVersion,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_PUSH,
        to: TPS_InVersionFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: VERSIONNUMBER,
        special: None,
    },
];
static A_TPS_InMantissaFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_CLEAR,
        to: TPS_InMantissa,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'+',
        flags: A_NEXT,
        to: TPS_InMantissaSign,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_NEXT,
        to: TPS_InMantissaSign,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InMantissaSign: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_CLEAR,
        to: TPS_InMantissa,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InMantissa: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: SCIENTIFIC,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InMantissa,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: SCIENTIFIC,
        special: None,
    },
];
static A_TPS_InXMLEntityFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'#',
        flags: A_NEXT,
        to: TPS_InXMLEntityNumFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_InXMLEntity,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b':',
        flags: A_NEXT,
        to: TPS_InXMLEntity,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'_',
        flags: A_NEXT,
        to: TPS_InXMLEntity,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InXMLEntity: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isalnum),
        c: 0,
        flags: A_NEXT,
        to: TPS_InXMLEntity,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b':',
        flags: A_NEXT,
        to: TPS_InXMLEntity,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'_',
        flags: A_NEXT,
        to: TPS_InXMLEntity,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_NEXT,
        to: TPS_InXMLEntity,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_NEXT,
        to: TPS_InXMLEntity,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b';',
        flags: A_NEXT,
        to: TPS_InXMLEntityEnd,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InXMLEntityNumFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'x',
        flags: A_NEXT,
        to: TPS_InXMLEntityHexNumFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'X',
        flags: A_NEXT,
        to: TPS_InXMLEntityHexNumFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InXMLEntityNum,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InXMLEntityNum: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InXMLEntityNum,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b';',
        flags: A_NEXT,
        to: TPS_InXMLEntityEnd,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InXMLEntityHexNumFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isxdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InXMLEntityHexNum,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InXMLEntityHexNum: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isxdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InXMLEntityHexNum,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b';',
        flags: A_NEXT,
        to: TPS_InXMLEntityEnd,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InXMLEntityEnd: &[Act] = &[Act {
    class: None,
    c: 0,
    flags: A_BINGO | A_CLEAR,
    to: TPS_Base,
    typ: XMLENTITY,
    special: None,
}];
static A_TPS_InTagFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_PUSH,
        to: TPS_InTagCloseFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'!',
        flags: A_PUSH,
        to: TPS_InCommentFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'?',
        flags: A_PUSH,
        to: TPS_InXMLBegin,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_PUSH,
        to: TPS_InTagName,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b':',
        flags: A_PUSH,
        to: TPS_InTagName,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'_',
        flags: A_PUSH,
        to: TPS_InTagName,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InXMLBegin: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'x',
        flags: A_NEXT,
        to: TPS_InTag,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InTagCloseFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_InTagName,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InTagName: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_NEXT,
        to: TPS_InTagBeginEnd,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'>',
        flags: A_NEXT,
        to: TPS_InTagEnd,
        typ: 0,
        special: Some(SpecialTags),
    },
    Act {
        class: Some(p_isspace),
        c: 0,
        flags: A_NEXT,
        to: TPS_InTag,
        typ: 0,
        special: Some(SpecialTags),
    },
    Act {
        class: Some(p_isalnum),
        c: 0,
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b':',
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'_',
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InTagBeginEnd: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'>',
        flags: A_NEXT,
        to: TPS_InTagEnd,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InTag: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'>',
        flags: A_NEXT,
        to: TPS_InTagEnd,
        typ: 0,
        special: Some(SpecialTags),
    },
    Act {
        class: Some(p_iseqC),
        c: b'\'',
        flags: A_NEXT,
        to: TPS_InTagEscapeK,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'"',
        flags: A_NEXT,
        to: TPS_InTagEscapeKK,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'=',
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'_',
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'#',
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b':',
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'&',
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'?',
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'%',
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'~',
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isspace),
        c: 0,
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: Some(SpecialTags),
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InTagEscapeK: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'\\',
        flags: A_PUSH,
        to: TPS_InTagBackSleshed,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'\'',
        flags: A_NEXT,
        to: TPS_InTag,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_NEXT,
        to: TPS_InTagEscapeK,
        typ: 0,
        special: None,
    },
];
static A_TPS_InTagEscapeKK: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'\\',
        flags: A_PUSH,
        to: TPS_InTagBackSleshed,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'"',
        flags: A_NEXT,
        to: TPS_InTag,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_NEXT,
        to: TPS_InTagEscapeKK,
        typ: 0,
        special: None,
    },
];
static A_TPS_InTagBackSleshed: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_MERGE,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InTagEnd: &[Act] = &[Act {
    class: None,
    c: 0,
    flags: A_BINGO | A_CLRALL,
    to: TPS_Base,
    typ: TAG_T,
    special: None,
}];
static A_TPS_InCommentFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_NEXT,
        to: TPS_InCommentLast,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'D',
        flags: A_NEXT,
        to: TPS_InTag,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'd',
        flags: A_NEXT,
        to: TPS_InTag,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InCommentLast: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_NEXT,
        to: TPS_InComment,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InComment: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_NEXT,
        to: TPS_InCloseCommentFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InCloseCommentFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_NEXT,
        to: TPS_InCloseCommentLast,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_NEXT,
        to: TPS_InComment,
        typ: 0,
        special: None,
    },
];
static A_TPS_InCloseCommentLast: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'>',
        flags: A_NEXT,
        to: TPS_InCommentEnd,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_NEXT,
        to: TPS_InComment,
        typ: 0,
        special: None,
    },
];
static A_TPS_InCommentEnd: &[Act] = &[Act {
    class: None,
    c: 0,
    flags: A_BINGO | A_CLRALL,
    to: TPS_Base,
    typ: TAG_T,
    special: None,
}];
static A_TPS_InHostFirstDomain: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHostDomainSecond,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHost,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InHostDomainSecond: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHostDomain,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_PUSH,
        to: TPS_InHost,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_PUSH,
        to: TPS_InHostFirstAN,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'_',
        flags: A_PUSH,
        to: TPS_InHostFirstAN,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_PUSH,
        to: TPS_InHostFirstDomain,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'@',
        flags: A_PUSH,
        to: TPS_InEmail,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InHostDomain: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO | A_CLRALL,
        to: TPS_Base,
        typ: HOST,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHostDomain,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_PUSH,
        to: TPS_InHost,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b':',
        flags: A_PUSH,
        to: TPS_InPortFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_PUSH,
        to: TPS_InHostFirstAN,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'_',
        flags: A_PUSH,
        to: TPS_InHostFirstAN,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_PUSH,
        to: TPS_InHostFirstDomain,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'@',
        flags: A_PUSH,
        to: TPS_InEmail,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isstophost),
        c: 0,
        flags: A_BINGO | A_CLRALL,
        to: TPS_InURLPathStart,
        typ: HOST,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_PUSH,
        to: TPS_InFURL,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO | A_CLRALL,
        to: TPS_Base,
        typ: HOST,
        special: None,
    },
];
static A_TPS_InPortFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InPort,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InPort: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO | A_CLRALL,
        to: TPS_Base,
        typ: HOST,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InPort,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isstophost),
        c: 0,
        flags: A_BINGO | A_CLRALL,
        to: TPS_InURLPathStart,
        typ: HOST,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_PUSH,
        to: TPS_InFURL,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO | A_CLRALL,
        to: TPS_Base,
        typ: HOST,
        special: None,
    },
];
static A_TPS_InHostFirstAN: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHost,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHost,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InHost: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHost,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHost,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'@',
        flags: A_PUSH,
        to: TPS_InEmail,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_PUSH,
        to: TPS_InHostFirstDomain,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_PUSH,
        to: TPS_InHostFirstAN,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'_',
        flags: A_PUSH,
        to: TPS_InHostFirstAN,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InEmail: &[Act] = &[
    Act {
        class: Some(p_isstophost),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_ishost),
        c: 0,
        flags: A_BINGO | A_CLRALL,
        to: TPS_Base,
        typ: EMAIL,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InFileFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_InFile,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InFile,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_NEXT,
        to: TPS_InPathFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'_',
        flags: A_NEXT,
        to: TPS_InFile,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'~',
        flags: A_PUSH,
        to: TPS_InFileTwiddle,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InFileTwiddle: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_InFile,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InFile,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'_',
        flags: A_NEXT,
        to: TPS_InFile,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_NEXT,
        to: TPS_InFileFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InPathFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_InFile,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InFile,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'_',
        flags: A_NEXT,
        to: TPS_InFile,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_NEXT,
        to: TPS_InPathSecond,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_NEXT,
        to: TPS_InFileFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InPathFirstFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_NEXT,
        to: TPS_InPathSecond,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_NEXT,
        to: TPS_InFileFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InPathSecond: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO | A_CLEAR,
        to: TPS_Base,
        typ: FILEPATH,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_NEXT | A_PUSH,
        to: TPS_InFileFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_BINGO | A_CLEAR,
        to: TPS_Base,
        typ: FILEPATH,
        special: None,
    },
    Act {
        class: Some(p_isspace),
        c: 0,
        flags: A_BINGO | A_CLEAR,
        to: TPS_Base,
        typ: FILEPATH,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InFile: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: FILEPATH,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_InFile,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InFile,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'.',
        flags: A_PUSH,
        to: TPS_InFileNext,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'_',
        flags: A_NEXT,
        to: TPS_InFile,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_NEXT,
        to: TPS_InFile,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_PUSH,
        to: TPS_InFileFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: FILEPATH,
        special: None,
    },
];
static A_TPS_InFileNext: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_CLEAR,
        to: TPS_InFile,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_CLEAR,
        to: TPS_InFile,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'_',
        flags: A_CLEAR,
        to: TPS_InFile,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InURLPathFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isurlchar),
        c: 0,
        flags: A_NEXT,
        to: TPS_InURLPath,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InURLPathStart: &[Act] = &[Act {
    class: None,
    c: 0,
    flags: A_NEXT,
    to: TPS_InURLPath,
    typ: 0,
    special: None,
}];
static A_TPS_InURLPath: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: URLPATH,
        special: None,
    },
    Act {
        class: Some(p_isurlchar),
        c: 0,
        flags: A_NEXT,
        to: TPS_InURLPath,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: URLPATH,
        special: None,
    },
];
static A_TPS_InFURL: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isURLPath),
        c: 0,
        flags: A_BINGO | A_CLRALL,
        to: TPS_Base,
        typ: URL_T,
        special: Some(SpecialFURL),
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InProtocolFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_NEXT,
        to: TPS_InProtocolSecond,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InProtocolSecond: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'/',
        flags: A_NEXT,
        to: TPS_InProtocolEnd,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InProtocolEnd: &[Act] = &[Act {
    class: None,
    c: 0,
    flags: A_BINGO | A_CLRALL,
    to: TPS_Base,
    typ: PROTOCOL,
    special: None,
}];
static A_TPS_InHyphenAsciiWordFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenAsciiWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isalpha),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenDigitLookahead,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InHyphenAsciiWord: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO | A_CLRALL,
        to: TPS_InParseHyphen,
        typ: ASCIIHWORD,
        special: Some(SpecialHyphen),
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenAsciiWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isalpha),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isspecial),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenNumWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_PUSH,
        to: TPS_InHyphenAsciiWordFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO | A_CLRALL,
        to: TPS_InParseHyphen,
        typ: ASCIIHWORD,
        special: Some(SpecialHyphen),
    },
];
static A_TPS_InHyphenWordFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isalpha),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenDigitLookahead,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InHyphenWord: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO | A_CLRALL,
        to: TPS_InParseHyphen,
        typ: HWORD,
        special: Some(SpecialHyphen),
    },
    Act {
        class: Some(p_isalpha),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isspecial),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenNumWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_PUSH,
        to: TPS_InHyphenWordFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO | A_CLRALL,
        to: TPS_InParseHyphen,
        typ: HWORD,
        special: Some(SpecialHyphen),
    },
];
static A_TPS_InHyphenNumWordFirst: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isalpha),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenNumWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenDigitLookahead,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InHyphenNumWord: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO | A_CLRALL,
        to: TPS_InParseHyphen,
        typ: NUMHWORD,
        special: Some(SpecialHyphen),
    },
    Act {
        class: Some(p_isalnum),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenNumWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isspecial),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenNumWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_PUSH,
        to: TPS_InHyphenNumWordFirst,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO | A_CLRALL,
        to: TPS_InParseHyphen,
        typ: NUMHWORD,
        special: Some(SpecialHyphen),
    },
];
static A_TPS_InHyphenDigitLookahead: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenDigitLookahead,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isalpha),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenNumWord,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isspecial),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenNumWord,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InParseHyphen: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_RERUN,
        to: TPS_Base,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenAsciiWordPart,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isalpha),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenWordPart,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_PUSH,
        to: TPS_InHyphenUnsignedInt,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_iseqC),
        c: b'-',
        flags: A_PUSH,
        to: TPS_InParseHyphenHyphen,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_RERUN,
        to: TPS_Base,
        typ: 0,
        special: None,
    },
];
static A_TPS_InParseHyphenHyphen: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isalnum),
        c: 0,
        flags: A_BINGO | A_CLEAR,
        to: TPS_InParseHyphen,
        typ: SPACE,
        special: None,
    },
    Act {
        class: Some(p_isspecial),
        c: 0,
        flags: A_BINGO | A_CLEAR,
        to: TPS_InParseHyphen,
        typ: SPACE,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static A_TPS_InHyphenWordPart: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: PARTHWORD,
        special: None,
    },
    Act {
        class: Some(p_isalpha),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenWordPart,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isspecial),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenWordPart,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenNumWordPart,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO,
        to: TPS_InParseHyphen,
        typ: PARTHWORD,
        special: None,
    },
];
static A_TPS_InHyphenAsciiWordPart: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: ASCIIPARTHWORD,
        special: None,
    },
    Act {
        class: Some(p_isasclet),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenAsciiWordPart,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isalpha),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenWordPart,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isspecial),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenWordPart,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenNumWordPart,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO,
        to: TPS_InParseHyphen,
        typ: ASCIIPARTHWORD,
        special: None,
    },
];
static A_TPS_InHyphenNumWordPart: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_BINGO,
        to: TPS_Base,
        typ: NUMPARTHWORD,
        special: None,
    },
    Act {
        class: Some(p_isalnum),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenNumWordPart,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isspecial),
        c: 0,
        flags: A_NEXT,
        to: TPS_InHyphenNumWordPart,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_BINGO,
        to: TPS_InParseHyphen,
        typ: NUMPARTHWORD,
        special: None,
    },
];
static A_TPS_InHyphenUnsignedInt: &[Act] = &[
    Act {
        class: Some(p_isEOF),
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isdigit),
        c: 0,
        flags: A_NEXT,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isalpha),
        c: 0,
        flags: A_CLEAR,
        to: TPS_InHyphenNumWordPart,
        typ: 0,
        special: None,
    },
    Act {
        class: Some(p_isspecial),
        c: 0,
        flags: A_CLEAR,
        to: TPS_InHyphenNumWordPart,
        typ: 0,
        special: None,
    },
    Act {
        class: None,
        c: 0,
        flags: A_POP,
        to: TPS_Null,
        typ: 0,
        special: None,
    },
];
static ACTIONS: [&[Act]; 77] = [
    A_TPS_Base,
    A_TPS_InNumWord,
    A_TPS_InAsciiWord,
    A_TPS_InWord,
    A_TPS_InUnsignedInt,
    A_TPS_InSignedIntFirst,
    A_TPS_InSignedInt,
    A_TPS_InSpace,
    A_TPS_InUDecimalFirst,
    A_TPS_InUDecimal,
    A_TPS_InDecimalFirst,
    A_TPS_InDecimal,
    A_TPS_InVerVersion,
    A_TPS_InSVerVersion,
    A_TPS_InVersionFirst,
    A_TPS_InVersion,
    A_TPS_InMantissaFirst,
    A_TPS_InMantissaSign,
    A_TPS_InMantissa,
    A_TPS_InXMLEntityFirst,
    A_TPS_InXMLEntity,
    A_TPS_InXMLEntityNumFirst,
    A_TPS_InXMLEntityNum,
    A_TPS_InXMLEntityHexNumFirst,
    A_TPS_InXMLEntityHexNum,
    A_TPS_InXMLEntityEnd,
    A_TPS_InTagFirst,
    A_TPS_InXMLBegin,
    A_TPS_InTagCloseFirst,
    A_TPS_InTagName,
    A_TPS_InTagBeginEnd,
    A_TPS_InTag,
    A_TPS_InTagEscapeK,
    A_TPS_InTagEscapeKK,
    A_TPS_InTagBackSleshed,
    A_TPS_InTagEnd,
    A_TPS_InCommentFirst,
    A_TPS_InCommentLast,
    A_TPS_InComment,
    A_TPS_InCloseCommentFirst,
    A_TPS_InCloseCommentLast,
    A_TPS_InCommentEnd,
    A_TPS_InHostFirstDomain,
    A_TPS_InHostDomainSecond,
    A_TPS_InHostDomain,
    A_TPS_InPortFirst,
    A_TPS_InPort,
    A_TPS_InHostFirstAN,
    A_TPS_InHost,
    A_TPS_InEmail,
    A_TPS_InFileFirst,
    A_TPS_InFileTwiddle,
    A_TPS_InPathFirst,
    A_TPS_InPathFirstFirst,
    A_TPS_InPathSecond,
    A_TPS_InFile,
    A_TPS_InFileNext,
    A_TPS_InURLPathFirst,
    A_TPS_InURLPathStart,
    A_TPS_InURLPath,
    A_TPS_InFURL,
    A_TPS_InProtocolFirst,
    A_TPS_InProtocolSecond,
    A_TPS_InProtocolEnd,
    A_TPS_InHyphenAsciiWordFirst,
    A_TPS_InHyphenAsciiWord,
    A_TPS_InHyphenWordFirst,
    A_TPS_InHyphenWord,
    A_TPS_InHyphenNumWordFirst,
    A_TPS_InHyphenNumWord,
    A_TPS_InHyphenDigitLookahead,
    A_TPS_InParseHyphen,
    A_TPS_InParseHyphenHyphen,
    A_TPS_InHyphenWordPart,
    A_TPS_InHyphenAsciiWordPart,
    A_TPS_InHyphenNumWordPart,
    A_TPS_InHyphenUnsignedInt,
];
static STRANGE_LETTER: &[u32] = &[
    0x0903, 0x093E, 0x093F, 0x0940, 0x0949, 0x094A, 0x094B, 0x094C, 0x0982, 0x0983, 0x09BE, 0x09BF,
    0x09C0, 0x09C7, 0x09C8, 0x09CB, 0x09CC, 0x09D7, 0x0A03, 0x0A3E, 0x0A3F, 0x0A40, 0x0A83, 0x0ABE,
    0x0ABF, 0x0AC0, 0x0AC9, 0x0ACB, 0x0ACC, 0x0B02, 0x0B03, 0x0B3E, 0x0B40, 0x0B47, 0x0B48, 0x0B4B,
    0x0B4C, 0x0B57, 0x0BBE, 0x0BBF, 0x0BC1, 0x0BC2, 0x0BC6, 0x0BC7, 0x0BC8, 0x0BCA, 0x0BCB, 0x0BCC,
    0x0BD7, 0x0C01, 0x0C02, 0x0C03, 0x0C41, 0x0C42, 0x0C43, 0x0C44, 0x0C82, 0x0C83, 0x0CBE, 0x0CC0,
    0x0CC1, 0x0CC2, 0x0CC3, 0x0CC4, 0x0CC7, 0x0CC8, 0x0CCA, 0x0CCB, 0x0CD5, 0x0CD6, 0x0D02, 0x0D03,
    0x0D3E, 0x0D3F, 0x0D40, 0x0D46, 0x0D47, 0x0D48, 0x0D4A, 0x0D4B, 0x0D4C, 0x0D57, 0x0D82, 0x0D83,
    0x0DCF, 0x0DD0, 0x0DD1, 0x0DD8, 0x0DD9, 0x0DDA, 0x0DDB, 0x0DDC, 0x0DDD, 0x0DDE, 0x0DDF, 0x0DF2,
    0x0DF3, 0x0F3E, 0x0F3F, 0x0F7F, 0x102B, 0x102C, 0x1031, 0x1038, 0x103B, 0x103C, 0x1056, 0x1057,
    0x1062, 0x1063, 0x1064, 0x1067, 0x1068, 0x1069, 0x106A, 0x106B, 0x106C, 0x106D, 0x1083, 0x1084,
    0x1087, 0x1088, 0x1089, 0x108A, 0x108B, 0x108C, 0x108F, 0x17B6, 0x17BE, 0x17BF, 0x17C0, 0x17C1,
    0x17C2, 0x17C3, 0x17C4, 0x17C5, 0x17C7, 0x17C8, 0x1923, 0x1924, 0x1925, 0x1926, 0x1929, 0x192A,
    0x192B, 0x1930, 0x1931, 0x1933, 0x1934, 0x1935, 0x1936, 0x1937, 0x1938, 0x19B0, 0x19B1, 0x19B2,
    0x19B3, 0x19B4, 0x19B5, 0x19B6, 0x19B7, 0x19B8, 0x19B9, 0x19BA, 0x19BB, 0x19BC, 0x19BD, 0x19BE,
    0x19BF, 0x19C0, 0x19C8, 0x19C9, 0x1A19, 0x1A1A, 0x1A1B, 0x1B04, 0x1B35, 0x1B3B, 0x1B3D, 0x1B3E,
    0x1B3F, 0x1B40, 0x1B41, 0x1B43, 0x1B44, 0x1B82, 0x1BA1, 0x1BA6, 0x1BA7, 0x1BAA, 0x1C24, 0x1C25,
    0x1C26, 0x1C27, 0x1C28, 0x1C29, 0x1C2A, 0x1C2B, 0x1C34, 0x1C35, 0xA823, 0xA824, 0xA827, 0xA880,
    0xA881, 0xA8B4, 0xA8B5, 0xA8B6, 0xA8B7, 0xA8B8, 0xA8B9, 0xA8BA, 0xA8BB, 0xA8BC, 0xA8BD, 0xA8BE,
    0xA8BF, 0xA8C0, 0xA8C1, 0xA8C2, 0xA8C3, 0xA952, 0xA953, 0xAA2F, 0xAA30, 0xAA33, 0xAA34, 0xAA4D,
];
static NONSPACING: &[(u32, u32)] = &[
    (0x00AD, 0x00AD),
    (0x0300, 0x036F),
    (0x0483, 0x0489),
    (0x0591, 0x05BD),
    (0x05BF, 0x05BF),
    (0x05C1, 0x05C2),
    (0x05C4, 0x05C5),
    (0x05C7, 0x05C7),
    (0x0600, 0x0605),
    (0x0610, 0x061A),
    (0x061C, 0x061C),
    (0x064B, 0x065F),
    (0x0670, 0x0670),
    (0x06D6, 0x06DD),
    (0x06DF, 0x06E4),
    (0x06E7, 0x06E8),
    (0x06EA, 0x06ED),
    (0x070F, 0x070F),
    (0x0711, 0x0711),
    (0x0730, 0x074A),
    (0x07A6, 0x07B0),
    (0x07EB, 0x07F3),
    (0x07FD, 0x07FD),
    (0x0816, 0x0819),
    (0x081B, 0x0823),
    (0x0825, 0x0827),
    (0x0829, 0x082D),
    (0x0859, 0x085B),
    (0x0890, 0x089F),
    (0x08CA, 0x0902),
    (0x093A, 0x093A),
    (0x093C, 0x093C),
    (0x0941, 0x0948),
    (0x094D, 0x094D),
    (0x0951, 0x0957),
    (0x0962, 0x0963),
    (0x0981, 0x0981),
    (0x09BC, 0x09BC),
    (0x09C1, 0x09C4),
    (0x09CD, 0x09CD),
    (0x09E2, 0x09E3),
    (0x09FE, 0x0A02),
    (0x0A3C, 0x0A3C),
    (0x0A41, 0x0A51),
    (0x0A70, 0x0A71),
    (0x0A75, 0x0A75),
    (0x0A81, 0x0A82),
    (0x0ABC, 0x0ABC),
    (0x0AC1, 0x0AC8),
    (0x0ACD, 0x0ACD),
    (0x0AE2, 0x0AE3),
    (0x0AFA, 0x0B01),
    (0x0B3C, 0x0B3C),
    (0x0B3F, 0x0B3F),
    (0x0B41, 0x0B44),
    (0x0B4D, 0x0B56),
    (0x0B62, 0x0B63),
    (0x0B82, 0x0B82),
    (0x0BC0, 0x0BC0),
    (0x0BCD, 0x0BCD),
    (0x0C00, 0x0C00),
    (0x0C04, 0x0C04),
    (0x0C3C, 0x0C3C),
    (0x0C3E, 0x0C40),
    (0x0C46, 0x0C56),
    (0x0C62, 0x0C63),
    (0x0C81, 0x0C81),
    (0x0CBC, 0x0CBC),
    (0x0CBF, 0x0CBF),
    (0x0CC6, 0x0CC6),
    (0x0CCC, 0x0CCD),
    (0x0CE2, 0x0CE3),
    (0x0D00, 0x0D01),
    (0x0D3B, 0x0D3C),
    (0x0D41, 0x0D44),
    (0x0D4D, 0x0D4D),
    (0x0D62, 0x0D63),
    (0x0D81, 0x0D81),
    (0x0DCA, 0x0DCA),
    (0x0DD2, 0x0DD6),
    (0x0E31, 0x0E31),
    (0x0E34, 0x0E3A),
    (0x0E47, 0x0E4E),
    (0x0EB1, 0x0EB1),
    (0x0EB4, 0x0EBC),
    (0x0EC8, 0x0ECE),
    (0x0F18, 0x0F19),
    (0x0F35, 0x0F35),
    (0x0F37, 0x0F37),
    (0x0F39, 0x0F39),
    (0x0F71, 0x0F7E),
    (0x0F80, 0x0F84),
    (0x0F86, 0x0F87),
    (0x0F8D, 0x0FBC),
    (0x0FC6, 0x0FC6),
    (0x102D, 0x1030),
    (0x1032, 0x1037),
    (0x1039, 0x103A),
    (0x103D, 0x103E),
    (0x1058, 0x1059),
    (0x105E, 0x1060),
    (0x1071, 0x1074),
    (0x1082, 0x1082),
    (0x1085, 0x1086),
    (0x108D, 0x108D),
    (0x109D, 0x109D),
    (0x135D, 0x135F),
    (0x1712, 0x1714),
    (0x1732, 0x1733),
    (0x1752, 0x1753),
    (0x1772, 0x1773),
    (0x17B4, 0x17B5),
    (0x17B7, 0x17BD),
    (0x17C6, 0x17C6),
    (0x17C9, 0x17D3),
    (0x17DD, 0x17DD),
    (0x180B, 0x180F),
    (0x1885, 0x1886),
    (0x18A9, 0x18A9),
    (0x1920, 0x1922),
    (0x1927, 0x1928),
    (0x1932, 0x1932),
    (0x1939, 0x193B),
    (0x1A17, 0x1A18),
    (0x1A1B, 0x1A1B),
    (0x1A56, 0x1A56),
    (0x1A58, 0x1A60),
    (0x1A62, 0x1A62),
    (0x1A65, 0x1A6C),
    (0x1A73, 0x1A7F),
    (0x1AB0, 0x1B03),
    (0x1B34, 0x1B34),
    (0x1B36, 0x1B3A),
    (0x1B3C, 0x1B3C),
    (0x1B42, 0x1B42),
    (0x1B6B, 0x1B73),
    (0x1B80, 0x1B81),
    (0x1BA2, 0x1BA5),
    (0x1BA8, 0x1BA9),
    (0x1BAB, 0x1BAD),
    (0x1BE6, 0x1BE6),
    (0x1BE8, 0x1BE9),
    (0x1BED, 0x1BED),
    (0x1BEF, 0x1BF1),
    (0x1C2C, 0x1C33),
    (0x1C36, 0x1C37),
    (0x1CD0, 0x1CD2),
    (0x1CD4, 0x1CE0),
    (0x1CE2, 0x1CE8),
    (0x1CED, 0x1CED),
    (0x1CF4, 0x1CF4),
    (0x1CF8, 0x1CF9),
    (0x1DC0, 0x1DFF),
    (0x200B, 0x200F),
    (0x202A, 0x202E),
    (0x2060, 0x206F),
    (0x20D0, 0x20F0),
    (0x2CEF, 0x2CF1),
    (0x2D7F, 0x2D7F),
    (0x2DE0, 0x2DFF),
    (0x302A, 0x302D),
    (0x3099, 0x309A),
    (0xA66F, 0xA672),
    (0xA674, 0xA67D),
    (0xA69E, 0xA69F),
    (0xA6F0, 0xA6F1),
    (0xA802, 0xA802),
    (0xA806, 0xA806),
    (0xA80B, 0xA80B),
    (0xA825, 0xA826),
    (0xA82C, 0xA82C),
    (0xA8C4, 0xA8C5),
    (0xA8E0, 0xA8F1),
    (0xA8FF, 0xA8FF),
    (0xA926, 0xA92D),
    (0xA947, 0xA951),
    (0xA980, 0xA982),
    (0xA9B3, 0xA9B3),
    (0xA9B6, 0xA9B9),
    (0xA9BC, 0xA9BD),
    (0xA9E5, 0xA9E5),
    (0xAA29, 0xAA2E),
    (0xAA31, 0xAA32),
    (0xAA35, 0xAA36),
    (0xAA43, 0xAA43),
    (0xAA4C, 0xAA4C),
    (0xAA7C, 0xAA7C),
    (0xAAB0, 0xAAB0),
    (0xAAB2, 0xAAB4),
    (0xAAB7, 0xAAB8),
    (0xAABE, 0xAABF),
    (0xAAC1, 0xAAC1),
    (0xAAEC, 0xAAED),
    (0xAAF6, 0xAAF6),
    (0xABE5, 0xABE5),
    (0xABE8, 0xABE8),
    (0xABED, 0xABED),
    (0xFB1E, 0xFB1E),
    (0xFE00, 0xFE0F),
    (0xFE20, 0xFE2F),
    (0xFEFF, 0xFEFF),
    (0xFFF9, 0xFFFB),
    (0x101FD, 0x101FD),
    (0x102E0, 0x102E0),
    (0x10376, 0x1037A),
    (0x10A01, 0x10A0F),
    (0x10A38, 0x10A3F),
    (0x10AE5, 0x10AE6),
    (0x10D24, 0x10D27),
    (0x10D69, 0x10D6D),
    (0x10EAB, 0x10EAC),
    (0x10EFA, 0x10EFF),
    (0x10F46, 0x10F50),
    (0x10F82, 0x10F85),
    (0x11001, 0x11001),
    (0x11038, 0x11046),
    (0x11070, 0x11070),
    (0x11073, 0x11074),
    (0x1107F, 0x11081),
    (0x110B3, 0x110B6),
    (0x110B9, 0x110BA),
    (0x110BD, 0x110BD),
    (0x110C2, 0x110CD),
    (0x11100, 0x11102),
    (0x11127, 0x1112B),
    (0x1112D, 0x11134),
    (0x11173, 0x11173),
    (0x11180, 0x11181),
    (0x111B6, 0x111BE),
    (0x111C9, 0x111CC),
    (0x111CF, 0x111CF),
    (0x1122F, 0x11231),
    (0x11234, 0x11234),
    (0x11236, 0x11237),
    (0x1123E, 0x1123E),
    (0x11241, 0x11241),
    (0x112DF, 0x112DF),
    (0x112E3, 0x112EA),
    (0x11300, 0x11301),
    (0x1133B, 0x1133C),
    (0x11340, 0x11340),
    (0x11366, 0x11374),
    (0x113BB, 0x113C0),
    (0x113CE, 0x113CE),
    (0x113D0, 0x113D0),
    (0x113D2, 0x113D2),
    (0x113E1, 0x113E2),
    (0x11438, 0x1143F),
    (0x11442, 0x11444),
    (0x11446, 0x11446),
    (0x1145E, 0x1145E),
    (0x114B3, 0x114B8),
    (0x114BA, 0x114BA),
    (0x114BF, 0x114C0),
    (0x114C2, 0x114C3),
    (0x115B2, 0x115B5),
    (0x115BC, 0x115BD),
    (0x115BF, 0x115C0),
    (0x115DC, 0x115DD),
    (0x11633, 0x1163A),
    (0x1163D, 0x1163D),
    (0x1163F, 0x11640),
    (0x116AB, 0x116AB),
    (0x116AD, 0x116AD),
    (0x116B0, 0x116B5),
    (0x116B7, 0x116B7),
    (0x1171D, 0x1171D),
    (0x1171F, 0x1171F),
    (0x11722, 0x11725),
    (0x11727, 0x1172B),
    (0x1182F, 0x11837),
    (0x11839, 0x1183A),
    (0x1193B, 0x1193C),
    (0x1193E, 0x1193E),
    (0x11943, 0x11943),
    (0x119D4, 0x119DB),
    (0x119E0, 0x119E0),
    (0x11A01, 0x11A0A),
    (0x11A33, 0x11A38),
    (0x11A3B, 0x11A3E),
    (0x11A47, 0x11A47),
    (0x11A51, 0x11A56),
    (0x11A59, 0x11A5B),
    (0x11A8A, 0x11A96),
    (0x11A98, 0x11A99),
    (0x11B60, 0x11B60),
    (0x11B62, 0x11B64),
    (0x11B66, 0x11B66),
    (0x11C30, 0x11C3D),
    (0x11C3F, 0x11C3F),
    (0x11C92, 0x11CA7),
    (0x11CAA, 0x11CB0),
    (0x11CB2, 0x11CB3),
    (0x11CB5, 0x11CB6),
    (0x11D31, 0x11D45),
    (0x11D47, 0x11D47),
    (0x11D90, 0x11D91),
    (0x11D95, 0x11D95),
    (0x11D97, 0x11D97),
    (0x11EF3, 0x11EF4),
    (0x11F00, 0x11F01),
    (0x11F36, 0x11F3A),
    (0x11F40, 0x11F40),
    (0x11F42, 0x11F42),
    (0x11F5A, 0x11F5A),
    (0x13430, 0x13440),
    (0x13447, 0x13455),
    (0x1611E, 0x16129),
    (0x1612D, 0x1612F),
    (0x16AF0, 0x16AF4),
    (0x16B30, 0x16B36),
    (0x16F4F, 0x16F4F),
    (0x16F8F, 0x16F92),
    (0x16FE4, 0x16FE4),
    (0x1BC9D, 0x1BC9E),
    (0x1BCA0, 0x1BCA3),
    (0x1CF00, 0x1CF46),
    (0x1D167, 0x1D169),
    (0x1D173, 0x1D182),
    (0x1D185, 0x1D18B),
    (0x1D1AA, 0x1D1AD),
    (0x1D242, 0x1D244),
    (0x1DA00, 0x1DA36),
    (0x1DA3B, 0x1DA6C),
    (0x1DA75, 0x1DA75),
    (0x1DA84, 0x1DA84),
    (0x1DA9B, 0x1DAAF),
    (0x1E000, 0x1E02A),
    (0x1E08F, 0x1E08F),
    (0x1E130, 0x1E136),
    (0x1E2AE, 0x1E2AE),
    (0x1E2EC, 0x1E2EF),
    (0x1E4EC, 0x1E4EF),
    (0x1E5EE, 0x1E5EF),
    (0x1E6E3, 0x1E6E3),
    (0x1E6E6, 0x1E6E6),
    (0x1E6EE, 0x1E6EF),
    (0x1E6F5, 0x1E6F5),
    (0x1E8D0, 0x1E8D6),
    (0x1E944, 0x1E94A),
    (0xE0001, 0xE01EF),
];

#[cfg(test)]
mod tests {
    #[test]
    fn tokens() {
        let t = super::parse(b"345 qwe@efd.r ' http://www.com/ wow", Default::default());
        let ty: Vec<i32> = t.iter().map(|x| x.0).collect();
        assert_eq!(ty, vec![22, 12, 1, 12, 19, 12, 14, 6, 12, 1]);
    }
}
