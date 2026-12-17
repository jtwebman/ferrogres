//! Blocks of exited threads, freed by other threads, come back: abandoned
//! segments are adopted and released, not leaked. Its own test binary so
//! no other test's allocations count.

#[global_allocator]
static A: alloc::Alloc = alloc::Alloc;

#[test]
fn abandoned_segments_come_back() {
    let (rounds, n) = if cfg!(miri) {
        (3, 2_000)
    } else {
        (40, 100_000)
    };
    let mut peak = 0;
    for _ in 0..rounds {
        // ~20 MB in blocks of 8 B..400 B from a thread that then exits
        let blocks =
            std::thread::spawn(move || (0..n).map(|i| vec![0u8; 8 + i % 400]).collect::<Vec<_>>())
                .join()
                .unwrap();
        std::thread::spawn(move || drop(blocks)).join().unwrap();
        peak = peak.max(alloc::segments());
    }
    // one round's worth (about 6 segments) plus spares, not rounds times that
    assert!(peak < 20, "{peak} segments mapped");
}
