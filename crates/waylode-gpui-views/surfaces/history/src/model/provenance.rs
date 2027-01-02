// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whether a commit was verified, and who wrote it. Ported from
//! `src/lib/provenance/badge.ts`. Only a recorded pass with a measured age is a pass.

use waylode_gpui_views::kit::{format::plural, widgets::Tone};

use crate::wire::{ProvenanceFreshness, SessionEpisodeNote};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Unknown,
    Failed,
    Narrowed,
    Unrecognised,
    Unmeasured,
    Fresh,
    Stale,
    Agent,
    Unverified,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Badge {
    pub kind: Kind,
    pub tone: Tone,
    pub label: String,
    pub detail: String,
}

impl Badge {
    /// An unverified commit is the ordinary case and carries no chip.
    pub fn is_noteworthy(&self) -> bool {
        self.kind != Kind::Unverified
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attribution {
    Recorded,
    Trailer,
    Inferred,
    Unrecognised,
}

impl Attribution {
    pub fn of(raw: Option<&str>) -> Self {
        match raw.map_or("", str::trim) {
            "" | "recorded" => Self::Recorded,
            "recorded_trailer" => Self::Trailer,
            "inferred" => Self::Inferred,
            _ => Self::Unrecognised,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Recorded => "recorded",
            Self::Trailer => "claimed in the commit message",
            Self::Inferred => "inferred",
            Self::Unrecognised => "source not known",
        }
    }
}

const PASS: [&str; 5] = ["passed", "pass", "ok", "green", "success"];
const FAIL: [&str; 6] = ["failed", "fail", "error", "red", "failure", "blocked"];
const NARROWED: &str = "passed-affected";

fn commits(count: u32) -> String {
    plural(count as usize, "commit", "commits")
}

fn window(session: &SessionEpisodeNote) -> String {
    session.window_ms.map_or("shortly".into(), |ms| {
        format!("within {}s", (ms as f64 / 1_000.0).round())
    })
}

fn session_note(f: &ProvenanceFreshness) -> String {
    if f.session_ambiguous {
        return "; more than one agent session ran git here at that time, so none is named".into();
    }
    match f.session_basis.as_str() {
        "" => String::new(),
        "no_ingested_session_command" => "; no ingested agent session's git command matches it (sessions Waylode does not ingest are not seen)".into(),
        other => format!("; which session made it couldn't be determined ({})", other.replace('_', " ")),
    }
}

pub fn badge(f: &ProvenanceFreshness) -> Badge {
    let make = |kind, tone, label: &str, detail: String| Badge {
        kind,
        tone,
        label: label.into(),
        detail,
    };
    if !f.notes_readable {
        let why = if f.unmeasured_reason.is_empty() {
            "this commit's provenance notes couldn't be read, so nothing is known about it"
        } else {
            &f.unmeasured_reason
        };
        return make(Kind::Unknown, Tone::Muted, "unknown", why.into());
    }
    if let Some(note) = &f.verification {
        let verdict = note.verdict.trim().to_lowercase();
        let by = match note.checked_by.trim() {
            "" => String::new(),
            by => format!(" by {by}"),
        };
        if FAIL.contains(&verdict.as_str()) {
            return make(
                Kind::Failed,
                Tone::Danger,
                "failed",
                format!("verification recorded{by} as {}", note.verdict),
            );
        }
        if verdict == NARROWED {
            let since = match f.distance {
                None | Some(0) => String::new(),
                Some(n) => format!(", and the base has gained {} since", commits(n)),
            };
            return make(
                Kind::Narrowed,
                Tone::Warn,
                "verified · affected tests only",
                format!("affected tests passed{by}; the rest of the suite was not run{since}"),
            );
        }
        if !PASS.contains(&verdict.as_str()) {
            return make(
                Kind::Unrecognised,
                Tone::Warn,
                "unrecognised",
                format!(
                    "this build does not recognize the verdict {:?}, so it is not read as a pass",
                    note.verdict
                ),
            );
        }
        return match f.distance {
            None => {
                let why = if f.unmeasured_reason.is_empty() {
                    "no reason was given"
                } else {
                    &f.unmeasured_reason
                };
                make(
                    Kind::Unmeasured,
                    Tone::Warn,
                    "verified · age unknown",
                    format!("verified{by}, but how far the base has moved since couldn't be measured: {why}"),
                )
            }
            Some(0) => make(
                Kind::Fresh,
                Tone::Ok,
                "verified",
                format!("verified{by}, and the base has not moved since"),
            ),
            Some(n) => {
                let sure = f.confidence.map_or_else(String::new, |share| {
                    format!(" — confidence {}%", (share * 100.0).round())
                });
                make(
                    Kind::Stale,
                    Tone::Warn,
                    &format!("verified · {n} behind"),
                    format!(
                        "verified{by}, but the base has gained {} since{sure}",
                        commits(n)
                    ),
                )
            }
        };
    }
    if let Some(session) = &f.session {
        let id = &session.session_id;
        let how = Attribution::of(session.attribution.as_deref());
        let said = match how {
            Attribution::Inferred => format!("inferred to be from agent session {id}: its git command ran {} before this commit was made", window(session)),
            Attribution::Trailer => format!("its commit message says it is from agent session {id}"),
            Attribution::Unrecognised => format!("tied to agent session {id} in a way this build does not recognize"),
            Attribution::Recorded => format!("written in agent session {id}"),
        };
        let label = if how == Attribution::Inferred {
            "unverified · agent (inferred)"
        } else {
            "unverified · agent"
        };
        return make(
            Kind::Agent,
            Tone::Warn,
            label,
            format!("{said}{}, with no verification recorded", tail(session)),
        );
    }
    make(
        Kind::Unverified,
        Tone::Muted,
        "unverified",
        format!(
            "no verification has been recorded for this commit{}",
            session_note(f)
        ),
    )
}

fn tail(session: &SessionEpisodeNote) -> String {
    match session.summary.as_deref().map_or("", str::trim) {
        "" => String::new(),
        summary => format!(" ({summary})"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionBadge {
    pub label: String,
    pub detail: String,
    pub attribution: Attribution,
    pub actor: String,
    pub session: String,
}

/// Who wrote a commit, said apart from whether it was verified.
pub fn session_badge(f: &ProvenanceFreshness) -> Option<SessionBadge> {
    let session = f.session.as_ref().filter(|_| f.notes_readable)?;
    let or = |text: &str, other: &str| match text.trim() {
        "" => other.to_string(),
        text => text.to_string(),
    };
    let actor = or(&session.actor_kind, "agent");
    let id = or(&session.session_id, "unknown");
    let attribution = Attribution::of(session.attribution.as_deref());
    let mut label = if actor.eq_ignore_ascii_case("agent") {
        "agent".to_string()
    } else {
        format!("agent · {actor}")
    };
    if attribution == Attribution::Inferred {
        label.push_str(" (inferred)");
    }
    let tail = tail(session);
    let detail = match attribution {
        Attribution::Inferred => format!("inferred from agent session {id} ({actor}): its git command ran {} before this commit was made{tail}", window(session)),
        Attribution::Trailer => format!("the commit message says it is from agent session {id} ({actor}); anyone can write that{tail}"),
        Attribution::Unrecognised => format!("tied to agent session {id} ({actor}) in a way this build does not recognize{tail}"),
        Attribution::Recorded => format!("written in agent session {id} ({actor}){tail}"),
    };
    Some(SessionBadge {
        label,
        detail,
        attribution,
        actor,
        session: id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::VerificationNote;

    fn fresh() -> ProvenanceFreshness {
        ProvenanceFreshness {
            distance: Some(0),
            confidence: Some(1.0),
            is_fresh: true,
            notes_readable: true,
            session_basis: "no_ingested_session_command".into(),
            ..Default::default()
        }
    }
    fn judged(verdict: &str, distance: Option<u32>) -> ProvenanceFreshness {
        ProvenanceFreshness {
            verification: Some(VerificationNote {
                verdict: verdict.into(),
                checked_by: "ci.local".into(),
                ..Default::default()
            }),
            distance,
            ..fresh()
        }
    }
    fn by(attribution: Option<&str>) -> ProvenanceFreshness {
        ProvenanceFreshness {
            session: Some(SessionEpisodeNote {
                session_id: "S1".into(),
                actor_kind: "agent".into(),
                summary: Some("wrote the batch path".into()),
                attribution: attribution.map(Into::into),
                window_ms: Some(120_000),
                ..Default::default()
            }),
            ..fresh()
        }
    }

    #[test]
    fn a_commit_without_a_verification_is_never_verified() {
        let badge = badge(&fresh());
        assert_eq!((badge.kind, badge.tone), (Kind::Unverified, Tone::Muted));
        assert!(!badge.is_noteworthy());
    }

    #[test]
    fn notes_not_read_are_not_notes_not_there() {
        let unreadable = ProvenanceFreshness {
            notes_readable: false,
            unmeasured_reason: "git notes list failed: bad object".into(),
            ..judged("passed", Some(0))
        };
        let said = badge(&unreadable);
        assert_eq!(said.kind, Kind::Unknown);
        assert!(said.detail.contains("bad object"));
        assert_eq!(
            session_badge(&ProvenanceFreshness {
                notes_readable: false,
                ..by(None)
            }),
            None
        );
    }

    #[test]
    fn reads_every_pass_and_fail_word_in_any_case() {
        for word in PASS {
            assert_eq!(
                badge(&judged(&word.to_uppercase(), Some(0))).kind,
                Kind::Fresh
            );
        }
        for word in FAIL {
            for distance in [Some(0), Some(900), None] {
                let said = badge(&judged(&format!(" {word} "), distance));
                assert_eq!((said.kind, said.tone), (Kind::Failed, Tone::Danger));
            }
        }
    }

    #[test]
    fn a_narrowed_or_strange_verdict_is_not_a_pass() {
        for distance in [Some(0), None, Some(1), Some(10_000)] {
            let said = badge(&judged("  Passed-Affected\n", distance));
            assert_eq!((said.kind, said.tone), (Kind::Narrowed, Tone::Warn));
            assert!(said.detail.contains("rest of the suite was not run"));
        }
        assert!(badge(&judged("passed-affected", Some(2)))
            .detail
            .contains("2 commits"));
        for word in [
            "passed_affected",
            "passed affected",
            "passed-affected2",
            "passed-",
            "",
            "needs-attention",
        ] {
            assert_eq!(badge(&judged(word, Some(0))).kind, Kind::Unrecognised);
        }
    }

    #[test]
    fn an_age_not_measured_is_not_fresh() {
        let said = badge(&ProvenanceFreshness {
            unmeasured_reason: "git rev-list a..main failed".into(),
            ..judged("passed", None)
        });
        assert_eq!((said.kind, said.tone), (Kind::Unmeasured, Tone::Warn));
        assert!(said.detail.contains("git rev-list"));
    }

    #[test]
    fn says_how_far_behind_and_how_sure() {
        let said = badge(&ProvenanceFreshness {
            confidence: Some(0.769),
            ..judged("passed", Some(3))
        });
        assert_eq!(said.label, "verified · 3 behind");
        for part in ["3 commits", "77%", "ci.local"] {
            assert!(said.detail.contains(part));
        }
        assert!(badge(&judged("passed", Some(1)))
            .detail
            .contains("1 commit since"));
    }

    #[test]
    fn an_agent_is_named_by_how_it_is_known() {
        let recorded = badge(&by(None));
        assert_eq!(
            (recorded.kind, recorded.label.as_str()),
            (Kind::Agent, "unverified · agent")
        );
        assert!(recorded.detail.contains("S1") && recorded.detail.contains("wrote the batch path"));
        let inferred = badge(&by(Some("inferred")));
        assert_eq!(inferred.label, "unverified · agent (inferred)");
        assert!(inferred.detail.contains("within 120s"));
        let claimed = badge(&by(Some("recorded_trailer")));
        assert!(claimed
            .detail
            .contains("its commit message says it is from agent session S1"));
        assert_eq!(Attribution::of(Some("new")).label(), "source not known");
    }

    #[test]
    fn says_why_no_session_is_named() {
        let about = |basis: &str, ambiguous| {
            badge(&ProvenanceFreshness {
                session_basis: basis.into(),
                session_ambiguous: ambiguous,
                ..fresh()
            })
            .detail
        };
        assert!(about("ambiguous_sessions", true).contains("more than one agent session"));
        assert!(about("no_ingested_session_command", false).contains("Waylode does not ingest"));
        assert!(about("scan_capped", false).contains("couldn't be determined (scan capped)"));
        assert_eq!(
            about("", false),
            "no verification has been recorded for this commit"
        );
    }

    #[test]
    fn the_session_is_said_beside_the_verification() {
        let mut f = judged("passed", Some(0));
        f.session = by(Some("recorded_trailer")).session;
        f.session.as_mut().unwrap().actor_kind = "claude-code".into();
        assert_eq!(badge(&f).kind, Kind::Fresh);
        let said = session_badge(&f).unwrap();
        assert_eq!(said.label, "agent · claude-code");
        assert!(said.detail.contains("anyone can write that"));
        assert_eq!(session_badge(&fresh()), None);
        assert_eq!(
            session_badge(&by(Some("inferred"))).unwrap().label,
            "agent (inferred)"
        );
    }
}
