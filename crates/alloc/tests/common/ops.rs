//! Random alloc/free/realloc sequences, any size and alignment, checked
//! against a shadow model (a pattern written on alloc, verified on free);
//! some blocks are freed by another thread, and blocks of an exited thread
//! are freed here. Shared by fuzz/fuzz_targets/alloc_ops.rs and tests/ops.rs.

use std::alloc::{GlobalAlloc, Layout};

static A: alloc::Alloc = alloc::Alloc;

struct Obj {
    p: *mut u8,
    l: Layout,
    seed: u8,
}
unsafe impl Send for Obj {}

fn byte(seed: u8, i: usize) -> u8 {
    seed ^ i as u8 ^ (i >> 8) as u8
}

/// The checked offsets in `from..to`: every byte of the first 4 KiB, then
/// every 61st (keeps megabyte blocks cheap).
fn marked(from: usize, to: usize) -> impl Iterator<Item = usize> {
    (from..to.min(4096)).chain((from.max(4096).next_multiple_of(61)..to).step_by(61))
}

impl Obj {
    fn new(size: usize, align: usize, seed: u8, zeroed: bool) -> Obj {
        let l = Layout::from_size_align(size, align).unwrap();
        let p = unsafe {
            if zeroed {
                A.alloc_zeroed(l)
            } else {
                A.alloc(l)
            }
        };
        assert!(!p.is_null() && p.addr().is_multiple_of(align), "{l:?}");
        let o = Obj { p, l, seed };
        if zeroed {
            assert!(
                marked(0, size).all(|i| unsafe { *p.add(i) } == 0),
                "not zeroed: {l:?}"
            );
        }
        o.fill(0);
        o
    }
    fn fill(&self, from: usize) {
        marked(from, self.l.size()).for_each(|i| unsafe { *self.p.add(i) = byte(self.seed, i) });
    }
    fn check(&self, upto: usize) {
        for i in marked(0, upto.min(self.l.size())) {
            assert_eq!(
                unsafe { *self.p.add(i) },
                byte(self.seed, i),
                "corrupt at {i} of {:?}",
                self.l
            );
        }
    }
    fn realloc(&mut self, size: usize) {
        self.check(size);
        let p = unsafe { A.realloc(self.p, self.l, size) };
        assert!(!p.is_null() && p.addr().is_multiple_of(self.l.align()));
        let old = self.l.size();
        (self.p, self.l) = (p, Layout::from_size_align(size, self.l.align()).unwrap());
        self.check(old);
        self.fill(old.min(size));
    }
    fn free(self) {
        self.check(usize::MAX);
        unsafe { A.dealloc(self.p, self.l) };
    }
}

pub fn run(data: &[u8]) {
    let mut live: Vec<Obj> = Vec::new();
    let mut away: Vec<Obj> = Vec::new();
    for (k, c) in data.as_chunks::<4>().0.iter().enumerate() {
        // 1 B .. 1 MiB, mostly small; alignment 8, or 1 B .. 1 MiB
        let size = 1 + (((c[1] as usize) << (c[2] % 21)) >> 8);
        let align = if c[3] & 0x80 != 0 {
            1 << (c[3] % 21)
        } else {
            8
        };
        let idx = (c[1] as usize) << 8 | c[2] as usize;
        match c[0] % 8 {
            0..=2 => live.push(Obj::new(size, align, k as u8, c[0] % 8 == 2)),
            3 | 4 if !live.is_empty() => live.swap_remove(idx % live.len()).free(),
            5 if !live.is_empty() => {
                let n = idx % live.len();
                live[n].realloc(size);
            }
            6 if !live.is_empty() => away.push(live.swap_remove(idx % live.len())),
            _ => {}
        }
    }
    // another thread frees `away`, allocates, and exits with its blocks live
    let n = live.len();
    let theirs = std::thread::spawn(move || {
        away.into_iter().for_each(Obj::free);
        (0..n)
            .map(|i| Obj::new(1 + i * 37 % 3000, 8, i as u8, false))
            .collect::<Vec<_>>()
    })
    .join()
    .unwrap();
    live.into_iter().chain(theirs).for_each(Obj::free);
}
