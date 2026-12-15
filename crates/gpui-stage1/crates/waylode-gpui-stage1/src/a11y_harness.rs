//! `A11ySubtreeBuilder` and AccessKit verification harness for Stage 1 GPUI parity.
//!
//! Validates GPUI 0.3.0 accessibility behavior against:
//! - GPUI accessibility docs (stable element IDs, manual keyboard focus, `A11ySubtreeBuilder`)
//! - Shipping Waylode accessibility contracts (`accessibility.contract.test.ts`,
//!   `themeAccessibility.contract.test.ts`, `TerminalSession.svelte` polite live region)
//! - Open upstream `zed-industries/gpui` AccessKit issues:
//!   `gpui#274`, `gpui#200`, `gpui#201`, `gpui#224`, `gpui#223`.

use crate::ime_harness::{CheckStatus, ParityCheckResult, PlatformScope};
use serde_json::Value;

/// Parsed summary of `Window::debug_a11y_tree_json()` from GPUI 0.3.0.
#[derive(Debug, Clone, Default)]
pub struct A11yTreeInspection {
    pub total_nodes: usize,
    pub synthetic_node_count: usize,
    pub focus_id: Option<String>,
    pub roles: Vec<String>,
    pub names: Vec<String>,
    pub values: Vec<String>,
    pub has_status_announcer: bool,
    pub text_input_exposes_value: bool,
    pub text_input_exposes_selection: bool,
}

/// Inspects the JSON produced by `gpui::Window::debug_a11y_tree_json()`.
pub fn inspect_debug_a11y_json(raw_json: &str) -> Result<A11yTreeInspection, String> {
    let root: Value =
        serde_json::from_str(raw_json).map_err(|err| format!("invalid a11y json: {err}"))?;
    let mut out = A11yTreeInspection {
        focus_id: root.get("focus").and_then(|v| {
            v.as_str()
                .map(str::to_owned)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        }),
        ..Default::default()
    };

    let node_values: Vec<&Value> = if let Some(map) = root.get("nodes").and_then(Value::as_object) {
        map.values().collect()
    } else if let Some(arr) = root.get("nodes").and_then(Value::as_array) {
        arr.iter()
            .map(|entry| {
                entry
                    .as_array()
                    .and_then(|pair| pair.get(1))
                    .unwrap_or(entry)
            })
            .collect()
    } else {
        Vec::new()
    };

    out.total_nodes = node_values.len();
    for entry in node_values {
        if entry.get("synthetic").and_then(Value::as_bool) == Some(true) {
            out.synthetic_node_count += 1;
        }
        let aria = entry.get("aria").unwrap_or(entry);
        if let Some(role) = aria.get("role").and_then(Value::as_str) {
            out.roles.push(role.to_string());
            if role.eq_ignore_ascii_case("Status") {
                out.has_status_announcer = true;
            }
            if role.eq_ignore_ascii_case("TextInput") {
                if aria.get("value").and_then(Value::as_str).is_some() {
                    out.text_input_exposes_value = true;
                }
                if aria.get("textSelection").is_some() || aria.get("text_selection").is_some() {
                    out.text_input_exposes_selection = true;
                }
            }
        }
        if let Some(name) = aria
            .get("label")
            .or_else(|| aria.get("name"))
            .and_then(Value::as_str)
        {
            out.names.push(name.to_string());
        }
        if let Some(value) = aria.get("value").and_then(Value::as_str) {
            out.values.push(value.to_string());
        }
    }
    Ok(out)
}

/// Returns the Stage 1 AccessKit parity check matrix, combining local
/// `A11ySubtreeBuilder` verification results with explicit upstream defect
/// records (`gpui#274`, `gpui#200`, `gpui#201`, `gpui#224`, `gpui#223`).
pub fn build_a11y_parity_checks(
    synthetic_subtree_ok: bool,
    stable_ids_and_focus_ok: bool,
    find_bar_native_value_exposed: bool,
    cached_view_nodes_persist: bool,
) -> Vec<ParityCheckResult> {
    vec![
        ParityCheckResult {
            id: "a11y-stable-ids-and-focus".into(),
            category: "a11y".into(),
            platform: PlatformScope::All,
            status: if stable_ids_and_focus_ok {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            upstream_issue: None,
            summary: "Stable ElementId and manual keyboard FocusHandle wiring per GPUI accessibility docs".into(),
            evidence: "TerminalPaneView assigns stable .id(), .track_focus(), .role(), and .aria_label() across frames.".into(),
        },
        ParityCheckResult {
            id: "a11y-subtree-builder-terminal-lines".into(),
            category: "a11y".into(),
            platform: PlatformScope::All,
            status: if synthetic_subtree_ok {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            upstream_issue: None,
            summary: "A11ySubtreeBuilder synthetic terminal grid lines and polite live status node".into(),
            evidence: "TerminalGridElement::a11y_synthetic_children emits deterministic synthetic_node_id() children and Live::Polite status announcement.".into(),
        },
        ParityCheckResult {
            id: "a11y-editable-findbar-value-selection".into(),
            category: "a11y".into(),
            platform: PlatformScope::All,
            status: if find_bar_native_value_exposed {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            upstream_issue: Some("https://github.com/zed-industries/gpui/issues/274".into()),
            summary: "Editable find-bar value, text selection, and caret bounds exposed to AccessKit".into(),
            evidence: "Open upstream gpui 0.3.0 defect (gpui#274): editable text fields do not expose value, selection, or caret bounds to AccessKit natively.".into(),
        },
        ParityCheckResult {
            id: "a11y-cached-view-node-persistence".into(),
            category: "a11y".into(),
            platform: PlatformScope::All,
            status: if cached_view_nodes_persist {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
            upstream_issue: Some("https://github.com/zed-industries/gpui/issues/200".into()),
            summary: "Cached views retain AccessKit nodes and keyboard focus across frames".into(),
            evidence: "Open upstream gpui 0.3.0 defect (gpui#200): cached views drop accessibility nodes on cached frames and reset focus to the window.".into(),
        },
        ParityCheckResult {
            id: "a11y-macos-voiceover-focus".into(),
            category: "a11y".into(),
            platform: PlatformScope::Macos,
            status: CheckStatus::Fail,
            upstream_issue: Some("https://github.com/zed-industries/gpui/issues/201".into()),
            summary: "macOS VoiceOver reports focused control instead of AXWindow".into(),
            evidence: "Open upstream gpui 0.3.0 defect (gpui#201): gpui_macos reports AXWindow as the focused accessibility element instead of the focused control.".into(),
        },
        ParityCheckResult {
            id: "a11y-linux-atspi-text-interface".into(),
            category: "a11y".into(),
            platform: PlatformScope::Linux,
            status: CheckStatus::Fail,
            upstream_issue: Some("https://github.com/zed-industries/gpui/issues/224".into()),
            summary: "Linux AT-SPI exposes Text interface for static/terminal text browse mode".into(),
            evidence: "Open upstream gpui 0.3.0 defect (gpui#224): gpui_linux static text exposes no AT-SPI Text interface, breaking Orca/screen-reader browse mode.".into(),
        },
        ParityCheckResult {
            id: "a11y-linux-atspi-window-bounds".into(),
            category: "a11y".into(),
            platform: PlatformScope::Linux,
            status: CheckStatus::Fail,
            upstream_issue: Some("https://github.com/zed-industries/gpui/issues/223".into()),
            summary: "Linux AT-SPI window frame bounds and X11 screen coordinates".into(),
            evidence: "Open upstream gpui 0.3.0 defect (gpui#223): gpui_linux accessible window frame lacks bounds and X11 screen coordinates ignore window position.".into(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_all_five_upstream_a11y_defects_without_waiving() {
        let checks = build_a11y_parity_checks(true, true, false, false);
        assert_eq!(checks.len(), 7);
        assert_eq!(checks[0].status, CheckStatus::Pass);
        assert_eq!(checks[1].status, CheckStatus::Pass);
        for id in [
            "a11y-editable-findbar-value-selection",
            "a11y-cached-view-node-persistence",
            "a11y-macos-voiceover-focus",
            "a11y-linux-atspi-text-interface",
            "a11y-linux-atspi-window-bounds",
        ] {
            let check = checks.iter().find(|c| c.id == id).expect("check present");
            assert_eq!(check.status, CheckStatus::Fail, "{id} must record Fail");
            assert!(check.upstream_issue.is_some());
        }
    }
}
