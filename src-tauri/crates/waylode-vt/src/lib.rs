// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Terminal state core: an `alacritty_terminal` engine behind a [`Handler`]
//! wrapper.
//!
//! The wrapper forwards every `Handler` method to the engine and corrects
//! six engine behaviours (each behind a switch in [`Switches`]):
//!
//! * a write into the last cell of a soft-wrapped row clears the row's
//!   continuation flag (`WRAPLINE`);
//! * `ESC[2J` on the primary screen pushes the screen into scrollback;
//! * SGR 21 cancels bold instead of selecting double underline;
//! * `ESC[1J` with the cursor on row 1 leaves row 0 (an off-by-one in the engine);
//! * LF, VT, FF, IND, NEL, RI, IL, DL, ICH, DCH and ECH keep a pending wrap, so the next glyph
//!   wraps onto a blank continued row (xterm and xterm.js end the pending wrap);
//! * DCH with a count past the margin erases cells left of the cursor.
//!
//! The synchronized-update (DEC 2026) timeout is vte's own `StdSyncHandler`, which is
//! already a flag: it answers `pending_timeout` from "a timeout was set and not cleared",
//! never from a clock, and records the deadline for the owner's timer
//! ([`VtCore::sync_deadline`]). Expiry goes only through `stop_sync`
//! ([`VtCore::expire_sync`]), so held bytes are always applied before newer ones.
//!
//! Note for M2: the forwarding contract (`tests/forwarding_contract.rs`) reads vte's source
//! from this crate's own `Cargo.lock`. Once the crate is wired into src-tauri, the vte the
//! app links is the one in `src-tauri/Cargo.lock`; the contract must then read that lock, or
//! assert that both resolve the same vte version.
//!
//! [`Handler`]: alacritty_terminal::vte::ansi::Handler

mod core;
mod extract;
pub mod grapheme;
mod wrapper;

pub use crate::core::{
    Listener, Switches, VtCore, MAX_CLIPBOARD_PAYLOAD_BYTES, MAX_CLIPBOARD_QUEUE_LEN, MIN_COLUMNS,
    MIN_ROWS,
};
pub use crate::extract::logical_lines;
pub use crate::grapheme::{grapheme_width, MODE_GRAPHEME_CLUSTERING};
pub use alacritty_terminal;
