//! Central credential readiness service and unified local secret store.
//!
//! Provides one cached, strictly non-interactive readiness snapshot covering:
//! - GitHub CLI (`gh auth status`)
//! - Claude credentials (`~/.anthropic-accounts` + attribute-only key presence)
//! - Multi-forge & tracker credential stores (GitLab, Bitbucket, Linear, Jira)
//! - SSH readiness (`SSH_AUTH_SOCK` / `ssh-add -l` and local `~/.ssh` keys)
//!
//! Every probe is bounded by short timeouts and never triggers interactive
//! prompts, OS Keychain unlock dialogs, or legacy Keychain migrations.

pub mod store;
pub mod vault;

use crate::engine::process::{capture_command, find_external_tool};
use crate::github::forge::{
    bitbucket::BITBUCKET_KEYCHAIN_SERVICE,
    gitlab::GITLAB_KEYCHAIN_SERVICE,
    trackers::{JIRA_KEYCHAIN_SERVICE, LINEAR_KEYCHAIN_SERVICE},
};
use crate::github::{gh_cli_reported_present, gh_unavailable_reason, probe_gh_cli};
use crate::harness::anthropic_account::{detect as detect_anthropic_account, Detection};
use crate::harness::claude_key::{is_key_owner, Keychain};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub use store::SecretStoreBackend;

const GH_AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const SSH_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const CACHE_TTL: Duration = Duration::from_secs(60);

/// Non-interactive GitHub CLI authentication status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GithubAuthStatus {
    Ready,
    Unauthenticated,
    CliMissing,
    Error,
}

/// GitHub readiness slice inside [`CredentialReadinessSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubAuthReadiness {
    pub status: GithubAuthStatus,
    pub cli_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Non-interactive Claude credential status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeAuthStatus {
    Account,
    KeySaved,
    Missing,
    BrokenAccount,
    Error,
}

/// Claude credential readiness slice inside [`CredentialReadinessSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeCredentialReadiness {
    pub status: ClaudeAuthStatus,
    pub key_saved: bool,
    pub storage_backend: SecretStoreBackend,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Multi-forge and external tracker credential readiness slice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeCredentialReadiness {
    pub gitlab_configured: bool,
    pub bitbucket_configured: bool,
    pub linear_configured: bool,
    pub jira_configured: bool,
    pub storage_backend: SecretStoreBackend,
}

/// Non-interactive SSH readiness status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SshAuthStatus {
    AgentReady,
    KeysPresent,
    Unconfigured,
    Error,
}

/// SSH readiness slice inside [`CredentialReadinessSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshReadiness {
    pub status: SshAuthStatus,
    pub agent_available: bool,
    pub identity_files_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Cached snapshot of local credential readiness across all providers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialReadinessSnapshot {
    pub github: GithubAuthReadiness,
    pub claude: ClaudeCredentialReadiness,
    pub forge: ForgeCredentialReadiness,
    pub ssh: SshReadiness,
    pub storage_backend: SecretStoreBackend,
    pub checked_at_ms: u64,
}

struct CachedReadiness {
    snapshot: CredentialReadinessSnapshot,
    captured_at: Instant,
}

static READINESS_CACHE: OnceLock<Mutex<Option<CachedReadiness>>> = OnceLock::new();

fn readiness_cache() -> &'static Mutex<Option<CachedReadiness>> {
    READINESS_CACHE.get_or_init(|| Mutex::new(None))
}

/// Returns the cached readiness snapshot, probing non-interactively if the
/// cache is empty, stale, or `refresh` is `true`.
pub fn get_credential_readiness(refresh: bool) -> CredentialReadinessSnapshot {
    if !refresh {
        if let Ok(guard) = readiness_cache().lock() {
            if let Some(cached) = guard.as_ref() {
                if cached.captured_at.elapsed() < CACHE_TTL {
                    return cached.snapshot.clone();
                }
            }
        }
    }

    let snapshot = probe_all_credentials();
    if let Ok(mut guard) = readiness_cache().lock() {
        *guard = Some(CachedReadiness {
            snapshot: snapshot.clone(),
            captured_at: Instant::now(),
        });
    }
    snapshot
}

/// Clears the cached readiness snapshot so the next caller re-probes.
pub fn invalidate_readiness_cache() {
    if let Ok(mut guard) = readiness_cache().lock() {
        *guard = None;
    }
}

/// Attribute-only Claude API key presence check routed through the central
/// credential subsystem. Never decrypts the secret or migrates legacy items.
pub(crate) fn claude_key_exists() -> Result<bool, CommandError> {
    Keychain::system()?.item_exists()
}

/// Attribute-only Claude API key presence check for background steward ticks.
///
/// Mirrors the steward ownership contract: if this process owns the key and no
/// backend is reachable, returns `Ok(false)`; if this process is not the
/// Waylode app, returns the ownership refusal error.
pub(crate) fn claude_key_exists_for_steward() -> Result<bool, CommandError> {
    match Keychain::system() {
        Ok(keychain) => keychain.item_exists(),
        Err(_) if is_key_owner() => Ok(false),
        Err(why) => Err(why.into()),
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn probe_all_credentials() -> CredentialReadinessSnapshot {
    let store = store::UnifiedSecretStore::open_system().ok();
    let storage_backend = store
        .as_ref()
        .map_or(SecretStoreBackend::LocalVault, |s| s.backend());

    let github = probe_github_auth();
    let claude = probe_claude_credentials(storage_backend);
    let forge = probe_forge_credentials(store.as_ref(), storage_backend);
    let ssh = probe_ssh_readiness();

    CredentialReadinessSnapshot {
        github,
        claude,
        forge,
        ssh,
        storage_backend,
        checked_at_ms: now_epoch_ms(),
    }
}

/// Classifies `gh auth status` output into [`GithubAuthStatus`].
pub(crate) fn classify_gh_auth_status_output(
    success: bool,
    stdout: &str,
    stderr: &str,
) -> (GithubAuthStatus, Option<String>) {
    if success {
        return (GithubAuthStatus::Ready, None);
    }
    let combined = format!("{stderr}\n{stdout}");
    let lower = combined.to_ascii_lowercase();
    if lower.contains("not logged into any github hosts")
        || lower.contains("gh auth login")
        || lower.contains("no github hosts")
        || lower.contains("failed to log in")
        || lower.contains("token is invalid")
        || lower.contains("authentication failed")
    {
        return (
            GithubAuthStatus::Unauthenticated,
            Some(
                "GitHub CLI (`gh`) is not signed in. Run `gh auth login` and refresh readiness."
                    .into(),
            ),
        );
    }
    let detail = combined.trim();
    let summary = if detail.is_empty() {
        "GitHub CLI auth status check failed".to_string()
    } else {
        detail.lines().next().unwrap_or(detail).trim().to_string()
    };
    (GithubAuthStatus::Error, Some(summary))
}

fn probe_github_auth() -> GithubAuthReadiness {
    let probe = probe_gh_cli();
    let cli_present = gh_cli_reported_present(&probe);
    if let Some(reason) = gh_unavailable_reason(&probe) {
        let status = if cli_present {
            GithubAuthStatus::Error
        } else {
            GithubAuthStatus::CliMissing
        };
        return GithubAuthReadiness {
            status,
            cli_present,
            detail: Some(reason),
        };
    }

    let env = [
        ("GH_PROMPT_DISABLED", "1"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("NO_COLOR", "1"),
    ];
    match capture_command("gh", &["auth", "status"], None, GH_AUTH_TIMEOUT, &env) {
        Ok(out) => {
            let (status, detail) =
                classify_gh_auth_status_output(out.success, &out.stdout_text(), &out.stderr_text());
            GithubAuthReadiness {
                status,
                cli_present: true,
                detail,
            }
        }
        Err(err) => GithubAuthReadiness {
            status: GithubAuthStatus::Error,
            cli_present: true,
            detail: Some(err.into_message()),
        },
    }
}

fn probe_claude_credentials(storage_backend: SecretStoreBackend) -> ClaudeCredentialReadiness {
    let key_saved = if is_key_owner() {
        match claude_key_exists() {
            Ok(present) => present,
            Err(err) => {
                return ClaudeCredentialReadiness {
                    status: ClaudeAuthStatus::Error,
                    key_saved: false,
                    storage_backend,
                    detail: Some(err.into_message()),
                };
            }
        }
    } else {
        false
    };

    match detect_anthropic_account() {
        Detection::Found { account, .. } => ClaudeCredentialReadiness {
            status: ClaudeAuthStatus::Account,
            key_saved,
            storage_backend,
            detail: Some(account.name),
        },
        Detection::Broken(why) => ClaudeCredentialReadiness {
            status: ClaudeAuthStatus::BrokenAccount,
            key_saved,
            storage_backend,
            detail: Some(why),
        },
        Detection::Absent => ClaudeCredentialReadiness {
            status: if key_saved {
                ClaudeAuthStatus::KeySaved
            } else {
                ClaudeAuthStatus::Missing
            },
            key_saved,
            storage_backend,
            detail: None,
        },
    }
}

fn any_env_nonempty(vars: &[&str]) -> bool {
    vars.iter()
        .any(|var| std::env::var(var).is_ok_and(|v| !v.trim().is_empty()))
}

fn probe_forge_credentials(
    store: Option<&store::UnifiedSecretStore>,
    storage_backend: SecretStoreBackend,
) -> ForgeCredentialReadiness {
    let stored = |service: &str, account: &str| {
        store
            .and_then(|s| s.exists(service, account).ok())
            .unwrap_or(false)
    };
    let gitlab_configured = any_env_nonempty(&["GITLAB_TOKEN", "GL_TOKEN"])
        || stored(GITLAB_KEYCHAIN_SERVICE, "gitlab.com");
    let bitbucket_configured = any_env_nonempty(&["BITBUCKET_TOKEN", "BITBUCKET_APP_PASSWORD"])
        || stored(BITBUCKET_KEYCHAIN_SERVICE, "bitbucket.org");
    let linear_configured =
        any_env_nonempty(&["LINEAR_API_KEY"]) || stored(LINEAR_KEYCHAIN_SERVICE, "api.linear.app");
    let jira_configured = any_env_nonempty(&["JIRA_API_TOKEN", "JIRA_TOKEN"])
        || stored(JIRA_KEYCHAIN_SERVICE, "jira");

    ForgeCredentialReadiness {
        gitlab_configured,
        bitbucket_configured,
        linear_configured,
        jira_configured,
        storage_backend,
    }
}

fn ssh_identity_files_exist(ssh_dir: &Path) -> bool {
    const STANDARD_KEYS: &[&str] = &[
        "id_ed25519",
        "id_ed25519_sk",
        "id_rsa",
        "id_ecdsa",
        "id_ecdsa_sk",
    ];
    STANDARD_KEYS
        .iter()
        .any(|name| ssh_dir.join(name).is_file())
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn probe_ssh_readiness() -> SshReadiness {
    let identity_files_present = home_dir()
        .map(|home| ssh_identity_files_exist(&home.join(".ssh")))
        .unwrap_or(false);

    let agent_sock_present = std::env::var_os("SSH_AUTH_SOCK").is_some_and(|sock| !sock.is_empty());

    let mut agent_available = false;
    let mut detail = None;

    if agent_sock_present {
        if let Some(ssh_add) = find_external_tool("ssh-add") {
            let env = [("SSH_ASKPASS_REQUIRE", "never")];
            match capture_command(&ssh_add, &["-l"], None, SSH_PROBE_TIMEOUT, &env) {
                Ok(out) => {
                    // `ssh-add -l` exits 0 when identities are loaded, 1 when
                    // agent is reachable with no identities, 2 when unreachable.
                    if out.success {
                        agent_available = true;
                    } else if out.status_code == 1 {
                        detail = Some("SSH agent is running with no loaded identities".into());
                    } else {
                        detail = Some("SSH agent socket is set but unreachable".into());
                    }
                }
                Err(err) => {
                    detail = Some(err.into_message());
                }
            }
        }
    }

    let status = if agent_available {
        SshAuthStatus::AgentReady
    } else if identity_files_present {
        SshAuthStatus::KeysPresent
    } else if detail.is_some() {
        SshAuthStatus::Error
    } else {
        SshAuthStatus::Unconfigured
    };

    SshReadiness {
        status,
        agent_available,
        identity_files_present,
        detail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_gh_auth_status_distinguishes_ready_unauthenticated_and_error() {
        assert_eq!(
            classify_gh_auth_status_output(true, "Logged in to github.com", "").0,
            GithubAuthStatus::Ready
        );
        assert_eq!(
            classify_gh_auth_status_output(
                false,
                "",
                "You are not logged into any GitHub hosts. To log in, run: gh auth login"
            )
            .0,
            GithubAuthStatus::Unauthenticated
        );
        assert_eq!(
            classify_gh_auth_status_output(false, "", "token is invalid").0,
            GithubAuthStatus::Unauthenticated
        );
        assert_eq!(
            classify_gh_auth_status_output(
                false,
                "",
                "dial tcp: lookup api.github.com: no such host"
            )
            .0,
            GithubAuthStatus::Error
        );
    }

    #[test]
    fn ssh_identity_files_exist_detects_standard_keys_without_reading_them() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!ssh_identity_files_exist(dir.path()));
        std::fs::write(dir.path().join("id_ed25519"), b"").unwrap();
        assert!(ssh_identity_files_exist(dir.path()));
    }
}
