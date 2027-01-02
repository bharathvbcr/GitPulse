// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a model's review of a diff says. Ported from
//! `src/lib/diff/aiReview.ts`.

use waylode_gpui_views::kit::format::plural;

use super::selection::Selection;
use super::Question;
use crate::wire::{
    AiReadiness, AiReview, AiReviewAnchor, AiReviewFinding, AiReviewSeverity, ReviewTarget,
};

pub fn severity_label(severity: AiReviewSeverity) -> &'static str {
    match severity {
        AiReviewSeverity::Critical => "Critical",
        AiReviewSeverity::High => "High",
        AiReviewSeverity::Medium => "Medium",
        AiReviewSeverity::Low => "Low",
    }
}

/// Where a finding is, only as exactly as it was confirmed.
pub fn finding_place(finding: &AiReviewFinding) -> String {
    let path = &finding.file_path;
    match (finding.anchor, finding.start_line) {
        (AiReviewAnchor::General, _) if path.is_empty() => "General".into(),
        (AiReviewAnchor::General, _) => format!("General ({path} is not in this diff)"),
        (AiReviewAnchor::File, _) | (_, None) => path.clone(),
        (AiReviewAnchor::Line, Some(start)) => {
            let end = finding.end_line.filter(|end| *end > start);
            let end = end.map(|end| format!("-{end}")).unwrap_or_default();
            let removed = if finding.side == "old" {
                " (removed)"
            } else {
                ""
            };
            format!("{path}:{start}{end}{removed}")
        }
    }
}

/// Names the files the model was not shown. Empty when it saw all of them.
pub fn skipped_note(review: &AiReview, shown: usize) -> String {
    if review.skipped_total == 0 {
        return String::new();
    }
    let named = &review.skipped_files[..shown.min(review.skipped_files.len())];
    let rest = review.skipped_total.saturating_sub(named.len());
    let more = match rest {
        0 => String::new(),
        rest => format!(" and {}", plural(rest, "more file", "more files")),
    };
    format!("Not reviewed: {}{more}.", named.join(", "))
}

pub fn describe_target(ready: &AiReadiness) -> String {
    match (ready.loopback, ready.cloud, ready.model.as_str()) {
        (true, ..) | (_, false, "") => match ready.loopback {
            true => "the local model".into(),
            false => "the local model (local model, via Manvi)".into(),
        },
        (_, true, model) => format!("{model} (Claude API, via Manvi)"),
        (_, false, model) => format!("{model} (local model, via Manvi)"),
    }
}

/// The question before a diff leaves this machine.
pub fn cloud_question(ready: &AiReadiness) -> Question {
    let message = format!(
        "Send this diff to {}? It goes to the Claude API and uses your credits. It is checked for secrets first.",
        describe_target(ready)
    );
    Question {
        title: "Send this diff to Claude?".into(),
        message,
        confirm: "Send and review".into(),
        destructive: false,
    }
}

/// What a review of the diff on screen would read. A stash has none.
pub fn review_target(selection: &Selection) -> Option<(ReviewTarget, &'static str)> {
    let range = |base: &str, head: &str| ReviewTarget::Range {
        base: base.into(),
        head: head.into(),
    };
    Some(match selection {
        Selection::Nothing | Selection::Stash { .. } => return None,
        Selection::File { .. } => (ReviewTarget::WorkingTree, "uncommitted changes"),
        Selection::Commit { oid, .. } => {
            let commit_id = oid.clone();
            (ReviewTarget::Commit { commit_id }, "this commit")
        }
        Selection::Compare { base, target, .. } => (range(base, target), "this comparison"),
        Selection::Range { from, to, .. } => (range(from, to), "this range"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_is_only_as_exact_as_it_was_confirmed() {
        let finding = AiReviewFinding {
            file_path: "src/a.ts".into(),
            start_line: Some(12),
            end_line: Some(14),
            side: "new".into(),
            anchor: AiReviewAnchor::Line,
            ..AiReviewFinding::default()
        };
        assert_eq!(finding_place(&finding), "src/a.ts:12-14");
        let removed = AiReviewFinding {
            end_line: Some(12),
            side: "old".into(),
            ..finding.clone()
        };
        assert_eq!(finding_place(&removed), "src/a.ts:12 (removed)");
        let file = AiReviewFinding {
            anchor: AiReviewAnchor::File,
            start_line: None,
            ..finding.clone()
        };
        assert_eq!(finding_place(&file), "src/a.ts");
        let mut general = AiReviewFinding {
            anchor: AiReviewAnchor::General,
            ..finding
        };
        assert_eq!(
            finding_place(&general),
            "General (src/a.ts is not in this diff)"
        );
        general.file_path.clear();
        assert_eq!(finding_place(&general), "General");
    }

    #[test]
    fn files_that_were_not_reviewed_are_counted() {
        let mut review = AiReview::default();
        assert_eq!(skipped_note(&review, 4), "");
        review.skipped_files = ["a", "b", "c"].map(String::from).to_vec();
        review.skipped_total = 9;
        assert_eq!(
            skipped_note(&review, 2),
            "Not reviewed: a, b and 7 more files."
        );
        review.skipped_total = 3;
        assert_eq!(skipped_note(&review, 4), "Not reviewed: a, b, c.");
    }

    #[test]
    fn the_question_names_who_gets_the_diff() {
        let mut ready = AiReadiness {
            cloud: true,
            model: "claude-opus-5-5".into(),
            ..AiReadiness::default()
        };
        assert_eq!(
            describe_target(&ready),
            "claude-opus-5-5 (Claude API, via Manvi)"
        );
        ready.cloud = false;
        assert_eq!(
            describe_target(&ready),
            "claude-opus-5-5 (local model, via Manvi)"
        );
        ready.model.clear();
        assert_eq!(
            describe_target(&ready),
            "the local model (local model, via Manvi)"
        );
        ready.loopback = true;
        assert_eq!(describe_target(&ready), "the local model");
    }
}
