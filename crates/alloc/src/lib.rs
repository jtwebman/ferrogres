//! The server binary's global allocator (P5-51), after mimalloc and snmalloc.
//!
//! - Memory comes from the OS in 4 MiB segments aligned to their size, so a
//!   block's segment is its address with the low bits masked off. A segment
//!   is 64 slices of 64 KiB; slice 0 holds the header (page metadata), the
//!   rest are handed out as pages of 1-16 slices. A page holds blocks of one
//!   size class (8 B to 256 KiB, four classes per power of two).
//! - Every thread has its own heap: per size class a list of pages with free
//!   blocks. Allocating and freeing a block of a page the thread owns is a
//!   pop/push on the page's free list, with no atomics or locks.
//! - A block freed by another thread is pushed onto the page's atomic
//!   `remote` list; the owner collects it when the page runs dry, and a
//!   per-segment counter tells the owner which segments have such frees.
//! - At thread exit (a pthread key destructor) the heap's segments are
//!   abandoned; another thread adopts them when it next needs a page. Frees
//!   into an abandoned segment go to the remote lists and are collected by
//!   the adopter, so nothing leaks. Allocations after the heap is gone (late
//!   thread-local destructors) use one shared heap under a lock.
//! - Larger allocations are their own mappings. Empty pages go back to their
//!   segment, and their memory to the OS once a heap has more than 2 MiB of
//!   such free slices; empty segments go to the OS, but for one spare per heap
//!   (its memory given back too).
//!
//! Nothing here allocates: heaps live in mmap'd chunks, lists are intrusive.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::{Cell, UnsafeCell};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr::{self, null_mut};
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering::*};

mod os;

const SLICE: usize = 64 << 10;
const SLICES: usize = 64;
const SEGMENT: usize = SLICE * SLICES;
const ALL_FREE: u64 = !1; // slice 0 is the header
const MAX_SMALL: usize = 256 << 10;
/// Free slices a heap keeps resident before giving them back to the OS (2 MiB).
const PURGE_AT: usize = 32;
const CLASSES: usize = 57;
/// Large mappings are rounded up to this (a multiple of every OS page size).
const LARGE_UNIT: usize = 64 << 10;
/// The owner of an abandoned segment: no heap and no thread-local value is 2.
const ABANDONED: usize = 2;
const DEAD: *mut Heap = ptr::without_provenance_mut(1);

/// The allocator: `#[global_allocator] static A: alloc::Alloc = alloc::Alloc;`
pub struct Alloc;

/// Segments mapped now (for tests: memory of exited threads comes back).
pub fn segments() -> usize {
    SEGMENTS.load(Relaxed)
}

unsafe fn unmap_segment(seg: *mut Segment) {
    SEGMENTS.fetch_sub(1, Relaxed);
    unsafe { os::unmap(seg.cast(), SEGMENT, SEGMENT) };
}

struct Block {
    next: *mut Block,
}

// Page states
const FREE: u8 = 0;
const LISTED: u8 = 1; // in its heap's list for its class
const FULL: u8 = 2; // no free block when last looked at; not listed

struct Page {
    free: *mut Block,
    remote: AtomicPtr<Block>,
    next: *mut Page,
    prev: *mut Page,
    used: u32,   // blocks out (remote frees count until collected)
    carved: u32, // blocks handed to `free` so far
    blocks: u32,
    bsize: u32,
    class: u8,
    span: u8,  // slices
    head: u8,  // index of the first slice of the page this slice belongs to
    state: u8, // on the head slice
}

struct Segment {
    owner: AtomicUsize, // heap address, or ABANDONED
    remote_frees: AtomicUsize,
    collected: usize, // remote frees collected; behind remote_frees = pending
    free: u64,        // bit i: slice i is free
    dirty: u64,       // free slices not yet given back to the OS
    next: *mut Segment,
    prev: *mut Segment,
    pages: [Page; SLICES],
}
const _: () = assert!(size_of::<Segment>() <= SLICE);

struct Heap {
    pages: [*mut Page; CLASSES],
    segments: *mut Segment,
    spare: *mut Segment, // one empty segment kept back
    dirty: usize,        // dirty slices in `segments`
    next: *mut Heap,     // in the pool of unused heaps
    adopts: bool,
}

const fn class_size(c: usize) -> usize {
    if c <= 8 {
        return c * 8;
    }
    let b = (c - 9) / 4 + 6;
    (5 + (c - 9) % 4) << (b - 2)
}

#[inline]
fn class_of(size: usize) -> usize {
    if size <= 64 {
        return (size.max(1) + 7) >> 3;
    }
    let s = size - 1;
    let b = (usize::BITS - 1 - s.leading_zeros()) as usize;
    9 + (b - 6) * 4 + ((s >> (b - 2)) & 3)
}

/// Slices per page: room for at least 8 blocks, 4 above 8 KiB.
const fn span_of(c: usize) -> usize {
    let size = class_size(c);
    let bytes = size * if size <= 8192 { 8 } else { 4 };
    if bytes <= SLICE {
        1
    } else {
        bytes.div_ceil(SLICE)
    }
}

/// The size class for a layout, or None for a large (own mapping) one.
#[inline]
fn small_class(l: Layout) -> Option<usize> {
    if l.align() <= 8 {
        return (l.size() <= MAX_SMALL).then(|| class_of(l.size()));
    }
    // objects sit at multiples of the class size from a 64 KiB boundary
    let size = l.size().next_multiple_of(l.align());
    if size > MAX_SMALL || l.align() > SLICE {
        return None;
    }
    let c = class_of(size);
    class_size(c).is_multiple_of(l.align()).then_some(c)
}

/// Bit i set: slices i..i+span are free.
fn fit(free: u64, span: usize) -> u64 {
    let mut m = free;
    for _ in 1..span {
        m &= m >> 1;
    }
    m
}

fn slice_mask(idx: usize, span: usize) -> u64 {
    ((1u64 << span) - 1) << idx
}

struct Lock(AtomicBool);
impl Lock {
    fn lock(&self) {
        while self.0.swap(true, Acquire) {
            while self.0.load(Relaxed) {
                std::thread::yield_now();
            }
        }
    }
    fn unlock(&self) {
        self.0.store(false, Release);
    }
}

struct Shared {
    abandoned: *mut Segment,
    heaps: *mut Heap, // unused heap records
    key: Option<usize>,
    fallback: Heap, // for threads whose heap is gone, under FALLBACK
}
struct SharedCell(UnsafeCell<Shared>);
unsafe impl Sync for SharedCell {}

static POOL: Lock = Lock(AtomicBool::new(false)); // abandoned, heaps, key
static SEGMENTS: AtomicUsize = AtomicUsize::new(0);
static FALLBACK: Lock = Lock(AtomicBool::new(false));
static SHARED: SharedCell = SharedCell(UnsafeCell::new(Shared {
    abandoned: null_mut(),
    heaps: null_mut(),
    key: None,
    fallback: Heap::EMPTY,
}));

thread_local! {
    static HEAP: Cell<*mut Heap> = const { Cell::new(null_mut()) };
}

fn shared() -> *mut Shared {
    SHARED.0.get()
}

impl Heap {
    const EMPTY: Heap = Heap {
        pages: [null_mut(); CLASSES],
        segments: null_mut(),
        spare: null_mut(),
        dirty: 0,
        next: null_mut(),
        adopts: false,
    };
}

/// The segment of a block or page. Uses the provenance the segment's
/// mapping exposed, not the caller's (Miri: a block pointer may only reach
/// its block).
#[inline]
fn segment_of<T>(p: *mut T) -> *mut Segment {
    ptr::with_exposed_provenance_mut(p.addr() & !(SEGMENT - 1))
}

unsafe fn page_start(seg: *mut Segment, page: *mut Page) -> *mut u8 {
    unsafe { seg.cast::<u8>().add((*page).head as usize * SLICE) }
}

unsafe fn push_page(h: *mut Heap, page: *mut Page) {
    unsafe {
        let head = &mut (*h).pages[(*page).class as usize];
        (*page).prev = null_mut();
        (*page).next = *head;
        if !head.is_null() {
            (**head).prev = page;
        }
        *head = page;
        (*page).state = LISTED;
    }
}

unsafe fn unlink_page(h: *mut Heap, page: *mut Page) {
    unsafe {
        let (prev, next) = ((*page).prev, (*page).next);
        if prev.is_null() {
            (*h).pages[(*page).class as usize] = next;
        } else {
            (*prev).next = next;
        }
        if !next.is_null() {
            (*next).prev = prev;
        }
    }
}

unsafe fn push_segment(h: *mut Heap, seg: *mut Segment) {
    unsafe {
        (*seg).prev = null_mut();
        (*seg).next = (*h).segments;
        if !(*h).segments.is_null() {
            (*(*h).segments).prev = seg;
        }
        (*h).segments = seg;
    }
}

unsafe fn unlink_segment(h: *mut Heap, seg: *mut Segment) {
    unsafe {
        let (prev, next) = ((*seg).prev, (*seg).next);
        if prev.is_null() {
            (*h).segments = next;
        } else {
            (*prev).next = next;
        }
        if !next.is_null() {
            (*next).prev = prev;
        }
    }
}

/// Moves the page's remote frees to its free list.
unsafe fn collect(seg: *mut Segment, page: *mut Page) {
    unsafe {
        let first = (*page).remote.swap(null_mut(), Acquire);
        if first.is_null() {
            return;
        }
        let (mut last, mut n) = (first, 1);
        while !(*last).next.is_null() {
            last = (*last).next;
            n += 1;
        }
        (*last).next = (*page).free;
        (*page).free = first;
        (*page).used -= n;
        (*seg).collected = (*seg).collected.wrapping_add(n as usize);
    }
}

/// A block from the page: its free list, then remote frees, then fresh blocks.
unsafe fn page_alloc(page: *mut Page) -> *mut u8 {
    unsafe {
        if (*page).free.is_null() {
            let seg = segment_of(page);
            collect(seg, page);
            if (*page).free.is_null() && (*page).carved < (*page).blocks {
                // carve the blocks of the next 4 KiB (at least one)
                let bs = (*page).bsize as usize;
                let n = (4096 / bs).clamp(1, ((*page).blocks - (*page).carved) as usize);
                let first = page_start(seg, page).add((*page).carved as usize * bs);
                for i in 0..n {
                    let b = first.add(i * bs).cast::<Block>();
                    (*b).next = if i + 1 < n {
                        first.add((i + 1) * bs).cast()
                    } else {
                        null_mut()
                    };
                }
                (*page).free = first.cast();
                (*page).carved += n as u32;
            }
        }
        let b = (*page).free;
        if b.is_null() {
            return null_mut();
        }
        (*page).free = (*b).next;
        (*page).used += 1;
        b.cast()
    }
}

/// Gives an empty page's slices back to its segment, and the segment to
/// the spare slot or the OS once it is empty. True if the segment went.
unsafe fn release_page(h: *mut Heap, seg: *mut Segment, page: *mut Page) -> bool {
    unsafe {
        if (*page).state == LISTED {
            unlink_page(h, page);
        }
        (*page).state = FREE;
        let mask = slice_mask((*page).head as usize, (*page).span as usize);
        (*seg).free |= mask;
        (*seg).dirty |= mask;
        (*h).dirty += (*page).span as usize;
        if (*seg).free != ALL_FREE {
            if (*h).dirty > PURGE_AT {
                purge(h);
            }
            return false;
        }
        unlink_segment(h, seg);
        (*h).dirty -= (*seg).dirty.count_ones() as usize;
        (*seg).dirty = 0;
        if (*h).spare.is_null() {
            os::purge(seg.cast::<u8>().add(SLICE), SEGMENT - SLICE);
            (*h).spare = seg;
        } else {
            unmap_segment(seg);
        }
        true
    }
}

/// Gives the dirty free slices of the heap's segments back to the OS.
unsafe fn purge(h: *mut Heap) {
    unsafe {
        let mut seg = (*h).segments;
        while !seg.is_null() {
            let mut d = (*seg).dirty;
            while d != 0 {
                let i = d.trailing_zeros() as usize;
                let n = (!(d >> i)).trailing_zeros() as usize;
                os::purge(seg.cast::<u8>().add(i * SLICE), n * SLICE);
                d &= !slice_mask(i, n);
            }
            (*seg).dirty = 0;
            seg = (*seg).next;
        }
        (*h).dirty = 0;
    }
}

/// After collecting: release the page if empty, list it if it has room.
/// True if the segment went.
unsafe fn tidy_page(h: *mut Heap, seg: *mut Segment, page: *mut Page) -> bool {
    unsafe {
        if (*page).used == 0 {
            return release_page(h, seg, page);
        }
        if (*page).state == FULL && !(*page).free.is_null() {
            push_page(h, page);
        }
        false
    }
}

/// Collects the remote frees of the heap's segments that have any pending.
unsafe fn sweep(h: *mut Heap, all: bool) {
    unsafe {
        let mut seg = (*h).segments;
        while !seg.is_null() {
            let next = (*seg).next;
            if all || (*seg).remote_frees.load(Relaxed) != (*seg).collected {
                for i in 1..SLICES {
                    let page = &raw mut (*seg).pages[i];
                    if (*page).state != FREE && (*page).head as usize == i {
                        collect(seg, page);
                        if tidy_page(h, seg, page) {
                            break;
                        }
                    }
                }
            }
            seg = next;
        }
    }
}

/// Takes over one abandoned segment.
unsafe fn adopt(h: *mut Heap) -> bool {
    unsafe {
        let s = shared();
        POOL.lock();
        let seg = (*s).abandoned;
        if !seg.is_null() {
            (*s).abandoned = (*seg).next;
        }
        POOL.unlock();
        if seg.is_null() {
            return false;
        }
        (*seg).owner.store(h.addr(), Relaxed);
        push_segment(h, seg);
        (*h).dirty += (*seg).dirty.count_ones() as usize;
        for i in 1..SLICES {
            let page = &raw mut (*seg).pages[i];
            if (*page).state != FREE && (*page).head as usize == i {
                collect(seg, page);
                (*page).state = FULL;
                if (*page).used == 0 {
                    if release_page(h, seg, page) {
                        break;
                    }
                } else if !(*page).free.is_null() || (*page).carved < (*page).blocks {
                    push_page(h, page);
                }
            }
        }
        true
    }
}

/// A fresh page of class `c` from the heap's segments, the spare, or the OS.
unsafe fn new_page(h: *mut Heap, c: usize) -> *mut Page {
    unsafe {
        let span = span_of(c);
        let mut seg = (*h).segments;
        while !seg.is_null() && fit((*seg).free, span) == 0 {
            seg = (*seg).next;
        }
        if seg.is_null() {
            seg = (*h).spare;
            (*h).spare = null_mut();
            if seg.is_null() {
                seg = os::map(SEGMENT, SEGMENT).cast();
                if seg.is_null() {
                    return null_mut();
                }
                seg.expose_provenance();
                SEGMENTS.fetch_add(1, Relaxed);
                (*seg).owner.store(h.addr(), Relaxed);
                (*seg).free = ALL_FREE;
            }
            push_segment(h, seg);
        }
        let idx = fit((*seg).free, span).trailing_zeros() as usize;
        let mask = slice_mask(idx, span);
        (*seg).free &= !mask;
        (*h).dirty -= ((*seg).dirty & mask).count_ones() as usize;
        (*seg).dirty &= !mask;
        for i in idx..idx + span {
            (*seg).pages[i].head = idx as u8;
        }
        let page = &raw mut (*seg).pages[idx];
        let bsize = class_size(c);
        (*page).free = null_mut();
        (*page).used = 0;
        (*page).carved = 0;
        (*page).blocks = (span * SLICE / bsize) as u32;
        (*page).bsize = bsize as u32;
        (*page).class = c as u8;
        (*page).span = span as u8;
        push_page(h, page);
        page
    }
}

#[cold]
unsafe fn slow_alloc(h: *mut Heap, c: usize) -> *mut u8 {
    unsafe {
        for stage in 0..3 {
            let mut page = (*h).pages[c];
            while !page.is_null() {
                let b = page_alloc(page);
                if !b.is_null() {
                    return b;
                }
                let next = (*page).next;
                unlink_page(h, page);
                (*page).state = FULL;
                page = next;
            }
            match stage {
                0 => sweep(h, false),
                1 if (*h).adopts && adopt(h) => {}
                _ => break,
            }
        }
        let page = new_page(h, c);
        if page.is_null() {
            null_mut()
        } else {
            page_alloc(page)
        }
    }
}

/// The calling thread's heap, made on first use; None once it is gone.
unsafe fn new_heap() -> Option<*mut Heap> {
    unsafe {
        let s = shared();
        POOL.lock();
        if (*s).key.is_none() {
            (*s).key = os::key_create(thread_exit);
        }
        if (*s).heaps.is_null() {
            let chunk = os::map(SLICE, 4096).cast::<Heap>();
            for i in 0..(if chunk.is_null() {
                0
            } else {
                SLICE / size_of::<Heap>()
            }) {
                (*chunk.add(i)).next = (*s).heaps;
                (*s).heaps = chunk.add(i);
            }
        }
        let h = (*s).heaps;
        if !h.is_null() {
            (*s).heaps = (*h).next;
        }
        let key = (*s).key;
        POOL.unlock();
        let key = key.filter(|_| !h.is_null())?;
        h.write(Heap {
            adopts: true,
            ..Heap::EMPTY
        });
        HEAP.set(h);
        os::set_specific(key, h.cast());
        Some(h)
    }
}

/// Thread exit: abandon the heap's segments, then the heap record.
unsafe extern "C" fn thread_exit(arg: *mut c_void) {
    unsafe {
        let h = arg.cast::<Heap>();
        HEAP.set(DEAD);
        sweep(h, true);
        purge(h);
        let s = shared();
        let mut seg = (*h).segments;
        while !seg.is_null() {
            let next = (*seg).next;
            (*seg).owner.store(ABANDONED, Relaxed);
            POOL.lock();
            (*seg).next = (*s).abandoned;
            (*s).abandoned = seg;
            POOL.unlock();
            seg = next;
        }
        if !(*h).spare.is_null() {
            unmap_segment((*h).spare);
        }
        POOL.lock();
        (*h).next = (*s).heaps;
        (*s).heaps = h;
        POOL.unlock();
    }
}

#[cold]
unsafe fn alloc_no_heap(h: *mut Heap, c: usize) -> *mut u8 {
    unsafe {
        if h.is_null()
            && let Some(h) = new_heap()
        {
            return slow_alloc(h, c);
        }
        FALLBACK.lock();
        let b = slow_alloc(&raw mut (*shared()).fallback, c);
        FALLBACK.unlock();
        b
    }
}

#[inline]
unsafe fn small_alloc(c: usize) -> *mut u8 {
    unsafe {
        let h = HEAP.get();
        if h.addr() <= DEAD.addr() {
            return alloc_no_heap(h, c);
        }
        let page = (*h).pages[c];
        if !page.is_null() {
            let b = (*page).free;
            if !b.is_null() {
                (*page).free = (*b).next;
                (*page).used += 1;
                return b.cast();
            }
        }
        slow_alloc(h, c)
    }
}

#[inline]
unsafe fn small_free(p: *mut u8) {
    unsafe {
        let seg = segment_of(p);
        let idx = (p.addr() - seg.addr()) / SLICE;
        let page = &raw mut (*seg).pages[(*seg).pages[idx].head as usize];
        let b = p.cast::<Block>();
        let h = HEAP.get();
        if (*seg).owner.load(Relaxed) == h.addr() {
            (*b).next = (*page).free;
            (*page).free = b;
            (*page).used -= 1;
            if (*page).used == 0 || (*page).state == FULL {
                local_free_slow(h, seg, page);
            }
        } else {
            // count first: once pushed, the block (and so the segment) may be gone
            (*seg).remote_frees.fetch_add(1, Relaxed);
            let mut head = (*page).remote.load(Relaxed);
            loop {
                (*b).next = head;
                match (*page)
                    .remote
                    .compare_exchange_weak(head, b, Release, Relaxed)
                {
                    Ok(_) => break,
                    Err(now) => head = now,
                }
            }
        }
    }
}

#[cold]
unsafe fn local_free_slow(h: *mut Heap, seg: *mut Segment, page: *mut Page) {
    unsafe {
        // keep a class's only page, so one block allocated and freed in a
        // loop does not set up and release a page each time
        let sole = (*page).span == 1
            && (*page).state == LISTED
            && (*page).prev.is_null()
            && (*page).next.is_null();
        if !sole {
            tidy_page(h, seg, page);
        }
    }
}

fn large_size(size: usize) -> usize {
    size.next_multiple_of(LARGE_UNIT)
}

unsafe impl GlobalAlloc for Alloc {
    #[inline]
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        unsafe {
            match small_class(l) {
                Some(c) => small_alloc(c),
                None => os::map(large_size(l.size()), l.align()),
            }
        }
    }

    #[inline]
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe {
            match small_class(l) {
                Some(_) => small_free(p),
                None => os::unmap(p, large_size(l.size()), l.align()),
            }
        }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        unsafe {
            match small_class(l) {
                Some(c) => {
                    let p = small_alloc(c);
                    if !p.is_null() {
                        p.write_bytes(0, l.size());
                    }
                    p
                }
                None => os::map(large_size(l.size()), l.align()), // fresh mappings are zero
            }
        }
    }

    unsafe fn realloc(&self, p: *mut u8, l: Layout, new_size: usize) -> *mut u8 {
        unsafe {
            let nl = Layout::from_size_align_unchecked(new_size, l.align());
            match (small_class(l), small_class(nl)) {
                (Some(a), Some(b)) if a == b => return p,
                (None, None) => {
                    let (old, new) = (large_size(l.size()), large_size(new_size));
                    if old == new {
                        return p;
                    }
                    if let Some(q) = os::remap(p, old, new, l.align()) {
                        return q;
                    }
                }
                _ => {}
            }
            let q = self.alloc(nl);
            if !q.is_null() {
                ptr::copy_nonoverlapping(p, q, l.size().min(new_size));
                self.dealloc(p, l);
            }
            q
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert_eq!(class_size(CLASSES - 1), MAX_SMALL);
        for c in 1..CLASSES {
            assert!(class_size(c) > class_size(c - 1));
            assert_eq!(class_of(class_size(c)), c);
            assert_eq!(
                class_of(class_size(c) - 1),
                if class_size(c) - 1 <= class_size(c - 1) {
                    c - 1
                } else {
                    c
                }
            );
            assert!(span_of(c) <= 16 && span_of(c) * SLICE / class_size(c) >= 4);
        }
        for size in 1..=MAX_SMALL {
            let c = class_of(size);
            assert!(
                class_size(c) >= size && (c == 1 || class_size(c - 1) < size),
                "{size}"
            );
        }
        for align in [16, 32, 64, 128, 4096, SLICE] {
            for size in [1, 17, 100, 3000, 70000] {
                if let Some(c) = small_class(Layout::from_size_align(size, align).unwrap()) {
                    assert!(class_size(c) >= size && class_size(c).is_multiple_of(align));
                }
            }
        }
    }

    #[test]
    fn fits() {
        assert_eq!(fit(ALL_FREE, 1).trailing_zeros(), 1);
        assert_eq!(fit(ALL_FREE, 32).trailing_zeros(), 1);
        assert_eq!(fit(0b1101_1110, 3).trailing_zeros(), 1);
        assert_eq!(fit(0b1101_1010, 2).trailing_zeros(), 3);
        assert_eq!(fit(0b1010, 2), 0);
    }
}
