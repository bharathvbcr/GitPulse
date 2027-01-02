// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What one commit's provenance says in a few words. Ported from
//! `provenance/badge.ts`.

use waylode_gpui_views::kit::format::plural;

use crate::wire::{ProvenanceFreshness, VerificationNote};

/// In the order they are tested: each is only reached when none before it
/// applies. `Unknown` is first, because every other one is a statement about
/// the commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeTone {
    Good,
    Warn,
    Bad,
    Muted,
}

impl Kind {
    pub fn tone(self) -> BadgeTone {
        match self {
            Self::Fresh => BadgeTone::Good,
            Self::Failed => BadgeTone::Bad,
            Self::Unknown | Self::Unverified => BadgeTone::Muted,
            _ => BadgeTone::Warn,
        }
    }

    /// Nearly every commit of most repositories carries nothing, and a badge on
    /// each of them would hide the others.
    pub fn is_noteworthy(self) -> bool {
        self != Self::Unverified
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Badge {
    pub kind: Kind,
    pub label: String,
    pub detail: String,
}

/// How a session was tied to the commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attribution {
    Recorded,
    /// The commit message says so, which anyone can write.
    Trailer,
    Inferred,
    /// A word this build does not know is not promoted to a record.
    Unrecognised,
}

impl Attribution {
    /// Notes from before the field existed carry none: those are records.
    pub fn read(raw: Option<&str>) -> Self {
        match raw.unwrap_or("").trim() {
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

/// Words that mean a pass. Anything else is not one: a writer that invents a
/// new word must not get a green badge for it.
pub const PASS: [&str; 5] = ["passed", "pass", "ok", "green", "success"];
/// Only the tests the change reaches were run.
pub const NARROWED: [&str; 1] = ["passed-affected"];
pub const FAIL: [&str; 6] = ["failed", "fail", "error", "red", "failure", "blocked"];

/// `None` when nobody measured it.
pub fn confidence_percent(f: &ProvenanceFreshness) -> Option<i64> {
    f.confidence
        .map(|part| (f64::from(part) * 100.).round() as i64)
}

fn commits(count: u32) -> String {
    plural(count as usize, "commit", "commits")
}

fn verified_by(note: &VerificationNote) -> String {
    let by = note.checked_by.trim();
    if by.is_empty() {
        String::new()
    } else {
        format!(" by {by}")
    }
}

/// Why no session is named, as the end of a sentence.
fn session_note(f: &ProvenanceFreshness) -> String {
    if f.session_ambiguous {
        return "; more than one agent session ran git here at that time, so none is named".into();
    }
    match f.session_basis.as_str() {
        "" => String::new(),
        "no_ingested_session_command" => {
            "; no ingested agent session's git command matches it (sessions Waylode does not ingest are not seen)".into()
        }
        basis => format!(
            "; which session made it couldn't be determined ({})",
            basis.replace('_', " ")
        ),
    }
}

fn badge(kind: Kind, label: impl Into<String>, detail: impl Into<String>) -> Badge {
    Badge {
        kind,
        label: label.into(),
        detail: detail.into(),
    }
}

fn or<'a>(text: &'a str, other: &'a str) -> &'a str {
    if text.is_empty() {
        other
    } else {
        text
    }
}

pub fn freshness_badge(f: &ProvenanceFreshness) -> Badge {
    if !f.notes_readable {
        let why = "this commit's provenance notes couldn't be read, so nothing is known about it";
        return badge(Kind::Unknown, "unknown", or(&f.unmeasured_reason, why));
    }
    match &f.verification {
        Some(note) => verified_badge(f, note),
        None => unverified_badge(f),
    }
}

fn verified_badge(f: &ProvenanceFreshness, note: &VerificationNote) -> Badge {
    let verdict = note.verdict.trim().to_lowercase();
    let verdict = verdict.as_str();
    let by = verified_by(note);
    // How old a failure is does not make it less of one.
    if FAIL.contains(&verdict) {
        let detail = format!("verification recorded{by} as {}", note.verdict);
        return badge(Kind::Failed, "failed", detail);
    }
    if NARROWED.contains(&verdict) {
        let moved = f.distance.filter(|distance| *distance > 0);
        let moved = moved.map(|n| format!(", and the base has gained {} since", commits(n)));
        let detail = format!(
            "affected tests passed{by}; the rest of the suite was not run{}",
            moved.unwrap_or_default()
        );
        return badge(
            Kind::Narrowed,
            "verified \u{b7} affected tests only",
            detail,
        );
    }
    if !PASS.contains(&verdict) {
        let detail = format!(
            "this build does not recognize the verdict {:?}, so it is not read as a pass",
            note.verdict
        );
        return badge(Kind::Unrecognised, "unrecognised", detail);
    }
    match f.distance {
        None => {
            let why = or(&f.unmeasured_reason, "no reason was given");
            let detail = format!(
                "verified{by}, but how far the base has moved since couldn't be measured: {why}"
            );
            badge(Kind::Unmeasured, "verified \u{b7} age unknown", detail)
        }
        Some(0) => {
            let detail = format!("verified{by}, and the base has not moved since");
            badge(Kind::Fresh, "verified", detail)
        }
        Some(distance) => {
            let sure = confidence_percent(f).map(|part| format!(" \u{2014} confidence {part}%"));
            let detail = format!(
                "verified{by}, but the base has gained {} since{}",
                commits(distance),
                sure.unwrap_or_default()
            );
            badge(
                Kind::Stale,
                format!("verified \u{b7} {distance} behind"),
                detail,
            )
        }
    }
}

fn within(window_ms: Option<u64>) -> String {
    match window_ms {
        None => "shortly".into(),
        Some(ms) => format!("within {}s", (ms + 500) / 1000),
    }
}

fn unverified_badge(f: &ProvenanceFreshness) -> Badge {
    let Some(session) = &f.session else {
        let detail = format!(
            "no verification has been recorded for this commit{}",
            session_note(f)
        );
        return badge(Kind::Unverified, "unverified", detail);
    };
    let id = &session.session_id;
    let how = Attribution::read(session.attribution.as_deref());
    let tie = match how {
        Attribution::Inferred => format!(
            "inferred to be from agent session {id}: its git command ran {} before this commit was made",
            within(session.window_ms)
        ),
        Attribution::Trailer => format!("its commit message says it is from agent session {id}"),
        Attribution::Unrecognised => {
            format!("tied to agent session {id} in a way this build does not recognize")
        }
        Attribution::Recorded => format!("written in agent session {id}"),
    };
    let summary = session.summary.as_deref().filter(|text| !text.is_empty());
    let summary = summary.map(|text| format!(" ({text})")).unwrap_or_default();
    let inferred = if how == Attribution::Inferred {
        " (inferred)"
    } else {
        ""
    };
    badge(
        Kind::Agent,
        format!("unverified \u{b7} agent{inferred}"),
        format!("{tie}{summary}, with no verification recorded"),
    )
}

/// Who wrote the commit, apart from whether anybody checked it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionBadge {
    pub label: String,
    pub detail: String,
    pub attribution: Attribution,
    pub actor_kind: String,
    pub session_id: String,
}

pub fn session_badge(f: &ProvenanceFreshness) -> Option<SessionBadge> {
    let session = f.session.as_ref().filter(|_| f.notes_readable)?;
    let actor = or(session.actor_kind.trim(), "agent").to_string();
    let id = or(session.session_id.trim(), "unknown").to_string();
    let attribution = Attribution::read(session.attribution.as_deref());
    let mut label = if actor.eq_ignore_ascii_case("agent") {
        "agent".to_string()
    } else {
        format!("agent \u{b7} {actor}")
    };
    if attribution == Attribution::Inferred {
        label += " (inferred)";
    }
    let detail = match attribution {
        Attribution::Inferred => format!(
            "inferred from agent session {id} ({actor}): its git command ran {} before this commit was made",
            within(session.window_ms)
        ),
        Attribution::Trailer => format!(
            "the commit message says it is from agent session {id} ({actor}); anyone can write that"
        ),
        Attribution::Unrecognised => {
            format!("tied to agent session {id} ({actor}) in a way this build does not recognize")
        }
        Attribution::Recorded => format!("written in agent session {id} ({actor})"),
    };
    let summary = session.summary.as_deref().unwrap_or("").trim();
    let summary = if summary.is_empty() {
        String::new()
    } else {
        format!(" ({summary})")
    };
    let detail = format!("{detail}{summary}");
    Some(SessionBadge {
        label,
        detail,
        attribution,
        actor_kind: actor,
        session_id: id,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::wire::SessionEpisodeNote;

    fn note(verdict: &str) -> Option<VerificationNote> {
        Some(VerificationNote {
            verdict: verdict.into(),
            checked_by: "ci.local".into(),
            ..Default::default()
        })
    }

    fn session() -> SessionEpisodeNote {
        SessionEpisodeNote {
            session_id: "S1".into(),
            actor_kind: "agent".into(),
            summary: Some("wrote the batch path".into()),
            ..Default::default()
        }
    }

    pub fn fresh() -> ProvenanceFreshness {
        ProvenanceFreshness {
            distance: Some(0),
            confidence: Some(1.),
            is_fresh: true,
            notes_readable: true,
            session_basis: "no_ingested_session_command".into(),
            ..Default::default()
        }
    }

    pub fn checked(verdict: &str, distance: Option<u32>) -> ProvenanceFreshness {
        ProvenanceFreshness {
            verification: note(verdict),
            distance,
            ..fresh()
        }
    }

    fn by(session: SessionEpisodeNote) -> ProvenanceFreshness {
        ProvenanceFreshness {
            session: Some(session),
            ..fresh()
        }
    }

    fn tied(how: &str) -> SessionEpisodeNote {
        SessionEpisodeNote {
            attribution: Some(how.into()),
            ..session()
        }
    }

    fn kind(f: &ProvenanceFreshness) -> Kind {
        freshness_badge(f).kind
    }

    #[test]
    fn a_commit_nobody_checked_is_never_verified() {
        let b = freshness_badge(&fresh());
        assert_eq!((b.kind, b.label.as_str()), (Kind::Unverified, "unverified"));
        assert_eq!(b.kind.tone(), BadgeTone::Muted);
        assert!(!b.kind.is_noteworthy());
    }

    #[test]
    fn notes_that_cannot_be_read_are_not_missing_notes() {
        let broken = ProvenanceFreshness {
            notes_readable: false,
            unmeasured_reason: "git notes list failed: bad object".into(),
            ..checked("passed", Some(0))
        };
        let b = freshness_badge(&broken);
        assert!(b.kind == Kind::Unknown && b.detail.contains("bad object"));
        assert!(b.kind.is_noteworthy());
    }

    #[test]
    fn an_unknown_word_is_no_pass() {
        let b = freshness_badge(&checked("needs-attention", Some(0)));
        assert!(b.kind == Kind::Unrecognised && b.detail.contains("needs-attention"));
        assert_eq!(b.kind.tone(), BadgeTone::Warn);
        for word in [
            "",
            "passed_affected",
            "passed affected",
            "affected-passed",
            "passed-affected2",
            "passed-",
        ] {
            assert_eq!(kind(&checked(word, Some(0))), Kind::Unrecognised, "{word}");
        }
    }

    #[test]
    fn every_known_word_is_read_in_any_case() {
        for word in PASS {
            assert_eq!(kind(&checked(&word.to_uppercase(), Some(0))), Kind::Fresh);
            assert!(!FAIL.contains(&word) && !NARROWED.contains(&word));
        }
        for word in FAIL {
            for distance in [Some(0), Some(900), None] {
                let b = freshness_badge(&checked(&format!(" {word} "), distance));
                assert_eq!((b.kind, b.kind.tone()), (Kind::Failed, BadgeTone::Bad));
            }
        }
    }

    #[test]
    fn a_narrowed_pass_is_a_warning_of_its_own() {
        for word in ["passed-affected", " PASSED-AFFECTED\n"] {
            for distance in [Some(0), None, Some(1), Some(10_000)] {
                let b = freshness_badge(&checked(word, distance));
                assert_eq!((b.kind, b.kind.tone()), (Kind::Narrowed, BadgeTone::Warn));
                assert!(b.label.contains("affected tests only"));
                assert!(b.detail.contains("rest of the suite was not run"));
            }
        }
        let b = freshness_badge(&checked("passed-affected", Some(2)));
        assert!(b.detail.contains("2 commits"));
    }

    #[test]
    fn an_age_nobody_measured_is_not_fresh() {
        let f = ProvenanceFreshness {
            unmeasured_reason: "git rev-list a..main failed".into(),
            ..checked("passed", None)
        };
        let b = freshness_badge(&f);
        assert!(b.kind == Kind::Unmeasured && b.detail.contains("git rev-list"));
    }

    #[test]
    fn a_stale_one_names_the_distance_and_the_confidence() {
        let f = ProvenanceFreshness {
            confidence: Some(0.769),
            ..checked("passed", Some(3))
        };
        let b = freshness_badge(&f);
        assert_eq!(
            (b.kind, b.label.as_str()),
            (Kind::Stale, "verified \u{b7} 3 behind")
        );
        assert!(
            b.detail.contains("3 commits")
                && b.detail.contains("77%")
                && b.detail.contains("ci.local")
        );
        assert!(freshness_badge(&checked("passed", Some(1)))
            .detail
            .contains("1 commit since"));
        let part = |confidence| {
            confidence_percent(&ProvenanceFreshness {
                confidence,
                ..fresh()
            })
        };
        assert_eq!(
            [part(None), part(Some(1.)), part(Some(0.))],
            [None, Some(100), Some(0)]
        );
    }

    #[test]
    fn a_session_is_no_verification() {
        let b = freshness_badge(&by(session()));
        assert_eq!(
            (b.kind, b.label.as_str()),
            (Kind::Agent, "unverified \u{b7} agent")
        );
        assert!(b.detail.contains("S1") && b.detail.contains("wrote the batch path"));
        assert!(!b.detail.contains("inferred"));

        let inferred = by(SessionEpisodeNote {
            window_ms: Some(120_000),
            ..tied("inferred")
        });
        let b = freshness_badge(&inferred);
        assert_eq!(b.label, "unverified \u{b7} agent (inferred)");
        assert!(b.detail.contains("within 120s"));

        let b = freshness_badge(&by(tied("recorded_trailer")));
        assert!(b
            .detail
            .contains("its commit message says it is from agent session S1"));
        assert!(!b.detail.contains("written in"));
    }

    #[test]
    fn why_no_session_is_named() {
        let of = |basis: &str, ambiguous| {
            let f = ProvenanceFreshness {
                session_basis: basis.into(),
                session_ambiguous: ambiguous,
                ..fresh()
            };
            freshness_badge(&f).detail
        };
        assert!(of("ambiguous_sessions", true).contains("more than one agent session"));
        assert!(of("no_ingested_session_command", false).contains("Waylode does not ingest"));
        assert!(of("scan_capped", false).contains("couldn't be determined (scan capped)"));
        assert_eq!(
            of("", false),
            "no verification has been recorded for this commit"
        );
    }

    #[test]
    fn a_checker_without_a_name_is_left_out() {
        let mut f = checked("passed", Some(0));
        f.verification.as_mut().unwrap().checked_by = "  ".into();
        assert_eq!(
            freshness_badge(&f).detail,
            "verified, and the base has not moved since"
        );
    }

    #[test]
    fn who_wrote_it_is_told_apart_from_who_checked_it() {
        assert_eq!(session_badge(&fresh()), None);
        assert_eq!(
            session_badge(&ProvenanceFreshness {
                notes_readable: false,
                ..by(session())
            }),
            None
        );
        let claimed = SessionEpisodeNote {
            session_id: "ses_94a1f".into(),
            actor_kind: "claude-code".into(),
            summary: None,
            ..tied("recorded_trailer")
        };
        let f = ProvenanceFreshness {
            session: Some(claimed),
            ..checked("passed", Some(0))
        };
        assert_eq!(freshness_badge(&f).label, "verified");
        let s = session_badge(&f).unwrap();
        assert_eq!(
            (s.label.as_str(), s.attribution),
            ("agent \u{b7} claude-code", Attribution::Trailer)
        );
        assert!(s
            .detail
            .contains("the commit message says it is from agent session ses_94a1f"));

        let s = session_badge(&by(session())).unwrap();
        assert_eq!(
            (s.label.as_str(), s.attribution),
            ("agent", Attribution::Recorded)
        );
        assert!(
            s.detail.contains("written in agent session S1")
                && s.detail.contains("wrote the batch path")
        );

        let codex = SessionEpisodeNote {
            actor_kind: "codex".into(),
            window_ms: Some(45_000),
            ..tied("inferred")
        };
        let s = session_badge(&by(codex)).unwrap();
        assert_eq!(s.label, "agent \u{b7} codex (inferred)");
        assert!(s.detail.contains("within 45s"));
        assert_eq!(
            session_badge(&by(tied("something_new")))
                .unwrap()
                .attribution,
            Attribution::Unrecognised
        );
    }

    #[test]
    fn a_claim_is_never_called_recorded() {
        let words = [
            None,
            Some("recorded"),
            Some("inferred"),
            Some("recorded_trailer"),
            Some("new"),
        ];
        let words = words.map(|raw| Attribution::read(raw).label());
        let want = [
            "recorded",
            "recorded",
            "inferred",
            "claimed in the commit message",
            "source not known",
        ];
        assert_eq!(words, want);
    }
}
