#![no_main]
// Random alloc/free/realloc sequences with sizes and alignments against a
// shadow model, with frees from another thread and from after a thread's exit.
#[path = "../../crates/alloc/tests/common/ops.rs"]
mod ops;

libfuzzer_sys::fuzz_target!(|data: &[u8]| ops::run(data));
