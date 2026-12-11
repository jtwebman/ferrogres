//! Regular-expression SQL functions; matches src/backend/utils/adt/regexp.c
//! (and `replace_text_regexp` from varlena.c), on the `regex` crate.
//!
//! Server encoding UTF8, C collation. Every function takes the caller's
//! [`RegexCache`] (upstream's per-backend `RE_compile_and_cache` list).
//! Results that need arrays or sets (`regexp_match`, `regexp_matches`,
//! `regexp_split_to_array`/`_table`) are returned as `Vec`s.

use crate::Result;
use errors::{PgError, error, sqlstate};
pub use regex::Ctype;
use regex::*;

/// One compiled pattern in a [`RegexCache`].
struct CachedRe {
    pat: Vec<u8>,
    cflags: i32,
    ct: Ctype,
    bytes: bool,
    re: Regex,
}

/// Compiled regular expressions, most recently used first; upstream keeps
/// 32 per backend (`MAX_CACHED_RES`). Owned by the session.
#[derive(Default)]
pub struct RegexCache {
    res: Vec<CachedRe>,
    /// Character classification of the collation of the call in progress
    /// (`pg_set_regex_collation`); part of the cache key.
    ct: Ctype,
    /// A SQL_ASCII database: a byte is a character (P1-350f). Set by the
    /// session; part of the cache key.
    pub bytes: bool,
    /// True once the statement should stop (`CHECK_FOR_INTERRUPTS`); set
    /// by the session. The regex engine polls it while compiling and matching.
    pub cancel: Cancel,
}

/// A session's cancel check; `None` never cancels.
pub type Cancel = Option<std::sync::Arc<dyn Fn() -> bool + Send + Sync>>;

/// The error a canceled statement fails with (`ProcessInterrupts`).
pub fn canceled() -> PgError {
    error!(
        sqlstate::QUERY_CANCELED,
        "canceling statement due to user request"
    )
}

/// The regex ctype of a builtin-provider locale (`pg_locale_builtin.c`
/// `wc_is*_builtin`, `wc_to*_builtin`); `posix` is `!casemap_full`
/// (C.UTF-8) vs PG_UNICODE_FAST. Other collations get the C ctype.
pub fn mode_ctype(mode: crate::CaseMode) -> Ctype {
    use crate::CaseMode as M;
    match mode {
        M::C => Ctype::C,
        M::Simple => builtin_ctype(Some("C.UTF-8")),
        M::Full => builtin_ctype(Some("PG_UNICODE_FAST")),
        // regc_pg_locale.c via pg_locale_libc.c wc_is*_libc_mb, towlower_l
        M::Libc => Ctype {
            is: crate::case_mode::libc::is,
            upper: crate::case_mode::libc::towupper,
            lower: crate::case_mode::libc::towlower,
            c_locale: false,
        },
        // regc_pg_locale.c via pg_locale_libc.c wc_is*_libc_sb, toupper_libc_sb
        M::Latin1 => sb_ctype::<0>(),
        M::Latin2 => sb_ctype::<1>(),
        M::Latin9 => sb_ctype::<2>(),
    }
}

fn sb_ctype<const T: usize>() -> Ctype {
    use crate::case_mode as cm;
    Ctype {
        is: cm::sb_is::<T>,
        upper: cm::sb_towupper::<T>,
        lower: cm::sb_towlower::<T>,
        c_locale: false,
    }
}

pub fn builtin_ctype(locale: Option<&str>) -> Ctype {
    use crate::unicode_case as u;
    fn is(cls: usize, c: Chr, posix: bool) -> bool {
        match cls {
            locale::CC_DIGIT => u::isdigit(c, posix),
            locale::CC_ALPHA => u::isalpha(c),
            locale::CC_ALNUM => u::isalnum(c, posix),
            locale::CC_WORD => c == b'_' as Chr || u::isalnum(c, posix),
            locale::CC_UPPER => u::isupper(c),
            locale::CC_LOWER => u::islower(c),
            locale::CC_GRAPH => u::isgraph(c),
            locale::CC_PRINT => u::isprint(c),
            locale::CC_PUNCT => u::ispunct(c, posix),
            locale::CC_SPACE => u::isspace(c),
            _ => false,
        }
    }
    let is: fn(usize, Chr) -> bool = match locale {
        Some("C.UTF-8") => |cls, c| is(cls, c, true),
        Some("PG_UNICODE_FAST") => |cls, c| is(cls, c, false),
        _ => return Ctype::C,
    };
    Ctype {
        is,
        upper: u::upper_simple,
        lower: u::lower_simple,
        c_locale: false,
    }
}

const MAX_CACHED_RES: usize = 32;

impl RegexCache {
    pub fn new() -> RegexCache {
        RegexCache::default()
    }

    /// Set the collation's ctype for the following compiles.
    pub fn set_ctype(&mut self, ct: Ctype) {
        self.ct = ct;
    }

    /// `RE_compile_and_cache`: the compiled form of `pat`, moved to the
    /// front of the list.
    pub fn compile(&mut self, pat: &[u8], cflags: i32) -> Result<&Regex> {
        if let Some(i) = self.res.iter().position(|c| {
            c.cflags == cflags && c.ct == self.ct && c.bytes == self.bytes && c.pat == pat
        }) {
            if i > 0 {
                let c = self.res.remove(i);
                self.res.insert(0, c);
            }
            return Ok(&self.res[0].re);
        }
        let cancel = self.cancel.as_deref().map(|f| f as regex::CancelFn);
        let re = Regex::compile_cancel(&wchars(pat, self.bytes), cflags, self.ct, cancel).map_err(
            |e| {
                if e == regex::Error::Canceled {
                    return canceled();
                }
                error!(
                    sqlstate::INVALID_REGULAR_EXPRESSION,
                    "invalid regular expression: %s",
                    e.message()
                )
            },
        )?;
        self.res.truncate(MAX_CACHED_RES - 1);
        self.res.insert(
            0,
            CachedRe {
                pat: pat.to_vec(),
                cflags,
                ct: self.ct,
                bytes: self.bytes,
                re,
            },
        );
        Ok(&self.res[0].re)
    }
}

/// `pg_utf2wchar_with_len`: code points, plus each one's byte offset (and
/// the end offset). Bad lead bytes count as one character; a truncated
/// sequence at the end is dropped, as upstream.
pub fn mb2wchar(s: &[u8], bytes: bool) -> (Vec<Chr>, Vec<usize>) {
    let mut chrs = Vec::with_capacity(s.len());
    let mut offs = Vec::with_capacity(s.len() + 1);
    let mut i = 0;
    while i < s.len() && s[i] != 0 {
        let b = s[i];
        let (n, lead) = match b {
            _ if bytes => (1, b as u32),
            _ if b & 0x80 == 0 => (1, b as u32),
            _ if b & 0xe0 == 0xc0 => (2, (b & 0x1f) as u32),
            _ if b & 0xf0 == 0xe0 => (3, (b & 0x0f) as u32),
            _ if b & 0xf8 == 0xf0 => (4, (b & 0x07) as u32),
            _ => (1, b as u32),
        };
        if i + n > s.len() {
            break;
        }
        let c = s[i + 1..i + n]
            .iter()
            .fold(lead, |c, &b| (c << 6) | (b & 0x3f) as u32);
        chrs.push(c);
        offs.push(i);
        i += n;
    }
    offs.push(i);
    (chrs, offs)
}

/// Just the code points of [`mb2wchar`].
fn wchars(s: &[u8], bytes: bool) -> Vec<Chr> {
    if s.is_ascii() && !s.contains(&0) {
        return s.iter().map(|&b| b as Chr).collect();
    }
    mb2wchar(s, bytes).0
}

fn exec_failed(e: regex::Error) -> PgError {
    if e == regex::Error::Canceled {
        return canceled();
    }
    error!(
        sqlstate::INVALID_REGULAR_EXPRESSION,
        "regular expression failed: %s",
        e.message()
    )
}

/// `RE_wchar_execute`: match from `start`, returning `nmatch` locations.
fn wexec(
    re: &Regex,
    cancel: &Cancel,
    data: &[Chr],
    start: usize,
    nmatch: usize,
) -> Result<Option<Vec<RegMatch>>> {
    if cancel.as_ref().is_some_and(|c| c()) {
        return Err(canceled());
    }
    let mut pm = vec![RegMatch::UNSET; nmatch];
    match re.exec_cancel(
        data,
        start,
        &mut pm,
        0,
        None,
        cancel.as_deref().map(|f| f as regex::CancelFn),
    ) {
        Ok(true) => Ok(Some(pm)),
        Ok(false) => Ok(None),
        Err(e) => Err(exec_failed(e)),
    }
}

/// `RE_compile_and_execute` with no submatch output.
pub fn re_compile_and_execute(
    cache: &mut RegexCache,
    pat: &[u8],
    dat: &[u8],
    cflags: i32,
) -> Result<bool> {
    let bytes = cache.bytes;
    let cancel = cache.cancel.clone();
    let re = cache.compile(pat, cflags | REG_NOSUB)?;
    Ok(wexec(re, &cancel, &wchars(dat, bytes), 0, 0)?.is_some())
}

/// `parse_re_flags`: (compile flags, global).
fn parse_re_flags(opts: Option<&[u8]>) -> Result<(i32, bool)> {
    let mut cflags = REG_ADVANCED;
    let mut glob = false;
    let opts = opts.unwrap_or(b"");
    for (i, &c) in opts.iter().enumerate() {
        match c {
            b'g' => glob = true,
            b'b' => cflags &= !(REG_ADVANCED | REG_EXTENDED | REG_QUOTE),
            b'c' => cflags &= !REG_ICASE,
            b'e' => {
                cflags |= REG_EXTENDED;
                cflags &= !(REG_ADVANCED | REG_QUOTE);
            }
            b'i' => cflags |= REG_ICASE,
            b'm' | b'n' => cflags |= REG_NEWLINE,
            b'p' => {
                cflags |= REG_NLSTOP;
                cflags &= !REG_NLANCH;
            }
            b'q' => {
                cflags |= REG_QUOTE;
                cflags &= !(REG_ADVANCED | REG_EXTENDED);
            }
            b's' => cflags &= !REG_NEWLINE,
            b't' => cflags &= !REG_EXPANDED,
            b'w' => {
                cflags &= !REG_NLSTOP;
                cflags |= REG_NLANCH;
            }
            b'x' => cflags |= REG_EXPANDED,
            _ => return Err(invalid_option(&opts[i..])),
        }
    }
    Ok((cflags, glob))
}

/// `invalid regular expression option: "%.*s"` for the character at the
/// start of `rest`.
fn invalid_option(rest: &[u8]) -> PgError {
    let n = mblen(rest).min(rest.len());
    let c = String::from_utf8_lossy(&rest[..n]).into_owned();
    error!(
        sqlstate::INVALID_PARAMETER_VALUE,
        "invalid regular expression option: \"%.*s\"", n as i32, c
    )
}

/// `pg_utf_mblen`.
fn mblen(s: &[u8]) -> usize {
    match s.first() {
        Some(&b) if b & 0x80 == 0 => 1,
        Some(&b) if b & 0xe0 == 0xc0 => 2,
        Some(&b) if b & 0xf0 == 0xe0 => 3,
        Some(&b) if b & 0xf8 == 0xf0 => 4,
        _ => 1,
    }
}

fn no_global(fname: &str) -> PgError {
    error!(
        sqlstate::INVALID_PARAMETER_VALUE,
        "%s does not support the \"global\" option", fname
    )
}

fn bad_param(name: &str, v: i32) -> PgError {
    error!(
        sqlstate::INVALID_PARAMETER_VALUE,
        "invalid value for parameter \"%s\": %d", name, v
    )
}

// ---- operators ----

/// `textregexeq` (also `bpcharregexeq`): `s ~ p`.
pub fn textregexeq(cache: &mut RegexCache, s: &[u8], p: &[u8]) -> Result<bool> {
    re_compile_and_execute(cache, p, s, REG_ADVANCED)
}

/// `texticregexeq`: `s ~* p`.
pub fn texticregexeq(cache: &mut RegexCache, s: &[u8], p: &[u8]) -> Result<bool> {
    re_compile_and_execute(cache, p, s, REG_ADVANCED | REG_ICASE)
}

// ---- substring(x from pat) ----

/// `textregexsubstr`: the first parenthesized subexpression's match, or
/// the whole match if there is none; NULL if no match.
pub fn textregexsubstr(cache: &mut RegexCache, s: &[u8], p: &[u8]) -> Result<Option<Vec<u8>>> {
    let bytes = cache.bytes;
    let cancel = cache.cancel.clone();
    let re = cache.compile(p, REG_ADVANCED)?;
    let (data, offs) = mb2wchar(s, bytes);
    let Some(pm) = wexec(re, &cancel, &data, 0, 2)? else {
        return Ok(None);
    };
    let m = if re.nsub() > 0 { pm[1] } else { pm[0] };
    if m.so < 0 || m.eo < 0 {
        return Ok(None);
    }
    Ok(Some(s[offs[m.so as usize]..offs[m.eo as usize]].to_vec()))
}

// ---- regexp_replace ----

/// `check_replace_text_has_escape`: 0 none, 1 some `\`, 2 a `\N`.
fn replace_escape_status(r: &[u8]) -> u8 {
    let mut result = 0;
    let mut i = 0;
    while let Some(k) = r[i..].iter().position(|&c| c == b'\\') {
        i += k + 1;
        if i < r.len() {
            if (b'1'..=b'9').contains(&r[i]) {
                return 2;
            }
            result = 1;
            i += 1;
        }
    }
    result
}

/// `appendStringInfoRegexpSubstr`: `r` with `\N`, `\&` and `\\`
/// substituted; positions are characters.
fn append_substituted(out: &mut Vec<u8>, r: &[u8], pm: &[RegMatch], src: &[u8], offs: &[usize]) {
    let mut p = 0;
    while p < r.len() {
        let start = p;
        p = r[p..]
            .iter()
            .position(|&c| c == b'\\')
            .map_or(r.len(), |k| p + k);
        out.extend_from_slice(&r[start..p]);
        if p >= r.len() {
            break;
        }
        p += 1;
        if p >= r.len() {
            out.push(b'\\');
            break;
        }
        let m = match r[p] {
            c @ b'1'..=b'9' => {
                p += 1;
                pm[(c - b'0') as usize]
            }
            b'&' => {
                p += 1;
                pm[0]
            }
            b'\\' => {
                out.push(b'\\');
                p += 1;
                continue;
            }
            _ => {
                out.push(b'\\');
                continue;
            }
        };
        if m.so >= 0 && m.eo >= 0 {
            out.extend_from_slice(&src[offs[m.so as usize]..offs[m.eo as usize]]);
        }
    }
}

/// `replace_text_regexp`: replace match `n` (0 = all) at or after
/// character `search_start`.
pub fn replace_text_regexp(
    cache: &mut RegexCache,
    src: &[u8],
    pat: &[u8],
    r: &[u8],
    mut cflags: i32,
    mut search_start: usize,
    n: i32,
) -> Result<Vec<u8>> {
    let (data, offs) = mb2wchar(src, cache.bytes);
    let escape_status = replace_escape_status(r);
    let mut nmatch = 10;
    if escape_status < 2 {
        cflags |= REG_NOSUB;
        nmatch = 1;
    }
    let cancel = cache.cancel.clone();
    let re = cache.compile(pat, cflags)?;
    let mut out = Vec::with_capacity(src.len());
    let mut data_pos = 0;
    let mut nmatches = 0;
    while search_start <= data.len() {
        let Some(pm) = wexec(re, &cancel, &data, search_start, nmatch)? else {
            break;
        };
        let (so, eo) = (pm[0].so as usize, pm[0].eo as usize);
        nmatches += 1;
        if n > 0 && nmatches != n {
            search_start = eo + usize::from(so == eo);
            continue;
        }
        out.extend_from_slice(&src[offs[data_pos]..offs[so]]);
        if escape_status > 0 {
            let mut full = pm.clone();
            full.resize(10, RegMatch::UNSET);
            append_substituted(&mut out, r, &full, src, &offs);
        } else {
            out.extend_from_slice(r);
        }
        data_pos = eo;
        if n > 0 {
            break;
        }
        search_start = data_pos + usize::from(so == eo);
    }
    if data_pos < data.len() {
        out.extend_from_slice(&src[offs[data_pos]..]);
    }
    Ok(out)
}

/// `textregexreplace_noopt`: `regexp_replace(s, p, r)`.
pub fn textregexreplace_noopt(
    cache: &mut RegexCache,
    s: &[u8],
    p: &[u8],
    r: &[u8],
) -> Result<Vec<u8>> {
    replace_text_regexp(cache, s, p, r, REG_ADVANCED, 0, 1)
}

/// `textregexreplace`: `regexp_replace(s, p, r, flags)`.
pub fn textregexreplace(
    cache: &mut RegexCache,
    s: &[u8],
    p: &[u8],
    r: &[u8],
    opt: &[u8],
) -> Result<Vec<u8>> {
    if opt.first().is_some_and(u8::is_ascii_digit) {
        return Err(invalid_option(opt).hint(
            "If you meant to use regexp_replace() with a start parameter, cast the fourth argument to integer explicitly.",
            vec![],
        ));
    }
    let (cflags, glob) = parse_re_flags(Some(opt))?;
    replace_text_regexp(cache, s, p, r, cflags, 0, if glob { 0 } else { 1 })
}

/// `textregexreplace_extended`: `regexp_replace(s, p, r, start [, N
/// [, flags]])`.
pub fn textregexreplace_extended(
    cache: &mut RegexCache,
    s: &[u8],
    p: &[u8],
    r: &[u8],
    start: i32,
    n: Option<i32>,
    flags: Option<&[u8]>,
) -> Result<Vec<u8>> {
    if start <= 0 {
        return Err(bad_param("start", start));
    }
    if let Some(n) = n
        && n < 0
    {
        return Err(bad_param("n", n));
    }
    let (cflags, glob) = parse_re_flags(flags)?;
    let n = n.unwrap_or(if glob { 0 } else { 1 });
    replace_text_regexp(cache, s, p, r, cflags, (start - 1) as usize, n)
}

// ---- regexp_match and friends ----

/// `regexp_matches_ctx`: all match locations (character offsets).
struct Matches {
    nmatches: usize,
    npatterns: usize,
    /// `npatterns` (start, end) pairs per match, then the string length.
    locs: Vec<i64>,
    offs: Vec<usize>,
}

/// `setup_regexp_matches`.
#[allow(clippy::too_many_arguments)]
fn setup_matches(
    cache: &mut RegexCache,
    s: &[u8],
    pat: &[u8],
    cflags: i32,
    glob: bool,
    mut start_search: usize,
    use_subpatterns: bool,
    ignore_degenerate: bool,
) -> Result<Matches> {
    let (data, offs) = mb2wchar(s, cache.bytes);
    let wide_len = data.len();
    let cflags = if use_subpatterns {
        cflags
    } else {
        cflags | REG_NOSUB
    };
    let cancel = cache.cancel.clone();
    let re = cache.compile(pat, cflags)?;
    let (npatterns, pmatch_len, use_sub) = if use_subpatterns && re.nsub() > 0 {
        (re.nsub(), re.nsub() + 1, true)
    } else {
        (1, 1, false)
    };
    let mut m = Matches {
        nmatches: 0,
        npatterns,
        locs: Vec::new(),
        offs,
    };
    let mut prev_match_end = 0;
    while let Some(pm) = wexec(re, &cancel, &data, start_search, pmatch_len)? {
        if !ignore_degenerate || ((pm[0].so as usize) < wide_len && pm[0].eo > prev_match_end) {
            if m.locs.len() + npatterns * 2 + 1 > (1 << 28) - 1 {
                return Err(error!(
                    sqlstate::PROGRAM_LIMIT_EXCEEDED,
                    "too many regular expression matches"
                ));
            }
            let range = if use_sub { 1..=npatterns } else { 0..=0 };
            for i in range {
                m.locs.push(pm[i].so);
                m.locs.push(pm[i].eo);
            }
            m.nmatches += 1;
        }
        prev_match_end = pm[0].eo;
        if !glob {
            break;
        }
        start_search = prev_match_end as usize + usize::from(pm[0].so == pm[0].eo);
        if start_search > wide_len {
            break;
        }
    }
    m.locs.push(wide_len as i64);
    Ok(m)
}

impl Matches {
    fn substr(&self, s: &[u8], so: i64, eo: i64) -> Vec<u8> {
        s[self.offs[so as usize]..self.offs[eo as usize]].to_vec()
    }

    /// `build_regexp_match_result` for match `k`.
    fn match_result(&self, s: &[u8], k: usize) -> Vec<Option<Vec<u8>>> {
        let base = k * self.npatterns * 2;
        (0..self.npatterns)
            .map(|i| {
                let (so, eo) = (self.locs[base + 2 * i], self.locs[base + 2 * i + 1]);
                (so >= 0 && eo >= 0).then(|| self.substr(s, so, eo))
            })
            .collect()
    }

    /// `build_regexp_split_result` for piece `k` (0..=nmatches).
    fn split_result(&self, s: &[u8], k: usize) -> Result<Vec<u8>> {
        let startpos = if k > 0 { self.locs[k * 2 - 1] } else { 0 };
        if startpos < 0 {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "invalid match ending position"
            ));
        }
        let endpos = self.locs[k * 2];
        if endpos < startpos {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "invalid match starting position"
            ));
        }
        Ok(self.substr(s, startpos, endpos))
    }
}

/// `regexp_count(s, p [, start [, flags]])`.
pub fn regexp_count(
    cache: &mut RegexCache,
    s: &[u8],
    p: &[u8],
    start: Option<i32>,
    flags: Option<&[u8]>,
) -> Result<i32> {
    let start = start.unwrap_or(1);
    if start <= 0 {
        return Err(bad_param("start", start));
    }
    let (cflags, glob) = parse_re_flags(flags)?;
    if glob {
        return Err(no_global("regexp_count()"));
    }
    let m = setup_matches(
        cache,
        s,
        p,
        cflags,
        true,
        (start - 1) as usize,
        false,
        false,
    )?;
    Ok(m.nmatches as i32)
}

/// `regexp_instr(s, p [, start [, N [, endoption [, flags [, subexpr]]]]])`.
#[allow(clippy::too_many_arguments)]
pub fn regexp_instr(
    cache: &mut RegexCache,
    s: &[u8],
    p: &[u8],
    start: Option<i32>,
    n: Option<i32>,
    endoption: Option<i32>,
    flags: Option<&[u8]>,
    subexpr: Option<i32>,
) -> Result<i32> {
    let start = start.unwrap_or(1);
    if start <= 0 {
        return Err(bad_param("start", start));
    }
    let n = n.unwrap_or(1);
    if n <= 0 {
        return Err(bad_param("n", n));
    }
    let endoption = endoption.unwrap_or(0);
    if endoption != 0 && endoption != 1 {
        return Err(bad_param("endoption", endoption));
    }
    let subexpr = subexpr.unwrap_or(0);
    if subexpr < 0 {
        return Err(bad_param("subexpr", subexpr));
    }
    let (cflags, glob) = parse_re_flags(flags)?;
    if glob {
        return Err(no_global("regexp_instr()"));
    }
    let m = setup_matches(
        cache,
        s,
        p,
        cflags,
        true,
        (start - 1) as usize,
        subexpr > 0,
        false,
    )?;
    if n as usize > m.nmatches || subexpr as usize > m.npatterns {
        return Ok(0);
    }
    let mut pos = (n as usize - 1) * m.npatterns;
    if subexpr > 0 {
        pos += subexpr as usize - 1;
    }
    pos = pos * 2 + endoption as usize;
    Ok(if m.locs[pos] >= 0 {
        m.locs[pos] as i32 + 1
    } else {
        0
    })
}

/// `regexp_like(s, p [, flags])`.
pub fn regexp_like(
    cache: &mut RegexCache,
    s: &[u8],
    p: &[u8],
    flags: Option<&[u8]>,
) -> Result<bool> {
    let (cflags, glob) = parse_re_flags(flags)?;
    if glob {
        return Err(no_global("regexp_like()"));
    }
    re_compile_and_execute(cache, p, s, cflags)
}

/// `regexp_match(s, p [, flags])`: the first match's captures (or the whole
/// match), as text[] elements; `None` for no match.
pub fn regexp_match(
    cache: &mut RegexCache,
    s: &[u8],
    p: &[u8],
    flags: Option<&[u8]>,
) -> Result<Option<Vec<Option<Vec<u8>>>>> {
    let (cflags, glob) = parse_re_flags(flags)?;
    if glob {
        return Err(
            no_global("regexp_match()").hint("Use the regexp_matches function instead.", vec![])
        );
    }
    let m = setup_matches(cache, s, p, cflags, false, 0, true, false)?;
    Ok((m.nmatches > 0).then(|| m.match_result(s, 0)))
}

/// `regexp_matches(s, p [, flags])`: one text[] row per match.
pub fn regexp_matches(
    cache: &mut RegexCache,
    s: &[u8],
    p: &[u8],
    flags: Option<&[u8]>,
) -> Result<Vec<Vec<Option<Vec<u8>>>>> {
    let (cflags, glob) = parse_re_flags(flags)?;
    let m = setup_matches(cache, s, p, cflags, glob, 0, true, false)?;
    Ok((0..m.nmatches).map(|k| m.match_result(s, k)).collect())
}

/// `regexp_split_to_table` / `regexp_split_to_array`: the pieces between
/// matches. `fname` names the caller for the "global" error.
pub fn regexp_split(
    cache: &mut RegexCache,
    s: &[u8],
    p: &[u8],
    flags: Option<&[u8]>,
    fname: &str,
) -> Result<Vec<Vec<u8>>> {
    let (cflags, glob) = parse_re_flags(flags)?;
    if glob {
        return Err(no_global(fname));
    }
    let m = setup_matches(cache, s, p, cflags, true, 0, false, true)?;
    (0..=m.nmatches).map(|k| m.split_result(s, k)).collect()
}

/// `regexp_substr(s, p [, start [, N [, flags [, subexpr]]]])`.
#[allow(clippy::too_many_arguments)]
pub fn regexp_substr(
    cache: &mut RegexCache,
    s: &[u8],
    p: &[u8],
    start: Option<i32>,
    n: Option<i32>,
    flags: Option<&[u8]>,
    subexpr: Option<i32>,
) -> Result<Option<Vec<u8>>> {
    let start = start.unwrap_or(1);
    if start <= 0 {
        return Err(bad_param("start", start));
    }
    let n = n.unwrap_or(1);
    if n <= 0 {
        return Err(bad_param("n", n));
    }
    let subexpr = subexpr.unwrap_or(0);
    if subexpr < 0 {
        return Err(bad_param("subexpr", subexpr));
    }
    let (cflags, glob) = parse_re_flags(flags)?;
    if glob {
        return Err(no_global("regexp_substr()"));
    }
    let m = setup_matches(
        cache,
        s,
        p,
        cflags,
        true,
        (start - 1) as usize,
        subexpr > 0,
        false,
    )?;
    if n as usize > m.nmatches || subexpr as usize > m.npatterns {
        return Ok(None);
    }
    let mut pos = (n as usize - 1) * m.npatterns;
    if subexpr > 0 {
        pos += subexpr as usize - 1;
    }
    let (so, eo) = (m.locs[pos * 2], m.locs[pos * 2 + 1]);
    if so < 0 || eo < 0 {
        return Ok(None);
    }
    Ok(Some(m.substr(s, so, eo)))
}

/// `regexp_fixed_prefix`: the fixed prefix of pattern `pat`, and whether
/// it is an exact match, for the planner's index conditions.
pub fn regexp_fixed_prefix(
    cache: &mut RegexCache,
    pat: &[u8],
    case_insensitive: bool,
) -> Result<Option<(Vec<u8>, bool)>> {
    let mut cflags = REG_ADVANCED | REG_NOSUB;
    if case_insensitive {
        cflags |= REG_ICASE;
    }
    let bytes = cache.bytes;
    let re = cache.compile(pat, cflags)?;
    let (s, exact) = match re.prefix() {
        Prefix::None => return Ok(None),
        Prefix::Prefix(s) => (s, false),
        Prefix::Exact(s) => (s, true),
    };
    if bytes {
        return Ok(Some((s.iter().map(|&c| c as u8).collect(), exact)));
    }
    let s: String = s.iter().filter_map(|&c| char::from_u32(c)).collect();
    Ok(Some((s.into_bytes(), exact)))
}

/// A one-dimensional text[] datum (`construct_md_array` over TEXTOID).
pub fn text_array(items: Vec<Option<Vec<u8>>>) -> Result<crate::Datum> {
    let elem = crate::array::Elem {
        typ: crate::typoid::TEXT,
        len: -1,
        byval: false,
        align: b'i',
        delim: b',',
    };
    let items = items
        .into_iter()
        .map(|i| i.map(crate::Datum::from_bytes))
        .collect();
    crate::array::Array::from_items(crate::typoid::TEXT, items).build(&elem)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basics() {
        let c = &mut RegexCache::new();
        assert!(textregexeq(c, b"hello", b"^h.*o$").unwrap());
        assert!(!textregexeq(c, b"hello", b"^H").unwrap());
        assert!(texticregexeq(c, b"hello", b"^H").unwrap());
        assert_eq!(
            textregexsubstr(c, b"foobar", b"o(b.)").unwrap().unwrap(),
            b"ba"
        );
        assert_eq!(textregexsubstr(c, b"foo", b"foo(bar)?").unwrap(), None);
        assert_eq!(
            textregexreplace(c, b"abcabc", b"b", b"[\\&]", b"g").unwrap(),
            b"a[b]ca[b]c"
        );
        assert_eq!(
            regexp_split(c, b"the quick  fox", b"\\s+", None, "f").unwrap(),
            vec![b"the".to_vec(), b"quick".to_vec(), b"fox".to_vec()]
        );
        let e = textregexeq(c, b"x", b"(*)").unwrap_err();
        assert_eq!(
            e.message.render(),
            "invalid regular expression: quantifier operand invalid"
        );
        assert_eq!(regexp_count(c, b"ababab", b"ab", None, None).unwrap(), 3);
        assert_eq!(
            regexp_instr(c, b"abcabc", b"c", Some(1), Some(2), Some(1), None, None).unwrap(),
            7
        );
        // text[] results, as the registry returns them
        let m = crate::builtin("regexp_match").unwrap();
        let d = m(&[
            crate::Datum::from_bytes(&b"foobar"[..]),
            crate::Datum::from_bytes(&b"(o+)(x)?(b.)"[..]),
        ])
        .unwrap();
        let elem = crate::array::elem_ops(crate::typoid::TEXT).unwrap().elem;
        let out = crate::array::array_out(d.as_bytes(), &elem, &mut |v| {
            Ok(crate::textout(v.as_bytes()))
        })
        .unwrap();
        assert_eq!(out, "{oo,NULL,ba}");
        let sp = crate::builtin("regexp_split_to_array_no_flags").unwrap();
        let d = sp(&[
            crate::Datum::from_bytes(&b"a b  c"[..]),
            crate::Datum::from_bytes(&b" +"[..]),
        ])
        .unwrap();
        let out = crate::array::array_out(d.as_bytes(), &elem, &mut |v| {
            Ok(crate::textout(v.as_bytes()))
        })
        .unwrap();
        assert_eq!(out, "{a,b,c}");
        // regex.out's EXPLAIN index conditions
        let fp = |p: &[u8]| regexp_fixed_prefix(&mut RegexCache::new(), p, false).unwrap();
        assert_eq!(fp(b"abc"), None);
        assert_eq!(fp(b"^abc"), Some((b"abc".to_vec(), false)));
        assert_eq!(fp(b"^abc$"), Some((b"abc".to_vec(), true)));
        assert_eq!(fp(b"^abcd*e"), Some((b"abc".to_vec(), false)));
        assert_eq!(fp(b"^abc+d"), Some((b"abc".to_vec(), false)));
        assert_eq!(fp(b"^(abc)(def)"), Some((b"abcdef".to_vec(), false)));
        assert_eq!(fp(b"^(abc)$"), Some((b"abc".to_vec(), true)));
        assert_eq!(fp(b"^(abc)?d"), None);
        assert_eq!(fp(b"^abcd(x|(?=\\w\\w)q)"), Some((b"abcd".to_vec(), false)));
    }
}
