//! Trello external task board `TaskSource` adapter (100% local / BYOK, zero sign-in).

use super::{
    compute_dedup_key, load_external_sources_config, sanitize_external_task_url, sanitize_snippet,
    sanitize_title, unix_now_secs, validate_safe_https_url, NormalizedExternalTask,
    SourceAvailability, SourceCursor, SourceSyncReport, TaskFilter, TaskSource, TaskSourceError,
    TaskSourceKind,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrelloSourceConfig {
    #[serde(default)]
    pub api_base_url: Option<String>,
    pub board_id: String,
    #[serde(default)]
    pub list_filter: Option<String>,
    pub account_id: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub configured: bool,
    #[serde(default)]
    pub consent_at: Option<i64>,
}

impl TrelloSourceConfig {
    pub fn validate(&self) -> Result<String, TaskSourceError> {
        let base = self
            .api_base_url
            .as_deref()
            .unwrap_or("https://api.trello.com");
        let clean_base = validate_safe_https_url(base)?;
        let board = self.board_id.trim();
        if board.is_empty() || board.len() > 64 {
            return Err(TaskSourceError::InvalidConfig(
                "Trello board_id must be 1..=64 characters.".into(),
            ));
        }
        if !board
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        {
            return Err(TaskSourceError::InvalidConfig(
                "Trello board_id may only contain ASCII letters, digits, '_' or '-'.".into(),
            ));
        }
        if self.account_id.trim().is_empty() {
            return Err(TaskSourceError::InvalidConfig(
                "Trello account_id is required.".into(),
            ));
        }
        Ok(clean_base)
    }

    pub fn is_ready_to_connect(&self) -> bool {
        self.enabled && self.configured && self.consent_at.is_some() && self.validate().is_ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawTrelloCard {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub desc_excerpt: String,
    #[serde(default)]
    pub closed: bool,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub short_url: Option<String>,
    #[serde(default)]
    pub date_last_activity: String,
}

pub const TRELLO_KEYCHAIN_SERVICE: &str = "com.gitpulse.desktop.tracker.trello";

pub trait TrelloTransport {
    fn list_board_cards(
        &self,
        config: &TrelloSourceConfig,
        filter: &TaskFilter,
    ) -> Result<Vec<RawTrelloCard>, TaskSourceError>;
}

/// Splits a combined `api_key:api_token` credential string, or pairs a standalone
/// token with an explicit `api_key` fallback.
pub(crate) fn split_trello_credentials(
    raw_token: &str,
    fallback_api_key: Option<&str>,
) -> Result<(String, String), TaskSourceError> {
    let trimmed = raw_token.trim();
    if let Some((key, tok)) = trimmed.split_once(':') {
        let key = key.trim();
        let tok = tok.trim();
        if !key.is_empty() && !tok.is_empty() {
            return Ok((key.to_string(), tok.to_string()));
        }
    }
    if let Some(key) = fallback_api_key.map(str::trim).filter(|k| !k.is_empty()) {
        if !trimmed.is_empty() {
            return Ok((key.to_string(), trimmed.to_string()));
        }
    }
    Err(TaskSourceError::NeedsSetup(
        "Trello requires `api_key:token` in Keychain or both TRELLO_API_KEY and TRELLO_API_TOKEN environment variables.".into(),
    ))
}

#[derive(Debug, Deserialize)]
struct TrelloLabelRaw {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct TrelloCardRaw {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    desc: String,
    #[serde(default)]
    closed: bool,
    #[serde(default)]
    labels: Vec<TrelloLabelRaw>,
    #[serde(rename = "shortUrl", default)]
    short_url: Option<String>,
    #[serde(rename = "dateLastActivity", default)]
    date_last_activity: String,
    #[serde(rename = "idList", default)]
    id_list: String,
}

/// Parses a Trello REST v1 board cards JSON array into [`RawTrelloCard`] items.
pub fn parse_trello_cards_response(
    bytes: &[u8],
    list_filter: Option<&str>,
) -> Result<Vec<RawTrelloCard>, TaskSourceError> {
    let parsed: Vec<TrelloCardRaw> = serde_json::from_slice(bytes)
        .map_err(|e| TaskSourceError::Transport(format!("Invalid Trello cards JSON: {e}")))?;
    let wanted_list = list_filter.map(str::trim).filter(|s| !s.is_empty());
    Ok(parsed
        .into_iter()
        .filter(|card| wanted_list.is_none_or(|wanted| card.id_list == wanted))
        .map(|card| RawTrelloCard {
            id: card.id,
            name: card.name,
            desc_excerpt: card.desc,
            closed: card.closed,
            labels: card
                .labels
                .into_iter()
                .map(|l| l.name)
                .filter(|n| !n.trim().is_empty())
                .collect(),
            short_url: card.short_url,
            date_last_activity: card.date_last_activity,
        })
        .collect())
}

pub struct LiveTrelloTransport;

impl TrelloTransport for LiveTrelloTransport {
    fn list_board_cards(
        &self,
        config: &TrelloSourceConfig,
        filter: &TaskFilter,
    ) -> Result<Vec<RawTrelloCard>, TaskSourceError> {
        let base_str = config.validate()?;
        let base_url = crate::github::forge::validate_https_api_base(&base_str)
            .map_err(|e| TaskSourceError::InvalidConfig(e.into_message()))?;

        let raw_token = crate::github::forge::lookup_forge_token(
            TRELLO_KEYCHAIN_SERVICE,
            "trello",
            &["TRELLO_API_TOKEN", "TRELLO_TOKEN"],
        )
        .ok_or_else(|| {
            TaskSourceError::NeedsSetup(
                "Trello requires `api_key:token` in Keychain or TRELLO_API_KEY + TRELLO_API_TOKEN environment variables.".into(),
            )
        })?;
        let env_api_key = std::env::var("TRELLO_API_KEY").ok();
        let (api_key, api_token) =
            split_trello_credentials(raw_token.as_str(), env_api_key.as_deref())?;

        let mut url = base_url;
        url.set_path(&format!("/1/boards/{}/cards", config.board_id.trim()));
        let card_filter = match filter.state.as_deref().map(str::trim) {
            Some("all") => "all",
            Some("closed") => "closed",
            _ => "open",
        };
        url.query_pairs_mut()
            .append_pair(
                "fields",
                "id,name,desc,closed,labels,shortUrl,dateLastActivity,idList",
            )
            .append_pair("filter", card_filter);

        // Pass credentials via OAuth Authorization header so secrets never appear in URLs.
        let auth_header = format!(
            "OAuth oauth_consumer_key=\"{}\", oauth_token=\"{}\"",
            api_key.replace('"', ""),
            api_token.replace('"', "")
        );
        let headers = [("Authorization", auth_header.as_str(), true)];
        let resp = crate::github::forge::forge_http_request(http::Method::GET, url, &headers, None)
            .map_err(|e| TaskSourceError::Transport(e.into_message()))?;
        if !(200..300).contains(&resp.status) {
            return Err(TaskSourceError::Transport(format!(
                "Trello REST API returned HTTP {}",
                resp.status
            )));
        }

        let mut cards = parse_trello_cards_response(&resp.body, config.list_filter.as_deref())?;
        if let Some(since) = filter
            .since_cursor
            .as_ref()
            .map(|c| c.cursor.trim())
            .filter(|s| !s.is_empty())
        {
            cards.retain(|c| {
                c.date_last_activity.is_empty() || c.date_last_activity.as_str() > since
            });
        }
        let limit = filter.limit.unwrap_or(25).clamp(1, 50);
        cards.truncate(limit);
        Ok(cards)
    }
}

pub struct TrelloAdapter<'a> {
    config: Option<TrelloSourceConfig>,
    transport: Option<&'a dyn TrelloTransport>,
}

impl Default for TrelloAdapter<'static> {
    fn default() -> Self {
        Self {
            config: None,
            transport: Some(&LiveTrelloTransport),
        }
    }
}

impl<'a> TrelloAdapter<'a> {
    pub fn new(
        config: Option<TrelloSourceConfig>,
        transport: Option<&'a dyn TrelloTransport>,
    ) -> Self {
        Self { config, transport }
    }

    fn resolve_config(
        &self,
        config_dir: Option<&Path>,
    ) -> Result<TrelloSourceConfig, TaskSourceError> {
        if let Some(cfg) = &self.config {
            return Ok(cfg.clone());
        }
        let file = load_external_sources_config(config_dir)?;
        file.and_then(|c| c.trello).ok_or_else(|| {
            TaskSourceError::NeedsSetup(
                "Trello is not configured yet. Add board_id and consent in Settings.".into(),
            )
        })
    }
}

fn normalize_trello_card(
    cfg: &TrelloSourceConfig,
    card: &RawTrelloCard,
) -> Result<NormalizedExternalTask, TaskSourceError> {
    let card_id = sanitize_title(&card.id);
    if card_id.is_empty() {
        return Err(TaskSourceError::InvalidFilter(
            "Trello card is missing id.".into(),
        ));
    }
    let scope = format!("{}:{}", cfg.account_id.trim(), cfg.board_id.trim());
    let dedup_key = compute_dedup_key(TaskSourceKind::Trello, &scope, &card_id);
    let title_clean = sanitize_title(&card.name);
    let snippet_clean = sanitize_snippet(if card.desc_excerpt.trim().is_empty() {
        &title_clean
    } else {
        &card.desc_excerpt
    });
    let state = if card.closed { "closed" } else { "open" }.to_string();
    let labels: Vec<String> = card
        .labels
        .iter()
        .map(|l| sanitize_title(l))
        .filter(|l| !l.is_empty())
        .collect();
    let updated_at = sanitize_title(&card.date_last_activity);
    let fallback_url = format!("https://trello.com/c/{card_id}");
    let external_url = card
        .short_url
        .as_deref()
        .and_then(sanitize_external_task_url)
        .or_else(|| sanitize_external_task_url(&fallback_url));

    let provenance = json!({
        "source_kind": "trello",
        "board_id": cfg.board_id.trim(),
        "card_id": card_id,
        "state": state,
        "updated_at": updated_at,
    });

    Ok(NormalizedExternalTask {
        external_id: card_id,
        source_kind: TaskSourceKind::Trello,
        dedup_key,
        title_clean,
        snippet_clean,
        state,
        labels,
        assignee: None,
        external_url,
        updated_at,
        provenance,
    })
}

impl<'a> TaskSource for TrelloAdapter<'a> {
    fn kind(&self) -> TaskSourceKind {
        TaskSourceKind::Trello
    }

    fn availability(&self, config_dir: Option<&Path>) -> SourceAvailability {
        match self.resolve_config(config_dir) {
            Ok(cfg) if !cfg.enabled => SourceAvailability::Disabled {
                reason: "Trello source is disabled in Settings.".into(),
            },
            Ok(cfg) if !cfg.configured || cfg.consent_at.is_none() => {
                SourceAvailability::NeedsSetup {
                    reason: "Trello setup and user consent required before fetching cards.".into(),
                }
            }
            Ok(cfg) => match cfg.validate() {
                Ok(_) => SourceAvailability::Ready,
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

    fn fetch_tasks(
        &self,
        _repo_path: &str,
        filter: &TaskFilter,
        config_dir: Option<&Path>,
    ) -> Result<SourceSyncReport, TaskSourceError> {
        let cfg = self.resolve_config(config_dir)?;
        if !cfg.enabled {
            return Err(TaskSourceError::Disabled(
                "Trello adapter is disabled.".into(),
            ));
        }
        if !cfg.configured || cfg.consent_at.is_none() {
            return Err(TaskSourceError::NeedsSetup(
                "Trello adapter requires configuration and explicit consent.".into(),
            ));
        }
        cfg.validate()?;

        let transport = self.transport.ok_or_else(|| {
            TaskSourceError::NeedsSetup(
                "Trello credentials/transport not configured yet (BYOK token required).".into(),
            )
        })?;
        let cards = transport.list_board_cards(&cfg, filter)?;
        let since = filter
            .since_cursor
            .as_ref()
            .map(|c| c.cursor.trim().to_string())
            .filter(|s| !s.is_empty());
        let mut max_updated = since.clone();

        let mut tasks = Vec::with_capacity(cards.len());
        for card in &cards {
            let task = normalize_trello_card(&cfg, card)?;
            if let Some(ref since_ts) = since {
                if !task.updated_at.is_empty() && task.updated_at.as_str() <= since_ts.as_str() {
                    continue;
                }
            }
            if !task.updated_at.is_empty()
                && max_updated
                    .as_deref()
                    .is_none_or(|prev| task.updated_at.as_str() > prev)
            {
                max_updated = Some(task.updated_at.clone());
            }
            tasks.push(task);
        }

        let next_cursor = max_updated.map(|cursor| SourceCursor {
            source_kind: TaskSourceKind::Trello.as_str().to_string(),
            account_id: cfg.account_id.clone(),
            cursor,
            updated_at: unix_now_secs(),
        });

        Ok(SourceSyncReport {
            source_kind: TaskSourceKind::Trello,
            account_id: cfg.account_id,
            fetched: tasks.len(),
            imported: 0,
            skipped_existing: 0,
            next_cursor,
            tasks,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockTrelloTransport {
        cards: Vec<RawTrelloCard>,
    }

    impl TrelloTransport for MockTrelloTransport {
        fn list_board_cards(
            &self,
            _config: &TrelloSourceConfig,
            _filter: &TaskFilter,
        ) -> Result<Vec<RawTrelloCard>, TaskSourceError> {
            Ok(self.cards.clone())
        }
    }

    fn valid_trello_config() -> TrelloSourceConfig {
        TrelloSourceConfig {
            api_base_url: None,
            board_id: "board_abc123".into(),
            list_filter: Some("Ready".into()),
            account_id: "trello-acct-1".into(),
            enabled: true,
            configured: true,
            consent_at: Some(1_700_000_000),
        }
    }

    #[test]
    fn trello_adapter_works_without_sign_in_and_needs_setup_fail_closed() {
        let adapter = TrelloAdapter::default();
        assert!(matches!(
            adapter.availability(None),
            SourceAvailability::NeedsSetup { .. }
        ));
        assert!(matches!(
            adapter.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
            Err(TaskSourceError::NeedsSetup(_))
        ));

        let transport = MockTrelloTransport { cards: vec![] };
        let configured = TrelloAdapter::new(Some(valid_trello_config()), Some(&transport));
        assert_eq!(configured.availability(None), SourceAvailability::Ready);
        let report = configured
            .fetch_tasks("/tmp/repo", &TaskFilter::default(), None)
            .expect("trello adapter works signed out once configured");
        assert_eq!(report.fetched, 0);
    }

    #[test]
    fn trello_adapter_normalizes_and_rejects_unsafe_api_base() {
        let mut bad_cfg = valid_trello_config();
        bad_cfg.api_base_url = Some("https://localhost/trello".into());
        let bad_adapter = TrelloAdapter::new(Some(bad_cfg), None);
        assert!(matches!(
            bad_adapter.fetch_tasks("/tmp/repo", &TaskFilter::default(), None),
            Err(TaskSourceError::InvalidConfig(_))
        ));

        let transport = MockTrelloTransport {
            cards: vec![RawTrelloCard {
                id: "card-9".into(),
                name: "Ship Trello \u{202E}cards".into(),
                desc_excerpt: "Card excerpt".into(),
                closed: false,
                labels: vec!["triage".into()],
                short_url: Some("https://trello.com/c/card9".into()),
                date_last_activity: "2026-11-19T09:30:00Z".into(),
            }],
        };
        let adapter = TrelloAdapter::new(Some(valid_trello_config()), Some(&transport));
        let report = adapter
            .fetch_tasks("/tmp/repo", &TaskFilter::default(), None)
            .unwrap();
        assert_eq!(report.fetched, 1);
        assert_eq!(report.tasks[0].source_kind, TaskSourceKind::Trello);
        assert_eq!(report.tasks[0].external_id, "card-9");
        assert!(!report.tasks[0].title_clean.contains('\u{202E}'));
        assert_eq!(
            report.tasks[0].external_url.as_deref(),
            Some("https://trello.com/c/card9")
        );
        assert_eq!(
            report.next_cursor.as_ref().unwrap().cursor,
            "2026-11-19T09:30:00Z"
        );

        // Incremental sync with since_cursor skips unchanged cards.
        let incremental = adapter
            .fetch_tasks(
                "/tmp/repo",
                &TaskFilter {
                    since_cursor: report.next_cursor.clone(),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        assert_eq!(incremental.fetched, 0);
    }

    #[test]
    fn trello_parser_and_credential_splitter_work() {
        let json = br#"[
            {
                "id": "card-1",
                "name": "Ship live Trello transport",
                "desc": "Wire REST API",
                "closed": false,
                "labels": [{"name": "backend"}],
                "shortUrl": "https://trello.com/c/card1",
                "dateLastActivity": "2026-11-21T10:00:00Z",
                "idList": "list-ready"
            },
            {
                "id": "card-2",
                "name": "Other list card",
                "desc": "",
                "closed": false,
                "labels": [],
                "shortUrl": "https://trello.com/c/card2",
                "dateLastActivity": "2026-11-21T11:00:00Z",
                "idList": "list-other"
            }
        ]"#;
        let all = parse_trello_cards_response(json, None).unwrap();
        assert_eq!(all.len(), 2);
        let filtered = parse_trello_cards_response(json, Some("list-ready")).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "card-1");
        assert_eq!(filtered[0].labels, vec!["backend"]);

        assert_eq!(
            split_trello_credentials("mykey:mytok", None).unwrap(),
            ("mykey".into(), "mytok".into())
        );
        assert_eq!(
            split_trello_credentials("mytok", Some("mykey")).unwrap(),
            ("mykey".into(), "mytok".into())
        );
        assert!(split_trello_credentials("onlytoken", None).is_err());
    }
}
