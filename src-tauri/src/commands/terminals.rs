// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

/// The collision hook, the command gate's hook and the arguments a terminal a person opens is started
/// with.
#[allow(clippy::too_many_arguments)]
fn prepare_human_terminal_launch(
    program: Option<&str>,
    gated_as: Option<&str>,
    permission_mode: Option<&str>,
    acknowledged: bool,
    purpose: Option<crate::tool_config::LaunchPurpose>,
    checkout_for_resume: &std::path::Path,
    resume_session_id: Option<&str>,
    session_id: Option<&str>,
    is_fork: bool,
    args: Option<Vec<String>>,
    is_custom: bool,
) -> (
    crate::workbench::claude_hook::HookInjection,
    crate::workbench::claude_hook::HookInjection,
    Result<Option<Vec<String>>, String>,
) {
    // Expanded here, at the boundary, rather than in the caller: the flags
    // for a mode and for resuming/starting a conversation are the
    // workbench's single table (`terminal_command::interactive_args`) and
    // the frontend never carries raw session/resume flags (`S2-07`).
    //
    // On the blocking pool with the spawn, not before it: the settings
    // file is read and the hook binary is looked for on disk, and an
    // `async fn` doing either parks a Tauri async-runtime worker.
    let defaults = crate::tool_config::agent_defaults();
    let sources = defaults.claude_setting_sources_arg();
    let collision_hook = match gated_as {
        Some(provider) => crate::workbench::claude_hook::for_collision_guard(provider.trim()),
        None => crate::workbench::claude_hook::HookInjection::NotApplicable,
    };
    let hook = match program {
        Some(provider) => {
            crate::workbench::claude_hook::launch_from(provider.trim(), &collision_hook)
        }
        None => crate::workbench::claude_hook::HookInjection::NotApplicable,
    };
    // A saved launcher runs with exactly the arguments the person confirmed.
    let built = if is_custom {
        Ok(args)
    } else {
        crate::workbench::terminal_command::interactive_args(
            program,
            permission_mode,
            acknowledged,
            &crate::workbench::terminal_command::LaunchOptions {
                notify: crate::tool_config::session_alerts().configure_agents,
                setting_sources: sources.as_deref(),
                model: program.and_then(|launcher| defaults.model_for_launch(launcher, purpose)),
                hook: hook.binary(),
            },
            checkout_for_resume,
            resume_session_id,
            session_id,
            is_fork,
            args,
        )
    };
    (collision_hook, hook, built)
}

/// Spawns an interactive shell in the open repository inside a real PTY.
/// Output streams back on `on_output`, a channel of raw bytes that belongs to
/// this session alone and is open before the shell starts, so its first prompt
/// cannot be missed; exit lands as a `terminal-exit` event keyed by the
/// returned session id, after the channel's last message.
///
/// `custom_launcher_id` names a Terminal launcher saved in Settings. The caller
/// sends the id alone: the program, arguments and environment are read from
/// `tools.json`, where a person confirmed them, and any field that would add to
/// them is refused.
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_terminal_spawn(
    app: AppHandle,
    window: tauri::WebviewWindow,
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
    prompt: Option<String>,
    override_conflicts: Option<bool>,
    custom_launcher_id: Option<String>,
    kickoff_id: Option<String>,
    on_output: crate::terminal::OutputChannel,
) -> Result<crate::terminal::TerminalSpawned, IpcError> {
    let state = state.inner().clone();
    let label = window.label().to_owned();
    off_thread(move || {
        // Judged first, before anything reads settings or spawns: a purpose
        // this build does not know is refused, never ignored. It selects the
        // model (`model_for_launch`) and nothing else below.
        let purpose = crate::tool_config::LaunchPurpose::parse(purpose.as_deref())
            .map_err(CommandError::plain)?;
        let custom = match custom_launcher_id {
            Some(id) => {
                if program.is_some()
                    || args.is_some()
                    || env.is_some()
                    || permission_mode.is_some()
                    || resume.is_some()
                    || session_id.is_some()
                    || reopen_row_id.is_some()
                {
                    return Err(CommandError::plain(format!(
                        "Custom launcher '{id}' runs as it was saved. It takes no other \
                         program, arguments, environment, permission mode or conversation."
                    )));
                }
                // The launcher is looked for outside this repository too.
                crate::engine::process::note_repository(std::path::Path::new(&repo_path));
                Some(crate::tool_config::terminal_launcher(&id).map_err(CommandError::plain)?)
            }
            None => None,
        };
        let (program, args, env) = match &custom {
            Some(launcher) => (
                Some(launcher.binary.clone()),
                Some(launcher.args.clone()),
                Some(launcher.env.clone().into_iter().collect()),
            ),
            None => (program, args, env),
        };
        // What the launch gates know the program by. A saved launcher's program
        // is a path, and `opencode` found by path is still gated as `opencode`.
        let gated_as = match &custom {
            Some(launcher) => std::path::Path::new(&launcher.binary)
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned()),
            None => program.clone(),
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
        let trusted_repo = match enforce_terminal_spawn_preflight(
            &repo_path,
            &checkout_for_resume,
            gated_as.as_deref(),
            args.as_deref(),
            prompt.as_deref(),
            session_id.as_deref(),
            override_conflicts.unwrap_or(false),
        ) {
            Ok(trusted) => trusted,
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
        let is_fork = resume.as_ref().is_some_and(|r| r.fork);
        let (collision_hook, hook, built) = prepare_human_terminal_launch(
            program.as_deref(),
            gated_as.as_deref(),
            permission_mode.as_deref(),
            acknowledged.unwrap_or(false),
            purpose,
            &checkout_for_resume,
            resume.as_ref().map(|r| r.session_id.as_str()),
            session_id.as_deref(),
            is_fork,
            args,
            custom.is_some(),
        );
        let env = if let (Some(provider), Some(ref trusted)) = (gated_as.as_deref(), trusted_repo) {
            let collision_env = crate::workbench::terminal_command::apply_provider_collision_gate(
                provider.trim(),
                trusted,
                collision_hook.binary(),
            );
            crate::workbench::terminal_command::merge_env_overrides(env, collision_env)
        } else {
            env
        };
        let args = match built {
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
        let isolation_policy =
            crate::commands::effective_isolation_policy().map_err(CommandError::plain)?;
        let (args, isolation) = match &custom {
            Some(launcher) => {
                custom_launcher_isolation(launcher, &checkout_for_resume, &isolation_policy)
            }
            None => crate::workbench::terminal_command::apply_isolation_posture(
                program.as_deref(),
                permission_mode.as_deref(),
                &checkout_for_resume,
                &isolation_policy,
                args,
            ),
        }
        .map_err(CommandError::plain)?;
        let on_host = isolation.as_ref().is_none_or(|spec| {
            spec.posture != crate::isolation::policy::IsolationPosture::Container
        });
        let env = if on_host {
            if let Some(provider) = program.as_deref() {
                match crate::workbench::claude_hook::shell_gate_env(provider.trim(), &hook) {
                    Ok(shell_env) if !shell_env.is_empty() => {
                        crate::workbench::terminal_command::merge_env_overrides(env, shell_env)
                    }
                    Ok(_) => env,
                    Err(reason) => {
                        log::warn!(
                            target: "workbench",
                            "{provider} launches without waylode-shell-gate: {reason}"
                        );
                        env
                    }
                }
            } else {
                env
            }
        } else {
            env
        };
        let resumes =
            resume
                .as_ref()
                .filter(|r| !r.fork)
                .map(|r| crate::terminal::session_ledger::Resumes {
                    conversation: r.session_id.clone(),
                    row_id: reopen_row_id.clone(),
                    acknowledged: r.acknowledge_uncertain,
                });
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
            crate::terminal::OutputSink::channel(on_output).in_window(&label),
            crate::terminal::session_ledger::SpawnHints {
                native_id,
                mode: permission_mode,
                launch_mode: None,
                reopen_row_id: reopen_row_id.clone(),
                resumes,
                // The launcher the tab strip asked for, by name. A program that
                // is not one of those names is a shell, whatever it is called.
                launcher: program
                    .as_deref()
                    .map(str::trim)
                    .and_then(crate::terminal::session_identity::Launcher::from_name),
                placement: None,
                scrub_env: Vec::new(),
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
        if let Some(id) = kickoff_id {
            use tauri::Manager as _;
            app.state::<crate::desktop::DesktopState>().admission.claim(
                &id,
                &spawned.id,
                std::time::Instant::now(),
            );
        }
        crate::desktop::detach_if_window_gone(&app, &label, &spawned.id);
        Ok(spawned)
    })
    .await
}

/// The isolation in force applied to a custom launcher's own arguments.
///
/// Judged by the launcher's id, which can never be a provider's name, and not by
/// its program: a program someone saved that is merely called `codex` is not
/// trusted to sandbox itself, so under `Contained` it runs in Waylode's OS
/// sandbox. `Container` starts a program by name from the container's image and
/// hands it none of the environment, so what was saved would not be what runs:
/// it is refused, as it is for a custom ACP agent.
fn custom_launcher_isolation(
    launcher: &crate::tool_config::CustomLauncherProfile,
    checkout: &std::path::Path,
    policy: &crate::isolation::policy::IsolationPolicy,
) -> Result<
    (
        Option<Vec<String>>,
        Option<crate::isolation::policy::IsolationSpawnSpec>,
    ),
    String,
> {
    if policy.posture == crate::isolation::policy::IsolationPosture::Container {
        return Err(format!(
            "Waylode cannot apply the 'container' isolation posture to the custom launcher '{}', \
             so it did not start it. To run it, set the isolation level to Contained \
             (Waylode's sandbox) or Native (no containment).",
            launcher.label
        ));
    }
    crate::workbench::terminal_command::apply_isolation_posture(
        Some(&launcher.id),
        None,
        checkout,
        policy,
        Some(launcher.args.clone()),
    )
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

/// The newest `max_bytes` of a session's saved output (default and ceiling:
/// `MAX_TRANSCRIPT_TAIL_BYTES`), for a session still running or one that has
/// ended, including one that ended before the app or the terminal host
/// restarted. Read-only: it never attaches. `redact` masks secrets in the
/// host before the bytes leave it. `run_id` names the run the caller is asking
/// about: terminal ids repeat across reboots, so with it a session that a later
/// one reused answers `reused`, never the other session's output. The answer
/// says which of found, missing, unreadable (and why), reused and unavailable
/// (no host) it is; see `terminal::TranscriptRead`.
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
            redact.unwrap_or(false),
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

/// Shows a session a reloaded page left running in a new tab, from now on on
/// `on_output`. Refused for a session a tab still holds.
#[tauri::command(async)]
pub async fn cmd_terminal_attach(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
    rows: u16,
    cols: u16,
    on_output: crate::terminal::OutputChannel,
) -> Result<crate::terminal::TerminalSpawned, String> {
    let label = window.label().to_owned();
    crate::terminal::control_async(&state, "terminal_attach", move |state| {
        let spawned = crate::terminal::attach_session(
            state,
            &session_id,
            rows,
            cols,
            crate::terminal::OutputSink::channel(on_output).in_window(&label),
        )?;
        crate::desktop::detach_if_window_gone(&app, &label, &spawned.id);
        Ok(spawned)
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
    desktop: State<'_, crate::desktop::DesktopState>,
    session_id: String,
    provider_session_id: Option<String>,
    repo_path: Option<String>,
) -> Result<crate::desktop::peer_wake::PeerInboxPending, String> {
    Ok(crate::desktop::peer_wake::inbox_pending(
        &desktop.peer_wakes,
        &session_id,
        provider_session_id.as_deref(),
        repo_path.as_deref(),
    ))
}

/// Stores the pill's Auto-wake choice on the tab's peer record (a person's write).
#[tauri::command(async)]
pub async fn cmd_peer_set_auto_wake(
    repo_path: String,
    session_id: String,
    enabled: bool,
) -> Result<bool, String> {
    crate::desktop::peer_wake::set_auto_wake(&repo_path, &session_id, enabled)
}

/// One split group as the terminal panel sends it: backend session ids in pane order.
///
/// Tauri renames a command's top-level arguments from camelCase but never the
/// fields of a struct inside one, so this struct names the page's own spelling
/// (`SplitPublishGroup` in `src/lib/terminal/splitPeers.ts`: `{ groupId, members }`).
/// Without it every publish failed with "missing field `group_id`".
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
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
        .ok_or_else(|| "That is not a Manvi thread key.".to_string())?;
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
            redact.unwrap_or(false),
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
        let mut managed = crate::harness::sidecar::managed_hosting();
        managed.detail = crate::engine::process::for_a_person(managed.detail);
        Ok(crate::terminal::TerminalBackendStatus {
            backend: state.backend().to_owned(),
            trouble: state.host_trouble(),
            managed,
        })
    })
    .await
}

/// Releases rendered output bytes so the PTY reader can continue.
///
/// With the terminal host (all Unix platforms) this is a round trip to that
/// process (answered inline there, so a refused acknowledgement is refused
/// here), and a wait does not belong on an async-runtime worker: it goes to the
/// acknowledgement pool (`terminal::ack_async`), apart from slow control
/// commands and never the session's input lane, which would hold the release
/// of output behind a write waiting on a stuck child. On non-Unix in-process
/// targets it runs inline under short locks with no I/O.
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
///
/// `run_id` names the run so that `cmd_cancel_read` can stop it, and the
/// processes it started, before its timeout. Without one it cannot be stopped.
#[tauri::command(async)]
pub async fn cmd_manvi_run_action(
    repo_path: String,
    args: Vec<String>,
    action_kind: crate::terminal::ManviActionKind,
    timeout_secs: Option<u64>,
    run_id: Option<String>,
) -> Result<crate::terminal::TerminalRunResult, IpcError> {
    let run = crate::engine::process::read_cancel::ReadScope::open(run_id.as_deref());
    off_thread(move || {
        crate::terminal::run_manvi_action_cancellable(
            &repo_path,
            &args,
            action_kind,
            timeout_secs,
            run.flag(),
        )
    })
    .await
}

/// Decodes a base64 PNG pasted from the user's clipboard into an owner-only
/// (`0600`) scratch file so multimodal terminal agents (`claude`, `agy`, `codex`)
/// can inspect it via `@path`.
#[tauri::command(async)]
pub async fn cmd_terminal_save_clipboard_image(
    tab_id: String,
    png_base64: String,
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
        let path = crate::terminal::scratch_media::write_scratch_png("clipboard", &tab_id, &bytes)
            .map_err(CommandError::plain)?;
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
        let changed = state.session_ledger().dismiss(&row_id);
        let view = state.session_ledger().view();
        if changed {
            state.session_ledger().emit_view(&app);
        }
        Ok(view)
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

/// Enforces the launch preflight gate for agent launchers spawned through
/// `cmd_terminal_spawn`, through the same [`crate::preflight_policy::LaunchCoordinator`]
/// every other launch path uses. Plain interactive shells (`None`, `"shell"`,
/// or any arbitrary shell binary where `Launcher::from_name` is `None`) remain
/// ungated, as do directories outside any Git checkout, which have no
/// worktrees, claims or branches to inspect.
pub(crate) fn enforce_terminal_spawn_preflight(
    repo_path: &str,
    checkout_path: &std::path::Path,
    program: Option<&str>,
    args: Option<&[String]>,
    prompt: Option<&str>,
    session_id: Option<&str>,
    override_conflicts: bool,
) -> Result<Option<crate::repository_trust::TrustedRepoRoot>, CommandError> {
    let is_agent_launcher = program.map(str::trim).is_some_and(|name| {
        crate::terminal::session_identity::Launcher::from_name(name)
            .is_some_and(|l| l != crate::terminal::session_identity::Launcher::Shell)
            || crate::workbench::claude_hook::collision_guard_transport(name).is_some()
    });
    if !is_agent_launcher {
        return Ok(None);
    }
    let Some(git_root) = crate::engine::git_cli::find_git_root(checkout_path)
        .or_else(|| crate::engine::git_cli::find_git_root(std::path::Path::new(repo_path)))
    else {
        return Ok(None);
    };
    let trusted = crate::repository_trust::TrustedRepoRoot::require(&git_root)?;
    let git_root_str = trusted.path_str().into_owned();
    let checkout_str = checkout_path.to_string_lossy().into_owned();
    let extra_text: Vec<String> = [
        prompt.unwrap_or("").to_owned(),
        args.map(|items| items.join(" ")).unwrap_or_default(),
    ]
    .into_iter()
    .filter(|text| !text.trim().is_empty())
    .collect();
    let gate_req = crate::preflight_policy::LaunchGateRequest {
        preflight: crate::engine::agent_bus::LaunchPreflightRequest {
            repo_path: git_root_str.clone(),
            checkout_path: Some(checkout_str.clone()),
            target_branch: None,
            candidate_files: Vec::new(),
            candidate_symbols: Vec::new(),
            candidate_file_symbols: std::collections::BTreeMap::new(),
            scope_source: crate::preflight_policy::PreflightScopeSource::default(),
            exclude_agent_id: None,
            exclude_session_id: session_id.map(str::to_owned),
            exclude_run_id: None,
            isolate_worktree: false,
        },
        task_id: None,
        task_title: None,
        task_description: None,
        extra_text,
        override_conflicts,
        override_reason: None,
        caller: "ipc.cmd_terminal_spawn".to_string(),
        target_label: checkout_str,
    };
    crate::preflight_policy::LaunchCoordinator::for_repo(&git_root_str)
        .enforce_launch_gate(&trusted, gate_req)
        .map(|_| Some(trusted))
        .map_err(|refusal| match refusal.error {
            Some(err)
                if err.kind() == crate::ipc_error::IpcErrorKind::RepositoryTrustRequired
                    || err.origin()
                        == Some(crate::ipc_error::IpcErrorKind::RepositoryTrustRequired) =>
            {
                err
            }
            _ => CommandError::typed(
                crate::ipc_error::IpcErrorKind::PreflightBlocked,
                refusal.reason,
            ),
        })
}

#[cfg(test)]
mod custom_launcher_tests {
    use super::custom_launcher_isolation;
    use crate::isolation::policy::{IsolationPolicy, IsolationPosture};

    fn launcher(args: &[&str]) -> crate::tool_config::CustomLauncherProfile {
        serde_json::from_value(serde_json::json!({
            "id": "mine",
            "label": "Mine",
            "binary": "/opt/tools/codex",
            "args": args,
        }))
        .unwrap()
    }

    fn policy(posture: IsolationPosture) -> IsolationPolicy {
        IsolationPolicy {
            posture,
            ..Default::default()
        }
    }

    #[test]
    fn native_runs_a_custom_launcher_with_the_arguments_it_was_saved_with() {
        let dir = tempfile::tempdir().unwrap();
        let (args, spec) = custom_launcher_isolation(
            &launcher(&["--profile", "work"]),
            dir.path(),
            &policy(IsolationPosture::Native),
        )
        .unwrap();
        assert_eq!(args, Some(vec!["--profile".to_owned(), "work".to_owned()]));
        assert!(spec.is_none());
    }

    #[test]
    fn container_refuses_a_custom_launcher_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let refusal = custom_launcher_isolation(
            &launcher(&[]),
            dir.path(),
            &policy(IsolationPosture::Container),
        )
        .unwrap_err();
        assert!(refusal.contains("'container'"), "{refusal}");
        assert!(refusal.contains("'Mine'"), "{refusal}");
    }

    /// The program is called `codex`, but only Waylode's sandbox holds it.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn contained_puts_a_custom_launcher_in_the_os_sandbox_whatever_it_is_called() {
        let dir = tempfile::tempdir().unwrap();
        let contained = policy(IsolationPosture::Contained);
        let (args, spec) =
            custom_launcher_isolation(&launcher(&["--serve"]), dir.path(), &contained).unwrap();
        assert_eq!(args, Some(vec!["--serve".to_owned()]));
        assert!(spec.unwrap().owner.is_waylode_os_sandbox());

        assert!(custom_launcher_isolation(
            &launcher(&["--dangerously-skip-permissions"]),
            dir.path(),
            &contained,
        )
        .is_err());
    }
}

#[cfg(test)]
mod preflight_tests {
    use super::enforce_terminal_spawn_preflight;
    use crate::ipc_error::IpcErrorKind;

    #[test]
    fn terminal_spawn_preflight_gates_agents_but_leaves_plain_shells_ungated() {
        let repo = crate::test_support::git_repo();
        let repo_path = repo.path().to_str().unwrap();
        std::fs::create_dir_all(repo.path().join("src")).unwrap();
        std::fs::write(repo.path().join("src/guarded.rs"), "pub fn guarded() {}\n").unwrap();
        crate::test_support::git_in(repo.path(), &["add", "src/guarded.rs"]);
        crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "seed guarded.rs"]);

        crate::engine::agent_bus::register_or_update_lane(
            repo_path,
            "agent-active",
            "feat/active",
            None,
            &[],
            &["src/guarded.rs".to_string()],
            &[],
        )
        .unwrap();

        // Plain interactive shells remain ungated even when prompt mentions claimed files.
        assert!(enforce_terminal_spawn_preflight(
            repo_path,
            repo.path(),
            None,
            None,
            Some("Edit src/guarded.rs"),
            None,
            false,
        )
        .is_ok());
        assert!(enforce_terminal_spawn_preflight(
            repo_path,
            repo.path(),
            Some("bash"),
            None,
            Some("Edit src/guarded.rs"),
            None,
            false,
        )
        .is_ok());
        assert!(enforce_terminal_spawn_preflight(
            repo_path,
            repo.path(),
            Some("shell"),
            None,
            Some("Edit src/guarded.rs"),
            None,
            false,
        )
        .is_ok());

        // Agent launchers are blocked when prompt infers an overlapping file.
        let err = enforce_terminal_spawn_preflight(
            repo_path,
            repo.path(),
            Some("claude"),
            None,
            Some("Refactor `src/guarded.rs` to fix the race"),
            None,
            false,
        )
        .unwrap_err();
        assert_eq!(err.kind(), IpcErrorKind::PreflightBlocked);
        assert!(
            err.message().contains("src/guarded.rs"),
            "expected src/guarded.rs in refusal: {}",
            err.message()
        );

        // Explicit override_conflicts bypasses the block.
        assert!(enforce_terminal_spawn_preflight(
            repo_path,
            repo.path(),
            Some("claude"),
            None,
            Some("Refactor `src/guarded.rs` to fix the race"),
            None,
            true,
        )
        .is_ok());
    }

    #[test]
    fn untrusted_repo_with_override_conflicts_returns_trust_required_and_writes_nothing() {
        use crate::procguard::LockedSpawn as _;

        let untrusted = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("git")
            .current_dir(untrusted.path())
            .args(["init", "-q"])
            .output_locked()
            .unwrap();
        assert!(init.status.success());

        let repo_path = untrusted.path().to_str().unwrap();
        for provider in ["codex", "cursor", "claude", "gemini", "opencode"] {
            let err = enforce_terminal_spawn_preflight(
                repo_path,
                untrusted.path(),
                Some(provider),
                None,
                Some("Run task"),
                None,
                true,
            )
            .expect_err("untrusted repo must fail even when override_conflicts=true");
            assert_eq!(
                err.kind(),
                IpcErrorKind::RepositoryTrustRequired,
                "{provider}"
            );
        }

        // Neither `.git/waylode-hooks` nor shim directory may be created.
        assert!(
            !crate::hooks::pre_push::legacy_shim_hooks_dir(untrusted.path())
                .unwrap()
                .exists(),
            "untrusted launch must not create <git-common-dir>/waylode-hooks"
        );
        assert!(
            !crate::hooks::pre_push::shim_hooks_dir(untrusted.path())
                .unwrap()
                .exists(),
            "untrusted launch must not create the shim directory"
        );

        // Plain non-Git shell launches remain ungated by repository trust.
        let non_git = tempfile::tempdir().unwrap();
        assert!(enforce_terminal_spawn_preflight(
            non_git.path().to_str().unwrap(),
            non_git.path(),
            None,
            None,
            None,
            None,
            false,
        )
        .unwrap()
        .is_none());
    }

    #[cfg(unix)]
    #[test]
    fn human_terminal_open_injects_collision_guard_into_claude() {
        let dir = tempfile::tempdir().unwrap();
        let hook = dir.path().join("waylode-hook");
        crate::test_support::write_hook_stand_in(&hook);
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove("GITPULSE_HOOK_PATH")
            .set("WAYLODE_HOOK_PATH", &hook);

        let (_collision_hook, _hook, built) = super::prepare_human_terminal_launch(
            Some("claude"),
            Some("claude"),
            None,
            false,
            None,
            dir.path(),
            None,
            None,
            false,
            None,
            false,
        );
        let args = built
            .expect("interactive_args for human claude terminal")
            .unwrap_or_default();
        let settings_idx = args
            .iter()
            .position(|a| a == "--settings")
            .expect("human claude terminal must receive --settings");
        let object: serde_json::Value =
            serde_json::from_str(&args[settings_idx + 1]).expect("--settings payload is JSON");
        let gates = object["hooks"]["PreToolUse"].to_string();
        assert!(
            gates.contains("collision-guard") && gates.contains(hook.to_str().unwrap()),
            "human terminal launch must inject collision-guard hook: {object}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::SplitGroupInput;

    /// What `splitPublishPayload` in `src/lib/terminal/splitPeers.ts` builds; its test asserts it
    /// produces this same file. Tauri hands nested structs to serde untouched, so this is what
    /// `groups` deserializes from.
    const PANEL_PAYLOAD: &str = include_str!("../../../src/lib/terminal/splitPublish.fixture.json");

    #[test]
    fn split_group_input_reads_the_panels_camel_case_payload() {
        let payload: serde_json::Value =
            serde_json::from_str(PANEL_PAYLOAD).expect("the shared fixture is JSON");
        let groups: Vec<SplitGroupInput> = serde_json::from_value(payload["groups"].clone())
            .expect("the panel's payload must deserialize");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].group_id, "g-1");
        assert_eq!(groups[0].members, vec!["s-a".to_owned(), "s-b".to_owned()]);
    }

    #[test]
    fn split_group_input_refuses_a_misspelled_payload_loudly() {
        for wrong in [
            serde_json::json!({ "group_id": "g-1", "members": [] }),
            serde_json::json!({ "groupId": "g-1", "members": [], "extra": true }),
            serde_json::json!({ "members": ["s-a"] }),
        ] {
            assert!(
                serde_json::from_value::<SplitGroupInput>(wrong.clone()).is_err(),
                "{wrong} must not deserialize"
            );
        }
    }
}
