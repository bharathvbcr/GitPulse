//! Centralized multi-window coordinator for detached DiffViewer and TerminalPanel windows.
//!
//! Manages short opaque handoff tokens (with a 60-second TTL so unclaimed tokens
//! cannot leak memory), routes focus and cross-surface navigation requests back
//! to the main window, and broadcasts live main-to-popout diff selection updates.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Runtime, State};

use super::DesktopState;

/// Unclaimed handoff tokens expire after 60 seconds to prevent memory leaks.
pub const HANDOFF_TTL: Duration = Duration::from_secs(60);

/// Event emitted to all windows when the main window's active diff selection changes.
pub const DIFF_SELECTION_CHANGED_EVENT: &str = "waylode:diff-selection-changed";

/// Event emitted to the main window when a detached window requests cross-surface focus.
pub const POPOUT_FOCUS_MAIN_EVENT: &str = "waylode:popout-focus-main";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffHandoffContext {
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub commit_id: Option<String>,
    #[serde(default)]
    pub compare_base: Option<String>,
    #[serde(default)]
    pub is_staged: bool,
    #[serde(default)]
    pub selection_kind: Option<String>,
    #[serde(default)]
    pub ignore_whitespace: Option<bool>,
    #[serde(default)]
    pub view_mode: Option<String>,
    #[serde(default)]
    pub follow_main: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalHandoffContext {
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub launcher: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub start_dir: Option<String>,
    #[serde(default)]
    pub checkout: Option<String>,
    #[serde(default)]
    pub section: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PopoutHandoffPayload {
    pub kind: String,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub diff: Option<DiffHandoffContext>,
    #[serde(default)]
    pub terminal: Option<TerminalHandoffContext>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PopoutCreateResponse {
    pub token: String,
    pub label: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PopoutFocusAction {
    #[serde(default)]
    pub surface: Option<String>,
    #[serde(default)]
    pub tab: Option<String>,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub line: Option<u32>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub mavi_prompt: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffSelectionBroadcast {
    pub repo_path: String,
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub commit_id: Option<String>,
    #[serde(default)]
    pub compare_base: Option<String>,
    #[serde(default)]
    pub is_staged: bool,
    #[serde(default)]
    pub selection_kind: Option<String>,
    #[serde(default)]
    pub ignore_whitespace: Option<bool>,
}

struct StoredHandoff {
    payload: PopoutHandoffPayload,
    created_at: Instant,
}

#[derive(Default)]
pub struct WindowCoordinator {
    handoffs: Mutex<HashMap<String, StoredHandoff>>,
    seq: AtomicU64,
}

fn validate_popout_kind(kind: &str) -> Result<&str, String> {
    match kind {
        "diff" | "terminal" => Ok(kind),
        other => Err(format!("Unsupported popout kind: {other}")),
    }
}

pub fn format_popout_title(kind: &str, repo_path: Option<&str>) -> String {
    let base = if kind == "diff" {
        "Waylode Diff"
    } else {
        "Waylode Terminal"
    };
    let Some(raw) = repo_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return base.to_string();
    };
    let leaf = raw
        .split(['/', '\\'])
        .filter(|segment| !segment.is_empty())
        .next_back();
    match leaf {
        Some(name) => format!("{base} — {name}"),
        None => base.to_string(),
    }
}

impl WindowCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn create(&self, payload: PopoutHandoffPayload) -> Result<PopoutCreateResponse, String> {
        self.create_at(payload, Instant::now())
    }

    fn create_at(
        &self,
        mut payload: PopoutHandoffPayload,
        now: Instant,
    ) -> Result<PopoutCreateResponse, String> {
        let kind = validate_popout_kind(payload.kind.trim())?.to_string();
        payload.kind = kind.clone();
        payload.repo_path = payload
            .repo_path
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());

        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let token = format!(
            "po-{seq:x}-{:x}",
            nanos ^ (seq.wrapping_mul(0x9e37_79b9_7f4a_7c15))
        );
        let label = format!("waylode-popout-{kind}-{seq}");
        let title = format_popout_title(&kind, payload.repo_path.as_deref());

        let mut guard = self
            .handoffs
            .lock()
            .map_err(|_| "WindowCoordinator lock poisoned".to_string())?;
        Self::prune_expired(&mut guard, now);
        guard.insert(
            token.clone(),
            StoredHandoff {
                payload,
                created_at: now,
            },
        );

        Ok(PopoutCreateResponse {
            token,
            label,
            title,
        })
    }

    pub fn claim(&self, token: &str) -> Result<PopoutHandoffPayload, String> {
        self.claim_at(token, Instant::now())
    }

    fn claim_at(&self, token: &str, now: Instant) -> Result<PopoutHandoffPayload, String> {
        let key = token.trim();
        if key.is_empty() {
            return Err("Missing handoff token.".to_string());
        }
        let mut guard = self
            .handoffs
            .lock()
            .map_err(|_| "WindowCoordinator lock poisoned".to_string())?;
        Self::prune_expired(&mut guard, now);
        match guard.remove(key) {
            Some(entry) => Ok(entry.payload),
            None => Err("Handoff token is invalid or has expired.".to_string()),
        }
    }

    fn prune_expired(map: &mut HashMap<String, StoredHandoff>, now: Instant) {
        map.retain(|_, entry| now.saturating_duration_since(entry.created_at) < HANDOFF_TTL);
    }

    #[cfg(test)]
    fn pending_count(&self) -> usize {
        self.handoffs.lock().map(|g| g.len()).unwrap_or(0)
    }
}

#[tauri::command]
pub fn cmd_popout_create(
    state: State<'_, DesktopState>,
    payload: PopoutHandoffPayload,
) -> Result<PopoutCreateResponse, String> {
    state.window_coordinator.create(payload)
}

#[tauri::command]
pub fn cmd_popout_claim(
    state: State<'_, DesktopState>,
    token: String,
) -> Result<PopoutHandoffPayload, String> {
    state.window_coordinator.claim(&token)
}

#[tauri::command]
pub fn cmd_popout_focus_main<R: Runtime>(
    app: AppHandle<R>,
    action: Option<PopoutFocusAction>,
) -> Result<(), String> {
    super::reveal_main(&app)?;
    if let Some(focus_action) = action {
        app.emit_to("main", POPOUT_FOCUS_MAIN_EVENT, focus_action)
            .map_err(|error| format!("Could not deliver focus action to main window: {error}"))?;
    }
    Ok(())
}

#[tauri::command]
pub fn cmd_popout_broadcast_diff_selection<R: Runtime>(
    app: AppHandle<R>,
    payload: DiffSelectionBroadcast,
) -> Result<(), String> {
    app.emit(DIFF_SELECTION_CHANGED_EVENT, payload)
        .map_err(|error| format!("Could not broadcast diff selection: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_diff_payload() -> PopoutHandoffPayload {
        PopoutHandoffPayload {
            kind: "diff".to_string(),
            repo_path: Some("/work/deeply/nested/repo".to_string()),
            diff: Some(DiffHandoffContext {
                file_path: Some("src/lib/components/PopoutShell.svelte".to_string()),
                commit_id: None,
                compare_base: None,
                is_staged: false,
                selection_kind: Some("file".to_string()),
                ignore_whitespace: Some(false),
                view_mode: Some("split".to_string()),
                follow_main: Some(true),
            }),
            terminal: None,
        }
    }

    #[test]
    fn create_and_claim_round_trips_and_is_single_use() {
        let coordinator = WindowCoordinator::new();
        let created = coordinator.create(sample_diff_payload()).expect("create");
        assert!(created.token.starts_with("po-"));
        assert!(created.label.starts_with("waylode-popout-diff-"));
        assert_eq!(created.title, "Waylode Diff — repo");
        assert_eq!(coordinator.pending_count(), 1);

        let claimed = coordinator.claim(&created.token).expect("claim");
        assert_eq!(claimed.kind, "diff");
        assert_eq!(
            claimed.repo_path.as_deref(),
            Some("/work/deeply/nested/repo")
        );
        assert_eq!(
            claimed.diff.as_ref().and_then(|d| d.file_path.as_deref()),
            Some("src/lib/components/PopoutShell.svelte")
        );
        assert_eq!(coordinator.pending_count(), 0);

        let second = coordinator.claim(&created.token);
        assert!(second.is_err());
    }

    #[test]
    fn unclaimed_tokens_expire_after_sixty_seconds() {
        let coordinator = WindowCoordinator::new();
        let start = Instant::now();
        let created = coordinator
            .create_at(sample_diff_payload(), start)
            .expect("create");

        let expired = coordinator.claim_at(&created.token, start + HANDOFF_TTL);
        assert!(expired.is_err());
        assert_eq!(coordinator.pending_count(), 0);
    }

    #[test]
    fn create_prunes_stale_unclaimed_tokens() {
        let coordinator = WindowCoordinator::new();
        let start = Instant::now();
        let first = coordinator
            .create_at(sample_diff_payload(), start)
            .expect("first");
        let second = coordinator
            .create_at(
                PopoutHandoffPayload {
                    kind: "terminal".to_string(),
                    repo_path: Some("C:\\work\\app\\".to_string()),
                    diff: None,
                    terminal: Some(TerminalHandoffContext {
                        session_id: Some("term-42".to_string()),
                        launcher: Some("shell".to_string()),
                        title: Some("zsh".to_string()),
                        start_dir: None,
                        checkout: None,
                        section: Some("shell".to_string()),
                    }),
                },
                start + HANDOFF_TTL + Duration::from_secs(1),
            )
            .expect("second");

        assert_eq!(second.title, "Waylode Terminal — app");
        assert_eq!(coordinator.pending_count(), 1);
        assert!(coordinator
            .claim_at(&first.token, start + HANDOFF_TTL + Duration::from_secs(2))
            .is_err());
        let claimed = coordinator
            .claim_at(&second.token, start + HANDOFF_TTL + Duration::from_secs(2))
            .expect("claim second");
        assert_eq!(
            claimed
                .terminal
                .as_ref()
                .and_then(|t| t.session_id.as_deref()),
            Some("term-42")
        );
    }

    #[test]
    fn rejects_invalid_kind_and_empty_token() {
        let coordinator = WindowCoordinator::new();
        let bad = coordinator.create(PopoutHandoffPayload {
            kind: "unknown".to_string(),
            repo_path: None,
            diff: None,
            terminal: None,
        });
        assert!(bad.is_err());
        assert!(coordinator.claim("   ").is_err());
    }
}
