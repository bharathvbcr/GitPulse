// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What to copy when a Firebase command fails.

use super::text::redact;
use crate::wire::{
    FirebaseAccount, FirebaseAttempt, FirebaseBackendsReport, FirebaseFailure, FirebaseFailureKind,
    FirebaseRolloutsReport, FirebaseStatus, RolloutCreateOutcome,
};
use waylode_gpui_views::kit::format::date_time;

pub fn failure_kind_label(kind: FirebaseFailureKind) -> &'static str {
    match kind {
        FirebaseFailureKind::CliMissing => "CLI missing",
        FirebaseFailureKind::CliStartup => "CLI couldn't start",
        FirebaseFailureKind::LocalFiles => "Local file access",
        FirebaseFailureKind::NotSignedIn => "Not signed in",
        FirebaseFailureKind::WrongAccount => "Wrong account",
        FirebaseFailureKind::MissingPermission => "Missing permission",
        FirebaseFailureKind::ApiDisabled => "API disabled",
        FirebaseFailureKind::Network => "Network",
        FirebaseFailureKind::Unknown => "Unrecognised error",
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Diagnostics<'a> {
    pub repo: &'a str,
    /// Seconds.
    pub generated_at: i64,
    pub status: Option<&'a FirebaseStatus>,
    pub status_error: Option<&'a str>,
    pub project_alias: &'a str,
    pub project_id: &'a str,
    pub backend_id: &'a str,
    pub backends: Option<&'a FirebaseBackendsReport>,
    pub backends_error: Option<&'a str>,
    pub rollouts: Option<&'a FirebaseRolloutsReport>,
    pub rollouts_error: Option<&'a str>,
    pub deploy: Option<&'a RolloutCreateOutcome>,
    pub deploy_error: Option<&'a str>,
}

fn or<'a>(text: &'a str, other: &'a str) -> &'a str {
    if text.is_empty() {
        other
    } else {
        text
    }
}

pub fn describe_account(account: Option<&FirebaseAccount>) -> String {
    match account {
        None => "not asked (only asked after a listing fails)".into(),
        Some(account) if !account.checked => match &account.reason {
            Some(reason) => format!("couldn't be asked ({reason})"),
            None => "couldn't be asked".into(),
        },
        Some(account) => account
            .email
            .clone()
            .unwrap_or_else(|| "nobody is signed in to the Firebase CLI".into()),
    }
}

fn describe_attempt(attempt: &FirebaseAttempt) -> String {
    let exit = match (attempt.exit_code, &attempt.spawn_error) {
        (Some(code), _) => format!("exit {code}"),
        (None, Some(error)) => format!("no exit observed: {error}"),
        (None, None) => "no exit observed".into(),
    };
    let started = i64::try_from(attempt.started_at_ms / 1000).unwrap_or(i64::MAX);
    let mut lines = vec![
        format!("$ {}", attempt.argv.join(" ")),
        format!("  cwd: {}", attempt.cwd),
        format!(
            "  started {}, took {} ms, {exit}",
            date_time(started),
            attempt.duration_ms
        ),
    ];
    for (name, text) in [
        ("stderr", &attempt.stderr_tail),
        ("stdout", &attempt.stdout_tail),
    ] {
        if !text.is_empty() {
            lines.push(format!("  {name}:"));
            lines.extend(text.split('\n').map(|line| format!("    {line}")));
        }
    }
    if lines.len() == 3 && attempt.exit_code.is_some() {
        lines.push("  (no output on either stream)".into());
    }
    lines.join("\n")
}

fn describe_failure(source: &str, failure: &FirebaseFailure) -> String {
    let mut lines = vec![
        format!(
            "{source}: {} — {}",
            failure_kind_label(failure.kind),
            failure.title
        ),
        format!("  Next step: {}", failure.next_step),
    ];
    for (name, value) in [
        ("Permission", &failure.permission),
        ("Role", &failure.role),
        ("API", &failure.api),
    ] {
        if let Some(value) = value {
            lines.push(format!("  {name}: {value}"));
        }
    }
    lines.join("\n")
}

impl<'a> Diagnostics<'a> {
    pub fn failures(&self) -> Vec<(&'static str, &'a FirebaseFailure)> {
        [
            (
                "Firebase CLI",
                self.status.and_then(|s| s.cli.failure.as_ref()),
            ),
            (
                "Backend listing",
                self.backends.and_then(|r| r.failure.as_ref()),
            ),
            (
                "Rollout listing",
                self.rollouts.and_then(|r| r.failure.as_ref()),
            ),
            ("Deploy", self.deploy.and_then(|r| r.failure.as_ref())),
        ]
        .into_iter()
        .filter_map(|(source, failure)| Some((source, failure?)))
        .collect()
    }

    /// Every command that ran, newest first.
    pub fn attempts(&self) -> Vec<&'a FirebaseAttempt> {
        let mut all: Vec<&FirebaseAttempt> = Vec::new();
        if let Some(status) = self.status {
            all.extend(&status.cli.attempt);
            all.extend(&status.rollout_listing.attempt);
        }
        all.extend(self.backends.iter().flat_map(|r| &r.attempts));
        all.extend(self.rollouts.iter().flat_map(|r| &r.attempts));
        all.extend(self.deploy.iter().flat_map(|r| &r.attempts));
        all.sort_by_key(|attempt| std::cmp::Reverse(attempt.started_at_ms));
        all
    }

    pub fn account(&self) -> Option<&'a FirebaseAccount> {
        let all = [
            self.deploy.and_then(|r| r.account.as_ref()),
            self.rollouts.and_then(|r| r.account.as_ref()),
            self.backends.and_then(|r| r.account.as_ref()),
        ];
        let known = all.iter().flatten().copied();
        known.clone().find(|a| a.checked).or(known.clone().next())
    }

    fn errors(&self) -> Vec<(&'static str, &'a str)> {
        let reported = |said: bool, error: &'a Option<String>| error.as_deref().filter(|_| said);
        [
            ("Status read", self.status_error),
            (
                "Backend listing",
                self.backends_error
                    .or(self.backends.and_then(|r| reported(!r.checked, &r.error))),
            ),
            (
                "Rollout listing",
                self.rollouts_error
                    .or(self.rollouts.and_then(|r| reported(!r.checked, &r.error))),
            ),
            (
                "Deploy",
                self.deploy_error
                    .or(self.deploy.and_then(|r| reported(!r.created, &r.error))),
            ),
        ]
        .into_iter()
        .filter_map(|(name, error)| Some((name, error.filter(|e| !e.is_empty())?)))
        .collect()
    }

    /// The report, with secrets taken out.
    pub fn text(&self) -> String {
        let cli = self.status.map_or("not probed".into(), |status| {
            let cli = &status.cli;
            if cli.present {
                let version = cli.version.as_deref();
                format!(
                    "{} {}",
                    cli.program,
                    version.unwrap_or("(version not reported)")
                )
            } else {
                let reason = cli.reason.as_deref().unwrap_or("no reason reported");
                format!("{} — not usable: {reason}", cli.program)
            }
        });
        let project = match (self.project_id, self.project_alias) {
            ("", _) => "none selected".into(),
            (id, "") => id.to_string(),
            (id, alias) => format!("{alias} → {id}"),
        };
        let mut lines = vec![
            "Waylode Firebase diagnostics".to_string(),
            format!("Generated: {}", date_time(self.generated_at)),
            format!("Repository: {}", or(self.repo, "none open")),
            format!("Project: {project}"),
            format!("Backend: {}", or(self.backend_id, "none selected")),
            format!("Firebase CLI: {cli}"),
            format!("Signed-in account: {}", describe_account(self.account())),
        ];
        if let Some(status) = self.status {
            let listing = &status.rollout_listing;
            let said = match (listing.checked, listing.available) {
                (false, _) => "not checked",
                (true, true) => "available",
                (true, false) => "not in this CLI",
            };
            lines.push(format!("Rollout listing: {said}"));
        }
        let mut section = |title: &str, body: Vec<String>, none: &str, between: &str| {
            lines.push(format!("\n== {title} =="));
            lines.push(if body.is_empty() {
                none.into()
            } else {
                body.join(between)
            });
        };
        let failures = self.failures();
        section(
            "Failures",
            failures
                .iter()
                .map(|(s, f)| describe_failure(s, f))
                .collect(),
            "none classified",
            "\n",
        );
        let errors = self.errors();
        section(
            "Errors as reported",
            errors.iter().map(|(s, e)| format!("{s}: {e}")).collect(),
            "none",
            "\n",
        );
        section(
            "Firebase commands (newest first)",
            self.attempts().into_iter().map(describe_attempt).collect(),
            "none recorded",
            "\n\n",
        );
        redact(&lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attempt(started_at_ms: u64, stderr: &str) -> FirebaseAttempt {
        FirebaseAttempt {
            argv: vec!["firebase".into(), "apphosting:backends:list".into()],
            cwd: "/repo".into(),
            started_at_ms,
            duration_ms: 12,
            exit_code: Some(1),
            stderr_tail: stderr.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_report_has_the_failure_and_every_command() {
        let backends = FirebaseBackendsReport {
            error: Some("HTTP 403".into()),
            failure: Some(FirebaseFailure {
                kind: FirebaseFailureKind::MissingPermission,
                title: "No access".into(),
                next_step: "Ask an owner.".into(),
                role: Some("roles/viewer".into()),
                ..Default::default()
            }),
            attempts: vec![attempt(1_000, "first"), attempt(9_000, "")],
            account: Some(FirebaseAccount {
                checked: true,
                email: None,
                reason: None,
            }),
            ..Default::default()
        };
        let diagnostics = Diagnostics {
            repo: "/repo",
            project_alias: "default",
            project_id: "acme",
            backends: Some(&backends),
            ..Default::default()
        };
        let text = diagnostics.text();
        for part in [
            "Project: default → acme",
            "Firebase CLI: not probed",
            "Signed-in account: nobody is signed in to the Firebase CLI",
            "Backend listing: Missing permission — No access",
            "  Role: roles/viewer",
            "Backend listing: HTTP 403",
            "  (no output on either stream)",
            "    first",
        ] {
            assert!(text.contains(part), "{part}\n{text}");
        }
        let times: Vec<u64> = diagnostics
            .attempts()
            .iter()
            .map(|a| a.started_at_ms)
            .collect();
        assert_eq!(times, [9_000, 1_000]);
    }

    #[test]
    fn nothing_known_is_said_as_such() {
        let text = Diagnostics::default().text();
        for part in [
            "Repository: none open",
            "Project: none selected",
            "not asked (only asked after a listing fails)",
            "none classified",
            "none recorded",
        ] {
            assert!(text.contains(part), "{part}");
        }
    }

    #[test]
    fn a_checked_account_is_preferred() {
        let asked = |checked, email: &str| {
            Some(FirebaseAccount {
                checked,
                email: Some(email.into()),
                reason: Some("timed out".into()),
            })
        };
        let rollouts = FirebaseRolloutsReport {
            account: asked(false, "a"),
            ..Default::default()
        };
        let backends = FirebaseBackendsReport {
            account: asked(true, "b"),
            ..Default::default()
        };
        let mut diagnostics = Diagnostics {
            rollouts: Some(&rollouts),
            backends: Some(&backends),
            ..Default::default()
        };
        assert_eq!(describe_account(diagnostics.account()), "b");
        diagnostics.backends = None;
        assert_eq!(
            describe_account(diagnostics.account()),
            "couldn't be asked (timed out)"
        );
    }

    #[test]
    fn a_secret_in_the_output_is_not_copied() {
        let secret = format!("ghp_{}", "a1B2".repeat(9));
        let backends = FirebaseBackendsReport {
            attempts: vec![attempt(1, &format!("token {secret}"))],
            ..Default::default()
        };
        let text = Diagnostics {
            backends: Some(&backends),
            ..Default::default()
        }
        .text();
        assert!(!text.contains(&secret));
    }
}
