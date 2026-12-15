//! Scoped Git commit-signing configuration, non-interactive local GPG/SSH key
//! discovery, and signing readiness verification.
//!
//! Security & UX invariants:
//! - Never persist private keys, passphrases, or decrypted key material.
//! - Every key discovery probe uses strict short timeouts and non-interactive
//!   flags (`--batch`, `--no-tty`, `GIT_TERMINAL_PROMPT=0`) so pinentry or
//!   missing binaries can never hang the UI.
//! - Every mutating `git config` write is validated and judged by `guard(...)`
//!   under `repo_mutation_lock`.

use crate::engine::git_cli::{git_text, validate_repo};
use crate::engine::git_writer::{repo_mutation_lock, IdentityScope};
use crate::engine::process::{capture_command, find_external_tool};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_SSH_PUB_BYTES: u64 = 16 * 1024;
const MAX_KEYS: usize = 100;

/// Supported Git `gpg.format` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SigningFormat {
    Openpgp,
    Ssh,
    X509,
}

impl SigningFormat {
    pub fn as_git_value(self) -> &'static str {
        match self {
            Self::Openpgp => "openpgp",
            Self::Ssh => "ssh",
            Self::X509 => "x509",
        }
    }

    pub fn from_git_value(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ssh" => Self::Ssh,
            "x509" => Self::X509,
            _ => Self::Openpgp,
        }
    }
}

/// Effective and scoped Git commit-signing configuration for a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitSigningConfig {
    pub enabled: bool,
    pub format: SigningFormat,
    pub signing_key: Option<String>,
    pub allowed_signers_file: Option<String>,
    pub local_enabled: Option<bool>,
    pub local_format: Option<SigningFormat>,
    pub local_signing_key: Option<String>,
    pub global_enabled: Option<bool>,
    pub global_format: Option<SigningFormat>,
    pub global_signing_key: Option<String>,
}

/// Request payload to update Git signing configuration at local or global scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitSigningConfigUpdate {
    pub scope: IdentityScope,
    pub enabled: bool,
    pub format: SigningFormat,
    pub signing_key: Option<String>,
}

/// One discovered local public/secret-ref signing key (never contains private key bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningKeyInfo {
    pub format: SigningFormat,
    /// Value suitable for `user.signingkey` (GPG fingerprint/key ID or SSH pubkey path / key literal).
    pub key_id: String,
    /// Human-readable label (UID or filename/comment).
    pub label: String,
    /// Secondary detail (short fingerprint, algorithm, or source).
    pub detail: String,
    /// Origin: `"gpg"`, `"ssh_file"`, or `"ssh_agent"`.
    pub source: String,
}

/// Result of non-interactive local key discovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningKeyInventory {
    pub keys: Vec<SigningKeyInfo>,
    pub gpg_available: bool,
    pub ssh_keygen_available: bool,
    pub warnings: Vec<String>,
}

/// Non-destructive readiness check for the repository's active signing config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningReadinessReport {
    pub ready: bool,
    pub format: SigningFormat,
    pub signing_key: Option<String>,
    pub summary: String,
    pub checks: Vec<String>,
}

fn read_config_opt(repo: &Path, extra: &[&str], key: &str) -> Option<String> {
    let mut args = vec!["config"];
    args.extend_from_slice(extra);
    args.push("--get");
    args.push(key);
    git_text(repo, &args)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_git_bool(raw: Option<String>) -> Option<bool> {
    match raw?.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// Reads effective, local, and global commit signing config for `repo_path`.
pub fn read_signing_config(repo_path: &str) -> Result<GitSigningConfig, CommandError> {
    let repo = validate_repo(repo_path)?;
    read_signing_config_in(&repo)
}

pub fn read_signing_config_in(repo: &Path) -> Result<GitSigningConfig, CommandError> {
    let enabled = parse_git_bool(read_config_opt(repo, &[], "commit.gpgsign")).unwrap_or(false);
    let format = read_config_opt(repo, &[], "gpg.format")
        .map(|v| SigningFormat::from_git_value(&v))
        .unwrap_or(SigningFormat::Openpgp);
    let signing_key = read_config_opt(repo, &[], "user.signingkey");
    let allowed_signers_file = read_config_opt(repo, &[], "gpg.ssh.allowedSignersFile");

    let local_enabled = parse_git_bool(read_config_opt(repo, &["--local"], "commit.gpgsign"));
    let local_format = read_config_opt(repo, &["--local"], "gpg.format")
        .map(|v| SigningFormat::from_git_value(&v));
    let local_signing_key = read_config_opt(repo, &["--local"], "user.signingkey");

    let global_enabled = parse_git_bool(read_config_opt(repo, &["--global"], "commit.gpgsign"));
    let global_format = read_config_opt(repo, &["--global"], "gpg.format")
        .map(|v| SigningFormat::from_git_value(&v));
    let global_signing_key = read_config_opt(repo, &["--global"], "user.signingkey");

    Ok(GitSigningConfig {
        enabled,
        format,
        signing_key,
        allowed_signers_file,
        local_enabled,
        local_format,
        local_signing_key,
        global_enabled,
        global_format,
        global_signing_key,
    })
}

/// Validates a signing key identifier or public key path before writing to git config.
pub fn validate_signing_key(key: &str) -> Result<String, CommandError> {
    let trimmed = key.trim();
    if trimmed.len() > 2048 || trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
        return Err("Signing key contains invalid characters".into());
    }
    if trimmed.starts_with('-') {
        return Err("Signing key must not start with '-'".into());
    }
    Ok(trimmed.to_string())
}

/// Builds the exact sequence of `git config` argvs that [`set_signing_config_with`]
/// will execute, so the policy gate judges every command line verbatim.
pub fn set_signing_config_argvs(
    update: &GitSigningConfigUpdate,
) -> Result<Vec<Vec<String>>, CommandError> {
    let scope_flag = update.scope.flag().to_string();
    let mut argvs = vec![
        vec![
            "git".into(),
            "config".into(),
            scope_flag.clone(),
            "commit.gpgsign".into(),
            if update.enabled { "true" } else { "false" }.into(),
        ],
        vec![
            "git".into(),
            "config".into(),
            scope_flag.clone(),
            "gpg.format".into(),
            update.format.as_git_value().into(),
        ],
    ];

    if let Some(raw_key) = update.signing_key.as_deref() {
        let key = validate_signing_key(raw_key)?;
        if !key.is_empty() {
            argvs.push(vec![
                "git".into(),
                "config".into(),
                scope_flag,
                "user.signingkey".into(),
                key,
            ]);
        }
    }
    Ok(argvs)
}

/// Applies a scoped signing config update under `repo_mutation_lock`, judging
/// every `git config` argv line first.
pub fn set_signing_config_with<J, V>(
    repo_path: &str,
    update: &GitSigningConfigUpdate,
    mut judge: J,
) -> Result<(Vec<V>, GitSigningConfig), CommandError>
where
    J: FnMut(&[&str]) -> Result<V, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    let argvs = set_signing_config_argvs(update)?;
    let lock = repo_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let mut verdicts = Vec::with_capacity(argvs.len());
    for argv in &argvs {
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        verdicts.push(judge(&refs)?);
    }
    for argv in &argvs {
        let args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
        git_text(&repo, &args)?;
    }
    let config = read_signing_config_in(&repo)?;
    Ok((verdicts, config))
}

/// Parses `gpg --batch --no-tty --list-secret-keys --with-colons` output into
/// discovered GPG signing keys.
pub fn parse_gpg_colons(raw: &str) -> Vec<SigningKeyInfo> {
    let mut keys = Vec::new();
    let mut current_key_id: Option<String> = None;
    let mut current_fpr: Option<String> = None;
    let mut current_uid: Option<String> = None;
    let mut current_algo: Option<String> = None;

    let flush = |keys: &mut Vec<SigningKeyInfo>,
                 key_id: &mut Option<String>,
                 fpr: &mut Option<String>,
                 uid: &mut Option<String>,
                 algo: &mut Option<String>| {
        if let Some(id) = fpr.take().or_else(|| key_id.take()) {
            let short = if id.len() > 16 {
                id[id.len() - 16..].to_string()
            } else {
                id.clone()
            };
            let label = uid.take().unwrap_or_else(|| short.clone());
            let detail = match algo.take() {
                Some(bits) if !bits.is_empty() => format!("{short} · {bits}"),
                _ => short,
            };
            keys.push(SigningKeyInfo {
                format: SigningFormat::Openpgp,
                key_id: id,
                label,
                detail,
                source: "gpg".to_string(),
            });
        }
        *key_id = None;
        *fpr = None;
        *uid = None;
        *algo = None;
    };

    for line in raw.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        let Some(&record_type) = fields.first() else {
            continue;
        };
        match record_type {
            "sec" => {
                flush(
                    &mut keys,
                    &mut current_key_id,
                    &mut current_fpr,
                    &mut current_uid,
                    &mut current_algo,
                );
                let validity = fields.get(1).copied().unwrap_or("");
                if matches!(validity, "r" | "e" | "d") {
                    // Skip revoked, expired, or disabled keys.
                    continue;
                }
                let bits = fields.get(2).copied().unwrap_or("").trim();
                let key_id = fields.get(4).copied().unwrap_or("").trim();
                if !key_id.is_empty() {
                    current_key_id = Some(key_id.to_string());
                    current_algo = (!bits.is_empty()).then(|| format!("{bits}-bit"));
                }
            }
            "fpr" => {
                if current_key_id.is_some() && current_fpr.is_none() {
                    if let Some(fpr) = fields.get(9).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                        current_fpr = Some(fpr.to_string());
                    }
                }
            }
            "uid" => {
                if current_key_id.is_some() && current_uid.is_none() {
                    let validity = fields.get(1).copied().unwrap_or("");
                    if !matches!(validity, "r" | "e" | "d") {
                        if let Some(uid) = fields.get(9).map(|s| s.trim()).filter(|s| !s.is_empty())
                        {
                            current_uid = Some(uid.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
        if keys.len() >= MAX_KEYS {
            break;
        }
    }
    if keys.len() < MAX_KEYS {
        flush(
            &mut keys,
            &mut current_key_id,
            &mut current_fpr,
            &mut current_uid,
            &mut current_algo,
        );
    }
    keys
}

/// Parses a single OpenSSH public key line (`<type> <base64> [comment]`).
pub fn parse_ssh_public_key_line(
    line: &str,
    path_display: Option<&str>,
    source: &str,
) -> Option<SigningKeyInfo> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let mut parts = trimmed.split_whitespace();
    let key_type = parts.next()?;
    if !key_type.starts_with("ssh-")
        && !key_type.starts_with("ecdsa-")
        && !key_type.starts_with("sk-")
    {
        return None;
    }
    let key_blob = parts.next()?;
    if key_blob.len() < 16 {
        return None;
    }
    let comment = parts.collect::<Vec<_>>().join(" ");
    let preview: String = key_blob.chars().take(12).collect();
    let key_id = match path_display {
        Some(p) => p.to_string(),
        None => format!("key::{key_type} {key_blob}"),
    };
    let label = match (path_display, comment.is_empty()) {
        (Some(p), false) => {
            let file_name = Path::new(p)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(p);
            format!("{file_name} ({comment})")
        }
        (Some(p), true) => Path::new(p)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(p)
            .to_string(),
        (None, false) => comment,
        (None, true) => format!("{key_type} {preview}…"),
    };
    let detail = format!("{key_type} · {preview}…");
    Some(SigningKeyInfo {
        format: SigningFormat::Ssh,
        key_id,
        label,
        detail,
        source: source.to_string(),
    })
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn discover_ssh_pub_files(ssh_dir: &Path) -> Vec<SigningKeyInfo> {
    let Ok(entries) = std::fs::read_dir(ssh_dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pub"))
        })
        .collect();
    paths.sort();

    let mut keys = Vec::new();
    for path in paths.into_iter().take(MAX_KEYS) {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_SSH_PUB_BYTES {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let display = path.to_string_lossy().into_owned();
        if let Some(first_line) = content.lines().find(|l| !l.trim().is_empty()) {
            if let Some(info) = parse_ssh_public_key_line(first_line, Some(&display), "ssh_file") {
                keys.push(info);
            }
        }
    }
    keys
}

/// Discovers local GPG secret key references and SSH public keys using strict
/// short timeouts and non-interactive flags. Never reads or stores private keys.
pub fn list_signing_keys() -> SigningKeyInventory {
    let mut keys = Vec::new();
    let mut warnings = Vec::new();
    let mut seen_ids = HashSet::new();

    let gpg_available = find_external_tool("gpg").is_some();
    if gpg_available {
        match capture_command(
            "gpg",
            &["--batch", "--no-tty", "--list-secret-keys", "--with-colons"],
            None,
            PROBE_TIMEOUT,
            &[("GIT_TERMINAL_PROMPT", "0"), ("GPG_TTY", "")],
        ) {
            Ok(out) if out.success => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                for key in parse_gpg_colons(&stdout) {
                    if seen_ids.insert(key.key_id.clone()) {
                        keys.push(key);
                    }
                }
            }
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                if !err.is_empty() {
                    warnings.push(format!("GPG probe returned non-zero: {err}"));
                }
            }
            Err(err) => {
                warnings.push(format!("GPG key discovery skipped: {}", err.into_message()));
            }
        }
    }

    if let Some(home) = user_home_dir() {
        for key in discover_ssh_pub_files(&home.join(".ssh")) {
            if seen_ids.insert(key.key_id.clone()) && keys.len() < MAX_KEYS {
                keys.push(key);
            }
        }
    }

    let ssh_keygen_available = find_external_tool("ssh-keygen").is_some();
    if find_external_tool("ssh-add").is_some() && keys.len() < MAX_KEYS {
        if let Ok(out) = capture_command(
            "ssh-add",
            &["-L"],
            None,
            PROBE_TIMEOUT,
            &[
                ("GIT_TERMINAL_PROMPT", "0"),
                ("SSH_ASKPASS_REQUIRE", "never"),
            ],
        ) {
            if out.success {
                let stdout = String::from_utf8_lossy(&out.stdout);
                for line in stdout.lines() {
                    if keys.len() >= MAX_KEYS {
                        break;
                    }
                    if let Some(key) = parse_ssh_public_key_line(line, None, "ssh_agent") {
                        if seen_ids.insert(key.key_id.clone()) {
                            keys.push(key);
                        }
                    }
                }
            }
        }
    }

    SigningKeyInventory {
        keys,
        gpg_available,
        ssh_keygen_available,
        warnings,
    }
}

/// Runs a non-destructive readiness check against the repository's current
/// signing configuration.
pub fn test_signing_readiness(repo_path: &str) -> Result<SigningReadinessReport, CommandError> {
    let config = read_signing_config(repo_path)?;
    let mut checks = Vec::new();
    let mut ready = true;

    let key = config.signing_key.clone();
    match &key {
        Some(k) if !k.trim().is_empty() => {
            checks.push(format!("Signing key configured: {k}"));
        }
        _ => {
            ready = false;
            checks.push("No user.signingkey is configured.".to_string());
        }
    }

    match config.format {
        SigningFormat::Openpgp => {
            if find_external_tool("gpg").is_some() {
                checks.push("gpg binary found on PATH.".to_string());
                if let Some(ref k) = key {
                    match capture_command(
                        "gpg",
                        &[
                            "--batch",
                            "--no-tty",
                            "--list-secret-keys",
                            "--with-colons",
                            k,
                        ],
                        None,
                        PROBE_TIMEOUT,
                        &[("GIT_TERMINAL_PROMPT", "0"), ("GPG_TTY", "")],
                    ) {
                        Ok(out) if out.success => {
                            let found = parse_gpg_colons(&String::from_utf8_lossy(&out.stdout));
                            if found.is_empty() {
                                ready = false;
                                checks.push(
                                    "Configured GPG secret key was not found in keyring."
                                        .to_string(),
                                );
                            } else {
                                checks.push(
                                    "Configured GPG secret key is present in keyring.".to_string(),
                                );
                            }
                        }
                        Ok(_) => {
                            ready = false;
                            checks.push(
                                "Configured GPG secret key could not be verified.".to_string(),
                            );
                        }
                        Err(err) => {
                            ready = false;
                            checks.push(format!("GPG check failed: {}", err.into_message()));
                        }
                    }
                }
            } else {
                ready = false;
                checks.push("gpg binary was not found on PATH.".to_string());
            }
        }
        SigningFormat::Ssh => {
            if find_external_tool("ssh-keygen").is_some() {
                checks.push("ssh-keygen binary found on PATH.".to_string());
            } else {
                ready = false;
                checks.push("ssh-keygen binary was not found on PATH.".to_string());
            }
            if let Some(ref k) = key {
                if !k.starts_with("key::") {
                    let expanded = if let Some(rest) = k.strip_prefix("~/") {
                        user_home_dir().map(|h| h.join(rest))
                    } else {
                        Some(PathBuf::from(k))
                    };
                    if let Some(p) = expanded {
                        if p.is_file() {
                            checks.push("SSH public key file exists on disk.".to_string());
                        } else {
                            ready = false;
                            checks
                                .push("Configured SSH public key file does not exist.".to_string());
                        }
                    }
                } else {
                    checks.push("Inline SSH public key literal configured.".to_string());
                }
            }
        }
        SigningFormat::X509 => {
            if find_external_tool("gpgsm").is_some() {
                checks.push("gpgsm binary found on PATH.".to_string());
            } else {
                ready = false;
                checks.push("gpgsm binary was not found on PATH.".to_string());
            }
        }
    }

    let summary = if ready {
        format!(
            "Ready to sign commits with {}.",
            config.format.as_git_value().to_uppercase()
        )
    } else {
        "Signing setup is incomplete. Review the checks below.".to_string()
    };

    Ok(SigningReadinessReport {
        ready,
        format: config.format,
        signing_key: key,
        summary,
        checks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gpg_with_colons_and_skips_revoked_or_expired() {
        let raw = "\
sec:u:4096:1:AABBCCDDEEFF0011:1700000000:::u:::scESC::::::23::0:
fpr:::::::::11223344556677889900AABBCCDDEEFF00112233:
uid:u::::1700000000::HASH::Ada Lovelace <ada@example.org>::::::::::0:
sec:r:2048:1:DEAD0000BEEF0000:1600000000:::r:::sc::::::23::0:
fpr:::::::::00000000000000000000DEAD0000BEEF00001111:
uid:r::::1600000000::HASH::Revoked User <revoked@example.org>::::::::::0:
";
        let keys = parse_gpg_colons(raw);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].format, SigningFormat::Openpgp);
        assert_eq!(keys[0].key_id, "11223344556677889900AABBCCDDEEFF00112233");
        assert_eq!(keys[0].label, "Ada Lovelace <ada@example.org>");
        assert_eq!(keys[0].source, "gpg");
    }

    #[test]
    fn parses_ssh_public_key_lines() {
        let line = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKeyMaterial1234567890 ada@workstation";
        let file_key =
            parse_ssh_public_key_line(line, Some("/home/ada/.ssh/id_ed25519.pub"), "ssh_file")
                .expect("should parse ssh pub key");
        assert_eq!(file_key.format, SigningFormat::Ssh);
        assert_eq!(file_key.key_id, "/home/ada/.ssh/id_ed25519.pub");
        assert_eq!(file_key.label, "id_ed25519.pub (ada@workstation)");
        assert_eq!(file_key.source, "ssh_file");

        let agent_key =
            parse_ssh_public_key_line(line, None, "ssh_agent").expect("should parse ssh-agent key");
        assert!(agent_key.key_id.starts_with("key::ssh-ed25519 "));
        assert_eq!(agent_key.label, "ada@workstation");

        assert!(parse_ssh_public_key_line("# comment", None, "ssh_file").is_none());
        assert!(parse_ssh_public_key_line("not-a-key abc", None, "ssh_file").is_none());
    }

    #[test]
    fn builds_scoped_signing_config_argvs_and_rejects_bad_keys() {
        let update = GitSigningConfigUpdate {
            scope: IdentityScope::Repo,
            enabled: true,
            format: SigningFormat::Ssh,
            signing_key: Some("~/.ssh/id_ed25519.pub".into()),
        };
        let argvs = set_signing_config_argvs(&update).unwrap();
        assert_eq!(
            argvs,
            vec![
                vec!["git", "config", "--local", "commit.gpgsign", "true"],
                vec!["git", "config", "--local", "gpg.format", "ssh"],
                vec![
                    "git",
                    "config",
                    "--local",
                    "user.signingkey",
                    "~/.ssh/id_ed25519.pub"
                ],
            ]
        );

        let bad = GitSigningConfigUpdate {
            scope: IdentityScope::Global,
            enabled: true,
            format: SigningFormat::Openpgp,
            signing_key: Some("--evil".into()),
        };
        assert!(set_signing_config_argvs(&bad).is_err());
    }
}
