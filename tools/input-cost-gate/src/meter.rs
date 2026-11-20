//! Process-global counters for the single-threaded sampling executable.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

pub struct CountingAllocator;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static OVERLAP: AtomicUsize = AtomicUsize::new(0);
static CALLS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);
static IN_CALL: AtomicUsize = AtomicUsize::new(0);

pub fn in_call() -> bool {
    IN_CALL.load(Relaxed) != 0
}

fn record(old: usize, new: usize) {
    CALLS.fetch_add(1, Relaxed);
    BYTES.fetch_add(new, Relaxed);
    // Count the full new request as traffic, including in-place reallocations.
    let before = LIVE.fetch_add(new, Relaxed);
    let after = before + new - old;
    LIVE.fetch_sub(old, Relaxed);
    PEAK.fetch_max(after, Relaxed);
    OVERLAP.fetch_max(before + new, Relaxed);
}

// SAFETY: every operation delegates to System with the original layout and
// pointer. Successful requests alone change bookkeeping, which never allocates.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            record(0, layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            record(0, layout.size());
        }
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let result = unsafe { System.realloc(ptr, layout, size) };
        if !result.is_null() {
            record(layout.size(), size);
        }
        result
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
        LIVE.fetch_sub(layout.size(), Relaxed);
    }
}

#[derive(Debug)]
pub struct Metrics {
    pub calls: usize,
    pub bytes: usize,
    pub baseline: usize,
    pub peak: usize,
    pub overlap_peak: usize,
    pub nanos: u128,
}

pub fn measure<T>(run: impl FnOnce() -> T) -> (T, Metrics) {
    let start = Instant::now();
    let baseline = LIVE.load(Relaxed);
    let calls = CALLS.load(Relaxed);
    let bytes = BYTES.load(Relaxed);
    PEAK.store(baseline, Relaxed);
    OVERLAP.store(baseline, Relaxed);
    IN_CALL.store(1, Relaxed);
    let value = std::hint::black_box(run());
    IN_CALL.store(0, Relaxed);
    let metrics = Metrics {
        calls: CALLS.load(Relaxed) - calls,
        bytes: BYTES.load(Relaxed) - bytes,
        baseline,
        peak: PEAK.load(Relaxed) - baseline,
        overlap_peak: OVERLAP.load(Relaxed) - baseline,
        nanos: start.elapsed().as_nanos(),
    };
    (value, metrics)
}
