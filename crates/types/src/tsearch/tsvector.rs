//! The `tsvector` type: I/O (tsvector.c, tsvector_parser.c) and the
//! operations of tsvector_op.c that don't evaluate queries.

use errors::{error, sqlstate};

use super::*;
use crate::array::{Array, Elem};
use crate::{Datum, Result, getbytes};

/// A tsvector datum's bytes (no varlena header).
#[derive(Clone, Copy)]
pub struct TsVectorRef<'a> {
    b: &'a [u8],
}

/// A lexeme's position list in the datum: `npos` little-endian `u16`s.
#[derive(Clone, Copy)]
pub struct Positions<'a>(&'a [u8]);

impl<'a> Positions<'a> {
    pub fn len(&self) -> usize {
        self.0.len() / 2
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn get(&self, j: usize) -> u16 {
        u16::from_le_bytes([self.0[2 * j], self.0[2 * j + 1]])
    }
    pub fn iter(&self) -> impl Iterator<Item = u16> + 'a {
        let b = self.0;
        (0..b.len() / 2).map(move |j| u16::from_le_bytes([b[2 * j], b[2 * j + 1]]))
    }
    pub fn to_vec(&self) -> Vec<u16> {
        self.iter().collect()
    }
}

/// `WordEntry`: haspos:1, len:11, pos:20 (LSB first).
#[derive(Clone, Copy, Debug)]
pub struct WordEntry {
    pub haspos: bool,
    pub len: usize,
    pub pos: usize,
}

impl WordEntry {
    fn from_word(w: u32) -> WordEntry {
        WordEntry {
            haspos: w & 1 != 0,
            len: ((w >> 1) & 0x7ff) as usize,
            pos: (w >> 12) as usize,
        }
    }
    fn word(&self) -> u32 {
        self.haspos as u32 | ((self.len as u32) << 1) | ((self.pos as u32) << 12)
    }
}

fn shortalign(x: usize) -> usize {
    (x + 1) & !1
}

impl<'a> TsVectorRef<'a> {
    pub fn new(b: &'a [u8]) -> TsVectorRef<'a> {
        TsVectorRef { b }
    }
    pub fn bytes(&self) -> &'a [u8] {
        self.b
    }
    /// Number of lexemes.
    pub fn size(&self) -> usize {
        i32::from_le_bytes(self.b[0..4].try_into().unwrap()) as usize
    }
    fn strptr(&self) -> usize {
        4 + 4 * self.size()
    }
    pub fn entry(&self, i: usize) -> WordEntry {
        let o = 4 + 4 * i;
        WordEntry::from_word(u32::from_le_bytes(self.b[o..o + 4].try_into().unwrap()))
    }
    /// The lexeme string area (`STRPTR`).
    pub fn data(&self) -> &'a [u8] {
        &self.b[self.strptr().min(self.b.len())..]
    }
    pub fn lexeme(&self, i: usize) -> &'a [u8] {
        let e = self.entry(i);
        let s = self.strptr() + e.pos;
        &self.b[s..s + e.len]
    }
    /// Offset of the position vector of entry `e` within the datum.
    fn posvec(&self, e: &WordEntry) -> usize {
        self.strptr() + shortalign(e.pos + e.len)
    }
    /// `POSDATALEN`.
    pub fn npos(&self, i: usize) -> usize {
        let e = self.entry(i);
        if !e.haspos {
            return 0;
        }
        let o = self.posvec(&e);
        u16::from_le_bytes([self.b[o], self.b[o + 1]]) as usize
    }
    /// `POSDATAPTR`, `POSDATALEN` long (empty without positions).
    pub fn positions(&self, i: usize) -> Positions<'a> {
        let e = self.entry(i);
        if !e.haspos {
            return Positions(&[]);
        }
        let o = self.posvec(&e);
        let n = u16::from_le_bytes([self.b[o], self.b[o + 1]]) as usize;
        Positions(&self.b[o + 2..o + 2 + 2 * n])
    }
    /// The raw position vector (npos + positions) of an entry with positions.
    fn posvec_bytes(&self, i: usize) -> &'a [u8] {
        let e = self.entry(i);
        let o = self.posvec(&e);
        let n = u16::from_le_bytes([self.b[o], self.b[o + 1]]) as usize;
        &self.b[o..o + 2 + 2 * n]
    }
    pub fn lexemes(&self) -> Vec<Lexeme> {
        (0..self.size())
            .map(|i| Lexeme {
                word: self.lexeme(i).to_vec(),
                haspos: self.entry(i).haspos,
                pos: self.positions(i).to_vec(),
            })
            .collect()
    }
    /// `tsvector_bsearch`.
    pub fn bsearch(&self, lexeme: &[u8]) -> Option<usize> {
        let (mut lo, mut hi) = (0, self.size());
        while lo < hi {
            let mid = (lo + hi) / 2;
            let c = ts_compare_string(lexeme, self.lexeme(mid), false);
            if c < 0 {
                hi = mid;
            } else if c > 0 {
                lo = mid + 1;
            } else {
                return Some(mid);
            }
        }
        None
    }
}

/// One lexeme of a tsvector being built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lexeme {
    pub word: Vec<u8>,
    pub haspos: bool,
    /// `WordEntryPos` values (weight in the top two bits).
    pub pos: Vec<u16>,
}

/// Lays out lexemes (already sorted and unique) in stock's format:
/// strings in order, each position vector short-aligned after its string.
/// Checks the total against `MAXSTRPOS` like the callers in stock.
pub fn build(lexemes: &[Lexeme]) -> Result<Vec<u8>> {
    let n = lexemes.len();
    let mut data: Vec<u8> = Vec::new();
    let mut entries = Vec::with_capacity(n);
    for l in lexemes {
        let pos = data.len();
        data.extend_from_slice(&l.word);
        if l.haspos {
            if data.len() % 2 == 1 {
                data.push(0);
            }
            data.extend_from_slice(&(l.pos.len() as u16).to_le_bytes());
            for p in &l.pos {
                data.extend_from_slice(&p.to_le_bytes());
            }
        }
        entries.push(WordEntry {
            haspos: l.haspos,
            len: l.word.len(),
            pos,
        });
    }
    if data.len() > MAXSTRPOS {
        return Err(too_long(data.len()));
    }
    let mut out = Vec::with_capacity(4 + 4 * n + data.len());
    out.extend_from_slice(&(n as i32).to_le_bytes());
    for e in &entries {
        out.extend_from_slice(&e.word().to_le_bytes());
    }
    out.extend_from_slice(&data);
    Ok(out)
}

/// A tsvector with its lexemes passed through `f` (UTF8 to or from the
/// database encoding, P1-350), in the new bytes' order.
pub fn transcode(v: &[u8], f: &dyn Fn(&[u8]) -> Result<Vec<u8>>) -> Result<Vec<u8>> {
    let mut lx = TsVectorRef::new(v).lexemes();
    for l in &mut lx {
        l.word = f(&l.word)?;
    }
    lx.sort_by(|a, b| ts_compare_string(&a.word, &b.word, false).cmp(&0));
    build(&lx)
}

fn too_long(n: usize) -> errors::PgError {
    error!(
        sqlstate::PROGRAM_LIMIT_EXCEEDED,
        "string is too long for tsvector (%zu bytes, max %zu bytes)", n, MAXSTRPOS
    )
}

// ---------- the tsvector token parser (tsvector_parser.c) ----------

/// Flags of `init_tsvector_parser`.
#[derive(Clone, Copy, Default)]
pub(crate) struct ParseFlags {
    /// `P_TSV_OPR_IS_DELIM`: `! | & ( )` end a word.
    pub oprisdelim: bool,
    /// `P_TSV_IS_TSQUERY`: say "tsquery" in errors.
    pub is_tsquery: bool,
    /// `P_TSV_IS_WEB`.
    pub is_web: bool,
}

/// `ISOPERATOR`.
pub(crate) fn is_operator(c: u8) -> bool {
    matches!(c, b'!' | b'&' | b'|' | b'(' | b')' | b'<')
}

/// A token from `gettoken_tsvector`.
pub(crate) struct Token {
    pub word: Vec<u8>,
    pub pos: Vec<u16>,
}

fn syntax_error(buf: &[u8], fl: ParseFlags) -> errors::PgError {
    if fl.is_tsquery {
        error!(
            sqlstate::SYNTAX_ERROR,
            "syntax error in tsquery: \"%s\"",
            lossy(buf)
        )
    } else {
        error!(
            sqlstate::SYNTAX_ERROR,
            "syntax error in tsvector: \"%s\"",
            lossy(buf)
        )
    }
}

/// C `atoi` (strtol saturating, then truncated to int).
fn atoi(s: &[u8]) -> i32 {
    let mut v: i64 = 0;
    let mut sat = false;
    for &c in s.iter().take_while(|c| c.is_ascii_digit()) {
        if !sat {
            match v
                .checked_mul(10)
                .and_then(|x| x.checked_add((c - b'0') as i64))
            {
                Some(x) => v = x,
                None => {
                    v = i64::MAX;
                    sat = true;
                }
            }
        }
    }
    v as i32
}

/// `gettoken_tsvector`: the next token of `buf` starting at `*p`; `None` at
/// end of input. `bufstart` is the whole string for error messages.
pub(crate) fn gettoken_tsvector(
    buf: &[u8],
    p: &mut usize,
    bufstart: &[u8],
    fl: ParseFlags,
) -> Result<Option<Token>> {
    const WAITWORD: u8 = 1;
    const WAITENDWORD: u8 = 2;
    const WAITNEXTCHAR: u8 = 3;
    const WAITENDCMPLX: u8 = 4;
    const WAITPOSINFO: u8 = 5;
    const INPOSINFO: u8 = 6;
    const WAITPOSDELIM: u8 = 7;
    const WAITCHARCMPLX: u8 = 8;
    let mut oldstate = 0;
    let mut state = WAITWORD;
    let mut word: Vec<u8> = Vec::new();
    let mut pos: Vec<u16> = Vec::new();
    let at = |p: usize| -> u8 { buf.get(p).copied().unwrap_or(0) };
    let copychar = |word: &mut Vec<u8>, p: usize| {
        let l = mblen_at(buf, p).max(1);
        word.extend_from_slice(&buf[p..(p + l).min(buf.len())]);
    };
    let ret = |word: Vec<u8>, pos: Vec<u16>| Ok(Some(Token { word, pos }));
    loop {
        let c = at(*p);
        match state {
            WAITWORD => {
                if c == 0 {
                    return Ok(None);
                } else if !fl.is_web && c == b'\'' {
                    state = WAITENDCMPLX;
                } else if !fl.is_web && c == b'\\' {
                    state = WAITNEXTCHAR;
                    oldstate = WAITENDWORD;
                } else if (fl.oprisdelim && is_operator(c)) || (fl.is_web && c == b'"') {
                    return Err(syntax_error(bufstart, fl));
                } else if !crate::is_space(c) {
                    copychar(&mut word, *p);
                    state = WAITENDWORD;
                }
            }
            WAITNEXTCHAR => {
                if c == 0 {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "there is no escaped character: \"%s\"",
                        lossy(bufstart)
                    ));
                }
                copychar(&mut word, *p);
                state = oldstate;
            }
            WAITENDWORD => {
                if !fl.is_web && c == b'\\' {
                    state = WAITNEXTCHAR;
                    oldstate = WAITENDWORD;
                } else if crate::is_space(c)
                    || c == 0
                    || (fl.oprisdelim && is_operator(c))
                    || (fl.is_web && c == b'"')
                {
                    if word.is_empty() {
                        return Err(syntax_error(bufstart, fl));
                    }
                    return ret(word, pos);
                } else if c == b':' {
                    if word.is_empty() {
                        return Err(syntax_error(bufstart, fl));
                    }
                    if fl.oprisdelim {
                        return ret(word, pos);
                    }
                    state = INPOSINFO;
                } else {
                    copychar(&mut word, *p);
                }
            }
            WAITENDCMPLX => {
                if !fl.is_web && c == b'\'' {
                    state = WAITCHARCMPLX;
                } else if !fl.is_web && c == b'\\' {
                    state = WAITNEXTCHAR;
                    oldstate = WAITENDCMPLX;
                } else if c == 0 {
                    return Err(syntax_error(bufstart, fl));
                } else {
                    copychar(&mut word, *p);
                }
            }
            WAITCHARCMPLX => {
                if !fl.is_web && c == b'\'' {
                    copychar(&mut word, *p);
                    state = WAITENDCMPLX;
                } else {
                    if word.is_empty() {
                        return Err(syntax_error(bufstart, fl));
                    }
                    if fl.oprisdelim {
                        return ret(word, pos);
                    }
                    state = WAITPOSINFO;
                    continue; // recheck current character
                }
            }
            WAITPOSINFO => {
                if c == b':' {
                    state = INPOSINFO;
                } else {
                    return ret(word, pos);
                }
            }
            INPOSINFO => {
                if c.is_ascii_digit() {
                    let v = limitpos(atoi(&buf[*p..]));
                    let mut w = 0u16;
                    wep_setpos(&mut w, v as u16);
                    if wep_getpos(w) == 0 {
                        return Err(error!(
                            sqlstate::SYNTAX_ERROR,
                            "wrong position info in tsvector: \"%s\"",
                            lossy(bufstart)
                        ));
                    }
                    wep_setweight(&mut w, 0);
                    pos.push(w);
                    state = WAITPOSDELIM;
                } else {
                    return Err(syntax_error(bufstart, fl));
                }
            }
            WAITPOSDELIM => {
                let last = pos.last_mut().unwrap();
                let wt = match c {
                    b',' => {
                        state = INPOSINFO;
                        None
                    }
                    b'a' | b'A' | b'*' => Some(3),
                    b'b' | b'B' => Some(2),
                    b'c' | b'C' => Some(1),
                    b'd' | b'D' => Some(0),
                    _ if crate::is_space(c) || c == 0 => return ret(word, pos),
                    _ if !c.is_ascii_digit() => return Err(syntax_error(bufstart, fl)),
                    _ => None,
                };
                if let Some(wt) = wt {
                    if wep_getweight(*last) != 0 {
                        return Err(syntax_error(bufstart, fl));
                    }
                    wep_setweight(last, wt);
                }
            }
            _ => unreachable!(),
        }
        // get next char
        *p += mblen_at(buf, *p).max(1);
    }
}

// ---------- I/O ----------

/// `uniquePos`: sort by position, merge duplicates keeping the highest
/// weight, cap at `MAXNUMPOS - 1`... entries (stock's limits).
fn unique_pos(a: &mut Vec<u16>) {
    if a.len() <= 1 {
        return;
    }
    pg_qsort(a, &mut |x, y| {
        (wep_getpos(*x) as i32).cmp(&(wep_getpos(*y) as i32)) as i32
    });
    let mut res = 0;
    let mut ptr = 1;
    while ptr < a.len() {
        if wep_getpos(a[ptr]) != wep_getpos(a[res]) {
            res += 1;
            a[res] = a[ptr];
            if res >= MAXNUMPOS - 1 || wep_getpos(a[res]) as i32 == MAXENTRYPOS - 1 {
                break;
            }
        } else if wep_getweight(a[ptr]) > wep_getweight(a[res]) {
            let w = wep_getweight(a[ptr]);
            wep_setweight(&mut a[res], w);
        }
        ptr += 1;
    }
    a.truncate(res + 1);
}

/// `uniqueentry`: sort lexemes, merge duplicates (positions too).
fn unique_entries(mut a: Vec<Lexeme>) -> Vec<Lexeme> {
    if a.len() > 1 {
        pg_qsort(&mut a, &mut |x, y| {
            ts_compare_string(&x.word, &y.word, false)
        });
    }
    let mut out: Vec<Lexeme> = Vec::with_capacity(a.len());
    for l in a {
        match out.last_mut() {
            Some(r) if r.word == l.word => {
                if l.haspos {
                    if r.haspos {
                        r.pos.extend_from_slice(&l.pos);
                    } else {
                        r.haspos = true;
                        r.pos = l.pos;
                    }
                }
            }
            _ => out.push(l),
        }
    }
    for r in out.iter_mut() {
        if r.haspos {
            unique_pos(&mut r.pos);
        }
    }
    out
}

/// `tsvectorin`.
pub fn tsvectorin(s: &str) -> Result<Vec<u8>> {
    let buf = s.as_bytes();
    let mut p = 0;
    let mut arr = Vec::new();
    let mut cur = 0usize;
    while let Some(t) = gettoken_tsvector(buf, &mut p, buf, ParseFlags::default())? {
        if t.word.len() > MAXSTRLEN {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "word is too long (%d bytes, max %d bytes)",
                t.word.len(),
                MAXSTRLEN
            ));
        }
        if cur > MAXSTRPOS {
            return Err(too_long(cur));
        }
        cur += t.word.len();
        arr.push(Lexeme {
            haspos: !t.pos.is_empty(),
            word: t.word,
            pos: t.pos,
        });
    }
    let arr = unique_entries(arr);
    build(&arr)
}

/// `tsvectorout`.
pub fn tsvectorout(v: &[u8]) -> String {
    let v = TsVectorRef::new(v);
    let mut out = Vec::new();
    for i in 0..v.size() {
        if i != 0 {
            out.push(b' ');
        }
        out.push(b'\'');
        for &c in v.lexeme(i) {
            if c == b'\'' || c == b'\\' {
                out.push(c);
            }
            out.push(c);
        }
        out.push(b'\'');
        let ps = v.positions(i);
        if !ps.is_empty() {
            out.push(b':');
            for (j, w) in ps.iter().enumerate() {
                out.extend_from_slice(wep_getpos(w).to_string().as_bytes());
                match wep_getweight(w) {
                    3 => out.push(b'A'),
                    2 => out.push(b'B'),
                    1 => out.push(b'C'),
                    _ => {}
                }
                if j + 1 < ps.len() {
                    out.push(b',');
                }
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `tsvectorsend`.
pub fn tsvectorsend(v: &[u8]) -> Vec<u8> {
    let v = TsVectorRef::new(v);
    let mut out = Vec::new();
    out.extend_from_slice(&(v.size() as u32).to_be_bytes());
    for i in 0..v.size() {
        out.extend_from_slice(v.lexeme(i));
        out.push(0);
        let ps = v.positions(i);
        out.extend_from_slice(&(ps.len() as u16).to_be_bytes());
        for w in ps.iter() {
            out.extend_from_slice(&w.to_be_bytes());
        }
    }
    out
}

fn internal(msg: &'static str) -> errors::PgError {
    errors::PgError::new(
        errors::Severity::Error,
        sqlstate::INTERNAL_ERROR,
        msg,
        vec![],
    )
}

/// `pq_getmsgstring`: a NUL-terminated string.
fn getmsgstring<'a>(buf: &mut &'a [u8]) -> Result<&'a [u8]> {
    let Some(z) = buf.iter().position(|&c| c == 0) else {
        return Err(error!(
            sqlstate::PROTOCOL_VIOLATION,
            "invalid string in message"
        ));
    };
    let s = &buf[..z];
    *buf = &buf[z + 1..];
    Ok(s)
}

/// `tsvectorrecv`. Keeps stock's layout: lexemes stay in arrival order in
/// the data area even when the entries need sorting.
pub fn tsvectorrecv(buf: &mut &[u8]) -> Result<Vec<u8>> {
    let nentries = i32::from_be_bytes(getbytes(buf, 4)?.try_into().unwrap());
    if nentries < 0 || nentries as usize > MAXSTRPOS {
        return Err(internal("invalid size of tsvector"));
    }
    let n = nentries as usize;
    let mut entries: Vec<WordEntry> = Vec::with_capacity(n.min(1024));
    let mut data: Vec<u8> = Vec::new();
    let mut need_sort = false;
    for i in 0..n {
        let lexeme = getmsgstring(buf)?;
        let lexeme = crate::getmsgtext(&mut &lexeme[..])?.as_bytes();
        let npos = u16::from_be_bytes(getbytes(buf, 2)?.try_into().unwrap()) as usize;
        if lexeme.is_empty() {
            return Err(internal("invalid tsvector: empty lexeme"));
        }
        if lexeme.len() > MAXSTRLEN {
            return Err(internal("invalid tsvector: lexeme too long"));
        }
        if data.len() > MAXSTRPOS {
            return Err(internal(
                "invalid tsvector: maximum total lexeme length exceeded",
            ));
        }
        if npos > MAXNUMPOS {
            return Err(internal("unexpected number of tsvector positions"));
        }
        let e = WordEntry {
            haspos: npos > 0,
            len: lexeme.len(),
            pos: data.len(),
        };
        data.extend_from_slice(lexeme);
        if i > 0 {
            let prev = entries[i - 1];
            if ts_compare_string(lexeme, &data[prev.pos..prev.pos + prev.len], false) <= 0 {
                need_sort = true;
            }
        }
        entries.push(e);
        if npos > 0 {
            if data.len() % 2 == 1 {
                data.push(0);
            }
            data.extend_from_slice(&(npos as u16).to_le_bytes());
            let mut last = None;
            for _ in 0..npos {
                let w = u16::from_be_bytes(getbytes(buf, 2)?.try_into().unwrap());
                if let Some(l) = last
                    && wep_getpos(w) <= wep_getpos(l)
                {
                    return Err(internal("position information is misordered"));
                }
                last = Some(w);
                data.extend_from_slice(&w.to_le_bytes());
            }
        }
    }
    if data.len() > MAXSTRPOS {
        return Err(internal(
            "invalid tsvector: maximum total lexeme length exceeded",
        ));
    }
    if need_sort {
        pg_qsort(&mut entries, &mut |a, b| {
            ts_compare_string(
                &data[a.pos..a.pos + a.len],
                &data[b.pos..b.pos + b.len],
                false,
            )
        });
    }
    let mut out = Vec::with_capacity(4 + 4 * n + data.len());
    out.extend_from_slice(&nentries.to_le_bytes());
    for e in &entries {
        out.extend_from_slice(&e.word().to_le_bytes());
    }
    out.extend_from_slice(&data);
    Ok(out)
}

// ---------- operations (tsvector_op.c) ----------

/// `silly_cmp_tsvector`: datum size, then count, then entry by entry.
pub fn tsvector_cmp(a: &[u8], b: &[u8]) -> i32 {
    if a.len() != b.len() {
        return if a.len() < b.len() { -1 } else { 1 };
    }
    let (a, b) = (TsVectorRef::new(a), TsVectorRef::new(b));
    if a.size() != b.size() {
        return if a.size() < b.size() { -1 } else { 1 };
    }
    for i in 0..a.size() {
        let (ea, eb) = (a.entry(i), b.entry(i));
        if ea.haspos != eb.haspos {
            return if ea.haspos { -1 } else { 1 };
        }
        let r = ts_compare_string(a.lexeme(i), b.lexeme(i), false);
        if r != 0 {
            return r;
        }
        if ea.haspos {
            let (pa, pb) = (a.positions(i), b.positions(i));
            if pa.len() != pb.len() {
                return if pa.len() > pb.len() { -1 } else { 1 };
            }
            for j in 0..pa.len() {
                let (x, y) = (pa.get(j), pb.get(j));
                if wep_getpos(x) != wep_getpos(y) {
                    return if wep_getpos(x) > wep_getpos(y) { -1 } else { 1 };
                }
                if wep_getweight(x) != wep_getweight(y) {
                    return if wep_getweight(x) > wep_getweight(y) {
                        -1
                    } else {
                        1
                    };
                }
            }
        }
    }
    0
}

/// `tsvector_strip`.
pub fn strip(v: &[u8]) -> Result<Vec<u8>> {
    let v = TsVectorRef::new(v);
    let l: Vec<Lexeme> = (0..v.size())
        .map(|i| Lexeme {
            word: v.lexeme(i).to_vec(),
            haspos: false,
            pos: vec![],
        })
        .collect();
    build(&l)
}

/// `tsvector_length`.
pub fn length(v: &[u8]) -> i32 {
    TsVectorRef::new(v).size() as i32
}

/// `parse_weight`.
pub fn parse_weight(cw: u8) -> Result<u16> {
    Ok(match cw {
        b'A' | b'a' => 3,
        b'B' | b'b' => 2,
        b'C' | b'c' => 1,
        b'D' | b'd' => 0,
        _ if (b' '..0x7f).contains(&cw) => {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "unrecognized weight: \"%c\"",
                (cw as char).to_string()
            ));
        }
        _ => {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "unrecognized weight: \"\\%03o\"",
                format!("{cw:03o}")
            ));
        }
    })
}

/// Sets the weight of every position of entry `i`, in place.
fn set_weight_at(out: &mut [u8], i: usize, w: u16) {
    let v = TsVectorRef::new(out);
    let e = v.entry(i);
    if !e.haspos {
        return;
    }
    let o = v.posvec(&e);
    let n = u16::from_le_bytes([out[o], out[o + 1]]) as usize;
    for j in 0..n {
        let k = o + 2 + 2 * j;
        let mut p = u16::from_le_bytes([out[k], out[k + 1]]);
        wep_setweight(&mut p, w);
        out[k..k + 2].copy_from_slice(&p.to_le_bytes());
    }
}

/// `tsvector_setweight`.
pub fn setweight(v: &[u8], cw: u8) -> Result<Vec<u8>> {
    let w = parse_weight(cw)?;
    let mut out = v.to_vec();
    for i in 0..TsVectorRef::new(v).size() {
        set_weight_at(&mut out, i, w);
    }
    Ok(out)
}

/// The elements of a text[] argument (NULLs as `None`).
pub(crate) fn text_array(d: &[u8]) -> Result<Vec<Option<Vec<u8>>>> {
    let a = Array::decode(d, &crate::json::registry::TEXT_ELEM)?;
    Ok(a.items
        .into_iter()
        .map(|x| x.map(|d| d.as_bytes().to_vec()))
        .collect())
}

/// `tsvector_setweight_by_filter`.
pub fn setweight_by_filter(v: &[u8], cw: u8, lexemes: &[u8]) -> Result<Vec<u8>> {
    let w = parse_weight(cw)?;
    let mut out = v.to_vec();
    let tv = TsVectorRef::new(v);
    for l in text_array(lexemes)?.into_iter().flatten() {
        if let Some(i) = tv.bsearch(&l) {
            set_weight_at(&mut out, i, w);
        }
    }
    Ok(out)
}

/// `tsvector_delete_by_indices`.
fn delete_by_indices(v: &[u8], mut idx: Vec<usize>) -> Result<Vec<u8>> {
    if idx.len() > 1 {
        pg_qsort(&mut idx, &mut |a, b| a.cmp(b) as i32);
        idx.dedup();
    }
    let tv = TsVectorRef::new(v);
    let mut data = Vec::new();
    let mut entries = Vec::new();
    let mut k = 0;
    for i in 0..tv.size() {
        if k < idx.len() && i == idx[k] {
            k += 1;
            continue;
        }
        let e = tv.entry(i);
        let pos = data.len();
        data.extend_from_slice(tv.lexeme(i));
        if e.haspos {
            if data.len() % 2 == 1 {
                data.push(0);
            }
            data.extend_from_slice(tv.posvec_bytes(i));
        }
        entries.push(WordEntry {
            haspos: e.haspos,
            len: e.len,
            pos,
        });
    }
    if data.len() > MAXSTRPOS {
        return Err(too_long(data.len()));
    }
    let mut out = Vec::new();
    out.extend_from_slice(&(entries.len() as i32).to_le_bytes());
    for e in &entries {
        out.extend_from_slice(&e.word().to_le_bytes());
    }
    out.extend_from_slice(&data);
    Ok(out)
}

/// `tsvector_delete_str`.
pub fn delete_str(v: &[u8], lexeme: &[u8]) -> Result<Vec<u8>> {
    match TsVectorRef::new(v).bsearch(lexeme) {
        None => Ok(v.to_vec()),
        Some(i) => delete_by_indices(v, vec![i]),
    }
}

/// `tsvector_delete_arr`.
pub fn delete_arr(v: &[u8], lexemes: &[u8]) -> Result<Vec<u8>> {
    let tv = TsVectorRef::new(v);
    let idx = text_array(lexemes)?
        .into_iter()
        .flatten()
        .filter_map(|l| tv.bsearch(&l))
        .collect();
    delete_by_indices(v, idx)
}

/// One row of `unnest(tsvector)`: lexeme, positions, weights.
pub type UnnestRow = (Vec<u8>, Option<Vec<i16>>, Option<Vec<u8>>);

/// `tsvector_unnest` as an iterator of rows (lexeme, positions int2[],
/// weights text[] as single letters).
pub fn unnest(v: &[u8]) -> impl Iterator<Item = UnnestRow> + '_ {
    let tv = TsVectorRef::new(v);
    (0..tv.size()).map(move |i| {
        let w = tv.lexeme(i).to_vec();
        if tv.entry(i).haspos {
            let ps = tv.positions(i);
            (
                w,
                Some(ps.iter().map(|p| wep_getpos(p) as i16).collect()),
                Some(ps.iter().map(|p| b'D' - wep_getweight(p) as u8).collect()),
            )
        } else {
            (w, None, None)
        }
    })
}

/// The int2[] and text[] datums of an unnest row's positions/weights.
pub fn unnest_arrays(pos: &[i16], weights: &[u8]) -> (Datum, Datum) {
    let int2 = Elem {
        typ: crate::typoid::INT2,
        len: 2,
        byval: true,
        align: b's',
        delim: b',',
    };
    let p = Array::from_items(
        crate::typoid::INT2,
        pos.iter().map(|&x| Some(Datum::from_i16(x))).collect(),
    )
    .encode(&int2);
    let w = Array::from_items(
        crate::typoid::TEXT,
        weights
            .iter()
            .map(|&c| Some(Datum::from_bytes(vec![c])))
            .collect(),
    )
    .encode(&crate::json::registry::TEXT_ELEM);
    (p, w)
}

/// `tsvector_to_array`.
pub fn to_array(v: &[u8]) -> Datum {
    let tv = TsVectorRef::new(v);
    Array::from_items(
        crate::typoid::TEXT,
        (0..tv.size())
            .map(|i| Some(Datum::from_bytes(tv.lexeme(i).to_vec())))
            .collect(),
    )
    .encode(&crate::json::registry::TEXT_ELEM)
}

/// `array_to_tsvector`.
pub fn array_to_tsvector(a: &[u8]) -> Result<Vec<u8>> {
    let items = text_array(a)?;
    let mut words = Vec::with_capacity(items.len());
    for it in items {
        let Some(w) = it else {
            return Err(error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "lexeme array may not contain nulls"
            ));
        };
        if w.is_empty() {
            return Err(error!(
                sqlstate::ZERO_LENGTH_CHARACTER_STRING,
                "lexeme array may not contain empty strings"
            ));
        }
        if w.len() > MAXSTRLEN {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "word is too long (%d bytes, max %d bytes)",
                w.len(),
                MAXSTRLEN
            ));
        }
        words.push(w);
    }
    if words.len() > 1 {
        pg_qsort(&mut words, &mut |a, b| ts_compare_string(a, b, false));
        words.dedup();
    }
    let l: Vec<Lexeme> = words
        .into_iter()
        .map(|word| Lexeme {
            word,
            haspos: false,
            pos: vec![],
        })
        .collect();
    build(&l)
}

/// `tsvector_filter` (`ts_filter`): keep positions with the given weights
/// ("char"[]).
pub fn filter(v: &[u8], weights: &[u8]) -> Result<Vec<u8>> {
    let char_elem = Elem {
        typ: crate::typoid::CHAR,
        len: 1,
        byval: true,
        align: b'c',
        delim: b',',
    };
    let a = Array::decode(weights, &char_elem)?;
    let mut mask = 0u8;
    for it in &a.items {
        let Some(d) = it else {
            return Err(error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "weight array may not contain nulls"
            ));
        };
        mask |= 1 << parse_weight(d.as_char())?;
    }
    let tv = TsVectorRef::new(v);
    let mut out = Vec::new();
    for i in 0..tv.size() {
        if !tv.entry(i).haspos {
            continue;
        }
        let pos: Vec<u16> = tv
            .positions(i)
            .iter()
            .filter(|p| mask & (1 << wep_getweight(*p)) != 0)
            .collect();
        if pos.is_empty() {
            continue;
        }
        out.push(Lexeme {
            word: tv.lexeme(i).to_vec(),
            haspos: true,
            pos,
        });
    }
    build(&out)
}

/// `add_pos`: append src's positions offset by `maxpos` to `dest`.
fn add_pos(src: Positions, dest: &mut Vec<u16>, dest_haspos: bool, maxpos: i32) -> usize {
    if !dest_haspos {
        dest.clear();
    }
    let start = dest.len();
    for s in src.iter() {
        if dest.len() >= MAXNUMPOS
            || dest
                .last()
                .is_some_and(|&l| wep_getpos(l) as i32 == MAXENTRYPOS - 1)
        {
            break;
        }
        let mut w = 0u16;
        wep_setweight(&mut w, wep_getweight(s));
        wep_setpos(&mut w, limitpos(wep_getpos(s) as i32 + maxpos) as u16);
        dest.push(w);
    }
    dest.len() - start
}

/// `tsvector_concat` (`||`).
pub fn concat(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    let (t1, t2) = (TsVectorRef::new(a), TsVectorRef::new(b));
    let mut maxpos = 0i32;
    for i in 0..t1.size() {
        for p in t1.positions(i).iter() {
            maxpos = maxpos.max(wep_getpos(p) as i32);
        }
    }
    let mut out: Vec<Lexeme> = Vec::with_capacity(t1.size() + t2.size());
    let (mut i1, mut i2) = (0, 0);
    let from2 = |i: usize, out: &mut Vec<Lexeme>| {
        let mut l = Lexeme {
            word: t2.lexeme(i).to_vec(),
            haspos: t2.entry(i).haspos,
            pos: vec![],
        };
        if l.haspos && add_pos(t2.positions(i), &mut l.pos, false, maxpos) == 0 {
            l.haspos = false;
        }
        out.push(l);
    };
    let from1 = |i: usize| Lexeme {
        word: t1.lexeme(i).to_vec(),
        haspos: t1.entry(i).haspos,
        pos: t1.positions(i).to_vec(),
    };
    while i1 < t1.size() && i2 < t2.size() {
        let c = ts_compare_string(t1.lexeme(i1), t2.lexeme(i2), false);
        if c < 0 {
            out.push(from1(i1));
            i1 += 1;
        } else if c > 0 {
            from2(i2, &mut out);
            i2 += 1;
        } else {
            let mut l = from1(i1);
            let h2 = t2.entry(i2).haspos;
            if l.haspos {
                if h2 {
                    add_pos(t2.positions(i2), &mut l.pos, true, maxpos);
                }
            } else if h2 {
                l.haspos = add_pos(t2.positions(i2), &mut l.pos, false, maxpos) != 0;
            }
            out.push(l);
            i1 += 1;
            i2 += 1;
        }
    }
    while i1 < t1.size() {
        out.push(from1(i1));
        i1 += 1;
    }
    while i2 < t2.size() {
        from2(i2, &mut out);
        i2 += 1;
    }
    build(&out)
}

/// `ts_stat` accumulator: per lexeme, the number of documents and of
/// occurrences, reported in lexeme order (stock walks its tree in order).
#[derive(Default)]
pub struct TsStat {
    /// Weight mask from ts_stat's second argument (0 = all).
    pub weight: u8,
    map: std::collections::BTreeMap<Vec<u8>, (i32, i32)>,
}

impl TsStat {
    /// `ts_stat_sql`'s weight string.
    pub fn new(weights: Option<&[u8]>) -> TsStat {
        let mut weight = 0;
        if let Some(ws) = weights {
            let mut i = 0;
            while i < ws.len() {
                let l = mblen_at(ws, i);
                if l == 1 {
                    weight |= match ws[i] {
                        b'A' | b'a' => 1 << 3,
                        b'B' | b'b' => 1 << 2,
                        b'C' | b'c' => 1 << 1,
                        b'D' | b'd' => 1,
                        _ => 0,
                    };
                }
                i += l.max(1);
            }
        }
        TsStat {
            weight,
            map: Default::default(),
        }
    }
    /// `ts_accum` of one non-NULL tsvector.
    pub fn accum(&mut self, v: &[u8]) {
        let tv = TsVectorRef::new(v);
        for i in 0..tv.size() {
            let e = tv.entry(i);
            let n = if self.weight == 0 {
                if e.haspos { tv.npos(i) } else { 1 }
            } else if e.haspos {
                tv.positions(i)
                    .iter()
                    .filter(|p| self.weight & (1 << wep_getweight(*p)) != 0)
                    .count()
            } else {
                0
            };
            if n == 0 {
                continue;
            }
            let s = self.map.entry(tv.lexeme(i).to_vec()).or_insert((0, 0));
            s.0 += 1;
            s.1 += n as i32;
        }
    }
    /// Rows (word, ndoc, nentry).
    pub fn rows(&self) -> impl Iterator<Item = (&[u8], i32, i32)> {
        self.map.iter().map(|(k, v)| (k.as_slice(), v.0, v.1))
    }
}
