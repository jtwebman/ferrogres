//! Character sets and classification; matches src/backend/regex/regc_cvec.c,
//! regc_locale.c and the C-locale branches of regc_pg_locale.c.

use crate::{Chr, Error, R};

// enum char_classes (regguts.h)
pub const CC_ALNUM: usize = 0;
pub const CC_ALPHA: usize = 1;
pub const CC_ASCII: usize = 2;
pub const CC_BLANK: usize = 3;
pub const CC_CNTRL: usize = 4;
pub const CC_DIGIT: usize = 5;
pub const CC_GRAPH: usize = 6;
pub const CC_LOWER: usize = 7;
pub const CC_PRINT: usize = 8;
pub const CC_PUNCT: usize = 9;
pub const CC_SPACE: usize = 10;
pub const CC_UPPER: usize = 11;
pub const CC_XDIGIT: usize = 12;
pub const CC_WORD: usize = 13;
pub const NUM_CCLASSES: usize = 14;

const CLASS_NAMES: [&str; NUM_CCLASSES] = [
    "alnum", "alpha", "ascii", "blank", "cntrl", "digit", "graph", "lower", "print", "punct",
    "space", "upper", "xdigit", "word",
];

/// A set of characters: single chrs and inclusive ranges, plus the
/// locale class it stands for (`cclasscode`, -1 if none).
#[derive(Clone, Debug, Default)]
pub(crate) struct Cvec {
    pub chrs: Vec<Chr>,
    pub ranges: Vec<(Chr, Chr)>,
    pub cclasscode: i32,
}

impl Cvec {
    fn new() -> Cvec {
        Cvec {
            chrs: Vec::new(),
            ranges: Vec::new(),
            cclasscode: -1,
        }
    }
}

/// Per-collation character classification (`regc_pg_locale.c`'s
/// `regc_wc_*`): `is(CC_*, c)` for the classes alnum, alpha, digit, graph,
/// lower, print, punct, space, upper and word, plus case conversion.
/// `c_locale` restricts class probing to ASCII, as `ctype_is_c`.
#[derive(Clone, Copy)]
pub struct Ctype {
    pub is: fn(usize, Chr) -> bool,
    pub upper: fn(Chr) -> Chr,
    pub lower: fn(Chr) -> Chr,
    pub c_locale: bool,
}

impl PartialEq for Ctype {
    fn eq(&self, o: &Ctype) -> bool {
        self.c_locale == o.c_locale
            && self.is as usize == o.is as usize
            && self.upper as usize == o.upper as usize
            && self.lower as usize == o.lower as usize
    }
}

// C-locale ctype (pg_locale_c.h pg_char_properties): ASCII only.
fn c_is(cls: usize, c: Chr) -> bool {
    let Some(b) = (c <= 127).then_some(c as u8) else {
        return false;
    };
    match cls {
        CC_DIGIT => b.is_ascii_digit(),
        CC_ALPHA => b.is_ascii_alphabetic(),
        CC_ALNUM => b.is_ascii_alphanumeric(),
        CC_WORD => b == b'_' || b.is_ascii_alphanumeric(),
        CC_UPPER => b.is_ascii_uppercase(),
        CC_LOWER => b.is_ascii_lowercase(),
        CC_GRAPH => b.is_ascii_graphic(),
        CC_PRINT => (0x20..=0x7e).contains(&b),
        CC_PUNCT => b.is_ascii_punctuation(),
        CC_SPACE => b == b' ' || (9..=13).contains(&b),
        _ => false,
    }
}
fn c_upper(c: Chr) -> Chr {
    if c <= 127 {
        (c as u8).to_ascii_uppercase() as Chr
    } else {
        c
    }
}
fn c_lower(c: Chr) -> Chr {
    if c <= 127 {
        (c as u8).to_ascii_lowercase() as Chr
    } else {
        c
    }
}

impl Ctype {
    /// The C locale.
    pub const C: Ctype = Ctype {
        is: c_is,
        upper: c_upper,
        lower: c_lower,
        c_locale: true,
    };
    pub(crate) fn isdigit(&self, c: Chr) -> bool {
        (self.is)(CC_DIGIT, c)
    }
    pub(crate) fn isalpha(&self, c: Chr) -> bool {
        (self.is)(CC_ALPHA, c)
    }
    pub(crate) fn isalnum(&self, c: Chr) -> bool {
        (self.is)(CC_ALNUM, c)
    }
    pub(crate) fn isspace(&self, c: Chr) -> bool {
        (self.is)(CC_SPACE, c)
    }
}

impl Default for Ctype {
    fn default() -> Ctype {
        Ctype::C
    }
}

/// ASCII character names for `[.name.]` (regc_locale.c `cnames`).
const CNAMES: &[(&str, u8)] = &[
    ("NUL", 0),
    ("SOH", 1),
    ("STX", 2),
    ("ETX", 3),
    ("EOT", 4),
    ("ENQ", 5),
    ("ACK", 6),
    ("BEL", 7),
    ("alert", 7),
    ("BS", 8),
    ("backspace", 8),
    ("HT", 9),
    ("tab", 9),
    ("LF", 10),
    ("newline", 10),
    ("VT", 11),
    ("vertical-tab", 11),
    ("FF", 12),
    ("form-feed", 12),
    ("CR", 13),
    ("carriage-return", 13),
    ("SO", 14),
    ("SI", 15),
    ("DLE", 16),
    ("DC1", 17),
    ("DC2", 18),
    ("DC3", 19),
    ("DC4", 20),
    ("NAK", 21),
    ("SYN", 22),
    ("ETB", 23),
    ("CAN", 24),
    ("EM", 25),
    ("SUB", 26),
    ("ESC", 27),
    ("IS4", 28),
    ("FS", 28),
    ("IS3", 29),
    ("GS", 29),
    ("IS2", 30),
    ("RS", 30),
    ("IS1", 31),
    ("US", 31),
    ("space", b' '),
    ("exclamation-mark", b'!'),
    ("quotation-mark", b'"'),
    ("number-sign", b'#'),
    ("dollar-sign", b'$'),
    ("percent-sign", b'%'),
    ("ampersand", b'&'),
    ("apostrophe", b'\''),
    ("left-parenthesis", b'('),
    ("right-parenthesis", b')'),
    ("asterisk", b'*'),
    ("plus-sign", b'+'),
    ("comma", b','),
    ("hyphen", b'-'),
    ("hyphen-minus", b'-'),
    ("period", b'.'),
    ("full-stop", b'.'),
    ("slash", b'/'),
    ("solidus", b'/'),
    ("zero", b'0'),
    ("one", b'1'),
    ("two", b'2'),
    ("three", b'3'),
    ("four", b'4'),
    ("five", b'5'),
    ("six", b'6'),
    ("seven", b'7'),
    ("eight", b'8'),
    ("nine", b'9'),
    ("colon", b':'),
    ("semicolon", b';'),
    ("less-than-sign", b'<'),
    ("equals-sign", b'='),
    ("greater-than-sign", b'>'),
    ("question-mark", b'?'),
    ("commercial-at", b'@'),
    ("left-square-bracket", b'['),
    ("backslash", b'\\'),
    ("reverse-solidus", b'\\'),
    ("right-square-bracket", b']'),
    ("circumflex", b'^'),
    ("circumflex-accent", b'^'),
    ("underscore", b'_'),
    ("low-line", b'_'),
    ("grave-accent", b'`'),
    ("left-brace", b'{'),
    ("left-curly-bracket", b'{'),
    ("vertical-line", b'|'),
    ("right-brace", b'}'),
    ("right-curly-bracket", b'}'),
    ("tilde", b'~'),
    ("DEL", 127),
];

fn name_eq(name: &str, s: &[Chr]) -> bool {
    name.len() == s.len() && name.bytes().zip(s).all(|(b, &c)| b as Chr == c)
}

/// `element`: map a collating-element name to its character. Multi-char
/// names set `REG_ULOCALE` in `info`.
pub(crate) fn element(name: &[Chr], info: &mut i64) -> R<Chr> {
    if name.len() == 1 {
        return Ok(name[0]);
    }
    *info |= crate::REG_ULOCALE;
    CNAMES
        .iter()
        .find(|(n, _)| name_eq(n, name))
        .map(|&(_, c)| c as Chr)
        .ok_or(Error::ECollate)
}

/// `range`: the characters `a..=b`, with case counterparts if `cases`.
pub(crate) fn range(ct: &Ctype, a: Chr, b: Chr, cases: bool) -> R<Cvec> {
    if a > b {
        return Err(Error::ERange);
    }
    let mut cv = Cvec::new();
    cv.ranges.push((a, b));
    if !cases {
        return Ok(cv);
    }
    // Upstream caps the added chrs at 100000 (REG_ETOOBIG beyond).
    let limit = (b - a + 1).min(100000) as usize;
    for c in a..=b {
        for cc in [(ct.lower)(c), (ct.upper)(c)] {
            if cc != c && (cc < a || b < cc) {
                if cv.chrs.len() >= limit {
                    return Err(Error::ETooBig);
                }
                cv.chrs.push(cc);
            }
        }
    }
    Ok(cv)
}

/// `eclass`: an equivalence class (just the character itself, or its
/// cases; with `REG_FAKE`, `x` stands for `[xy]`).
pub(crate) fn eclass(ct: &Ctype, c: Chr, cases: bool, fake: bool) -> Cvec {
    if fake && c == b'x' as Chr {
        let mut cv = Cvec::new();
        cv.chrs.extend([b'x' as Chr, b'y' as Chr]);
        if cases {
            cv.chrs.extend([b'X' as Chr, b'Y' as Chr]);
        }
        return cv;
    }
    if cases {
        return allcases(ct, c);
    }
    let mut cv = Cvec::new();
    cv.chrs.push(c);
    cv
}

/// `lookupcclass`.
pub(crate) fn lookupcclass(name: &[Chr]) -> R<usize> {
    CLASS_NAMES
        .iter()
        .position(|n| name_eq(n, name))
        .ok_or(Error::ECtype)
}

/// `regc_ctype_get_cache`: probe the class up to `MAX_SIMPLE_CHR` (ASCII
/// for the C locale, which then needs no `cclasscode`).
fn probe(ct: &Ctype, cls: usize) -> Cvec {
    let mut cv = Cvec::new();
    let max = if ct.c_locale {
        127
    } else {
        crate::color::MAX_SIMPLE_CHR
    };
    if !ct.c_locale {
        cv.cclasscode = cls as i32;
    }
    let mut n = 0;
    let mut c = 0;
    let store = |cv: &mut Cvec, start: Chr, n: Chr| {
        if n > 1 {
            cv.ranges.push((start, start + n - 1));
        } else {
            cv.chrs.push(start);
        }
    };
    while c <= max {
        if (ct.is)(cls, c) {
            n += 1;
        } else if n > 0 {
            store(&mut cv, c - n, n);
            n = 0;
        }
        c += 1;
    }
    if n > 0 {
        store(&mut cv, c - n, n);
    }
    cv
}

/// `cclasscvec`: the characters of a class (upper/lower become alpha when
/// case-insensitive).
pub(crate) fn cclasscvec(ct: &Ctype, mut cls: usize, cases: bool) -> Cvec {
    if cases && (cls == CC_LOWER || cls == CC_UPPER) {
        cls = CC_ALPHA;
    }
    let mut cv = Cvec::new();
    match cls {
        CC_PRINT | CC_ALNUM | CC_ALPHA | CC_WORD | CC_DIGIT | CC_PUNCT | CC_SPACE | CC_LOWER
        | CC_UPPER | CC_GRAPH => return probe(ct, cls),
        CC_ASCII => cv.ranges.push((0, 0x7f)),
        CC_BLANK => cv.chrs.extend([b'\t' as Chr, b' ' as Chr]),
        CC_CNTRL => cv.ranges.extend([(0, 0x1f), (0x7f, 0x9f)]),
        CC_XDIGIT => cv.ranges.extend([
            (b'0' as Chr, b'9' as Chr),
            (b'a' as Chr, b'f' as Chr),
            (b'A' as Chr, b'F' as Chr),
        ]),
        _ => unreachable!(),
    }
    cv
}

/// `allcases`: a character and its case counterpart.
pub(crate) fn allcases(ct: &Ctype, c: Chr) -> Cvec {
    let (lc, uc) = ((ct.lower)(c), (ct.upper)(c));
    let mut cv = Cvec::new();
    cv.chrs.push(lc);
    if lc != uc {
        cv.chrs.push(uc);
    }
    cv
}

/// `casecmp` (equality only).
pub(crate) fn caseeq(ct: &Ctype, x: &[Chr], y: &[Chr]) -> bool {
    x.iter()
        .zip(y)
        .all(|(&a, &b)| a == b || (ct.lower)(a) == (ct.lower)(b))
}
