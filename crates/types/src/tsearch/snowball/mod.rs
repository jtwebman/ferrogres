//! The Snowball runtime (src/backend/snowball/libstemmer/{api,utilities}.c)
//! and the UTF-8 stemmers, translated from upstream's generated C by
//! `crates/types/tools/snowball_gen.py`.

mod arabic;
mod armenian;
mod basque;
mod catalan;
mod danish;
mod dutch;
mod dutch_porter;
mod english;
mod esperanto;
mod estonian;
mod finnish;
mod french;
mod german;
mod greek;
mod hindi;
mod hungarian;
mod indonesian;
mod irish;
mod italian;
mod lithuanian;
mod nepali;
mod norwegian;
mod polish;
mod porter;
mod portuguese;
mod romanian;
mod russian;
mod serbian;
mod spanish;
mod swedish;
mod tamil;
mod turkish;
mod yiddish;

/// `struct SN_env` plus the stemmer's own variables (`SN_local`).
pub struct Env<L> {
    /// The word; its length is `SIZE(p)`.
    pub p: Vec<u8>,
    pub c: i32,
    pub l: i32,
    pub lb: i32,
    pub bra: i32,
    pub ket: i32,
    pub af: i32,
    pub x: L,
}

/// `struct among`.
pub struct Among {
    pub s: &'static [u8],
    pub substring_i: i32,
    pub result: i32,
    pub function: i32,
}

/// A stemmer: the word (lower-cased UTF-8) in, the stem out.
pub type Stemmer = fn(&[u8]) -> Vec<u8>;

macro_rules! stemmers {
    ($($name:literal => $m:ident),* $(,)?) => {
        /// The UTF-8 stemmer for a language (`locate_stem_module`; names are
        /// matched case-insensitively there).
        pub fn stemmer(lang: &str) -> Option<Stemmer> {
            $( if lang.eq_ignore_ascii_case($name) {
                return Some(|w| {
                    let mut z = Env::new(w, $m::Local::default());
                    $m::stem(&mut z);
                    z.result(w)
                });
            } )*
            None
        }
        /// Languages with a stemmer.
        pub const LANGUAGES: &[&str] = &[$($name),*];
    };
}

stemmers! {
    "arabic" => arabic, "armenian" => armenian, "basque" => basque, "catalan" => catalan,
    "danish" => danish, "dutch" => dutch, "dutch_porter" => dutch_porter, "english" => english,
    "esperanto" => esperanto, "estonian" => estonian, "finnish" => finnish, "french" => french,
    "german" => german, "greek" => greek, "hindi" => hindi, "hungarian" => hungarian,
    "indonesian" => indonesian, "irish" => irish, "italian" => italian,
    "lithuanian" => lithuanian, "nepali" => nepali, "norwegian" => norwegian,
    "porter" => porter, "polish" => polish, "portuguese" => portuguese,
    "romanian" => romanian, "russian" => russian, "serbian" => serbian, "spanish" => spanish,
    "swedish" => swedish, "tamil" => tamil, "turkish" => turkish, "yiddish" => yiddish,
}

impl<L> Env<L> {
    /// `SN_new_env` + `SN_set_current`.
    fn new(w: &[u8], x: L) -> Env<L> {
        Env {
            p: w.to_vec(),
            c: 0,
            l: w.len() as i32,
            lb: 0,
            bra: 0,
            ket: 0,
            af: 0,
            x,
        }
    }
    /// dsnowball_lexize: the stem if the stemmer left one, else the input.
    fn result(&self, w: &[u8]) -> Vec<u8> {
        if self.l > 0 {
            self.p[..self.l as usize].to_vec()
        } else {
            w.to_vec()
        }
    }
}

pub fn skip_utf8(p: &[u8], mut c: i32, limit: i32, mut n: i32) -> i32 {
    if n < 0 {
        return -1;
    }
    while n > 0 {
        if c >= limit {
            return -1;
        }
        let b = p[c as usize];
        c += 1;
        if b >= 0xC0 {
            while c < limit {
                let b = p[c as usize];
                if !(0x80..0xC0).contains(&b) {
                    break;
                }
                c += 1;
            }
        }
        n -= 1;
    }
    c
}

pub fn skip_b_utf8(p: &[u8], mut c: i32, limit: i32, mut n: i32) -> i32 {
    if n < 0 {
        return -1;
    }
    while n > 0 {
        if c <= limit {
            return -1;
        }
        c -= 1;
        let b = p[c as usize];
        if b >= 0x80 {
            while c > limit {
                let b = p[c as usize];
                if b >= 0xC0 {
                    break;
                }
                c -= 1;
            }
        }
        n -= 1;
    }
    c
}

fn get_utf8(p: &[u8], c: i32, l: i32) -> (i32, i32) {
    if c >= l {
        return (0, 0);
    }
    let mut c = c as usize;
    let l = l as usize;
    let b0 = p[c] as i32;
    c += 1;
    if b0 < 0xC0 || c == l {
        return (1, b0);
    }
    let b1 = p[c] as i32 & 0x3F;
    c += 1;
    if b0 < 0xE0 || c == l {
        return (2, (b0 & 0x1F) << 6 | b1);
    }
    let b2 = p[c] as i32 & 0x3F;
    c += 1;
    if b0 < 0xF0 || c == l {
        return (3, (b0 & 0xF) << 12 | b1 << 6 | b2);
    }
    (
        4,
        (b0 & 0x7) << 18 | b1 << 12 | b2 << 6 | (p[c] as i32 & 0x3F),
    )
}

fn get_b_utf8(p: &[u8], c: i32, lb: i32) -> (i32, i32) {
    if c <= lb {
        return (0, 0);
    }
    let mut c = c;
    c -= 1;
    let mut b = p[c as usize] as i32;
    if b < 0x80 || c == lb {
        return (1, b);
    }
    let mut a = b & 0x3F;
    c -= 1;
    b = p[c as usize] as i32;
    if b >= 0xC0 || c == lb {
        return (2, (b & 0x1F) << 6 | a);
    }
    a |= (b & 0x3F) << 6;
    c -= 1;
    b = p[c as usize] as i32;
    if b >= 0xE0 || c == lb {
        return (3, (b & 0xF) << 12 | a);
    }
    c -= 1;
    (4, (p[c as usize] as i32 & 0x7) << 18 | (b & 0x3F) << 12 | a)
}

fn out_of(s: &[u8], ch: i32, min: i32, max: i32) -> bool {
    let ch2 = ch - min;
    ch > max || ch2 < 0 || (s[(ch2 >> 3) as usize] & (1 << (ch2 & 7))) == 0
}

pub fn in_grouping_u<L>(z: &mut Env<L>, s: &[u8], min: i32, max: i32, repeat: i32) -> i32 {
    loop {
        let (w, ch) = get_utf8(&z.p, z.c, z.l);
        if w == 0 {
            return -1;
        }
        if out_of(s, ch, min, max) {
            return w;
        }
        z.c += w;
        if repeat == 0 {
            return 0;
        }
    }
}

pub fn in_grouping_b_u<L>(z: &mut Env<L>, s: &[u8], min: i32, max: i32, repeat: i32) -> i32 {
    loop {
        let (w, ch) = get_b_utf8(&z.p, z.c, z.lb);
        if w == 0 {
            return -1;
        }
        if out_of(s, ch, min, max) {
            return w;
        }
        z.c -= w;
        if repeat == 0 {
            return 0;
        }
    }
}

pub fn out_grouping_u<L>(z: &mut Env<L>, s: &[u8], min: i32, max: i32, repeat: i32) -> i32 {
    loop {
        let (w, ch) = get_utf8(&z.p, z.c, z.l);
        if w == 0 {
            return -1;
        }
        if !out_of(s, ch, min, max) {
            return w;
        }
        z.c += w;
        if repeat == 0 {
            return 0;
        }
    }
}

pub fn out_grouping_b_u<L>(z: &mut Env<L>, s: &[u8], min: i32, max: i32, repeat: i32) -> i32 {
    loop {
        let (w, ch) = get_b_utf8(&z.p, z.c, z.lb);
        if w == 0 {
            return -1;
        }
        if !out_of(s, ch, min, max) {
            return w;
        }
        z.c -= w;
        if repeat == 0 {
            return 0;
        }
    }
}

pub fn eq_s<L>(z: &mut Env<L>, s_size: i32, s: &[u8]) -> i32 {
    if z.l - z.c < s_size || z.p[z.c as usize..(z.c + s_size) as usize] != s[..s_size as usize] {
        return 0;
    }
    z.c += s_size;
    1
}

pub fn eq_s_b<L>(z: &mut Env<L>, s_size: i32, s: &[u8]) -> i32 {
    if z.c - z.lb < s_size || z.p[(z.c - s_size) as usize..z.c as usize] != s[..s_size as usize] {
        return 0;
    }
    z.c -= s_size;
    1
}

pub fn find_among<L>(z: &mut Env<L>, v: &[Among], call: Option<fn(&mut Env<L>) -> i32>) -> i32 {
    let (mut i, mut j) = (0i32, v.len() as i32);
    let c = z.c;
    let l = z.l;
    let (mut common_i, mut common_j) = (0i32, 0i32);
    let mut first_key_inspected = false;
    loop {
        let k = i + ((j - i) >> 1);
        let mut diff = 0i32;
        let mut common = common_i.min(common_j);
        let w = &v[k as usize];
        let mut i2 = common;
        while i2 < w.s.len() as i32 {
            if c + common == l {
                diff = -1;
                break;
            }
            diff = z.p[(c + common) as usize] as i32 - w.s[i2 as usize] as i32;
            if diff != 0 {
                break;
            }
            common += 1;
            i2 += 1;
        }
        if diff < 0 {
            j = k;
            common_j = common;
        } else {
            i = k;
            common_i = common;
        }
        if j - i <= 1 {
            if i > 0 || j == i || first_key_inspected {
                break;
            }
            first_key_inspected = true;
        }
    }
    let mut wi = i as usize;
    loop {
        let w = &v[wi];
        if common_i >= w.s.len() as i32 {
            z.c = c + w.s.len() as i32;
            if w.function == 0 {
                return w.result;
            }
            z.af = w.function;
            if call.expect("among function")(z) != 0 {
                z.c = c + w.s.len() as i32;
                return w.result;
            }
        }
        if w.substring_i == 0 {
            return 0;
        }
        wi = (wi as i32 + w.substring_i) as usize;
    }
}

pub fn find_among_b<L>(z: &mut Env<L>, v: &[Among], call: Option<fn(&mut Env<L>) -> i32>) -> i32 {
    let (mut i, mut j) = (0i32, v.len() as i32);
    let c = z.c;
    let lb = z.lb;
    let (mut common_i, mut common_j) = (0i32, 0i32);
    let mut first_key_inspected = false;
    loop {
        let k = i + ((j - i) >> 1);
        let mut diff = 0i32;
        let mut common = common_i.min(common_j);
        let w = &v[k as usize];
        let mut i2 = w.s.len() as i32 - 1 - common;
        while i2 >= 0 {
            if c - common == lb {
                diff = -1;
                break;
            }
            diff = z.p[(c - 1 - common) as usize] as i32 - w.s[i2 as usize] as i32;
            if diff != 0 {
                break;
            }
            common += 1;
            i2 -= 1;
        }
        if diff < 0 {
            j = k;
            common_j = common;
        } else {
            i = k;
            common_i = common;
        }
        if j - i <= 1 {
            if i > 0 || j == i || first_key_inspected {
                break;
            }
            first_key_inspected = true;
        }
    }
    let mut wi = i as usize;
    loop {
        let w = &v[wi];
        if common_i >= w.s.len() as i32 {
            z.c = c - w.s.len() as i32;
            if w.function == 0 {
                return w.result;
            }
            z.af = w.function;
            if call.expect("among function")(z) != 0 {
                z.c = c - w.s.len() as i32;
                return w.result;
            }
        }
        if w.substring_i == 0 {
            return 0;
        }
        wi = (wi as i32 + w.substring_i) as usize;
    }
}

/// `replace_s`.
pub fn replace_s<L>(z: &mut Env<L>, c_bra: i32, c_ket: i32, s_size: i32, s: &[u8]) -> i32 {
    let adjustment = s_size - (c_ket - c_bra);
    if adjustment != 0 {
        let tail = z.p[c_ket as usize..].to_vec();
        z.p.truncate(c_ket as usize);
        z.p.resize((c_ket + adjustment).max(0) as usize, 0);
        z.p.extend_from_slice(&tail);
        z.l += adjustment;
        if z.c >= c_ket {
            z.c += adjustment;
        } else if z.c > c_bra {
            z.c = c_bra;
        }
    }
    if s_size != 0 {
        z.p[c_bra as usize..(c_bra + s_size) as usize].copy_from_slice(&s[..s_size as usize]);
    }
    0
}

fn slice_check<L>(z: &Env<L>) -> i32 {
    if z.bra < 0 || z.bra > z.ket || z.ket > z.l || z.l > z.p.len() as i32 {
        return -1;
    }
    0
}

pub fn slice_from_s<L>(z: &mut Env<L>, s_size: i32, s: &[u8]) -> i32 {
    if slice_check(z) < 0 {
        return -1;
    }
    let (b, k) = (z.bra, z.ket);
    replace_s(z, b, k, s_size, s);
    z.ket = z.bra + s_size;
    0
}

pub fn slice_del<L>(z: &mut Env<L>) -> i32 {
    if slice_check(z) < 0 {
        return -1;
    }
    let slice_size = z.ket - z.bra;
    if slice_size != 0 {
        z.p.drain(z.bra as usize..z.ket as usize);
        z.l -= slice_size;
        if z.c >= z.ket {
            z.c -= slice_size;
        } else if z.c > z.bra {
            z.c = z.bra;
        }
    }
    z.ket = z.bra;
    0
}

pub fn insert_s<L>(z: &mut Env<L>, bra: i32, ket: i32, s_size: i32, s: &[u8]) -> i32 {
    replace_s(z, bra, ket, s_size, s);
    if bra <= z.ket {
        let adjustment = s_size - (ket - bra);
        z.ket += adjustment;
        if bra <= z.bra {
            z.bra += adjustment;
        }
    }
    0
}

pub fn slice_to<L>(z: &mut Env<L>, p: &mut Vec<u8>) -> i32 {
    if slice_check(z) < 0 {
        return -1;
    }
    *p = z.p[z.bra as usize..z.ket as usize].to_vec();
    0
}

pub fn len_utf8(p: &[u8]) -> i32 {
    p.iter().filter(|&&b| !(0x80..0xC0).contains(&b)).count() as i32
}

#[cfg(test)]
mod tests {
    #[test]
    fn english() {
        let s = super::stemmer("english").unwrap();
        for (w, want) in [
            ("running", "run"),
            ("skies", "sky"),
            ("generously", "generous"),
            ("consignment", "consign"),
            ("abilities", "abil"),
            ("postgresql", "postgresql"),
        ] {
            assert_eq!(String::from_utf8(s(w.as_bytes())).unwrap(), want, "{w}");
        }
    }
}
