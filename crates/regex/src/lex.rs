//! Tokenizer; matches src/backend/regex/regc_lex.c.

use crate::comp::Compiler;
use crate::locale::{self, CC_DIGIT, CC_SPACE, CC_WORD};
use crate::nfa::{EMPTY, LACON, PLAIN};
use crate::*;

// Token types (regcomp.c); single characters stand for themselves.
pub(crate) const EOS: u8 = b'e';
pub(crate) const DIGIT: u8 = b'd';
pub(crate) const BACKREF: u8 = b'b';
pub(crate) const COLLEL: u8 = b'I';
pub(crate) const ECLASS: u8 = b'E';
pub(crate) const CCLASS: u8 = b'C';
pub(crate) const END: u8 = b'X';
pub(crate) const CCLASSS: u8 = b's';
pub(crate) const CCLASSC: u8 = b'c';
pub(crate) const RANGE: u8 = b'R';
pub(crate) const WBDRY: u8 = b'w';
pub(crate) const NWBDRY: u8 = b'W';
pub(crate) const SBEGIN: u8 = b'A';
pub(crate) const SEND: u8 = b'Z';

// Lookaround types (regguts.h).
pub(crate) const LATYPE_AHEAD_POS: u8 = 0o3;
pub(crate) const LATYPE_AHEAD_NEG: u8 = 0o2;
pub(crate) const LATYPE_BEHIND_POS: u8 = 0o1;
pub(crate) const LATYPE_BEHIND_NEG: u8 = 0o0;

// Lexical contexts.
pub(crate) const L_ERE: u8 = 1;
pub(crate) const L_BRE: u8 = 2;
pub(crate) const L_Q: u8 = 3;
pub(crate) const L_EBND: u8 = 4;
pub(crate) const L_BBND: u8 = 5;
pub(crate) const L_BRACK: u8 = 6;
pub(crate) const L_CEL: u8 = 7;
pub(crate) const L_ECL: u8 = 8;
pub(crate) const L_CCL: u8 = 9;

const fn ch(c: u8) -> Chr {
    c as Chr
}

impl Compiler<'_> {
    fn ateos(&self) -> bool {
        self.now >= self.stop
    }
    fn have(&self, n: usize) -> bool {
        self.stop - self.now >= n
    }
    fn at(&self, i: usize) -> Chr {
        self.pat[self.now + i]
    }
    fn next1(&self, c: u8) -> bool {
        !self.ateos() && self.at(0) == ch(c)
    }
    fn next2(&self, a: u8, b: u8) -> bool {
        self.have(2) && self.at(0) == ch(a) && self.at(1) == ch(b)
    }
    fn next3(&self, a: u8, b: u8, c: u8) -> bool {
        self.have(3) && self.at(0) == ch(a) && self.at(1) == ch(b) && self.at(2) == ch(c)
    }
    fn ret(&mut self, t: u8) -> R<()> {
        self.nexttype = t;
        Ok(())
    }
    fn retv(&mut self, t: u8, v: Chr) -> R<()> {
        self.nexttype = t;
        self.nextvalue = v;
        Ok(())
    }
    pub(crate) fn note(&mut self, b: i64) {
        self.info |= b;
    }

    /// `lexstart`: handle prefixes, pick the context, read the first token.
    pub(crate) fn lexstart(&mut self) -> R<()> {
        self.prefixes()?;
        self.lexcon = if self.cflags & REG_QUOTE != 0 {
            L_Q
        } else if self.cflags & REG_EXTENDED != 0 {
            L_ERE
        } else {
            L_BRE
        };
        self.nexttype = EMPTY;
        self.next()
    }

    /// `prefixes`: `***?`, `***=`, `***:` and embedded `(?options)`.
    fn prefixes(&mut self) -> R<()> {
        if self.cflags & REG_QUOTE != 0 {
            return Ok(());
        }
        if self.have(4) && self.next3(b'*', b'*', b'*') {
            match self.at(3) {
                c if c == ch(b'?') => return Err(Error::BadPat),
                c if c == ch(b'=') => {
                    self.note(REG_UNONPOSIX);
                    self.cflags |= REG_QUOTE;
                    self.cflags &= !(REG_ADVANCED | REG_EXPANDED | REG_NEWLINE);
                    self.now += 4;
                    return Ok(());
                }
                c if c == ch(b':') => {
                    self.note(REG_UNONPOSIX);
                    self.cflags |= REG_ADVANCED;
                    self.now += 4;
                }
                _ => return Err(Error::BadRpt),
            }
        }
        if self.cflags & REG_ADVANCED != REG_ADVANCED {
            return Ok(());
        }
        if self.have(3) && self.next2(b'(', b'?') && self.ct.isalpha(self.at(2)) {
            self.note(REG_UNONPOSIX);
            self.now += 2;
            while !self.ateos() && self.ct.isalpha(self.at(0)) {
                match self.at(0) as u8 {
                    b'b' => self.cflags &= !(REG_ADVANCED | REG_QUOTE),
                    b'c' => self.cflags &= !REG_ICASE,
                    b'e' => {
                        self.cflags |= REG_EXTENDED;
                        self.cflags &= !(REG_ADVF | REG_QUOTE);
                    }
                    b'i' => self.cflags |= REG_ICASE,
                    b'm' | b'n' => self.cflags |= REG_NEWLINE,
                    b'p' => {
                        self.cflags |= REG_NLSTOP;
                        self.cflags &= !REG_NLANCH;
                    }
                    b'q' => {
                        self.cflags |= REG_QUOTE;
                        self.cflags &= !REG_ADVANCED;
                    }
                    b's' => self.cflags &= !REG_NEWLINE,
                    b't' => self.cflags &= !REG_EXPANDED,
                    b'w' => {
                        self.cflags &= !REG_NLSTOP;
                        self.cflags |= REG_NLANCH;
                    }
                    b'x' => self.cflags |= REG_EXPANDED,
                    _ => return Err(Error::BadOpt),
                }
                self.now += 1;
            }
            if !self.next1(b')') {
                return Err(Error::BadOpt);
            }
            self.now += 1;
            if self.cflags & REG_QUOTE != 0 {
                self.cflags &= !(REG_EXPANDED | REG_NEWLINE);
            }
        }
        Ok(())
    }

    /// `next`: read the next token into `nexttype`/`nextvalue`.
    pub(crate) fn next(&mut self) -> R<()> {
        loop {
            self.lasttype = self.nexttype;
            if self.nexttype == EMPTY && self.cflags & REG_BOSONLY != 0 {
                return self.retv(SBEGIN, 0);
            }
            if self.cflags & REG_EXPANDED != 0
                && matches!(self.lexcon, L_ERE | L_BRE | L_EBND | L_BBND)
            {
                self.skip();
            }
            if self.ateos() {
                return match self.lexcon {
                    L_ERE | L_BRE | L_Q => self.ret(EOS),
                    L_EBND | L_BBND => Err(Error::EBrace),
                    _ => Err(Error::EBrack),
                };
            }
            let c = self.at(0);
            self.now += 1;
            match self.lexcon {
                L_BRE => return self.brenext(c),
                L_ERE => {}
                L_Q => return self.retv(PLAIN, c),
                L_BBND | L_EBND => {
                    return match c {
                        _ if (ch(b'0')..=ch(b'9')).contains(&c) => self.retv(DIGIT, c - ch(b'0')),
                        _ if c == ch(b',') => self.ret(b','),
                        _ if c == ch(b'}') => {
                            if self.lexcon == L_EBND {
                                self.lexcon = L_ERE;
                                if self.cflags & REG_ADVF != 0 && self.next1(b'?') {
                                    self.now += 1;
                                    self.note(REG_UNONPOSIX);
                                    return self.retv(b'}', 0);
                                }
                                self.retv(b'}', 1)
                            } else {
                                Err(Error::BadBr)
                            }
                        }
                        _ if c == ch(b'\\') => {
                            if self.lexcon == L_BBND && self.next1(b'}') {
                                self.now += 1;
                                self.lexcon = L_BRE;
                                self.retv(b'}', 1)
                            } else {
                                Err(Error::BadBr)
                            }
                        }
                        _ => Err(Error::BadBr),
                    };
                }
                L_BRACK => {
                    return match c {
                        _ if c == ch(b']') => {
                            if self.lasttype == b'[' {
                                self.retv(PLAIN, c)
                            } else {
                                self.lexcon = if self.cflags & REG_EXTENDED != 0 {
                                    L_ERE
                                } else {
                                    L_BRE
                                };
                                self.ret(b']')
                            }
                        }
                        _ if c == ch(b'\\') => {
                            self.note(REG_UBBS);
                            if self.cflags & REG_ADVF == 0 {
                                return self.retv(PLAIN, c);
                            }
                            self.note(REG_UNONPOSIX);
                            if self.ateos() {
                                return Err(Error::EEscape);
                            }
                            self.lexescape()?;
                            match self.nexttype {
                                PLAIN | CCLASSS | CCLASSC => Ok(()),
                                _ => Err(Error::EEscape),
                            }
                        }
                        _ if c == ch(b'-') => {
                            if self.lasttype == b'[' || self.next1(b']') {
                                self.retv(PLAIN, c)
                            } else {
                                self.retv(RANGE, c)
                            }
                        }
                        _ if c == ch(b'[') => {
                            if self.ateos() {
                                return Err(Error::EBrack);
                            }
                            let d = self.at(0);
                            self.now += 1;
                            if d == ch(b'.') {
                                self.lexcon = L_CEL;
                                self.ret(COLLEL)
                            } else if d == ch(b'=') {
                                self.lexcon = L_ECL;
                                self.note(REG_ULOCALE);
                                self.ret(ECLASS)
                            } else if d == ch(b':') {
                                self.lexcon = L_CCL;
                                self.note(REG_ULOCALE);
                                self.ret(CCLASS)
                            } else {
                                self.now -= 1;
                                self.retv(PLAIN, c)
                            }
                        }
                        _ => self.retv(PLAIN, c),
                    };
                }
                L_CEL | L_ECL | L_CCL => {
                    let term = match self.lexcon {
                        L_CEL => b'.',
                        L_ECL => b'=',
                        _ => b':',
                    };
                    if c == ch(term) && self.next1(b']') {
                        self.now += 1;
                        self.lexcon = L_BRACK;
                        return self.retv(END, ch(term));
                    }
                    return self.retv(PLAIN, c);
                }
                _ => return Err(Error::Assert),
            }

            // EREs and AREs, except for backslashes.
            match c {
                _ if c == ch(b'|') => return self.ret(b'|'),
                _ if c == ch(b'*') || c == ch(b'+') || c == ch(b'?') => {
                    let t = c as u8;
                    if self.cflags & REG_ADVF != 0 && self.next1(b'?') {
                        self.now += 1;
                        self.note(REG_UNONPOSIX);
                        return self.retv(t, 0);
                    }
                    return self.retv(t, 1);
                }
                _ if c == ch(b'{') => {
                    if self.cflags & REG_EXPANDED != 0 {
                        self.skip();
                    }
                    if self.ateos() || !self.ct.isdigit(self.at(0)) {
                        self.note(REG_UBRACES);
                        self.note(REG_UUNSPEC);
                        return self.retv(PLAIN, c);
                    }
                    self.note(REG_UBOUNDS);
                    self.lexcon = L_EBND;
                    return self.ret(b'{');
                }
                _ if c == ch(b'(') => {
                    if self.cflags & REG_ADVF != 0 && self.next1(b'?') {
                        self.note(REG_UNONPOSIX);
                        self.now += 1;
                        if self.ateos() {
                            return Err(Error::BadRpt);
                        }
                        let d = self.at(0);
                        self.now += 1;
                        match d as u8 {
                            b':' if d < 128 => return self.retv(b'(', 0),
                            b'#' if d < 128 => {
                                while !self.ateos() && self.at(0) != ch(b')') {
                                    self.now += 1;
                                }
                                if !self.ateos() {
                                    self.now += 1;
                                }
                                continue;
                            }
                            b'=' if d < 128 => {
                                self.note(REG_ULOOKAROUND);
                                return self.retv(LACON, LATYPE_AHEAD_POS as Chr);
                            }
                            b'!' if d < 128 => {
                                self.note(REG_ULOOKAROUND);
                                return self.retv(LACON, LATYPE_AHEAD_NEG as Chr);
                            }
                            b'<' if d < 128 => {
                                if self.ateos() {
                                    return Err(Error::BadRpt);
                                }
                                let e = self.at(0);
                                self.now += 1;
                                if e == ch(b'=') {
                                    self.note(REG_ULOOKAROUND);
                                    return self.retv(LACON, LATYPE_BEHIND_POS as Chr);
                                } else if e == ch(b'!') {
                                    self.note(REG_ULOOKAROUND);
                                    return self.retv(LACON, LATYPE_BEHIND_NEG as Chr);
                                }
                                return Err(Error::BadRpt);
                            }
                            _ => return Err(Error::BadRpt),
                        }
                    }
                    return self.retv(b'(', 1);
                }
                _ if c == ch(b')') => {
                    if self.lasttype == b'(' {
                        self.note(REG_UUNSPEC);
                    }
                    return self.retv(b')', c);
                }
                _ if c == ch(b'[') => {
                    if let Some(t) = self.word_bracket() {
                        return self.ret(t);
                    }
                    self.lexcon = L_BRACK;
                    if self.next1(b'^') {
                        self.now += 1;
                        return self.retv(b'[', 0);
                    }
                    return self.retv(b'[', 1);
                }
                _ if c == ch(b'.') => return self.ret(b'.'),
                _ if c == ch(b'^') => return self.ret(b'^'),
                _ if c == ch(b'$') => return self.ret(b'$'),
                _ if c == ch(b'\\') => {
                    if self.ateos() {
                        return Err(Error::EEscape);
                    }
                }
                _ => return self.retv(PLAIN, c),
            }

            // ERE/ARE backslash; backslash already eaten.
            if self.cflags & REG_ADVF == 0 {
                if self.ct.isalnum(self.at(0)) {
                    self.note(REG_UBSALNUM);
                    self.note(REG_UUNSPEC);
                }
                let c = self.at(0);
                self.now += 1;
                return self.retv(PLAIN, c);
            }
            return self.lexescape();
        }
    }

    /// `[[:<:]]` and `[[:>:]]` (after the first `[`).
    fn word_bracket(&mut self) -> Option<u8> {
        if self.have(6)
            && self.at(0) == ch(b'[')
            && self.at(1) == ch(b':')
            && (self.at(2) == ch(b'<') || self.at(2) == ch(b'>'))
            && self.at(3) == ch(b':')
            && self.at(4) == ch(b']')
            && self.at(5) == ch(b']')
        {
            let c = self.at(2) as u8;
            self.now += 6;
            self.note(REG_UNONPOSIX);
            return Some(c);
        }
        None
    }

    /// `lexescape`: an ARE backslash escape (backslash already eaten).
    fn lexescape(&mut self) -> R<()> {
        let c = self.at(0);
        self.now += 1;
        if !(c < 128 && (c as u8).is_ascii_alphanumeric()) {
            return self.retv(PLAIN, c);
        }
        self.note(REG_UNONPOSIX);
        match c as u8 {
            b'a' => {
                let v = self.chrnamed("alert", 0o7);
                self.retv(PLAIN, v)
            }
            b'A' => self.retv(SBEGIN, 0),
            b'b' => self.retv(PLAIN, 0o10),
            b'B' => self.retv(PLAIN, ch(b'\\')),
            b'c' => {
                self.note(REG_UUNPORT);
                if self.ateos() {
                    return Err(Error::EEscape);
                }
                let d = self.at(0);
                self.now += 1;
                self.retv(PLAIN, d & 0o37)
            }
            b'd' => {
                self.note(REG_ULOCALE);
                self.retv(CCLASSS, CC_DIGIT as Chr)
            }
            b'D' => {
                self.note(REG_ULOCALE);
                self.retv(CCLASSC, CC_DIGIT as Chr)
            }
            b'e' => {
                self.note(REG_UUNPORT);
                let v = self.chrnamed("ESC", 0o33);
                self.retv(PLAIN, v)
            }
            b'f' => self.retv(PLAIN, 0o14),
            b'm' => self.ret(b'<'),
            b'M' => self.ret(b'>'),
            b'n' => self.retv(PLAIN, ch(b'\n')),
            b'r' => self.retv(PLAIN, ch(b'\r')),
            b's' => {
                self.note(REG_ULOCALE);
                self.retv(CCLASSS, CC_SPACE as Chr)
            }
            b'S' => {
                self.note(REG_ULOCALE);
                self.retv(CCLASSC, CC_SPACE as Chr)
            }
            b't' => self.retv(PLAIN, ch(b'\t')),
            b'u' | b'U' => {
                let n = if c == ch(b'u') { 4 } else { 8 };
                let v = self.lexdigits(16, n, n)?;
                if v > 0x7ffffffe {
                    return Err(Error::EEscape);
                }
                self.retv(PLAIN, v)
            }
            b'v' => self.retv(PLAIN, 0o13),
            b'w' => {
                self.note(REG_ULOCALE);
                self.retv(CCLASSS, CC_WORD as Chr)
            }
            b'W' => {
                self.note(REG_ULOCALE);
                self.retv(CCLASSC, CC_WORD as Chr)
            }
            b'x' => {
                self.note(REG_UUNPORT);
                let v = self.lexdigits(16, 1, 255)?;
                if v > 0x7ffffffe {
                    return Err(Error::EEscape);
                }
                self.retv(PLAIN, v)
            }
            b'y' => {
                self.note(REG_ULOCALE);
                self.retv(WBDRY, 0)
            }
            b'Y' => {
                self.note(REG_ULOCALE);
                self.retv(NWBDRY, 0)
            }
            b'Z' => self.retv(SEND, 0),
            b'1'..=b'9' => {
                let save = self.now;
                self.now -= 1;
                let v = self.lexdigits(10, 1, 255)?;
                if self.now == save || (v > 0 && v as usize <= self.nsubexp) {
                    self.note(REG_UBACKREF);
                    return self.retv(BACKREF, v);
                }
                self.now = save;
                self.octal()
            }
            b'0' => self.octal(),
            _ => Err(Error::EEscape),
        }
    }

    /// The octal case of `lexescape` (first digit already eaten).
    fn octal(&mut self) -> R<()> {
        self.note(REG_UUNPORT);
        self.now -= 1;
        let mut v = self.lexdigits(8, 1, 3)?;
        if v > 0xff {
            self.now -= 1;
            v >>= 3;
        }
        self.retv(PLAIN, v)
    }

    /// `lexdigits`: up to `maxlen` digits in `base` (overflow wraps).
    fn lexdigits(&mut self, base: u32, minlen: usize, maxlen: usize) -> R<Chr> {
        let mut n: u32 = 0;
        let mut len = 0;
        while len < maxlen && !self.ateos() {
            let c = self.at(0);
            self.now += 1;
            let d = match c {
                0x30..=0x39 => (c - 0x30) as i32,
                0x61..=0x66 => (c - 0x61 + 10) as i32,
                0x41..=0x46 => (c - 0x41 + 10) as i32,
                _ => {
                    self.now -= 1;
                    -1
                }
            };
            let d = if d >= base as i32 {
                self.now -= 1;
                -1
            } else {
                d
            };
            if d < 0 {
                break;
            }
            n = n.wrapping_mul(base).wrapping_add(d as u32);
            len += 1;
        }
        if len < minlen {
            return Err(Error::EEscape);
        }
        Ok(n)
    }

    /// `brenext`: the next BRE token, given its first character.
    fn brenext(&mut self, c: Chr) -> R<()> {
        match c {
            _ if c == ch(b'*') => {
                if matches!(self.lasttype, EMPTY | b'(' | b'^') {
                    return self.retv(PLAIN, c);
                }
                return self.retv(b'*', 1);
            }
            _ if c == ch(b'[') => {
                if let Some(t) = self.word_bracket() {
                    return self.ret(t);
                }
                self.lexcon = L_BRACK;
                if self.next1(b'^') {
                    self.now += 1;
                    return self.retv(b'[', 0);
                }
                return self.retv(b'[', 1);
            }
            _ if c == ch(b'.') => return self.ret(b'.'),
            _ if c == ch(b'^') => {
                if self.lasttype == EMPTY {
                    return self.ret(b'^');
                }
                if self.lasttype == b'(' {
                    self.note(REG_UUNSPEC);
                    return self.ret(b'^');
                }
                return self.retv(PLAIN, c);
            }
            _ if c == ch(b'$') => {
                if self.cflags & REG_EXPANDED != 0 {
                    self.skip();
                }
                if self.ateos() {
                    return self.ret(b'$');
                }
                if self.next2(b'\\', b')') {
                    self.note(REG_UUNSPEC);
                    return self.ret(b'$');
                }
                return self.retv(PLAIN, c);
            }
            _ if c == ch(b'\\') => {}
            _ => return self.retv(PLAIN, c),
        }
        if self.ateos() {
            return Err(Error::EEscape);
        }
        let c = self.at(0);
        self.now += 1;
        match c {
            _ if c == ch(b'{') => {
                self.lexcon = L_BBND;
                self.note(REG_UBOUNDS);
                self.ret(b'{')
            }
            _ if c == ch(b'(') => self.retv(b'(', 1),
            _ if c == ch(b')') => self.retv(b')', c),
            _ if c == ch(b'<') => {
                self.note(REG_UNONPOSIX);
                self.ret(b'<')
            }
            _ if c == ch(b'>') => {
                self.note(REG_UNONPOSIX);
                self.ret(b'>')
            }
            0x31..=0x39 => {
                self.note(REG_UBACKREF);
                self.retv(BACKREF, c - ch(b'0'))
            }
            _ => {
                if self.ct.isalnum(c) {
                    self.note(REG_UBSALNUM);
                    self.note(REG_UUNSPEC);
                }
                self.retv(PLAIN, c)
            }
        }
    }

    /// `skip`: white space and `#` comments in expanded syntax.
    fn skip(&mut self) {
        let start = self.now;
        loop {
            while !self.ateos() && self.ct.isspace(self.at(0)) {
                self.now += 1;
            }
            if self.ateos() || self.at(0) != ch(b'#') {
                break;
            }
            while !self.ateos() && self.at(0) != ch(b'\n') {
                self.now += 1;
            }
        }
        if self.now != start {
            self.note(REG_UNONPOSIX);
        }
    }

    /// `chrnamed`: upstream looks the name up with `element` (which can set
    /// `REG_ULOCALE`) and then, because its `range` call yields no single
    /// chrs, always returns `lastresort`.
    fn chrnamed(&mut self, name: &str, lastresort: Chr) -> Chr {
        let name: Vec<Chr> = name.bytes().map(ch).collect();
        let _ = locale::element(&name, &mut self.info);
        lastresort
    }
}
