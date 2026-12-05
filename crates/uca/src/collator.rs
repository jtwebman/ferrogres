//! ICU collators other than plain root: the attributes a locale's BCP 47 `-u-`
//! keywords (or rule options) set, and tailorings in ICU's rule syntax (CLDR's
//! locale tailorings and `CREATE COLLATION ... rules`) applied over the root
//! collation as ICU's CollationBuilder does: each relation puts its string
//! right after the reset position at the relation's strength.
//!
//! Collation elements here are wide: each root weight `w` is `w << 32`, so a
//! tailoring finds room between any two root weights.
//!
//! Errors are ICU `UErrorCode` names (`u_errorName`), as PostgreSQL reports them.

use crate::{GONE, code_points, step, tables};
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};

const ILLEGAL: &str = "U_ILLEGAL_ARGUMENT_ERROR";
const FORMAT: &str = "U_INVALID_FORMAT_ERROR";

const COMMON_S: u64 = 0x20 << 32;
const COMMON_T: u64 = 0x02 << 32;
/// Weight distance between consecutive tailored strings.
const STEP: u64 = 1 << 20;
/// Primary of DIGIT ZERO; digits 1-9 follow it.
const DIGIT0: u32 = 0x2278;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CaseFirst {
    Off,
    Upper,
    Lower,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ce {
    p: u64,
    s: u64,
    t: u64,
    upper: bool,
}

/// DUCET tertiary weights of uppercase forms (UTS #10 table "Tertiary Weight
/// Assignments": upper, wide, compat, font, circle, square upper).
fn upper_tertiary(t: u32) -> bool {
    matches!(t, 0x08..=0x0C | 0x1D)
}

fn wide(c: u32) -> Ce {
    let t = c & 0x1F;
    Ce {
        p: u64::from(c >> 16) << 32,
        s: u64::from(c >> 5 & 0x7FF) << 32,
        t: u64::from(t) << 32,
        upper: upper_tertiary(t),
    }
}

/// An ICU collator: attributes plus an optional tailoring.
#[derive(Clone, Debug)]
pub struct Collator {
    /// 1-4, 5 = identical
    strength: u8,
    shifted: bool,
    backwards: bool,
    case_level: bool,
    case_first: CaseFirst,
    numeric: bool,
    tailored: HashMap<Vec<u32>, Vec<Ce>>,
    /// every non-empty prefix of a tailored string
    prefixes: HashSet<Vec<u32>>,
}

impl Default for Collator {
    fn default() -> Self {
        Collator {
            strength: 3,
            shifted: false,
            backwards: false,
            case_level: false,
            case_first: CaseFirst::Off,
            numeric: false,
            tailored: HashMap::new(),
            prefixes: HashSet::new(),
        }
    }
}

/// The CLDR tailoring rules of `lang` for collation type `co` (BCP 47 `co`
/// value), falling back to its standard ones; "" for root order.
fn locale_rules(lang: &str, co: Option<&str>) -> &'static str {
    let ty = match co {
        Some("phonebk") => "phonebook",
        Some("trad") => "traditional",
        Some(t) => t,
        None => "standard",
    };
    let find = |ty: &str| {
        tables::TAILORINGS
            .iter()
            .find(|e| e.0 == lang && e.1 == ty)
            .map(|e| e.2)
    };
    find(ty).or_else(|| find("standard")).unwrap_or("")
}

/// A language tag's subtags and its `-u-` keywords (key, value).
struct Tag<'a> {
    lang: String,
    keywords: Vec<(&'a str, String)>,
}

fn parse_tag(tag: &str) -> Tag<'_> {
    let mut it = tag.split('-');
    let lang = it.next().unwrap_or_default().to_ascii_lowercase();
    let mut keywords: Vec<(&str, String)> = Vec::new();
    let mut in_u = false;
    for sub in it {
        if sub.len() == 1 {
            in_u = sub.eq_ignore_ascii_case("u");
        } else if in_u && sub.len() == 2 {
            keywords.push((sub, String::new()));
        } else if in_u && let Some(k) = keywords.last_mut() {
            if !k.1.is_empty() {
                k.1.push('-');
            }
            k.1.push_str(&sub.to_ascii_lowercase());
        }
    }
    Tag { lang, keywords }
}

impl Collator {
    /// Whether this is the plain root collator (`crate::compare` applies).
    fn is_root(&self) -> bool {
        self.strength == 3
            && !self.shifted
            && !self.backwards
            && !self.case_level
            && self.case_first == CaseFirst::Off
            && !self.numeric
            && self.tailored.is_empty()
    }

    /// `ucol_open`: the collator of an ICU locale (a language tag or a legacy
    /// ICU locale ID such as `de@collation=phonebook`).
    pub fn open(locale: &str) -> Result<Collator, &'static str> {
        let tag = canonical(locale)?;
        let t = parse_tag(&tag);
        let co = t
            .keywords
            .iter()
            .find(|k| k.0 == "co")
            .map(|k| k.1.as_str());
        let mut c = Collator::from_rules(locale_rules(&t.lang, co))?;
        for (k, v) in &t.keywords {
            let flag = || match v.as_str() {
                "" | "true" | "yes" => Ok(true),
                "false" | "no" => Ok(false),
                _ => Err(ILLEGAL),
            };
            match *k {
                "ks" => {
                    c.strength = match v.as_str() {
                        "level1" => 1,
                        "level2" => 2,
                        "level3" => 3,
                        "level4" => 4,
                        "identic" => 5,
                        _ => return Err(ILLEGAL),
                    }
                }
                "ka" => {
                    c.shifted = match v.as_str() {
                        "shifted" => true,
                        "noignore" => false,
                        _ => return Err(ILLEGAL),
                    }
                }
                "kf" => {
                    c.case_first = match v.as_str() {
                        "upper" => CaseFirst::Upper,
                        "lower" => CaseFirst::Lower,
                        "false" => CaseFirst::Off,
                        _ => return Err(ILLEGAL),
                    }
                }
                "kb" => c.backwards = flag()?,
                "kc" => c.case_level = flag()?,
                "kn" => c.numeric = flag()?,
                _ => {}
            }
        }
        Ok(c)
    }

    /// The collator PostgreSQL makes for an ICU collation with `rules`
    /// (pg_locale_icu.c make_icu_collator): the locale's own tailoring rules
    /// followed by `rules`, with no attributes but the rules' own.
    pub fn with_rules(locale: &str, rules: &str) -> Result<Collator, &'static str> {
        let tag = canonical(locale)?;
        let t = parse_tag(&tag);
        let co = t
            .keywords
            .iter()
            .find(|k| k.0 == "co")
            .map(|k| k.1.as_str());
        let all = format!("{} {}", locale_rules(&t.lang, co), rules);
        Collator::from_rules(&all)
    }

    /// `ucol_openRules`: root tailored by ICU collation rules.
    pub fn from_rules(rules: &str) -> Result<Collator, &'static str> {
        let mut c = Collator::default();
        if !rules.trim().is_empty() {
            Builder {
                s: rules.chars().collect(),
                i: 0,
                occupied: BTreeSet::new(),
            }
            .run(&mut c)?;
        }
        Ok(c)
    }

    /// Compare under this collator (no tie break).
    pub fn compare(&self, a: &str, b: &str) -> Ordering {
        if a == b {
            return Ordering::Equal;
        }
        if self.is_root() {
            return crate::compare(a, b);
        }
        self.sort_key(a).cmp(&self.sort_key(b))
    }

    /// varstr_cmp under a deterministic collator: ties broken bytewise.
    pub fn compare_bytes(&self, a: &[u8], b: &[u8]) -> Ordering {
        if a == b {
            return Ordering::Equal;
        }
        let (x, y) = (String::from_utf8_lossy(a), String::from_utf8_lossy(b));
        self.compare(&x, &y).then_with(|| a.cmp(b))
    }

    /// The collation elements of `s`: tailored strings, numeric digit runs,
    /// root elements for the rest.
    fn elements(&self, s: &str, out: &mut Vec<Ce>) {
        self.elements_as(s, self.numeric, out)
    }

    fn elements_as(&self, s: &str, numeric: bool, out: &mut Vec<Ce>) {
        let mut cps = Vec::with_capacity(s.len());
        code_points(s, &mut cps);
        if !self.tailored.is_empty() {
            nfd(&mut cps);
        }
        let (mut key, mut tmp) = (Vec::new(), Vec::new());
        let mut i = 0;
        while i < cps.len() {
            if cps[i] == GONE {
                i += 1;
                continue;
            }
            if !self.tailored.is_empty() {
                let mut best = None;
                key.clear();
                for &c in &cps[i..] {
                    key.push(c);
                    if !self.prefixes.contains(&key) {
                        break;
                    }
                    if let Some(ces) = self.tailored.get(&key) {
                        best = Some((ces, key.len()));
                    }
                }
                if let Some((ces, len)) = best {
                    out.extend_from_slice(ces);
                    i += len;
                    continue;
                }
            }
            if numeric && digit(cps[i]).is_some() {
                let mut digits = Vec::new();
                while let Some(d) = cps.get(i).and_then(|&c| digit(c)) {
                    digits.push(d);
                    i += 1;
                }
                let lead = digits.iter().take_while(|&&d| d == 0).count();
                let digits = &digits[lead..];
                // ICU's numeric primaries sort numbers by value in the digit
                // group: the count of significant digits, then the digits
                let base = u64::from(DIGIT0) << 32;
                let ce = |p| Ce {
                    p,
                    s: COMMON_S,
                    t: COMMON_T,
                    upper: false,
                };
                out.push(ce(base + 1 + digits.len() as u64));
                out.extend(digits.iter().map(|&d| ce(base + 1 + u64::from(d))));
                continue;
            }
            tmp.clear();
            i = step(&mut cps, i, &mut key, &mut tmp);
            out.extend(tmp.iter().map(|&c| wide(c)));
        }
    }

    /// A sort key: comparing keys bytewise compares the strings under this
    /// collator, and equal keys mean the collator finds them equal (what
    /// hashing under a nondeterministic collation needs).
    pub fn sort_key(&self, s: &str) -> Vec<u8> {
        let mut ces = Vec::new();
        self.elements(s, &mut ces);
        let var = |p: u64| (0x201..=u64::from(tables::VARIABLE_TOP)).contains(&(p >> 32));
        let (mut l1, mut lc, mut l2, mut l3, mut l4) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut after_var = false;
        for ce in &ces {
            if self.shifted && ce.p != 0 && var(ce.p) {
                l4.push(ce.p);
                after_var = true;
                continue;
            }
            if ce.p != 0 {
                after_var = false;
            } else if after_var && self.shifted {
                continue;
            }
            if ce.p != 0 {
                l1.push(ce.p);
                let upper_first = self.case_first == CaseFirst::Upper;
                lc.push(if ce.upper == upper_first { 1 } else { 2 });
            }
            if ce.p != 0 || ce.s != 0 || ce.t != 0 {
                l4.push(u64::MAX);
            }
            if ce.s != 0 {
                l2.push(ce.s);
            }
            if ce.t != 0 {
                let late = match self.case_first {
                    CaseFirst::Off => false,
                    CaseFirst::Upper => !ce.upper,
                    CaseFirst::Lower => ce.upper,
                };
                l3.push(ce.t + if late { 1 << 40 } else { 0 });
            }
        }
        if self.backwards {
            l2.reverse();
        }
        let mut key = Vec::new();
        let mut level = |ws: &[u64]| {
            for w in ws {
                key.extend_from_slice(&w.to_be_bytes());
            }
            key.extend_from_slice(&[0; 8]);
        };
        level(&l1);
        if self.case_level {
            level(&lc);
        }
        if self.strength >= 2 {
            level(&l2);
        }
        if self.strength >= 3 {
            level(&l3);
        }
        if self.strength >= 4 && self.shifted {
            level(&l4);
        }
        if self.strength == 5 {
            // ponytail: ICU compares the NFD form here; text as given
            key.extend(s.chars().flat_map(|c| (c as u32).to_be_bytes()));
        }
        key
    }
}

/// Canonical decomposition and ordering of (Hangul-decomposed) code points.
/// A tailored collator matches tailored strings in NFD: ICU instead adds
/// the canonically equivalent strings to the tailoring (canonical closure).
// ponytail: a tailored contraction split by a reordered mark doesn't match
// (ICU's discontiguous matching)
fn nfd(cps: &mut Vec<u32>) {
    if cps.iter().all(|&c| c < 0xC0) {
        return;
    }
    let mut out = Vec::with_capacity(cps.len());
    for &c in cps.iter() {
        match tables::DECOMP.binary_search_by_key(&c, |e| e.0) {
            Ok(i) => out.extend_from_slice(tables::DECOMP[i].1),
            Err(_) => out.push(c),
        }
    }
    let mut i = 0;
    while i < out.len() {
        let j = i + out[i..].iter().take_while(|&&c| crate::ccc(c) != 0).count();
        out[i..j].sort_by_key(|&c| crate::ccc(c));
        i = j.max(i + 1);
    }
    *cps = out;
}

/// The value of a decimal digit (general category Nd: shares a primary with
/// an ASCII digit at a plain, wide or font tertiary).
fn digit(c: u32) -> Option<u32> {
    let r = crate::single(c)?;
    if r & 0xFF != 1 {
        return None;
    }
    let ce = tables::CES[(r >> 8) as usize];
    let p = ce >> 16;
    ((DIGIT0..DIGIT0 + 10).contains(&p) && matches!(ce & 0x1F, 2 | 3 | 5)).then(|| p - DIGIT0)
}

/// Parses ICU collation rules into a collator
/// (i18n/collationruleparser.cpp, collationbuilder.cpp).
struct Builder {
    s: Vec<char>,
    i: usize,
    /// last elements of the tailored strings so far, (p, s, t)
    occupied: BTreeSet<(u64, u64, u64)>,
}

/// ICU rule syntax characters: ASCII punctuation must be quoted in strings.
fn syntax_char(c: char) -> bool {
    matches!(c, '\u{21}'..='\u{2F}' | '\u{3A}'..='\u{40}' | '\u{5B}'..='\u{60}' | '\u{7B}'..='\u{7E}')
}

impl Builder {
    fn peek(&self) -> Option<char> {
        self.s.get(self.i).copied()
    }

    fn skip_space(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.i += 1;
            } else if c == '#' {
                while self.peek().is_some_and(|c| c != '\n' && c != '\r') {
                    self.i += 1;
                }
            } else {
                break;
            }
        }
    }

    fn run(&mut self, c: &mut Collator) -> Result<(), &'static str> {
        loop {
            self.skip_space();
            match self.peek() {
                None => return Ok(()),
                Some('&') => {
                    self.i += 1;
                    self.chain(c)?;
                }
                Some('[') => self.option(c)?,
                _ => return Err(FORMAT),
            }
        }
    }

    /// The text of a `[...]`, brackets nested.
    fn bracketed(&mut self) -> Result<String, &'static str> {
        let start = self.i + 1;
        let mut depth = 0;
        while let Some(c) = self.peek() {
            self.i += 1;
            match c {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(self.s[start..self.i - 1].iter().collect());
                    }
                }
                _ => {}
            }
        }
        Err(FORMAT)
    }

    fn option(&mut self, c: &mut Collator) -> Result<(), &'static str> {
        let text = self.bracketed()?;
        let words: Vec<&str> = text.split_whitespace().collect();
        let on = |w: &str| match w {
            "on" => Ok(true),
            "off" => Ok(false),
            _ => Err(FORMAT),
        };
        match words.as_slice() {
            ["strength", v] => {
                c.strength = match *v {
                    "1" => 1,
                    "2" => 2,
                    "3" => 3,
                    "4" => 4,
                    "I" => 5,
                    _ => return Err(FORMAT),
                }
            }
            ["alternate", "shifted"] => c.shifted = true,
            ["alternate", "non-ignorable"] => c.shifted = false,
            ["backwards", "2"] => c.backwards = true,
            ["caseLevel", v] => c.case_level = on(v)?,
            ["numericOrdering", v] => c.numeric = on(v)?,
            ["caseFirst", "upper"] => c.case_first = CaseFirst::Upper,
            ["caseFirst", "lower"] => c.case_first = CaseFirst::Lower,
            ["caseFirst", "off"] => c.case_first = CaseFirst::Off,
            // ponytail: accepted without effect (normalization is a no-op on
            // FCD text; maxVariable stays punct; no script reordering/imports)
            ["normalization" | "hiraganaQ", v] => {
                on(v)?;
            }
            [
                "maxVariable" | "reorder" | "import" | "suppressContractions" | "optimize",
                ..,
            ] => {}
            _ => return Err(FORMAT),
        }
        Ok(())
    }

    /// A string of the rules: literal characters, quoted text, escapes.
    fn string(&mut self) -> Result<Vec<u32>, &'static str> {
        self.skip_space();
        let mut out = String::new();
        while let Some(c) = self.peek() {
            if c == '\'' {
                self.i += 1;
                if self.peek() == Some('\'') {
                    out.push('\'');
                    self.i += 1;
                    continue;
                }
                loop {
                    match self.peek() {
                        None => return Err(FORMAT),
                        Some('\'') if self.s.get(self.i + 1) == Some(&'\'') => {
                            out.push('\'');
                            self.i += 2;
                        }
                        Some('\'') => {
                            self.i += 1;
                            break;
                        }
                        Some(q) => {
                            out.push(q);
                            self.i += 1;
                        }
                    }
                }
            } else if c == '\\' {
                self.i += 1;
                let n = match self.peek() {
                    Some('u') => 4,
                    Some('U') => 8,
                    Some(e) => {
                        out.push(e);
                        self.i += 1;
                        continue;
                    }
                    None => return Err(FORMAT),
                };
                let hex: String = self.s.iter().skip(self.i + 1).take(n).collect();
                let ch = u32::from_str_radix(&hex, 16)
                    .ok()
                    .filter(|_| hex.len() == n)
                    .and_then(char::from_u32)
                    .ok_or(FORMAT)?;
                out.push(ch);
                self.i += 1 + n;
            } else if c.is_whitespace() || syntax_char(c) {
                break;
            } else {
                out.push(c);
                self.i += 1;
            }
        }
        if out.is_empty() {
            return Err(FORMAT);
        }
        let mut cps = Vec::new();
        code_points(&out, &mut cps);
        nfd(&mut cps);
        Ok(cps)
    }

    fn ces_of(c: &Collator, cps: &[u32]) -> Vec<Ce> {
        let s: String = cps.iter().filter_map(|&x| char::from_u32(x)).collect();
        let mut v = Vec::new();
        c.elements_as(&s, false, &mut v);
        v
    }

    /// A reset and the relations chained to it.
    fn chain(&mut self, c: &mut Collator) -> Result<(), &'static str> {
        self.skip_space();
        let mut before = 0;
        if self.peek() == Some('[') {
            let text = self.bracketed()?;
            before = match text.split_whitespace().collect::<Vec<_>>().as_slice() {
                ["before", "1"] => 1,
                ["before", "2"] => 2,
                ["before", "3"] => 3,
                _ => return Err(FORMAT), // ponytail: no special reset positions
            };
        }
        let reset = self.string()?;
        let mut pos = Self::ces_of(c, &reset);
        let Some(last) = pos.last_mut() else {
            return Err(FORMAT);
        };
        // just below the reset at that level (above every root weight below it)
        match before {
            1 => {
                *last = Ce {
                    p: last.p - (1 << 31),
                    s: COMMON_S,
                    t: COMMON_T,
                    upper: false,
                }
            }
            2 => {
                last.s -= 1 << 31;
                last.t = COMMON_T;
            }
            3 => last.t -= 1 << 31,
            _ => {}
        }
        loop {
            self.skip_space();
            let strength = match self.peek() {
                Some('<') => {
                    let mut n = 0;
                    while self.peek() == Some('<') && n < 4 {
                        self.i += 1;
                        n += 1;
                    }
                    n
                }
                Some('=') => {
                    self.i += 1;
                    5
                }
                _ => return Ok(()),
            };
            let star = self.peek() == Some('*');
            if star {
                self.i += 1;
            }
            let mut text = self.string()?;
            self.skip_space();
            if !star && self.peek() == Some('|') {
                // ponytail: prefix context dropped
                self.i += 1;
                text = self.string()?;
                self.skip_space();
            }
            let mut ext = Vec::new();
            if !star && self.peek() == Some('/') {
                self.i += 1;
                ext = Self::ces_of(c, &self.string()?);
            }
            let items: Vec<Vec<u32>> = if star {
                text.iter().map(|&x| vec![x]).collect()
            } else {
                vec![text]
            };
            for item in items {
                let mut ces = pos.clone();
                if strength <= 3 {
                    let last = ces.last_mut().unwrap();
                    *last = self.after(*last, strength);
                }
                pos = ces.clone();
                let upper = Self::ces_of(&Collator::default(), &item)
                    .iter()
                    .any(|e| e.upper);
                if let Some(l) = ces.last_mut() {
                    l.upper = upper;
                    self.occupied.insert((l.p, l.s, l.t));
                }
                ces.extend_from_slice(&ext);
                for n in 1..=item.len() {
                    c.prefixes.insert(item[..n].to_vec());
                }
                c.tailored.insert(item, ces);
            }
        }
    }

    /// The element right after `x` at `strength`: before the next root
    /// weight and before anything tailored after `x` earlier.
    fn after(&self, x: Ce, strength: u8) -> Ce {
        let gap = |lo: u64, next: Option<u64>| {
            let hi = ((lo >> 32) + 1) << 32;
            let hi = next.map_or(hi, |n| n.min(hi));
            lo + STEP.min((hi - lo) / 2)
        };
        match strength {
            1 => Ce {
                p: gap(
                    x.p,
                    self.occupied.range((x.p + 1, 0, 0)..).next().map(|e| e.0),
                ),
                s: COMMON_S,
                t: COMMON_T,
                upper: false,
            },
            2 => Ce {
                s: gap(
                    x.s,
                    (self.occupied.range((x.p, x.s + 1, 0)..).next())
                        .filter(|e| e.0 == x.p)
                        .map(|e| e.1),
                ),
                t: COMMON_T,
                ..x
            },
            _ => Ce {
                t: gap(
                    x.t,
                    (self.occupied.range((x.p, x.s, x.t + 1)..).next())
                        .filter(|e| e.0 == x.p && e.1 == x.s)
                        .map(|e| e.2),
                ),
                ..x
            },
        }
    }
}

/// Legacy ICU keyword names and values and their BCP 47 forms
/// (uloc_toLanguageTag's keyword mapping; "yes" is the implied "true").
fn bcp47_keyword(k: &str, v: &str) -> Option<(&'static str, String)> {
    let key = match k.to_ascii_lowercase().as_str() {
        "collation" => "co",
        "colstrength" => "ks",
        "colalternate" => "ka",
        "colbackwards" => "kb",
        "colcaselevel" => "kc",
        "colcasefirst" => "kf",
        "colnormalization" => "kk",
        "colnumeric" => "kn",
        "colhiraganaquaternary" => "kh",
        "colreorder" => "kr",
        "maxvariable" => "kv",
        "calendar" => "ca",
        "currency" => "cu",
        "numbers" => "nu",
        _ => return None,
    };
    let v = v.to_ascii_lowercase();
    let val = match v.as_str() {
        "yes" | "true" => "",
        "no" => "false",
        "primary" => "level1",
        "secondary" => "level2",
        "tertiary" => "level3",
        "quaternary" => "level4",
        "identical" => "identic",
        "non-ignorable" => "noignore",
        "phonebook" => "phonebk",
        "traditional" => "trad",
        "dictionary" => "dict",
        "gb2312han" => "gb2312",
        v if v.len() >= 3 && v.len() <= 8 && v.bytes().all(|b| b.is_ascii_alphanumeric()) => v,
        _ => return None,
    };
    Some((key, val.to_string()))
}

/// `uloc_toLanguageTag` (strict): the BCP 47 form of an ICU locale name.
pub fn language_tag(loc: &str) -> Result<String, &'static str> {
    to_tag(loc, true)
}

/// Not strict: keywords with no BCP 47 form are dropped (as `ucol_open`
/// ignores them).
fn to_tag(loc: &str, strict: bool) -> Result<String, &'static str> {
    let (base, kw) = match loc.split_once('@') {
        Some((b, k)) => (b, Some(k)),
        None => (loc, None),
    };
    let base = base.split('.').next().unwrap_or_default();
    let mut subs: Vec<String> = Vec::new();
    let mut ext = false;
    for (n, s) in base.split(['_', '-']).filter(|s| !s.is_empty()).enumerate() {
        if !s.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(ILLEGAL);
        }
        ext |= n > 0 && s.len() == 1;
        subs.push(match (n, s.len()) {
            _ if ext => s.to_ascii_lowercase(),
            (0, _) => {
                if s.eq_ignore_ascii_case("root") {
                    "und".into()
                } else {
                    s.to_ascii_lowercase()
                }
            }
            (_, 2) if s.bytes().all(|b| b.is_ascii_alphabetic()) => s.to_ascii_uppercase(),
            (_, 4) if s.bytes().all(|b| b.is_ascii_alphabetic()) => {
                let l = s.to_ascii_lowercase();
                l[..1].to_ascii_uppercase() + &l[1..]
            }
            _ => s.to_ascii_lowercase(),
        });
    }
    if subs.is_empty() {
        subs.push("und".into());
    }
    // -u- keywords (of the tag and the legacy @ form) in key order, "true"
    // implied
    let mut keys: Vec<(String, String)> = Vec::new();
    if let Some(u) = subs.iter().position(|s| s == "u") {
        let end =
            (subs[u + 1..].iter().position(|s| s.len() == 1)).map_or(subs.len(), |e| u + 1 + e);
        for sub in subs.drain(u..end).skip(1) {
            match keys.last_mut() {
                Some(k) if sub.len() > 2 => {
                    if !k.1.is_empty() {
                        k.1.push('-');
                    }
                    k.1.push_str(&sub);
                }
                _ => keys.push((sub, String::new())),
            }
        }
    }
    for item in kw.unwrap_or_default().split(';').filter(|s| !s.is_empty()) {
        let kv = item.split_once('=');
        match kv.and_then(|(k, v)| bcp47_keyword(k.trim(), v.trim())) {
            Some((k, v)) => keys.push((k.to_string(), v)),
            None if strict => return Err(ILLEGAL),
            None => {}
        }
    }
    keys.sort();
    let mut tag = subs.join("-");
    if !keys.is_empty() {
        tag.push_str("-u");
        for (k, v) in keys {
            tag.push('-');
            tag.push_str(&k);
            if !v.is_empty() && v != "true" {
                tag.push('-');
                tag.push_str(&v);
            }
        }
    }
    Ok(tag)
}

/// The language tag ICU would open for `locale` (legacy IDs converted).
fn canonical(locale: &str) -> Result<String, &'static str> {
    if locale.contains('@') || locale.contains('_') || locale.is_empty() {
        to_tag(locale, false)
    } else {
        Ok(locale.to_string())
    }
}

/// `uloc_getLanguage`: the language subtag ("" for root).
pub fn language_of(locale: &str) -> String {
    let base = locale.split('@').next().unwrap_or_default();
    let l = base.split(['_', '-']).next().unwrap_or_default();
    let l = l.to_ascii_lowercase();
    if l == "root" { String::new() } else { l }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lt(c: &Collator, a: &str, b: &str) -> bool {
        c.compare(a, b) == Ordering::Less
    }

    #[test]
    fn tags() {
        assert_eq!(language_tag("").unwrap(), "und");
        assert_eq!(
            language_tag("@colCaseFirst=lower").unwrap(),
            "und-u-kf-lower"
        );
        assert_eq!(
            language_tag("@colStrength=primary;colCaseLevel=yes").unwrap(),
            "und-u-kc-ks-level1"
        );
        assert_eq!(language_tag("@colNumeric=lower").unwrap(), "und-u-kn-lower");
        assert_eq!(
            language_tag("de@collation=phonebook").unwrap(),
            "de-u-co-phonebk"
        );
        assert_eq!(language_tag("en_US").unwrap(), "en-US");
        assert_eq!(
            language_tag("nonsense-nowhere").unwrap(),
            "nonsense-nowhere"
        );
        assert!(language_tag("@colStrength=primary;nonsense=yes").is_err());
        assert_eq!(language_tag("en-u-ks-level1").unwrap(), "en-u-ks-level1");
        assert_eq!(
            language_tag("und-u-ks-level1-kc").unwrap(),
            "und-u-kc-ks-level1"
        );
        assert_eq!(language_tag("und-u-kn-true").unwrap(), "und-u-kn");
        assert!(Collator::open("@colStrength=primary;nonsense=yes").is_ok());
    }

    #[test]
    fn attributes() {
        let o = |l| Collator::open(l).unwrap();
        assert!(lt(&o("sv"), "bbc", "äbc"));
        assert!(lt(&o("und"), "äbc", "bbc"));
        assert!(lt(&o("tr"), "hıj", "hij"));
        assert!(lt(&o("de-u-co-phonebk"), "Götz", "Goldmann"));
        assert!(lt(&o("und-u-kf-upper"), "Z", "z"));
        assert!(lt(&o("und-u-ka-shifted"), "deanza", "de-luge"));
        assert!(lt(&o("und-u-kn"), "A-21", "A-123"));
        assert!(lt(&o("und-u-kb"), "côte", "coté"));
        assert!(lt(&o("und-u-kc-ks-level1"), "aaá", "AAA"));
        assert_eq!(o("und-u-ks-level2").compare("abc", "ABC"), Ordering::Equal);
        assert_eq!(
            o("und-u-kc-ks-level1").compare("cote", "côté"),
            Ordering::Equal
        );
        assert!(Collator::open("und-u-kn-lower").is_err());
        let r = Collator::from_rules("&a < g").unwrap();
        assert!(lt(&r, "apple", "green") && lt(&r, "green", "bird"));
        assert!(lt(&r, "Abernathy", "green"));
        let s1 = Collator::from_rules("[strength 1]").unwrap();
        assert_eq!(s1.compare("a", "à"), Ordering::Equal);
        assert!(Collator::from_rules("!!wrong!!").is_err());
        let v = Collator::from_rules("&V << w <<< W").unwrap();
        assert!(lt(&v, "v", "w") && lt(&v, "w", "W") && lt(&v, "W", "x"));
    }
}
