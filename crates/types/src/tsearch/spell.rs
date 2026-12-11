//! Ispell/MySpell/Hunspell dictionaries (spell.c, regis.c).

use std::path::Path;

use errors::{PgError, error, sqlstate};

use super::dict::{DataFile, TsLexeme};
use super::*;
use crate::Result;

const FF_COMPOUNDONLY: u32 = 0x01;
const FF_COMPOUNDBEGIN: u32 = 0x02;
const FF_COMPOUNDMIDDLE: u32 = 0x04;
const FF_COMPOUNDLAST: u32 = 0x08;
const FF_COMPOUNDFLAG: u32 = FF_COMPOUNDBEGIN | FF_COMPOUNDMIDDLE | FF_COMPOUNDLAST;
const FF_COMPOUNDFLAGMASK: u32 = 0x0f;
const FF_COMPOUNDPERMITFLAG: u32 = 0x10;
const FF_COMPOUNDFORBIDFLAG: u32 = 0x20;
const FF_CROSSPRODUCT: u32 = 0x40;
const FF_SUFFIX: u8 = 1;
const FF_PREFIX: u8 = 0;
const MAX_NORM: usize = 1024;
const MAXNORMLEN: usize = 256;
const FLAGNUM_MAXSIZE: i64 = 1 << 16;
/// `BUFSIZ` on macOS (field truncation in the affix parsers).
const BUFSIZ: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum FlagMode {
    #[default]
    Char,
    Long,
    Num,
}

fn cfg_err(m: &'static str) -> PgError {
    PgError::new(
        errors::Severity::Error,
        sqlstate::CONFIG_FILE_ERROR,
        m,
        vec![],
    )
}

fn at(s: &[u8], i: usize) -> u8 {
    s.get(i).copied().unwrap_or(0)
}

/// C `strtol(s, &end, 10)`: (value, chars consumed, overflow).
fn strtol(s: &[u8]) -> (i64, usize, bool) {
    let mut i = 0;
    while crate::is_space(at(s, i)) {
        i += 1;
    }
    let neg = match at(s, i) {
        b'-' => {
            i += 1;
            true
        }
        b'+' => {
            i += 1;
            false
        }
        _ => false,
    };
    let st = i;
    let mut v: i64 = 0;
    let mut over = false;
    while at(s, i).is_ascii_digit() {
        match v
            .checked_mul(10)
            .and_then(|x| x.checked_add((s[i] - b'0') as i64))
        {
            Some(x) => v = x,
            None => over = true,
        }
        i += 1;
    }
    if i == st {
        return (0, 0, false);
    }
    (if neg { -v } else { v }, i, over)
}

/// A regis pattern (regis.c): a fixed-length sequence of character sets.
#[derive(Clone, Debug)]
struct Regis {
    issuffix: bool,
    /// (is "one of", characters)
    nodes: Vec<(bool, Vec<u8>)>,
}

/// `RS_isRegis`.
fn rs_is_regis(s: &[u8]) -> bool {
    const WAIT: u8 = 4;
    const ONEOF: u8 = 1;
    const ONEOF_IN: u8 = 2;
    const NONEOF: u8 = 3;
    let mut state = WAIT;
    let mut i = 0;
    while i < s.len() && s[i] != 0 {
        let c = &s[i..];
        match state {
            WAIT => {
                if t_isalpha(c) {
                } else if c[0] == b'[' {
                    state = ONEOF;
                } else {
                    return false;
                }
            }
            ONEOF => {
                if c[0] == b'^' {
                    state = NONEOF;
                } else if t_isalpha(c) {
                    state = ONEOF_IN;
                } else {
                    return false;
                }
            }
            _ => {
                if t_isalpha(c) {
                } else if c[0] == b']' {
                    state = WAIT;
                } else {
                    return false;
                }
            }
        }
        i += mblen_at(s, i).max(1);
    }
    state == WAIT
}

/// `RS_compile` (the pattern passed `RS_isRegis`).
fn rs_compile(issuffix: bool, s: &[u8]) -> Regis {
    let mut nodes: Vec<(bool, Vec<u8>)> = Vec::new();
    let mut state = 4u8;
    let mut i = 0;
    while i < s.len() {
        let l = mblen_at(s, i).max(1);
        let ch = &s[i..i + l];
        match state {
            4 => {
                if t_isalpha(ch) {
                    nodes.push((true, ch.to_vec()));
                } else {
                    nodes.push((true, Vec::new()));
                    state = 1;
                }
            }
            1 => {
                if ch[0] == b'^' {
                    nodes.last_mut().unwrap().0 = false;
                    state = 3;
                } else {
                    nodes.last_mut().unwrap().1 = ch.to_vec();
                    state = 2;
                }
            }
            _ => {
                if t_isalpha(ch) {
                    nodes.last_mut().unwrap().1.extend_from_slice(ch);
                } else {
                    state = 4;
                }
            }
        }
        i += l;
    }
    Regis { issuffix, nodes }
}

/// `mb_strchr`.
fn mb_strchr(s: &[u8], c: &[u8]) -> bool {
    let cl = mblen_at(c, 0).max(1);
    let mut i = 0;
    while i < s.len() {
        let pl = mblen_at(s, i).max(1);
        if pl == cl && s[i..i + pl] == c[..cl.min(c.len())] {
            return true;
        }
        i += pl;
    }
    false
}

impl Regis {
    /// `RS_execute`.
    fn execute(&self, s: &[u8]) -> bool {
        let len = crate::mbstrlen(s, false);
        let nchar = self.nodes.len();
        if len < nchar {
            return false;
        }
        let mut i = 0;
        if self.issuffix {
            for _ in 0..len - nchar {
                i += mblen_at(s, i).max(1);
            }
        }
        for (oneof, data) in &self.nodes {
            let c = &s[i.min(s.len())..];
            if mb_strchr(data, c) != *oneof {
                return false;
            }
            i += mblen_at(s, i).max(1);
        }
        true
    }
}

enum AffixCheck {
    Simple,
    Regis(Regis),
    Regex(Box<regex::Regex>),
}

/// `AFFIX`.
struct Affix {
    flag: Vec<u8>,
    typ: u8,
    flagflags: u32,
    find: Vec<u8>,
    repl: Vec<u8>,
    check: AffixCheck,
}

/// `SPNodeData`.
struct SpNodeData {
    val: u8,
    isword: bool,
    compoundflag: u32,
    affix: usize,
    node: Option<Box<SpNode>>,
}

struct SpNode {
    data: Vec<SpNodeData>,
}

/// `AffixNodeData`.
struct AffixNodeData {
    val: u8,
    /// Indexes into `affixes`.
    aff: Vec<usize>,
    node: Option<Box<AffixNode>>,
}

struct AffixNode {
    isvoid: bool,
    data: Vec<AffixNodeData>,
}

/// `CMPDAffix`.
struct CmpdAffix {
    affix: Vec<u8>,
    issuffix: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FlagKey {
    S(Vec<u8>),
    N(u32),
}

fn cmp_flag(a: &FlagKey, b: &FlagKey) -> i32 {
    match (a, b) {
        (FlagKey::N(x), FlagKey::N(y)) => x.cmp(y) as i32,
        (FlagKey::S(x), FlagKey::S(y)) => x.cmp(y) as i32,
        _ => 0,
    }
}

/// `SPELL` during the build.
struct Spell {
    word: Vec<u8>,
    flag: Vec<u8>,
    affix: usize,
}

/// `IspellDict`.
#[derive(Default)]
pub struct IspellDict {
    affixes: Vec<Affix>,
    suffix: Option<Box<AffixNode>>,
    prefix: Option<Box<AffixNode>>,
    dictionary: Option<Box<SpNode>>,
    affix_data: Vec<Option<Vec<u8>>>,
    use_flag_aliases: bool,
    compound_affix: Option<Vec<CmpdAffix>>,
    usecompound: bool,
    flag_mode: FlagMode,
    compound_flags: Vec<(FlagKey, u32)>,
    /// Interim compound flag strings (before the flag mode is final).
    compound_raw: Vec<(Vec<u8>, u32)>,
    spell: Vec<Spell>,
}

impl std::fmt::Debug for IspellDict {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("IspellDict")
    }
}

fn parse_numeric_flag(s: &[u8]) -> Result<u32> {
    let (i, n, over) = strtol(s);
    if n == 0 || over {
        return Err(error!(
            sqlstate::CONFIG_FILE_ERROR,
            "invalid affix flag \"%s\"",
            lossy(s)
        ));
    }
    if !(0..=FLAGNUM_MAXSIZE).contains(&i) {
        return Err(error!(
            sqlstate::CONFIG_FILE_ERROR,
            "affix flag \"%s\" is out of range",
            lossy(s)
        ));
    }
    Ok(i as u32)
}

/// `cpstrdup` of a C string: up to the first NUL.
fn cstr(s: &[u8]) -> &[u8] {
    &s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())]
}

/// `findchar`.
fn findchar(s: &[u8], c: u8) -> Option<usize> {
    let mut i = 0;
    while i < s.len() && s[i] != 0 {
        if s[i] == c {
            return Some(i);
        }
        i += mblen_at(s, i).max(1);
    }
    None
}

/// `get_nextfield`.
fn get_nextfield(s: &[u8], p: &mut usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut avail = BUFSIZ;
    let mut inmask = false;
    while at(s, *p) != 0 {
        let clen = mblen_at(s, *p).max(1);
        let c = s[*p];
        if !inmask {
            if c == b'#' {
                return None;
            } else if !crate::is_space(c) {
                if clen < avail {
                    out.extend_from_slice(&s[*p..*p + clen]);
                    avail -= clen;
                }
                inmask = true;
            }
        } else if crate::is_space(c) {
            return Some(out);
        } else if clen < avail {
            out.extend_from_slice(&s[*p..*p + clen]);
            avail -= clen;
        }
        *p += clen;
    }
    if inmask { Some(out) } else { None }
}

/// `parse_ooaffentry`: (fields read, [type, flag, find, repl, mask]).
fn parse_ooaffentry(s: &[u8]) -> (usize, [Vec<u8>; 5]) {
    let mut f: [Vec<u8>; 5] = Default::default();
    let mut n = 0;
    let mut p = 0;
    while at(s, p) != 0 && n < 5 {
        match get_nextfield(s, &mut p) {
            Some(v) => {
                f[n] = v;
                n += 1;
            }
            None => break,
        }
    }
    (n, f)
}

/// An ispell affix entry: (mask, find, repl).
type AffEntry = (Vec<u8>, Vec<u8>, Vec<u8>);

/// `parse_affentry` (ispell format): (mask, find, repl) if valid.
fn parse_affentry(s: &[u8]) -> Result<Option<AffEntry>> {
    const WAIT_MASK: u8 = 0;
    const INMASK: u8 = 1;
    const WAIT_FIND: u8 = 2;
    const INFIND: u8 = 3;
    const WAIT_REPL: u8 = 4;
    const INREPL: u8 = 5;
    let (mut mask, mut find, mut repl) = (Vec::new(), Vec::new(), Vec::new());
    let mut state = WAIT_MASK;
    let mut i = 0;
    let push = |v: &mut Vec<u8>, ch: &[u8]| {
        if v.len() + ch.len() < BUFSIZ {
            v.extend_from_slice(ch);
        }
    };
    let syntax = || cfg_err("syntax error");
    while at(s, i) != 0 {
        let clen = mblen_at(s, i).max(1);
        let ch = &s[i..i + clen];
        let c = s[i];
        match state {
            WAIT_MASK => {
                if c == b'#' {
                    return Ok(None);
                } else if !crate::is_space(c) {
                    push(&mut mask, ch);
                    state = INMASK;
                }
            }
            INMASK => {
                if c == b'>' {
                    state = WAIT_FIND;
                } else if !crate::is_space(c) {
                    push(&mut mask, ch);
                }
            }
            WAIT_FIND => {
                if c == b'-' {
                    state = INFIND;
                } else if t_isalpha(ch) || c == b'\'' {
                    push(&mut repl, ch);
                    state = INREPL;
                } else if !crate::is_space(c) {
                    return Err(syntax());
                }
            }
            INFIND => {
                if c == b',' {
                    state = WAIT_REPL;
                } else if t_isalpha(ch) {
                    push(&mut find, ch);
                } else if !crate::is_space(c) {
                    return Err(syntax());
                }
            }
            WAIT_REPL => {
                if c == b'-' {
                    break;
                } else if t_isalpha(ch) {
                    push(&mut repl, ch);
                    state = INREPL;
                } else if !crate::is_space(c) {
                    return Err(syntax());
                }
            }
            _ => {
                if c == b'#' {
                    break;
                } else if t_isalpha(ch) {
                    push(&mut repl, ch);
                } else if !crate::is_space(c) {
                    return Err(syntax());
                }
            }
        }
        i += clen;
    }
    if !mask.is_empty() && (!find.is_empty() || !repl.is_empty()) {
        Ok(Some((mask, find, repl)))
    } else {
        Ok(None)
    }
}

/// `strbcmp`: compare from the end.
fn strbcmp(a: &[u8], b: &[u8]) -> i32 {
    let (mut l1, mut l2) = (a.len() as isize - 1, b.len() as isize - 1);
    while l1 >= 0 && l2 >= 0 {
        let (x, y) = (a[l1 as usize], b[l2 as usize]);
        if x < y {
            return -1;
        }
        if x > y {
            return 1;
        }
        l1 -= 1;
        l2 -= 1;
    }
    if l1 < l2 {
        -1
    } else if l1 > l2 {
        1
    } else {
        0
    }
}

/// `strbncmp`.
fn strbncmp(a: &[u8], b: &[u8], count: usize) -> i32 {
    let (mut l1, mut l2) = (a.len() as isize - 1, b.len() as isize - 1);
    let mut l = count as isize;
    while l1 >= 0 && l2 >= 0 && l > 0 {
        let (x, y) = (a[l1 as usize], b[l2 as usize]);
        if x < y {
            return -1;
        }
        if x > y {
            return 1;
        }
        l1 -= 1;
        l2 -= 1;
        l -= 1;
    }
    if l == 0 {
        return 0;
    }
    if l1 < l2 {
        -1
    } else if l1 > l2 {
        1
    } else {
        0
    }
}

/// `GETWCHAR`.
fn getwchar(w: &[u8], n: usize, typ: u8) -> u8 {
    if typ == FF_PREFIX {
        w[n]
    } else {
        w[w.len() - 1 - n]
    }
}

impl IspellDict {
    /// `getNextFlagFromString`.
    fn next_flag(&self, s: &[u8], p: &mut usize) -> Result<Vec<u8>> {
        let sbuf = *p;
        let mut out = Vec::new();
        let mut maxstep = if self.flag_mode == FlagMode::Long {
            2
        } else {
            1
        };
        while at(s, *p) != 0 {
            match self.flag_mode {
                FlagMode::Long | FlagMode::Char => {
                    let clen = mblen_at(s, *p).max(1);
                    out.extend_from_slice(&s[*p..*p + clen]);
                    *p += clen;
                    maxstep -= 1;
                    if maxstep == 0 {
                        break;
                    }
                }
                FlagMode::Num => {
                    let rest = &s[*p..];
                    let (v, n, over) = strtol(rest);
                    if n == 0 || over {
                        return Err(error!(
                            sqlstate::CONFIG_FILE_ERROR,
                            "invalid affix flag \"%s\"",
                            lossy(cstr(rest))
                        ));
                    }
                    if !(0..=FLAGNUM_MAXSIZE).contains(&v) {
                        return Err(error!(
                            sqlstate::CONFIG_FILE_ERROR,
                            "affix flag \"%s\" is out of range",
                            lossy(cstr(rest))
                        ));
                    }
                    out.extend_from_slice(v.to_string().as_bytes());
                    *p += n;
                    let mut met_comma = false;
                    while at(s, *p) != 0 {
                        let c = s[*p];
                        if c.is_ascii_digit() {
                            if !met_comma {
                                return Err(error!(
                                    sqlstate::CONFIG_FILE_ERROR,
                                    "invalid affix flag \"%s\"",
                                    lossy(cstr(&s[*p..]))
                                ));
                            }
                            break;
                        } else if c == b',' {
                            if met_comma {
                                return Err(error!(
                                    sqlstate::CONFIG_FILE_ERROR,
                                    "invalid affix flag \"%s\"",
                                    lossy(cstr(&s[*p..]))
                                ));
                            }
                            met_comma = true;
                        } else if !crate::is_space(c) {
                            return Err(error!(
                                sqlstate::CONFIG_FILE_ERROR,
                                "invalid character in affix flag \"%s\"",
                                lossy(cstr(&s[*p..]))
                            ));
                        }
                        *p += mblen_at(s, *p).max(1);
                    }
                    break;
                }
            }
        }
        if self.flag_mode == FlagMode::Long && maxstep > 0 {
            return Err(error!(
                sqlstate::CONFIG_FILE_ERROR,
                "invalid affix flag \"%s\" with \"long\" flag value",
                lossy(cstr(&s[sbuf..]))
            ));
        }
        Ok(out)
    }

    /// `IsAffixFlagInUse`.
    fn flag_in_use(&self, affix: usize, flag: &[u8]) -> Result<bool> {
        if flag.is_empty() {
            return Ok(true);
        }
        let set = self.affix_data[affix].clone().unwrap_or_default();
        let mut p = 0;
        while at(&set, p) != 0 {
            if self.next_flag(&set, &mut p)? == flag {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `NIImportDictionary`.
    pub fn import_dictionary(&mut self, path: &Path) -> Result<()> {
        let f = DataFile::open(path, "dict")?;
        for line in &f.lines {
            let mut word = line.clone();
            let mut flag = Vec::new();
            if let Some(s) = findchar(&word, b'/') {
                let mut i = s + 1;
                while i < word.len() {
                    let c = word[i];
                    if mblen(c) == 1 && (0x20..0x7f).contains(&c) && !crate::is_space(c) {
                        flag.push(c);
                        i += 1;
                    } else {
                        break;
                    }
                }
                word.truncate(s);
            }
            let mut i = 0;
            while i < word.len() {
                if crate::is_space(word[i]) {
                    word.truncate(i);
                    break;
                }
                i += mblen_at(&word, i).max(1);
            }
            self.spell.push(Spell {
                word: str_tolower(&word),
                flag,
                affix: 0,
            });
        }
        Ok(())
    }

    /// `FindWord`.
    fn find_word(&self, word: &[u8], affixflag: &[u8], flag: u32) -> Result<bool> {
        let flag = flag & FF_COMPOUNDFLAGMASK;
        let mut node = self.dictionary.as_deref();
        let mut i = 0;
        while let Some(n) = node {
            if i >= word.len() {
                break;
            }
            let c = word[i];
            let Ok(k) = n.data.binary_search_by(|d| d.val.cmp(&c)) else {
                break;
            };
            let d = &n.data[k];
            if i + 1 == word.len() && d.isword {
                if flag == 0 {
                    if d.compoundflag & FF_COMPOUNDONLY != 0 {
                        return Ok(false);
                    }
                } else if flag & d.compoundflag == 0 {
                    return Ok(false);
                }
                if self.flag_in_use(d.affix, affixflag)? {
                    return Ok(true);
                }
            }
            node = d.node.as_deref();
            i += 1;
        }
        Ok(false)
    }

    /// `NIAddAffix`.
    fn add_affix(
        &mut self,
        flag: &[u8],
        flagflags: u32,
        mask: &[u8],
        find: &[u8],
        repl: &[u8],
        typ: u8,
    ) -> Result<()> {
        let check = if mask == b"." || mask.is_empty() {
            AffixCheck::Simple
        } else if rs_is_regis(mask) {
            AffixCheck::Regis(rs_compile(typ == FF_SUFFIX, mask))
        } else {
            let mut t = Vec::new();
            if typ == FF_SUFFIX {
                t.extend_from_slice(mask);
                t.push(b'$');
            } else {
                t.push(b'^');
                t.extend_from_slice(mask);
            }
            let w: Vec<u32> = String::from_utf8_lossy(&t)
                .chars()
                .map(|c| c as u32)
                .collect();
            match regex::Regex::new(&w, regex::REG_ADVANCED | regex::REG_NOSUB) {
                Ok(r) => AffixCheck::Regex(Box::new(r)),
                Err(e) => {
                    let mut m = e.message().to_string();
                    m.truncate(99);
                    return Err(error!(
                        sqlstate::INVALID_REGULAR_EXPRESSION,
                        "invalid regular expression: %s", m
                    ));
                }
            }
        };
        let mut flagflags = flagflags & 0x7f;
        if (flagflags & FF_COMPOUNDONLY != 0 || flagflags & FF_COMPOUNDPERMITFLAG != 0)
            && flagflags & FF_COMPOUNDFLAG == 0
        {
            flagflags |= FF_COMPOUNDFLAG;
        }
        self.affixes.push(Affix {
            flag: flag.to_vec(),
            typ,
            flagflags,
            find: find.to_vec(),
            repl: repl.to_vec(),
            check,
        });
        Ok(())
    }

    /// `addCompoundAffixFlagValue`.
    fn add_compound_flag(&mut self, s: &[u8], val: u32) -> Result<()> {
        let mut i = 0;
        while at(s, i) != 0 && crate::is_space(s[i]) {
            i += mblen_at(s, i).max(1);
        }
        if at(s, i) == 0 {
            return Err(cfg_err("syntax error"));
        }
        let mut f = Vec::new();
        while at(s, i) != 0 && !crate::is_space(s[i]) && s[i] != b'\n' {
            let clen = mblen_at(s, i).max(1);
            if f.len() + clen < BUFSIZ {
                f.extend_from_slice(&s[i..i + clen]);
            }
            i += clen;
        }
        self.compound_raw.push((f, val));
        self.usecompound = true;
        Ok(())
    }

    /// `finalizeCompoundAffixFlags`.
    fn finalize_compound_flags(&mut self) -> Result<()> {
        for (s, v) in std::mem::take(&mut self.compound_raw) {
            let k = if self.flag_mode == FlagMode::Num {
                FlagKey::N(parse_numeric_flag(&s)?)
            } else {
                FlagKey::S(s)
            };
            self.compound_flags.push((k, v));
        }
        Ok(())
    }

    /// `getCompoundAffixFlagValue`.
    fn compound_flag_value(&self, s: &[u8]) -> Result<u32> {
        if self.compound_flags.is_empty() {
            return Ok(0);
        }
        let mut flag = 0;
        let mut p = 0;
        while at(s, p) != 0 {
            let f = self.next_flag(s, &mut p)?;
            let key = if self.flag_mode == FlagMode::Num {
                FlagKey::N(parse_numeric_flag(&f)?)
            } else {
                FlagKey::S(f)
            };
            if let Some(i) = c_bsearch(&self.compound_flags, |x| cmp_flag(&key, &x.0)) {
                flag |= self.compound_flags[i].1;
            }
        }
        Ok(flag)
    }

    /// `getAffixFlagSet`.
    fn affix_flag_set(&self, s: &[u8]) -> Result<Vec<u8>> {
        if self.use_flag_aliases && !s.is_empty() {
            let (cur, n, over) = strtol(s);
            if n == 0 || over {
                return Err(error!(
                    sqlstate::CONFIG_FILE_ERROR,
                    "invalid affix alias \"%s\"",
                    lossy(s)
                ));
            }
            let nad = self.affix_data.len() as i64;
            if cur > 0 && cur < nad {
                return match &self.affix_data[cur as usize] {
                    Some(v) => Ok(v.clone()),
                    None => Err(error!(
                        sqlstate::CONFIG_FILE_ERROR,
                        "invalid affix alias \"%s\"",
                        lossy(s)
                    )),
                };
            } else if cur > nad {
                return Err(error!(
                    sqlstate::CONFIG_FILE_ERROR,
                    "invalid affix alias \"%s\"",
                    lossy(s)
                ));
            }
            Ok(Vec::new())
        } else {
            Ok(s.to_vec())
        }
    }

    /// `NIImportOOAffixes`.
    fn import_oo_affixes(&mut self, path: &Path) -> Result<()> {
        self.usecompound = false;
        self.use_flag_aliases = false;
        self.flag_mode = FlagMode::Char;
        let f = DataFile::open(path, "affix")?;
        let skip = |l: &[u8]| l.is_empty() || crate::is_space(l[0]) || l[0] == b'#';
        for (n, l) in f.lines.iter().enumerate() {
            if skip(l) {
                continue;
            }
            let r = (|| -> Result<()> {
                for (k, v) in [
                    ("COMPOUNDFLAG", FF_COMPOUNDFLAG),
                    ("COMPOUNDBEGIN", FF_COMPOUNDBEGIN),
                    ("COMPOUNDLAST", FF_COMPOUNDLAST),
                    ("COMPOUNDEND", FF_COMPOUNDLAST),
                    ("COMPOUNDMIDDLE", FF_COMPOUNDMIDDLE),
                    ("ONLYINCOMPOUND", FF_COMPOUNDONLY),
                    ("COMPOUNDPERMITFLAG", FF_COMPOUNDPERMITFLAG),
                    ("COMPOUNDFORBIDFLAG", FF_COMPOUNDFORBIDFLAG),
                ] {
                    if l.starts_with(k.as_bytes()) {
                        return self.add_compound_flag(&l[k.len()..], v);
                    }
                }
                if l.starts_with(b"FLAG") {
                    let mut s = 4;
                    while at(l, s) != 0 && crate::is_space(l[s]) {
                        s += mblen_at(l, s).max(1);
                    }
                    if at(l, s) != 0 {
                        let r = &l[s..];
                        if r.starts_with(b"long") {
                            self.flag_mode = FlagMode::Long;
                        } else if r.starts_with(b"num") {
                            self.flag_mode = FlagMode::Num;
                        } else if !r.starts_with(b"default") {
                            return Err(cfg_err(
                                "Ispell dictionary supports only \"default\", \"long\", and \"num\" flag values",
                            ));
                        }
                    }
                }
                Ok(())
            })();
            r.map_err(|e| f.context(n, e))?;
        }
        self.finalize_compound_flags()?;
        if self.compound_flags.len() > 1 {
            pg_qsort(&mut self.compound_flags, &mut |a, b| cmp_flag(&a.0, &b.0));
        }
        let mut naffix: i64 = 0;
        let mut curaffix: i64 = 0;
        let mut is_suffix = false;
        let mut flagflags: u32 = 0;
        for (n, l) in f.lines.iter().enumerate() {
            if skip(l) {
                continue;
            }
            let r = (|| -> Result<()> {
                let (fields, [typ, sflag, find, repl, mask]) = parse_ooaffentry(l);
                let ptype = str_tolower(&typ);
                if ptype.starts_with(b"af") {
                    if !self.use_flag_aliases {
                        self.use_flag_aliases = true;
                        naffix = strtol(&sflag).0 as i32 as i64;
                        if naffix <= 0 {
                            return Err(cfg_err("invalid number of flag vector aliases"));
                        }
                        naffix += 1;
                        self.affix_data = vec![None; naffix as usize];
                        self.affix_data[0] = Some(Vec::new());
                        curaffix = 1;
                    } else if curaffix < naffix {
                        self.affix_data[curaffix as usize] = Some(sflag);
                        curaffix += 1;
                    } else {
                        return Err(error!(
                            sqlstate::CONFIG_FILE_ERROR,
                            "number of aliases exceeds specified number %d",
                            (naffix - 1) as i32
                        ));
                    }
                    return Ok(());
                }
                if fields < 4 || (!ptype.starts_with(b"sfx") && !ptype.starts_with(b"pfx")) {
                    return Ok(());
                }
                let sl = sflag.len();
                if sl == 0
                    || (sl > 1 && self.flag_mode == FlagMode::Char)
                    || (sl > 2 && self.flag_mode == FlagMode::Long)
                {
                    return Ok(());
                }
                if fields == 4 {
                    is_suffix = ptype.starts_with(b"sfx");
                    flagflags = if t_iseq(&find, b'y') || t_iseq(&find, b'Y') {
                        FF_CROSSPRODUCT
                    } else {
                        0
                    };
                    return Ok(());
                }
                let mut aflg = 0;
                if let Some(slash) = repl.iter().position(|&c| c == b'/') {
                    let set = self.affix_flag_set(&repl[slash + 1..])?;
                    aflg |= self.compound_flag_value(&set)?;
                }
                let mut prepl = str_tolower(&repl);
                if let Some(slash) = prepl.iter().position(|&c| c == b'/') {
                    prepl.truncate(slash);
                }
                let mut pfind = str_tolower(&find);
                let pmask = str_tolower(&mask);
                if t_iseq(&find, b'0') {
                    pfind.clear();
                }
                if t_iseq(&repl, b'0') {
                    prepl.clear();
                }
                self.add_affix(
                    &sflag,
                    flagflags | aflg,
                    &pmask,
                    &pfind,
                    &prepl,
                    if is_suffix { FF_SUFFIX } else { FF_PREFIX },
                )
            })();
            r.map_err(|e| f.context(n, e))?;
        }
        if self.use_flag_aliases && curaffix != naffix {
            return Err(error!(
                sqlstate::CONFIG_FILE_ERROR,
                "number of aliases is less than specified number %d",
                (naffix - 1) as i32
            ));
        }
        Ok(())
    }

    /// `NIImportAffixes`.
    pub fn import_affixes(&mut self, path: &Path) -> Result<()> {
        let f = DataFile::open(path, "affix")?;
        self.usecompound = false;
        self.use_flag_aliases = false;
        self.flag_mode = FlagMode::Char;
        let mut flag: Vec<u8> = Vec::new();
        let (mut suffixes, mut prefixes, mut oldformat) = (false, false, false);
        let mut flagflags: u32 = 0;
        for (n, recoded) in f.lines.iter().enumerate() {
            enum Next {
                Line,
                NewFormat,
            }
            let r = (|| -> Result<Next> {
                let pstr = str_tolower(recoded);
                if t_iseq(&pstr, b'#') || t_iseq(&pstr, b'\n') {
                    return Ok(Next::Line);
                }
                if pstr.starts_with(b"compoundwords")
                    && let Some(mut s) = recoded.iter().position(|&c| c == b'l' || c == b'L')
                {
                    while at(recoded, s) != 0 && !crate::is_space(recoded[s]) {
                        s += mblen_at(recoded, s).max(1);
                    }
                    while at(recoded, s) != 0 && crate::is_space(recoded[s]) {
                        s += mblen_at(recoded, s).max(1);
                    }
                    if at(recoded, s) != 0 && mblen(recoded[s]) == 1 {
                        self.add_compound_flag(&recoded[s..], FF_COMPOUNDFLAG)?;
                        self.usecompound = true;
                    }
                    oldformat = true;
                    return Ok(Next::Line);
                }
                if pstr.starts_with(b"suffixes") {
                    suffixes = true;
                    prefixes = false;
                    oldformat = true;
                    return Ok(Next::Line);
                }
                if pstr.starts_with(b"prefixes") {
                    suffixes = false;
                    prefixes = true;
                    oldformat = true;
                    return Ok(Next::Line);
                }
                if pstr.starts_with(b"flag") {
                    let mut s = 4;
                    flagflags = 0;
                    while at(recoded, s) != 0 && crate::is_space(recoded[s]) {
                        s += mblen_at(recoded, s).max(1);
                    }
                    if at(recoded, s) == b'*' {
                        flagflags |= FF_CROSSPRODUCT;
                        s += 1;
                    } else if at(recoded, s) == b'~' {
                        flagflags |= FF_COMPOUNDONLY;
                        s += 1;
                    }
                    if at(recoded, s) == b'\\' {
                        s += 1;
                    }
                    if at(recoded, s) != 0 && mblen(recoded[s]) == 1 {
                        flag = vec![recoded[s]];
                        s += 1;
                        let c = at(recoded, s);
                        if c == 0 || c == b'#' || c == b'\n' || c == b':' || crate::is_space(c) {
                            oldformat = true;
                            return Ok(Next::Line);
                        }
                    }
                    return Ok(Next::NewFormat);
                }
                if recoded.starts_with(b"COMPOUNDFLAG")
                    || recoded.starts_with(b"COMPOUNDMIN")
                    || recoded.starts_with(b"PFX")
                    || recoded.starts_with(b"SFX")
                {
                    return Ok(Next::NewFormat);
                }
                if !suffixes && !prefixes {
                    return Ok(Next::Line);
                }
                let Some((mask, find, repl)) = parse_affentry(&pstr)? else {
                    return Ok(Next::Line);
                };
                self.add_affix(
                    &flag,
                    flagflags,
                    &mask,
                    &find,
                    &repl,
                    if suffixes { FF_SUFFIX } else { FF_PREFIX },
                )?;
                Ok(Next::Line)
            })();
            match r.map_err(|e| f.context(n, e))? {
                Next::Line => {}
                Next::NewFormat => {
                    if oldformat {
                        return Err(f.context(
                            n,
                            cfg_err("affix file contains both old-style and new-style commands"),
                        ));
                    }
                    return self.import_oo_affixes(path);
                }
            }
        }
        self.finalize_compound_flags()
    }

    /// `MergeAffix`.
    fn merge_affix(&mut self, a1: usize, a2: usize) -> usize {
        let s1 = self.affix_data[a1].clone().unwrap_or_default();
        let s2 = self.affix_data[a2].clone().unwrap_or_default();
        if s1.is_empty() {
            return a2;
        } else if s2.is_empty() {
            return a1;
        }
        let mut p = s1;
        if self.flag_mode == FlagMode::Num {
            p.push(b',');
        }
        p.extend_from_slice(&s2);
        self.affix_data.push(Some(p));
        self.affix_data.len() - 1
    }

    /// `makeCompoundFlags`.
    fn make_compound_flags(&self, affix: usize) -> Result<u32> {
        let s = self.affix_data[affix].clone().unwrap_or_default();
        Ok(self.compound_flag_value(&s)? & FF_COMPOUNDFLAGMASK)
    }

    /// `mkSPNode`.
    fn mk_spnode(&mut self, low: usize, high: usize, level: usize) -> Result<Option<Box<SpNode>>> {
        let mut nchar = 0;
        let mut lastchar = 0u8;
        for i in low..high {
            let w = &self.spell[i].word;
            if w.len() > level && lastchar != w[level] {
                nchar += 1;
                lastchar = w[level];
            }
        }
        if nchar == 0 {
            return Ok(None);
        }
        let mut data: Vec<SpNodeData> = Vec::with_capacity(nchar);
        let new_data = || SpNodeData {
            val: 0,
            isword: false,
            compoundflag: 0,
            affix: 0,
            node: None,
        };
        data.push(new_data());
        let mut lastchar = 0u8;
        let mut lownew = low;
        for i in low..high {
            let wl = self.spell[i].word.len();
            if wl <= level {
                continue;
            }
            let ch = self.spell[i].word[level];
            if lastchar != ch {
                if lastchar != 0 {
                    let child = self.mk_spnode(lownew, i, level + 1)?;
                    data.last_mut().unwrap().node = child;
                    lownew = i;
                    data.push(new_data());
                }
                lastchar = ch;
            }
            let sp_affix = self.spell[i].affix;
            let d = data.last_mut().unwrap();
            d.val = ch;
            if wl == level + 1 {
                let mut clear_compound_only = false;
                let (isword, daffix, dcf) = (d.isword, d.affix, d.compoundflag);
                let new_affix = if isword && daffix != sp_affix {
                    clear_compound_only =
                        FF_COMPOUNDONLY & dcf & self.make_compound_flags(sp_affix)? == 0;
                    self.merge_affix(daffix, sp_affix)
                } else {
                    sp_affix
                };
                let mut cf = self.make_compound_flags(new_affix)?;
                if cf & FF_COMPOUNDONLY != 0 && cf & FF_COMPOUNDFLAG == 0 {
                    cf |= FF_COMPOUNDFLAG;
                }
                if clear_compound_only {
                    cf &= !FF_COMPOUNDONLY;
                }
                let d = data.last_mut().unwrap();
                d.affix = new_affix;
                d.isword = true;
                d.compoundflag = cf & 0x0f;
            }
        }
        let child = self.mk_spnode(lownew, high, level + 1)?;
        data.last_mut().unwrap().node = child;
        Ok(Some(Box::new(SpNode { data })))
    }

    /// `NISortDictionary`.
    pub fn sort_dictionary(&mut self) -> Result<()> {
        if self.use_flag_aliases {
            let nad = self.affix_data.len() as i64;
            for i in 0..self.spell.len() {
                let f = &self.spell[i].flag;
                let cur = if !f.is_empty() {
                    let (v, n, over) = strtol(f);
                    let bad = || {
                        error!(
                            sqlstate::CONFIG_FILE_ERROR,
                            "invalid affix alias \"%s\"",
                            lossy(f)
                        )
                    };
                    if n == 0 || over {
                        return Err(bad());
                    }
                    if v < 0 || v >= nad {
                        return Err(bad());
                    }
                    let e = at(f, n);
                    if e != 0 && !e.is_ascii_digit() && !crate::is_space(e) {
                        return Err(bad());
                    }
                    v as usize
                } else {
                    0
                };
                self.spell[i].affix = cur;
            }
        } else {
            pg_qsort(&mut self.spell, &mut |a, b| a.flag.cmp(&b.flag) as i32);
            let mut data: Vec<Option<Vec<u8>>> = Vec::new();
            for i in 0..self.spell.len() {
                if i == 0 || data.last().unwrap().as_deref() != Some(&self.spell[i].flag[..]) {
                    data.push(Some(self.spell[i].flag.clone()));
                }
                self.spell[i].affix = data.len() - 1;
            }
            self.affix_data = data;
        }
        pg_qsort(&mut self.spell, &mut |a, b| a.word.cmp(&b.word) as i32);
        let n = self.spell.len();
        self.dictionary = self.mk_spnode(0, n, 0)?;
        Ok(())
    }

    /// `mkANode`.
    fn mk_anode(&self, low: usize, high: usize, level: usize, typ: u8) -> Option<Box<AffixNode>> {
        let gc = |i: usize| getwchar(&self.affixes[i].repl, level, typ);
        let mut nchar = 0;
        let mut lastchar = 0u8;
        for i in low..high {
            if self.affixes[i].repl.len() > level && lastchar != gc(i) {
                nchar += 1;
                lastchar = gc(i);
            }
        }
        if nchar == 0 {
            return None;
        }
        let mut data: Vec<AffixNodeData> = vec![AffixNodeData {
            val: 0,
            aff: Vec::new(),
            node: None,
        }];
        let mut aff: Vec<usize> = Vec::new();
        let mut lastchar = 0u8;
        let mut lownew = low;
        for i in low..high {
            if self.affixes[i].repl.len() <= level {
                continue;
            }
            if lastchar != gc(i) {
                if lastchar != 0 {
                    let d = data.last_mut().unwrap();
                    d.node = self.mk_anode(lownew, i, level + 1, typ);
                    if !aff.is_empty() {
                        d.aff = std::mem::take(&mut aff);
                    }
                    data.push(AffixNodeData {
                        val: 0,
                        aff: Vec::new(),
                        node: None,
                    });
                    lownew = i;
                }
                lastchar = gc(i);
            }
            data.last_mut().unwrap().val = gc(i);
            if self.affixes[i].repl.len() == level + 1 {
                aff.push(i);
            }
        }
        let d = data.last_mut().unwrap();
        d.node = self.mk_anode(lownew, high, level + 1, typ);
        if !aff.is_empty() {
            d.aff = aff;
        }
        Some(Box::new(AffixNode {
            isvoid: false,
            data,
        }))
    }

    /// `mkVoidAffix`.
    fn mk_void_affix(&mut self, issuffix: bool, startsuffix: usize) {
        let (start, end) = if issuffix {
            (startsuffix, self.affixes.len())
        } else {
            (0, startsuffix)
        };
        let aff: Vec<usize> = (start..end)
            .filter(|&i| self.affixes[i].repl.is_empty())
            .collect();
        let old = if issuffix {
            self.suffix.take()
        } else {
            self.prefix.take()
        };
        let node = Some(Box::new(AffixNode {
            isvoid: true,
            data: vec![AffixNodeData {
                val: 0,
                aff,
                node: old,
            }],
        }));
        if issuffix {
            self.suffix = node;
        } else {
            self.prefix = node;
        }
    }

    /// `isAffixInUse`.
    fn affix_in_use(&self, flag: &[u8]) -> Result<bool> {
        for i in 0..self.affix_data.len() {
            if self.flag_in_use(i, flag)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `NISortAffixes`.
    pub fn sort_affixes(&mut self) -> Result<()> {
        if self.affixes.is_empty() {
            return Ok(());
        }
        if self.affixes.len() > 1 {
            pg_qsort(&mut self.affixes, &mut |a, b| {
                if a.typ < b.typ {
                    -1
                } else if a.typ > b.typ {
                    1
                } else if a.typ == FF_PREFIX {
                    a.repl.cmp(&b.repl) as i32
                } else {
                    strbcmp(&a.repl, &b.repl)
                }
            });
        }
        let mut firstsuffix = self.affixes.len();
        let mut ca: Vec<CmpdAffix> = Vec::new();
        for i in 0..self.affixes.len() {
            let a = &self.affixes[i];
            if a.typ == FF_SUFFIX && i < firstsuffix {
                firstsuffix = i;
            }
            if a.flagflags & FF_COMPOUNDFLAG != 0
                && !a.repl.is_empty()
                && self.affix_in_use(&a.flag)?
            {
                let issuffix = a.typ == FF_SUFFIX;
                let push = match ca.last() {
                    None => true,
                    Some(p) => {
                        issuffix != p.issuffix || strbncmp(&p.affix, &a.repl, p.affix.len()) != 0
                    }
                };
                if push {
                    ca.push(CmpdAffix {
                        affix: a.repl.clone(),
                        issuffix,
                    });
                }
            }
        }
        self.compound_affix = Some(ca);
        let n = self.affixes.len();
        self.prefix = self.mk_anode(0, firstsuffix, 0, FF_PREFIX);
        self.suffix = self.mk_anode(firstsuffix, n, 0, FF_SUFFIX);
        self.mk_void_affix(true, firstsuffix);
        self.mk_void_affix(false, firstsuffix);
        Ok(())
    }

    /// `NIFinishBuild`.
    pub fn finish_build(&mut self) {
        self.spell = Vec::new();
        self.compound_raw = Vec::new();
    }

    /// `CheckAffix`: the transformed word if the affix applies.
    fn check_affix(
        &self,
        word: &[u8],
        a: &Affix,
        flagflags: u32,
        baselen: Option<&mut usize>,
    ) -> Option<Vec<u8>> {
        if flagflags == 0 {
            if a.flagflags & FF_COMPOUNDONLY != 0 {
                return None;
            }
        } else if flagflags & FF_COMPOUNDBEGIN != 0 {
            if a.flagflags & FF_COMPOUNDFORBIDFLAG != 0 {
                return None;
            }
            if a.flagflags & FF_COMPOUNDBEGIN == 0 && a.typ == FF_SUFFIX {
                return None;
            }
        } else if flagflags & FF_COMPOUNDMIDDLE != 0 {
            if a.flagflags & FF_COMPOUNDMIDDLE == 0 || a.flagflags & FF_COMPOUNDFORBIDFLAG != 0 {
                return None;
            }
        } else if flagflags & FF_COMPOUNDLAST != 0 {
            if a.flagflags & FF_COMPOUNDFORBIDFLAG != 0 {
                return None;
            }
            if a.flagflags & FF_COMPOUNDLAST == 0 && a.typ == FF_PREFIX {
                return None;
            }
        }
        let len = word.len();
        if len < a.repl.len() {
            return None;
        }
        let keeplen = len - a.repl.len();
        if keeplen + a.find.len() >= 2 * MAXNORMLEN {
            return None;
        }
        let mut nw = Vec::with_capacity(keeplen + a.find.len());
        if a.typ == FF_SUFFIX {
            nw.extend_from_slice(&word[..keeplen]);
            nw.extend_from_slice(&a.find);
            if let Some(b) = baselen {
                *b = keeplen;
            }
        } else {
            if let Some(b) = baselen
                && *b + a.find.len() <= a.repl.len()
            {
                return None;
            }
            nw.extend_from_slice(&a.find);
            nw.extend_from_slice(&word[a.repl.len()..]);
        }
        let ok = match &a.check {
            AffixCheck::Simple => true,
            AffixCheck::Regis(r) => r.execute(&nw),
            AffixCheck::Regex(re) => {
                let w: Vec<u32> = String::from_utf8_lossy(&nw)
                    .chars()
                    .map(|c| c as u32)
                    .collect();
                re.is_match(&w).unwrap_or(false)
            }
        };
        ok.then_some(nw)
    }

    /// `FindAffixes`.
    fn find_affixes<'a>(
        &self,
        node: &'a AffixNode,
        word: &[u8],
        level: &mut usize,
        typ: u8,
    ) -> Option<&'a AffixNodeData> {
        let mut node = Some(node);
        if let Some(n) = node
            && n.isvoid
        {
            if !n.data[0].aff.is_empty() {
                return Some(&n.data[0]);
            }
            node = n.data[0].node.as_deref();
        }
        while let Some(n) = node {
            if *level >= word.len() {
                break;
            }
            let sym = getwchar(word, *level, typ);
            let Ok(k) = n.data.binary_search_by(|d| d.val.cmp(&sym)) else {
                break;
            };
            let d = &n.data[k];
            *level += 1;
            if !d.aff.is_empty() {
                return Some(d);
            }
            node = d.node.as_deref();
        }
        None
    }

    /// `NormalizeSubWord`.
    fn normalize_sub_word(&self, word: &[u8], flag: u32) -> Result<Option<Vec<Vec<u8>>>> {
        if word.len() > MAXNORMLEN {
            return Ok(None);
        }
        let mut forms: Vec<Vec<u8>> = Vec::new();
        let add = |forms: &mut Vec<Vec<u8>>, w: &[u8]| {
            if forms.len() >= MAX_NORM - 1 {
                return;
            }
            if forms.last().is_none_or(|l| l.as_slice() != w) {
                forms.push(w.to_vec());
            }
        };
        if self.find_word(word, b"", flag)? {
            forms.push(word.to_vec());
        }
        let mut pnode = self.prefix.as_deref();
        let mut plevel = 0;
        while let Some(pn) = pnode {
            let Some(prefix) = self.find_affixes(pn, word, &mut plevel, FF_PREFIX) else {
                break;
            };
            for &j in &prefix.aff {
                let a = &self.affixes[j];
                if let Some(nw) = self.check_affix(word, a, flag, None)
                    && self.find_word(&nw, &a.flag, flag)?
                {
                    add(&mut forms, &nw);
                }
            }
            pnode = prefix.node.as_deref();
        }
        let mut snode = self.suffix.as_deref();
        let mut slevel = 0;
        while let Some(sn) = snode {
            let mut baselen = 0usize;
            let Some(suffix) = self.find_affixes(sn, word, &mut slevel, FF_SUFFIX) else {
                break;
            };
            for &i in &suffix.aff {
                let sa = &self.affixes[i];
                let Some(nw) = self.check_affix(word, sa, flag, Some(&mut baselen)) else {
                    continue;
                };
                if self.find_word(&nw, &sa.flag, flag)? {
                    add(&mut forms, &nw);
                }
                let mut pnode = self.prefix.as_deref();
                let mut plevel = 0;
                while let Some(pn) = pnode {
                    let Some(prefix) = self.find_affixes(pn, &nw, &mut plevel, FF_PREFIX) else {
                        break;
                    };
                    for &j in &prefix.aff {
                        let pa = &self.affixes[j];
                        if let Some(pnw) = self.check_affix(&nw, pa, flag, Some(&mut baselen)) {
                            let ff: &[u8] = if pa.flagflags & sa.flagflags & FF_CROSSPRODUCT != 0 {
                                b""
                            } else {
                                &pa.flag
                            };
                            if self.find_word(&pnw, ff, flag)? {
                                add(&mut forms, &pnw);
                            }
                        }
                    }
                    pnode = prefix.node.as_deref();
                }
            }
            snode = suffix.node.as_deref();
        }
        Ok((!forms.is_empty()).then_some(forms))
    }

    /// `CheckCompoundAffixes`: (length or -1), advancing `*k`.
    fn check_compound_affixes(&self, k: &mut usize, word: &[u8], in_place: bool) -> i32 {
        let Some(ca) = &self.compound_affix else {
            return -1;
        };
        let len = word.len();
        while *k < ca.len() {
            let c = &ca[*k];
            *k += 1;
            if len > c.affix.len() {
                if in_place {
                    if word.starts_with(&c.affix) {
                        return if c.issuffix { c.affix.len() as i32 } else { 0 };
                    }
                } else if let Some(pos) = word
                    .windows(c.affix.len())
                    .position(|w| w == c.affix.as_slice())
                {
                    return if c.issuffix {
                        (c.affix.len() + pos) as i32
                    } else {
                        0
                    };
                }
            }
        }
        -1
    }

    /// `SplitToVariants`: variants (lists of stems), this level's first.
    fn split_to_variants(
        &self,
        snode: Option<&SpNode>,
        orig: Option<&[Vec<u8>]>,
        word: &[u8],
        startpos: usize,
        minpos: isize,
    ) -> Result<Vec<Vec<Vec<u8>>>> {
        let wordlen = word.len();
        let mut node = snode.or(self.dictionary.as_deref());
        let mut level = if snode.is_some() {
            minpos as usize
        } else {
            startpos
        };
        let mut startpos = startpos;
        let mut notprobed = vec![true; wordlen];
        let mut var: Vec<Vec<u8>> = orig.map(<[Vec<u8>]>::to_vec).unwrap_or_default();
        let mut chain: Vec<Vec<Vec<u8>>> = Vec::new();
        while level < wordlen {
            let mut caff = 0usize;
            while level > startpos && caff <= self.compound_affix.as_ref().map_or(0, Vec::len) {
                let la = self.check_compound_affixes(&mut caff, &word[level..], node.is_some());
                if la < 0 {
                    break;
                }
                let lenaff = level - startpos + la as usize;
                if !notprobed[startpos + lenaff - 1] {
                    continue;
                }
                if (level + lenaff) as isize - 1 <= minpos {
                    continue;
                }
                if lenaff >= MAXNORMLEN {
                    continue;
                }
                let buf = &word[startpos..startpos + lenaff];
                let cf = if level == 0 {
                    FF_COMPOUNDBEGIN
                } else if level == wordlen - 1 {
                    FF_COMPOUNDLAST
                } else {
                    FF_COMPOUNDMIDDLE
                };
                if let Some(subres) = self.normalize_sub_word(buf, cf)? {
                    let mut new = var.clone();
                    notprobed[startpos + lenaff - 1] = false;
                    new.extend(subres);
                    chain.extend(self.split_to_variants(
                        None,
                        Some(&new),
                        word,
                        startpos + lenaff,
                        (startpos + lenaff) as isize,
                    )?);
                }
            }
            let Some(n) = node else { break };
            let c = word[level];
            match n.data.binary_search_by(|d| d.val.cmp(&c)) {
                Ok(k) => {
                    let d = &n.data[k];
                    let cf = if startpos == 0 {
                        FF_COMPOUNDBEGIN
                    } else if level == wordlen - 1 {
                        FF_COMPOUNDLAST
                    } else {
                        FF_COMPOUNDMIDDLE
                    };
                    if d.isword
                        && d.compoundflag & cf != 0
                        && notprobed[level]
                        && level as isize > minpos
                    {
                        if wordlen == level + 1 {
                            var.push(word[startpos..].to_vec());
                            let mut out = vec![var];
                            out.extend(chain);
                            return Ok(out);
                        }
                        chain.extend(self.split_to_variants(
                            Some(n),
                            Some(&var),
                            word,
                            startpos,
                            level as isize,
                        )?);
                        level += 1;
                        var.push(word[startpos..level].to_vec());
                        node = self.dictionary.as_deref();
                        startpos = level;
                        continue;
                    }
                    node = d.node.as_deref();
                }
                Err(_) => node = None,
            }
            level += 1;
        }
        var.push(word[startpos..].to_vec());
        let mut out = vec![var];
        out.extend(chain);
        Ok(out)
    }

    /// `NINormalizeWord`.
    pub fn normalize_word(&self, word: &[u8]) -> Option<Vec<TsLexeme>> {
        self.normalize_word_res(word).ok().flatten()
    }

    fn normalize_word_res(&self, word: &[u8]) -> Result<Option<Vec<TsLexeme>>> {
        let mut out: Vec<TsLexeme> = Vec::new();
        let mut nvariant: u16 = 1;
        let add = |out: &mut Vec<TsLexeme>, w: Vec<u8>, nv: u16| {
            if out.len() < MAX_NORM - 1 {
                out.push(TsLexeme {
                    nvariant: nv,
                    flags: 0,
                    lexeme: w,
                });
            }
        };
        if let Some(res) = self.normalize_sub_word(word, 0)? {
            for r in res {
                if out.len() >= MAX_NORM {
                    break;
                }
                add(&mut out, r, nvariant);
                nvariant += 1;
            }
        }
        if self.usecompound {
            for var in self.split_to_variants(None, None, word, 0, -1)? {
                if var.len() > 1
                    && let Some(subres) =
                        self.normalize_sub_word(&var[var.len() - 1], FF_COMPOUNDLAST)?
                {
                    for s in subres {
                        for st in &var[..var.len() - 1] {
                            add(&mut out, st.clone(), nvariant);
                        }
                        add(&mut out, s, nvariant);
                        nvariant += 1;
                    }
                }
            }
        }
        Ok((!out.is_empty()).then_some(out))
    }
}
