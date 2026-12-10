//! External `TaskSource` abstraction, sanitization, deduplication, and
//! 100% sign-in-free local / BYOK provider adapters (`GitHubIssuesSource`,
//! `JiraAdapter`, `LinearAdapter`, `TrelloAdapter`).
//!
//! Security & boundary invariants (Waylode Primary):
//! - Zero sign-in or Labs paywall gating (`requires_sign_in: false`).
//! - All external text is sanitized (control/bidi/tag chars stripped +
//!   `dc_redact::redact_secrets`) and URLs pass SSRF validation (`https://` only).

pub mod commands;
pub mod github;
pub mod jira;
pub mod linear;
pub mod outbox_worker;
pub mod trello;

use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use url::{Host, Url};

const EXTERNAL_SOURCES_CONFIG_FILE: &str = "external-sources.json";
const MAX_EXTERNAL_SOURCES_BYTES: u64 = 64 * 1024;
const MAX_TITLE_CHARS: usize = 240;
const MAX_SNIPPET_CHARS: usize = 280;
const MAX_SAFE_LINK_BYTES: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskSourceKind {
    Local,
    Github,
    Jira,
    Linear,
    Trello,
    Email,
    Shared,
}

impl TaskSourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Github => "github",
            Self::Jira => "jira",
            Self::Linear => "linear",
            Self::Trello => "trello",
            Self::Email => "email",
            Self::Shared => "shared",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local" => Some(Self::Local),
            "github" => Some(Self::Github),
            "jira" => Some(Self::Jira),
            "linear" => Some(Self::Linear),
            "trello" => Some(Self::Trello),
            "email" => Some(Self::Email),
            "shared" => Some(Self::Shared),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceAvailability {
    Ready,
    NeedsSetup { reason: String },
    Disabled { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceCursor {
    pub source_kind: String,
    pub account_id: String,
    pub cursor: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskFilter {
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub since_cursor: Option<SourceCursor>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NormalizedExternalTask {
    pub external_id: String,
    pub source_kind: TaskSourceKind,
    pub dedup_key: String,
    pub title_clean: String,
    pub snippet_clean: String,
    pub state: String,
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    pub updated_at: String,
    pub provenance: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceSyncReport {
    pub source_kind: TaskSourceKind,
    pub account_id: String,
    pub fetched: usize,
    pub imported: usize,
    pub skipped_existing: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<SourceCursor>,
    pub tasks: Vec<NormalizedExternalTask>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskSourceError {
    Disabled(String),
    NeedsSetup(String),
    InvalidFilter(String),
    InvalidConfig(String),
    Transport(String),
    Store(String),
}

impl std::fmt::Display for TaskSourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disabled(msg) => write!(f, "source disabled: {msg}"),
            Self::NeedsSetup(msg) => write!(f, "needs setup: {msg}"),
            Self::InvalidFilter(msg) => write!(f, "invalid filter: {msg}"),
            Self::InvalidConfig(msg) => write!(f, "invalid config: {msg}"),
            Self::Transport(msg) => write!(f, "transport error: {msg}"),
            Self::Store(msg) => write!(f, "store error: {msg}"),
        }
    }
}

impl std::error::Error for TaskSourceError {}

impl From<TaskSourceError> for CommandError {
    fn from(value: TaskSourceError) -> Self {
        CommandError::from(value.to_string())
    }
}

pub trait TaskSource {
    fn kind(&self) -> TaskSourceKind;

    fn availability(&self, config_dir: Option<&Path>) -> SourceAvailability;

    fn fetch_tasks(
        &self,
        repo_path: &str,
        filter: &TaskFilter,
        config_dir: Option<&Path>,
    ) -> Result<SourceSyncReport, TaskSourceError>;
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExternalSourcesConfigFile {
    #[serde(default)]
    pub github: Option<github::GitHubSourceConfig>,
    #[serde(default)]
    pub jira: Option<jira::JiraSourceConfig>,
    #[serde(default)]
    pub linear: Option<linear::LinearSourceConfig>,
    #[serde(default)]
    pub trello: Option<trello::TrelloSourceConfig>,
    #[serde(default)]
    pub cursors: BTreeMap<String, SourceCursor>,
}

impl ExternalSourcesConfigFile {
    pub fn validate(&self) -> Result<(), TaskSourceError> {
        if let Some(ref jira) = self.jira {
            if jira.configured || !jira.base_url.trim().is_empty() {
                jira.validate()?;
            }
        }
        if let Some(ref linear) = self.linear {
            if linear.configured || !linear.account_id.trim().is_empty() {
                linear.validate()?;
            }
        }
        if let Some(ref trello) = self.trello {
            if trello.configured || !trello.board_id.trim().is_empty() {
                trello.validate()?;
            }
        }
        Ok(())
    }
}

/// Atomically writes `external-sources.json` (non-secret metadata + incremental
/// sync cursors only — API tokens MUST NEVER be stored here).
pub(crate) fn save_external_sources_config(
    config_dir: &Path,
    cfg: &ExternalSourcesConfigFile,
) -> Result<(), TaskSourceError> {
    cfg.validate()?;
    std::fs::create_dir_all(config_dir).map_err(|err| {
        TaskSourceError::InvalidConfig(format!(
            "could not create config dir {}: {err}",
            config_dir.display()
        ))
    })?;
    let serialized = serde_json::to_vec_pretty(cfg).map_err(|err| {
        TaskSourceError::InvalidConfig(format!("could not serialize external sources: {err}"))
    })?;
    if serialized.len() as u64 > MAX_EXTERNAL_SOURCES_BYTES {
        return Err(TaskSourceError::InvalidConfig(format!(
            "external-sources.json exceeds {MAX_EXTERNAL_SOURCES_BYTES} bytes"
        )));
    }
    let target = config_dir.join(EXTERNAL_SOURCES_CONFIG_FILE);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp = config_dir.join(format!(
        ".{EXTERNAL_SOURCES_CONFIG_FILE}.{}.{}.tmp",
        std::process::id(),
        nanos
    ));
    let mut file = {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(&tmp).map_err(|err| {
            TaskSourceError::InvalidConfig(format!(
                "could not create temp config {}: {err}",
                tmp.display()
            ))
        })?
    };
    if let Err(err) = file.write_all(&serialized).and_then(|()| file.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(TaskSourceError::InvalidConfig(format!(
            "could not write {}: {err}",
            tmp.display()
        )));
    }
    drop(file);
    std::fs::rename(&tmp, &target).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        TaskSourceError::InvalidConfig(format!(
            "could not atomically replace {}: {err}",
            target.display()
        ))
    })
}

pub(crate) fn load_external_sources_config(
    config_dir: Option<&Path>,
) -> Result<Option<ExternalSourcesConfigFile>, TaskSourceError> {
    let Some(dir) = config_dir else {
        return Ok(None);
    };
    let path = dir.join(EXTERNAL_SOURCES_CONFIG_FILE);
    let file = match File::open(&path) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(TaskSourceError::InvalidConfig(format!(
                "could not open {}: {err}",
                path.display()
            )));
        }
    };
    let mut buf = Vec::new();
    file.take(MAX_EXTERNAL_SOURCES_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|err| {
            TaskSourceError::InvalidConfig(format!("could not read {}: {err}", path.display()))
        })?;
    if buf.len() as u64 > MAX_EXTERNAL_SOURCES_BYTES {
        return Err(TaskSourceError::InvalidConfig(format!(
            "{} exceeds {MAX_EXTERNAL_SOURCES_BYTES} bytes",
            path.display()
        )));
    }
    let parsed: ExternalSourcesConfigFile = serde_json::from_slice(&buf).map_err(|err| {
        TaskSourceError::InvalidConfig(format!("{} is invalid JSON: {err}", path.display()))
    })?;
    Ok(Some(parsed))
}

pub fn has_configured_external_source(config_dir: Option<&Path>) -> bool {
    let Ok(Some(cfg)) = load_external_sources_config(config_dir) else {
        return false;
    };
    cfg.jira.as_ref().is_some_and(|j| j.is_ready_to_connect())
        || cfg.linear.as_ref().is_some_and(|l| l.is_ready_to_connect())
        || cfg.trello.as_ref().is_some_and(|t| t.is_ready_to_connect())
}

pub(crate) fn unix_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn is_unsafe_control_or_bidi(ch: char, allow_newlines: bool) -> bool {
    if matches!(
        ch,
        '\u{200E}'
            | '\u{200F}'
            | '\u{061C}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{200B}'..='\u{200D}'
            | '\u{FEFF}'
            | '\u{E0001}'..='\u{E007F}'
    ) {
        return true;
    }
    if allow_newlines && ch == '\n' {
        return false;
    }
    ch.is_control()
}

pub fn sanitize_external_text(raw: &str, allow_newlines: bool, max_chars: usize) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(max_chars));
    for ch in raw.chars() {
        if is_unsafe_control_or_bidi(ch, allow_newlines) {
            if !allow_newlines && matches!(ch, '\r' | '\n' | '\t') && !cleaned.ends_with(' ') {
                cleaned.push(' ');
            }
            continue;
        }
        cleaned.push(ch);
    }
    let redacted = dc_redact::redact_secrets(cleaned.trim());
    redacted
        .chars()
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn sanitize_title(raw: &str) -> String {
    sanitize_external_text(raw, false, MAX_TITLE_CHARS)
}

pub fn sanitize_snippet(raw: &str) -> String {
    sanitize_external_text(raw, false, MAX_SNIPPET_CHARS)
}

pub fn compute_dedup_key(source_kind: TaskSourceKind, scope: &str, external_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(source_kind.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(scope.trim().as_bytes());
    hasher.update(b"\0");
    hasher.update(external_id.trim().as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub(crate) fn is_private_or_loopback_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (octets[0] == 100 && (octets[1] & 0b1100_0000) == 0b0100_0000)
        || (octets[0] == 198 && (octets[1] & 0xfe) == 18)
        || octets[0] >= 240
}

pub(crate) fn is_private_or_reserved_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_private_or_loopback_v4(v4);
    }
    let segs = ip.segments();
    // SIIT IPv4-translated `::ffff:0:a.b.c.d`
    if segs[0] == 0
        && segs[1] == 0
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0xffff
        && segs[5] == 0
    {
        let v4 = Ipv4Addr::new(
            (segs[6] >> 8) as u8,
            segs[6] as u8,
            (segs[7] >> 8) as u8,
            segs[7] as u8,
        );
        return is_private_or_loopback_v4(v4);
    }
    if segs[0] == 0x2002 {
        let v4 = Ipv4Addr::new(
            (segs[1] >> 8) as u8,
            segs[1] as u8,
            (segs[2] >> 8) as u8,
            segs[2] as u8,
        );
        return is_private_or_loopback_v4(v4);
    }
    if segs[0] == 0x2001 && segs[1] == 0x0000 {
        return true;
    }
    if (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0 && segs[3] == 0)
        || (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 1)
    {
        return true;
    }
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (segs[0] & 0xfe00) == 0xfc00
        || (segs[0] & 0xffc0) == 0xfe80
}

pub fn validate_safe_https_url(raw: &str) -> Result<String, TaskSourceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SAFE_LINK_BYTES {
        return Err(TaskSourceError::InvalidConfig(
            "HTTPS URL must be non-empty and at most 2048 bytes.".into(),
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| TaskSourceError::InvalidConfig("URL must be a valid https:// URL.".into()))?;
    if parsed.scheme() != "https" {
        return Err(TaskSourceError::InvalidConfig(format!(
            "Disallowed scheme {:?}; external adapter URLs require https://.",
            parsed.scheme()
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(TaskSourceError::InvalidConfig(
            "URLs with embedded credentials are not allowed.".into(),
        ));
    }
    match parsed.host() {
        Some(Host::Domain(domain)) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            if lower.is_empty()
                || lower == "localhost"
                || lower.ends_with(".localhost")
                || lower.ends_with(".local")
                || lower.ends_with(".internal")
            {
                return Err(TaskSourceError::InvalidConfig(
                    "Localhost or internal domains are not allowed for external task sources."
                        .into(),
                ));
            }
        }
        Some(Host::Ipv4(v4)) => {
            if is_private_or_loopback_v4(v4) {
                return Err(TaskSourceError::InvalidConfig(
                    "Private or reserved IPv4 addresses are not allowed.".into(),
                ));
            }
        }
        Some(Host::Ipv6(v6)) => {
            if is_private_or_reserved_v6(v6) {
                return Err(TaskSourceError::InvalidConfig(
                    "Private or reserved IPv6 addresses are not allowed.".into(),
                ));
            }
        }
        None => {
            return Err(TaskSourceError::InvalidConfig(
                "URL must specify a valid host.".into(),
            ));
        }
    }
    Ok(parsed.to_string())
}

pub fn sanitize_external_task_url(raw: &str) -> Option<String> {
    validate_safe_https_url(raw).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_external_text_strips_bidi_control_and_redacts_secrets() {
        let token = concat!("ghp_", "Fx7Qa9Lm2Rt8Vw3Yz6Bc1Dn4Ej5Hk0Pq7Su");
        let raw = format!("Fix \u{202E}evil\u{2066}\t\nauth with {token} and \u{E0041}tag");
        let clean = sanitize_title(&raw);
        assert!(!clean.contains('\u{202E}'));
        assert!(!clean.contains('\u{2066}'));
        assert!(!clean.contains('\u{E0041}'));
        assert!(!clean.contains(token));
    }

    #[test]
    fn validate_safe_https_url_rejects_http_localhost_private_ips_and_creds() {
        assert!(validate_safe_https_url("https://acme.atlassian.net").is_ok());
        assert!(validate_safe_https_url("https://[2606:4700:4700::1111]/jira").is_ok());
        assert!(validate_safe_https_url("https://[2001:4860:4860::8888]/jira").is_ok());
        assert!(validate_safe_https_url("http://acme.atlassian.net").is_err());
        assert!(validate_safe_https_url("https://user:pass@acme.atlassian.net").is_err());
        assert!(validate_safe_https_url("https://localhost/jira").is_err());
        assert!(validate_safe_https_url("https://127.0.0.1/jira").is_err());
        assert!(validate_safe_https_url("https://169.254.169.254/latest").is_err());
        assert!(validate_safe_https_url("https://10.0.0.5/jira").is_err());
        assert!(validate_safe_https_url("https://[::1]/jira").is_err());
        assert!(validate_safe_https_url("https://[::ffff:127.0.0.1]/jira").is_err());
        assert!(validate_safe_https_url("https://[::ffff:0:127.0.0.1]/jira").is_err());
        assert!(validate_safe_https_url("https://[64:ff9b::127.0.0.1]/jira").is_err());
        assert!(validate_safe_https_url("https://[64:ff9b:1::1]/jira").is_err());
        assert!(validate_safe_https_url("https://[2002:7f00:1::]/jira").is_err());
        assert!(validate_safe_https_url("https://[2001::1]/jira").is_err());
    }

    #[test]
    fn dedup_key_is_deterministic_and_domain_separated() {
        let k1 = compute_dedup_key(TaskSourceKind::Github, "acme/widgets", "42");
        let k2 = compute_dedup_key(TaskSourceKind::Github, "acme/widgets", "42");
        let k3 = compute_dedup_key(TaskSourceKind::Jira, "acme/widgets", "42");
        assert_eq!(k1.len(), 64);
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);
    }

    #[test]
    fn has_configured_external_source_is_false_when_missing_or_unconfigured() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!has_configured_external_source(Some(dir.path())));

        std::fs::write(
            dir.path().join(EXTERNAL_SOURCES_CONFIG_FILE),
            r#"{"jira":{"base_url":"https://acme.atlassian.net","project_key":"GP","account_id":"jira-1","enabled":true,"configured":false}}"#,
        )
        .unwrap();
        assert!(!has_configured_external_source(Some(dir.path())));

        std::fs::write(
            dir.path().join(EXTERNAL_SOURCES_CONFIG_FILE),
            r#"{"jira":{"base_url":"https://acme.atlassian.net","project_key":"GP","account_id":"jira-1","enabled":true,"configured":true,"consent_at":1700000000}}"#,
        )
        .unwrap();
        assert!(has_configured_external_source(Some(dir.path())));
    }

    #[test]
    fn save_external_sources_config_persists_atomically_with_cursors_and_rejects_unsafe_urls() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = ExternalSourcesConfigFile {
            jira: Some(jira::JiraSourceConfig {
                base_url: "https://example.atlassian.net".into(),
                project_key: "ENG".into(),
                email: Some("dev@example.com".into()),
                account_id: "jira-eng".into(),
                enabled: true,
                configured: true,
                consent_at: Some(1_700_000_000),
            }),
            ..Default::default()
        };
        cfg.cursors.insert(
            "jira:jira-eng".into(),
            SourceCursor {
                source_kind: "jira".into(),
                account_id: "jira-eng".into(),
                cursor: "2026-12-01T10:00:00Z".into(),
                updated_at: 1_700_000_123,
            },
        );
        save_external_sources_config(dir.path(), &cfg).unwrap();
        let loaded = load_external_sources_config(Some(dir.path()))
            .unwrap()
            .unwrap();
        assert_eq!(loaded.jira.unwrap().project_key, "ENG");
        assert_eq!(
            loaded.cursors.get("jira:jira-eng").unwrap().cursor,
            "2026-12-01T10:00:00Z"
        );

        let unsafe_cfg = ExternalSourcesConfigFile {
            jira: Some(jira::JiraSourceConfig {
                base_url: "http://127.0.0.1:8080".into(),
                project_key: "ENG".into(),
                email: None,
                account_id: "jira-bad".into(),
                enabled: true,
                configured: true,
                consent_at: Some(1_700_000_000),
            }),
            ..Default::default()
        };
        assert!(save_external_sources_config(dir.path(), &unsafe_cfg).is_err());
    }
}
