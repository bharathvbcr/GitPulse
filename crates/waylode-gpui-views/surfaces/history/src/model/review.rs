// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! AI reviews and explanations of a commit. Ported from
//! `src/lib/diff/aiReview.ts` and `describeAiTarget`.

use crate::wire::{AiReview, AiReviewAnchor, AiReviewFinding, AiReviewSeverity};
use waylode_gpui_views::kit::{format::plural, widgets::Tone};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AiTarget {
    Cloud,
    #[default]
    Local,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AiRoute {
    Manvi,
    /// The app's own client, to a model on this machine.
    #[default]
    Loopback,
}

/// Whether AI can be asked, and where the question would go. The host owns the
/// checks behind it and hands it over.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiReadiness {
    pub ready: bool,
    pub target: AiTarget,
    pub via: AiRoute,
    pub model: String,
    /// Why not, when it is not ready.
    pub reason: String,
}

/// The server and model the person chose for the app's own client.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiChoice {
    pub base_url: Option<String>,
    pub model: Option<String>,
}

impl AiReadiness {
    pub fn describe(&self) -> String {
        match (self.via, self.target) {
            (AiRoute::Loopback, _) => "the local model".into(),
            (_, AiTarget::Cloud) => format!("{} (Claude API, via Manvi)", self.model),
            _ if self.model.is_empty() => "the local model (local model, via Manvi)".into(),
            _ => format!("{} (local model, via Manvi)", self.model),
        }
    }

    /// Asked before every review that leaves this machine.
    pub fn cloud_question(&self) -> String {
        format!("Send this diff to {}? It goes to the Claude API and uses your credits. It is checked for secrets first.", self.describe())
    }
}

pub fn severity(severity: AiReviewSeverity) -> (&'static str, Tone) {
    match severity {
        AiReviewSeverity::Critical => ("Critical", Tone::Danger),
        AiReviewSeverity::High => ("High", Tone::Danger),
        AiReviewSeverity::Medium => ("Medium", Tone::Warn),
        AiReviewSeverity::Low => ("Low", Tone::Neutral),
    }
}

/// Where a finding is, no more exactly than it was confirmed.
pub fn place(finding: &AiReviewFinding) -> String {
    let path = &finding.file_path;
    match (finding.anchor, finding.start_line) {
        (AiReviewAnchor::General, _) if path.is_empty() => "General".into(),
        (AiReviewAnchor::General, _) => format!("General ({path} is not in this diff)"),
        (AiReviewAnchor::Line, Some(start)) => {
            let end = finding
                .end_line
                .filter(|end| *end > start)
                .map_or_else(String::new, |end| format!("-{end}"));
            let side = if finding.side == "old" {
                " (removed)"
            } else {
                ""
            };
            format!("{path}:{start}{end}{side}")
        }
        _ => path.clone(),
    }
}

/// The files that were not reviewed, or nothing when all were.
pub fn skipped(review: &AiReview, shown: usize) -> Option<String> {
    if review.skipped_total == 0 {
        return None;
    }
    let named = &review.skipped_files[..review.skipped_files.len().min(shown)];
    let rest = review.skipped_total.saturating_sub(named.len());
    let more = if rest > 0 {
        format!(" and {}", plural(rest, "more file", "more files"))
    } else {
        String::new()
    };
    Some(format!("Not reviewed: {}{more}.", named.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding() -> AiReviewFinding {
        AiReviewFinding {
            id: "finding-0".into(),
            file_path: "src/a.ts".into(),
            start_line: Some(12),
            end_line: Some(14),
            side: "new".into(),
            severity: AiReviewSeverity::High,
            category: "bug".into(),
            title: "t".into(),
            body: String::new(),
            suggestion: None,
            anchor: AiReviewAnchor::Line,
        }
    }

    #[test]
    fn names_a_place_only_as_exactly_as_it_was_confirmed() {
        assert_eq!(place(&finding()), "src/a.ts:12-14");
        let old = AiReviewFinding {
            end_line: Some(12),
            side: "old".into(),
            ..finding()
        };
        assert_eq!(place(&old), "src/a.ts:12 (removed)");
        let file = AiReviewFinding {
            anchor: AiReviewAnchor::File,
            start_line: None,
            ..finding()
        };
        assert_eq!(place(&file), "src/a.ts");
        let general = AiReviewFinding {
            anchor: AiReviewAnchor::General,
            file_path: String::new(),
            ..finding()
        };
        assert_eq!(place(&general), "General");
    }

    #[test]
    fn says_what_was_not_reviewed() {
        assert_eq!(skipped(&AiReview::default(), 4), None);
        let review = AiReview {
            skipped_files: vec!["a".into(), "b".into(), "c".into()],
            skipped_total: 9,
            ..Default::default()
        };
        assert_eq!(
            skipped(&review, 2).as_deref(),
            Some("Not reviewed: a, b and 7 more files.")
        );
    }

    #[test]
    fn says_where_a_question_goes() {
        let cloud = AiReadiness {
            ready: true,
            target: AiTarget::Cloud,
            via: AiRoute::Manvi,
            model: "claude-opus-5-5".into(),
            reason: String::new(),
        };
        let question = cloud.cloud_question();
        assert!(question.contains("claude-opus-5-5 (Claude API, via Manvi)"));
        assert!(question.contains("uses your credits"));
        assert_eq!(AiReadiness::default().describe(), "the local model");
        let local = AiReadiness {
            target: AiTarget::Local,
            ..cloud
        };
        assert_eq!(local.describe(), "claude-opus-5-5 (local model, via Manvi)");
    }
}
