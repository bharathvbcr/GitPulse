// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The exports `src/lib/terminal/rust/engine.ts` calls. This file is the contract: every word
//! layout below is read there by the same numbers.
//!
//! A pane is a pointer from [`pane_open`], good until [`pane_close`]. Bytes come in through
//! [`scratch`]; replies longer than a word go out through [`out_ptr`]/[`out_len`]. Both are
//! overwritten by the next call that uses them. The module has one thread.

pub mod pane;

use std::cell::RefCell;
use std::collections::HashMap;

use pane::{Notice, Options, Pane, Pointer, ScrollTo};
use waylode_term_core::frame::CursorDraw;
use waylode_term_core::grid::TermGrid;
use waylode_term_vt::Mods;

/// Bytes after which an answer takes no further row.
const MAX_ANSWER: usize = 4 << 20;

/// Words of [`pane_table`], in `engine.ts`' order.
const TABLE_WORDS: usize = 20;

#[derive(Default)]
struct Exchange {
    input: Vec<u8>,
    out: Vec<u8>,
    table: [u32; TABLE_WORDS],
    state: [i32; 11],
}

thread_local! {
    static EXCHANGE: RefCell<Exchange> = RefCell::default();
}

fn with<T>(run: impl FnOnce(&mut Exchange) -> T) -> T {
    EXCHANGE.with_borrow_mut(run)
}

/// Runs `call` on the pane and the first `len` bytes of the scratch buffer.
///
/// # Safety
/// `pane` came from [`pane_open`] and is not closed.
unsafe fn on<T>(pane: *mut Pane, len: usize, call: impl FnOnce(&mut Pane, &[u8]) -> T) -> T {
    // SAFETY: the caller's promise; one thread, and no export calls another, so it is unaliased.
    let pane = unsafe { &mut *pane };
    with(|io| {
        let len = len.min(io.input.len());
        call(pane, &io.input[..len])
    })
}

fn text(bytes: &[u8]) -> &str {
    // The page encodes with TextEncoder, which only writes UTF-8.
    std::str::from_utf8(bytes).unwrap_or_default()
}

/// Empties a buffer. One huge answer must not hold its size for good.
fn empty(out: &mut Vec<u8>) {
    out.clear();
    out.shrink_to(1 << 20);
}

/// Room for `len` bytes the next call reads.
#[unsafe(no_mangle)]
pub extern "C" fn scratch(len: usize) -> *mut u8 {
    with(|io| {
        io.input.clear();
        // One huge paste must not hold its size for good.
        if io.input.capacity() > 1 << 20 && len <= 1 << 16 {
            io.input.shrink_to(1 << 16);
        }
        io.input.resize(len, 0);
        io.input.as_mut_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn out_ptr() -> *const u8 {
    with(|io| io.out.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn out_len() -> usize {
    with(|io| io.out.len())
}

#[unsafe(no_mangle)]
pub extern "C" fn pane_open(cols: usize, rows: usize, history: usize) -> *mut Pane {
    Box::into_raw(Box::new(Pane::new(cols, rows, history)))
}

macro_rules! exports {
    ($($(#[$doc:meta])* fn $name:ident($pane:ident, $bytes:ident: $len:ident $(, $arg:ident: $ty:ty)*) $(-> $ret:ty)? $body:block)*) => {$(
        $(#[$doc])*
        ///
        /// # Safety
        /// `pane` came from [`pane_open`] and is not closed.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(pane: *mut Pane, $len: usize $(, $arg: $ty)*) $(-> $ret)? {
            // SAFETY: this function's own contract.
            unsafe { on(pane, $len, |$pane, $bytes| $body) }
        }
    )*};
    (plain $($(#[$doc:meta])* fn $name:ident($pane:ident $(, $arg:ident: $ty:ty)*) $(-> $ret:ty)? $body:block)*) => {$(
        $(#[$doc])*
        ///
        /// # Safety
        /// `pane` came from [`pane_open`] and is not closed.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(pane: *mut Pane $(, $arg: $ty)*) $(-> $ret)? {
            // SAFETY: this function's own contract.
            unsafe { on(pane, 0, |$pane, _| $body) }
        }
    )*};
}

exports! {
    fn pane_feed(pane, bytes: len, now: f64) { pane.feed(bytes, now) }

    /// The colours of [`Pane::set_theme`], as words.
    fn pane_theme(pane, bytes: len) {
        let words: Vec<u32> = with_words(bytes);
        pane.set_theme(&words);
    }

    fn pane_input(pane, bytes: len, typed: u32, now: f64) { pane.input(text(bytes), typed != 0, now) }

    /// `bracketed`: how the page thinks the program takes it. 0 when that is wrong, and nothing was pasted.
    fn pane_paste(pane, bytes: len, bracketed: u32, now: f64) -> u32 { u32::from(pane.paste(text(bytes), bracketed != 0, now)) }

    /// `flags`: 1 case-sensitive, 2 backwards, 4 incremental, 8 regex, 16 whole-word.
    fn pane_find(pane, bytes: len, flags: u32, now: f64) {
        pane.find(
            text(bytes),
            flags & 1 != 0,
            flags & 2 != 0,
            flags & 4 != 0,
            flags & 8 != 0,
            flags & 16 != 0,
            now,
        );
    }

    /// The scratch buffer holds `key` (`key_len` bytes), `code` (`code_len` bytes), and associated
    /// UTF-8 `text` (remaining bytes). `mods` bits 0..4 hold `Mods`, bits 4..6 hold `KeyEventType`
    /// (0 or 1 = press, 2 = repeat, 3 = release).
    fn pane_key(
        pane,
        bytes: len,
        key_len: usize,
        code_len: usize,
        mods: u32,
        shifted_key: u32,
        base_layout_key: u32,
        now: f64
    ) -> u32 {
        let key_end = key_len.min(bytes.len());
        let code_end = key_end.saturating_add(code_len).min(bytes.len());
        let key = text(&bytes[..key_end]);
        let code = text(&bytes[key_end..code_end]);
        let assoc_text = text(&bytes[code_end..]);
        let event = waylode_term_vt::KeyEvent {
            key,
            code,
            mods: mods_of(mods & 0x0f),
            event_type: waylode_term_vt::KeyEventType::from_u8(((mods >> 4) & 0x03) as u8),
            shifted_key,
            base_layout_key,
            text: assoc_text,
        };
        u32::from(pane.key_event(event, now))
    }
}

fn with_words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_le_bytes(*word))
        .collect()
}

fn mods_of(bits: u32) -> Mods {
    Mods(bits as u8)
}

exports! { plain
    fn pane_resize(pane, cols: usize, rows: usize) { pane.resize(cols, rows) }

    fn pane_metrics(pane, cell_w: u32, cell_h: u32, atlas_px: u32) -> u32 { u32::from(pane.set_metrics(cell_w, cell_h, atlas_px)) }

    /// `flags`: 1 Option/Alt is Meta, 2 smooth wheel, 4 a Mac, 8 programming font ligatures.
    fn pane_options(pane, flags: u32, history: usize) {
        pane.set_options(
            Options {
                meta_is_alt: flags & 1 != 0,
                smooth: flags & 2 != 0,
                mac: flags & 4 != 0,
                ligatures: flags & 8 != 0,
            },
            history,
        );
    }

    fn pane_focus(pane, focused: u32, now: f64) { pane.set_focus(focused != 0, now) }

    fn pane_wheel(pane, dy: f64, by: f64, notched: u32, x: f64, y: f64, mods: u32, now: f64) {
        pane.wheel((dy, by), notched != 0, (x, y), mods_of(mods), now);
    }

    /// `to`: 0 bottom, 1 the row `value`, 2 down by `value` rows.
    fn pane_scroll(pane, to: u32, value: i32, now: f64) {
        pane.scroll(match to { 0 => ScrollTo::Bottom, 1 => ScrollTo::Line(value), _ => ScrollTo::By(value) }, now);
    }

    /// `kind`: 0 down, 1 move, 2 up.
    fn pane_pointer(pane, kind: u32, button: u32, x: f64, y: f64, mods: u32, clicks: u32, now: f64) {
        let kind = match kind { 0 => Pointer::Down, 1 => Pointer::Move, _ => Pointer::Up };
        pane.pointer(kind, button as u8, (x, y), mods_of(mods), clicks, now);
    }

    /// `what`: 0 nothing, 1 everything, 2 the rows `from..=to`.
    fn pane_select(pane, what: u32, from: usize, to: usize) {
        match what { 0 => pane.select_none(), 1 => pane.select_all(), _ => pane.select_rows(from, to) }
    }

    fn pane_underline(pane, row: i32, from: i32, end_row: i32, to: i32) { pane.underline(row, from, end_row, to) }

    /// Whether output that was fed waits for `pane_go_on`.
    fn pane_busy(pane) -> u32 { u32::from(pane.is_busy()) }

    fn pane_go_on(pane) { pane.go_on() }

    /// Lets go of an update that is held back; `pane_busy` afterwards says whether all of it is taken.
    fn pane_settle(pane) { pane.settle() }

    fn pane_clear(pane) { pane.clear() }

    fn pane_reset(pane) { pane.reset() }

    fn pane_invalidate(pane) { pane.invalidate() }

    /// 1 when there is something new to draw. Serve the glyph requests before uploading instances.
    fn pane_frame(pane, now: f64) -> u32 { u32::from(pane.draw(now)) }

    /// Milliseconds until the pane wants a frame though nothing arrives: 0 the next, -1 never.
    fn pane_wake(pane, now: f64) -> f64 { pane.wake(now).unwrap_or(-1.0) }

    /// Time passes for a pane that is not drawn. Returns as `pane_wake`.
    fn pane_idle(pane, now: f64) -> f64 { pane.idle(now).unwrap_or(-1.0) }

    fn pane_glyph_is_colour(pane, slot: u32) {
        if let Some(frame) = pane.frame_mut() {
            frame.glyph_is_colour(slot as u16);
        }
    }

    /// Bytes the grid's history holds, for the memory bench.
    fn pane_history_bytes(pane) -> usize { pane.term.history_bytes() }
}

/// # Safety
/// `pane` came from [`pane_open`] and is not closed; it is after this.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pane_close(pane: *mut Pane) {
    // SAFETY: made by `Box::into_raw`, and the caller gives it up.
    drop(unsafe { Box::from_raw(pane) });
}

/// Pointers and sizes of the frame [`pane_frame`] built: instances, slots, columns, slot rows,
/// dirty ranges and their count, offset (f32), cursor shape, column, row, width and colour,
/// glyph requests and their count, their arena, atlas epoch, thumb top and height (f32) and
/// colour, and whether the atlas was too small for the screen's glyphs.
///
/// # Safety
/// `pane` came from [`pane_open`] and is not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pane_table(pane: *mut Pane) -> *const u32 {
    // SAFETY: this function's own contract.
    let pane = unsafe { &*pane };
    with(|io| {
        io.table = [0; TABLE_WORDS];
        if let Some(frame) = pane.frame() {
            let address = |p: *const u8| p.addr() as u32;
            let cursor = frame.cursor();
            let thumb = pane.thumb();
            io.table = [
                address(frame.instances().as_ptr().cast()),
                frame.slot_rows().len() as u32,
                frame.cols() as u32,
                address(frame.slot_rows().as_ptr().cast()),
                address(frame.dirty().as_ptr().cast()),
                frame.dirty().len() as u32,
                frame.offset_px().to_bits(),
                if cursor.shape == CursorDraw::Block {
                    0
                } else {
                    cursor.shape as u32
                },
                cursor.col,
                cursor.row as u32,
                cursor.width_cells,
                cursor.rgba,
                address(frame.requests().as_ptr().cast()),
                frame.requests().len() as u32,
                address(frame.arena().as_ptr()),
                frame.atlas_epoch(),
                thumb.top.to_bits(),
                thumb.height.to_bits(),
                thumb.rgba,
                u32::from(frame.stats().glyphs_dropped > 0),
            ];
        }
        io.table.as_ptr()
    })
}

/// Columns, rows, history above the screen, first row shown, cursor column and row, flags
/// (1 alternate screen, 2 bracketed paste, 4 application cursor keys), mouse mode, a number
/// that moves with any change, rows evicted, sub-row offset.
///
/// # Safety
/// `pane` came from [`pane_open`] and is not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pane_state(pane: *mut Pane) -> *const i32 {
    // SAFETY: this function's own contract.
    let state = unsafe { &mut *pane }.state();
    with(|io| {
        io.state = state.0;
        io.state.as_ptr()
    })
}

fn word(out: &mut Vec<u8>, value: i32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn padded(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(bytes);
    out.resize(out.len().next_multiple_of(4), 0);
}

/// Writes what happened since the last call and returns how many records there are. A record is
/// `[kind, a, b, has_range, r0, r1, r2, r3, len]` and `len` bytes padded to a word. An OSC's row
/// is `r0`.
///
/// # Safety
/// `pane` came from [`pane_open`] and is not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pane_events(pane: *mut Pane) -> usize {
    // SAFETY: this function's own contract.
    let notices = unsafe { &mut *pane }.take_notices();
    with(|io| {
        empty(&mut io.out);
        for notice in &notices {
            let row;
            let (kind, a, b, range, bytes): (i32, i32, i32, Option<[i32; 4]>, &[u8]) = match notice
            {
                Notice::Data(bytes) => (1, 0, 0, None, bytes),
                Notice::Binary(bytes) => (2, 0, 0, None, bytes),
                Notice::Osc {
                    code,
                    anchor,
                    row,
                    payload,
                } => (
                    3,
                    i32::from(*code),
                    *anchor as i32,
                    Some([*row, 0, 0, 0]),
                    payload,
                ),
                Notice::Title(title) => (4, 0, 0, None, title.as_bytes()),
                Notice::Bell => (5, 0, 0, None, &[]),
                Notice::Anchor { id, row: to } => {
                    row = [id.to_le_bytes(), to.to_le_bytes()].concat();
                    (6, 0, 0, None, &row)
                }
                Notice::Selection { text, range } => (7, 0, 0, *range, text.as_bytes()),
                Notice::Found {
                    index,
                    count,
                    range,
                    invalid,
                } => (
                    8,
                    *index,
                    *count as i32,
                    *range,
                    if *invalid { &[1] } else { &[] },
                ),
            };
            for value in [kind, a, b, i32::from(range.is_some())] {
                word(&mut io.out, value);
            }
            for value in range.unwrap_or_default() {
                word(&mut io.out, value);
            }
            word(&mut io.out, bytes.len() as i32);
            padded(&mut io.out, bytes);
        }
    });
    notices.len()
}

/// Rows `from..to` by index, or as many of them as an answer may hold: `[rows, addresses, more]`, then
/// for each row `[index, wrapped, text_len, cells, links]`, the text, one width per character (none when
/// each is one cell), and `[from, to, address]` for each link the program marked (OSC 8). Last the
/// addresses, `[len]` and the text of each, counted from 0. Text and widths are padded to a word.
/// `flags`: 1 the normal buffer, 2 with links.
///
/// # Safety
/// `pane` came from [`pane_open`] and is not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pane_rows(pane: *mut Pane, from: usize, to: usize, flags: u32) {
    // SAFETY: this function's own contract.
    let term = &unsafe { &*pane }.term;
    let (normal, linked) = (flags & 1 != 0, flags & 2 != 0);
    let (mut line, mut cells, mut links) = (String::new(), Vec::new(), Vec::new());
    let (mut rows, mut more) = (0, 0);
    let (mut numbers, mut addresses) = (HashMap::new(), Vec::new());
    with(|io| {
        empty(&mut io.out);
        io.out.resize(12, 0);
        for index in from..to {
            if io.out.len() + addresses.len() > MAX_ANSWER {
                more = 1;
                break;
            }
            line.clear();
            cells.clear();
            links.clear();
            let Some(wrapped) = term.row_text(index, normal, &mut line, &mut cells) else {
                break;
            };
            let mut count = 0;
            if linked && (!normal || !term.alt_screen()) {
                term.link_spans(index, |start, end, link, uri| {
                    count += 1;
                    let next = numbers.len();
                    let number = *numbers.entry(link).or_insert_with(|| {
                        word(&mut addresses, uri.len() as i32);
                        padded(&mut addresses, uri.as_bytes());
                        next
                    });
                    for value in [start, end, number] {
                        word(&mut links, value as i32);
                    }
                });
            }
            rows += 1;
            for value in [
                index as i32,
                i32::from(wrapped),
                line.len() as i32,
                cells.len() as i32,
                count,
            ] {
                word(&mut io.out, value);
            }
            padded(&mut io.out, line.as_bytes());
            padded(&mut io.out, &cells);
            io.out.extend_from_slice(&links);
        }
        for (at, value) in [rows, numbers.len() as u32, more].into_iter().enumerate() {
            io.out[at * 4..][..4].copy_from_slice(&value.to_le_bytes());
        }
        io.out.extend_from_slice(&addresses);
    });
}

/// The screen, history and styles as output that draws them again.
///
/// # Safety
/// `pane` came from [`pane_open`] and is not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pane_serialize(pane: *mut Pane) {
    // SAFETY: this function's own contract.
    let bytes = unsafe { &mut *pane }.serialize();
    with(|io| io.out = bytes);
}

#[cfg(test)]
mod tests;
