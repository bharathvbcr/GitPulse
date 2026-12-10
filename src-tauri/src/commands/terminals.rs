//! Embedded terminal commands and Manvi run actions.

use super::*;
use crate::ipc_error::CommandError;

// ---------------------------------------------------------------------------
// Terminal: interactive PTY sessions plus bounded one-shot execution.
// The interactive shell is intentionally *not* gate-routed (a shell can run
// anything, so claiming otherwise would be a check that cannot run reporting
// what a check that ran reports); one-shot git commands still pass through
// harness::guard_command. See `terminal/mod.rs` for the full story.
// ---------------------------------------------------------------------------

/// Spawns an interactive shell in the open repository inside a real PTY.
/// Output streams back on `on_output`, a channel of raw bytes that belongs to
/// this session alone and is open before the shell starts, so its first prompt
/// cannot be missed; exit lands as a `terminal-exit` event keyed by the
/// returned session id, after the channel's last message.
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_terminal_spawn(
    app: AppHandle,
    state: State<'_, crate::terminal::TerminalSessions>,
    repo_path: String,
    rows: u16,
    cols: u16,
    program: Option<String>,
    args: Option<Vec<String>>,
    env: Option<std::collections::HashMap<String, String>>,
    permission_mode: Option<String>,
    acknowledged: Option<bool>,
    start_dir: Option<String>,
    resume: Option<crate::terminal::TerminalResume>,
    session_id: Option<String>,
    reopen_row_id: Option<String>,
    purpose: Option<String>,
    on_output: crate::terminal::OutputChannel,
) -> Result<crate::terminal::TerminalSpawned, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        // Judged first, before anything reads settings or spawns: a purpose
        // this build does not know is refused, never ignored. It selects the
        // model (`model_for_launch`) and nothing else below.
        let purpose = crate::tool_config::LaunchPurpose::parse(purpose.as_deref())
            .map_err(CommandError::plain)?;
        // Expanded here, at the boundary, rather than in the caller: the flags
        // for a mode and for resuming/starting a conversation are the
        // workbench's single table (`terminal_command::interactive_args`) and
        // the frontend never carries raw session/resume flags (`S2-07`).
        //
        // On the blocking pool with the spawn, not before it: the settings
        // file is read and the hook binary is looked for on disk, and an
        // `async fn` doing either parks a Tauri async-runtime worker.
        let enforced_isolation =
            crate::isolation::effective::effective_isolation_policy_with_floor()
                .map_err(CommandError::plain)?;
        let strict_hooks = enforced_isolation
            .floor
            .as_ref()
            .is_some_and(|f| f.require_strict_hooks);
        let gated_tool_patterns: &[String] = enforced_isolation
            .floor
            .as_ref()
            .map(|f| f.gated_tool_patterns.as_slice())
            .unwrap_or(&[]);
        let defaults = crate::tool_config::agent_defaults();
        let sources = defaults.claude_setting_sources_arg();
        // Inject launch-time PreToolUse guard hooks for supported hosts
        // (Claude Code via `--settings`, Codex via `-c` config overrides) even
        // when the user's profile has not enabled the Waylode plugin manually.
        let hook = match program.as_deref() {
            Some(provider) => {
                crate::workbench::claude_hook::for_launch_strict(provider.trim(), strict_hooks)
                    .map_err(CommandError::plain)?
            }
            None => crate::workbench::claude_hook::HookInjection::NotApplicable,
        };
        let checkout_for_resume = {
            let base = std::path::PathBuf::from(&repo_path);
            match start_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != ".")
            {
                Some(sub) => base.join(sub),
                None => base,
            }
        };
        let is_fork = resume.as_ref().is_some_and(|r| r.fork);
        let args = match crate::workbench::terminal_command::interactive_args(
            program.as_deref(),
            permission_mode.as_deref(),
            acknowledged.unwrap_or(false),
            &crate::workbench::terminal_command::LaunchOptions {
                notify: crate::tool_config::session_alerts().configure_agents,
                setting_sources: sources.as_deref(),
                model: program
                    .as_deref()
                    .and_then(|launcher| defaults.model_for_launch(launcher, purpose)),
                hook: hook.binary(),
                strict_hooks,
                gated_tool_patterns,
            },
            &checkout_for_resume,
            resume.as_ref().map(|r| r.session_id.as_str()),
            session_id.as_deref(),
            is_fork,
            args,
        ) {
            Ok(built) => built,
            Err(message) => {
                if let Some(ref row_id) = reopen_row_id {
                    if state
                        .session_ledger()
                        .record_reopen_failure(row_id, message.clone())
                        .is_some()
                    {
                        state.session_ledger().emit_view(&app);
                    }
                }
                return Err(CommandError::plain(message));
            }
        };
        let (args, isolation) =
            crate::workbench::terminal_command::apply_isolation_posture_with_floor(
                program.as_deref(),
                permission_mode.as_deref(),
                &checkout_for_resume,
                &enforced_isolation.policy,
                enforced_isolation.floor.as_ref(),
                args,
            )
            .map_err(CommandError::plain)?;
        let native_id = if is_fork {
            session_id
        } else {
            resume.map(|r| r.session_id).or(session_id)
        };
        // The spawn owner records the session in the ledger; these are the
        // facts only this command knows.
        let spawned = match crate::terminal::spawn_session_recorded_isolated(
            &app,
            &state,
            &repo_path,
            start_dir.as_deref(),
            rows,
            cols,
            program.clone(),
            args,
            env,
            crate::terminal::OutputSink::channel(on_output),
            crate::terminal::session_ledger::SpawnHints {
                native_id,
                mode: permission_mode,
                reopen_row_id: reopen_row_id.clone(),
                // The launcher the tab strip asked for, by name. A program that
                // is not one of those names is a shell, whatever it is called.
                launcher: program
                    .as_deref()
                    .map(str::trim)
                    .and_then(crate::terminal::session_identity::Launcher::from_name),
                placement: None,
            },
            isolation,
        ) {
            Ok(spawned) => spawned,
            Err(error) => {
                if let Some(ref row_id) = reopen_row_id {
                    if state
                        .session_ledger()
                        .record_reopen_failure(row_id, error.message().to_owned())
                        .is_some()
                    {
                        state.session_ledger().emit_view(&app);
                    }
                }
                return Err(error);
            }
        };
        Ok(spawned)
    })
    .await
}

/// What a live session is running and where, read once on request: the
/// foreground program, whether it is a job under the shell, and its working
/// directory — inside the repository or not.
///
/// The terminal commands below this one do not use `off_thread`: it is tokio's
/// shared blocking pool, which git commands can hold for minutes, wrapped in a
/// git admission scope a PTY has no use for. They run on `terminal::executor`
/// instead (a lane per session for keystrokes and resizes, a control pool for
/// the rest), and the frontend's five-second deadlines are measured against
/// that, not against the slowest git command in flight.
#[tauri::command(async)]
pub async fn cmd_terminal_context(
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
) -> Result<crate::terminal::TerminalContext, String> {
    crate::terminal::control_async(&state, "terminal_context", move |state| {
        crate::terminal::session_context(state, &session_id)
    })
    .await
}

/// Silent loopback TCP `LISTEN` ports owned by `session_id` and its descendants,
/// queried directly via kernel socket tables without spawning `lsof`.
#[tauri::command(async)]
pub async fn cmd_terminal_listening_ports(
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
) -> Result<Vec<u16>, String> {
    crate::terminal::control_async(&state, "terminal_listening_ports", move |state| {
        crate::terminal::session_listening_ports(state, &session_id)
    })
    .await
}

/// Batched loopback TCP `LISTEN` port probe for multiple terminal sessions,
/// sharing one host RPC round trip and one cached host process-table snapshot.
#[tauri::command(async)]
pub async fn cmd_terminal_listening_ports_batch(
    state: State<'_, crate::terminal::TerminalSessions>,
    session_ids: Vec<String>,
) -> Result<std::collections::HashMap<String, Vec<u16>>, String> {
    crate::terminal::control_async(&state, "terminal_listening_ports_batch", move |state| {
        crate::terminal::session_listening_ports_batch(state, &session_ids)
    })
    .await
}

/// The newest `max_bytes` of a session's saved output (default and ceiling:
/// `MAX_TRANSCRIPT_TAIL_BYTES`), for a session still running or one that has
/// ended, including one that ended before the app or the terminal host
/// restarted. Read-only: it never attaches. `redact` masks secrets in the
/// host before the bytes leave it. `run_id` names the run the caller is asking
/// about: terminal ids repeat across reboots, so with it a session that a later
/// one reused answers `reused`, never the other session's output. The answer
/// says which of found, missing, unreadable (and why), reused and unavailable
/// (no host) it is; see `terminal::TranscriptRead`.
fn default_transcript_redact(redact: Option<bool>) -> bool {
    redact.unwrap_or(true)
}

#[tauri::command(async)]
pub async fn cmd_terminal_transcript(
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
    max_bytes: Option<usize>,
    redact: Option<bool>,
    run_id: Option<String>,
) -> Result<crate::terminal::TranscriptRead, String> {
    crate::terminal::control_async(&state, "terminal_transcript", move |state| {
        crate::terminal::session_transcript(
            state,
            &session_id,
            max_bytes.unwrap_or(crate::terminal::MAX_TRANSCRIPT_TAIL_BYTES),
            default_transcript_redact(redact),
            run_id.as_deref(),
        )
    })
    .await
}

/// Every live terminal session, including ones started by a page that has
/// since been reloaded — which the renderer cannot otherwise know exist, and
/// which still count against the shared session limit.
#[tauri::command(async)]
pub async fn cmd_terminal_sessions(
    state: State<'_, crate::terminal::TerminalSessions>,
) -> Result<Vec<crate::terminal::TerminalListing>, String> {
    crate::terminal::control_async(&state, "terminal_sessions", |state| {
        crate::terminal::list_sessions(state)
    })
    .await
}

/// Replays buffered terminal supervision events (child spawns, redacted
/// commands, gate verdicts, exits, closes) with `seq > after_seq`, hydrating
/// both live and recently completed child shells after headless MCP runs.
#[tauri::command(async)]
pub async fn cmd_terminal_supervision_replay(
    state: State<'_, crate::terminal::TerminalSessions>,
    after_seq: Option<u64>,
) -> Result<Vec<crate::terminal::supervision::SupervisionEvent>, String> {
    let cursor = after_seq.unwrap_or(0);
    crate::terminal::control_async(&state, "terminal_supervision_replay", move |state| {
        state.supervision_replay(cursor)
    })
    .await
}

/// Shows a session a reloaded page left running in a new tab, from now on on
/// `on_output`. Refused for a session a tab still holds. When `since_offset`
/// is supplied and falls inside the host's 512 KiB ring, only unseen delta
/// bytes after `since_offset` are replayed.
#[tauri::command(async)]
pub async fn cmd_terminal_attach(
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
    rows: u16,
    cols: u16,
    since_offset: Option<u64>,
    on_output: crate::terminal::OutputChannel,
) -> Result<crate::terminal::TerminalSpawned, String> {
    crate::terminal::control_async(&state, "terminal_attach", move |state| {
        crate::terminal::attach_session_since(
            state,
            &session_id,
            rows,
            cols,
            since_offset,
            crate::terminal::OutputSink::channel(on_output),
        )
    })
    .await
}

/// Atomically persists a serialized xterm.js scrollback snapshot for
/// `session_id` alongside its last acknowledged host `written_offset` and
/// terminal dimensions (`rows` x `cols`).
#[tauri::command(async)]
pub async fn cmd_terminal_save_snapshot(
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
    data: String,
    written_offset: u64,
    rows: u16,
    cols: u16,
) -> Result<(), String> {
    crate::terminal::control_async(&state, "terminal_save_snapshot", move |state| {
        let Some(store) = state.snapshots() else {
            return Ok(());
        };
        store.save(&session_id, data, written_offset, rows, cols)
    })
    .await
}

/// Loads a previously persisted xterm.js scrollback snapshot for `session_id`,
/// or `None` if absent, expired, or invalid.
#[tauri::command(async)]
pub async fn cmd_terminal_load_snapshot(
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
) -> Result<Option<crate::terminal::snapshots::PersistedTerminalSnapshot>, String> {
    crate::terminal::control_async(&state, "terminal_load_snapshot", move |state| {
        let Some(store) = state.snapshots() else {
            return Ok(None);
        };
        store.load(&session_id)
    })
    .await
}

/// Deletes the persisted xterm.js scrollback snapshot for `session_id`, if any.
#[tauri::command(async)]
pub async fn cmd_terminal_delete_snapshot(
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
) -> Result<(), String> {
    crate::terminal::control_async(&state, "terminal_delete_snapshot", move |state| {
        let Some(store) = state.snapshots() else {
            return Ok(());
        };
        store.delete(&session_id)
    })
    .await
}

/// Feeds keystrokes into a live session's PTY, in the order the calls arrive.
#[tauri::command(async)]
pub async fn cmd_terminal_write(
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
    data: String,
    binary: Option<bool>,
) -> Result<(), String> {
    crate::terminal::write_async(&state, session_id, data, binary.unwrap_or(false)).await
}

/// Validates and feeds a programmatic reference (element context, `@file`, or
/// bracketed code block) into a live session's PTY, rejecting C0, DEL, and C1
/// control characters and single-line newlines on the host before writing.
#[tauri::command(async)]
pub async fn cmd_terminal_write_reference(
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
    data: String,
    bracketed: Option<bool>,
) -> Result<(), String> {
    crate::terminal::write_reference_async(&state, session_id, data, bracketed.unwrap_or(false))
        .await
}

/// Wakes an idle `agy` terminal tab when unread peer messages are waiting in
/// `agent_mailbox`, without claiming mailbox envelopes upfront and only after
/// verifying `"agy"` is the foreground process under the session's child mutex.
#[tauri::command(async)]
pub async fn cmd_terminal_deliver_peer(
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
    provider_session_id: String,
) -> Result<bool, String> {
    crate::terminal::deliver_peer_wake_async(&state, session_id, provider_session_id).await
}

/// Peer-inbox wakes waiting for an `agy` tab, and the `auto_wake` its peer
/// record holds. A tab calls this when it mounts or learns its conversation id,
/// so a wake that arrived while it was unmounted or the window hibernated is not lost.
#[tauri::command(async)]
pub async fn cmd_peer_inbox_pending(
    state: State<'_, crate::terminal::TerminalSessions>,
    desktop: State<'_, crate::desktop::DesktopState>,
    session_id: String,
    provider_session_id: Option<String>,
    repo_path: Option<String>,
) -> Result<crate::desktop::peer_wake::PeerInboxPending, String> {
    let queue = desktop.peer_wakes.clone();
    crate::terminal::control_async(&state, "peer_inbox_pending", move |_state| {
        Ok(crate::desktop::peer_wake::inbox_pending(
            &queue,
            &session_id,
            provider_session_id.as_deref(),
            repo_path.as_deref(),
        ))
    })
    .await
}

/// Stores the pill's Auto-wake choice on the tab's peer record (a person's write).
#[tauri::command(async)]
pub async fn cmd_peer_set_auto_wake(
    state: State<'_, crate::terminal::TerminalSessions>,
    repo_path: String,
    session_id: String,
    enabled: bool,
) -> Result<bool, String> {
    crate::terminal::control_async(&state, "peer_set_auto_wake", move |_state| {
        crate::desktop::peer_wake::set_auto_wake(&repo_path, &session_id, enabled)
    })
    .await
}

/// One split group as the terminal panel sends it: backend session ids in pane order.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct SplitGroupInput {
    pub group_id: String,
    pub members: Vec<String>,
}

/// Publishes which of this panel's terminal sessions share a split group, so the agents in those
/// panes can find each other (`waylode_agent_peers split="mine"`, `to_peer: "split:mine"`).
///
/// Only sessions this app's terminal host holds, still running, for `repo_path`'s repository are
/// kept; the rest are dropped and counted, so a page cannot place another app's or another
/// repository's session in a group. An empty `sessions` withdraws the panel's entry.
#[tauri::command(async)]
pub async fn cmd_terminal_publish_split_groups(
    state: State<'_, crate::terminal::TerminalSessions>,
    repo_path: String,
    panel_key: String,
    sessions: Vec<String>,
    groups: Vec<SplitGroupInput>,
) -> Result<serde_json::Value, String> {
    crate::repository_trust::require(std::path::Path::new(&repo_path))
        .map_err(CommandError::into_message)?;
    let listed = crate::terminal::control_async(&state, "terminal_sessions", |state| {
        crate::terminal::list_sessions(state)
    })
    .await?;
    tokio::task::spawn_blocking(move || {
        let want = crate::engine::git_cli::resolve_git_common_dir(std::path::Path::new(&repo_path))
            .map_err(CommandError::into_message)?;
        let owned = crate::engine::agent_bus::split_groups::owned_sessions(
            listed
                .iter()
                .map(|s| (s.id.as_str(), s.repo.as_str(), s.ending)),
            &want,
            &mut |repo| {
                crate::engine::git_cli::resolve_git_common_dir(std::path::Path::new(repo)).ok()
            },
        );
        let asked = sessions.len();
        let kept: Vec<String> = sessions.into_iter().filter(|s| owned.contains(s)).collect();
        let dropped = asked - kept.len();
        let groups = groups
            .into_iter()
            .map(|g| crate::engine::agent_bus::split_groups::SplitGroup {
                group_id: g.group_id,
                members: g.members,
            })
            .collect();
        let outcome =
            crate::engine::agent_bus::split_groups::publish(&repo_path, &panel_key, kept, groups)
                .map_err(CommandError::into_message)?;
        Ok(serde_json::json!({
            "sessions": outcome.sessions,
            "groups": outcome.groups,
            "pruned_publishers": outcome.pruned_publishers,
            "dropped_sessions": dropped,
        }))
    })
    .await
    .map_err(|e| format!("publishing split groups did not finish: {e}"))?
}

/// Resizes a live session's PTY to the frontend grid.
#[tauri::command(async)]
pub async fn cmd_terminal_resize(
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
    rows: u16,
    cols: u16,
) -> Result<(), String> {
    crate::terminal::resize_async(&state, session_id, rows, cols).await
}

/// The grid of a pane, in cells.
#[derive(serde::Deserialize)]
pub struct SplitChildGrid {
    rows: u16,
    cols: u16,
}

/// Tells a session the grids its next split children will be shown at, in
/// spawn order (none: it will show none), so a child spawned beside it starts
/// at the size it is adopted at instead of being resized by its adoption. A
/// list, not one grid, because an agent spawns children back to back, faster
/// than the view lays the first out; each split child takes one entry. The view
/// reports this whenever the layout changes. It resizes nothing: it is the
/// app's record of a pane, so it neither takes the geometry lane nor reaches
/// the terminal host. Answers whether the session is known: `false` means the
/// report did not land and the view must send it again.
#[tauri::command(async)]
pub async fn cmd_terminal_set_split_child_grid(
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
    grids: Option<Vec<SplitChildGrid>>,
    seen_seq: Option<u64>,
    seen_seqs: Option<Vec<u64>>,
) -> Result<bool, String> {
    let grids: Vec<(u16, u16)> = grids
        .unwrap_or_default()
        .into_iter()
        .map(|g| (g.rows, g.cols))
        .collect();
    // Bounded like the unseen list it is matched against: more cannot name a child the backend still holds.
    let seen_seqs: Vec<u64> = seen_seqs
        .unwrap_or_default()
        .into_iter()
        .take(crate::terminal::orchestrate::MAX_SPLIT_GRID_UNSEEN)
        .collect();
    Ok(state.orchestration().set_split_child_grids_seen(
        &session_id,
        &grids,
        seen_seq.unwrap_or(0),
        &seen_seqs,
    ))
}

/// Leaves a session running with no view, for a tab that went away without
/// being closed. Returns whether there was a live session to detach.
#[tauri::command(async)]
pub async fn cmd_terminal_detach(
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
) -> Result<bool, String> {
    crate::terminal::control_async(&state, "terminal_detach", move |state| {
        crate::terminal::detach_session(state, &session_id)
    })
    .await
}

/// Kills a session's shell and frees its slot.
///
/// A close waits out a hangup grace and polls for cleanup for seconds, which is
/// why it is on the control pool and never on a session's input lane.
///
/// `origin` says which route asked (`terminal::KillOrigin`); a caller that
/// does not say is `unspecified` and treated as a direct close. A session that
/// is protected from a batch route (`batch_close`, `stop_children`) is left
/// running and the call answers `skipped_protected`, so a batch can report
/// what it skipped without reading an error's text.
#[tauri::command(async)]
pub async fn cmd_terminal_kill(
    app: AppHandle,
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
    origin: Option<crate::terminal::KillOrigin>,
) -> Result<crate::terminal::KillOutcome, String> {
    let origin = origin.unwrap_or_default();
    let ledger = state.session_ledger().clone();
    let kill_id = session_id.clone();
    let outcome = crate::terminal::control_async(&state, "terminal_kill", move |state| {
        crate::terminal::kill_session(state, &kill_id, origin)
    })
    .await?;
    if outcome == crate::terminal::KillOutcome::Killed && ledger.mark_user_closed(&session_id) {
        ledger.emit_view(&app);
    }
    Ok(outcome)
}

/// What `cmd_mavi_close_thread_children` did.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviThreadChildrenClosed {
    /// Orchestrated children of the thread that were stopped.
    pub closed: usize,
    /// Children left running because the user protected them.
    pub skipped_protected: usize,
}

/// Stops every live terminal child the Mavi thread `thread_key` spawned (the
/// children owned by `ext-mavi-<thread_key>`), leaving protected sessions
/// running. The page calls it when the user forgets or deletes a thread, never
/// on interrupt or stop. An invalid key is an error; children of any other
/// owner are never touched.
#[tauri::command(async)]
pub async fn cmd_mavi_close_thread_children(
    app: AppHandle,
    state: State<'_, crate::terminal::TerminalSessions>,
    thread_key: String,
) -> Result<MaviThreadChildrenClosed, String> {
    let owner = crate::terminal::orchestrate::mavi_owner_key(&thread_key)
        .ok_or_else(|| "That is not a Mavi thread key.".to_string())?;
    let ui = crate::terminal::orchestrate::AppOrchestrateUiSink::new(app);
    let summary =
        crate::terminal::control_async(&state, "mavi_close_thread_children", move |state| {
            crate::terminal::orchestrate::close_owner_children(state, &ui, &owner)
        })
        .await?;
    Ok(MaviThreadChildrenClosed {
        closed: summary.closed,
        skipped_protected: summary.skipped_protected,
    })
}

/// This machine's own names for the terminal's OSC 7 host check, read fresh on
/// every call. The frontend caches them and asks again when a named host
/// misses, so a network rename of the Mac does not drop a new shell's folder.
/// `alerts::scan` owns the names; the PTY scanner uses the same ones.
#[tauri::command]
pub fn cmd_terminal_local_hostnames() -> Vec<String> {
    crate::alerts::scan::local_host_names()
}

/// Lists all currently scheduled rate-limit auto-resumes for hosted terminal
/// sessions (Mavi threads keep their own host-driven timer in `mavi::session`).
#[tauri::command]
pub fn cmd_rate_limit_resumes_list() -> Vec<crate::workbench::resume_scheduler::ScheduledResume> {
    crate::workbench::resume_scheduler::ResumeScheduler::shared().list()
}

/// Cancels a scheduled rate-limit auto-resume for a hosted terminal session.
#[tauri::command]
pub fn cmd_rate_limit_resume_cancel(session_id: String) -> bool {
    crate::workbench::resume_scheduler::ResumeScheduler::shared().cancel(&session_id)
}

/// Clears the cooldown timer and triggers immediate resume through `RateGovernor`.
#[tauri::command(async)]
pub async fn cmd_rate_limit_resume_now(
    session_id: String,
) -> Result<crate::workbench::resume_scheduler::ScheduledResume, String> {
    tokio::task::spawn_blocking(move || {
        crate::workbench::resume_scheduler::ResumeScheduler::shared().resume_now(&session_id)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Terminal hosts left running by an earlier GitPulse version (an older
/// protocol) that still hold sessions, asked again now: each with its sessions,
/// or why they could not be listed. Empty when there are none. Their sessions
/// are not this app's: they can be stopped and their output read
/// (`cmd_terminal_legacy_kill`, `cmd_terminal_legacy_transcript`), never
/// attached or typed into.
#[tauri::command(async)]
pub async fn cmd_terminal_legacy_hosts(
    state: State<'_, crate::terminal::TerminalSessions>,
) -> Result<Vec<crate::terminal::LegacyHostReport>, String> {
    crate::terminal::control_async(&state, "terminal_legacy_hosts", |state| {
        Ok(state.legacy_hosts())
    })
    .await
}

/// Stops one session on an earlier version's terminal host. A separate path
/// from `cmd_terminal_kill`: terminal ids repeat across hosts, so the id is
/// never looked up among this app's sessions or marked on its ledger. Recorded
/// in the lifecycle log as `legacy_kill` with the `sessions_list_stop` origin.
#[tauri::command(async)]
pub async fn cmd_terminal_legacy_kill(
    state: State<'_, crate::terminal::TerminalSessions>,
    protocol: u32,
    session_id: String,
) -> Result<(), String> {
    crate::terminal::control_async(&state, "terminal_legacy_kill", move |state| {
        state.legacy_kill(protocol, &session_id)
    })
    .await
}

/// The newest `max_bytes` (default and ceiling: `MAX_TRANSCRIPT_TAIL_BYTES`)
/// of a session's saved output on an earlier version's terminal host.
/// Read-only: it never attaches. `redact` masks secrets in that host.
#[tauri::command(async)]
pub async fn cmd_terminal_legacy_transcript(
    state: State<'_, crate::terminal::TerminalSessions>,
    protocol: u32,
    session_id: String,
    max_bytes: Option<usize>,
    redact: Option<bool>,
) -> Result<crate::terminal::TranscriptRead, String> {
    crate::terminal::control_async(&state, "terminal_legacy_transcript", move |state| {
        state.legacy_transcript(
            protocol,
            &session_id,
            max_bytes.unwrap_or(crate::terminal::MAX_TRANSCRIPT_TAIL_BYTES),
            default_transcript_redact(redact),
        )
    })
    .await
}

/// Mass external-signal deaths recorded this run, newest first and bounded.
///
/// Inline on purpose: one short mutex around an in-memory list, no I/O.
#[tauri::command(async)]
pub async fn cmd_terminal_incidents(
    state: State<'_, crate::terminal::TerminalSessions>,
) -> Result<Vec<crate::terminal::incident::TerminalIncidentPayload>, String> {
    Ok(state.incidents())
}

/// Whether Claude Code saved each of these hosted conversations: what decides
/// whether a tab, or an incident's "Resume N", offers to resume one. Found is
/// the only answer that offers it; Unknown is said as such and never read as
/// Absent. At most `MAX_TRANSCRIPT_QUERIES` ids, each a canonical session id.
///
/// On the blocking pool: it reads Claude Code's project directories.
#[tauri::command(async)]
pub async fn cmd_terminal_conversations(
    session_ids: Vec<String>,
) -> Result<Vec<crate::workbench::conversation::ConversationTranscript>, IpcError> {
    off_thread(move || {
        crate::workbench::conversation::transcripts(&session_ids).map_err(CommandError::from)
    })
    .await
}

/// Which backend holds this app's terminals, and what is wrong with the
/// terminal host when one holds them (another version's host still running
/// sessions, a host that would not start). The quit dialog asks whether to stop
/// or leave sessions only when they can outlive the app; Settings says which.
///
/// `managed` says the same of managed agent runs (Codex and Claude driven by
/// Manvi): kept running by a hosted Manvi, or ended with the app, and why.
/// Answering it may ask the installed Manvi whether it can (once per binary),
/// so it is read on the terminal control pool; the terminal half is two reads
/// of in-memory state.
#[tauri::command(async)]
pub async fn cmd_terminal_backend(
    state: State<'_, crate::terminal::TerminalSessions>,
) -> Result<crate::terminal::TerminalBackendStatus, String> {
    crate::terminal::control_async(&state, "terminal_backend", |state| {
        Ok(crate::terminal::TerminalBackendStatus {
            backend: state.backend().to_owned(),
            trouble: state.host_trouble(),
            managed: crate::harness::sidecar::managed_hosting(),
            cgroup_isolation: state.host_cgroup_isolation(),
        })
    })
    .await
}

/// Releases rendered output bytes so the PTY reader can continue.
///
/// With the terminal host (all Unix platforms) this is a round trip to that
/// process (answered inline there, so a refused acknowledgement is refused
/// here), and a wait does not belong on an async-runtime worker: it goes to the
/// dedicated acknowledgement pool (isolated from slow control commands) and
/// never the session's input lane, which would hold the release of output
/// behind a write waiting on a stuck child. On non-Unix in-process targets it
/// runs inline under short locks with no I/O.
#[tauri::command(async)]
pub async fn cmd_terminal_ack(
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
    bytes: usize,
) -> Result<(), String> {
    crate::terminal::ack_async(&state, session_id, bytes).await
}

/// Runs one argv to completion with a hard timeout and capped tails.
///
/// Blocking by definition (up to MAX_RUN_TIMEOUT), so this belongs on the
/// same pool as every other long-running reader.
#[tauri::command(async)]
pub async fn cmd_terminal_run(
    repo_path: String,
    args: Vec<String>,
    timeout_secs: Option<u64>,
) -> Result<crate::terminal::TerminalRunResult, IpcError> {
    off_thread(move || crate::terminal::run_terminal(&repo_path, &args, timeout_secs)).await
}

/// Reads repository stack, manifest scripts, live Git state, and code map
/// status for the proactive dock Console.
#[tauri::command(async)]
pub async fn cmd_terminal_console_context(
    repo_path: String,
) -> Result<crate::terminal::console_context::ConsoleContext, IpcError> {
    off_thread(move || crate::terminal::console_context::collect_console_context(&repo_path)).await
}

/// Evaluates the Manvi command policy for a candidate Console argv without
/// writing any ledger row. Returns `None` for non-git commands.
#[tauri::command(async)]
pub async fn cmd_terminal_policy_preview(
    repo_path: String,
    args: Vec<String>,
) -> Result<Option<crate::harness::PolicyVerdict>, IpcError> {
    off_thread(move || crate::terminal::console_context::preview_terminal_policy(&repo_path, &args))
        .await
}

/// Runs one model-authored health or coverage command through the app's
/// purpose-specific allowlist and the MANVI command gate.
///
/// Keeping this separate from `cmd_terminal_run` makes the authority boundary
/// structural: plan text cannot reach the user-owned arbitrary argv console by
/// accidentally omitting a flag or spoofing an origin string.
#[tauri::command(async)]
pub async fn cmd_manvi_run_action(
    repo_path: String,
    args: Vec<String>,
    action_kind: crate::terminal::ManviActionKind,
    timeout_secs: Option<u64>,
    run_id: Option<String>,
    on_output: tauri::ipc::Channel<crate::terminal::ManviActionOutputChunk>,
) -> Result<crate::terminal::TerminalRunResult, IpcError> {
    let sink: Option<crate::terminal::ManviOutputSink> = Some(Box::new(
        move |chunk: crate::terminal::ManviActionOutputChunk| {
            let _ = on_output.send(chunk);
        },
    ));
    off_thread(move || {
        crate::terminal::run_manvi_action_observed(
            &repo_path,
            &args,
            action_kind,
            timeout_secs,
            run_id.as_deref(),
            sink,
        )
    })
    .await
}

/// Requests OS-level cancellation of an active `cmd_manvi_run_action` run by
/// its caller-generated `run_id`.
///
/// Deliberately runs inline rather than queuing behind `off_thread` so a Stop
/// click is never blocked behind saturated worker threads.
#[tauri::command(async)]
pub async fn cmd_manvi_cancel_action(run_id: String) -> Result<bool, IpcError> {
    Ok(crate::terminal::cancel_manvi_action(&run_id))
}

/// Decodes a base64 PNG pasted from the user's clipboard or cropped from the
/// browser element picker into an owner-only (`0600`) file inside the
/// authorized worktree's `<worktree_git_dir>/waylode/studio-artifacts/` so
/// sandboxed coding agents (`claude`, `agy`, `codex`) can inspect it via `@path`.
#[tauri::command(async)]
pub async fn cmd_terminal_save_clipboard_image(
    tab_id: String,
    png_base64: String,
    repo_path: String,
) -> Result<String, IpcError> {
    const MAX_BASE64_LEN: usize = 24 * 1024 * 1024;
    if png_base64.is_empty() {
        return Err("Clipboard image payload is empty.".into());
    }
    if png_base64.len() > MAX_BASE64_LEN {
        return Err("Clipboard image exceeds 16 MiB.".into());
    }
    off_thread(move || {
        use base64::Engine as _;
        let trimmed = png_base64.trim();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(trimmed)
            .map_err(|e| CommandError::plain(format!("Invalid clipboard PNG base64: {e}")))?;
        let path = crate::terminal::scratch_media::write_worktree_artifact_png(
            &repo_path,
            "clipboard",
            &tab_id,
            &bytes,
        )?;
        Ok(path.to_string_lossy().into_owned())
    })
    .await
}

/// Reads copied local file paths (`public.file-url`) from the native system
/// clipboard so `⌘C` in Finder -> `⌘V` in a GitPulse terminal attaches `@path`
/// or POSIX-escaped file arguments.
#[tauri::command(async)]
pub async fn cmd_terminal_clipboard_files(app: tauri::AppHandle) -> Result<Vec<String>, String> {
    #[cfg(target_os = "macos")]
    {
        crate::desktop::on_main_thread(app, |_| {
            Ok(crate::terminal::scratch_media::read_clipboard_file_paths())
        })
        .await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Ok(crate::terminal::scratch_media::read_clipboard_file_paths())
    }
}

/// Reads the highest-priority Markdown plan or artifact from the artifact
/// directory reported by an agent (`agy` / `claude`) running inside `session_id`.
#[tauri::command(async)]
pub async fn cmd_terminal_read_agent_artifact(
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
    hint_artifact_dir: Option<String>,
) -> Result<crate::terminal::AgentArtifactRead, String> {
    crate::terminal::control_async(&state, "terminal_read_agent_artifact", move |state| {
        crate::terminal::read_agent_artifact(state, &session_id, hint_artifact_dir.as_deref())
    })
    .await
}

/// Returns the durable backend ledger of interrupted hosted tabs and whether
/// each row can currently be resumed (`S2-03`, `S2-05`).
#[tauri::command(async)]
pub async fn cmd_terminal_session_ledger(
    state: State<'_, crate::terminal::TerminalSessions>,
) -> Result<crate::terminal::SessionLedgerView, IpcError> {
    let state = state.inner().clone();
    off_thread(move || Ok(state.session_ledger().view())).await
}

fn dismiss_ledger_row_with<V, E>(
    ledger: &crate::terminal::SessionLedger,
    row_id: &str,
    mut compute_view: V,
    mut emit_snapshot: E,
) -> crate::terminal::SessionLedgerView
where
    V: FnMut(&crate::terminal::SessionLedger) -> crate::terminal::SessionLedgerView,
    E: FnMut(&crate::terminal::SessionLedgerView),
{
    let changed = ledger.dismiss(row_id);
    let view = compute_view(ledger);
    if changed {
        emit_snapshot(&view);
    }
    view
}

/// Dismisses one recovery row (or corrupt ledger row) from the durable
/// ledger (`S2-05`) and pushes the updated view.
#[tauri::command(async)]
pub async fn cmd_terminal_session_ledger_dismiss(
    app: AppHandle,
    state: State<'_, crate::terminal::TerminalSessions>,
    row_id: String,
) -> Result<crate::terminal::SessionLedgerView, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        Ok(dismiss_ledger_row_with(
            state.session_ledger(),
            &row_id,
            crate::terminal::SessionLedger::view,
            |view| state.session_ledger().emit_snapshot(&app, view),
        ))
    })
    .await
}

/// Verifies whether one ledger row can currently be reopened (transcript
/// present and working directory intact), recording any per-row failure while
/// keeping the row listed (`S2-03`, `S2-07`).
#[tauri::command(async)]
pub async fn cmd_terminal_session_ledger_reopen_check(
    app: AppHandle,
    state: State<'_, crate::terminal::TerminalSessions>,
    row_id: String,
) -> Result<crate::terminal::SessionReopenCheck, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let checked = state
            .session_ledger()
            .check_reopen(&row_id)
            .map_err(CommandError::plain)?;
        if !checked.offer.resumable {
            state.session_ledger().emit_view(&app);
        }
        Ok(checked)
    })
    .await
}

/// Persists a stabilized live or user-renamed session title in the durable
/// session ledger so detached listings and crash/quit recovery offers retain
/// the session's human-meaningful title across reloads and restarts.
///
/// The same command carries the session's kill protection: `protected: true`
/// spares it from batch closes, "Stop children", agent closes and the load
/// governor (see `terminal::KillOrigin::respects_protection`); it is kept on
/// the ledger row so it survives a reload and a restart.
#[tauri::command(async)]
pub async fn cmd_terminal_set_title(
    app: AppHandle,
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
    title: Option<String>,
    user_named: Option<bool>,
    protected: Option<bool>,
) -> Result<bool, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        // `protected` set means this call is about protection: the title is
        // only touched when one is given, so a caller can flip the flag
        // without clearing the name.
        if let Some(protected) = protected {
            let flag_changed = state.session_ledger().set_protected(&session_id, protected);
            state.session_ledger().record_lifecycle(
                "protection",
                serde_json::json!({
                    "session_id": session_id,
                    "protected": protected,
                    "changed": flag_changed,
                }),
            );
            // `set_protected` answers false both for "already so" and for a
            // session the ledger has no row for. Only the first is a success:
            // a lock shown for a flag that was never stored would be a lie.
            if state.session_ledger().is_protected(&session_id) != protected {
                return Err(
                    "That session is not recorded in the session ledger, so its protection could not be changed."
                        .into(),
                );
            }
            state.sync_session_protected(&session_id, protected);
            if title.is_none() {
                return Ok(flag_changed);
            }
        }
        let (changed, offer_changed) = state.session_ledger().set_title(
            &session_id,
            title.as_deref(),
            user_named.unwrap_or(false),
        );
        if offer_changed {
            state.session_ledger().emit_view(&app);
        }
        Ok(changed)
    })
    .await
}

/// Grants an existing user-opened terminal session to a live parent session so
/// the parent agent can inspect, wait on, or send follow-up tasks to it.
#[tauri::command]
pub async fn cmd_terminal_grant_to_parent(
    state: State<'_, crate::terminal::TerminalSessions>,
    repo_path: String,
    session_id: String,
    parent_session_id: String,
    alias: Option<String>,
) -> Result<(), String> {
    let sessions = state.inner().clone();
    tokio::task::spawn_blocking(move || {
        crate::repository_trust::require(std::path::Path::new(&repo_path))
            .map_err(|e| e.into_message())?;
        let canonical_repo = std::fs::canonicalize(&repo_path)
            .unwrap_or_else(|_| std::path::PathBuf::from(&repo_path))
            .to_string_lossy()
            .into_owned();
        sessions.orchestration().grant_session_to_parent(
            &session_id,
            &parent_session_id,
            &canonical_repo,
            alias.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod peer_inbox_control_pool_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use tauri::Manager;

    #[test]
    fn peer_inbox_commands_run_on_terminal_control_pool_when_blocking_pool_is_saturated() {
        let repo_dir = crate::codeintel::tests::repo_with_one_generation();
        let repo = repo_dir.path().to_str().unwrap().to_string();
        crate::test_support::trust_repo(repo_dir.path());
        crate::engine::agent_bus::upsert_peer(
            &repo,
            crate::engine::agent_bus::PeerUpsert {
                peer_id: Some("agy:term-pool".into()),
                provider: "agy".into(),
                surface: "terminal".into(),
                terminal_session_id: Some("term-pool".into()),
                worktree_path: repo.clone(),
                auto_wake: Some(false),
                ..Default::default()
            },
        )
        .unwrap();

        let app = tauri::test::mock_builder()
            .manage(crate::terminal::TerminalSessions::default())
            .manage(crate::desktop::DesktopState::default())
            .build(crate::context())
            .unwrap();

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();

        rt.block_on(async {
            // Saturate the single Tokio blocking thread so any command routed through
            // `tokio::task::spawn_blocking` / `off_thread` would deadlock here.
            let (started_tx, started_rx) = mpsc::channel::<()>();
            let (release_tx, release_rx) = mpsc::channel::<()>();
            let blocker = tokio::task::spawn_blocking(move || {
                let _ = started_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
            });
            started_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("blocking pool occupier should start");

            // Track async heartbeat ticks on the single-threaded Tokio worker to prove
            // peer-inbox commands do not starve the worker thread.
            let heartbeat = tokio::spawn(async {
                let mut max_lag = Duration::ZERO;
                for _ in 0..5 {
                    let tick = Instant::now();
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    let lag = tick.elapsed().saturating_sub(Duration::from_millis(5));
                    if lag > max_lag {
                        max_lag = lag;
                    }
                }
                max_lag
            });

            let pending = tokio::time::timeout(
                Duration::from_secs(5),
                cmd_peer_inbox_pending(
                    app.state::<crate::terminal::TerminalSessions>(),
                    app.state::<crate::desktop::DesktopState>(),
                    "term-pool".into(),
                    None,
                    Some(repo.clone()),
                ),
            )
            .await
            .expect("cmd_peer_inbox_pending must not wait behind saturated spawn_blocking")
            .expect("cmd_peer_inbox_pending should succeed");
            assert_eq!(pending.auto_wake, Some(false));

            let enabled = tokio::time::timeout(
                Duration::from_secs(5),
                cmd_peer_set_auto_wake(
                    app.state::<crate::terminal::TerminalSessions>(),
                    repo.clone(),
                    "term-pool".into(),
                    true,
                ),
            )
            .await
            .expect("cmd_peer_set_auto_wake must not wait behind saturated spawn_blocking")
            .expect("cmd_peer_set_auto_wake should succeed");
            assert!(enabled);

            let pending_after = tokio::time::timeout(
                Duration::from_secs(5),
                cmd_peer_inbox_pending(
                    app.state::<crate::terminal::TerminalSessions>(),
                    app.state::<crate::desktop::DesktopState>(),
                    "term-pool".into(),
                    None,
                    Some(repo.clone()),
                ),
            )
            .await
            .expect("second cmd_peer_inbox_pending must not wait behind saturated spawn_blocking")
            .expect("second cmd_peer_inbox_pending should succeed");
            assert_eq!(pending_after.auto_wake, Some(true));

            let max_lag = heartbeat.await.unwrap();
            assert!(
                max_lag < Duration::from_secs(1),
                "single-threaded Tokio worker should stay responsive (max_lag={max_lag:?})"
            );

            let _ = release_tx.send(());
            blocker.await.unwrap();
        });
    }
}

#[cfg(test)]
mod transcript_default_tests {
    use super::default_transcript_redact;

    #[test]
    fn transcript_commands_default_redact_to_true() {
        assert!(default_transcript_redact(None));
        assert!(default_transcript_redact(Some(true)));
        assert!(!default_transcript_redact(Some(false)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dismiss_ledger_row_with_computes_view_once_and_emits_same_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();

        let ledger = crate::terminal::SessionLedger::open(
            dir.path()
                .join(crate::terminal::session_ledger::SESSION_LEDGER_FILE),
        );
        ledger.record_spawn(crate::terminal::session_ledger::NewSessionRow {
            terminal_id: "term-dismiss-1".into(),
            launcher: "claude".into(),
            native_id: Some("99999999-9999-4999-8999-999999999999".into()),
            repo_path: repo.to_string_lossy().into_owned(),
            start_dir: Some(repo.to_string_lossy().into_owned()),
            cwd: repo.to_string_lossy().into_owned(),
            mode: Some("edit".into()),
            reopen_row_id: None,
            parent_row_id: None,
        });
        assert!(ledger.record_exit(
            "term-dismiss-1",
            crate::terminal::session_ledger::ExitFacts::reaped(false, None, Some("SIGKILL")),
        ));
        let row_id = ledger.row_id_for_terminal("term-dismiss-1").unwrap();

        let mut view_calls = 0usize;
        let mut emitted = Vec::new();
        let returned = dismiss_ledger_row_with(
            &ledger,
            &row_id,
            |l| {
                view_calls += 1;
                l.view_with(|_, _| crate::workbench::conversation::Transcript::Found)
            },
            |snapshot| {
                emitted.push(serde_json::to_value(snapshot).unwrap());
            },
        );
        assert_eq!(view_calls, 1, "dismiss must invoke view() exactly once");
        assert_eq!(emitted.len(), 1, "dismiss must emit the computed snapshot");
        assert_eq!(emitted[0], serde_json::to_value(&returned).unwrap());
        assert!(returned.offers.is_empty());

        // Dismissing a missing/already-dismissed row still computes view once and emits nothing.
        let mut noop_view_calls = 0usize;
        let mut noop_emitted = 0usize;
        let _ = dismiss_ledger_row_with(
            &ledger,
            &row_id,
            |l| {
                noop_view_calls += 1;
                l.view_with(|_, _| crate::workbench::conversation::Transcript::Found)
            },
            |_| {
                noop_emitted += 1;
            },
        );
        assert_eq!(noop_view_calls, 1);
        assert_eq!(noop_emitted, 0);
    }
}
