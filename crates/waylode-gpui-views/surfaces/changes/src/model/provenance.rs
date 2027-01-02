// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What is known about how a commit was checked. Ported from
//! `src/lib/provenance/badge.ts`.

use waylode_gpui_views::kit::format::plural;
use waylode_gpui_views::kit::widgets::Tone;

use crate::wire::{ProvenanceFreshness, SessionEpisodeNote};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Badge {
    pub label: String,
    pub tone: Tone,
    pub detail: String,
}

const PASSED: &[&str] = &["passed", "pass", "ok", "green", "success"];
const FAILED: &[&str] = &["failed", "fail", "error", "red", "failure", "blocked"];

fn attribution(session: &SessionEpisodeNote) -> &str {
    match session.attribution.as_deref().map(str::trim) {
        None | Some("") => "recorded",
        Some(known) => known,
    }
}

pub fn attribution_label(session: &SessionEpisodeNote) -> &'static str {
    match attribution(session) {
        "recorded" => "recorded",
        "recorded_trailer" => "claimed in the commit message",
        "inferred" => "inferred",
        _ => "source not known",
    }
}

fn from_session(session: &SessionEpisodeNote) -> Badge {
    let id = &session.session_id;
    let (label, mut detail) = match attribution(session) {
        "inferred" => {
            let within = session.window_ms.map_or("shortly".into(), |ms| {
                format!("within {}s", (ms as f64 / 1000.0).round())
            });
            (
                "unverified · agent (inferred)",
                format!("inferred to be from agent session {id}: its git command ran {within} before this commit was made"),
            )
        }
        "recorded_trailer" => (
            "unverified · agent",
            format!("its commit message says it is from agent session {id}"),
        ),
        "recorded" => (
            "unverified · agent",
            format!("written in agent session {id}"),
        ),
        _ => (
            "unverified · agent",
            format!("tied to agent session {id} in a way this build does not recognize"),
        ),
    };
    if let Some(summary) = session.summary.as_deref().filter(|text| !text.is_empty()) {
        detail += &format!(" ({summary})");
    }
    Badge {
        label: label.into(),
        tone: Tone::Warn,
        detail: detail + ", with no verification recorded",
    }
}

/// A verdict is read as a pass only when it is one this build knows, and its
/// age is said whenever the base has moved or was not measured.
pub fn badge(of: &ProvenanceFreshness) -> Badge {
    let make = |label: &str, tone, detail: String| Badge {
        label: label.into(),
        tone,
        detail,
    };
    if !of.notes_readable {
        let detail = if of.unmeasured_reason.is_empty() {
            "this commit's provenance notes couldn't be read, so nothing is known about it"
        } else {
            &of.unmeasured_reason
        };
        return make("unknown", Tone::Muted, detail.into());
    }
    if let Some(check) = &of.verification {
        let by = match check.checked_by.trim() {
            "" => String::new(),
            by => format!(" by {by}"),
        };
        let gained = |commits| plural(commits as usize, "commit", "commits");
        let verdict = check.verdict.trim().to_lowercase();
        if FAILED.contains(&&*verdict) {
            let detail = format!("verification recorded{by} as {}", check.verdict);
            return make("failed", Tone::Danger, detail);
        }
        if verdict == "passed-affected" {
            let since = of.distance.filter(|commits| *commits > 0);
            let since = since.map_or(String::new(), |commits| {
                format!(", and the base has gained {} since", gained(commits))
            });
            let detail =
                format!("affected tests passed{by}; the rest of the suite was not run{since}");
            return make("verified · affected tests only", Tone::Warn, detail);
        }
        if !PASSED.contains(&&*verdict) {
            let detail = format!(
                "this build does not recognize the verdict {:?}, so it is not read as a pass",
                check.verdict
            );
            return make("unrecognised", Tone::Warn, detail);
        }
        return match of.distance {
            None => {
                let why = match &*of.unmeasured_reason {
                    "" => "no reason was given",
                    why => why,
                };
                let detail = format!("verified{by}, but how far the base has moved since couldn't be measured: {why}");
                make("verified · age unknown", Tone::Warn, detail)
            }
            Some(0) => {
                let detail = format!("verified{by}, and the base has not moved since");
                make("verified", Tone::Ok, detail)
            }
            Some(commits) => {
                let sure = of.confidence.map_or(String::new(), |share| {
                    format!(" — confidence {}%", (share * 100.0).round())
                });
                let detail = format!(
                    "verified{by}, but the base has gained {} since{sure}",
                    gained(commits)
                );
                make(&format!("verified · {commits} behind"), Tone::Warn, detail)
            }
        };
    }
    if let Some(session) = &of.session {
        return from_session(session);
    }
    let note = if of.session_ambiguous {
        "; more than one agent session ran git here at that time, so none is named".into()
    } else {
        match &*of.session_basis {
            "" => String::new(),
            "no_ingested_session_command" => "; no ingested agent session's git command matches it (sessions Waylode does not ingest are not seen)".into(),
            basis => format!(
                "; which session made it couldn't be determined ({})",
                basis.replace('_', " ")
            ),
        }
    };
    let detail = format!("no verification has been recorded for this commit{note}");
    make("unverified", Tone::Muted, detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::VerificationNote;

    fn checked(verdict: &str, distance: Option<u32>) -> ProvenanceFreshness {
        ProvenanceFreshness {
            notes_readable: true,
            distance,
            verification: Some(VerificationNote {
                verdict: verdict.into(),
                checked_by: "ci".into(),
                ..VerificationNote::default()
            }),
            ..ProvenanceFreshness::default()
        }
    }

    #[test]
    fn only_a_known_pass_on_a_measured_base_is_good() {
        let tone = |verdict, distance| badge(&checked(verdict, distance)).tone;
        assert_eq!(tone("Passed ", Some(0)), Tone::Ok);
        assert_eq!(tone("passed", Some(3)), Tone::Warn);
        assert_eq!(tone("passed", None), Tone::Warn);
        assert_eq!(tone("passed-affected", Some(0)), Tone::Warn);
        assert_eq!(tone("maybe", Some(0)), Tone::Warn);
        assert_eq!(tone("blocked", Some(0)), Tone::Danger);
        assert_eq!(badge(&ProvenanceFreshness::default()).label, "unknown");
        let stale = badge(&ProvenanceFreshness {
            confidence: Some(0.874),
            ..checked("ok", Some(1))
        });
        assert_eq!(stale.label, "verified · 1 behind");
        assert!(
            stale
                .detail
                .ends_with("gained 1 commit since — confidence 87%"),
            "{}",
            stale.detail
        );
    }

    #[test]
    fn a_guessed_session_is_called_a_guess() {
        let from = |how: Option<&str>| {
            badge(&ProvenanceFreshness {
                notes_readable: true,
                session: Some(SessionEpisodeNote {
                    session_id: "s1".into(),
                    attribution: how.map(Into::into),
                    window_ms: Some(4_600),
                    ..SessionEpisodeNote::default()
                }),
                ..ProvenanceFreshness::default()
            })
        };
        assert!(from(None).detail.starts_with("written in agent session s1"));
        assert!(from(Some("inferred")).detail.contains("within 5s"));
        assert!(from(Some("inferred")).label.ends_with("(inferred)"));
        assert!(from(Some("new")).detail.contains("does not recognize"));
    }
}
