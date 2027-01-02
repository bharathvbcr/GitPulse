// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Short words on a commit: its type, its dates, its signature.
//! Ported from `CommitRow.svelte`, `CommitDetails.svelte` and
//! `src/lib/ui/timestampStyle.ts`.

use serde::{Deserialize, Serialize};
use waylode_gpui_views::kit::{format, widgets::Tone};

use crate::wire::{CommitSignature, CommitSignatureCheck, SignatureStatus};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TimeStyle {
    #[default]
    Relative,
    Absolute,
}

impl TimeStyle {
    pub fn text(self, at: i64, now: i64) -> String {
        match self {
            _ if at == 0 => String::new(),
            Self::Relative => format::relative_time(at, now),
            Self::Absolute => format::date(at),
        }
    }

    /// The form the text does not show.
    pub fn title(self, at: i64, now: i64) -> String {
        match self {
            _ if at == 0 => String::new(),
            Self::Relative => format::date_time(at),
            Self::Absolute => format::relative_time(at, now),
        }
    }
}

/// The type of a "feat(scope)!: subject" line, and the tone that groups it.
pub fn conventional(subject: &str) -> Option<(String, Tone)> {
    let end = subject.find(|c: char| !c.is_ascii_alphabetic())?;
    let (kind, mut rest) = subject.split_at(end);
    if let Some(scope) = rest.strip_prefix('(') {
        let (scope, after) = scope.split_once(')')?;
        if scope.is_empty() {
            return None;
        }
        rest = after;
    }
    let rest = rest.strip_prefix('!').unwrap_or(rest).strip_prefix(':')?;
    if kind.is_empty() || !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let kind = kind.to_ascii_lowercase();
    let tone = match kind.as_str() {
        "feat" => Tone::Ok,
        "fix" => Tone::Danger,
        "refactor" => Tone::Primary,
        "docs" | "build" | "ci" => Tone::Info,
        "perf" | "test" => Tone::Warn,
        _ => Tone::Neutral,
    };
    Some((kind, tone))
}

/// What is known about a signature. Only a good one is `true`.
pub fn signature(check: Option<&CommitSignatureCheck>, running: bool) -> (&'static str, bool) {
    let Some(check) = check else {
        let text = if running {
            "Checking signature…"
        } else {
            "Signature not checked"
        };
        return (text, false);
    };
    let text = match (check.signature, check.status) {
        (CommitSignature::None, _) => "Unsigned",
        (CommitSignature::Unknown, SignatureStatus::None | SignatureStatus::CannotCheck) => {
            "Signature state unknown"
        }
        (_, SignatureStatus::Good) => return ("Verified", true),
        (_, SignatureStatus::Bad) => "Bad signature",
        (_, SignatureStatus::GoodUnknownValidity) => "Signed, signer not trusted",
        (_, SignatureStatus::Expired) => "Signature expired",
        (_, SignatureStatus::ExpiredKey) => "Signed with an expired key",
        (_, SignatureStatus::Revoked) => "Signed with a revoked key",
        (_, SignatureStatus::CannotCheck | SignatureStatus::None) => "Signed, couldn't verify",
    };
    (text, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_date_shows_one_form_and_its_title_the_other() {
        let at = 1_788_696_000;
        let now = at + 3 * 86_400;
        assert_eq!(TimeStyle::Relative.text(at, now), "3d ago");
        assert_eq!(TimeStyle::Absolute.text(at, now), "2026-09-06");
        assert_eq!(TimeStyle::Absolute.title(at, now), "3d ago");
        for style in [TimeStyle::Relative, TimeStyle::Absolute] {
            assert_eq!(style.text(0, now), "");
            assert_eq!(style.title(0, now), "");
            assert_ne!(style.text(at, now), style.title(at, now));
        }
    }

    #[test]
    fn reads_the_type_of_a_conventional_subject() {
        let kind = |subject: &str| conventional(subject).map(|(kind, _)| kind);
        assert_eq!(kind("feat: x").as_deref(), Some("feat"));
        assert_eq!(kind("Fix(ui)!: x").as_deref(), Some("fix"));
        assert_eq!(kind("wip: x").as_deref(), Some("wip"));
        for subject in [
            "feat:x",
            "feat",
            "feat(): x",
            "two words: x",
            ": x",
            "feat(a: x",
            "",
        ] {
            assert_eq!(kind(subject), None, "{subject}");
        }
    }

    #[test]
    fn only_a_checked_good_signature_is_verified() {
        let check = |signature, status| CommitSignatureCheck {
            signature,
            status,
            key: String::new(),
            signer: String::new(),
        };
        let say = |signature, status| super::signature(Some(&check(signature, status)), false);
        assert_eq!(
            say(CommitSignature::Ssh, SignatureStatus::Good),
            ("Verified", true)
        );
        assert_eq!(
            say(CommitSignature::None, SignatureStatus::None).0,
            "Unsigned"
        );
        assert_eq!(
            say(CommitSignature::Unknown, SignatureStatus::CannotCheck).0,
            "Signature state unknown"
        );
        assert_eq!(
            say(CommitSignature::Pgp, SignatureStatus::CannotCheck),
            ("Signed, couldn't verify", false)
        );
        assert_eq!(super::signature(None, true).0, "Checking signature…");
        assert_eq!(super::signature(None, false).0, "Signature not checked");
    }
}
