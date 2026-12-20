//! `check_stack_depth` (utils/misc/stack_depth.c): error out of deep
//! recursion before the thread's stack overflows (which aborts the whole
//! server, not just the session).
//!
//! The base and limit are per thread, like the stack itself: a session
//! thread calls [`set_stack_base`] when it starts and
//! [`set_max_stack_depth`] when `max_stack_depth` may have changed. On a
//! thread that never set a base the check does nothing.

use crate::{Arg, PgError, Result, Severity, sqlstate};
use std::cell::Cell;

/// Our frames are bigger than C's: `max_stack_depth` kB allow this many
/// times as much Rust stack (about stock's recursion depth in a release
/// build; debug builds' frames are ~20 times bigger still, so they get
/// all of the thread's stack).
const FRAME_FACTOR: usize = if cfg!(debug_assertions) { 1000 } else { 10 };
/// Stack left unchecked between two checks (the deepest frames between
/// recursion points, and the error path itself).
const MARGIN: usize = 4 << 20;

thread_local! {
    /// (stack base address, thread stack size, max_stack_depth in kB)
    static STACK: Cell<(usize, usize, i32)> = const { Cell::new((0, 0, 2048)) };
    /// The lowest stack address allowed (the stack grows down on every
    /// target we build for): one compare per check (0: no base set, so
    /// never too deep).
    static LOWEST: Cell<usize> = const { Cell::new(0) };
}

fn set(v: (usize, usize, i32)) {
    STACK.with(|s| s.set(v));
    let (base, size, kb) = v;
    let limit = (kb.max(100) as usize * 1024 * FRAME_FACTOR).min(size.saturating_sub(MARGIN));
    LOWEST.with(|l| {
        l.set(if base == 0 {
            0
        } else {
            base.saturating_sub(limit)
        })
    });
}

fn here() -> usize {
    let x = 0u8;
    std::hint::black_box(&x) as *const u8 as usize
}

/// `set_stack_base`: the calling frame is the base of a thread whose stack
/// is `size` bytes.
pub fn set_stack_base(size: usize) {
    let (_, _, kb) = STACK.with(Cell::get);
    set((here(), size, kb));
}

/// Stack size of every server thread (connections, workers, background
/// processes). Nested function calls recurse through the executor, so it
/// is bigger than Rust's 2 MB default; untouched pages cost nothing, and
/// [`check_stack_depth`] stops recursion well before the end.
pub const SERVER_STACK: usize = 64 << 20;

/// The one way to start a server thread: a [`SERVER_STACK`] stack, the
/// stack base set (so [`check_stack_depth`] works in it), the caller's
/// `max_stack_depth` (a forked process inherits GUCs), then `init` (the
/// per-session settings the caller hands over, e.g. the database
/// encoding), then `f`.
pub fn spawn_server_thread<T: Send + 'static>(
    name: &str,
    init: impl FnOnce() + Send + 'static,
    f: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<T>> {
    let kb = STACK.with(Cell::get).2;
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(SERVER_STACK)
        .spawn(move || {
            set_stack_base(SERVER_STACK);
            set_max_stack_depth(kb);
            init();
            f()
        })
}

/// `assign_max_stack_depth`.
pub fn set_max_stack_depth(kb: i32) {
    let (base, size, _) = STACK.with(Cell::get);
    set((base, size, kb));
}

/// `stack_is_too_deep`.
#[inline]
pub fn stack_is_too_deep() -> bool {
    here() < LOWEST.with(Cell::get)
}

/// `check_stack_depth`.
// (inline, the error built out of line: planner and analyzer walkers
// call it for every node, P5-36c)
#[inline]
pub fn check_stack_depth() -> Result<()> {
    if !stack_is_too_deep() {
        return Ok(());
    }
    Err(depth_error())
}

#[cold]
fn depth_error() -> PgError {
    let kb = STACK.with(Cell::get).2;
    PgError::new(
        Severity::Error,
        sqlstate::STATEMENT_TOO_COMPLEX,
        "stack depth limit exceeded",
        vec![],
    )
    .hint(
        "Increase the configuration parameter \"max_stack_depth\" (currently %dkB), after ensuring the platform's stack depth limit is adequate.",
        vec![Arg::from(kb)],
    )
}

/// `check_stack_depth` for recursive functions that return no `Result`:
/// the error unwinds as a panic payload (no panic message) up to the
/// session loop, which reports it as the ERROR (`panic_error`).
#[inline]
pub fn check_stack_depth_unwind() {
    if stack_is_too_deep() {
        std::panic::resume_unwind(Box::new(depth_error()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deep(n: u64) -> Result<u64> {
        check_stack_depth()?;
        let pad = std::hint::black_box([n; 64]);
        Ok(deep(n + 1)? + pad[0])
    }

    #[test]
    fn deep_recursion_errors() {
        let size = 16 << 20;
        let r = std::thread::Builder::new()
            .stack_size(size)
            .spawn(move || {
                set_stack_base(size);
                set_max_stack_depth(100);
                deep(0)
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(r.unwrap_err().code, sqlstate::STATEMENT_TOO_COMPLEX);
    }
}
