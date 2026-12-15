//! Stage 1 GPUI terminal pane evaluation crate.
//!
//! Connects `waylode-vt` (`alacritty_terminal` behind Waylode's parity wrapper)
//! and headless `waylode-ptyd` to the Stage 1 facade (`waylode-gpui-facade`)
//! without importing any unstable `gpui` internals directly.

pub mod bench;
pub mod pane;
pub mod ptyd_client;
