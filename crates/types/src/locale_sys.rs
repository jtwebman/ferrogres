//! The OS locale calls behind `lc_monetary`, `lc_numeric` and `lc_time`:
//! `newlocale` + `localeconv` and `strftime_l`, like pg_locale.c's
//! pg_localeconv_r and cache_locale_time. A thread-local `uselocale` makes
//! `localeconv` answer for the named locale without touching the process one.
// unsafe-ffi-only: newlocale/uselocale/localeconv/strftime_l on a locale name and a local struct tm; no input data parsed.

use std::ffi::{CStr, CString, c_char, c_int, c_long, c_void};

#[repr(C)]
struct Lconv {
    decimal_point: *const c_char,
    thousands_sep: *const c_char,
    grouping: *const c_char,
    int_curr_symbol: *const c_char,
    currency_symbol: *const c_char,
    mon_decimal_point: *const c_char,
    mon_thousands_sep: *const c_char,
    mon_grouping: *const c_char,
    positive_sign: *const c_char,
    negative_sign: *const c_char,
    int_frac_digits: c_char,
    frac_digits: c_char,
    p_cs_precedes: c_char,
    p_sep_by_space: c_char,
    n_cs_precedes: c_char,
    n_sep_by_space: c_char,
    p_sign_posn: c_char,
    n_sign_posn: c_char,
}

#[repr(C)]
struct Tm {
    sec: c_int,
    min: c_int,
    hour: c_int,
    mday: c_int,
    mon: c_int,
    year: c_int,
    wday: c_int,
    yday: c_int,
    isdst: c_int,
    gmtoff: c_long,
    zone: *const c_char,
}

type LocaleT = *mut c_void;

unsafe extern "C" {
    fn newlocale(mask: c_int, name: *const c_char, base: LocaleT) -> LocaleT;
    fn freelocale(l: LocaleT);
    fn uselocale(l: LocaleT) -> LocaleT;
    fn localeconv() -> *const Lconv;
    fn strftime_l(
        buf: *mut c_char,
        max: usize,
        fmt: *const c_char,
        tm: *const Tm,
        l: LocaleT,
    ) -> usize;
}

// LC_ALL_MASK
#[cfg(target_os = "macos")]
const LC_ALL_MASK: c_int = 0x3f;
#[cfg(not(target_os = "macos"))]
const LC_ALL_MASK: c_int = 0x1fbf;

/// What `localeconv()` says for one locale; text is in the locale's own encoding.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct RawConv {
    pub decimal_point: Vec<u8>,
    pub thousands_sep: Vec<u8>,
    pub currency_symbol: Vec<u8>,
    pub mon_decimal_point: Vec<u8>,
    pub mon_thousands_sep: Vec<u8>,
    pub mon_grouping: Vec<u8>,
    pub positive_sign: Vec<u8>,
    pub negative_sign: Vec<u8>,
    pub frac_digits: i32,
    pub p_cs_precedes: i32,
    pub p_sep_by_space: i32,
    pub n_cs_precedes: i32,
    pub n_sep_by_space: i32,
    pub p_sign_posn: i32,
    pub n_sign_posn: i32,
}

fn new_locale(name: &str) -> Option<LocaleT> {
    let c = CString::new(name).ok()?;
    // SAFETY: valid C string, no base locale
    let l = unsafe { newlocale(LC_ALL_MASK, c.as_ptr(), std::ptr::null_mut()) };
    (!l.is_null()).then_some(l)
}

/// Does the OS know this locale name (`check_locale`'s newlocale test)?
pub fn exists(name: &str) -> bool {
    new_locale(name).is_some_and(|l| {
        // SAFETY: l came from newlocale
        unsafe { freelocale(l) };
        true
    })
}

fn bytes(p: *const c_char) -> Vec<u8> {
    // SAFETY: lconv strings are NUL-terminated (or NULL, treated as empty)
    if p.is_null() {
        vec![]
    } else {
        unsafe { CStr::from_ptr(p) }.to_bytes().to_vec()
    }
}

pub fn localeconv_of(name: &str) -> Option<RawConv> {
    let l = new_locale(name)?;
    // SAFETY: switch this thread to `l`, copy what localeconv returns before
    // anything else can change it, switch back, free
    let r = unsafe {
        let old = uselocale(l);
        let c = &*localeconv();
        let r = RawConv {
            decimal_point: bytes(c.decimal_point),
            thousands_sep: bytes(c.thousands_sep),
            currency_symbol: bytes(c.currency_symbol),
            mon_decimal_point: bytes(c.mon_decimal_point),
            mon_thousands_sep: bytes(c.mon_thousands_sep),
            mon_grouping: bytes(c.mon_grouping),
            positive_sign: bytes(c.positive_sign),
            negative_sign: bytes(c.negative_sign),
            frac_digits: c.frac_digits as i32,
            p_cs_precedes: c.p_cs_precedes as i32,
            p_sep_by_space: c.p_sep_by_space as i32,
            n_cs_precedes: c.n_cs_precedes as i32,
            n_sep_by_space: c.n_sep_by_space as i32,
            p_sign_posn: c.p_sign_posn as i32,
            n_sign_posn: c.n_sign_posn as i32,
        };
        uselocale(old);
        freelocale(l);
        r
    };
    Some(r)
}

/// `[abbreviated days, full days, abbreviated months, full months]` (days
/// Sunday first), from strftime `%a %A %b %B`, in the locale's encoding.
pub type Names = [Vec<Vec<u8>>; 4];

pub fn time_names_of(name: &str) -> Option<Names> {
    let l = new_locale(name)?;
    let one = |fmt: &[u8], wday: c_int, mon: c_int| -> Option<Vec<u8>> {
        let tm = Tm {
            sec: 0,
            min: 0,
            hour: 0,
            mday: 1,
            mon,
            year: 100,
            wday,
            yday: 0,
            isdst: 0,
            gmtoff: 0,
            zone: std::ptr::null(),
        };
        let mut buf = [0 as c_char; 256];
        let f = [fmt, b"\0"].concat();
        // SAFETY: buf and f are valid for the lengths given; f is NUL-terminated
        let n = unsafe { strftime_l(buf.as_mut_ptr(), buf.len(), f.as_ptr().cast(), &tm, l) };
        #[allow(clippy::unnecessary_cast)] // c_char is u8 on aarch64 Linux, i8 on macOS
        (n > 0).then(|| buf[..n].iter().map(|&c| c as u8).collect())
    };
    let r = (|| {
        let mut out: Names = Default::default();
        for i in 0..7 {
            out[0].push(one(b"%a", i, 0)?);
            out[1].push(one(b"%A", i, 0)?);
        }
        for i in 0..12 {
            out[2].push(one(b"%b", 0, i)?);
            out[3].push(one(b"%B", 0, i)?);
        }
        Some(out)
    })();
    // SAFETY: l came from newlocale
    unsafe { freelocale(l) };
    r
}
