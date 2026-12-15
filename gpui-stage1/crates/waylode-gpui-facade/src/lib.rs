//! Thin internal Stage 1 facade over `gpui = "=0.3.0"`.
//!
//! # Why this crate exists
//!
//! `gpui` is pre-1.0 with breaking API changes across minor releases and no
//! MSRV guarantee. Placing GPUI behind Waylode-owned traits insulates the
//! Stage 1 terminal prototype (`waylode-gpui-terminal`) from upstream churn
//! while keeping the facade strictly limited to the terminal input, focus, and
//! accessibility primitives needed for Stage 1 evaluation.
//!
//! Downstream Stage 1 crates **must not** depend on `gpui` directly. This
//! crate intentionally does not re-export raw `gpui::*` symbols.

pub mod a11y;
pub mod focus;
pub mod input;
pub mod parity;

/// Exact crates.io version pinned by this Stage 1 facade.
pub const GPUI_PINNED_VERSION: &str = "0.3.0";

/// Minimum scope guarantee: Stage 1 evaluates macOS baseline while explicitly
/// deferring Windows UIA and Linux AT-SPI screen-reader parity behind opt-in
/// Cargo features (`windows-uia-parity`, `linux-atspi-parity`).
pub fn platform_a11y_support() -> parity::PlatformA11ySupport {
    parity::PlatformA11ySupport::current()
}
