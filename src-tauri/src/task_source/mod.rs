//! External `TaskSource` abstraction, sanitization, deduplication, and
//! 100% sign-in-free local / BYOK provider adapters (`GitHubIssuesSource`,
//! `JiraAdapter`, `LinearAdapter`, `TrelloAdapter`).
//!
//! Security & boundary invariants (Waylode Primary):
//! - Zero sign-in or Labs paywall gating (`requires_sign_in: false`).
//! - All external text is sanitized (control/bidi/tag chars stripped +
//!   `dc_redact::redact_secrets`) and URLs pass SSRF validation (`https://` only).

pub mod github;
pub mod jira;
pub mod linear;
pub mod trello;

use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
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
    pub jira: Option<jira::JiraSourceConfig>,
    #[serde(default)]
    pub linear: Option<linear::LinearSourceConfig>,
    #[serde(default)]
    pub trello: Option<trello::TrelloSourceConfig>,
}

pub(crate) trait ExternalSourceConfig {
    fn enabled(&self) -> bool;
    fn configured(&self) -> bool;
    fn consent_at(&self) -> Option<i64>;
    fn account_id(&self) -> &str;
    fn validate_config(&self) -> Result<(), TaskSourceError>;

    fn is_ready(&self) -> bool {
        self.enabled()
            && self.configured()
            && self.consent_at().is_some()
            && self.validate_config().is_ok()
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ExternalSourceMeta {
    pub kind: TaskSourceKind,
    pub provider_label: &'static str,
    pub item_noun: &'static str,
    pub missing_config_message: &'static str,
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

pub(crate) fn resolve_external_config<C, E>(
    in_memory: Option<&C>,
    config_dir: Option<&Path>,
    extract: E,
    meta: ExternalSourceMeta,
) -> Result<C, TaskSourceError>
where
    C: Clone,
    E: FnOnce(ExternalSourcesConfigFile) -> Option<C>,
{
    if let Some(cfg) = in_memory {
        return Ok(cfg.clone());
    }
    let file = load_external_sources_config(config_dir)?;
    file.and_then(extract)
        .ok_or_else(|| TaskSourceError::NeedsSetup(meta.missing_config_message.into()))
}

pub(crate) fn external_source_availability<C, E>(
    in_memory: Option<&C>,
    config_dir: Option<&Path>,
    extract: E,
    meta: ExternalSourceMeta,
) -> SourceAvailability
where
    C: ExternalSourceConfig + Clone,
    E: FnOnce(ExternalSourcesConfigFile) -> Option<C>,
{
    match resolve_external_config(in_memory, config_dir, extract, meta) {
        Ok(cfg) if !cfg.enabled() => SourceAvailability::Disabled {
            reason: format!("{} source is disabled in Settings.", meta.provider_label),
        },
        Ok(cfg) if !cfg.configured() || cfg.consent_at().is_none() => {
            SourceAvailability::NeedsSetup {
                reason: format!(
                    "{} setup and user consent required before fetching {}.",
                    meta.provider_label, meta.item_noun
                ),
            }
        }
        Ok(cfg) => match cfg.validate_config() {
            Ok(()) => SourceAvailability::Ready,
            Err(err) => SourceAvailability::NeedsSetup {
                reason: err.to_string(),
            },
        },
        Err(TaskSourceError::NeedsSetup(reason)) => SourceAvailability::NeedsSetup { reason },
        Err(err) => SourceAvailability::NeedsSetup {
            reason: err.to_string(),
        },
    }
}

pub(crate) fn external_source_fetch_tasks<C, R, E, F, N>(
    in_memory: Option<&C>,
    config_dir: Option<&Path>,
    extract: E,
    meta: ExternalSourceMeta,
    filter: &TaskFilter,
    fetch: Option<F>,
    normalize: N,
) -> Result<SourceSyncReport, TaskSourceError>
where
    C: ExternalSourceConfig + Clone,
    E: FnOnce(ExternalSourcesConfigFile) -> Option<C>,
    F: FnOnce(&C, &TaskFilter) -> Result<Vec<R>, TaskSourceError>,
    N: Fn(&C, &R) -> Result<NormalizedExternalTask, TaskSourceError>,
{
    let cfg = resolve_external_config(in_memory, config_dir, extract, meta)?;
    if !cfg.enabled() {
        return Err(TaskSourceError::Disabled(format!(
            "{} adapter is disabled.",
            meta.provider_label
        )));
    }
    if !cfg.configured() || cfg.consent_at().is_none() {
        return Err(TaskSourceError::NeedsSetup(format!(
            "{} adapter requires configuration and explicit consent.",
            meta.provider_label
        )));
    }
    cfg.validate_config()?;

    let fetch = fetch.ok_or_else(|| {
        TaskSourceError::NeedsSetup(format!(
            "{} credentials/transport not configured yet (BYOK token required).",
            meta.provider_label
        ))
    })?;
    let raw_items = fetch(&cfg, filter)?;
    let mut max_updated = filter
        .since_cursor
        .as_ref()
        .map(|c| c.cursor.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut tasks = Vec::with_capacity(raw_items.len());
    for raw in &raw_items {
        let task = normalize(&cfg, raw)?;
        if !task.updated_at.is_empty()
            && max_updated
                .as_deref()
                .is_none_or(|prev| task.updated_at.as_str() > prev)
        {
            max_updated = Some(task.updated_at.clone());
        }
        tasks.push(task);
    }

    let account_id = cfg.account_id().to_string();
    let next_cursor = max_updated.map(|cursor| SourceCursor {
        source_kind: meta.kind.as_str().to_string(),
        account_id: account_id.clone(),
        cursor,
        updated_at: unix_now_secs(),
    });

    Ok(SourceSyncReport {
        source_kind: meta.kind,
        account_id,
        fetched: tasks.len(),
        imported: 0,
        skipped_existing: 0,
        next_cursor,
        tasks,
    })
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

    mod lifecycle_tests {
        use super::*;
        use crate::github::forge::trackers::{TrackerIssue, TrackerKind};
        use crate::task_source::jira::{
            JiraAdapter, JiraSourceConfig, JiraTransport, RawJiraIssue,
        };
        use crate::task_source::linear::{LinearAdapter, LinearSourceConfig, LinearTransport};
        use crate::task_source::trello::{
            RawTrelloCard, TrelloAdapter, TrelloSourceConfig, TrelloTransport,
        };

        struct StubJiraTransport(Vec<RawJiraIssue>);
        impl JiraTransport for StubJiraTransport {
            fn search_issues(
                &self,
                _config: &JiraSourceConfig,
                _filter: &TaskFilter,
            ) -> Result<Vec<RawJiraIssue>, TaskSourceError> {
                Ok(self.0.clone())
            }
        }

        struct StubLinearTransport(Vec<TrackerIssue>);
        impl LinearTransport for StubLinearTransport {
            fn list_issues(
                &self,
                _config: &LinearSourceConfig,
                _filter: &TaskFilter,
            ) -> Result<Vec<TrackerIssue>, TaskSourceError> {
                Ok(self.0.clone())
            }
        }

        struct StubTrelloTransport(Vec<RawTrelloCard>);
        impl TrelloTransport for StubTrelloTransport {
            fn list_board_cards(
                &self,
                _config: &TrelloSourceConfig,
                _filter: &TaskFilter,
            ) -> Result<Vec<RawTrelloCard>, TaskSourceError> {
                Ok(self.0.clone())
            }
        }

        fn jira_cfg() -> JiraSourceConfig {
            JiraSourceConfig {
                base_url: "https://acme.atlassian.net".into(),
                project_key: "GP".into(),
                email: Some("dev@example.com".into()),
                account_id: "jira-acct".into(),
                enabled: true,
                configured: true,
                consent_at: Some(1_700_000_000),
            }
        }

        fn linear_cfg() -> LinearSourceConfig {
            LinearSourceConfig {
                team_key: Some("ENG".into()),
                account_id: "linear-acct".into(),
                enabled: true,
                configured: true,
                consent_at: Some(1_700_000_000),
            }
        }

        fn trello_cfg() -> TrelloSourceConfig {
            TrelloSourceConfig {
                api_base_url: None,
                board_id: "board_123".into(),
                list_filter: None,
                account_id: "trello-acct".into(),
                enabled: true,
                configured: true,
                consent_at: Some(1_700_000_000),
            }
        }

        #[test]
        fn missing_config_reports_exact_provider_messages() {
            let jira = JiraAdapter::new(None, None);
            assert_eq!(
                jira.availability(None),
                SourceAvailability::NeedsSetup {
                    reason: "Jira is not configured yet. Add base_url, project_key, and consent in Settings.".into(),
                }
            );
            assert_eq!(
                jira.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
                Err(TaskSourceError::NeedsSetup(
                    "Jira is not configured yet. Add base_url, project_key, and consent in Settings.".into()
                ))
            );

            let linear = LinearAdapter::new(None, None);
            assert_eq!(
                linear.availability(None),
                SourceAvailability::NeedsSetup {
                    reason: "Linear is not configured yet. Add account_id and consent in Settings."
                        .into(),
                }
            );
            assert_eq!(
                linear.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
                Err(TaskSourceError::NeedsSetup(
                    "Linear is not configured yet. Add account_id and consent in Settings.".into()
                ))
            );

            let trello = TrelloAdapter::new(None, None);
            assert_eq!(
                trello.availability(None),
                SourceAvailability::NeedsSetup {
                    reason: "Trello is not configured yet. Add board_id and consent in Settings."
                        .into(),
                }
            );
            assert_eq!(
                trello.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
                Err(TaskSourceError::NeedsSetup(
                    "Trello is not configured yet. Add board_id and consent in Settings.".into()
                ))
            );
        }

        #[test]
        fn disabled_state_reports_exact_provider_messages() {
            let mut j = jira_cfg();
            j.enabled = false;
            assert!(!j.is_ready_to_connect());
            let jira = JiraAdapter::new(Some(j), None);
            assert_eq!(
                jira.availability(None),
                SourceAvailability::Disabled {
                    reason: "Jira source is disabled in Settings.".into(),
                }
            );
            assert_eq!(
                jira.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
                Err(TaskSourceError::Disabled(
                    "Jira adapter is disabled.".into()
                ))
            );

            let mut l = linear_cfg();
            l.enabled = false;
            assert!(!l.is_ready_to_connect());
            let linear = LinearAdapter::new(Some(l), None);
            assert_eq!(
                linear.availability(None),
                SourceAvailability::Disabled {
                    reason: "Linear source is disabled in Settings.".into(),
                }
            );
            assert_eq!(
                linear.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
                Err(TaskSourceError::Disabled(
                    "Linear adapter is disabled.".into()
                ))
            );

            let mut t = trello_cfg();
            t.enabled = false;
            assert!(!t.is_ready_to_connect());
            let trello = TrelloAdapter::new(Some(t), None);
            assert_eq!(
                trello.availability(None),
                SourceAvailability::Disabled {
                    reason: "Trello source is disabled in Settings.".into(),
                }
            );
            assert_eq!(
                trello.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
                Err(TaskSourceError::Disabled(
                    "Trello adapter is disabled.".into()
                ))
            );
        }

        #[test]
        fn missing_consent_or_unconfigured_preserves_provider_wording() {
            for (configured, consent_at) in [(false, Some(1_700_000_000)), (true, None)] {
                let mut j = jira_cfg();
                j.configured = configured;
                j.consent_at = consent_at;
                assert!(!j.is_ready_to_connect());
                let jira = JiraAdapter::new(Some(j), None);
                assert_eq!(
                    jira.availability(None),
                    SourceAvailability::NeedsSetup {
                        reason: "Jira setup and user consent required before fetching issues."
                            .into(),
                    }
                );
                assert_eq!(
                    jira.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
                    Err(TaskSourceError::NeedsSetup(
                        "Jira adapter requires configuration and explicit consent.".into()
                    ))
                );

                let mut l = linear_cfg();
                l.configured = configured;
                l.consent_at = consent_at;
                assert!(!l.is_ready_to_connect());
                let linear = LinearAdapter::new(Some(l), None);
                assert_eq!(
                    linear.availability(None),
                    SourceAvailability::NeedsSetup {
                        reason: "Linear setup and user consent required before fetching issues."
                            .into(),
                    }
                );
                assert_eq!(
                    linear.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
                    Err(TaskSourceError::NeedsSetup(
                        "Linear adapter requires configuration and explicit consent.".into()
                    ))
                );

                let mut t = trello_cfg();
                t.configured = configured;
                t.consent_at = consent_at;
                assert!(!t.is_ready_to_connect());
                let trello = TrelloAdapter::new(Some(t), None);
                assert_eq!(
                    trello.availability(None),
                    SourceAvailability::NeedsSetup {
                        reason: "Trello setup and user consent required before fetching cards."
                            .into(),
                    }
                );
                assert_eq!(
                    trello.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
                    Err(TaskSourceError::NeedsSetup(
                        "Trello adapter requires configuration and explicit consent.".into()
                    ))
                );
            }
        }

        #[test]
        fn invalid_config_fails_before_transport_check() {
            let mut j = jira_cfg();
            j.project_key = "bad key!".into();
            assert!(!j.is_ready_to_connect());
            let jira = JiraAdapter::new(Some(j), None);
            assert!(matches!(
                jira.availability(None),
                SourceAvailability::NeedsSetup { ref reason }
                    if reason.contains("Jira project_key")
            ));
            assert!(matches!(
                jira.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
                Err(TaskSourceError::InvalidConfig(_))
            ));

            let mut l = linear_cfg();
            l.account_id = "   ".into();
            assert!(!l.is_ready_to_connect());
            let linear = LinearAdapter::new(Some(l), None);
            assert!(matches!(
                linear.availability(None),
                SourceAvailability::NeedsSetup { ref reason }
                    if reason.contains("Linear account_id")
            ));
            assert!(matches!(
                linear.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
                Err(TaskSourceError::InvalidConfig(_))
            ));

            let mut t = trello_cfg();
            t.board_id = "".into();
            assert!(!t.is_ready_to_connect());
            let trello = TrelloAdapter::new(Some(t), None);
            assert!(matches!(
                trello.availability(None),
                SourceAvailability::NeedsSetup { ref reason }
                    if reason.contains("Trello board_id")
            ));
            assert!(matches!(
                trello.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
                Err(TaskSourceError::InvalidConfig(_))
            ));
        }

        #[test]
        fn missing_transport_reports_exact_byok_message() {
            let jira = JiraAdapter::new(Some(jira_cfg()), None);
            assert_eq!(
                jira.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
                Err(TaskSourceError::NeedsSetup(
                    "Jira credentials/transport not configured yet (BYOK token required).".into()
                ))
            );

            let linear = LinearAdapter::new(Some(linear_cfg()), None);
            assert_eq!(
                linear.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
                Err(TaskSourceError::NeedsSetup(
                    "Linear credentials/transport not configured yet (BYOK token required).".into()
                ))
            );

            let trello = TrelloAdapter::new(Some(trello_cfg()), None);
            assert_eq!(
                trello.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
                Err(TaskSourceError::NeedsSetup(
                    "Trello credentials/transport not configured yet (BYOK token required).".into()
                ))
            );
        }

        #[test]
        fn since_cursor_advances_monotonically_across_all_adapters() {
            let prior_cursor = SourceCursor {
                source_kind: "jira".into(),
                account_id: "jira-acct".into(),
                cursor: "2026-11-10T00:00:00Z".into(),
                updated_at: 1_700_000_000,
            };
            let filter_with_cursor = TaskFilter {
                since_cursor: Some(prior_cursor.clone()),
                ..Default::default()
            };

            // Jira: newer item advances cursor; older item does not regress it.
            let jira_transport = StubJiraTransport(vec![
                RawJiraIssue {
                    key: "GP-1".into(),
                    summary: "Older".into(),
                    description_excerpt: String::new(),
                    status: "Open".into(),
                    labels: vec![],
                    assignee: None,
                    browse_url: None,
                    updated_at: "2026-11-05T00:00:00Z".into(),
                },
                RawJiraIssue {
                    key: "GP-2".into(),
                    summary: "Newer".into(),
                    description_excerpt: String::new(),
                    status: "Open".into(),
                    labels: vec![],
                    assignee: None,
                    browse_url: None,
                    updated_at: "2026-11-15T12:00:00Z".into(),
                },
            ]);
            let jira = JiraAdapter::new(Some(jira_cfg()), Some(&jira_transport));
            let jira_report = jira
                .fetch_tasks("/tmp/repo", &filter_with_cursor, None)
                .unwrap();
            let jira_cursor = jira_report.next_cursor.unwrap();
            assert_eq!(jira_cursor.source_kind, "jira");
            assert_eq!(jira_cursor.account_id, "jira-acct");
            assert_eq!(jira_cursor.cursor, "2026-11-15T12:00:00Z");

            // Linear: older item preserves since_cursor without regression.
            let linear_transport = StubLinearTransport(vec![TrackerIssue {
                tracker: TrackerKind::Linear,
                external_id: "lin-1".into(),
                key: "ENG-1".into(),
                title: "Older linear issue".into(),
                description: String::new(),
                status_raw: "Todo".into(),
                priority_raw: String::new(),
                labels: vec![],
                assignee: None,
                url: "https://linear.app/acme/issue/ENG-1".into(),
                updated_at: "2026-11-01T00:00:00Z".into(),
            }]);
            let linear = LinearAdapter::new(Some(linear_cfg()), Some(&linear_transport));
            let linear_report = linear
                .fetch_tasks("/tmp/repo", &filter_with_cursor, None)
                .unwrap();
            let linear_cursor = linear_report.next_cursor.unwrap();
            assert_eq!(linear_cursor.source_kind, "linear");
            assert_eq!(linear_cursor.account_id, "linear-acct");
            assert_eq!(linear_cursor.cursor, "2026-11-10T00:00:00Z");

            // Trello: empty result preserves trimmed since_cursor, and whitespace-only cursor yields None.
            let trello_transport = StubTrelloTransport(vec![]);
            let trello = TrelloAdapter::new(Some(trello_cfg()), Some(&trello_transport));
            let trello_report = trello
                .fetch_tasks("/tmp/repo", &filter_with_cursor, None)
                .unwrap();
            let trello_cursor = trello_report.next_cursor.unwrap();
            assert_eq!(trello_cursor.source_kind, "trello");
            assert_eq!(trello_cursor.account_id, "trello-acct");
            assert_eq!(trello_cursor.cursor, "2026-11-10T00:00:00Z");

            let blank_cursor_filter = TaskFilter {
                since_cursor: Some(SourceCursor {
                    source_kind: "trello".into(),
                    account_id: "trello-acct".into(),
                    cursor: "   ".into(),
                    updated_at: 0,
                }),
                ..Default::default()
            };
            let blank_report = trello
                .fetch_tasks("/tmp/repo", &blank_cursor_filter, None)
                .unwrap();
            assert!(blank_report.next_cursor.is_none());
        }

        #[test]
        fn in_memory_config_takes_precedence_over_disk_config() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join(EXTERNAL_SOURCES_CONFIG_FILE),
                "{invalid json",
            )
            .unwrap();

            // Disk-backed adapter surfaces InvalidConfig from corrupt file.
            let disk_jira = JiraAdapter::new(None, None);
            assert!(matches!(
                disk_jira.fetch_tasks("/tmp/repo", &TaskFilter::default(), Some(dir.path())),
                Err(TaskSourceError::InvalidConfig(_))
            ));

            // In-memory adapter skips disk read and stays Ready.
            let mem_jira = JiraAdapter::new(Some(jira_cfg()), None);
            assert_eq!(
                mem_jira.availability(Some(dir.path())),
                SourceAvailability::Ready
            );
        }
    }
}
