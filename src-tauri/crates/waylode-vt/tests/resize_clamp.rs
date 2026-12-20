// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Resize clamp. This binary installs a counting allocator that aborts the
//! process when live heap passes a cap, so the unclamped one-column case that
//! made the engine allocate without bound fails fast instead of eating the host.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use waylode_vt::{VtCore, MIN_COLUMNS, MIN_ROWS};

const CAP: usize = 512 * 1024 * 1024;

struct Capped;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards to the system allocator and only adds counters.
unsafe impl GlobalAlloc for Capped {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK.fetch_max(live, Ordering::Relaxed);
        if live > CAP {
            std::process::abort();
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > layout.size() {
            let live = LIVE.fetch_add(new_size - layout.size(), Ordering::Relaxed) + new_size
                - layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
            if live > CAP {
                std::process::abort();
            }
        } else {
            LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: Capped = Capped;

fn dims(c: &VtCore) -> (usize, usize) {
    use alacritty_terminal::grid::Dimensions;
    (c.term().screen_lines(), c.term().columns())
}

#[test]
fn resize_to_one_column_is_clamped_without_runaway_allocation() {
    // The bake-off fuzz case: 3 columns, wide glyph and text, then 1 column x 3 rows, more input.
    let mut c = VtCore::new(1, 3, 100);
    c.feed("\u{1f600}?Hh".as_bytes());
    c.resize(3, 1);
    assert_eq!(dims(&c), (3, MIN_COLUMNS));
    c.feed(b"text \x8c\x1bX\x1b[1;1Habc\r\n\r\nxyz");
    assert!(
        PEAK.load(Ordering::Relaxed) < CAP / 4,
        "peak {} bytes",
        PEAK.load(Ordering::Relaxed)
    );
}

#[test]
fn zero_sizes_are_clamped_at_construction_and_resize() {
    let mut c = VtCore::new(0, 0, 10);
    assert_eq!(dims(&c), (MIN_ROWS, MIN_COLUMNS));
    c.resize(0, 1);
    assert_eq!(dims(&c), (MIN_ROWS, MIN_COLUMNS));
    c.feed("\u{4e16}\u{4e16}abc\r\n\r\n".as_bytes());
    c.resize(5, 7);
    assert_eq!(dims(&c), (5, 7));
    c.resize(1, 1);
    assert_eq!(dims(&c), (1, MIN_COLUMNS));
}
