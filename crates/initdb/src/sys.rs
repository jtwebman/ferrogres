//! The few OS calls initdb needs: `setlocale` and `nl_langinfo` to vet and
//! canonicalize locale names, `umask`.
// unsafe-ffi-only: setlocale/nl_langinfo/umask on strings we own; no untrusted input parsed.

use std::ffi::{CStr, CString, c_char, c_int};

#[cfg(target_os = "macos")]
type ModeT = u16;
#[cfg(not(target_os = "macos"))]
type ModeT = u32;

unsafe extern "C" {
    fn setlocale(category: c_int, locale: *const c_char) -> *const c_char;
    fn nl_langinfo(item: c_int) -> *const c_char;
    fn umask(mask: ModeT) -> ModeT;
}

// <locale.h> / <langinfo.h> values
#[cfg(target_os = "macos")]
mod k {
    pub const LC_COLLATE: i32 = 1;
    pub const LC_CTYPE: i32 = 2;
    pub const LC_MONETARY: i32 = 3;
    pub const LC_NUMERIC: i32 = 4;
    pub const LC_TIME: i32 = 5;
    pub const LC_MESSAGES: i32 = 6;
    pub const CODESET: i32 = 0;
    pub const D_FMT: i32 = 1;
}
#[cfg(not(target_os = "macos"))]
mod k {
    pub const LC_CTYPE: i32 = 0;
    pub const LC_NUMERIC: i32 = 1;
    pub const LC_TIME: i32 = 2;
    pub const LC_COLLATE: i32 = 3;
    pub const LC_MONETARY: i32 = 4;
    pub const LC_MESSAGES: i32 = 5;
    pub const CODESET: i32 = 14;
    pub const D_FMT: i32 = 0x20029;
}
pub use k::{LC_COLLATE, LC_CTYPE, LC_MESSAGES, LC_MONETARY, LC_NUMERIC, LC_TIME};

fn cstr(p: *const c_char) -> Option<String> {
    // SAFETY: setlocale/nl_langinfo return NULL or a NUL-terminated string
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

/// `setlocale(category, locale)`; `None` = NULL (query) / failure.
pub fn set_locale(category: i32, locale: Option<&str>) -> Option<String> {
    let c = locale.map(|l| CString::new(l).unwrap_or_default());
    // SAFETY: valid C string or NULL
    cstr(unsafe {
        setlocale(
            category,
            c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
        )
    })
}

/// Run `f` with `category` set to `locale`, then restore (initdb's
/// save_global_locale / restore_global_locale).
pub fn with_locale<T>(category: i32, locale: &str, f: impl FnOnce(Option<String>) -> T) -> T {
    let saved = set_locale(category, None);
    let r = f(set_locale(category, Some(locale)));
    if let Some(s) = saved {
        set_locale(category, Some(&s));
    }
    r
}

/// `nl_langinfo(CODESET)` of the current locale.
pub fn codeset() -> String {
    // SAFETY: plain query
    cstr(unsafe { nl_langinfo(k::CODESET) }).unwrap_or_default()
}

/// `nl_langinfo(D_FMT)`: strftime's `%x` format of the current locale.
pub fn date_format() -> String {
    // SAFETY: plain query
    cstr(unsafe { nl_langinfo(k::D_FMT) }).unwrap_or_default()
}

pub fn set_umask(mask: u32) {
    // SAFETY: plain call
    unsafe { umask(mask as ModeT) };
}
