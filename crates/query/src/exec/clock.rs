//! The EXPLAIN ANALYZE clock (portability/instr_time.h INSTR_TIME_SET_CURRENT).
//! macOS: `std::time::Instant` goes through clock_gettime_nsec_np, which
//! calls mach_absolute_time and mach_timebase_info on every read; read the
//! counter itself and scale once per node call, as stock does.
// unsafe-ffi-only: plain OS calls with no input data

#[cfg(target_os = "macos")]
mod imp {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    unsafe extern "C" {
        fn mach_absolute_time() -> u64;
        fn mach_timebase_info(info: *mut [u32; 2]) -> i32;
    }
    /// numer << 32 | denom (0 until read).
    static BASE: AtomicU64 = AtomicU64::new(0);

    #[inline]
    pub fn now() -> u64 {
        // SAFETY: no arguments, no side effects.
        unsafe { mach_absolute_time() }
    }

    pub fn secs(ticks: u64) -> f64 {
        let mut b = BASE.load(Relaxed);
        if b == 0 {
            let mut i = [0u32; 2];
            // SAFETY: writes the two u32 of `i`.
            unsafe { mach_timebase_info(&mut i) };
            b = (i[0] as u64) << 32 | i[1] as u64;
            BASE.store(b, Relaxed);
        }
        ticks as f64 * (b >> 32) as f64 / (b & 0xffff_ffff) as f64 * 1e-9
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::sync::OnceLock;
    use std::time::Instant;
    static T0: OnceLock<Instant> = OnceLock::new();
    #[inline]
    pub fn now() -> u64 {
        T0.get_or_init(Instant::now).elapsed().as_nanos() as u64
    }
    pub fn secs(ticks: u64) -> f64 {
        ticks as f64 * 1e-9
    }
}

pub use imp::{now, secs};
