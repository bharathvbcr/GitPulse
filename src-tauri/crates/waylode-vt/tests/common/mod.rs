//! Shared helpers for the integration tests.
#![allow(dead_code)]

pub mod oracle;
pub mod parity;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
use waylode_vt::{Listener, Switches, VtCore};

pub struct Size {
    pub rows: usize,
    pub cols: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// The raw engine with vte's own parser and sync handler: the reference the wrapper is held to.
pub struct Raw {
    pub term: Term<Listener>,
    pub processor: Processor<StdSyncHandler>,
}

impl Raw {
    pub fn new(rows: usize, cols: usize, scrollback: usize) -> Self {
        let config = Config {
            scrolling_history: scrollback,
            ..Config::default()
        };
        Self {
            term: Term::new(config, &Size { rows, cols }, Listener::default()),
            processor: Processor::new(),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.processor.advance(&mut self.term, bytes);
    }

    pub fn stop_sync(&mut self) {
        self.processor.stop_sync(&mut self.term);
    }
}

pub fn core(rows: usize, cols: usize, scrollback: usize, switches: Switches) -> VtCore {
    VtCore::with_switches(rows, cols, scrollback, switches)
}

pub fn row_text<L: alacritty_terminal::event::EventListener>(term: &Term<L>, line: i32) -> String {
    let mut out = String::new();
    for col in 0..term.columns() {
        let cell = &term.grid()[Line(line)][Column(col)];
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        out.push(cell.c);
        if let Some(extra) = cell.zerowidth() {
            out.extend(extra.iter());
        }
    }
    out.trim_end().to_string()
}

pub fn screen<L: alacritty_terminal::event::EventListener>(term: &Term<L>) -> Vec<String> {
    (0..term.screen_lines() as i32)
        .map(|l| row_text(term, l))
        .collect()
}

/// Continuation flag on the last cell of screen row `line`.
pub fn wrapped<L: alacritty_terminal::event::EventListener>(term: &Term<L>, line: i32) -> bool {
    term.grid()[Line(line)][Column(term.columns() - 1)]
        .flags
        .contains(Flags::WRAPLINE)
}

pub fn cell<L: alacritty_terminal::event::EventListener>(
    term: &Term<L>,
    line: i32,
    col: usize,
) -> Cell {
    term.grid()[Line(line)][Column(col)].clone()
}

/// Every cell of history plus screen, oldest first, with WRAPLINE masked off.
pub fn cells_without_wrapline<L: alacritty_terminal::event::EventListener>(
    term: &Term<L>,
) -> Vec<Cell> {
    let top = -(term.history_size() as i32);
    let mut out = Vec::new();
    for line in top..term.screen_lines() as i32 {
        for col in 0..term.columns() {
            let mut c = term.grid()[Line(line)][Column(col)].clone();
            c.flags.remove(Flags::WRAPLINE);
            out.push(c);
        }
    }
    out
}

/// WRAPLINE of every row of history plus screen, oldest first.
pub fn wrap_flags<L: alacritty_terminal::event::EventListener>(term: &Term<L>) -> Vec<bool> {
    let top = -(term.history_size() as i32);
    (top..term.screen_lines() as i32)
        .map(|l| wrapped(term, l))
        .collect()
}

/// Xorshift64: seeded, dependency-free.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}
