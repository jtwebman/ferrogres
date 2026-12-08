//! contrib/pg_trgm/trgm_op.c: trigram extraction, similarity and the
//! operators. Assumes the C locale (a word is an ASCII alphanumeric run,
//! lower-casing is ASCII), which is what the server runs with, and signed
//! `char` (the reference platform; `GetDefaultCharSignedness()`).
//! GIN (`TrgmGin`) and GiST (`TrgmGist`) opclass support are at the end.

use ext::gin::{GinOpclass, GinQuery, SEARCH_MODE_ALL, SEARCH_MODE_DEFAULT};
use ext::gist::{GistOpclass, Split};
use ext::{
    CaseMode, CxFn, Datum, Function, Library, PgError, Registry, Result, StrictFn, error, sqlstate,
};
use std::sync::Arc;

pub const LIBRARY: Library = Library {
    name: "pg_trgm",
    register,
};

/// `trgm`: three bytes, compared as signed chars.
type Trgm = [i8; 3];

const LPADDING: usize = 2;
const BOUND_LEFT: u8 = 1;
const BOUND_RIGHT: u8 = 2;
const CHECK_ONLY: u8 = 1;
const STRICT: u8 = 2;

// The GUC boot values are float literals widened to double.
const DEFAULT_SIMILARITY: f64 = 0.3f32 as f64;
const DEFAULT_WORD_SIMILARITY: f64 = 0.6f32 as f64;
const DEFAULT_STRICT_WORD_SIMILARITY: f64 = 0.5f32 as f64;

/// `ISWORDCHR` (t_isalnum_with_len): is the character at the start of `s`
/// alphanumeric in the database ctype.
// ponytail: single-byte databases hold UTF-8 text here, so trigrams are over UTF-8 characters (show_trgm differs from stock for non-ASCII).
fn is_word(m: CaseMode, s: &[u8]) -> bool {
    match s.first() {
        None => false,
        Some(b) if *b < 0x80 => b.is_ascii_alphanumeric(),
        _ => std::str::from_utf8(&s[..mblen(s)])
            .ok()
            .and_then(|c| c.chars().next())
            .is_some_and(|c| m.isalnum(c as u32)),
    }
}

/// Byte length of the (UTF-8) character starting at `s[0]`, clipped.
fn mblen(s: &[u8]) -> usize {
    let n = match s[0] {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    };
    n.min(s.len())
}

/// `INIT/COMP/FIN_LEGACY_CRC32` (pg_crc.c): the reflected CRC-32 table
/// driven MSB-first.
fn legacy_crc32(data: &[u8]) -> u32 {
    let table = |n: u32| {
        (0..8).fold(n, |c, _| {
            if c & 1 != 0 {
                (c >> 1) ^ 0xEDB8_8320
            } else {
                c >> 1
            }
        })
    };
    let mut crc = !0u32;
    for &b in data {
        crc = table((crc >> 24) ^ b as u32) ^ (crc << 8);
    }
    !crc
}

/// `compact_trigram`: three single bytes as-is, else the low three bytes of
/// the CRC (what `CPTRGM` copies on a little-endian machine).
fn compact(s: &[u8]) -> Trgm {
    if s.len() == 3 {
        [s[0] as i8, s[1] as i8, s[2] as i8]
    } else {
        let c = legacy_crc32(s).to_le_bytes();
        [c[0] as i8, c[1] as i8, c[2] as i8]
    }
}

/// `make_trigrams`: trigrams of the padded word.
fn make_trigrams(dst: &mut Vec<Trgm>, s: &[u8]) {
    let mut starts = Vec::new();
    let mut i = 0;
    while i < s.len() {
        starts.push(i);
        i += mblen(&s[i..]);
    }
    starts.push(s.len());
    for w in starts.windows(4) {
        dst.push(compact(&s[w[0]..w[3]]));
    }
}

/// `generate_trgm_only`: trigrams in order, with duplicates, and their
/// word bounds.
fn generate_only(m: CaseMode, s: &[u8]) -> (Vec<Trgm>, Vec<u8>) {
    let mut out = Vec::new();
    let mut bounds = Vec::new();
    let mut pos = 0;
    while pos < s.len() {
        // find_word
        let mut begin = pos;
        while begin < s.len() && !is_word(m, &s[begin..]) {
            begin += mblen(&s[begin..]);
        }
        if begin >= s.len() {
            break;
        }
        let mut end = begin;
        while end < s.len() && is_word(m, &s[end..]) {
            end += mblen(&s[end..]);
        }
        pos = end;
        let mut buf = vec![b' '; LPADDING];
        // str_tolower of the word (IGNORECASE)
        buf.extend(m.lower(&s[begin..end]));
        buf.push(b' '); // RPADDING 1
        let old = out.len();
        make_trigrams(&mut out, &buf);
        bounds.resize(out.len(), 0);
        bounds[old] |= BOUND_LEFT;
        bounds[out.len() - 1] |= BOUND_RIGHT;
    }
    (out, bounds)
}

/// `generate_trgm`: sorted, unique.
fn sorted_unique(m: CaseMode, s: &[u8]) -> Vec<Trgm> {
    let mut v = generate_only(m, s).0;
    v.sort_unstable();
    v.dedup();
    v
}

fn calcsml(count: usize, len1: usize, len2: usize) -> f32 {
    count as f32 / (len1 + len2 - count) as f32
}

/// `cnt_sml`.
fn cnt_sml(a: &[Trgm], b: &[Trgm]) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let (mut i, mut j, mut count) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            _ => {
                i += 1;
                j += 1;
                count += 1;
            }
        }
    }
    calcsml(count, a.len(), b.len())
}

/// `iterate_word_similarity`.
fn iterate_word_similarity(
    trg2indexes: &[usize],
    found: &[bool],
    ulen1: usize,
    len: usize,
    flags: u8,
    bounds: &[u8],
    threshold: f64,
) -> f32 {
    let strict = flags & STRICT != 0;
    let check = flags & CHECK_ONLY != 0;
    let (mut ulen2, mut count) = (0usize, 0usize);
    let mut lower: i64 = if strict { 0 } else { -1 };
    let mut smlr_max = 0.0f32;
    let mut lastpos = vec![-1i64; len];
    for (i, &ti) in trg2indexes.iter().enumerate() {
        if lower >= 0 || found[ti] {
            if lastpos[ti] < 0 {
                ulen2 += 1;
                if found[ti] {
                    count += 1;
                }
            }
            lastpos[ti] = i as i64;
        }
        let at_upper = if strict {
            bounds[i] & BOUND_RIGHT != 0
        } else {
            found[ti]
        };
        if !at_upper {
            continue;
        }
        let upper = i as i64;
        if lower == -1 {
            lower = upper;
            ulen2 = 1;
        }
        let mut smlr_cur = calcsml(count, ulen1, ulen2);
        let (mut tmp_count, mut tmp_ulen2) = (count, ulen2);
        let prev_lower = lower;
        let mut tl = lower;
        while tl <= upper {
            if !strict || bounds[tl as usize] & BOUND_LEFT != 0 {
                let tmp = calcsml(tmp_count, ulen1, tmp_ulen2);
                if tmp > smlr_cur {
                    smlr_cur = tmp;
                    ulen2 = tmp_ulen2;
                    lower = tl;
                    count = tmp_count;
                }
                if check && smlr_cur as f64 >= threshold {
                    break;
                }
            }
            let tti = trg2indexes[tl as usize];
            if lastpos[tti] == tl {
                tmp_ulen2 -= 1;
                if found[tti] {
                    tmp_count -= 1;
                }
            }
            tl += 1;
        }
        smlr_max = smlr_max.max(smlr_cur);
        if check && smlr_max as f64 >= threshold {
            break;
        }
        for tl in prev_lower..lower {
            let tti = trg2indexes[tl as usize];
            if lastpos[tti] == tl {
                lastpos[tti] = -1;
            }
        }
    }
    smlr_max
}

/// `calc_word_similarity`.
fn calc_word_similarity(m: CaseMode, s1: &[u8], s2: &[u8], flags: u8, threshold: f64) -> f32 {
    let (trg1, _) = generate_only(m, s1);
    let (trg2, bounds) = generate_only(m, s2);
    let (len1, len2) = (trg1.len(), trg2.len());
    // (trigram, index); the pattern's index is -1
    let mut ptrg: Vec<(Trgm, i64)> = trg1.iter().map(|&t| (t, -1)).collect();
    ptrg.extend(trg2.iter().enumerate().map(|(i, &t)| (t, i as i64)));
    ptrg.sort_unstable();
    let len = len1 + len2;
    let mut trg2indexes = vec![0usize; len2];
    let mut found = vec![false; len.max(1)];
    let (mut ulen1, mut j) = (0, 0);
    for i in 0..len {
        if i > 0 && ptrg[i - 1].0 != ptrg[i].0 {
            if found[j] {
                ulen1 += 1;
            }
            j += 1;
        }
        if ptrg[i].1 >= 0 {
            trg2indexes[ptrg[i].1 as usize] = j;
        } else {
            found[j] = true;
        }
    }
    if found[j] {
        ulen1 += 1;
    }
    iterate_word_similarity(&trg2indexes, &found, ulen1, len, flags, &bounds, threshold)
}

fn txt(d: &Datum) -> &[u8] {
    d.as_bytes()
}
fn f4(v: f32) -> Result<Datum> {
    Ok(Datum::from_f32(v))
}
fn boolean(b: bool) -> Result<Datum> {
    Ok(Datum::from_bool(b))
}

fn similarity<const M: u8>(a: &[Datum]) -> f32 {
    let m = CaseMode::from_u8(M);
    cnt_sml(&sorted_unique(m, txt(&a[0])), &sorted_unique(m, txt(&a[1])))
}

/// word similarity of pattern `a[0]` in text `a[1]` (`swap`: the
/// commutator operators).
fn word_sim<const M: u8>(a: &[Datum], flags: u8, swap: bool, threshold: f64) -> f32 {
    let (p, t) = if swap { (&a[1], &a[0]) } else { (&a[0], &a[1]) };
    calc_word_similarity(CaseMode::from_u8(M), txt(p), txt(t), flags, threshold)
}

fn show_trgm<const M: u8>(a: &[Datum]) -> Result<Datum> {
    let items = sorted_unique(CaseMode::from_u8(M), txt(&a[0]))
        .into_iter()
        .map(|t| {
            let t = t.map(|c| c as u8);
            // multibyte database: unprintable trigrams show as hex
            let printable = t.iter().all(|c| c.is_ascii_alphanumeric() || *c == b' ');
            Some(if printable {
                t.to_vec()
            } else {
                let v = (t[0] as u32) << 16 | (t[1] as u32) << 8 | t[2] as u32;
                format!("0x{v:06x}").into_bytes()
            })
        })
        .collect();
    ext::util::text_array(items)
}

fn unsupported(_: &[Datum]) -> Result<Datum> {
    Err(error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "pg_trgm index support is not supported yet"
    ))
}

macro_rules! dist {
    ($name:ident, $flags:expr, $swap:expr) => {
        fn $name<const M: u8>(a: &[Datum]) -> Result<Datum> {
            f4((1.0 - word_sim::<M>(a, $flags, $swap, 0.0) as f64) as f32)
        }
    };
}
dist!(word_dist, 0, false);
dist!(word_dist_comm, 0, true);
dist!(strict_dist, STRICT, false);
dist!(strict_dist_comm, STRICT, true);

/// Threshold GUC `(name, boot)`'s value, the boot value when unset.
fn threshold(cx: &dyn ext::Cx, (name, boot): (&str, f64)) -> Result<f64> {
    Ok(cx.guc(name)?.and_then(|v| v.parse().ok()).unwrap_or(boot))
}

/// A function of its (non-NULL) arguments and threshold GUC `g`.
fn with_threshold(
    cx: &dyn ext::Cx,
    a: &[Option<Datum>],
    g: (&str, f64),
    f: impl Fn(&[Datum], f64) -> Result<Datum>,
) -> Result<Option<Datum>> {
    let Some(args) = a.iter().cloned().collect::<Option<Vec<_>>>() else {
        return Ok(None);
    };
    f(&args, threshold(cx, g)?).map(Some)
}

/// `set_limit`: SetConfigOption, then the value read back.
// ponytail: no range check (0..1) on SET: the GUCs are placeholders, not defined.
fn set_limit(cx: &dyn ext::Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let Some(v) = &a[0] else { return Ok(None) };
    cx.set_guc(S.0, &v.as_f32().to_string())?;
    Ok(Some(Datum::from_f32(threshold(cx, S)? as f32)))
}

const S: (&str, f64) = ("pg_trgm.similarity_threshold", DEFAULT_SIMILARITY);
const W: (&str, f64) = ("pg_trgm.word_similarity_threshold", DEFAULT_WORD_SIMILARITY);
const X: (&str, f64) = (
    "pg_trgm.strict_word_similarity_threshold",
    DEFAULT_STRICT_WORD_SIMILARITY,
);
const CS: u8 = CHECK_ONLY | STRICT;

/// Every symbol under case mode `M`.
fn reg<const M: u8>(r: &mut Registry) {
    let strict: [(&'static str, StrictFn); 9] = [
        ("show_trgm", show_trgm::<M>),
        ("similarity", |a| f4(similarity::<M>(a))),
        ("word_similarity", |a| f4(word_sim::<M>(a, 0, false, 0.0))),
        ("strict_word_similarity", |a| {
            f4(word_sim::<M>(a, STRICT, false, 0.0))
        }),
        ("similarity_dist", |a| {
            f4((1.0 - similarity::<M>(a) as f64) as f32)
        }),
        ("word_similarity_dist_op", word_dist::<M>),
        ("word_similarity_dist_commutator_op", word_dist_comm::<M>),
        ("strict_word_similarity_dist_op", strict_dist::<M>),
        (
            "strict_word_similarity_dist_commutator_op",
            strict_dist_comm::<M>,
        ),
    ];
    // the ones that read or set the session's threshold GUCs
    let with_cx: [(&'static str, CxFn); 7] = [
        ("set_limit", set_limit),
        ("show_limit", |cx, a| {
            with_threshold(cx, a, S, |_, t| f4(t as f32))
        }),
        ("similarity_op", |cx, a| {
            with_threshold(cx, a, S, |a, t| boolean(similarity::<M>(a) as f64 >= t))
        }),
        ("word_similarity_op", |cx, a| {
            with_threshold(cx, a, W, |a, t| {
                boolean(word_sim::<M>(a, CHECK_ONLY, false, t) as f64 >= t)
            })
        }),
        ("word_similarity_commutator_op", |cx, a| {
            with_threshold(cx, a, W, |a, t| {
                boolean(word_sim::<M>(a, CHECK_ONLY, true, t) as f64 >= t)
            })
        }),
        ("strict_word_similarity_op", |cx, a| {
            with_threshold(cx, a, X, |a, t| {
                boolean(word_sim::<M>(a, CS, false, t) as f64 >= t)
            })
        }),
        ("strict_word_similarity_commutator_op", |cx, a| {
            with_threshold(cx, a, X, |a, t| {
                boolean(word_sim::<M>(a, CS, true, t) as f64 >= t)
            })
        }),
    ];
    for (s, f) in strict {
        r.add(s, Function::Strict(f));
    }
    for (s, f) in with_cx {
        r.add(s, Function::WithCx(f));
    }
    r.add("gin_extract_value_trgm", Function::Gin(gin::<M>));
    r.add("gtrgm_consistent", Function::Gist(gist::<M>));
    // the other support functions: the opclasses above stand for them
    for s in [
        "gtrgm_in",
        "gtrgm_out",
        "gtrgm_distance",
        "gtrgm_compress",
        "gtrgm_decompress",
        "gtrgm_penalty",
        "gtrgm_picksplit",
        "gtrgm_union",
        "gtrgm_same",
        "gin_extract_query_trgm",
        "gin_trgm_consistent",
        "gin_trgm_triconsistent",
        "gtrgm_options",
        "gin_extract_trgm",
    ] {
        r.add(s, Function::Strict(unsupported));
    }
}

/// The functions under the database ctype's case mode.
fn register(r: &mut Registry) {
    match r.database().case_mode {
        CaseMode::C => reg::<0>(r),
        CaseMode::Libc => reg::<1>(r),
        CaseMode::Simple => reg::<2>(r),
        CaseMode::Full => reg::<3>(r),
        CaseMode::Latin1 => reg::<4>(r),
        CaseMode::Latin2 => reg::<5>(r),
        CaseMode::Latin9 => reg::<6>(r),
    }
}

/// The session's thresholds in [`S`], [`W`], [`X`] order (boot values
/// without a session).
fn limits(cx: &dyn ext::Cx) -> [f64; 3] {
    [S, W, X].map(|g| threshold(cx, g).unwrap_or(g.1))
}

fn gin<const M: u8>(cx: &dyn ext::Cx) -> Result<Box<dyn GinOpclass>> {
    Ok(Box::new(TrgmGin {
        mode: CaseMode::from_u8(M),
        limits: limits(cx),
    }))
}

fn gist<const M: u8>(cx: &dyn ext::Cx, options: &[String]) -> Result<Arc<dyn GistOpclass>> {
    let siglen = options
        .iter()
        .find_map(|o| o.strip_prefix("siglen=")?.parse::<usize>().ok());
    Ok(Arc::new(TrgmGist {
        mode: CaseMode::from_u8(M),
        limits: limits(cx),
        siglen: siglen.unwrap_or(GIST_SIGLEN_DEFAULT),
    }))
}

// --- GIN support (trgm_gin.c) ---

const SIMILARITY_STRATEGY: u16 = 1;
const LIKE_STRATEGY: u16 = 3;
const ILIKE_STRATEGY: u16 = 4;
const REGEXP_STRATEGY: u16 = 5;
const REGEXP_ICASE_STRATEGY: u16 = 6;
const WORD_SIMILARITY_STRATEGY: u16 = 7;
const STRICT_WORD_SIMILARITY_STRATEGY: u16 = 9;
const EQUAL_STRATEGY: u16 = 11;

/// `trgm2int`.
fn trgm2int(t: &Trgm) -> i32 {
    ((t[0] as u8 as u32) << 16 | (t[1] as u8 as u32) << 8 | t[2] as u8 as u32) as i32
}

fn is_wildcard(b: u8) -> bool {
    b == b'_' || b == b'%'
}

/// `get_wildcard_part`: the next blank-padded word of a LIKE pattern (no
/// padding next to a wildcard) and where to go on from.
fn wildcard_part(m: CaseMode, s: &[u8], start: usize) -> Option<(Vec<u8>, usize)> {
    let (mut leading, mut trailing, mut esc) = (false, false, false);
    let mut b = start;
    while b < s.len() {
        let clen = mblen(&s[b..]);
        if esc {
            if is_word(m, &s[b..]) {
                break;
            }
            esc = false;
            leading = false;
        } else if s[b] == b'\\' {
            esc = true;
        } else if is_wildcard(s[b]) {
            leading = true;
        } else if is_word(m, &s[b..]) {
            break;
        } else {
            leading = false;
        }
        b += clen;
    }
    if b >= s.len() {
        return None;
    }
    let mut buf = Vec::new();
    if !leading {
        buf.extend_from_slice(&[b' '; LPADDING]);
    }
    let mut e = b;
    while e < s.len() {
        let clen = mblen(&s[e..]);
        if esc {
            if is_word(m, &s[e..]) {
                buf.extend_from_slice(&s[e..e + clen]);
            } else {
                e -= 1;
                break;
            }
            esc = false;
        } else if s[e] == b'\\' {
            esc = true;
        } else if is_wildcard(s[e]) {
            trailing = true;
            break;
        } else if is_word(m, &s[e..]) {
            buf.extend_from_slice(&s[e..e + clen]);
        } else {
            break;
        }
        e += clen;
    }
    if !trailing {
        buf.push(b' ');
    }
    Some((buf, e))
}

/// `generate_wildcard_trgm`: the trigrams every match of a LIKE pattern
/// has, sorted and unique.
fn wildcard_trgm(m: CaseMode, s: &[u8]) -> Vec<Trgm> {
    let mut out = Vec::new();
    if s.len() + LPADDING + 1 < 3 || s.is_empty() {
        return out;
    }
    let mut at = 0;
    while let Some((word, next)) = wildcard_part(m, s, at) {
        make_trigrams(&mut out, &m.lower(&word));
        at = next;
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// `gin_trgm_ops`, with the session's similarity thresholds
/// (in [`limits`] order).
///
/// ponytail: regular expressions (`~`, `~*`) extract no trigrams and scan
/// the whole index (trgm_regexp.c's NFA isn't ported); results are right.
struct TrgmGin {
    mode: CaseMode,
    limits: [f64; 3],
}

fn int_entries(t: &[Trgm]) -> Vec<Option<Datum>> {
    t.iter()
        .map(|t| Some(Datum::from_i32(trgm2int(t))))
        .collect()
}

fn bad_strategy(s: u16) -> PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "unrecognized strategy number: %d", s as i32
    )
}

impl GinOpclass for TrgmGin {
    fn extract_value(&self, v: &Datum) -> Result<Vec<Option<Datum>>> {
        Ok(int_entries(&sorted_unique(self.mode, txt(v))))
    }
    fn extract_query(&self, q: &Datum, strategy: u16) -> Result<GinQuery> {
        let trg = match strategy {
            SIMILARITY_STRATEGY
            | WORD_SIMILARITY_STRATEGY
            | STRICT_WORD_SIMILARITY_STRATEGY
            | EQUAL_STRATEGY => sorted_unique(self.mode, txt(q)),
            LIKE_STRATEGY | ILIKE_STRATEGY => wildcard_trgm(self.mode, txt(q)),
            REGEXP_STRATEGY | REGEXP_ICASE_STRATEGY => Vec::new(),
            s => return Err(bad_strategy(s)),
        };
        let entries = int_entries(&trg);
        Ok(GinQuery {
            partial: vec![false; entries.len()],
            search_mode: if entries.is_empty() {
                SEARCH_MODE_ALL
            } else {
                SEARCH_MODE_DEFAULT
            },
            entries,
            extra: Box::new(()),
        })
    }
    fn consistent(&self, _q: &GinQuery, strategy: u16, check: &[bool]) -> Result<bool> {
        let n = check.len();
        Ok(match strategy {
            SIMILARITY_STRATEGY | WORD_SIMILARITY_STRATEGY | STRICT_WORD_SIMILARITY_STRATEGY => {
                let limit = match strategy {
                    SIMILARITY_STRATEGY => self.limits[0],
                    WORD_SIMILARITY_STRATEGY => self.limits[1],
                    _ => self.limits[2],
                };
                let ntrue = check.iter().filter(|&&c| c).count();
                n != 0 && (ntrue as f32 / n as f32) as f64 >= limit
            }
            LIKE_STRATEGY | ILIKE_STRATEGY | EQUAL_STRATEGY => check.iter().all(|&c| c),
            REGEXP_STRATEGY | REGEXP_ICASE_STRATEGY => true,
            s => return Err(bad_strategy(s)),
        })
    }
}

// --- gist_trgm_ops (trgm_gist.c) ---

/// `SIGLEN_DEFAULT`.
const GIST_SIGLEN_DEFAULT: usize = 12;
const TRGM_ARRKEY: u8 = 0x01;
const TRGM_SIGNKEY: u8 = 0x02;
const TRGM_ALLISTRUE: u8 = 0x04;
const DISTANCE_STRATEGY: u16 = 2;
const WORD_DISTANCE_STRATEGY: u16 = 8;
const STRICT_WORD_DISTANCE_STRATEGY: u16 = 10;

/// `gist_trgm_ops` with signatures of `siglen` bytes and the session's
/// similarity thresholds (in [`limits`] order).
///
/// ponytail: regular expressions match every key (rechecked), as with
/// GIN: trgm_regexp.c's NFA isn't ported.
struct TrgmGist {
    mode: CaseMode,
    limits: [f64; 3],
    siglen: usize,
}

/// A decoded `TRGM` key.
enum GKey {
    Arr(Vec<Trgm>),
    Sign(Vec<u8>),
    AllTrue,
}

fn gkey(d: &Datum) -> GKey {
    let b = d.as_bytes();
    if b[0] & TRGM_ARRKEY != 0 {
        GKey::Arr(
            b[1..]
                .as_chunks::<3>()
                .0
                .iter()
                .map(|c| [c[0] as i8, c[1] as i8, c[2] as i8])
                .collect(),
        )
    } else if b[0] & TRGM_ALLISTRUE != 0 {
        GKey::AllTrue
    } else {
        GKey::Sign(b[1..].to_vec())
    }
}

fn gdatum(k: &GKey) -> Datum {
    let mut v = Vec::new();
    match k {
        GKey::Arr(a) => {
            v.push(TRGM_ARRKEY);
            for t in a {
                v.extend(t.iter().map(|&c| c as u8));
            }
        }
        GKey::Sign(s) => {
            v.push(TRGM_SIGNKEY);
            v.extend_from_slice(s);
        }
        GKey::AllTrue => v.push(TRGM_SIGNKEY | TRGM_ALLISTRUE),
    }
    Datum::from_bytes(v)
}

/// `CPTRGM` into an int32 (little-endian).
fn cptrgm(t: &Trgm) -> u32 {
    t[0] as u8 as u32 | (t[1] as u8 as u32) << 8 | (t[2] as u8 as u32) << 16
}

impl TrgmGist {
    /// `SIGLENBIT`.
    fn bits(&self) -> usize {
        self.siglen * 8 - 1
    }
    fn hashval(&self, v: u32) -> usize {
        v as usize % self.bits()
    }
    /// `makesign`.
    fn makesign(&self, a: &[Trgm]) -> Vec<u8> {
        let mut s = vec![0u8; self.siglen];
        let last = self.bits();
        s[last / 8] |= 1 << (last % 8);
        for t in a {
            let h = self.hashval(cptrgm(t));
            s[h / 8] |= 1 << (h % 8);
        }
        s
    }
    fn getbit(&self, s: &[u8], t: &Trgm) -> bool {
        let h = self.hashval(cptrgm(t));
        s[h / 8] >> (h % 8) & 1 != 0
    }
    /// `cnt_sml_sign_common`.
    fn count_sign(&self, q: &[Trgm], s: &[u8]) -> i32 {
        q.iter().filter(|t| self.getbit(s, t)).count() as i32
    }
    fn cache(&self, k: &GKey) -> Option<Vec<u8>> {
        match k {
            GKey::Arr(a) => Some(self.makesign(a)),
            GKey::AllTrue => None,
            GKey::Sign(s) => Some(s.clone()),
        }
    }
    /// `hemdistcache`.
    fn hemdist(&self, a: &Option<Vec<u8>>, b: &Option<Vec<u8>>) -> i32 {
        let bits = self.bits() as i32;
        let pop = |s: &[u8]| s.iter().map(|b| b.count_ones() as i32).sum::<i32>();
        match (a, b) {
            (None, None) => 0,
            (None, Some(s)) | (Some(s), None) => bits - pop(s),
            (Some(x), Some(y)) => x
                .iter()
                .zip(y)
                .map(|(p, q)| (p ^ q).count_ones() as i32)
                .sum(),
        }
    }
    fn limit(&self, strategy: u16) -> f64 {
        match strategy {
            SIMILARITY_STRATEGY => self.limits[0],
            WORD_SIMILARITY_STRATEGY => self.limits[1],
            _ => self.limits[2],
        }
    }
}

/// `cnt_sml` with `inexact`.
fn cnt_sml_inexact(a: &[Trgm], b: &[Trgm], inexact: bool) -> f32 {
    if !inexact {
        return cnt_sml(a, b);
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let (mut i, mut j, mut count) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            _ => {
                i += 1;
                j += 1;
                count += 1;
            }
        }
    }
    calcsml(count, a.len(), count)
}

/// `trgm_contained_by`.
fn contained_by(a: &[Trgm], b: &[Trgm]) -> bool {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => return false,
            std::cmp::Ordering::Greater => j += 1,
            _ => {
                i += 1;
                j += 1;
            }
        }
    }
    i == a.len()
}

impl GistOpclass for TrgmGist {
    fn has_compress(&self) -> bool {
        true
    }
    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        if leaf {
            return Ok(gdatum(&GKey::Arr(sorted_unique(self.mode, txt(v)))));
        }
        if let GKey::Sign(s) = gkey(v)
            && s.iter().take(self.siglen).all(|&b| b == 0xff)
        {
            return Ok(gdatum(&GKey::AllTrue));
        }
        Ok(v.clone())
    }
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        let mut base = vec![0u8; self.siglen];
        for k in keys {
            match gkey(k) {
                GKey::AllTrue => return Ok(gdatum(&GKey::AllTrue)),
                GKey::Sign(s) => {
                    for (b, x) in base.iter_mut().zip(&s) {
                        *b |= x;
                    }
                }
                GKey::Arr(a) => {
                    for t in &a {
                        let h = self.hashval(cptrgm(t));
                        base[h / 8] |= 1 << (h % 8);
                    }
                }
            }
        }
        Ok(gdatum(&GKey::Sign(base)))
    }
    fn penalty(&self, orig: &Datum, new: &Datum) -> Result<f32> {
        let o = gkey(orig);
        Ok(match gkey(new) {
            GKey::Arr(a) => {
                let sign = self.makesign(&a);
                match o {
                    GKey::AllTrue => {
                        let bits = self.bits() as i32;
                        let pop: i32 = sign.iter().map(|b| b.count_ones() as i32).sum();
                        (bits - pop) as f32 / (bits + 1) as f32
                    }
                    o => self.hemdist(&Some(sign), &self.cache(&o)) as f32,
                }
            }
            n => self.hemdist(&self.cache(&o), &self.cache(&n)) as f32,
        })
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        let n = keys.len();
        let mut cache: Vec<Option<Vec<u8>>> = vec![None; n + 1];
        for j in 1..=n {
            cache[j] = self.cache(&gkey(&keys[j - 1]));
        }
        let (mut s1, mut s2, mut waste) = (0usize, 0usize, -1);
        for k in 1..n {
            for j in k + 1..=n {
                let w = self.hemdist(&cache[j], &cache[k]);
                if w > waste {
                    waste = w;
                    s1 = k;
                    s2 = j;
                }
            }
        }
        if s1 == 0 || s2 == 0 {
            s1 = 1;
            s2 = 2;
        }
        let mut ul = cache[s1].clone();
        let mut ur = cache[s2].clone();
        let mut cost: Vec<(u16, i32)> = (1..=n)
            .map(|j| {
                let a = self.hemdist(&cache[s1], &cache[j]);
                let b = self.hemdist(&cache[s2], &cache[j]);
                (j as u16, (a - b).abs())
            })
            .collect();
        ext::util::pg_qsort(&mut cost, &mut |a, b| a.1.cmp(&b.1) as i32);
        let bits = self.bits() as i32;
        let pop = |s: &[u8]| s.iter().map(|b| b.count_ones() as i32).sum::<i32>();
        let size = |u: &Option<Vec<u8>>, c: &Option<Vec<u8>>| match (u, c) {
            (None, None) => 0,
            (None, Some(s)) | (Some(s), None) => bits - pop(s),
            (Some(x), Some(y)) => y
                .iter()
                .zip(x)
                .map(|(p, q)| (p ^ q).count_ones() as i32)
                .sum(),
        };
        let add = |u: &mut Option<Vec<u8>>, c: &Option<Vec<u8>>| match (u.as_mut(), c) {
            (None, _) => {}
            (Some(s), None) => s.fill(0xff),
            (Some(s), Some(x)) => {
                for (a, b) in s.iter_mut().zip(x) {
                    *a |= b;
                }
            }
        };
        let (mut left, mut right) = (Vec::new(), Vec::new());
        for &(j, _) in &cost {
            let ju = j as usize;
            if ju == s1 {
                left.push(j);
                continue;
            } else if ju == s2 {
                right.push(j);
                continue;
            }
            let a = size(&ul, &cache[ju]);
            let b = size(&ur, &cache[ju]);
            let d = left.len() as i32 - right.len() as i32;
            if (a as f64) < b as f64 + -((d * d * d) as f64) * 0.1 {
                add(&mut ul, &cache[ju]);
                left.push(j);
            } else {
                add(&mut ur, &cache[ju]);
                right.push(j);
            }
        }
        let d = |u: Option<Vec<u8>>| gdatum(&u.map_or(GKey::AllTrue, GKey::Sign));
        Ok(Split {
            left,
            right,
            ldatum: d(ul),
            rdatum: d(ur),
        })
    }
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        Ok(match (gkey(a), gkey(b)) {
            (GKey::AllTrue, GKey::AllTrue) => true,
            (GKey::AllTrue, _) | (GKey::Sign(_), GKey::AllTrue) => false,
            (GKey::Sign(x), GKey::Sign(y)) => x[..self.siglen] == y[..self.siglen],
            (GKey::Arr(x), GKey::Arr(y)) => x == y,
            _ => false,
        })
    }
    fn consistent(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        _subtype: u32,
        leaf: bool,
    ) -> Result<(bool, bool)> {
        let k = gkey(key);
        let q = txt(query);
        Ok(match strategy {
            SIMILARITY_STRATEGY | WORD_SIMILARITY_STRATEGY | STRICT_WORD_SIMILARITY_STRATEGY => {
                let recheck = strategy != SIMILARITY_STRATEGY;
                let qtrg = sorted_unique(self.mode, q);
                let limit = self.limit(strategy);
                let r = match &k {
                    GKey::Arr(a) if leaf => cnt_sml_inexact(&qtrg, a, recheck) as f64 >= limit,
                    GKey::AllTrue => true,
                    GKey::Sign(s) => {
                        let len = qtrg.len();
                        len != 0 && self.count_sign(&qtrg, s) as f64 / len as f64 >= limit
                    }
                    GKey::Arr(a) => cnt_sml_inexact(&qtrg, a, recheck) as f64 >= limit,
                };
                (r, recheck)
            }
            LIKE_STRATEGY | ILIKE_STRATEGY | EQUAL_STRATEGY => {
                let qtrg = if strategy == EQUAL_STRATEGY {
                    sorted_unique(self.mode, q)
                } else {
                    wildcard_trgm(self.mode, q)
                };
                let r = match &k {
                    GKey::Arr(a) => contained_by(&qtrg, a),
                    GKey::AllTrue => true,
                    GKey::Sign(s) => qtrg.iter().all(|t| self.getbit(s, t)),
                };
                (r, true)
            }
            REGEXP_STRATEGY | REGEXP_ICASE_STRATEGY => (true, true),
            s => return Err(bad_strategy(s)),
        })
    }
    fn has_distance(&self) -> bool {
        true
    }
    fn distance(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        _subtype: u32,
        leaf: bool,
    ) -> Result<(f64, bool)> {
        let qtrg = sorted_unique(self.mode, txt(query));
        match strategy {
            DISTANCE_STRATEGY | WORD_DISTANCE_STRATEGY | STRICT_WORD_DISTANCE_STRATEGY => {
                let recheck = strategy != DISTANCE_STRATEGY;
                let k = gkey(key);
                let d = match &k {
                    GKey::Arr(a) if leaf => 1.0 - cnt_sml_inexact(&qtrg, a, recheck) as f64,
                    GKey::AllTrue => 0.0,
                    GKey::Sign(s) => {
                        let len = qtrg.len();
                        if len == 0 {
                            -1.0
                        } else {
                            1.0 - self.count_sign(&qtrg, s) as f64 / len as f64
                        }
                    }
                    GKey::Arr(a) => 1.0 - cnt_sml_inexact(&qtrg, a, recheck) as f64,
                };
                Ok((d, recheck))
            }
            s => Err(bad_strategy(s)),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn wildcard() {
        let show = |s: &str| -> Vec<String> {
            wildcard_trgm(CaseMode::C, s.as_bytes())
                .iter()
                .map(|t| t.iter().map(|&c| c as u8 as char).collect())
                .collect()
        };
        assert_eq!(show("%foo%"), ["foo"]);
        assert_eq!(show("foo%"), ["  f", " fo", "foo"]);
        assert!(show("%ab%").is_empty());
        assert_eq!(show("%Foo_bar"), ["ar ", "bar", "foo"]);
    }

    use super::*;

    fn t(s: &str) -> Datum {
        Datum::from_bytes(s.as_bytes())
    }
    fn show(s: &str) -> Vec<String> {
        sorted_unique(CaseMode::C, s.as_bytes())
            .iter()
            .map(|t| String::from_utf8_lossy(&t.map(|c| c as u8)).into_owned())
            .collect()
    }

    #[test]
    fn trigrams() {
        assert_eq!(show("a b"), ["  a", "  b", " a ", " b "]);
        assert!(show("").is_empty());
        assert!(show("(*&^$@%@").is_empty());
        assert_eq!(show("Cat"), ["  c", " ca", "at ", "cat"]);
    }

    #[test]
    fn similarities() {
        assert_eq!(similarity::<0>(&[t("word"), t("word")]), 1.0);
        assert_eq!(
            word_sim::<0>(&[t("word"), t("two words")], 0, false, 0.0),
            0.8
        );
        assert!(word_sim::<0>(&[t("word"), t("two words")], STRICT, false, 0.0) < 0.8);
        assert_eq!(legacy_crc32(b""), 0);
    }
}
