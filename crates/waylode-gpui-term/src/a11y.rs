//! Baseline AccessKit accessibility metadata and GPUI 0.3.0 platform gap log.
//!
//! GPUI exposes low-level `Role`, `aria_label`, `aria_description`, and
//! `on_a11y_action` hooks on elements, plus manual `EntityInputHandler` for IME.
//! Unlike a browser DOM/xterm.js pane, terminal cell-grid semantics, live-region
//! announcements, and IME candidate-window placement must be wired explicitly.

use serde::{Deserialize, Serialize};

/// Baseline AccessKit metadata attached to the terminal pane container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalA11yMetadata {
    pub role: &'static str,
    pub label: String,
    pub description: String,
    pub active_line_text: String,
    pub scrolled_back: bool,
    pub find_open: bool,
    pub search_summary: String,
}

impl TerminalA11yMetadata {
    /// Builds an accessible snapshot from the current terminal state.
    pub fn from_state(
        session_name: &str,
        rows: usize,
        cols: usize,
        active_line_text: String,
        scrolled_back: bool,
        find_open: bool,
        search_summary: String,
    ) -> Self {
        Self {
            role: "TextInput",
            label: format!("Terminal session {session_name} ({cols}x{rows})"),
            description: if scrolled_back {
                "Scrolled back in terminal history; press End or click Latest output to return."
                    .to_owned()
            } else {
                "Interactive terminal canvas attached to waylode-ptyd.".to_owned()
            },
            active_line_text,
            scrolled_back,
            find_open,
            search_summary,
        }
    }
}

/// A concrete platform gap observed while wiring GPUI 0.3.0 IME or AccessKit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformGap {
    pub area: &'static str,
    pub platforms: &'static str,
    pub summary: &'static str,
    pub mitigation: &'static str,
}

/// Returns the catalog of GPUI 0.3.0 platform gaps observed during Stage 1 testing.
pub fn observed_platform_gaps() -> Vec<PlatformGap> {
    vec![
        PlatformGap {
            area: "IME",
            platforms: "macOS, Windows, Linux (Wayland/X11)",
            summary: "No built-in terminal IME handler; EntityInputHandler must be implemented manually with UTF-16 offset conversion, marked-text underline rendering, and cursor-cell bounds_for_range.",
            mitigation: "Implemented manual EntityInputHandler on TerminalView with cursor-cell candidate anchor and preedit underline quad in TerminalElement.",
        },
        PlatformGap {
            area: "IME (Linux X11/Wayland)",
            platforms: "Linux",
            summary: "Linux X11/Wayland IME preedit delivery depends on compositor text-input-v3 / xim support and requires explicit window.handle_input registration every paint frame.",
            mitigation: "Registered ElementInputHandler unconditionally on each paint pass and tracked preedit state in TerminalState.",
        },
        PlatformGap {
            area: "AccessKit",
            platforms: "macOS (VoiceOver), Windows (NVDA/Narrator), Linux (AT-SPI)",
            summary: "Custom canvas Elements have no automatic per-row text runs or ARIA live-region announcements; only container-level Role, aria_label, and explicit on_a11y_action hooks are exposed.",
            mitigation: "Attached Role::Application root, Role::TextInput terminal canvas, dynamic aria_label/aria_description with cursor row summary, and accessible find-bar buttons.",
        },
        PlatformGap {
            area: "Pre-1.0 API & MSRV",
            platforms: "All",
            summary: "gpui = \"=0.3.0\" is pre-1.0 with no MSRV guarantee, edition 2024 dependency graph, and split gpui_platform crate required for native window startup.",
            mitigation: "Isolated inside crates/waylode-gpui-term with exact \"=0.3.0\" pin and dedicated Cargo.lock so src-tauri remains completely unaffected.",
        },
    ]
}
