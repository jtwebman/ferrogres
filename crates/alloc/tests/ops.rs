//! The fuzz target's operations (tests/common/ops.rs) on pseudo-random input.

#[path = "common/ops.rs"]
mod ops;

#[test]
fn random_ops() {
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    for _ in 0..if cfg!(miri) { 4 } else { 3000 } {
        let data: Vec<u8> = (0..400)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
        ops::run(&data);
    }
}
