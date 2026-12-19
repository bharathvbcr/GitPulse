// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
        let mut max_updated = filter
            .since_cursor
            .as_ref()
            .map(|c| c.cursor.trim().to_string())
            .filter(|s| !s.is_empty());

        let mut tasks = Vec::with_capacity(cards.len());
        for card in &cards {
            let task = normalize_trello_card(&cfg, card)?;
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
    }
}
