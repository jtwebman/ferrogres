//! Many threads allocating, freeing and reallocating with this crate as the
//! global allocator; blocks are freed by other threads (through channels) and
//! after their owner thread exited (adoption of abandoned segments).

use std::alloc::{Layout, alloc, dealloc, realloc};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Barrier};

#[global_allocator]
static A: alloc::Alloc = alloc::Alloc;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> usize {
        (self.next() % n) as usize
    }
}

/// An allocation filled with a pattern, checked and freed on drop.
struct Obj {
    p: *mut u8,
    l: Layout,
    seed: u8,
}
unsafe impl Send for Obj {}

impl Obj {
    fn new(rng: &mut Rng) -> Obj {
        let size = match rng.below(100) {
            0..80 => 1 + rng.below(300),
            80..97 => 1 + rng.below(40_000),
            _ => 1 + rng.below(if cfg!(miri) { 300_000 } else { 1_500_000 }),
        };
        let align = [1, 8, 8, 16, 64, 4096][rng.below(6)];
        let l = Layout::from_size_align(size, align).unwrap();
        let p = unsafe { alloc(l) };
        assert!(!p.is_null() && p.addr().is_multiple_of(align));
        let mut o = Obj {
            p,
            l,
            seed: rng.next() as u8,
        };
        o.fill(0);
        o
    }
    fn fill(&mut self, from: usize) {
        for i in (from.next_multiple_of(7)..self.l.size()).step_by(7) {
            unsafe { *self.p.add(i) = self.seed.wrapping_add(i as u8) };
        }
    }
    fn check(&self, upto: usize) {
        for i in (0..upto.min(self.l.size())).step_by(7) {
            assert_eq!(
                unsafe { *self.p.add(i) },
                self.seed.wrapping_add(i as u8),
                "corrupt at {i} of {:?}",
                self.l
            );
        }
    }
    fn realloc(&mut self, rng: &mut Rng) {
        let new = 1 + rng.below(2 * self.l.size() as u64 + 64);
        self.check(new);
        let p = unsafe { realloc(self.p, self.l, new) };
        assert!(!p.is_null() && p.addr().is_multiple_of(self.l.align()));
        let old = self.l.size();
        self.p = p;
        self.l = Layout::from_size_align(new, self.l.align()).unwrap();
        self.check(old);
        self.fill(old.min(new));
    }
}

impl Drop for Obj {
    fn drop(&mut self) {
        self.check(usize::MAX);
        unsafe { dealloc(self.p, self.l) };
    }
}

#[test]
fn threads() {
    let (threads, rounds, ops) = if cfg!(miri) {
        (3, 2, 150)
    } else {
        (16, 6, 20_000)
    };
    let mut survivors: Vec<Obj> = Vec::new();
    for round in 0..rounds {
        let mut senders = Vec::new();
        let mut receivers = Vec::new();
        for _ in 0..threads {
            let (s, r) = channel::<Obj>();
            senders.push(s);
            receivers.push(r);
        }
        let senders: Arc<Vec<Sender<Obj>>> = Arc::new(senders);
        let barrier = Arc::new(Barrier::new(threads));
        let handles: Vec<_> = receivers
            .into_iter()
            .enumerate()
            .map(|(t, rx)| {
                let (senders, barrier) = (senders.clone(), barrier.clone());
                std::thread::spawn(move || {
                    let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ (round * 1000 + t as u64 + 1));
                    let mut live: Vec<Obj> = Vec::new();
                    for _ in 0..ops {
                        match rng.below(10) {
                            0..4 => live.push(Obj::new(&mut rng)),
                            4..6 if !live.is_empty() => {
                                drop(live.swap_remove(rng.below(live.len() as u64)))
                            }
                            6 if !live.is_empty() => {
                                let n = rng.below(live.len() as u64);
                                live[n].realloc(&mut rng);
                            }
                            7 if !live.is_empty() => {
                                let o = live.swap_remove(rng.below(live.len() as u64));
                                let _ = senders[rng.below(senders.len() as u64)].send(o);
                            }
                            _ => live.extend(rx.try_iter()),
                        }
                    }
                    barrier.wait();
                    drop(senders);
                    barrier.wait();
                    live.extend(rx.try_iter());
                    // half the blocks outlive this thread
                    live.split_off(live.len() / 2)
                })
            })
            .collect();
        drop(senders);
        // last round's survivors die while this round's threads run
        let old = std::mem::take(&mut survivors);
        let freer = std::thread::spawn(move || drop(old));
        for h in handles {
            survivors.extend(h.join().unwrap());
        }
        freer.join().unwrap();
    }
}

#[test]
fn thread_exit_with_live_blocks() {
    let n = if cfg!(miri) { 50 } else { 5000 };
    for _ in 0..if cfg!(miri) { 2 } else { 20 } {
        let blocks = std::thread::spawn(move || {
            (0..n)
                .map(|i| vec![i as u8; 1 + i % 500])
                .collect::<Vec<_>>()
        })
        .join()
        .unwrap();
        for (i, b) in blocks.iter().enumerate() {
            assert!(b.iter().all(|&x| x == i as u8));
        }
        // freed after the owner exited, by a thread that never allocated before
        std::thread::spawn(move || drop(blocks)).join().unwrap();
    }
}

/// P5-64: ns per small alloc + free through the global allocator, in the
/// pattern of a statement's planning (a batch of mixed small sizes, freed in
/// order). `cargo test --release -p alloc --test stress speed -- --ignored --nocapture`
#[test]
#[ignore]
fn speed() {
    const SIZES: [usize; 8] = [16, 24, 32, 48, 64, 96, 128, 200];
    let mut ptrs = [std::ptr::null_mut(); 128];
    let best = (0..5)
        .map(|_| {
            let t = std::time::Instant::now();
            for r in 0..20_000 {
                for (i, p) in ptrs.iter_mut().enumerate() {
                    let l = Layout::from_size_align(SIZES[(i + r) % 8], 8).unwrap();
                    *p = std::hint::black_box(unsafe { alloc(l) });
                }
                for (i, p) in ptrs.iter().enumerate() {
                    let l = Layout::from_size_align(SIZES[(i + r) % 8], 8).unwrap();
                    unsafe { dealloc(*p, l) };
                }
            }
            t.elapsed().as_nanos() as f64 / (20_000.0 * 128.0)
        })
        .fold(f64::MAX, f64::min);
    eprintln!("{best:.2} ns per alloc + free");
}
