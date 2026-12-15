//! Lightweight lock-free counting global allocator for `graph_placement`.
//!
//! Installed via `#[global_allocator]` strictly inside the `graph_placement`
//! benchmark binary so production `waylode_lib` allocation behavior is never
//! modified. Every counter is updated with lock-free atomics so it is safe
//! during pre-`main` initialization and adds negligible overhead.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering};

/// Snapshot of heap allocation activity captured between [`reset`] and
/// [`snapshot`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AllocStats {
    /// Highest concurrent live bytes observed since the last [`reset`].
    pub peak_live_bytes: u64,
    /// Cumulative bytes allocated (including growing reallocations) since
    /// the last [`reset`].
    pub total_alloc_bytes: u64,
    /// Live bytes currently retained at the moment [`snapshot`] was called.
    pub live_bytes: u64,
    /// Total number of `alloc` / `realloc` calls since the last [`reset`].
    pub alloc_count: u64,
}

static LIVE_BYTES: AtomicU64 = AtomicU64::new(0);
static PEAK_LIVE_BYTES: AtomicU64 = AtomicU64::new(0);
static TOTAL_ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);
static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);

/// Wraps [`System`] and records exact live, peak-live, and cumulative
/// allocation byte counts.
pub struct CountingAllocator;

#[inline]
fn record_alloc(bytes: u64) {
    TOTAL_ALLOC_BYTES.fetch_add(bytes, Ordering::Relaxed);
    ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
    let live = LIVE_BYTES.fetch_add(bytes, Ordering::Relaxed) + bytes;
    PEAK_LIVE_BYTES.fetch_max(live, Ordering::Relaxed);
}

#[inline]
fn record_dealloc(bytes: u64) {
    let mut current = LIVE_BYTES.load(Ordering::Relaxed);
    loop {
        let next = current.saturating_sub(bytes);
        match LIVE_BYTES.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) => break,
            Err(actual) => current = actual,
        }
    }
}

// SAFETY: Delegates all allocation operations directly to `std::alloc::System`
// and updates only lock-free atomic counters without allocating.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            record_alloc(layout.size() as u64);
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            record_alloc(layout.size() as u64);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        record_dealloc(layout.size() as u64);
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            let old = layout.size() as u64;
            let new = new_size as u64;
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            TOTAL_ALLOC_BYTES.fetch_add(new, Ordering::Relaxed);
            if new >= old {
                let delta = new - old;
                let live = LIVE_BYTES.fetch_add(delta, Ordering::Relaxed) + delta;
                PEAK_LIVE_BYTES.fetch_max(live, Ordering::Relaxed);
            } else {
                record_dealloc(old - new);
            }
        }
        new_ptr
    }
}

/// Resets per-measurement allocation counters to zero.
///
/// Call immediately before the measured operation (on a quiescent single
/// thread) so `peak_live_bytes` and `total_alloc_bytes` reflect only the
/// measured solve or incremental update.
pub fn reset() {
    LIVE_BYTES.store(0, Ordering::SeqCst);
    PEAK_LIVE_BYTES.store(0, Ordering::SeqCst);
    TOTAL_ALLOC_BYTES.store(0, Ordering::SeqCst);
    ALLOC_COUNT.store(0, Ordering::SeqCst);
}

/// Captures the current allocation counters since the last [`reset`].
pub fn snapshot() -> AllocStats {
    AllocStats {
        peak_live_bytes: PEAK_LIVE_BYTES.load(Ordering::SeqCst),
        total_alloc_bytes: TOTAL_ALLOC_BYTES.load(Ordering::SeqCst),
        live_bytes: LIVE_BYTES.load(Ordering::SeqCst),
        alloc_count: ALLOC_COUNT.load(Ordering::SeqCst),
    }
}
