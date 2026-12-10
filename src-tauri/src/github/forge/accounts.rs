//! Persistent multi-forge host registry and OS keychain token manager.
//!
//! Replaces the legacy `WAYLODE_GITLAB_HOSTS` environment variable with an
//! app-config-backed [`ForgeAccountStore`] (`forge-accounts.json`) while
//! keeping tokens strictly in the OS Keychain / Secret Service / Windows
//! Credential Manager (zeroized in memory, never exposed to the webview).

use super::{keychain, validate_forge_token, validate_https_api_base, ForgeKind, ForgeRegistry};
use crate::insights::spend::{effective_config_dir, write_private_file_atomic};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

pub const FORGE_ACCOUNTS_FILE: &str = "forge-accounts.json";
const MAX_ACCOUNTS_FILE_BYTES: u64 = 128 * 1024;
const MAX_ACCOUNTS: usize = 64;

/// Persisted custom forge host definition (contains NO secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeHostConfig {
    pub id: String,
    pub kind: ForgeKind,
    pub label: String,
    pub host: String,
    pub api_base_url: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct ForgeAccountsFile {
    #[serde(default)]
    hosts: Vec<ForgeHostConfig>,
}

/// Safe view of a configured or built-in forge account sent to the Svelte webview.
/// Never contains plaintext tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeAccountView {
    pub id: String,
    pub kind: ForgeKind,
    pub label: String,
    pub host: String,
    pub api_base_url: String,
    pub has_token: bool,
    /// `"keychain"`, `"env"`, `"gh_cli"`, or `"none"`.
    pub token_source: String,
    pub built_in: bool,
}

/// Result of testing authentication against a configured forge host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeAuthTestResult {
    pub ok: bool,
    pub host: String,
    pub kind: ForgeKind,
    pub username: Option<String>,
    pub message: String,
}

/// Cross-platform forge host config + OS keychain token manager.
#[derive(Debug, Clone)]
pub struct ForgeAccountStore {
    path: PathBuf,
}

impl ForgeAccountStore {
    /// Opens the default store under Waylode's app config directory.
    pub fn default_store() -> Option<Self> {
        effective_config_dir().map(|dir| Self {
            path: dir.join(FORGE_ACCOUNTS_FILE),
        })
    }

    /// Opens a store at an explicit path (used by tests).
    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads all persisted custom forge hosts. Returns an empty list if absent.
    pub fn load_hosts(&self) -> Result<Vec<ForgeHostConfig>, CommandError> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let meta = std::fs::metadata(&self.path)
            .map_err(|e| CommandError::from(format!("Could not stat forge accounts: {e}")))?;
        if meta.len() > MAX_ACCOUNTS_FILE_BYTES {
            return Err(CommandError::from(
                "Forge accounts configuration file exceeds safety cap",
            ));
        }
        let raw = std::fs::read(&self.path)
            .map_err(|e| CommandError::from(format!("Could not read forge accounts: {e}")))?;
        let parsed: ForgeAccountsFile = serde_json::from_slice(&raw)
            .map_err(|e| CommandError::from(format!("Invalid forge accounts JSON: {e}")))?;
        Ok(parsed.hosts)
    }

    fn save_hosts(&self, hosts: &[ForgeHostConfig]) -> Result<(), CommandError> {
        let doc = ForgeAccountsFile {
            hosts: hosts.to_vec(),
        };
        let bytes = serde_json::to_vec_pretty(&doc)
            .map_err(|e| CommandError::from(format!("Could not serialize forge accounts: {e}")))?;
        write_private_file_atomic(&self.path, &bytes, "forge-accounts").map_err(CommandError::from)
    }

    /// Validates and normalizes a user-supplied host or HTTPS URL using [`validate_https_api_base`].
    /// Plaintext `http://`, loopback, private IP, link-local, and cloud metadata hosts are rejected.
    pub fn normalize_host_url(raw_url: &str) -> Result<(String, String), CommandError> {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Err(CommandError::from("Host URL cannot be empty"));
        }
        let candidate = if trimmed.contains("://") {
            trimmed.to_string()
        } else {
            format!("https://{trimmed}")
        };
        let parsed = validate_https_api_base(&candidate)?;
        let host = parsed
            .host_str()
            .ok_or_else(|| CommandError::from("Host URL must include a hostname"))?
            .to_ascii_lowercase();
        let origin = format!("https://{host}");
        Ok((host, origin))
    }

    /// Saves or updates a forge host definition and optionally stores its token in the OS keychain.
    pub fn save_account(
        &self,
        kind: ForgeKind,
        label: &str,
        host_url: &str,
        token: Option<Zeroizing<String>>,
    ) -> Result<ForgeAccountView, CommandError> {
        let (host, api_base_url) = Self::normalize_host_url(host_url)?;
        let clean_label = if label.trim().is_empty() {
            format!("{} ({host})", kind.label())
        } else {
            label.trim().chars().take(80).collect()
        };

        if let Some(ref secret) = token {
            let trimmed = secret.trim();
            if !trimmed.is_empty() {
                validate_forge_token(trimmed).map_err(CommandError::from)?;
                let clean_secret = Zeroizing::new(trimmed.to_string());
                keychain::store_secret(kind.keychain_service(), &host, &clean_secret)
                    .map_err(CommandError::from)?;
            }
        }

        let is_builtin = is_builtin_host(&host);
        if !is_builtin {
            let mut hosts = self.load_hosts()?;
            let id = format!("{}:{}", kind.as_str(), host);
            let entry = ForgeHostConfig {
                id,
                kind,
                label: clean_label.clone(),
                host: host.clone(),
                api_base_url: api_base_url.clone(),
            };
            if let Some(existing) = hosts
                .iter_mut()
                .find(|h| h.host.eq_ignore_ascii_case(&host))
            {
                *existing = entry;
            } else {
                if hosts.len() >= MAX_ACCOUNTS {
                    return Err(CommandError::from(format!(
                        "Maximum of {MAX_ACCOUNTS} custom forge hosts reached"
                    )));
                }
                hosts.push(entry);
            }
            self.save_hosts(&hosts)?;
        }

        let (has_token, token_source) = probe_token_status(kind, &host);
        Ok(ForgeAccountView {
            id: format!("{}:{}", kind.as_str(), host),
            kind,
            label: clean_label,
            host,
            api_base_url,
            has_token,
            token_source,
            built_in: is_builtin,
        })
    }

    /// Revokes the stored keychain token for `(kind, host)` while keeping the host entry.
    pub fn revoke_token(
        &self,
        kind: ForgeKind,
        host: &str,
    ) -> Result<ForgeAccountView, CommandError> {
        let clean_host = host.trim().to_ascii_lowercase();
        if clean_host.is_empty() {
            return Err(CommandError::from("Host cannot be empty"));
        }
        keychain::delete_secret(kind.keychain_service(), &clean_host)
            .map_err(CommandError::from)?;
        let accounts = self.list_accounts()?;
        if let Some(found) = accounts
            .into_iter()
            .find(|a| a.kind == kind && a.host.eq_ignore_ascii_case(&clean_host))
        {
            return Ok(found);
        }
        let (has_token, token_source) = probe_token_status(kind, &clean_host);
        Ok(ForgeAccountView {
            id: format!("{}:{}", kind.as_str(), clean_host),
            kind,
            label: format!("{} ({clean_host})", kind.label()),
            host: clean_host.clone(),
            api_base_url: format!("https://{clean_host}"),
            has_token,
            token_source,
            built_in: is_builtin_host(&clean_host),
        })
    }

    /// Removes a custom forge host from config and revokes any stored keychain token for it.
    pub fn remove_account(&self, host: &str) -> Result<(), CommandError> {
        let clean_host = host.trim().to_ascii_lowercase();
        if is_builtin_host(&clean_host) {
            return Err(CommandError::from(
                "Built-in forge hosts cannot be removed; revoke their token instead.",
            ));
        }
        let mut hosts = self.load_hosts()?;
        let removed: Vec<ForgeHostConfig> = hosts
            .iter()
            .filter(|h| h.host.eq_ignore_ascii_case(&clean_host))
            .cloned()
            .collect();
        hosts.retain(|h| !h.host.eq_ignore_ascii_case(&clean_host));
        for entry in removed {
            let _ = keychain::delete_secret(entry.kind.keychain_service(), &entry.host);
        }
        self.save_hosts(&hosts)
    }

    /// Lists all custom hosts plus built-in defaults (GitHub, GitLab, Bitbucket, Codeberg/Forgejo).
    pub fn list_accounts(&self) -> Result<Vec<ForgeAccountView>, CommandError> {
        let custom = self.load_hosts().unwrap_or_default();
        let mut out = Vec::new();

        for cfg in custom {
            let (has_token, token_source) = probe_token_status(cfg.kind, &cfg.host);
            out.push(ForgeAccountView {
                id: cfg.id,
                kind: cfg.kind,
                label: cfg.label,
                host: cfg.host,
                api_base_url: cfg.api_base_url,
                has_token,
                token_source,
                built_in: false,
            });
        }

        let builtins = [
            (ForgeKind::GitLab, "GitLab", "gitlab.com"),
            (ForgeKind::Bitbucket, "Bitbucket Cloud", "bitbucket.org"),
            (ForgeKind::Forgejo, "Codeberg (Forgejo)", "codeberg.org"),
            (ForgeKind::GitHub, "GitHub", "github.com"),
        ];
        for (kind, label, host) in builtins {
            if out.iter().any(|a| a.host.eq_ignore_ascii_case(host)) {
                continue;
            }
            let (has_token, token_source) = probe_token_status(kind, host);
            out.push(ForgeAccountView {
                id: format!("{}:{host}", kind.as_str()),
                kind,
                label: label.to_string(),
                host: host.to_string(),
                api_base_url: format!("https://{host}"),
                has_token,
                token_source,
                built_in: true,
            });
        }

        Ok(out)
    }

    /// Tests live authentication against the given forge host using the registered provider.
    pub fn test_account(
        kind: ForgeKind,
        host_url: &str,
    ) -> Result<ForgeAuthTestResult, CommandError> {
        let (host, _) = Self::normalize_host_url(host_url)?;
        let registry = ForgeRegistry::new();
        let provider = registry.provider(kind);
        match provider.verify_auth(&host) {
            Ok(username) => {
                let message = match &username {
                    Some(user) => format!("Authenticated to {host} as {user}"),
                    None => format!("Authenticated to {host}"),
                };
                Ok(ForgeAuthTestResult {
                    ok: true,
                    host,
                    kind,
                    username,
                    message,
                })
            }
            Err(err) => Ok(ForgeAuthTestResult {
                ok: false,
                host,
                kind,
                username: None,
                message: err.into_message(),
            }),
        }
    }
}

fn is_builtin_host(host: &str) -> bool {
    matches!(
        host.to_ascii_lowercase().as_str(),
        "github.com" | "gitlab.com" | "bitbucket.org" | "codeberg.org"
    )
}

fn probe_token_status(kind: ForgeKind, host: &str) -> (bool, String) {
    if keychain::has_secret(kind.keychain_service(), host) {
        return (true, "keychain".to_string());
    }
    let env_vars: &[&str] = match kind {
        ForgeKind::GitHub => &["GITHUB_TOKEN", "GH_TOKEN"],
        ForgeKind::GitLab => &["GITLAB_TOKEN", "GL_TOKEN"],
        ForgeKind::Bitbucket => &["BITBUCKET_TOKEN", "BITBUCKET_APP_PASSWORD"],
        ForgeKind::Gitea => &["GITEA_TOKEN"],
        ForgeKind::Forgejo => &["FORGEJO_TOKEN", "CODEBERG_TOKEN", "GITEA_TOKEN"],
    };
    // GitLab ambient tokens are only ever sent to trusted hosts (see
    // `GitLabProvider::auth_token`), so only report them as available there.
    let env_allowed = kind != ForgeKind::GitLab
        || super::is_trusted_gitlab_host(host, &super::configured_self_hosted_gitlab_hosts());
    for var in env_vars.iter().filter(|_| env_allowed) {
        if let Ok(val) = std::env::var(var) {
            if validate_forge_token(&val).is_ok() {
                return (true, "env".to_string());
            }
        }
    }
    if kind == ForgeKind::GitHub {
        let probe = crate::github::probe_gh_cli();
        if crate::github::gh_unavailable_reason(&probe).is_none() {
            return (true, "gh_cli".to_string());
        }
    }
    (false, "none".to_string())
}

/// Loads all configured custom forge hosts from the default [`ForgeAccountStore`],
/// plus any legacy `WAYLODE_GITLAB_HOSTS` entries for backward compatibility.
pub fn configured_custom_forge_hosts() -> Vec<ForgeHostConfig> {
    let mut hosts = ForgeAccountStore::default_store()
        .and_then(|store| store.load_hosts().ok())
        .unwrap_or_default();

    for legacy_host in super::configured_self_hosted_gitlab_hosts() {
        if !hosts
            .iter()
            .any(|h| h.host.eq_ignore_ascii_case(&legacy_host))
        {
            hosts.push(ForgeHostConfig {
                id: format!("git_lab:{legacy_host}"),
                kind: ForgeKind::GitLab,
                label: format!("GitLab ({legacy_host})"),
                api_base_url: format!("https://{legacy_host}"),
                host: legacy_host,
            });
        }
    }

    hosts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_host_url_enforces_https_and_ssrf_rules() {
        let (host, origin) =
            ForgeAccountStore::normalize_host_url("https://git.company.com/org/repo").unwrap();
        assert_eq!(host, "git.company.com");
        assert_eq!(origin, "https://git.company.com");

        let (host2, origin2) = ForgeAccountStore::normalize_host_url("codeberg.org").unwrap();
        assert_eq!(host2, "codeberg.org");
        assert_eq!(origin2, "https://codeberg.org");

        assert!(ForgeAccountStore::normalize_host_url("http://git.company.com").is_err());
        assert!(ForgeAccountStore::normalize_host_url("https://127.0.0.1").is_err());
        assert!(ForgeAccountStore::normalize_host_url("https://10.0.0.1").is_err());
        assert!(ForgeAccountStore::normalize_host_url("https://169.254.169.254").is_err());
        assert!(ForgeAccountStore::normalize_host_url("https://localhost").is_err());
    }

    #[test]
    fn store_persists_and_removes_custom_hosts_without_exposing_tokens() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = ForgeAccountStore::at(dir.path().join("forge-accounts.json"));

        let saved = store
            .save_account(
                ForgeKind::Forgejo,
                "Internal Forgejo",
                "https://forgejo.example.com",
                None,
            )
            .unwrap();
        assert_eq!(saved.kind, ForgeKind::Forgejo);
        assert_eq!(saved.host, "forgejo.example.com");
        assert!(!saved.built_in);

        let all = store.list_accounts().unwrap();
        assert!(all.iter().any(|a| a.host == "forgejo.example.com"));
        assert!(all.iter().any(|a| a.host == "codeberg.org" && a.built_in));
        assert!(all.iter().any(|a| a.host == "github.com" && a.built_in));

        store.remove_account("forgejo.example.com").unwrap();
        let remaining = store.load_hosts().unwrap();
        assert!(remaining.is_empty());

        // Built-in hosts cannot be deleted.
        assert!(store.remove_account("github.com").is_err());
    }
}
