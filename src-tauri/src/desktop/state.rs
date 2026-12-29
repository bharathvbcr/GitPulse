// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Native presentation only. Repository authorization remains in the guarded Git commands.
use super::actions::{self, NativeAction};
use crate::ipc_error::{IpcError, IpcErrorKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// The most agents the tray will report as waiting on the reader.
///
/// Far above the terminal sessions that can be open at once, so it never
/// truncates a real count; a figure past it is a defect upstream, refused like
/// any other out-of-range field. `menuContract.ts` mirrors it as
/// `MENU_LIMITS.agentsWaiting`, and the renderer clamps to it before sending.
pub const MAX_AGENTS_WAITING: u32 = 999;
pub const MAX_MENU_AGENT_REQUESTS: usize = 8;
pub const MAX_AGENT_REQUEST_ID_BYTES: usize = 256;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct MenuLabel {
    pub id: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MenuRepository {
    pub path: String,
    pub label: String,
    pub active: bool,
    pub changed: Option<u32>,
    pub conflicts: Option<u32>,
    pub busy: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MenuAgentRequest {
    pub id: String,
    pub source: String,
    pub provider: String,
    pub agent_label: String,
    pub repo_label: String,
    pub repo_path: Option<String>,
    pub urgency: String,
    pub reason: String,
    pub detail: Option<String>,
    pub at_ms: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StatusCard {
    pub repository: String,
    pub branch: String,
    pub changed: Option<u32>,
    pub staged: Option<u32>,
    pub conflicts: Option<u32>,
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
    pub upstream: Option<String>,
    pub headline: String,
    pub tone: String,
    pub primary_label: String,
    pub watch_status: String,
    pub reduce_motion: bool,
    pub stashes: Option<u32>,
    pub operation: Option<String>,
    pub activity: Option<String>,
    pub elsewhere: u32,
    /// Epoch milliseconds of `FETCH_HEAD` mtime; `None` when never fetched.
    pub fetched_at: Option<i64>,
}

impl Default for StatusCard {
    fn default() -> Self {
        Self {
            repository: "Waylode".into(),
            branch: String::new(),
            changed: None,
            staged: None,
            conflicts: None,
            ahead: None,
            behind: None,
            upstream: None,
            headline: "Your work, at a glance".into(),
            tone: "neutral".into(),
            primary_label: "Open repository".into(),
            watch_status: "unknown".into(),
            reduce_motion: false,
            stashes: None,
            operation: None,
            activity: None,
            elsewhere: 0,
            fetched_at: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MenuState {
    pub enabled: Vec<String>,
    pub checked: Vec<String>,
    pub labels: Vec<MenuLabel>,
    pub repositories: Vec<MenuRepository>,
    /// Open repositories past the switcher's 64 rows. The menu says how many
    /// it left out rather than ending as if that were all of them.
    #[serde(default)]
    pub repositories_hidden: u32,
    pub active_path: Option<String>,
    pub show_status_icon: bool,
    /// Hide the Dock icon while the main window is closed and the status icon is on.
    pub hide_dock_when_closed: bool,
    /// Optional counts rendered beside the menu-bar glyph; `None` when the pref is off.
    pub tray_title: Option<String>,
    pub tray_details: Vec<String>,
    pub tray_summary: MenuLabel,
    pub tray_detail: String,
    /// Terminal sessions whose agent is waiting on the reader (`asksForReader`
    /// in `sessionActivity.ts`). Defaulted because a renderer built before the
    /// field existed omits it, and a payload serde refuses applies nothing:
    /// absent means nobody is waiting, not a frozen menu.
    #[serde(default)]
    pub agents_waiting: u32,
    #[serde(default)]
    pub agent_requests: Vec<MenuAgentRequest>,
    #[serde(default)]
    pub agent_requests_hidden: u32,
    #[serde(default)]
    pub agents_running: u32,
    #[serde(default)]
    pub agents_informational: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub accelerators: BTreeMap<String, String>,
    /// Host memory pressure and the relief supervisor's pauses, fed by the
    /// native poller (`pressure`), never by the renderer: the web view may be
    /// the casualty. Skipped on the wire in both directions, and carried over
    /// from the previous state when the renderer sends a new one.
    #[serde(skip)]
    pub pressure: super::pressure::HostPressure,
    #[serde(default)]
    pub awake: Option<super::awake::model::AwakeSummary>,
    pub status: StatusCard,
}

impl Default for MenuState {
    fn default() -> Self {
        Self {
            enabled: [
                actions::OPEN,
                actions::CLONE,
                actions::SETTINGS,
                actions::WALKTHROUGH,
                actions::PERMISSIONS,
                actions::SHORTCUTS,
                actions::DIAGNOSTICS,
                actions::DOCUMENTATION,
                actions::RELEASE_NOTES,
                actions::REPORT_ISSUE,
                actions::SETUP_TOOLS,
                actions::SAFE_MODE,
                actions::ZOOM_IN,
                actions::ZOOM_OUT,
                actions::TOGGLE_THEME,
                actions::THEME_SYSTEM,
                actions::THEME_LIGHT,
                actions::THEME_DARK,
                actions::FLEET,
                actions::AGENTS,
                actions::PALETTE,
                actions::CHECK_UPDATES,
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            checked: vec![actions::THEME_SYSTEM.into()],
            labels: vec![],
            repositories: vec![],
            repositories_hidden: 0,
            active_path: None,
            show_status_icon: false,
            hide_dock_when_closed: true,
            tray_title: None,
            tray_details: vec![],
            tray_summary: MenuLabel {
                id: actions::OPEN.into(),
                text: "Open a repository…".into(),
            },
            tray_detail: String::new(),
            agents_waiting: 0,
            agent_requests: vec![],
            agent_requests_hidden: 0,
            agents_running: 0,
            agents_informational: 0,
            accelerators: BTreeMap::new(),
            pressure: super::pressure::HostPressure::default(),
            awake: None,
            status: StatusCard::default(),
        }
    }
}

/// Identity for the native application-menu repository switcher (counts churn separately).
pub fn repository_switcher_key(repo: &MenuRepository) -> (&str, &str, bool) {
    (repo.path.as_str(), repo.label.as_str(), repo.active)
}

/// The refusal `MenuState::validate` gives for an id it cannot act on, followed
/// by `": "` and the id (see `refused_id_display`).
///
/// It used to name no id. When the view registry gained a section this table
/// did not, every update was refused with this sentence alone, the whole menu
/// stayed on stale data, and nothing said which entry to fix. Naming the id
/// lets a diagnostic point at it and lets the frontend drop exactly that entry
/// and resend (`menuSync.ts` `dropRefusedActions`). `menuContract.ts` mirrors
/// the prefix and the display rule; `menu-state-contract.test.ts` holds them equal.
pub const UNKNOWN_ACTION_ERROR: &str = "Native menu state contains an unknown action";

/// The most characters of a refused id the refusal repeats.
pub const REFUSED_ID_MAX_CHARS: usize = 128;

/// A refused id as the refusal shows it: at most `REFUSED_ID_MAX_CHARS`
/// characters, with control characters replaced so a hostile id cannot split
/// a log line.
pub fn refused_id_display(id: &str) -> String {
    id.chars()
        .take(REFUSED_ID_MAX_CHARS)
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .collect()
}

pub fn checkable(id: &str) -> bool {
    id.starts_with("tab-")
        || id.starts_with("section:")
        || id.starts_with(actions::REPOSITORY_PREFIX)
        || matches!(
            id,
            actions::THEME_SYSTEM
                | actions::THEME_LIGHT
                | actions::THEME_DARK
                | actions::FLEET
                | actions::AGENTS
                | actions::TERMINAL_DOCK
        )
}

pub fn menu_text(text: &str) -> String {
    // Muda uses ampersands for mnemonics off macOS. Escaping works on every platform.
    crate::alerts::text::sanitize(text).replace('&', "&&")
}

/// An id `enabled`, `checked`, `labels` and `accelerators` may carry: one
/// `NativeAction::parse` resolves to an action without a path.
fn known_action(id: &str) -> bool {
    NativeAction::parse(id).is_some_and(|action| action.path().is_none())
}

/// The longest id a `MenuActionRefused` refusal returns verbatim in
/// `detail.id`. A longer one is refused without the detail, so the frontend
/// cannot strip it and the refusal reaches its failure path instead.
pub const MAX_REFUSED_ID_DETAIL_BYTES: usize = 1024;

impl MenuState {
    /// The first id the native menu cannot act on, in the order `validate`
    /// checks them: `enabled`, then `checked` (unknown or not checkable), then
    /// the tray summary, `labels` and `accelerators`. Every list that carries
    /// action ids is here: labels are also sent for disabled items, so an id
    /// can be unknown in one list alone.
    pub fn unknown_action(&self) -> Option<&str> {
        self.enabled
            .iter()
            .find(|id| !known_action(id))
            .or_else(|| {
                self.checked
                    .iter()
                    .find(|id| !known_action(id) || !checkable(id))
            })
            .map(String::as_str)
            .or_else(|| {
                (!matches!(
                    self.tray_summary.id.as_str(),
                    actions::OPEN
                        | actions::REFRESH
                        | "section:work:overview"
                        | "section:history:graph"
                ))
                .then_some(self.tray_summary.id.as_str())
            })
            .or_else(|| {
                self.labels
                    .iter()
                    .map(|label| label.id.as_str())
                    .chain(self.accelerators.keys().map(String::as_str))
                    .find(|id| !known_action(id))
            })
    }

    /// `validate` at the command edge. A refusal for an unknown id is
    /// `MenuActionRefused` carrying the id in `detail.id`, so the frontend
    /// branches on the kind rather than reading the message; every other
    /// refusal stays unclassified.
    pub fn validate_for_ipc(&self) -> Result<(), IpcError> {
        self.validate()
            .map_err(|message| match self.unknown_action() {
                Some(id)
                    if message.starts_with(UNKNOWN_ACTION_ERROR)
                        && id.len() <= MAX_REFUSED_ID_DETAIL_BYTES =>
                {
                    IpcError::new(IpcErrorKind::MenuActionRefused, message)
                        .with_detail(serde_json::json!({ "id": id }))
                }
                _ => IpcError::from(message),
            })
    }

    pub fn enabled(&self, id: &str) -> bool {
        if let Some(path) = id.strip_prefix(actions::REPOSITORY_PREFIX) {
            return self.repositories.iter().any(|repo| repo.path == path);
        }
        if let Some(agent_id) = id.strip_prefix(actions::FOCUS_AGENT_PREFIX) {
            return self.agent_requests.iter().any(|req| req.id == agent_id);
        }
        self.enabled.iter().any(|entry| entry == id)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !matches!(
            self.status.tone.as_str(),
            "neutral" | "warning" | "busy" | "changed" | "clean"
        ) || !matches!(
            self.status.watch_status.as_str(),
            "unknown" | "watching" | "degraded"
        ) || [
            &self.status.repository,
            &self.status.branch,
            &self.status.headline,
            &self.status.primary_label,
        ]
        .iter()
        .any(|text| text.len() > 2048)
            || self
                .status
                .upstream
                .as_ref()
                .is_some_and(|text| text.len() > 2048)
            || self
                .status
                .operation
                .as_ref()
                .is_some_and(|text| text.len() > 2048)
            || self
                .status
                .activity
                .as_ref()
                .is_some_and(|text| text.len() > 2048)
        {
            return Err("Invalid status card presentation".into());
        }
        if self.enabled.len() > 128
            || self.checked.len() > 64
            || self.labels.len() > 64
            || self.repositories.len() > 64
            || self.repositories_hidden > 1_000_000
            || (self.repositories_hidden > 0 && self.repositories.len() < 64)
            || self.agent_requests.len() > MAX_MENU_AGENT_REQUESTS
            || self.agent_requests_hidden > MAX_AGENTS_WAITING
            || (self.agent_requests_hidden > 0
                && self.agent_requests.len() < MAX_MENU_AGENT_REQUESTS)
        {
            return Err("Native menu state exceeds its entry limit".into());
        }
        if let Some(id) = self.unknown_action() {
            return Err(format!(
                "{UNKNOWN_ACTION_ERROR}: {}",
                refused_id_display(id)
            ));
        }
        let mut labels = HashSet::new();
        for label in &self.labels {
            if label.text.len() > 2048 || !labels.insert(&label.id) {
                return Err("Native menu state contains an invalid label".into());
            }
        }
        let mut paths = HashSet::new();
        for repo in &self.repositories {
            if repo.path.is_empty()
                || repo.path.len() > 16384
                || repo.label.len() > 2048
                || !paths.insert(&repo.path)
            {
                return Err("Native menu state contains an invalid repository".into());
            }
            if repo.active != (self.active_path.as_ref() == Some(&repo.path)) {
                return Err("Native menu active repository does not match its path".into());
            }
            if repo.changed.is_some_and(|n| n > 1_000_000)
                || repo.conflicts.is_some_and(|n| n > 1_000_000)
            {
                return Err("Native menu repository counts exceed their limit".into());
            }
        }
        if self
            .active_path
            .as_ref()
            .is_some_and(|path| !paths.contains(path))
        {
            return Err("Native menu active repository is missing from the switcher".into());
        }
        if self
            .active_path
            .as_ref()
            .is_some_and(|path| path.len() > 16384)
            || self.tray_details.len() > 16
            || self.tray_details.iter().any(|text| text.len() > 2048)
            || self.tray_summary.text.len() > 2048
            || self.tray_detail.len() > 2048
            || self
                .tray_title
                .as_ref()
                .is_some_and(|title| title.chars().count() > 24)
        {
            return Err("Native menu text exceeds its limit".into());
        }
        if self.agents_waiting > MAX_AGENTS_WAITING
            || self.agents_running > MAX_AGENTS_WAITING
            || self.agents_informational > MAX_AGENTS_WAITING
        {
            return Err("Native menu agent count exceeds its limit".into());
        }
        let mut request_ids = HashSet::new();
        for req in &self.agent_requests {
            let invalid_repo_path = match req.repo_path {
                Some(ref path) => path.is_empty() || path.len() > 16384,
                None => false,
            };
            let invalid_detail = match req.detail {
                Some(ref text) => text.len() > 2048,
                None => false,
            };
            if req.id.is_empty()
                || req.id.len() > MAX_AGENT_REQUEST_ID_BYTES
                || req.id.chars().any(char::is_control)
                || !request_ids.insert(req.id.as_str())
                || !matches!(
                    req.source.as_str(),
                    "terminal" | "managed" | "inbox" | "external"
                )
                || !matches!(
                    req.provider.as_str(),
                    "claude" | "agy" | "codex" | "manvi" | "grok" | "shell" | "other"
                )
                || !matches!(req.urgency.as_str(), "blocking" | "error" | "informational")
                || req.agent_label.is_empty()
                || req.agent_label.len() > 2048
                || req.repo_label.len() > 2048
                || invalid_repo_path
                || req.reason.is_empty()
                || req.reason.len() > 2048
                || invalid_detail
            {
                return Err("Native menu state contains an invalid agent request".into());
            }
        }
        if self.accelerators.len() > 64 {
            return Err("Native menu overrides exceed their entry limit".into());
        }
        for accel in self.accelerators.values() {
            if accel.is_empty() || accel.len() > 64 || accel.chars().any(char::is_control) {
                return Err("Native menu accelerator override is invalid".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_is_useful_without_enabling_repository_mutations() {
        let state = MenuState::default();
        state.validate().unwrap();
        assert!(state.enabled(actions::OPEN));
        assert!(state.enabled(actions::WALKTHROUGH));
        assert!(state.enabled(actions::PERMISSIONS));
        assert!(!state.enabled(actions::FETCH));
        assert!(!state.enabled(actions::STASH_POP));
        assert!(!state.enabled(actions::OPERATION_ABORT));
    }

    #[test]
    fn a_hidden_count_is_only_honest_under_a_full_switcher() {
        let full = |n: usize| -> Vec<MenuRepository> {
            (0..n)
                .map(|i| MenuRepository {
                    path: format!("/r/{i}"),
                    ..Default::default()
                })
                .collect()
        };
        let mut state = MenuState {
            repositories: full(64),
            repositories_hidden: 936,
            ..Default::default()
        };
        assert!(state.validate().is_ok());
        // Rows left out while there was room for them is a dropped list
        // calling itself a summary.
        state.repositories = full(63);
        assert!(state.validate().is_err());
        state.repositories = full(64);
        state.repositories_hidden = 1_000_001;
        assert!(state.validate().is_err());
        // An older frontend that never sends the field still parses.
        let mut legacy = serde_json::to_value(MenuState::default()).unwrap();
        legacy.as_object_mut().unwrap().remove("repositoriesHidden");
        let parsed: MenuState = serde_json::from_value(legacy).unwrap();
        assert_eq!(parsed.repositories_hidden, 0);
    }

    #[test]
    fn rejects_unknown_oversized_and_duplicate_payloads() {
        let mut state = MenuState::default();
        state.enabled.push("unknown".into());
        assert!(state.validate().is_err());
        state = MenuState::default();
        state.checked.push(actions::FETCH.into());
        assert!(state.validate().is_err());
        state = MenuState::default();
        state.repositories = vec![
            MenuRepository {
                path: "/r/a".into(),
                ..Default::default()
            };
            2
        ];
        assert!(state.validate().is_err());
        state.repositories = vec![MenuRepository::default(); 65];
        assert!(state.validate().is_err());
        state = MenuState::default();
        state.active_path = Some("/missing".into());
        assert!(state.validate().is_err());
        state.repositories.push(MenuRepository {
            path: "/missing".into(),
            ..Default::default()
        });
        assert!(state.validate().is_err());
        state.repositories[0].active = true;
        assert!(state.validate().is_ok());
        state.tray_details = vec!["line".into(); 17];
        assert!(state.validate().is_err());
        assert_eq!(menu_text("A\tB\nC & D"), "A B C && D");
        // A repository name chooses its own text: no override reorders the menu.
        assert_eq!(menu_text("repo\u{202e}gnp.exe\u{200b}"), "repognp.exe");
        state = MenuState::default();
        state.status.operation = Some("x".repeat(2049));
        assert!(state.validate().is_err());
        state.status.operation = Some("Merge in progress".into());
        state.status.stashes = Some(2);
        state.status.elsewhere = 1;
        state.validate().unwrap();
    }

    #[test]
    fn agents_waiting_crosses_ipc_in_camel_case_and_defaults_when_absent() {
        let mut state = MenuState::default();
        assert_eq!(state.agents_waiting, 0);
        state.agents_waiting = 2;
        let mut wire = serde_json::to_value(&state).unwrap();
        assert_eq!(wire["agentsWaiting"], 2);
        // A renderer from before the field existed sends no such key. That
        // payload must still parse, as nobody waiting, rather than be refused
        // and leave every native surface frozen on its last accepted state.
        wire.as_object_mut().unwrap().remove("agentsWaiting");
        let older: MenuState = serde_json::from_value(wire).unwrap();
        assert_eq!(older.agents_waiting, 0);
        older.validate().unwrap();
    }

    #[test]
    fn agents_waiting_is_bounded() {
        let mut state = MenuState {
            agents_waiting: MAX_AGENTS_WAITING,
            ..MenuState::default()
        };
        state.validate().unwrap();
        state.agents_waiting = MAX_AGENTS_WAITING + 1;
        assert_eq!(
            state.validate(),
            Err("Native menu agent count exceeds its limit".into())
        );
        let negative = serde_json::json!({ "agentsWaiting": -1 });
        let mut wire = serde_json::to_value(MenuState::default()).unwrap();
        wire["agentsWaiting"] = negative["agentsWaiting"].clone();
        assert!(serde_json::from_value::<MenuState>(wire).is_err());
    }

    fn sample_request(id: &str) -> MenuAgentRequest {
        MenuAgentRequest {
            id: id.into(),
            source: "terminal".into(),
            provider: "claude".into(),
            agent_label: "Claude Code".into(),
            repo_label: "GitPulse".into(),
            repo_path: Some("/r/a".into()),
            urgency: "blocking".into(),
            reason: "Needs your permission".into(),
            detail: Some("Run cargo test".into()),
            at_ms: Some(1_700_000_000_000),
        }
    }

    #[test]
    fn agent_request_fields_default_for_legacy_renderers_and_validate_bounds() {
        let mut wire = serde_json::to_value(MenuState::default()).unwrap();
        let obj = wire.as_object_mut().unwrap();
        for key in [
            "agentRequests",
            "agentRequestsHidden",
            "agentsRunning",
            "agentsInformational",
        ] {
            assert!(obj.contains_key(key), "missing {key}");
            obj.remove(key);
        }
        let legacy: MenuState = serde_json::from_value(wire).unwrap();
        assert!(legacy.agent_requests.is_empty());
        assert_eq!(legacy.agent_requests_hidden, 0);
        assert_eq!(legacy.agents_running, 0);
        assert_eq!(legacy.agents_informational, 0);
        legacy.validate().unwrap();

        let mut state = MenuState {
            agent_requests: (0..MAX_MENU_AGENT_REQUESTS)
                .map(|i| sample_request(&format!("term:{i}")))
                .collect(),
            agent_requests_hidden: 2,
            agents_running: 4,
            agents_informational: 1,
            ..Default::default()
        };
        state.validate().unwrap();
        assert!(state.enabled("focus-agent:term:0"));
        assert!(!state.enabled("focus-agent:missing"));

        // Hidden > 0 when fewer than MAX_MENU_AGENT_REQUESTS are shown is dishonest.
        state.agent_requests.pop();
        assert_eq!(
            state.validate(),
            Err("Native menu state exceeds its entry limit".into())
        );

        // Exceeding MAX_MENU_AGENT_REQUESTS is rejected.
        state.agent_requests_hidden = 0;
        state.agent_requests.push(sample_request("term:7"));
        state.agent_requests.push(sample_request("term:8"));
        assert_eq!(
            state.validate(),
            Err("Native menu state exceeds its entry limit".into())
        );

        // Agent count bounds.
        state = MenuState::default();
        state.agents_running = MAX_AGENTS_WAITING + 1;
        assert_eq!(
            state.validate(),
            Err("Native menu agent count exceeds its limit".into())
        );
        state.agents_running = 0;
        state.agents_informational = MAX_AGENTS_WAITING + 1;
        assert_eq!(
            state.validate(),
            Err("Native menu agent count exceeds its limit".into())
        );
    }

    #[test]
    fn rejects_invalid_or_duplicate_agent_requests() {
        type RequestMutator = fn(&mut MenuAgentRequest);
        let cases: Vec<(&str, RequestMutator)> = vec![
            ("empty id", |r| r.id.clear()),
            ("oversized id", |r| {
                r.id = "x".repeat(MAX_AGENT_REQUEST_ID_BYTES + 1)
            }),
            ("control char id", |r| r.id = "term:1\n".into()),
            ("unknown source", |r| r.source = "daemon".into()),
            ("unknown provider", |r| r.provider = "unknown".into()),
            ("legacy action_needed urgency", |r| {
                r.urgency = "action_needed".into()
            }),
            ("empty agent label", |r| r.agent_label.clear()),
            ("oversized agent label", |r| {
                r.agent_label = "a".repeat(2049)
            }),
            ("oversized repo label", |r| r.repo_label = "r".repeat(2049)),
            ("empty repo path", |r| r.repo_path = Some(String::new())),
            ("oversized repo path", |r| {
                r.repo_path = Some("p".repeat(16385))
            }),
            ("empty reason", |r| r.reason.clear()),
            ("oversized reason", |r| r.reason = "q".repeat(2049)),
            ("oversized detail", |r| r.detail = Some("d".repeat(2049))),
        ];
        for (name, mutate) in cases {
            let mut req = sample_request("term:1");
            mutate(&mut req);
            let state = MenuState {
                agent_requests: vec![req],
                ..Default::default()
            };
            assert_eq!(
                state.validate(),
                Err("Native menu state contains an invalid agent request".into()),
                "case {name}"
            );
        }
        let dup = MenuState {
            agent_requests: vec![sample_request("term:dup"), sample_request("term:dup")],
            ..Default::default()
        };
        assert_eq!(
            dup.validate(),
            Err("Native menu state contains an invalid agent request".into())
        );
    }
}
