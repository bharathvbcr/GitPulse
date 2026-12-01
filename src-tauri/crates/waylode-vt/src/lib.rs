//! Terminal state core: an `alacritty_terminal` engine behind a [`Handler`]
//! wrapper.
//!
//! The wrapper forwards every `Handler` method to the engine and corrects
//! three engine behaviours (each behind a switch in [`Switches`]):
//!
//! * a write into the last cell of a soft-wrapped row clears the row's
//!   continuation flag (`WRAPLINE`);
//! * `ESC[2J` on the primary screen pushes the screen into scrollback;
//! * SGR 21 cancels bold instead of selecting double underline.
//!
//! [`Handler`]: alacritty_terminal::vte::ansi::Handler

mod core;
mod sync;
mod wrapper;

pub use crate::core::{Listener, Switches, VtCore, MIN_COLUMNS, MIN_ROWS};
pub use crate::sync::FlagSync;
pub use crate::wrapper::Guard;
pub use alacritty_terminal;
