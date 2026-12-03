//! The platform libm's erf, erfc, tgamma and lgamma, which Rust's std doesn't
//! have; stock calls the same functions, so results agree digit for digit.
// unsafe-ffi-only: four pure libm calls on plain f64 values; no input data to fuzz.

mod sys {
    unsafe extern "C" {
        pub fn erf(x: f64) -> f64;
        pub fn erfc(x: f64) -> f64;
        pub fn tgamma(x: f64) -> f64;
        pub fn lgamma_r(x: f64, sign: *mut i32) -> f64;
    }
}

pub fn erf(x: f64) -> f64 {
    unsafe { sys::erf(x) }
}
pub fn erfc(x: f64) -> f64 {
    unsafe { sys::erfc(x) }
}
pub fn tgamma(x: f64) -> f64 {
    unsafe { sys::tgamma(x) }
}
pub fn lgamma(x: f64) -> f64 {
    let mut sign = 0;
    unsafe { sys::lgamma_r(x, &mut sign) }
}
