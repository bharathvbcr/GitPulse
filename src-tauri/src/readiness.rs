//! Unified readiness preflight service for onboarding and diagnostics.
//!
//! Runs bounded, non-interactive probes in parallel off the UI thread for:
//! - Git capabilities (`MIN_GIT_VERSION`, `MIN_CLONE_GIT_VERSION`, `MIN_SUBMODULE_GIT_VERSION`)
//! - Git commit identity (repository-scoped when a repo is open, otherwise global)
//! - GitHub CLI authentication (`gh auth status`, never printing tokens)
//! - SSH readiness (non-interactive agent check + key-file presence only, never reading key bytes)
//! - Claude credentials (registry + keychain presence check, never reading secret bytes)
//! - Shared local environment doctor report (`crate::doctor::build_doctor_report(false)`)

use crate::doctor::{build_doctor_report, SystemDoctorReport};
use crate::engine::git_cli::{git_preflight, GitPreflight};
use crate::engine::process::{
    capture_command, classify_tool_probe, is_deferred_under_load, ToolProbe,
};
use crate::engine::GitWriter;
use crate::github::{gh_unavailable_reason, probe_gh_cli};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

const GH_AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const SSH_AGENT_TIMEOUT: Duration = Duration::from_secs(3);

/// Known standard SSH key filenames checked for presence via `metadata` only.
const SSH_KEY_CANDIDATES: &[&str] = &[
    "id_ed25519",
    "id_ed25519_sk",
    "id_ecdsa",
    "id_ecdsa_sk",
    "id_rsa",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReadinessStatus {
    Ok,
    Warning,
    Error,
    Unchecked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitIdentityReadiness {
    pub status: ReadinessStatus,
    /// `"repo"` when checked against an open repository, `"global"` otherwise.
    pub scope: String,
    pub name: Option<String>,
    pub email: Option<String>,
    pub message: Option<String>,
    pub remediation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialReadiness {
    pub status: ReadinessStatus,
    pub installed: bool,
    pub authenticated: bool,
    pub detail: String,
    pub remediation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshReadiness {
    pub status: ReadinessStatus,
    pub agent_available: bool,
    pub agent_identities_count: usize,
    /// Filenames only (e.g. `id_ed25519`); key contents are never read.
    pub key_files_present: Vec<String>,
    pub detail: String,
    pub remediation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeReadiness {
    pub status: ReadinessStatus,
    pub key_saved: bool,
    pub account_name: Option<String>,
    pub account_error: Option<String>,
    pub detail: String,
    pub remediation: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadinessReport {
    pub git: GitPreflight,
    pub identity: GitIdentityReadiness,
    pub github_cli: CredentialReadiness,
    pub ssh: SshReadiness,
    pub claude: ClaudeReadiness,
    pub doctor: SystemDoctorReport,
}

/// Runs all readiness probes in parallel with bounded subprocess timeouts and
/// non-interactive environment guards.
pub fn collect_readiness(repo_path: Option<&str>) -> ReadinessReport {
    let normalized_repo = repo_path.map(str::trim).filter(|p| !p.is_empty());

    std::thread::scope(|s| {
        let git_handle = s.spawn(git_preflight);
        let identity_handle = s.spawn(|| probe_git_identity(normalized_repo));
        let gh_handle = s.spawn(probe_github_cli);
        let ssh_handle = s.spawn(probe_ssh_readiness);
        let claude_handle = s.spawn(probe_claude_readiness);
        let doctor_handle = s.spawn(|| build_doctor_report(false));

        ReadinessReport {
            git: git_handle.join().unwrap_or_else(|_| GitPreflight {
                status: crate::engine::git_cli::GitPreflightStatus::Unchecked,
                version: None,
                message: Some("Git readiness probe panicked".into()),
                clone_ready: false,
                clone_warning: None,
                submodule_ready: false,
                submodule_warning: None,
            }),
            identity: identity_handle
                .join()
                .unwrap_or_else(|_| GitIdentityReadiness {
                    status: ReadinessStatus::Unchecked,
                    scope: if normalized_repo.is_some() {
                        "repo".into()
                    } else {
                        "global".into()
                    },
                    name: None,
                    email: None,
                    message: Some("Git identity probe panicked".into()),
                    remediation: None,
                }),
            github_cli: gh_handle.join().unwrap_or_else(|_| CredentialReadiness {
                status: ReadinessStatus::Unchecked,
                installed: false,
                authenticated: false,
                detail: "GitHub CLI readiness probe panicked".into(),
                remediation: None,
            }),
            ssh: ssh_handle.join().unwrap_or_else(|_| SshReadiness {
                status: ReadinessStatus::Unchecked,
                agent_available: false,
                agent_identities_count: 0,
                key_files_present: Vec::new(),
                detail: "SSH readiness probe panicked".into(),
                remediation: None,
            }),
            claude: claude_handle.join().unwrap_or_else(|_| ClaudeReadiness {
                status: ReadinessStatus::Unchecked,
                key_saved: false,
                account_name: None,
                account_error: None,
                detail: "Claude credential probe panicked".into(),
                remediation: None,
            }),
            doctor: doctor_handle
                .join()
                .unwrap_or_else(|_| build_doctor_report(false)),
        }
    })
}

fn probe_git_identity(repo_path: Option<&str>) -> GitIdentityReadiness {
    let (scope, result) = match repo_path {
        Some(path) => ("repo", GitWriter::identity(path)),
        None => ("global", GitWriter::identity_global()),
    };
    match result {
        Ok(id) => {
            let has_name = id.name.as_deref().is_some_and(|v| !v.trim().is_empty());
            let has_email = id.email.as_deref().is_some_and(|v| !v.trim().is_empty());
            if has_name && has_email {
                GitIdentityReadiness {
                    status: ReadinessStatus::Ok,
                    scope: scope.into(),
                    name: id.name,
                    email: id.email,
                    message: None,
                    remediation: None,
                }
            } else {
                let missing = match (has_name, has_email) {
                    (false, false) => "Git user.name and user.email are not configured",
                    (false, true) => "Git user.name is not configured",
                    (true, false) => "Git user.email is not configured",
                    (true, true) => unreachable!(),
                };
                GitIdentityReadiness {
                    status: ReadinessStatus::Warning,
                    scope: scope.into(),
                    name: id.name,
                    email: id.email,
                    message: Some(missing.into()),
                    remediation: Some(
                        "Set your commit name and email below so your first commit succeeds."
                            .into(),
                    ),
                }
            }
        }
        Err(err) => {
            let status = if is_deferred_under_load(err.message()) {
                ReadinessStatus::Unchecked
            } else {
                ReadinessStatus::Error
            };
            GitIdentityReadiness {
                status,
                scope: scope.into(),
                name: None,
                email: None,
                message: Some(format!("Could not read Git identity: {}", err.message())),
                remediation: Some("Verify Git is installed and click Recheck.".into()),
            }
        }
    }
}

/// Extracts only safe, non-secret summary information from `gh auth status`
/// output (host and account name if present). Never returns tokens or raw output.
pub fn classify_gh_auth_status(
    installed: bool,
    success: bool,
    combined_output: &str,
) -> CredentialReadiness {
    if !installed {
        return CredentialReadiness {
            status: ReadinessStatus::Warning,
            installed: false,
            authenticated: false,
            detail: "GitHub CLI (`gh`) is not installed or not on PATH.".into(),
            remediation: Some(
                "Optional for local Git. Install GitHub CLI (https://cli.github.com) and run `gh auth login` for PRs, issues, and Actions.".into(),
            ),
        };
    }

    if success {
        let account_summary = extract_safe_gh_account(combined_output);
        let detail = match account_summary {
            Some(summary) => format!("Authenticated with GitHub CLI ({summary})."),
            None => "Authenticated with GitHub CLI.".into(),
        };
        CredentialReadiness {
            status: ReadinessStatus::Ok,
            installed: true,
            authenticated: true,
            detail,
            remediation: None,
        }
    } else {
        CredentialReadiness {
            status: ReadinessStatus::Warning,
            installed: true,
            authenticated: false,
            detail: "GitHub CLI (`gh`) is installed but not authenticated.".into(),
            remediation: Some(
                "Run `gh auth login` in your terminal to enable GitHub PRs, issues, and Actions views.".into(),
            ),
        }
    }
}

/// Parses safe `Logged in to <host> account <user>` / `Logged in to <host> as <user>`
/// lines from `gh auth status` without ever forwarding token lines or raw output.
fn extract_safe_gh_account(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed
            .split_once("Logged in to ")
            .map(|(_, after)| after.trim())
        else {
            continue;
        };
        let mut tokens = rest.split_whitespace();
        let host = tokens.next()?;
        let keyword = tokens.next()?;
        let account = tokens.next()?;
        if (keyword == "account" || keyword == "as")
            && is_safe_identifier(host)
            && is_safe_identifier(account)
        {
            return Some(format!("{account}@{host}"));
        }
    }
    None
}

fn is_safe_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':'))
}

fn probe_github_cli() -> CredentialReadiness {
    let probe = probe_gh_cli();
    match probe {
        ToolProbe::NotFound(_) => classify_gh_auth_status(false, false, ""),
        ToolProbe::NotRun(detail) => CredentialReadiness {
            status: ReadinessStatus::Unchecked,
            installed: true,
            authenticated: false,
            detail: format!("GitHub CLI (`gh`) could not be checked yet: {detail}"),
            remediation: Some("Click Recheck once system load settles.".into()),
        },
        ToolProbe::FoundButFailed(_) => CredentialReadiness {
            status: ReadinessStatus::Warning,
            installed: true,
            authenticated: false,
            detail: gh_unavailable_reason(&probe)
                .unwrap_or_else(|| "GitHub CLI (`gh`) could not be run.".into()),
            remediation: Some("Verify your `gh` installation and run `gh auth status`.".into()),
        },
        ToolProbe::Present(_) => {
            // Never pass `--show-token`; disable interactive prompts.
            let result = capture_command(
                "gh",
                &["auth", "status"],
                None,
                GH_AUTH_TIMEOUT,
                &[
                    ("GH_PROMPT_DISABLED", "1"),
                    ("GIT_TERMINAL_PROMPT", "0"),
                    ("NO_COLOR", "1"),
                    ("SSH_ASKPASS", ""),
                    ("SSH_ASKPASS_REQUIRE", "never"),
                ],
            );
            match result {
                Ok(out) => {
                    let combined = format!("{}\n{}", out.stdout_text(), out.stderr_text());
                    classify_gh_auth_status(true, out.success, &combined)
                }
                Err(err) => {
                    let status = if is_deferred_under_load(err.message()) {
                        ReadinessStatus::Unchecked
                    } else {
                        ReadinessStatus::Warning
                    };
                    CredentialReadiness {
                        status,
                        installed: true,
                        authenticated: false,
                        detail: format!(
                            "GitHub CLI auth check did not complete: {}",
                            err.message()
                        ),
                        remediation: Some("Click Recheck or run `gh auth status`.".into()),
                    }
                }
            }
        }
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Checks for standard SSH key filenames inside `ssh_dir` using `metadata` only.
/// Never opens or reads any file contents.
pub fn detect_ssh_key_filenames(ssh_dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for name in SSH_KEY_CANDIDATES {
        let key_path = ssh_dir.join(name);
        let pub_path = ssh_dir.join(format!("{name}.pub"));
        if std::fs::metadata(&key_path).is_ok_and(|m| m.is_file())
            || std::fs::metadata(&pub_path).is_ok_and(|m| m.is_file())
        {
            found.push((*name).to_string());
        }
    }
    found
}

fn probe_ssh_readiness() -> SshReadiness {
    let key_files_present = home_dir()
        .map(|h| detect_ssh_key_filenames(&h.join(".ssh")))
        .unwrap_or_default();

    let mut agent_available = false;
    let mut agent_identities_count = 0usize;
    let mut deferred = false;

    let agent_res = capture_command(
        "ssh-add",
        &["-l"],
        None,
        SSH_AGENT_TIMEOUT,
        &[
            ("GIT_TERMINAL_PROMPT", "0"),
            ("SSH_ASKPASS", ""),
            ("SSH_ASKPASS_REQUIRE", "never"),
            ("DISPLAY", ""),
        ],
    );

    match agent_res {
        Ok(out) => {
            if out.success {
                agent_available = true;
                agent_identities_count = out
                    .stdout_text()
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .count();
            } else if out.status_code == 1 {
                // `ssh-add -l` exits 1 when the agent is reachable but has no identities.
                agent_available = true;
                agent_identities_count = 0;
            }
        }
        Err(err) => {
            if is_deferred_under_load(err.message()) {
                deferred = true;
            }
            let _ = classify_tool_probe("ssh-add", Err(err));
        }
    }

    classify_ssh_readiness(
        agent_available,
        agent_identities_count,
        key_files_present,
        deferred,
    )
}

pub fn classify_ssh_readiness(
    agent_available: bool,
    agent_identities_count: usize,
    key_files_present: Vec<String>,
    deferred: bool,
) -> SshReadiness {
    if deferred && key_files_present.is_empty() {
        return SshReadiness {
            status: ReadinessStatus::Unchecked,
            agent_available,
            agent_identities_count,
            key_files_present,
            detail: "SSH agent check was deferred under system load.".into(),
            remediation: Some("Click Recheck once system load settles.".into()),
        };
    }

    if agent_identities_count > 0 {
        return SshReadiness {
            status: ReadinessStatus::Ok,
            agent_available,
            agent_identities_count,
            key_files_present,
            detail: format!(
                "SSH agent is running with {agent_identities_count} loaded {}.",
                if agent_identities_count == 1 {
                    "identity"
                } else {
                    "identities"
                }
            ),
            remediation: None,
        };
    }

    if !key_files_present.is_empty() {
        let keys = key_files_present.join(", ");
        let detail = if agent_available {
            format!("SSH key files detected ({keys}), but no identities are loaded in ssh-agent.")
        } else {
            format!("SSH key files detected ({keys}); ssh-agent is not running.")
        };
        return SshReadiness {
            status: ReadinessStatus::Ok,
            agent_available,
            agent_identities_count,
            key_files_present,
            detail,
            remediation: Some(
                "Run `ssh-add` if your key has a passphrase so SSH clones and pushes do not prompt.".into(),
            ),
        };
    }

    SshReadiness {
        status: ReadinessStatus::Warning,
        agent_available,
        agent_identities_count,
        key_files_present,
        detail: "No SSH agent identities or standard ~/.ssh keys were detected.".into(),
        remediation: Some(
            "Optional if you use HTTPS remotes. Otherwise create an SSH key (`ssh-keygen -t ed25519`) and add it with `ssh-add`.".into(),
        ),
    }
}

fn probe_claude_readiness() -> ClaudeReadiness {
    use crate::harness::anthropic_account::{detect, Detection};

    let (account_name, account_error) = match detect() {
        Detection::Absent => (None, None),
        Detection::Found { account, .. } => (Some(account.name), None),
        Detection::Broken(why) => (None, Some(why)),
    };

    let key_saved = match crate::harness::claude_key::Keychain::system() {
        Ok(kc) => kc.present().unwrap_or(false),
        Err(_) => false,
    };

    if let Some(err) = account_error {
        return ClaudeReadiness {
            status: ReadinessStatus::Warning,
            key_saved,
            account_name: None,
            account_error: Some(err.clone()),
            detail: format!("Claude account registry could not be read: {err}"),
            remediation: Some(
                "Fix ~/.anthropic-accounts or configure a Claude API key in Settings → Agents."
                    .into(),
            ),
        };
    }

    if let Some(name) = account_name {
        return ClaudeReadiness {
            status: ReadinessStatus::Ok,
            key_saved,
            account_name: Some(name.clone()),
            account_error: None,
            detail: format!("Using Claude account `{name}` from ~/.anthropic-accounts."),
            remediation: None,
        };
    }

    if key_saved {
        return ClaudeReadiness {
            status: ReadinessStatus::Ok,
            key_saved: true,
            account_name: None,
            account_error: None,
            detail: "Claude API key is saved in the system keychain.".into(),
            remediation: None,
        };
    }

    ClaudeReadiness {
        status: ReadinessStatus::Warning,
        key_saved: false,
        account_name: None,
        account_error: None,
        detail: "No Claude API key or ~/.anthropic-accounts entry configured.".into(),
        remediation: Some(
            "Optional for local Git. Add a Claude API key in Settings → Agents if you want cloud AI assistance.".into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gh_auth_status_classifier_never_leaks_tokens_into_serialized_output() {
        let fake_token = "gho_SUPERSECRETTOKENVALUE1234567890";
        let output = format!(
            "github.com\n  ✓ Logged in to github.com account octocat (keyring)\n  - Token: {fake_token}\n"
        );
        let ready = classify_gh_auth_status(true, true, &output);
        assert_eq!(ready.status, ReadinessStatus::Ok);
        assert!(ready.installed);
        assert!(ready.authenticated);
        assert!(ready.detail.contains("octocat@github.com"));

        let json = serde_json::to_string(&ready).expect("serialize");
        assert!(
            !json.contains(fake_token),
            "serialized IPC output must never contain token bytes: {json}"
        );
    }

    #[test]
    fn ssh_key_detection_only_reports_filenames_and_never_reads_key_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let secret_body = "-----BEGIN OPENSSH PRIVATE KEY-----\nTOP_SECRET_PRIVATE_KEY_MATERIAL\n";
        std::fs::write(dir.path().join("id_ed25519"), secret_body).unwrap();
        std::fs::write(dir.path().join("id_rsa.pub"), "ssh-rsa AAAAB3Nza...").unwrap();
        std::fs::write(dir.path().join("known_hosts"), "github.com ...").unwrap();

        let keys = detect_ssh_key_filenames(dir.path());
        assert_eq!(keys, vec!["id_ed25519", "id_rsa"]);

        let ssh = classify_ssh_readiness(false, 0, keys, false);
        assert_eq!(ssh.status, ReadinessStatus::Ok);
        let json = serde_json::to_string(&ssh).expect("serialize");
        assert!(!json.contains("TOP_SECRET_PRIVATE_KEY_MATERIAL"));
        assert!(!json.contains("BEGIN OPENSSH PRIVATE KEY"));
    }

    #[test]
    fn collect_readiness_returns_doctor_report_matching_shared_doctor_engine() {
        let readiness = collect_readiness(None);
        let direct = build_doctor_report(false);

        let readiness_bins: Vec<&str> = readiness
            .doctor
            .binaries
            .iter()
            .map(|b| b.id.as_str())
            .collect();
        let direct_bins: Vec<&str> = direct.binaries.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(readiness_bins, direct_bins);
        assert_eq!(readiness.doctor.sandbox.backend, direct.sandbox.backend);
        assert_eq!(readiness.doctor.sandbox.available, direct.sandbox.available);
        assert_eq!(
            readiness.doctor.mcp_duplicates.len(),
            direct.mcp_duplicates.len()
        );
    }
}
