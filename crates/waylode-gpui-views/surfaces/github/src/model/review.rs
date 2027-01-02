// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reviews a model writes: what is asked first, and how the answer reads.

use waylode_gpui_views::kit::format::plural;
use waylode_gpui_views::kit::widgets::Tone;

use super::runs::Question;
use crate::wire::{
    AiReadiness, AiReview, AiReviewAnchor, AiReviewFinding, AiReviewSeverity, ManviReview,
    ManviReviewFinding, ManviReviewTarget,
};

pub fn describe_ai_target(readiness: &AiReadiness) -> String {
    let model = &readiness.model;
    match (readiness.via_manvi, readiness.cloud) {
        (false, _) => "the local model".into(),
        (true, true) => format!("{model} (Claude API, via Manvi)"),
        (true, false) if model.is_empty() => "the local model (local model, via Manvi)".into(),
        (true, false) => format!("{model} (local model, via Manvi)"),
    }
}

/// The model Manvi would use, or `None` while it has none to offer.
pub fn manvi_target(readiness: &AiReadiness) -> Option<ManviReviewTarget> {
    (readiness.ready && readiness.via_manvi && !readiness.model.is_empty()).then(|| {
        ManviReviewTarget {
            provider: if readiness.cloud {
                "anthropic_api"
            } else {
                "loopback"
            }
            .into(),
            model: readiness.model.clone(),
        }
    })
}

pub fn manvi_question(number: u64, readiness: &AiReadiness) -> Question {
    let after = if readiness.cloud {
        "Its changes, title and description go to the Claude API and use your credits. Waylode asks Manvi to stop at $0.50. The changes are checked for secrets first."
    } else {
        "It stays on this computer."
    };
    Question {
        title: format!("Send pull request #{number} to Manvi?"),
        message: format!(
            "Send pull request #{number} to {}? {after}",
            describe_ai_target(readiness)
        ),
        confirm: "Send and review".into(),
        destructive: false,
    }
}

/// Asked before a diff leaves the computer. A local model is not asked about.
pub fn cloud_question(readiness: &AiReadiness) -> Option<Question> {
    readiness.cloud.then(|| Question {
        title: "Send this diff to Claude?".into(),
        message: format!("Send this diff to {}? It goes to the Claude API and uses your credits. It is checked for secrets first.", describe_ai_target(readiness)),
        confirm: "Send and review".into(),
        destructive: false,
    })
}

/// Where a Manvi finding can be opened: only a line of the commit on screen.
pub fn manvi_place(finding: &ManviReviewFinding) -> Option<(&str, u64)> {
    let line = finding.line.filter(|_| finding.line_at_head)?;
    (!finding.path.is_empty()).then_some((&*finding.path, line))
}

pub fn recommendation(value: Option<&str>) -> (&'static str, Tone) {
    match value {
        Some("no_concerns_found") => ("No concerns found", Tone::Ok),
        Some("needs_review") => ("Needs review", Tone::Warn),
        Some("changes_required") => ("Changes needed", Tone::Danger),
        _ => ("No recommendation", Tone::Muted),
    }
}

pub fn coverage_note(review: &ManviReview) -> String {
    let files = plural(review.files_reviewed as usize, "file", "files");
    match review.spent_usd {
        Some(usd) => format!("Read {files}. Manvi reports ${usd:.2} spent."),
        None => format!("Read {files}. Manvi did not say what it cost."),
    }
}

pub fn severity_label(severity: AiReviewSeverity) -> (&'static str, Tone) {
    match severity {
        AiReviewSeverity::Critical => ("Critical", Tone::Danger),
        AiReviewSeverity::High => ("High", Tone::Danger),
        AiReviewSeverity::Medium => ("Medium", Tone::Warn),
        AiReviewSeverity::Low => ("Low", Tone::Neutral),
    }
}

/// A finding's place, named only as exactly as it was confirmed.
pub fn finding_place(finding: &AiReviewFinding) -> String {
    let path = &finding.file_path;
    if finding.anchor == AiReviewAnchor::General {
        return if path.is_empty() {
            "General".into()
        } else {
            format!("General ({path} is not in this diff)")
        };
    }
    let Some(start) = finding
        .start_line
        .filter(|_| finding.anchor == AiReviewAnchor::Line)
    else {
        return path.clone();
    };
    let end = finding
        .end_line
        .filter(|end| *end > start)
        .map(|end| format!("-{end}"))
        .unwrap_or_default();
    let old = if finding.side == "old" {
        " (removed)"
    } else {
        ""
    };
    format!("{path}:{start}{end}{old}")
}

pub fn skipped_note(review: &AiReview, shown: usize) -> String {
    if review.skipped_total == 0 {
        return String::new();
    }
    let named: Vec<&str> = review
        .skipped_files
        .iter()
        .take(shown)
        .map(String::as_str)
        .collect();
    let rest = (review.skipped_total as usize).saturating_sub(named.len());
    let more = if rest > 0 {
        format!(" and {}", plural(rest, "more file", "more files"))
    } else {
        String::new()
    };
    format!("Not reviewed: {}{more}.", named.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cloud() -> AiReadiness {
        AiReadiness {
            ready: true,
            cloud: true,
            via_manvi: true,
            model: "claude-opus-5-5".into(),
            reason: String::new(),
        }
    }

    #[test]
    fn a_cloud_review_names_the_model_and_the_cost() {
        let asked = manvi_question(7, &cloud());
        assert!(asked
            .message
            .contains("claude-opus-5-5 (Claude API, via Manvi)"));
        assert!(asked.message.contains("asks Manvi to stop at $0.50"));
        let asked = cloud_question(&cloud()).unwrap();
        assert!(asked.message.contains("uses your credits"));
        let local = AiReadiness {
            cloud: false,
            ..cloud()
        };
        assert!(cloud_question(&local).is_none());
        assert!(manvi_question(7, &local)
            .message
            .contains("stays on this computer"));
    }

    #[test]
    fn manvi_is_offered_only_with_a_model_of_its_own() {
        assert_eq!(manvi_target(&cloud()).unwrap().provider, "anthropic_api");
        let local = AiReadiness {
            cloud: false,
            ..cloud()
        };
        assert_eq!(manvi_target(&local).unwrap().provider, "loopback");
        for none in [
            AiReadiness {
                via_manvi: false,
                ..cloud()
            },
            AiReadiness {
                ready: false,
                ..cloud()
            },
            AiReadiness {
                model: String::new(),
                ..cloud()
            },
        ] {
            assert!(manvi_target(&none).is_none());
        }
    }

    #[test]
    fn an_unknown_recommendation_is_not_a_good_one() {
        assert_eq!(recommendation(Some("no_concerns_found")).1, Tone::Ok);
        for other in [None, Some("ship_it")] {
            assert_eq!(recommendation(other), ("No recommendation", Tone::Muted));
        }
    }

    #[test]
    fn a_finding_opens_only_a_line_of_this_commit() {
        let finding = ManviReviewFinding {
            path: "a.ts".into(),
            line: Some(3),
            line_at_head: true,
            ..Default::default()
        };
        assert_eq!(manvi_place(&finding), Some(("a.ts", 3)));
        for other in [
            ManviReviewFinding {
                line_at_head: false,
                ..finding.clone()
            },
            ManviReviewFinding {
                line: None,
                ..finding.clone()
            },
            ManviReviewFinding {
                path: String::new(),
                ..finding.clone()
            },
        ] {
            assert_eq!(manvi_place(&other), None);
        }
    }

    #[test]
    fn a_cost_is_said_only_when_known() {
        let review = |files_reviewed, spent_usd| ManviReview {
            files_reviewed,
            spent_usd,
            ..Default::default()
        };
        assert_eq!(
            coverage_note(&review(1, Some(0.12))),
            "Read 1 file. Manvi reports $0.12 spent."
        );
        assert_eq!(
            coverage_note(&review(2, None)),
            "Read 2 files. Manvi did not say what it cost."
        );
    }

    #[test]
    fn a_place_is_only_as_exact_as_it_was_confirmed() {
        let finding = AiReviewFinding {
            file_path: "src/a.ts".into(),
            start_line: Some(12),
            end_line: Some(14),
            side: "new".into(),
            anchor: AiReviewAnchor::Line,
            ..Default::default()
        };
        assert_eq!(finding_place(&finding), "src/a.ts:12-14");
        let old = AiReviewFinding {
            end_line: Some(12),
            side: "old".into(),
            ..finding.clone()
        };
        assert_eq!(finding_place(&old), "src/a.ts:12 (removed)");
        let file = AiReviewFinding {
            anchor: AiReviewAnchor::File,
            start_line: None,
            ..finding.clone()
        };
        assert_eq!(finding_place(&file), "src/a.ts");
        let general = AiReviewFinding {
            anchor: AiReviewAnchor::General,
            file_path: String::new(),
            ..finding
        };
        assert_eq!(finding_place(&general), "General");
    }

    #[test]
    fn files_that_were_not_reviewed_are_named_and_counted() {
        let review = |files: &[&str], skipped_total| AiReview {
            skipped_files: files.iter().map(|f| f.to_string()).collect(),
            skipped_total,
            ..Default::default()
        };
        assert_eq!(skipped_note(&review(&[], 0), 4), "");
        assert_eq!(
            skipped_note(&review(&["a", "b", "c"], 9), 2),
            "Not reviewed: a, b and 7 more files."
        );
    }
}
