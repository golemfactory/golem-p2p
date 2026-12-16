//! A global allocator that counts what the process holds: the system
//! allocator, plus the bytes allocated and not yet freed ("live"), the most
//! live at once since the last [`reset_peak`], and the number of
//! allocations. smoltcp-experiments installs it with its `alloc-count`
//! feature for the memory measurements (`mem-run`, `mem-host`;
//! docs/memory-tuning.md).
//!
//! The counts are of the sizes asked for (`Layout::size`), not of what the
//! system allocator spends on them: its headers, size classes and free
//! lists come on top, and the process's resident set (RSS) shows those. A
//! large zeroed allocation counts in full at once, though the kernel maps
//! its pages only when they are first touched (smoltcp's socket buffers
//! are `vec![0; n]`): the live count is what the program holds, RSS what
//! the machine gives it.
//!
//! Each thread also keeps its own net count ([`thread_net`]), exact for
//! code that allocates and frees on one thread; [`check`] uses it to prove
//! the counting against allocations of known size.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
};

/// The counting allocator: `#[global_allocator] static A: Counting =
/// Counting;`.
pub struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    // Constant-initialised and without a destructor: using it never
    // allocates, so the allocator may.
    static NET: Cell<isize> = const { Cell::new(0) };
}

fn thread_add(n: isize) {
    let _ = NET.try_with(|c| c.set(c.get().wrapping_add(n)));
}

fn grow(n: usize) {
    let live = LIVE.fetch_add(n, Ordering::Relaxed) + n;
    PEAK.fetch_max(live, Ordering::Relaxed);
    thread_add(n as isize);
}

fn shrink(n: usize) {
    LIVE.fetch_sub(n, Ordering::Relaxed);
    thread_add(-(n as isize));
}

// SAFETY: every call goes to the system allocator unchanged; the counting
// only reads the layouts.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract is passed on.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            grow(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract is passed on.
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            grow(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract is passed on.
        unsafe { System.dealloc(ptr, layout) };
        shrink(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller's contract is passed on.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            if new_size >= layout.size() {
                grow(new_size - layout.size());
            } else {
                shrink(layout.size() - new_size);
            }
        }
        p
    }
}

/// Bytes allocated and not freed, by all threads.
pub fn live() -> usize {
    LIVE.load(Ordering::Relaxed)
}

/// The most bytes live at once since the start or the last
/// [`reset_peak`].
pub fn peak() -> usize {
    PEAK.load(Ordering::Relaxed)
}

/// Starts a new peak at what is live now; returns the peak until now.
pub fn reset_peak() -> usize {
    PEAK.swap(live(), Ordering::Relaxed)
}

/// Allocations made (not counting reallocations).
pub fn allocations() -> u64 {
    ALLOCATIONS.load(Ordering::Relaxed)
}

/// This thread's allocations less its frees, in bytes (memory freed on
/// another thread than it was allocated on moves both threads' counts).
pub fn thread_net() -> isize {
    NET.try_with(Cell::get).unwrap_or(0)
}

/// Whether this allocator is the process's global allocator.
pub fn installed() -> bool {
    let before = thread_net();
    let b = std::hint::black_box(Box::new([0u8; 64]));
    let moved = thread_net() - before;
    drop(b);
    moved == 64
}

/// The result of [`check`]: each known allocation, what it should count
/// and what this thread's count moved by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// `(what, expected bytes, counted bytes)`.
    pub cases: Vec<(&'static str, isize, isize)>,
}

impl Check {
    pub fn ok(&self) -> bool {
        !self.cases.is_empty() && self.cases.iter().all(|(_, want, got)| want == got)
    }
}

/// Proves the counting against allocations of known size, on this thread:
/// a zeroed buffer as smoltcp's sockets get (1 MiB), a vector grown by
/// pushes (reallocations), a box, and that freeing all of them returns the
/// count to where it was. Fails if this allocator is not installed.
pub fn check() -> Result<Check, String> {
    if !installed() {
        return Err("the counting allocator is not the global allocator".into());
    }
    let mut cases = Vec::with_capacity(8);
    let start = thread_net();
    let at = |from: isize| thread_net() - from;

    let t = thread_net();
    let zeroed = std::hint::black_box(vec![0u8; 1 << 20]);
    cases.push(("zeroed 1 MiB", 1 << 20, at(t)));

    let t = thread_net();
    let mut grown: Vec<u64> = Vec::new();
    for i in 0..1000 {
        grown.push(std::hint::black_box(i));
    }
    let cap = grown.capacity() as isize * 8;
    cases.push(("vector grown to 1000 u64", cap, at(t)));

    let t = thread_net();
    grown.shrink_to_fit();
    cases.push(("vector shrunk to fit", 8000 - cap, at(t)));

    let t = thread_net();
    let boxed = std::hint::black_box(Box::new([7u8; 4096]));
    cases.push(("box of 4096 bytes", 4096, at(t)));

    drop((zeroed, grown, boxed));
    // `cases` was allocated before `start` with room for all of them.
    cases.push(("all freed", 0, at(start)));
    Ok(Check { cases })
}
