//! Trello external task board `TaskSource` adapter (100% local / BYOK, zero sign-in).

use super::{
    compute_dedup_key, external_source_availability, fetch_external_tasks,
    sanitize_external_task_url, sanitize_snippet, sanitize_title, validate_safe_https_url,
    ExternalSourceConfig, ExternalSourceMessages, NormalizedExternalTask, SourceAvailability,
    SourceSyncReport, TaskFilter, TaskSource, TaskSourceError, TaskSourceKind,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

const TRELLO_MESSAGES: ExternalSourceMessages = ExternalSourceMessages {
    missing_config: "Trello is not configured yet. Add board_id and consent in Settings.",
    availability_disabled: "Trello source is disabled in Settings.",
    availability_needs_consent: "Trello setup and user consent required before fetching cards.",
    fetch_disabled: "Trello adapter is disabled.",
    fetch_needs_consent: "Trello adapter requires configuration and explicit consent.",
    missing_transport: "Trello credentials/transport not configured yet (BYOK token required).",
};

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
        self.is_ready_to_connect_default()
    }
}

impl ExternalSourceConfig for TrelloSourceConfig {
    fn enabled(&self) -> bool {
        self.enabled
    }

    fn configured(&self) -> bool {
        self.configured
    }

    fn consent_at(&self) -> Option<i64> {
        self.consent_at
    }

    fn account_id(&self) -> &str {
        &self.account_id
    }

    fn validate_config(&self) -> Result<(), TaskSourceError> {
        self.validate().map(|_| ())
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

pub trait TrelloTransport {
    fn list_board_cards(
        &self,
        config: &TrelloSourceConfig,
        filter: &TaskFilter,
    ) -> Result<Vec<RawTrelloCard>, TaskSourceError>;
}

#[derive(Default)]
pub struct TrelloAdapter<'a> {
    config: Option<TrelloSourceConfig>,
    transport: Option<&'a dyn TrelloTransport>,
}

impl<'a> TrelloAdapter<'a> {
    pub fn new(
        config: Option<TrelloSourceConfig>,
        transport: Option<&'a dyn TrelloTransport>,
    ) -> Self {
        Self { config, transport }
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
        external_source_availability(
            self.config.as_ref(),
            config_dir,
            |c| c.trello,
            &TRELLO_MESSAGES,
        )
    }

    fn fetch_tasks(
        &self,
        _repo_path: &str,
        filter: &TaskFilter,
        config_dir: Option<&Path>,
    ) -> Result<SourceSyncReport, TaskSourceError> {
        fetch_external_tasks(
            TaskSourceKind::Trello,
            self.config.as_ref(),
            self.transport,
            filter,
            config_dir,
            &TRELLO_MESSAGES,
            |c| c.trello,
            |transport, cfg, filter| transport.list_board_cards(cfg, filter),
            normalize_trello_card,
        )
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
    }
}
