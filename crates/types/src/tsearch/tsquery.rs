//! The `tsquery` type: parser and I/O (tsquery.c), the QTNode tree
//! (tsquery_util.c), stopword cleanup (tsquery_cleanup.c), operators
//! (tsquery_op.c) and `ts_rewrite` (tsquery_rewrite.c).

use errors::{PgError, error, sqlstate};

use super::tsvector::{ParseFlags, gettoken_tsvector, is_operator};
use super::*;
use crate::{Result, getbytes};

pub const OP_NOT: i8 = 1;
pub const OP_AND: i8 = 2;
pub const OP_OR: i8 = 3;
pub const OP_PHRASE: i8 = 4;

/// `tsearch_op_priority`.
pub fn op_priority(op: i8) -> i32 {
    match op {
        OP_NOT => 4,
        OP_AND => 2,
        OP_OR => 1,
        _ => 3,
    }
}

/// `QueryOperand`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Operand {
    /// Bitmask of allowed weights: A = 8, B = 4, C = 2, D = 1 (0 = any).
    pub weight: u8,
    pub prefix: bool,
    pub valcrc: i32,
    /// Byte length of the operand string (12 bits).
    pub length: u32,
    /// Offset of the string in the operand area (20 bits).
    pub distance: u32,
}

/// `QueryOperator`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Operator {
    pub oper: i8,
    /// Phrase distance (`OP_PHRASE` only).
    pub distance: i16,
    /// Offset of the left operand from this item.
    pub left: u32,
}

/// `QueryItem`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Val(Operand),
    Opr(Operator),
    /// `QI_VALSTOP`: only while parsing.
    Stop,
}

impl Item {
    fn opr(oper: i8, distance: i16) -> Item {
        Item::Opr(Operator {
            oper,
            distance,
            left: 0,
        })
    }
    pub fn is_val(&self) -> bool {
        matches!(self, Item::Val(_))
    }
    fn type_code(&self) -> u8 {
        match self {
            Item::Val(_) => 1,
            Item::Opr(_) => 2,
            Item::Stop => 3,
        }
    }
    pub fn oper(&self) -> i8 {
        match self {
            Item::Opr(o) => o.oper,
            _ => 0,
        }
    }
}

/// A decoded tsquery: items in prefix order plus the operand area.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct TsQuery {
    pub items: Vec<Item>,
    pub operands: Vec<u8>,
}

impl TsQuery {
    pub fn size(&self) -> usize {
        self.items.len()
    }
    /// The operand string of a value item.
    pub fn word(&self, o: &Operand) -> &[u8] {
        let s = o.distance as usize;
        &self.operands[s..s + o.length as usize]
    }
    /// Decodes datum bytes.
    pub fn from_bytes(b: &[u8]) -> TsQuery {
        let n = i32::from_le_bytes(b[0..4].try_into().unwrap()) as usize;
        let mut items = Vec::with_capacity(n);
        for i in 0..n {
            let o = 4 + 12 * i;
            let it = &b[o..o + 12];
            let w32 = |k: usize| u32::from_le_bytes(it[k..k + 4].try_into().unwrap());
            items.push(match it[0] {
                1 => {
                    let bits = w32(8);
                    Item::Val(Operand {
                        weight: it[1],
                        prefix: it[2] != 0,
                        valcrc: w32(4) as i32,
                        length: bits & 0xfff,
                        distance: bits >> 12,
                    })
                }
                2 => Item::Opr(Operator {
                    oper: it[1] as i8,
                    distance: i16::from_le_bytes([it[2], it[3]]),
                    left: w32(4),
                }),
                _ => Item::Stop,
            });
        }
        TsQuery {
            items,
            operands: b[4 + 12 * n..].to_vec(),
        }
    }
    /// Encodes as datum bytes (padding zeroed, like stock's palloc0).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(4 + 12 * self.items.len() + self.operands.len());
        v.extend_from_slice(&(self.items.len() as i32).to_le_bytes());
        for it in &self.items {
            let mut b = [0u8; 12];
            b[0] = it.type_code();
            match it {
                Item::Val(o) => {
                    b[1] = o.weight;
                    b[2] = o.prefix as u8;
                    b[4..8].copy_from_slice(&o.valcrc.to_le_bytes());
                    b[8..12]
                        .copy_from_slice(&((o.length & 0xfff) | (o.distance << 12)).to_le_bytes());
                }
                Item::Opr(o) => {
                    b[1] = o.oper as u8;
                    b[2..4].copy_from_slice(&o.distance.to_le_bytes());
                    b[4..8].copy_from_slice(&o.left.to_le_bytes());
                }
                Item::Stop => {}
            }
            v.extend_from_slice(&b);
        }
        v.extend_from_slice(&self.operands);
        v
    }
}

/// A tsquery with its operand strings passed through `f` (UTF8 to or from
/// the database encoding, P1-350c); each operand's crc follows its bytes.
pub fn transcode(b: &[u8], f: &dyn Fn(&[u8]) -> Result<Vec<u8>>) -> Result<Vec<u8>> {
    let mut q = TsQuery::from_bytes(b);
    let mut operands = Vec::new();
    // the operand area keeps its order (not the items')
    let mut vals: Vec<&mut Item> = q.items.iter_mut().filter(|i| i.is_val()).collect();
    vals.sort_by_key(|i| match i {
        Item::Val(o) => o.distance,
        _ => 0,
    });
    for it in vals {
        if let Item::Val(o) = it {
            let w = f(&q.operands[o.distance as usize..(o.distance + o.length) as usize])?;
            if w.len() > 0xfff {
                return Err(internal("tsquery operand too long"));
            }
            *o = Operand {
                valcrc: legacy_crc32(&w) as i32,
                length: w.len() as u32,
                distance: operands.len() as u32,
                ..*o
            };
            operands.extend_from_slice(&w);
            operands.push(0);
        }
    }
    q.operands = operands;
    Ok(q.to_bytes())
}

fn internal(msg: &'static str) -> PgError {
    PgError::new(
        errors::Severity::Error,
        sqlstate::INTERNAL_ERROR,
        msg,
        vec![],
    )
}

// ---------- parser ----------

#[derive(Clone, Copy, PartialEq, Eq)]
enum PState {
    /// `WAITOPERAND`
    Operand,
    /// `WAITOPERATOR`
    Operator,
    /// `WAITFIRSTOPERAND`
    FirstOperand,
}

enum Tok {
    End,
    Err,
    Val(Vec<u8>, i16, bool),
    Opr(i8, i16),
    Open,
    Close,
}

/// Which tokenizer `parse_tsquery` uses.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum QueryMode {
    Standard,
    /// `P_TSQ_PLAIN`: the whole string is one value.
    Plain,
    /// `P_TSQ_WEB`: websearch syntax.
    Web,
}

/// `TSQueryParserStateData`: what a `pushval` callback gets.
pub struct QueryParser<'a> {
    buffer: &'a [u8],
    buf: usize,
    count: i32,
    state: PState,
    /// Polish notation, in push order (stock prepends; reversed at the end).
    polstr: Vec<Item>,
    op: Vec<u8>,
    mode: QueryMode,
    valflags: ParseFlags,
    depth: usize,
}

/// A `PushFunction`: turns one operand into items via the parser's push
/// functions.
pub type PushVal<'f> = dyn FnMut(&mut QueryParser, &[u8], i16, bool) -> Result<()> + 'f;

/// `STACKDEPTH`.
const STACKDEPTH: usize = 32;
/// ponytail: nesting limit standing in for check_stack_depth(); stock's
/// limit depends on max_stack_depth.
const MAX_NESTING: usize = 10_000;

fn stack_depth_error() -> PgError {
    error!(sqlstate::STATEMENT_TOO_COMPLEX, "stack depth limit exceeded").hint(
        "Increase the configuration parameter \"%s\" after ensuring the platform's stack depth limit is adequate.",
        errors::args!["max_stack_depth"],
    )
}

impl<'a> QueryParser<'a> {
    fn at(&self, p: usize) -> u8 {
        self.buffer.get(p).copied().unwrap_or(0)
    }
    fn cur(&self) -> u8 {
        self.at(self.buf)
    }
    fn advance(&mut self) {
        self.buf += mblen_at(self.buffer, self.buf).max(1);
    }
    fn syntax(&self) -> PgError {
        error!(
            sqlstate::SYNTAX_ERROR,
            "syntax error in tsquery: \"%s\"",
            lossy(self.buffer)
        )
    }

    /// `pushOperator`.
    pub fn push_operator(&mut self, oper: i8, distance: i16) {
        self.polstr.push(Item::opr(
            oper,
            if oper == OP_PHRASE { distance } else { 0 },
        ));
    }

    /// `pushValue`.
    pub fn push_value(&mut self, strval: &[u8], weight: i16, prefix: bool) -> Result<()> {
        if strval.len() > MAXSTRLEN {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "word is too long in tsquery: \"%s\"",
                lossy(self.buffer)
            ));
        }
        let distance = self.op.len();
        if distance > MAXSTRPOS {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "value is too big in tsquery: \"%s\"",
                lossy(self.buffer)
            ));
        }
        self.polstr.push(Item::Val(Operand {
            weight: weight as u8,
            prefix,
            valcrc: legacy_crc32(strval) as i32,
            length: strval.len() as u32,
            distance: distance as u32,
        }));
        self.op.extend_from_slice(strval);
        self.op.push(0);
        Ok(())
    }

    /// `pushStop`.
    pub fn push_stop(&mut self) {
        self.polstr.push(Item::Stop);
    }

    /// `get_modifiers`.
    fn get_modifiers(&mut self) -> (i16, bool) {
        let (mut weight, mut prefix) = (0i16, false);
        if self.cur() != b':' {
            return (weight, prefix);
        }
        self.buf += 1;
        while self.cur() != 0 && mblen(self.cur()) == 1 {
            match self.cur() {
                b'a' | b'A' => weight |= 1 << 3,
                b'b' | b'B' => weight |= 1 << 2,
                b'c' | b'C' => weight |= 1 << 1,
                b'd' | b'D' => weight |= 1,
                b'*' => prefix = true,
                _ => return (weight, prefix),
            }
            self.buf += 1;
        }
        (weight, prefix)
    }

    /// `parse_phrase_operator`.
    fn parse_phrase_operator(&mut self) -> Result<Option<i16>> {
        #[derive(PartialEq)]
        enum S {
            Open,
            Dist,
            Close,
            Finish,
        }
        let mut state = S::Open;
        let mut p = self.buf;
        let mut l: i64 = 1;
        while self.at(p) != 0 {
            match state {
                S::Open => {
                    if self.at(p) == b'<' {
                        state = S::Dist;
                        p += 1;
                    } else {
                        return Ok(None);
                    }
                }
                S::Dist => {
                    if self.at(p) == b'-' {
                        state = S::Close;
                        p += 1;
                        continue;
                    }
                    if !self.at(p).is_ascii_digit() {
                        return Ok(None);
                    }
                    // strtol
                    let st = p;
                    let mut v: i64 = 0;
                    let mut overflow = false;
                    while self.at(p).is_ascii_digit() {
                        match v
                            .checked_mul(10)
                            .and_then(|x| x.checked_add((self.at(p) - b'0') as i64))
                        {
                            Some(x) => v = x,
                            None => overflow = true,
                        }
                        p += 1;
                    }
                    if p == st {
                        return Ok(None);
                    }
                    if overflow || v < 0 || v > MAXENTRYPOS as i64 {
                        return Err(error!(
                            sqlstate::INVALID_PARAMETER_VALUE,
                            "distance in phrase operator must be an integer value between zero and %d inclusive",
                            MAXENTRYPOS
                        ));
                    }
                    l = v;
                    state = S::Close;
                }
                S::Close => {
                    if self.at(p) == b'>' {
                        state = S::Finish;
                        p += 1;
                    } else {
                        return Ok(None);
                    }
                }
                S::Finish => {
                    self.buf = p;
                    return Ok(Some(l as i16));
                }
            }
        }
        Ok(None)
    }

    /// `parse_or_operator` (websearch).
    fn parse_or_operator(&mut self) -> bool {
        let mut p = self.buf;
        if !starts_with_ci(&self.buffer[p.min(self.buffer.len())..], "or") {
            return false;
        }
        p += 2;
        if self.at(p) == 0 {
            return false;
        }
        if self.at(p) == b'-' || self.at(p) == b'_' || t_isalnum(&self.buffer[p..]) {
            return false;
        }
        loop {
            p += mblen_at(self.buffer, p).max(1);
            if self.at(p) == 0 {
                return false;
            }
            if !crate::is_space(self.at(p)) {
                break;
            }
        }
        self.buf += 2;
        true
    }

    /// Runs the value tokenizer at the current position.
    fn value_token(&mut self) -> Result<Option<Vec<u8>>> {
        let mut p = self.buf;
        let t = gettoken_tsvector(self.buffer, &mut p, self.buffer, self.valflags)?;
        if t.is_some() {
            self.buf = p;
        }
        Ok(t.map(|t| t.word))
    }

    fn gettoken_standard(&mut self) -> Result<Tok> {
        loop {
            match self.state {
                PState::FirstOperand | PState::Operand => {
                    let c = self.cur();
                    if c == b'!' {
                        self.buf += 1;
                        self.state = PState::Operand;
                        return Ok(Tok::Opr(OP_NOT, 0));
                    } else if c == b'(' {
                        self.buf += 1;
                        self.state = PState::Operand;
                        self.count += 1;
                        return Ok(Tok::Open);
                    } else if c == b':' {
                        return Ok(Tok::Err);
                    } else if !crate::is_space(c) {
                        match self.value_token()? {
                            Some(w) => {
                                let (weight, prefix) = self.get_modifiers();
                                self.state = PState::Operator;
                                return Ok(Tok::Val(w, weight, prefix));
                            }
                            None if self.state == PState::FirstOperand => {
                                return Ok(Tok::End);
                            }
                            None => {
                                return Err(error!(
                                    sqlstate::SYNTAX_ERROR,
                                    "no operand in tsquery: \"%s\"",
                                    lossy(self.buffer)
                                ));
                            }
                        }
                    }
                }
                PState::Operator => {
                    let c = self.cur();
                    if c == b'&' {
                        self.buf += 1;
                        self.state = PState::Operand;
                        return Ok(Tok::Opr(OP_AND, 0));
                    } else if c == b'|' {
                        self.buf += 1;
                        self.state = PState::Operand;
                        return Ok(Tok::Opr(OP_OR, 0));
                    } else if let Some(d) = self.parse_phrase_operator()? {
                        self.state = PState::Operand;
                        return Ok(Tok::Opr(OP_PHRASE, d));
                    } else if c == b')' {
                        self.buf += 1;
                        self.count -= 1;
                        return Ok(if self.count < 0 { Tok::Err } else { Tok::Close });
                    } else if c == 0 {
                        return Ok(if self.count != 0 { Tok::Err } else { Tok::End });
                    } else if !crate::is_space(c) {
                        return Ok(Tok::Err);
                    }
                }
            }
            self.advance();
        }
    }

    fn gettoken_websearch(&mut self) -> Result<Tok> {
        loop {
            match self.state {
                PState::FirstOperand | PState::Operand => {
                    let c = self.cur();
                    if c == b'-' {
                        self.buf += 1;
                        self.state = PState::Operand;
                        return Ok(Tok::Opr(OP_NOT, 0));
                    } else if c == b'"' {
                        self.buf += 1;
                        let st = self.buf;
                        while self.cur() != 0 && self.cur() != b'"' {
                            self.buf += 1;
                        }
                        let w = self.buffer[st..self.buf.min(self.buffer.len())].to_vec();
                        if self.cur() != 0 {
                            self.buf += 1;
                        }
                        self.state = PState::Operator;
                        self.count += 1;
                        return Ok(Tok::Val(w, 0, false));
                    } else if is_operator(c) {
                        self.buf += 1;
                        self.state = PState::Operand;
                        continue;
                    } else if !crate::is_space(c) {
                        match self.value_token()? {
                            Some(w) => {
                                self.state = PState::Operator;
                                return Ok(Tok::Val(w, 0, false));
                            }
                            None if self.state == PState::FirstOperand => {
                                return Ok(Tok::End);
                            }
                            None => {
                                self.push_stop();
                                return Ok(Tok::End);
                            }
                        }
                    }
                }
                PState::Operator => {
                    let c = self.cur();
                    if c == 0 {
                        return Ok(Tok::End);
                    } else if self.parse_or_operator() {
                        self.state = PState::Operand;
                        return Ok(Tok::Opr(OP_OR, 0));
                    } else if is_operator(c) {
                        self.buf += 1;
                        continue;
                    } else if !crate::is_space(c) {
                        self.state = PState::Operand;
                        return Ok(Tok::Opr(OP_AND, 0));
                    }
                }
            }
            self.advance();
        }
    }

    fn gettoken_plain(&mut self) -> Result<Tok> {
        if self.cur() == 0 {
            return Ok(Tok::End);
        }
        let st = self.buf;
        // strlen: up to a NUL or the end
        let end = self.buffer[st..]
            .iter()
            .position(|&c| c == 0)
            .map_or(self.buffer.len(), |z| st + z);
        self.buf = end;
        self.count += 1;
        Ok(Tok::Val(self.buffer[st..end].to_vec(), 0, false))
    }

    fn gettoken(&mut self) -> Result<Tok> {
        match self.mode {
            QueryMode::Standard => self.gettoken_standard(),
            QueryMode::Web => self.gettoken_websearch(),
            QueryMode::Plain => self.gettoken_plain(),
        }
    }

    /// `cleanOpStack`.
    fn clean_op_stack(&mut self, stack: &mut Vec<(i8, i16)>, op: i8) {
        let pri = op_priority(op);
        while let Some(&(top, d)) = stack.last() {
            let tp = op_priority(top);
            if (op != OP_NOT && pri > tp) || (op == OP_NOT && pri >= tp) {
                break;
            }
            stack.pop();
            self.push_operator(top, d);
        }
    }

    /// `makepol`.
    fn makepol(&mut self, pushval: &mut PushVal) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_NESTING {
            return Err(stack_depth_error());
        }
        let mut stack: Vec<(i8, i16)> = Vec::new();
        loop {
            match self.gettoken()? {
                Tok::End => break,
                Tok::Val(w, weight, prefix) => pushval(self, &w, weight, prefix)?,
                Tok::Opr(op, d) => {
                    self.clean_op_stack(&mut stack, op);
                    if stack.len() >= STACKDEPTH {
                        return Err(error!(
                            sqlstate::PROGRAM_LIMIT_EXCEEDED,
                            "tsquery is too complex"
                        ));
                    }
                    stack.push((op, d));
                }
                Tok::Open => self.makepol(pushval)?,
                Tok::Close => {
                    self.clean_op_stack(&mut stack, OP_OR);
                    self.depth -= 1;
                    return Ok(());
                }
                Tok::Err => return Err(self.syntax()),
            }
        }
        self.clean_op_stack(&mut stack, OP_OR);
        self.depth -= 1;
        Ok(())
    }
}

/// `findoprnd_recurse`: fills `left` offsets; returns whether there are
/// `QI_VALSTOP` items.
fn findoprnd(items: &mut [Item]) -> Result<bool> {
    fn rec(
        items: &mut [Item],
        pos: &mut usize,
        needcleanup: &mut bool,
        depth: usize,
    ) -> Result<()> {
        if depth > MAX_NESTING * 4 {
            return Err(stack_depth_error());
        }
        if *pos >= items.len() {
            return Err(internal("malformed tsquery: operand not found"));
        }
        match items[*pos] {
            Item::Val(_) => *pos += 1,
            Item::Stop => {
                *needcleanup = true;
                *pos += 1;
            }
            Item::Opr(o) if o.oper == OP_NOT => {
                if let Item::Opr(x) = &mut items[*pos] {
                    x.left = 1;
                }
                *pos += 1;
                rec(items, pos, needcleanup, depth + 1)?;
            }
            Item::Opr(_) => {
                let tmp = *pos;
                *pos += 1;
                rec(items, pos, needcleanup, depth + 1)?;
                let left = (*pos - tmp) as u32;
                if let Item::Opr(x) = &mut items[tmp] {
                    x.left = left;
                }
                rec(items, pos, needcleanup, depth + 1)?;
            }
        }
        Ok(())
    }
    let mut pos = 0;
    let mut needcleanup = false;
    rec(items, &mut pos, &mut needcleanup, 0)?;
    if pos != items.len() {
        return Err(internal("malformed tsquery: extra nodes"));
    }
    Ok(needcleanup)
}

/// `parse_tsquery`. Notices ("doesn't contain lexemes", stopword cleanup)
/// go to `notices` (stock suppresses them under soft-error handling).
pub fn parse_tsquery(
    buf: &[u8],
    pushval: &mut PushVal,
    mode: QueryMode,
    notices: &mut Vec<PgError>,
) -> Result<TsQuery> {
    let mut st = QueryParser {
        buffer: buf,
        buf: 0,
        count: 0,
        state: PState::FirstOperand,
        polstr: Vec::new(),
        op: Vec::new(),
        mode,
        valflags: ParseFlags {
            oprisdelim: true,
            is_tsquery: true,
            is_web: mode == QueryMode::Web,
        },
        depth: 0,
    };
    st.makepol(pushval)?;
    if st.polstr.is_empty() {
        notices.push(errors::report!(
            Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            "text-search query doesn't contain lexemes: \"%s\"",
            lossy(buf)
        ));
        return Ok(TsQuery::default());
    }
    let mut items = std::mem::take(&mut st.polstr);
    items.reverse();
    let needcleanup = findoprnd(&mut items)?;
    let q = TsQuery {
        items,
        operands: st.op,
    };
    if needcleanup {
        return Ok(cleanup_tsquery_stopwords(&q, notices));
    }
    Ok(q)
}

/// `tsqueryin` with notices.
pub fn tsqueryin_notices(s: &str, notices: &mut Vec<PgError>) -> Result<Vec<u8>> {
    let mut pv = |st: &mut QueryParser, w: &[u8], weight: i16, prefix: bool| {
        st.push_value(w, weight, prefix)
    };
    Ok(parse_tsquery(s.as_bytes(), &mut pv, QueryMode::Standard, notices)?.to_bytes())
}

/// `tsqueryin`.
pub fn tsqueryin(s: &str) -> Result<Vec<u8>> {
    tsqueryin_notices(s, &mut Vec::new())
}

// ---------- output ----------

/// `infix`: writes the subtree at `items[*cur]` in infix form.
fn infix(
    q: &TsQuery,
    items: &[Item],
    cur: &mut usize,
    out: &mut Vec<u8>,
    parent: i32,
    right_phrase: bool,
) {
    match items[*cur] {
        Item::Val(o) => {
            out.push(b'\'');
            let w = &q.operands[o.distance as usize..];
            let w = &w[..w.iter().position(|&c| c == 0).unwrap_or(w.len())];
            for &c in w {
                if c == b'\'' || c == b'\\' {
                    out.push(c);
                }
                out.push(c);
            }
            out.push(b'\'');
            if o.weight != 0 || o.prefix {
                out.push(b':');
                if o.prefix {
                    out.push(b'*');
                }
                if o.weight & 8 != 0 {
                    out.push(b'A');
                }
                if o.weight & 4 != 0 {
                    out.push(b'B');
                }
                if o.weight & 2 != 0 {
                    out.push(b'C');
                }
                if o.weight & 1 != 0 {
                    out.push(b'D');
                }
            }
            *cur += 1;
        }
        Item::Opr(o) if o.oper == OP_NOT => {
            let pri = op_priority(OP_NOT);
            if pri < parent {
                out.extend_from_slice(b"( ");
            }
            out.push(b'!');
            *cur += 1;
            infix(q, items, cur, out, pri, false);
            if pri < parent {
                out.extend_from_slice(b" )");
            }
        }
        Item::Opr(o) => {
            let pri = op_priority(o.oper);
            *cur += 1;
            let paren = pri < parent || (o.oper == OP_PHRASE && right_phrase);
            if paren {
                out.extend_from_slice(b"( ");
            }
            let mut right = Vec::new();
            infix(q, items, cur, &mut right, pri, o.oper == OP_PHRASE);
            infix(q, items, cur, out, pri, false);
            match o.oper {
                OP_OR => out.extend_from_slice(b" | "),
                OP_AND => out.extend_from_slice(b" & "),
                _ => {
                    if o.distance != 1 {
                        out.extend_from_slice(format!(" <{}> ", o.distance).as_bytes());
                    } else {
                        out.extend_from_slice(b" <-> ");
                    }
                }
            }
            out.extend_from_slice(&right);
            if paren {
                out.extend_from_slice(b" )");
            }
        }
        Item::Stop => *cur += 1,
    }
}

/// `tsqueryout`.
pub fn tsqueryout(b: &[u8]) -> String {
    let q = TsQuery::from_bytes(b);
    if q.items.is_empty() {
        return String::new();
    }
    let mut out = Vec::new();
    infix(&q, &q.items, &mut 0, &mut out, -1, false);
    String::from_utf8_lossy(&out).into_owned()
}

/// `tsquerysend`.
pub fn tsquerysend(b: &[u8]) -> Vec<u8> {
    let q = TsQuery::from_bytes(b);
    let mut out = Vec::new();
    out.extend_from_slice(&(q.items.len() as u32).to_be_bytes());
    for it in &q.items {
        out.push(it.type_code());
        match it {
            Item::Val(o) => {
                out.push(o.weight);
                out.push(o.prefix as u8);
                let w = &q.operands[o.distance as usize..];
                let z = w.iter().position(|&c| c == 0).unwrap_or(w.len());
                out.extend_from_slice(&w[..z]);
                out.push(0);
            }
            Item::Opr(o) => {
                out.push(o.oper as u8);
                if o.oper == OP_PHRASE {
                    out.extend_from_slice(&o.distance.to_be_bytes());
                }
            }
            Item::Stop => {}
        }
    }
    out
}

/// `tsqueryrecv`.
pub fn tsqueryrecv(buf: &mut &[u8]) -> Result<Vec<u8>> {
    let size = u32::from_be_bytes(getbytes(buf, 4)?.try_into().unwrap()) as usize;
    if size > crate::array::MAX_ALLOC_SIZE / 12 {
        return Err(internal("invalid size of tsquery"));
    }
    let mut items = Vec::with_capacity(size.min(4096));
    let mut operands: Vec<Vec<u8>> = Vec::new();
    let mut datalen = 0usize;
    for i in 0..size {
        let ty = getbytes(buf, 1)?[0] as i8;
        if ty == 1 {
            let weight = getbytes(buf, 1)?[0];
            let prefix = getbytes(buf, 1)?[0];
            let z = buf
                .iter()
                .position(|&c| c == 0)
                .ok_or_else(|| error!(sqlstate::PROTOCOL_VIOLATION, "invalid string in message"))?;
            let val = buf[..z].to_vec();
            *buf = &buf[z + 1..];
            crate::getmsgtext(&mut &val[..])?;
            if weight > 0xF {
                return Err(internal("invalid tsquery: invalid weight bitmap"));
            }
            if val.is_empty() {
                return Err(internal("invalid tsquery: empty operand"));
            }
            if val.len() > MAXSTRLEN {
                return Err(internal("invalid tsquery: operand too long"));
            }
            if datalen > MAXSTRPOS {
                return Err(internal("invalid tsquery: total operand length exceeded"));
            }
            items.push(Item::Val(Operand {
                weight,
                prefix: prefix != 0,
                valcrc: legacy_crc32(&val) as i32,
                length: val.len() as u32,
                distance: datalen as u32,
            }));
            datalen += val.len() + 1;
            operands.push(val);
        } else if ty == 2 {
            let oper = getbytes(buf, 1)?[0] as i8;
            if ![OP_NOT, OP_OR, OP_AND, OP_PHRASE].contains(&oper) {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "invalid tsquery: unrecognized operator type %d", oper as i32
                ));
            }
            if i == size - 1 {
                return Err(internal("invalid pointer to right operand"));
            }
            let mut distance = 0i16;
            if oper == OP_PHRASE {
                let dist = u16::from_be_bytes(getbytes(buf, 2)?.try_into().unwrap()) as u32;
                if dist > MAXENTRYPOS as u32 {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "invalid tsquery: invalid phrase distance %u", dist
                    ));
                }
                distance = dist as i16;
            }
            items.push(Item::opr(oper, distance));
        } else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "unrecognized tsquery node type: %d", ty as i32
            ));
        }
    }
    if size > 0 {
        findoprnd(&mut items)?;
    }
    let mut op = Vec::with_capacity(datalen);
    for o in operands {
        op.extend_from_slice(&o);
        op.push(0);
    }
    Ok(TsQuery {
        items,
        operands: op,
    }
    .to_bytes())
}

// ---------- NODE trees (tsquery_cleanup.c) ----------

struct Node {
    item: Item,
    left: Option<Box<Node>>,
    right: Option<Box<Node>>,
}

/// `maketree`.
#[allow(clippy::unnecessary_box_returns, clippy::boxed_local)]
fn maketree(items: &[Item], i: usize) -> Box<Node> {
    let item = items[i];
    let mut n = Box::new(Node {
        item,
        left: None,
        right: None,
    });
    if let Item::Opr(o) = item {
        n.right = Some(maketree(items, i + 1));
        if o.oper != OP_NOT {
            n.left = Some(maketree(items, i + o.left as usize));
        }
    }
    n
}

/// `plaintree`.
#[allow(clippy::boxed_local)]
fn plaintree(root: Option<Box<Node>>) -> Vec<Item> {
    fn plainnode(out: &mut Vec<Item>, n: Box<Node>) {
        let cur = out.len();
        out.push(n.item);
        match n.item {
            Item::Opr(o) if o.oper == OP_NOT => {
                if let Item::Opr(x) = &mut out[cur] {
                    x.left = 1;
                }
                plainnode(out, n.right.unwrap());
            }
            Item::Opr(_) => {
                plainnode(out, n.right.unwrap());
                let left = (out.len() - cur) as u32;
                if let Item::Opr(x) = &mut out[cur] {
                    x.left = left;
                }
                plainnode(out, n.left.unwrap());
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Some(r) = root
        && matches!(r.item, Item::Val(_) | Item::Opr(_))
    {
        plainnode(&mut out, r);
    }
    out
}

/// `clean_NOT_intree`.
fn clean_not_intree(mut n: Box<Node>) -> Option<Box<Node>> {
    let Item::Opr(o) = n.item else {
        return Some(n);
    };
    if o.oper == OP_NOT {
        return None;
    }
    if o.oper == OP_OR {
        n.left = clean_not_intree(n.left.take().unwrap());
        n.left.as_ref()?;
        n.right = clean_not_intree(n.right.take().unwrap());
        n.right.as_ref()?;
        return Some(n);
    }
    let l = clean_not_intree(n.left.take().unwrap());
    let r = clean_not_intree(n.right.take().unwrap());
    match (l, r) {
        (None, None) => None,
        (None, r) => r,
        (l, None) => l,
        (l, r) => {
            n.left = l;
            n.right = r;
            Some(n)
        }
    }
}

/// `clean_NOT`: the query without NOT branches (None = "T").
fn clean_not(items: &[Item]) -> Option<Vec<Item>> {
    let t = clean_not_intree(maketree(items, 0));
    t.as_ref()?;
    Some(plaintree(t))
}

/// `clean_stopword_intree`: (node, ladd, radd).
fn clean_stopword_intree(mut n: Box<Node>) -> (Option<Box<Node>>, i32, i32) {
    match n.item {
        Item::Val(_) => (Some(n), 0, 0),
        Item::Stop => (None, 0, 0),
        Item::Opr(o) if o.oper == OP_NOT => {
            let (r, ladd, radd) = clean_stopword_intree(n.right.take().unwrap());
            match r {
                None => (None, ladd, radd),
                r => {
                    n.right = r;
                    (Some(n), ladd, radd)
                }
            }
        }
        Item::Opr(o) => {
            let (l, lladd, lradd) = clean_stopword_intree(n.left.take().unwrap());
            let (r, rladd, rradd) = clean_stopword_intree(n.right.take().unwrap());
            let isphrase = o.oper == OP_PHRASE;
            let nd = if isphrase { o.distance as i32 } else { 0 };
            match (l, r) {
                (None, None) => {
                    let v = if isphrase {
                        lladd + nd + rladd
                    } else {
                        lladd.max(rladd)
                    };
                    (None, v, v)
                }
                (None, r) => {
                    if isphrase {
                        (r, lladd + nd + rladd, rradd)
                    } else {
                        (r, rladd, rradd)
                    }
                }
                (l, None) => {
                    if isphrase {
                        (l, lladd, lradd + nd + rradd)
                    } else {
                        (l, lladd, lradd)
                    }
                }
                (l, r) => {
                    n.left = l;
                    n.right = r;
                    if isphrase {
                        if let Item::Opr(x) = &mut n.item {
                            x.distance = (x.distance as i32 + lradd + rladd) as i16;
                        }
                        (Some(n), lladd, rradd)
                    } else {
                        (Some(n), 0, 0)
                    }
                }
            }
        }
    }
}

/// `cleanup_tsquery_stopwords`.
pub fn cleanup_tsquery_stopwords(q: &TsQuery, notices: &mut Vec<PgError>) -> TsQuery {
    if q.items.is_empty() {
        return q.clone();
    }
    let (root, _, _) = clean_stopword_intree(maketree(&q.items, 0));
    if root.is_none() {
        notices.push(errors::report!(
            Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            "text-search query contains only stop words or doesn't contain lexemes, ignored"
        ));
        return TsQuery::default();
    }
    let mut items = plaintree(root);
    let mut operands = Vec::new();
    for it in items.iter_mut() {
        if let Item::Val(o) = it {
            let s = o.distance as usize;
            let w = q.operands[s..s + o.length as usize].to_vec();
            o.distance = operands.len() as u32;
            operands.extend_from_slice(&w);
            operands.push(0);
        }
    }
    TsQuery { items, operands }
}

/// `tsquerytree` (`querytree()`).
pub fn querytree(b: &[u8]) -> Vec<u8> {
    let q = TsQuery::from_bytes(b);
    if q.items.is_empty() {
        return Vec::new();
    }
    match clean_not(&q.items) {
        None => b"T".to_vec(),
        Some(items) => {
            let mut out = Vec::new();
            infix(&q, &items, &mut 0, &mut out, -1, false);
            out
        }
    }
}

// ---------- QTNode (tsquery_util.c) ----------

pub(crate) const QTN_NOCHANGE: u32 = 0x02;

/// `QTNode`.
#[derive(Clone, Debug)]
pub struct QtNode {
    pub valnode: Item,
    pub word: Vec<u8>,
    pub child: Vec<QtNode>,
    pub sign: u32,
    pub flags: u32,
}

impl QtNode {
    fn nchild(&self) -> usize {
        self.child.len()
    }
}

/// `QT2QTN`.
pub fn qt2qtn(q: &TsQuery, i: usize) -> QtNode {
    let item = q.items[i];
    let mut n = QtNode {
        valnode: item,
        word: Vec::new(),
        child: Vec::new(),
        sign: 0,
        flags: 0,
    };
    match item {
        Item::Opr(o) => {
            let c0 = qt2qtn(q, i + 1);
            n.sign = c0.sign;
            n.child.push(c0);
            if o.oper != OP_NOT {
                let c1 = qt2qtn(q, i + o.left as usize);
                n.sign |= c1.sign;
                n.child.push(c1);
            }
        }
        Item::Val(o) => {
            n.word = q.word(&o).to_vec();
            n.sign = 1u32 << ((o.valcrc as u32) % 32);
        }
        Item::Stop => {}
    }
    n
}

/// `QTNodeCompare`.
pub fn qtnode_compare(a: &QtNode, b: &QtNode) -> i32 {
    let (ta, tb) = (a.valnode.type_code(), b.valnode.type_code());
    if ta != tb {
        return if ta > tb { -1 } else { 1 };
    }
    match (&a.valnode, &b.valnode) {
        (Item::Opr(ao), Item::Opr(bo)) => {
            if ao.oper != bo.oper {
                return if ao.oper > bo.oper { -1 } else { 1 };
            }
            if a.nchild() != b.nchild() {
                return if a.nchild() > b.nchild() { -1 } else { 1 };
            }
            for i in 0..a.nchild() {
                let r = qtnode_compare(&a.child[i], &b.child[i]);
                if r != 0 {
                    return r;
                }
            }
            if ao.oper == OP_PHRASE && ao.distance != bo.distance {
                return if ao.distance > bo.distance { -1 } else { 1 };
            }
            0
        }
        (Item::Val(ao), Item::Val(bo)) => {
            if ao.valcrc != bo.valcrc {
                return if ao.valcrc > bo.valcrc { -1 } else { 1 };
            }
            ts_compare_string(&a.word, &b.word, false)
        }
        _ => 0,
    }
}

/// `QTNSort`.
pub fn qtn_sort(n: &mut QtNode) {
    if !matches!(n.valnode, Item::Opr(_)) {
        return;
    }
    for c in n.child.iter_mut() {
        qtn_sort(c);
    }
    if n.nchild() > 1 && n.valnode.oper() != OP_PHRASE {
        pg_qsort(&mut n.child, &mut |a, b| qtnode_compare(a, b));
    }
}

/// `QTNEq`.
pub fn qtn_eq(a: &QtNode, b: &QtNode) -> bool {
    let sign = a.sign & b.sign;
    if !(sign == a.sign && sign == b.sign) {
        return false;
    }
    qtnode_compare(a, b) == 0
}

/// `QTNTernary`: flatten nested AND/OR.
pub fn qtn_ternary(n: &mut QtNode) {
    if !matches!(n.valnode, Item::Opr(_)) {
        return;
    }
    for c in n.child.iter_mut() {
        qtn_ternary(c);
    }
    let op = n.valnode.oper();
    if op != OP_AND && op != OP_OR {
        return;
    }
    let mut i = 0;
    while i < n.child.len() {
        if matches!(n.child[i].valnode, Item::Opr(_)) && n.child[i].valnode.oper() == op {
            let cc = n.child.remove(i);
            let k = cc.child.len();
            for (j, g) in cc.child.into_iter().enumerate() {
                n.child.insert(i + j, g);
            }
            i += k;
        } else {
            i += 1;
        }
    }
}

/// `QTNBinary`.
pub fn qtn_binary(n: &mut QtNode) {
    if !matches!(n.valnode, Item::Opr(_)) {
        return;
    }
    for c in n.child.iter_mut() {
        qtn_binary(c);
    }
    while n.child.len() > 2 {
        let c0 = n.child.remove(0);
        let c1 = n.child.remove(0);
        let nn = QtNode {
            valnode: Item::opr(n.valnode.oper(), 0),
            word: Vec::new(),
            sign: c0.sign | c1.sign,
            child: vec![c0, c1],
            flags: 0,
        };
        let last = n.child.pop().unwrap();
        n.child.insert(0, nn);
        n.child.insert(1, last);
    }
}

/// `QTN2QT`.
pub fn qtn2qt(n: &QtNode) -> Result<TsQuery> {
    fn fill(n: &QtNode, items: &mut Vec<Item>, ops: &mut Vec<u8>) -> Result<()> {
        match n.valnode {
            Item::Val(mut o) => {
                let d = ops.len();
                if d > MAXSTRPOS {
                    return Err(error!(
                        sqlstate::PROGRAM_LIMIT_EXCEEDED,
                        "tsquery is too large"
                    ));
                }
                o.distance = d as u32;
                ops.extend_from_slice(&n.word[..o.length as usize]);
                ops.push(0);
                items.push(Item::Val(o));
            }
            Item::Opr(_) => {
                let cur = items.len();
                items.push(n.valnode);
                fill(&n.child[0], items, ops)?;
                if n.child.len() == 2 {
                    let left = (items.len() - cur) as u32;
                    if let Item::Opr(x) = &mut items[cur] {
                        x.left = left;
                    }
                    fill(&n.child[1], items, ops)?;
                }
            }
            Item::Stop => items.push(Item::Stop),
        }
        Ok(())
    }
    let mut items = Vec::new();
    let mut ops = Vec::new();
    fill(n, &mut items, &mut ops)?;
    Ok(TsQuery {
        items,
        operands: ops,
    })
}

// ---------- operators (tsquery_op.c) ----------

/// `tsquery_numnode`.
pub fn numnode(b: &[u8]) -> i32 {
    i32::from_le_bytes(b[0..4].try_into().unwrap())
}

fn join(a: &[u8], b: &[u8], oper: i8, distance: i16) -> Result<Vec<u8>> {
    let (qa, qb) = (TsQuery::from_bytes(a), TsQuery::from_bytes(b));
    if qa.items.is_empty() {
        return Ok(b.to_vec());
    }
    if qb.items.is_empty() {
        return Ok(a.to_vec());
    }
    let res = QtNode {
        valnode: Item::opr(oper, if oper == OP_PHRASE { distance } else { 0 }),
        word: Vec::new(),
        child: vec![qt2qtn(&qb, 0), qt2qtn(&qa, 0)],
        sign: 0,
        flags: 0,
    };
    Ok(qtn2qt(&res)?.to_bytes())
}

/// `tsquery_and` (`&&`).
pub fn tsquery_and(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    join(a, b, OP_AND, 0)
}
/// `tsquery_or` (`||`).
pub fn tsquery_or(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    join(a, b, OP_OR, 0)
}
/// `tsquery_phrase_distance` (`tsquery_phrase(a, b, n)`).
pub fn tsquery_phrase_distance(a: &[u8], b: &[u8], distance: i32) -> Result<Vec<u8>> {
    if !(0..=MAXENTRYPOS).contains(&distance) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "distance in phrase operator must be an integer value between zero and %d inclusive",
            MAXENTRYPOS
        ));
    }
    join(a, b, OP_PHRASE, distance as u16 as i16)
}
/// `tsquery_phrase` (`<->`).
pub fn tsquery_phrase(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    tsquery_phrase_distance(a, b, 1)
}
/// `tsquery_not` (`!!`).
pub fn tsquery_not(a: &[u8]) -> Result<Vec<u8>> {
    let q = TsQuery::from_bytes(a);
    if q.items.is_empty() {
        return Ok(a.to_vec());
    }
    let res = QtNode {
        valnode: Item::opr(OP_NOT, 0),
        word: Vec::new(),
        child: vec![qt2qtn(&q, 0)],
        sign: 0,
        flags: 0,
    };
    Ok(qtn2qt(&res)?.to_bytes())
}

/// `CompareTSQ` (btree order for tsquery).
pub fn tsquery_cmp(a: &[u8], b: &[u8]) -> i32 {
    let (na, nb) = (numnode(a), numnode(b));
    if na != nb {
        return if na < nb { -1 } else { 1 };
    }
    if a.len() != b.len() {
        return if a.len() < b.len() { -1 } else { 1 };
    }
    if na != 0 {
        let (qa, qb) = (TsQuery::from_bytes(a), TsQuery::from_bytes(b));
        return qtnode_compare(&qt2qtn(&qa, 0), &qt2qtn(&qb, 0));
    }
    0
}

fn values(q: &TsQuery) -> Vec<&[u8]> {
    let mut v: Vec<&[u8]> = q
        .items
        .iter()
        .filter_map(|it| match it {
            Item::Val(o) => Some(q.word(o)),
            _ => None,
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

/// `tsq_mcontains` (`@>`).
pub fn tsq_mcontains(query: &[u8], ex: &[u8]) -> bool {
    let (q, e) = (TsQuery::from_bytes(query), TsQuery::from_bytes(ex));
    let (qv, ev) = (values(&q), values(&e));
    if ev.len() > qv.len() {
        return false;
    }
    let mut j = 0;
    for x in ev {
        while j < qv.len() && qv[j] != x {
            j += 1;
        }
        if j == qv.len() {
            return false;
        }
    }
    true
}

/// `makeTSQuerySign` (for `gtsquery` / tsquery btree-gist).
pub fn tsquery_sign(b: &[u8]) -> u64 {
    let q = TsQuery::from_bytes(b);
    let mut sign = 0u64;
    for it in &q.items {
        if let Item::Val(o) = it {
            sign |= 1u64 << ((o.valcrc as u32) % 64);
        }
    }
    sign
}

// ---------- ts_rewrite (tsquery_rewrite.c) ----------

/// `findeq`.
fn findeq(node: QtNode, ex: &QtNode, subs: Option<&QtNode>, isfind: &mut bool) -> Option<QtNode> {
    if (node.sign & ex.sign) != ex.sign || node.valnode.type_code() != ex.valnode.type_code() {
        return Some(node);
    }
    if node.flags & QTN_NOCHANGE != 0 {
        return Some(node);
    }
    let copy = || {
        subs.map(|s| {
            let mut c = s.clone();
            c.flags |= QTN_NOCHANGE;
            c
        })
    };
    match node.valnode {
        Item::Opr(o) => {
            if o.oper != ex.valnode.oper() {
                return Some(node);
            }
            if node.nchild() == ex.nchild() {
                if qtn_eq(&node, ex) {
                    *isfind = true;
                    return copy();
                }
            } else if node.nchild() > ex.nchild() && ex.nchild() > 0 {
                let mut matched = vec![false; node.nchild()];
                let mut nmatched = 0;
                let (mut i, mut j) = (0, 0);
                while i < node.nchild() && j < ex.nchild() {
                    let c = qtnode_compare(&node.child[i], &ex.child[j]);
                    if c == 0 {
                        matched[i] = true;
                        nmatched += 1;
                        i += 1;
                        j += 1;
                    } else if c < 0 {
                        i += 1;
                    } else {
                        break;
                    }
                }
                if nmatched == ex.nchild() {
                    let mut node = node;
                    let mut kept: Vec<QtNode> = node
                        .child
                        .drain(..)
                        .zip(matched)
                        .filter(|(_, m)| !m)
                        .map(|(c, _)| c)
                        .collect();
                    if let Some(s) = copy() {
                        kept.push(s);
                    }
                    node.child = kept;
                    qtn_sort(&mut node);
                    *isfind = true;
                    return Some(node);
                }
            }
            Some(node)
        }
        Item::Val(o) => {
            let Item::Val(eo) = ex.valnode else {
                return Some(node);
            };
            if o.valcrc != eo.valcrc {
                Some(node)
            } else if qtn_eq(&node, ex) {
                *isfind = true;
                copy()
            } else {
                Some(node)
            }
        }
        Item::Stop => Some(node),
    }
}

/// `dofindsubquery`.
fn dofindsubquery(
    root: QtNode,
    ex: &QtNode,
    subs: Option<&QtNode>,
    isfind: &mut bool,
) -> Option<QtNode> {
    let mut root = findeq(root, ex, subs, isfind)?;
    if root.flags & QTN_NOCHANGE == 0 && matches!(root.valnode, Item::Opr(_)) {
        let kids = std::mem::take(&mut root.child);
        root.child = kids
            .into_iter()
            .filter_map(|c| dofindsubquery(c, ex, subs, isfind))
            .collect();
        if root.child.is_empty() {
            return None;
        } else if root.child.len() == 1 && root.valnode.oper() != OP_NOT {
            return root.child.pop();
        }
    }
    Some(root)
}

/// `findsubquery`.
pub fn findsubquery(root: QtNode, ex: &QtNode, subs: Option<&QtNode>) -> (Option<QtNode>, bool) {
    let mut found = false;
    let r = dofindsubquery(root, ex, subs, &mut found);
    (r, found)
}

/// `QTNClearFlags`.
fn clear_flags(n: &mut QtNode, flags: u32) {
    n.flags &= !flags;
    if !n.valnode.is_val() {
        for c in n.child.iter_mut() {
            clear_flags(c, flags);
        }
    }
}

fn prepared(q: &TsQuery) -> QtNode {
    let mut t = qt2qtn(q, 0);
    qtn_ternary(&mut t);
    qtn_sort(&mut t);
    t
}

/// `tsquery_rewrite`: `ts_rewrite(query, target, substitute)`.
pub fn tsquery_rewrite(query: &[u8], ex: &[u8], subst: &[u8]) -> Result<Vec<u8>> {
    let q = TsQuery::from_bytes(query);
    let e = TsQuery::from_bytes(ex);
    if q.items.is_empty() || e.items.is_empty() {
        return Ok(query.to_vec());
    }
    let s = TsQuery::from_bytes(subst);
    let tree = prepared(&q);
    let qex = prepared(&e);
    let subs = (!s.items.is_empty()).then(|| qt2qtn(&s, 0));
    let (tree, _) = findsubquery(tree, &qex, subs.as_ref());
    match tree {
        None => Ok(TsQuery::default().to_bytes()),
        Some(mut t) => {
            qtn_binary(&mut t);
            Ok(qtn2qt(&t)?.to_bytes())
        }
    }
}

/// `tsquery_rewrite_query`: `ts_rewrite(query, 'select target, sub ...')`
/// over the rows the caller's query produced (`None` = NULL column).
pub fn tsquery_rewrite_rows(
    query: &[u8],
    rows: impl IntoIterator<Item = (Option<Vec<u8>>, Option<Vec<u8>>)>,
) -> Result<Vec<u8>> {
    let q = TsQuery::from_bytes(query);
    if q.items.is_empty() {
        return Ok(query.to_vec());
    }
    let mut tree = Some(prepared(&q));
    for (ex, sub) in rows {
        let Some(t) = tree.take() else { break };
        let (Some(ex), Some(sub)) = (ex, sub) else {
            tree = Some(t);
            continue;
        };
        let e = TsQuery::from_bytes(&ex);
        if e.items.is_empty() {
            tree = Some(t);
            continue;
        }
        let qex = prepared(&e);
        let s = TsQuery::from_bytes(&sub);
        let subs = (!s.items.is_empty()).then(|| qt2qtn(&s, 0));
        let (t, _) = findsubquery(t, &qex, subs.as_ref());
        tree = t.map(|mut t| {
            clear_flags(&mut t, QTN_NOCHANGE);
            qtn_ternary(&mut t);
            qtn_sort(&mut t);
            t
        });
    }
    match tree {
        None => Ok(TsQuery::default().to_bytes()),
        Some(mut t) => {
            qtn_binary(&mut t);
            Ok(qtn2qt(&t)?.to_bytes())
        }
    }
}
