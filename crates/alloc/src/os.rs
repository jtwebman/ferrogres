//! The OS calls: anonymous memory mappings, and the pthread key whose
//! destructor abandons a thread's heap. Under Miri the mappings come from
//! `System` (Miri cannot unmap part of a mapping).
#![cfg_attr(miri, allow(dead_code))] // the real mappings
// unsafe-ffi-only: mmap/munmap/mremap/madvise of anonymous memory, pthread_key_create/setspecific; no input data to fuzz.

use core::ffi::c_void;

#[cfg(target_os = "linux")]
type Key = u32;
#[cfg(not(target_os = "linux"))]
type Key = usize; // macOS and the BSDs: unsigned long

unsafe extern "C" {
    fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64)
    -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
    #[cfg(target_os = "linux")]
    fn mremap(old: *mut c_void, old_len: usize, new_len: usize, flags: i32, ...) -> *mut c_void;
    fn madvise(addr: *mut c_void, len: usize, advice: i32) -> i32;
    fn pthread_key_create(key: *mut Key, dtor: unsafe extern "C" fn(*mut c_void)) -> i32;
    fn pthread_setspecific(key: Key, value: *const c_void) -> i32;
}

const PROT_RW: i32 = 3;
#[cfg(target_os = "linux")]
const MAP_FLAGS: i32 = 0x02 | 0x20; // MAP_PRIVATE | MAP_ANONYMOUS
#[cfg(not(target_os = "linux"))]
const MAP_FLAGS: i32 = 0x02 | 0x1000; // MAP_PRIVATE | MAP_ANON
const MAP_FAILED: *mut c_void = !0usize as *mut c_void;

/// Zeroed memory of `size` bytes (a multiple of 64 KiB) aligned to `align`;
/// null when out of memory.
#[cfg(not(miri))]
pub unsafe fn map(size: usize, align: usize) -> *mut u8 {
    let raw = |len| unsafe {
        let p = mmap(core::ptr::null_mut(), len, PROT_RW, MAP_FLAGS, -1, 0);
        if p == MAP_FAILED {
            core::ptr::null_mut()
        } else {
            p.cast::<u8>()
        }
    };
    if align <= 4096 {
        return raw(size);
    }
    // map size + align, then trim to the aligned part
    let p = raw(size + align);
    if p.is_null() {
        return p;
    }
    let head = p.align_offset(align);
    unsafe {
        if head > 0 {
            munmap(p.cast(), head);
        }
        if head < align {
            munmap(p.add(head + size).cast(), align - head);
        }
        p.add(head)
    }
}

#[cfg(not(miri))]
pub unsafe fn unmap(p: *mut u8, size: usize, _align: usize) {
    unsafe { munmap(p.cast(), size) };
}

/// Grows or shrinks a mapping from [`map`], maybe moving it; None if the OS
/// cannot (then the caller copies).
pub unsafe fn remap(p: *mut u8, old: usize, new: usize, align: usize) -> Option<*mut u8> {
    #[cfg(all(target_os = "linux", not(miri)))]
    if align <= 4096 {
        let q = unsafe {
            mremap(p.cast(), old, new, 1 /* MREMAP_MAYMOVE */)
        };
        return (q != MAP_FAILED).then_some(q.cast());
    }
    let _ = (p, old, new, align);
    None
}

#[cfg(miri)]
pub unsafe fn map(size: usize, align: usize) -> *mut u8 {
    use std::alloc::{GlobalAlloc, Layout, System};
    unsafe { System.alloc_zeroed(Layout::from_size_align_unchecked(size, align)) }
}

#[cfg(miri)]
pub unsafe fn unmap(p: *mut u8, size: usize, align: usize) {
    use std::alloc::{GlobalAlloc, Layout, System};
    unsafe { System.dealloc(p, Layout::from_size_align_unchecked(size, align)) }
}

/// A pthread key that calls `dtor` with the thread's value at thread exit.
pub fn key_create(dtor: unsafe extern "C" fn(*mut c_void)) -> Option<usize> {
    let mut k: Key = 0;
    (unsafe { pthread_key_create(&mut k, dtor) } == 0).then_some(k as usize)
}

pub fn set_specific(key: usize, value: *const c_void) {
    unsafe { pthread_setspecific(key as Key, value) };
}

#[cfg(target_os = "linux")]
const MADV_PURGE: i32 = 4; // MADV_DONTNEED: RSS drops now
#[cfg(not(target_os = "linux"))]
const MADV_PURGE: i32 = 5; // MADV_FREE

/// Gives the memory's pages back to the OS (contents undefined after).
pub unsafe fn purge(p: *mut u8, len: usize) {
    #[cfg(not(miri))]
    unsafe {
        madvise(p.cast(), len, MADV_PURGE)
    };
    let _ = (p, len);
}
