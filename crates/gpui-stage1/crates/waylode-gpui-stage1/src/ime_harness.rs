//! `EntityInputHandler` IME verification harness for Stage 1 GPUI parity.
//!
//! Mirrors the shipping IME guard contract in:
//! - `src/lib/keyboard/imeGuard.ts` (`isComposing === true || keyCode === 229`)
//! - `src/lib/components/TerminalSession.svelte` (`handleFindKey` Escape/Enter guards)
//!
//! Also tracks platform-specific upstream IME defects in `zed-industries/gpui`
//! (`gpui#109`, `gpui#73`, `gpui#67`) without silently waiving them.

use serde::{Deserialize, Serialize};
use std::ops::Range;

/// Outcome of a single Stage 1 parity check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    /// Verified passing in the Stage 1 harness on the current host.
    Pass,
    /// Verified failing or blocked by an open upstream `gpui =0.3.0` defect.
    Fail,
}

/// Platform scope for a parity check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformScope {
    All,
    Macos,
    Windows,
    Linux,
}

/// Structured result for one IME or AccessKit parity check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParityCheckResult {
    pub id: String,
    pub category: String,
    pub platform: PlatformScope,
    pub status: CheckStatus,
    pub upstream_issue: Option<String>,
    pub summary: String,
    pub evidence: String,
}

/// Command-key decision matching `src/lib/keyboard/imeGuard.ts` and
/// `TerminalSession.svelte::handleFindKey`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindKeyAction {
    /// Suppress key handling while an IME composition session is active.
    SuppressedByIme,
    /// Close the find bar (`Escape` when not composing).
    CloseFind,
    /// Run find next/previous (`Enter` / `Shift+Enter` when not composing).
    RunFind { reverse: bool },
    /// Not a find-bar command key.
    Ignore,
}

/// Pure IME composition guard matching `isImeComposition` (`imeGuard.ts:L8-L10`)
/// and `handleFindKey` (`TerminalSession.svelte:L2852-L2863`).
pub fn evaluate_find_key(
    key: &str,
    shift: bool,
    is_composing: bool,
    legacy_key_code: Option<u32>,
) -> FindKeyAction {
    if is_composing || legacy_key_code == Some(229) {
        return FindKeyAction::SuppressedByIme;
    }
    match key {
        "Escape" => FindKeyAction::CloseFind,
        "Enter" => FindKeyAction::RunFind { reverse: shift },
        _ => FindKeyAction::Ignore,
    }
}

/// Reusable text + IME composition buffer backing `gpui::EntityInputHandler`.
///
/// Tracks UTF-8 content, UTF-8 byte selection/marked ranges, and exact UTF-16
/// offset conversion required by GPUI's `EntityInputHandler` trait.
#[derive(Debug, Clone, Default)]
pub struct ImeTextBuffer {
    pub content: String,
    pub selected_range: Range<usize>,
    pub selection_reversed: bool,
    pub marked_range: Option<Range<usize>>,
    pub committed_chunks: Vec<String>,
}

impl ImeTextBuffer {
    /// True while a preedit/marked composition range is active.
    pub fn is_composing(&self) -> bool {
        self.marked_range.is_some()
    }

    /// Converts a UTF-16 code-unit offset into a UTF-8 byte offset.
    pub fn offset_from_utf16(&self, utf16_offset: usize) -> usize {
        let mut utf8 = 0;
        let mut utf16 = 0;
        for ch in self.content.chars() {
            if utf16 >= utf16_offset {
                break;
            }
            utf16 += ch.len_utf16();
            utf8 += ch.len_utf8();
        }
        utf8
    }

    /// Converts a UTF-8 byte offset into a UTF-16 code-unit offset.
    pub fn offset_to_utf16(&self, utf8_offset: usize) -> usize {
        let mut utf8 = 0;
        let mut utf16 = 0;
        for ch in self.content.chars() {
            if utf8 >= utf8_offset {
                break;
            }
            utf8 += ch.len_utf8();
            utf16 += ch.len_utf16();
        }
        utf16
    }

    pub fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    pub fn range_to_utf16(&self, range_utf8: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range_utf8.start)..self.offset_to_utf16(range_utf8.end)
    }

    pub fn text_length_utf16(&self) -> usize {
        self.content.encode_utf16().count()
    }

    pub fn text_for_range_utf16(&self, range_utf16: Range<usize>) -> (String, Range<usize>) {
        let utf8 = self.range_from_utf16(&range_utf16);
        let actual_utf16 = self.range_to_utf16(&utf8);
        (self.content[utf8].to_string(), actual_utf16)
    }

    pub fn marked_text_range_utf16(&self) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|r| self.range_to_utf16(r))
    }

    pub fn unmark_text(&mut self) {
        self.marked_range = None;
    }

    /// `EntityInputHandler::replace_and_mark_text_in_range` semantics: updates
    /// the active preedit composition range without committing.
    pub fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        self.content.replace_range(range.clone(), new_text);
        if !new_text.is_empty() {
            self.marked_range = Some(range.start..range.start + new_text.len());
        } else {
            self.marked_range = None;
        }
        self.selected_range = new_selected_range_utf16
            .as_ref()
            .map(|rel| {
                let start = self.offset_from_utf16(self.offset_to_utf16(range.start) + rel.start);
                let end = self.offset_from_utf16(self.offset_to_utf16(range.start) + rel.end);
                start..end
            })
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
        self.selection_reversed = false;
    }

    /// `EntityInputHandler::replace_text_in_range` semantics: commits finalized
    /// text and clears any active marked composition range.
    pub fn replace_text_in_range(&mut self, range_utf16: Option<Range<usize>>, new_text: &str) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        self.content.replace_range(range.clone(), new_text);
        let cursor = range.start + new_text.len();
        self.selected_range = cursor..cursor;
        self.selection_reversed = false;
        self.marked_range = None;
        if !new_text.is_empty() {
            self.committed_chunks.push(new_text.to_string());
        }
    }
}

/// Runs the repeatable Stage 1 `EntityInputHandler` IME parity checks and
/// appends explicit upstream defect records for macOS and Linux (`gpui#109`,
/// `gpui#73`, `gpui#67`).
pub fn run_ime_parity_checks() -> Vec<ParityCheckResult> {
    let mut results = Vec::new();

    // 1. Japanese & CJK composition confirmation via EntityInputHandler semantics.
    let mut jp = ImeTextBuffer::default();
    jp.replace_and_mark_text_in_range(None, "にほんご", None);
    let composing_active = jp.is_composing() && jp.marked_text_range_utf16() == Some(0..4);
    jp.replace_text_in_range(None, "日本語");
    let jp_ok = composing_active
        && !jp.is_composing()
        && jp.content == "日本語"
        && jp.selected_range == (jp.content.len()..jp.content.len())
        && jp.committed_chunks == vec!["日本語".to_string()];
    results.push(ParityCheckResult {
        id: "ime-cjk-composition-confirm".into(),
        category: "ime".into(),
        platform: PlatformScope::All,
        status: if jp_ok {
            CheckStatus::Pass
        } else {
            CheckStatus::Fail
        },
        upstream_issue: None,
        summary: "EntityInputHandler Japanese/CJK marked preedit and commit lifecycle".into(),
        evidence: format!(
            "preedit 'にほんご' -> commit '{}' (utf16_len={}, composing_cleared={})",
            jp.content,
            jp.text_length_utf16(),
            !jp.is_composing()
        ),
    });

    // 2. Escape and Enter guards matching imeGuard.ts & TerminalSession.svelte:L2852-L2863.
    let mut guarded = ImeTextBuffer::default();
    guarded.replace_and_mark_text_in_range(None, "かんじ", None);
    let esc_during = evaluate_find_key("Escape", false, guarded.is_composing(), None);
    let enter_during = evaluate_find_key("Enter", false, guarded.is_composing(), None);
    let legacy_229 = evaluate_find_key("Enter", false, false, Some(229));
    guarded.replace_text_in_range(None, "漢字");
    let esc_after = evaluate_find_key("Escape", false, guarded.is_composing(), None);
    let enter_after = evaluate_find_key("Enter", false, guarded.is_composing(), None);
    let shift_enter_after = evaluate_find_key("Enter", true, guarded.is_composing(), None);
    let guard_ok = esc_during == FindKeyAction::SuppressedByIme
        && enter_during == FindKeyAction::SuppressedByIme
        && legacy_229 == FindKeyAction::SuppressedByIme
        && esc_after == FindKeyAction::CloseFind
        && enter_after == FindKeyAction::RunFind { reverse: false }
        && shift_enter_after == FindKeyAction::RunFind { reverse: true };
    results.push(ParityCheckResult {
        id: "ime-escape-enter-guard".into(),
        category: "ime".into(),
        platform: PlatformScope::All,
        status: if guard_ok {
            CheckStatus::Pass
        } else {
            CheckStatus::Fail
        },
        upstream_issue: None,
        summary: "Escape/Enter suppressed during IME composition (parity with imeGuard.ts and TerminalSession.svelte:L2852-L2863)".into(),
        evidence: format!(
            "during=({esc_during:?}, {enter_during:?}, keyCode229={legacy_229:?}); after=({esc_after:?}, {enter_after:?}, {shift_enter_after:?})"
        ),
    });

    // 3. UTF-16 surrogate pair and multi-byte offset conversion.
    let mut utf16 = ImeTextBuffer::default();
    utf16.replace_text_in_range(None, "🚀日本語");
    let (slice, actual) = utf16.text_for_range_utf16(2..5);
    let utf16_ok = utf16.text_length_utf16() == 5 && slice == "日本語" && actual == (2..5);
    results.push(ParityCheckResult {
        id: "ime-utf16-surrogate-offsets".into(),
        category: "ime".into(),
        platform: PlatformScope::All,
        status: if utf16_ok {
            CheckStatus::Pass
        } else {
            CheckStatus::Fail
        },
        upstream_issue: None,
        summary: "UTF-16 surrogate pair and CJK offset conversion in EntityInputHandler".into(),
        evidence: format!(
            "content='{}', utf16_len={}, slice(2..5)='{}' (actual={actual:?})",
            utf16.content,
            utf16.text_length_utf16(),
            slice
        ),
    });

    // 4. Upstream macOS Japanese/CJK menu bar interaction defect (gpui#109).
    results.push(ParityCheckResult {
        id: "ime-macos-cjk-menubar".into(),
        category: "ime".into(),
        platform: PlatformScope::Macos,
        status: CheckStatus::Fail,
        upstream_issue: Some("https://github.com/zed-industries/gpui/issues/109".into()),
        summary: "macOS menu bar items flicker or fail to stay open with Japanese/CJK IMEs".into(),
        evidence: "Open upstream gpui 0.3.0 platform defect (gpui#109); cannot be worked around in EntityInputHandler and must not be silently waived.".into(),
    });

    // 5. Upstream macOS input source indicator defect (gpui#73).
    results.push(ParityCheckResult {
        id: "ime-macos-input-source-hud".into(),
        category: "ime".into(),
        platform: PlatformScope::Macos,
        status: CheckStatus::Fail,
        upstream_issue: Some("https://github.com/zed-industries/gpui/issues/73".into()),
        summary: "macOS keyboard input source HUD does not display outside text inputs".into(),
        evidence: "Open upstream gpui 0.3.0 platform defect (gpui#73); switching input sources while terminal canvas or non-input pane is focused omits macOS HUD.".into(),
    });

    // 6. Upstream Linux X11 dead-key sequence defect (gpui#67).
    results.push(ParityCheckResult {
        id: "ime-linux-x11-dead-keys".into(),
        category: "ime".into(),
        platform: PlatformScope::Linux,
        status: CheckStatus::Fail,
        upstream_issue: Some("https://github.com/zed-industries/gpui/issues/67".into()),
        summary: "Linux X11 dead-key sequences produce wrong characters (e.g. 'ć' instead of 'ç')".into(),
        evidence: "Open upstream gpui 0.3.0 Linux X11 keymap defect (gpui#67); affects Portuguese/French/international dead-key input in terminal and find bar.".into(),
    });

    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ime_checks_pass_local_guards_and_record_upstream_failures() {
        let checks = run_ime_parity_checks();
        assert_eq!(checks.len(), 6);
        assert_eq!(checks[0].status, CheckStatus::Pass);
        assert_eq!(checks[1].status, CheckStatus::Pass);
        assert_eq!(checks[2].status, CheckStatus::Pass);
        // Upstream defects must remain explicitly Fail, never waived.
        for id in [
            "ime-macos-cjk-menubar",
            "ime-macos-input-source-hud",
            "ime-linux-x11-dead-keys",
        ] {
            let check = checks.iter().find(|c| c.id == id).expect("check present");
            assert_eq!(check.status, CheckStatus::Fail, "{id} must record Fail");
            assert!(
                check.upstream_issue.is_some(),
                "{id} must link upstream issue"
            );
        }
    }
}
