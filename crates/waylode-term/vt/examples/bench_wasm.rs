// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The engine as a module for `scripts/term-engine-bench.mjs`, which times it against xterm.js in a
//! browser. See `API.md` for how to build it. Elsewhere it is empty: `open`
//! would take the place of the system's.

#![cfg(target_family = "wasm")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use waylode_term_core::grid::TermGrid;
use waylode_term_vt::Terminal;

/// Counts the bytes in use, for the cost of a history row.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);

// SAFETY: passes every call on to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size(), Relaxed);
        // SAFETY: the caller keeps `alloc`'s contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        // SAFETY: the caller keeps `dealloc`'s contract.
        unsafe { System.dealloc(at, layout) }
    }

    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        LIVE.fetch_add(size, Relaxed);
        LIVE.fetch_sub(layout.size(), Relaxed);
        // SAFETY: the caller keeps `realloc`'s contract.
        unsafe { System.realloc(at, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

thread_local! {
    static TERMINAL: RefCell<Option<Terminal>> = const { RefCell::new(None) };
    static INPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[unsafe(no_mangle)]
pub extern "C" fn open(rows: usize, cols: usize, scrollback: usize) {
    TERMINAL.set(Some(Terminal::new(cols, rows, scrollback)));
}

/// Where the next `len` bytes of output go.
#[unsafe(no_mangle)]
pub extern "C" fn input(len: usize) -> *mut u8 {
    INPUT.with_borrow_mut(|input| {
        if input.len() < len {
            input.resize(len, 0);
        }
        input.as_mut_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn feed(len: usize) {
    INPUT.with_borrow(|input| {
        TERMINAL.with_borrow_mut(|terminal| {
            if let Some(terminal) = terminal {
                terminal.feed(&input[..len]);
                terminal.drain_events(|_| ());
            }
        });
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn history() -> usize {
    TERMINAL.with_borrow(|terminal| {
        terminal
            .as_ref()
            .map_or(0, |terminal| terminal.history_rows())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn live() -> usize {
    LIVE.load(Relaxed)
}
