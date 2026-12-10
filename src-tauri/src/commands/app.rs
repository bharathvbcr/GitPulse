//! Application settings, tools, grants, provenance, cleaner and update commands.

use super::*;
use crate::ipc_error::CommandError;

/// Checks whether a newer Waylode release has been published.
///
/// Opt-in at the call site: the frontend invokes this only when the user has
/// enabled the preference or pressed "Check now". Nothing here reaches the
/// network on its own.
///
/// Infallible by design — every failure arrives as an [`UpdateCheck`] with
/// `checked: false` and a reason, so a transport error can never be rendered
/// as "you are up to date".
///
/// `async fn` + [`off_thread`]: a sync body under `(async)` still runs on an
/// async runtime worker, and this one is a network `git ls-remote` that may
/// take its full timeout — holding a worker every other command needs.
///
/// `include_betas` is the user's "include beta releases" preference. Absent
/// means stable only, so a caller that predates the preference never offers
/// a beta. It filters the tag list locally and is never sent anywhere.
/// `manual` is true for user-initiated "Check now" / menu actions and bypasses
/// the 24h fail-closed backoff cache so a newly published release is detected
/// immediately.
#[tauri::command(async)]
pub async fn cmd_check_app_update(
    include_betas: Option<bool>,
    manual: Option<bool>,
) -> crate::updates::UpdateCheck {
    let channel = crate::updates::Channel::from_include_betas(include_betas.unwrap_or(false));
    let manual = manual.unwrap_or(false);
    off_thread(move || {
        Ok(crate::updates::check_for_update_with_options(
            channel, manual,
        ))
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(|err| crate::updates::UpdateCheck::failed_on(channel, err))
}

/// Returns the current global offline mode state, including whether
/// `WAYLODE_OFFLINE=1` forced offline mode at process startup.
#[tauri::command]
pub fn cmd_get_offline_mode() -> crate::offline::OfflineModeStatus {
    crate::offline::status()
}

/// Updates the runtime global offline mode preference synced from the frontend.
/// `WAYLODE_OFFLINE=1` in the process environment still overrides `false`.
#[tauri::command]
pub fn cmd_set_offline_mode(enabled: bool) -> crate::offline::OfflineModeStatus {
    crate::offline::set_offline_mode(enabled)
}

/// Fetches a bounded HTTPS image (opt-in GitHub avatar or clicked Markdown
/// image) on behalf of the webview so `img-src` can stay `'self' data: blob:`.
#[tauri::command(async)]
pub async fn cmd_fetch_remote_image(
    url: String,
    kind: String,
) -> Result<crate::remote_image::RemoteImagePayload, IpcError> {
    off_thread(move || {
        let parsed_kind = crate::remote_image::RemoteImageKind::parse(&kind)?;
        crate::remote_image::fetch_remote_image(&url, parsed_kind)
    })
    .await
}

/// MCP 2.0 / Agent Plugins 1.0 installer facts: binary path, plugin manifests, tool catalog.
/// Off the main thread: it stats, canonicalizes and reads files, and a plain
/// `#[tauri::command]` runs on the GUI thread.
#[tauri::command(async)]
pub async fn cmd_mcp_info() -> Result<crate::insights::McpInfo, IpcError> {
    off_thread(|| Ok(crate::insights::mcp_info())).await
}

/// What connecting an installed agent to the GitPulse MCP server would do.
/// Read-only: it stats `~/.local/bin`, probes login-shell `PATH`, and asks each
/// agent CLI `mcp get` / `plugin list`.
#[tauri::command(async)]
pub async fn cmd_agent_connect_plan(
    claude_mcp_only: Option<bool>,
) -> Result<crate::agent_connect::ConnectPlan, IpcError> {
    let mcp_only = claude_mcp_only.unwrap_or(false);
    off_thread(move || Ok(crate::agent_connect::plan_for_this_app_with(mcp_only))).await
}

/// Applies the connect plan after the user confirmed the one shown. Rebuilds
/// the plan itself, so only what is true now is written.
#[tauri::command(async)]
pub async fn cmd_agent_connect_apply(
    claude_mcp_only: Option<bool>,
) -> Result<crate::agent_connect::ConnectOutcome, IpcError> {
    let mcp_only = claude_mcp_only.unwrap_or(false);
    off_thread(move || Ok(crate::agent_connect::apply_for_this_app_with(mcp_only))).await
}

/// Removes a duplicate direct MCP server registration for Claude Code,
/// Antigravity, or Cursor after user confirmation, keeping the active plugin.
#[tauri::command(async)]
pub async fn cmd_agent_connect_resolve_conflict(
    agent: String,
) -> Result<crate::agent_connect::ConnectOutcome, IpcError> {
    off_thread(move || {
        crate::agent_connect::resolve_conflict_for_this_app(agent.trim())
            .map_err(CommandError::from)
    })
    .await
}

/// Probe whether `devmap` / `manvi` are installed, which path answered, and
/// whether a sibling checkout can feed an in-app install.
///
/// When `force_refresh` is `Some(false)`, returns a lightweight cached snapshot
/// backed by `tool_capability` without invalidating the cache, evaluating
/// install ladders, or spawning `probe_version` subprocesses. When `Some(true)`,
/// invalidates `tool_capability` and performs full ladder + version assessment.
/// When omitted (`None`), runs full status for backward compatibility.
#[tauri::command(async)]
pub async fn cmd_external_tools_status(
    force_refresh: Option<bool>,
) -> Result<crate::tool_install::ToolsStatus, IpcError> {
    off_thread(move || {
        Ok(match force_refresh {
            Some(false) => crate::tool_install::status_all_lightweight(),
            Some(true) => {
                crate::tool_capability::invalidate_all();
                crate::tool_install::status_all()
            }
            None => crate::tool_install::status_all(),
        })
    })
    .await
}

/// Install or force-update `devmap` (optionally with its analysis suite) or `manvi` via the install ladder.
#[tauri::command(async)]
pub async fn cmd_external_tool_install(
    tool: crate::tool_install::ExternalTool,
    rung: Option<crate::tool_install::InstallRung>,
    preset: Option<crate::tool_install::DevcouncilInstallPreset>,
) -> Result<crate::tool_install::InstallOutcome, IpcError> {
    off_thread(move || {
        Ok(crate::tool_install::install_with_options(
            tool,
            rung,
            preset.unwrap_or_default(),
        ))
    })
    .await
}

/// Cancel an in-flight [`cmd_external_tool_install`]. Best-effort: kills the
/// install process group when one is running.
#[tauri::command]
pub fn cmd_external_tool_install_cancel() {
    crate::tool_install::request_cancel();
}

/// Remove a GitPulse-owned binary (app bin dir only) and forget the saved path.
#[tauri::command(async)]
pub async fn cmd_external_tool_uninstall(
    tool: crate::tool_install::ExternalTool,
) -> Result<String, IpcError> {
    off_thread(move || crate::tool_install::uninstall_tool(tool).map_err(CommandError::from)).await
}

/// Hide or restore a tool without deleting it. Env overrides still win.
#[tauri::command(async)]
pub async fn cmd_external_tool_set_disabled(
    tool: crate::tool_install::ExternalTool,
    disabled: bool,
) -> Result<crate::tool_config::ToolConfigView, IpcError> {
    off_thread(move || {
        crate::tool_install::set_tool_disabled(tool, disabled)?;
        crate::tool_config::view().map_err(CommandError::from)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_tool_config_get() -> Result<crate::tool_config::ToolConfigView, IpcError> {
    off_thread(|| crate::tool_config::view().map_err(CommandError::from)).await
}

#[tauri::command(async)]
pub async fn cmd_tool_config_save(
    config: crate::tool_config::ToolConfig,
) -> Result<crate::tool_config::ToolConfigView, IpcError> {
    off_thread(move || {
        crate::tool_config::save_confirmed(&config, &crate::desktop::confirm::native)?;
        crate::tool_config::view().map_err(CommandError::from)
    })
    .await
}

/// What agent-session notifications did and did not do, plus the settings
/// that governed it.
///
/// One command answers both because the settings panel has to show them
/// together: "enabled, and nothing has been delivered" reads very differently
/// from "enabled, and nine were suppressed because you were watching".
#[tauri::command(async)]
pub async fn cmd_session_alerts() -> Result<SessionAlertsView, IpcError> {
    off_thread(|| {
        Ok(SessionAlertsView {
            settings: crate::tool_config::session_alerts(),
            status: crate::alerts::status(),
            // Named here rather than assembled in the UI so the two spellings
            // of "which platform can do this" cannot drift apart.
            bridge_supported: cfg!(unix),
        })
    })
    .await
}

#[derive(serde::Serialize)]
pub struct SessionAlertsView {
    pub settings: crate::tool_config::SessionAlertSettings,
    pub status: crate::alerts::SessionAlertStatus,
    pub bridge_supported: bool,
}

/// What a terminal tab starts an agent CLI with, and which modes exist.
///
/// The mode list travels with the settings rather than being written down in
/// the frontend: a chooser that offered a mode this build cannot expand would
/// be offering a launch that fails at spawn.
#[tauri::command(async)]
pub async fn cmd_agent_defaults() -> Result<AgentDefaultsView, IpcError> {
    off_thread(|| Ok(agent_defaults_view())).await
}

#[derive(serde::Serialize)]
pub struct AgentDefaultsView {
    pub defaults: crate::tool_config::AgentDefaults,
    /// Every permission mode, least authority first.
    pub modes: Vec<String>,
    /// Launchers that accept one. Strictly smaller than the tab strip's list:
    /// `shell` and `manvi` have no policy, and offering them a mode would
    /// produce a refusal at spawn rather than a setting.
    pub launchers: Vec<String>,
    /// The model fields each launcher takes, derived from the flag table so
    /// the panel never offers a control a launch would refuse.
    pub model_fields: std::collections::BTreeMap<String, Vec<String>>,
    /// Reasoning-effort levels, least first.
    pub effort_levels: Vec<String>,
    /// Launchers whose models GitPulse can list (`cmd_agent_models`), and
    /// how: `listed` by the CLI itself, or `known` from its aliases and the
    /// user's settings because the CLI publishes no list.
    pub model_listing: std::collections::BTreeMap<String, String>,
}

/// The stored defaults read back, with the vocabularies that describe them.
/// One builder for both the read and the save reply, so the two cannot differ.
pub(super) fn agent_defaults_view() -> AgentDefaultsView {
    use crate::workbench::terminal_command as command;
    AgentDefaultsView {
        defaults: crate::tool_config::agent_defaults(),
        modes: command::PERMISSION_MODES
            .iter()
            .map(|mode| (*mode).to_owned())
            .collect(),
        launchers: command::permission_launchers(),
        model_fields: command::model_launchers(),
        effort_levels: command::EFFORT_LEVELS
            .iter()
            .map(|level| (*level).to_owned())
            .collect(),
        model_listing: crate::workbench::agent_models::listing_launchers(),
    }
}

/// The models `launcher` can be started with, as its CLI says — offered as
/// suggestions by the model settings; the stored value stays free text.
///
/// Antigravity is asked with `agy models` (network, the user's sign-in, run
/// from the temporary directory, bounded, cached for ten minutes unless
/// `refresh`). Claude Code publishes no list, so its answer is its aliases
/// plus the models the user's own Claude settings name. A listing that failed
/// carries `error` beside an empty list rather than reading as no models.
#[tauri::command(async)]
pub async fn cmd_agent_models(
    launcher: String,
    refresh: Option<bool>,
) -> Result<crate::workbench::agent_models::AgentModelCatalog, IpcError> {
    off_thread(move || {
        crate::workbench::agent_models::models_for(launcher.trim(), refresh.unwrap_or(false))
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_agent_defaults_save(
    terminals: State<'_, crate::terminal::TerminalSessions>,
    defaults: crate::tool_config::AgentDefaults,
) -> Result<AgentDefaultsView, IpcError> {
    let terminals = terminals.inner().clone();
    off_thread(move || {
        crate::tool_config::set_agent_defaults(defaults)?;
        // Applied to the live registry here, so the next session obeys the
        // saved limit without a restart. Read back rather than taken from
        // the input, so the registry holds exactly what was stored.
        terminals.apply_stored_limit();
        Ok(agent_defaults_view())
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_session_alerts_save(
    settings: crate::tool_config::SessionAlertSettings,
) -> Result<SessionAlertsView, IpcError> {
    off_thread(move || {
        let bridge = settings.hook_bridge && settings.enabled;
        crate::tool_config::set_session_alerts(settings)?;
        // Applied here rather than at the next launch: turning the bridge off
        // has to actually remove the socket, or "off" would mean "still bound,
        // ignoring you".
        crate::alerts::bridge::apply(bridge);
        crate::workbench::agy_plugin::apply_from_settings();
        Ok(SessionAlertsView {
            settings: crate::tool_config::session_alerts(),
            status: crate::alerts::status(),
            bridge_supported: cfg!(unix),
        })
    })
    .await
}

/// The two Lappi switches, with what recording has done this process.
///
/// Both default to off. The view travels with the switches for the same
/// reason session alerts do: "recording on, nothing written" and "recording
/// on, stopped at the store cap" look the same from a switch alone.
#[tauri::command(async)]
pub async fn cmd_lappi_settings() -> Result<crate::lappi::LappiView, IpcError> {
    off_thread(|| Ok(crate::lappi::view())).await
}

#[tauri::command(async)]
pub async fn cmd_lappi_settings_save(
    settings: crate::tool_config::LappiSettings,
) -> Result<crate::lappi::LappiView, IpcError> {
    off_thread(move || {
        crate::tool_config::set_lappi_settings(settings)?;
        Ok(crate::lappi::view())
    })
    .await
}

/// Host load as this app sees it: the sensor state with the last-known
/// pressure and its age, the readings, and — when this process writes the
/// snapshot — its sessions, launched trees, memguard and orphans
/// (`docs/LOAD_GOVERNOR.md`).
#[tauri::command(async)]
pub async fn cmd_host_load_status() -> Result<crate::sysload::HostLoadStatus, IpcError> {
    off_thread(|| Ok(crate::sysload::status())).await
}

/// The build leases as Health shows them: who holds each slot, who waits, how
/// many may run and why, builds that ran unleased, and heavy builds running
/// with no slot. Read-only: nothing here takes, frees or moves a slot.
#[tauri::command(async)]
pub async fn cmd_host_load_leases(
    flights: State<'_, crate::singleflight::IpcSingleFlight>,
    queue_only: Option<bool>,
) -> Result<crate::sysload::lease::LeaseStatus, IpcError> {
    // A caller that only wants the queue (the terminal pill) skips the process
    // table and the marker directory; what it did not read says so.
    let queue_only = queue_only.unwrap_or(false);
    let full = !queue_only;
    flights
        .host_load_leases
        .run(queue_only, move || async move {
            off_thread(move || {
                let report = crate::sysload::governor_report();
                let verdict = &report.verdict;
                let load = if verdict.sensor.governs() {
                    crate::sysload::lease::Load::Verdict(crate::sysload::PublishedVerdict::of(
                        verdict,
                    ))
                } else {
                    crate::sysload::lease::Load::Unknown(verdict.message.clone())
                };
                #[cfg(unix)]
                let misses = if full {
                    crate::hooks::lease_wrapper::misses()
                } else {
                    Err("not read: this was a queue-only read".to_string())
                };
                #[cfg(not(unix))]
                let misses = Err("build leases are not supported on this platform".to_string());
                let active_sessions = if full {
                    crate::sysload::observe_sessions()
                        .ok()
                        .map(|sessions| u32::try_from(sessions.len()).unwrap_or(u32::MAX))
                } else {
                    None
                };
                Ok(crate::sysload::lease::status_with_sessions(
                    crate::tool_config::default_config_dir().as_deref(),
                    &crate::tool_config::host_load_leases(),
                    &crate::tool_config::host_load_sessions(),
                    active_sessions,
                    report.override_remaining_s.is_some(),
                    &load,
                    misses,
                    full,
                ))
            })
            .await
        })
        .await
}

/// Cancels a queued agent launch ticket by file name (whether held in this
/// process or by another CLI/MCP process via a `.cancel` marker).
#[tauri::command(async)]
pub async fn cmd_host_load_cancel_launch(ticket_name: String) -> Result<bool, IpcError> {
    off_thread(move || {
        #[cfg(unix)]
        {
            let cfg = crate::tool_config::default_config_dir()
                .ok_or_else(|| "HOME is not set".to_string())?;
            Ok(crate::sysload::lease::cancel_launch_ticket(
                &cfg,
                &ticket_name,
            )?)
        }
        #[cfg(not(unix))]
        {
            let _ = ticket_name;
            Ok(false)
        }
    })
    .await
}

/// Which agent sessions are idle, and why each other one is not
/// (`sysload::activity`). Read-only.
#[tauri::command(async)]
pub async fn cmd_host_load_idle(
    state: tauri::State<'_, crate::terminal::TerminalSessions>,
    flights: State<'_, crate::singleflight::IpcSingleFlight>,
) -> Result<crate::sysload::activity::IdleReport, IpcError> {
    let sessions = state.inner().clone();
    flights
        .host_load_idle
        .run((), move || async move {
            off_thread(move || Ok(crate::sysload::activity::report(&sessions))).await
        })
        .await
}

/// Parks one idle session a person chose in Health: after a Yes in a native
/// dialog that page script cannot click, its terminal is closed and its
/// conversation is offered for reopening. Everything is checked again after the
/// dialog. Click-only: there is no agent path to this.
#[tauri::command(async)]
pub async fn cmd_host_load_park(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::terminal::TerminalSessions>,
    session_id: String,
) -> Result<String, IpcError> {
    let sessions = state.inner().clone();
    let ledger = sessions.session_ledger().clone();
    let message = off_thread(move || {
        crate::sysload::activity::park_session(
            &sessions,
            &session_id,
            &crate::desktop::confirm::native,
        )
        .map_err(CommandError::from)
    })
    .await?;
    ledger.emit_view(&app);
    Ok(message)
}

/// Sends SIGTERM to a foreign orphan Health listed, after the person clicked
/// Terminate on it and then answered Yes in a native dialog the webview cannot
/// click. Every condition is re-checked on the live process before and after
/// that dialog (`sysload::terminate_orphan`); anything changed refuses.
/// `start_us` is microseconds since the epoch, well inside a JavaScript
/// number's exact range.
#[tauri::command(async)]
pub async fn cmd_host_load_terminate_orphan(pid: i32, start_us: u64) -> Result<String, IpcError> {
    off_thread(move || {
        crate::sysload::terminate_orphan(pid, start_us, &crate::desktop::confirm::native)
            .map_err(CommandError::from)
    })
    .await
}

/// A person's "Admit anyway" on a refused agent launch: after a Yes in a
/// native dialog that page script cannot click, launches pass for two
/// minutes (`sysload::admit_anyway`). There is no agent path to this.
#[tauri::command(async)]
pub async fn cmd_host_load_admit_anyway() -> Result<String, IpcError> {
    off_thread(|| {
        crate::sysload::admit_anyway(&crate::desktop::confirm::native).map_err(CommandError::from)
    })
    .await
}

/// Cancels a queued agent launch ticket in the in-process Host-Load Governor
/// queue before any worktree or PTY is created. Returns `true` if the ticket
/// was waiting and removed, or `false` if it was already admitted or gone.
#[tauri::command(async)]
pub async fn cmd_host_load_cancel_queued_launch(ticket_id: String) -> Result<bool, IpcError> {
    off_thread(move || Ok(crate::sysload::cancel_queued_launch(&ticket_id))).await
}

/// What the pressure-relief supervisor has published (`host-relief.v1.json`):
/// absent, fresh, stale or unreadable, never a bare "nothing paused" for a
/// file that could not be read. Read-only.
#[tauri::command(async)]
pub async fn cmd_host_relief_status(
    flights: State<'_, crate::singleflight::IpcSingleFlight>,
) -> Result<crate::sysload::relief_status::ReliefOutcome, IpcError> {
    flights
        .host_relief_status
        .run((), || async {
            off_thread(|| {
                let dir = crate::sysload::relief_status::default_dir().ok_or_else(|| {
                    CommandError::from("there is no per-user config directory".to_string())
                })?;
                Ok(crate::sysload::relief_status::read_status(&dir))
            })
            .await
        })
        .await
}

/// A person's "Resume all" in Health: leaves `host-relief-resume.request` for
/// the supervisor, which resumes every process it paused on its next tick.
///
/// Security impact: this widens nothing a person could not already do. It
/// writes one small file in GitPulse's own per-user config directory and sends
/// no signal itself; what the supervisor does with it is resume processes it
/// stopped, which only ever ends a pause. This IPC is granted to the main
/// window only. The request file it writes is not behind that grant: any
/// process of the same user, an agent whose build was paused included, can write
/// the same file, so what the supervisor does with a request is its own
/// decision to bound.
#[tauri::command(async)]
pub async fn cmd_host_relief_request_resume() -> Result<(), IpcError> {
    off_thread(|| {
        crate::sysload::relief_status::request_resume("health").map_err(|error| {
            CommandError::from(format!("the resume request was not written: {error}"))
        })
    })
    .await
}

/// A person's "End" in Health, after its confirmation: leaves
/// `host-relief-terminate.request` naming one paused tree by pid and start time.
///
/// Security impact: this IPC is granted to the main window only, and it sends
/// no signal itself. What it can make the supervisor do is end a process tree
/// the supervisor itself stopped (never an arbitrary pid: a request for any
/// other tree is ignored and recorded), which a person could do by hand with
/// `kill`. The request file is not behind the grant: any process of the same
/// user can write it, so the supervisor bounds what it does with one (the pid
/// and start time must match a tree it currently holds paused, the request
/// expires in two minutes, and only processes it journaled as running are
/// signalled).
#[tauri::command(async)]
pub async fn cmd_host_relief_request_terminate(
    pid: u32,
    start_us: u64,
    since_ms: u64,
) -> Result<(), IpcError> {
    off_thread(move || {
        let id = crate::sysload::relief_status::TreeId {
            pid,
            start_us,
            since_ms,
        };
        crate::sysload::relief_status::request_terminate("health", id).map_err(|error| {
            CommandError::from(format!("the end request was not written: {error}"))
        })
    })
    .await
}

/// A person's "Pause" on an offer in Health, after its confirmation: leaves
/// `host-relief-pause.request` naming one offered tree by pid and start time.
///
/// Security impact: the same shape as [`cmd_host_relief_request_terminate`]. No
/// signal is sent here; the supervisor pauses only a tree it is currently
/// offering (an observed session's, never an untrusted repository's), after
/// screening it again and within its per-session and per-host limits, and the
/// pause ends by every normal resume rule. This IPC is granted to the main
/// window only.
#[tauri::command(async)]
pub async fn cmd_host_relief_request_pause(
    pid: u32,
    start_us: u64,
    since_ms: u64,
) -> Result<(), IpcError> {
    off_thread(move || {
        let id = crate::sysload::relief_status::TreeId {
            pid,
            start_us,
            since_ms,
        };
        crate::sysload::relief_status::request_pause("health", id).map_err(|error| {
            CommandError::from(format!("the pause request was not written: {error}"))
        })
    })
    .await
}

/// The host-load kill switch, as stored.
#[tauri::command(async)]
pub async fn cmd_host_load_settings() -> Result<crate::tool_config::HostLoadSettings, IpcError> {
    off_thread(|| Ok(crate::tool_config::host_load_settings())).await
}

/// Stores the kill switch; the sampler publishes it on its next tick.
#[tauri::command(async)]
pub async fn cmd_host_load_settings_save(
    settings: crate::tool_config::HostLoadSettings,
) -> Result<crate::tool_config::HostLoadSettings, IpcError> {
    off_thread(move || {
        crate::tool_config::set_host_load_settings(settings)?;
        Ok(crate::tool_config::host_load_settings())
    })
    .await
}

/// Whether agent turn checkpoints are enabled, as stored in `tools.json`.
#[tauri::command(async)]
pub async fn cmd_turn_checkpoint_settings(
) -> Result<crate::tool_config::TurnCheckpointSettings, IpcError> {
    off_thread(|| Ok(crate::tool_config::turn_checkpoint_settings())).await
}

/// Persists the agent turn checkpoint toggle to `tools.json` and returns the stored value.
#[tauri::command(async)]
pub async fn cmd_turn_checkpoint_settings_save(
    settings: crate::tool_config::TurnCheckpointSettings,
) -> Result<crate::tool_config::TurnCheckpointSettings, IpcError> {
    off_thread(move || {
        crate::tool_config::set_turn_checkpoint_settings(settings)?;
        Ok(crate::tool_config::turn_checkpoint_settings())
    })
    .await
}

/// Current idle memory efficiency settings, as stored.
#[tauri::command(async)]
pub async fn cmd_idle_memory_settings() -> Result<crate::tool_config::IdleMemorySettings, IpcError>
{
    off_thread(|| Ok(crate::tool_config::idle_memory_settings())).await
}

/// Persists idle memory efficiency settings.
#[tauri::command(async)]
pub async fn cmd_idle_memory_settings_save(
    settings: crate::tool_config::IdleMemorySettings,
) -> Result<crate::tool_config::IdleMemorySettings, IpcError> {
    off_thread(move || {
        crate::tool_config::save_idle_memory_settings(settings).map_err(CommandError::from)
    })
    .await
}

/// Whether this repository posts verification results to GitHub. Off until
/// turned on; an unreadable setting is an error, never a yes.
#[tauri::command(async)]
pub async fn cmd_verify_status_enabled(repo_path: String) -> Result<bool, IpcError> {
    off_thread(move || crate::workbench::verify_status::enabled_for(&repo_path)).await
}

#[tauri::command(async)]
pub async fn cmd_verify_status_save(repo_path: String, enabled: bool) -> Result<(), IpcError> {
    off_thread(move || crate::workbench::verify_status::set_enabled(&repo_path, enabled)).await
}

/// Posts a task's verification verdict to GitHub as a commit status (and
/// optionally a PR comment) through `gh`. Only a person's explicit action
/// reaches this: it is a desktop command, and no MCP tool calls it. Refused
/// unless the repository opted in; `dry_run` returns what would be sent.
#[tauri::command(async)]
pub async fn cmd_verify_status_post(
    repo_path: String,
    task_id: String,
    comment: bool,
    dry_run: bool,
    workbench: State<'_, crate::workbench::WorkbenchState>,
) -> Result<crate::workbench::verify_status::PostedVerifyStatus, IpcError> {
    let workbench = workbench.inner().clone();
    off_thread(move || {
        crate::workbench::verify_status::post_via_app(
            &workbench, &repo_path, &task_id, comment, dry_run,
        )
    })
    .await
}

/// One agent attempt's review, for its task panel (`docs/AGENT_OUTPUT_REVIEW.md`).
#[tauri::command(async)]
pub async fn cmd_attempt_review(
    run_id: String,
    workbench: State<'_, crate::workbench::WorkbenchState>,
) -> Result<crate::workbench::review::AttemptReview, IpcError> {
    let workbench = workbench.inner().clone();
    off_thread(move || crate::workbench::review::attempt_review(&workbench, &run_id, None)).await
}

/// Records a person's decision on an ended attempt's current commit range:
/// `approve`, `request_changes`, `deny`, or `merge_unreviewed` (which needs a
/// note saying why).
#[tauri::command(async)]
pub async fn cmd_attempt_review_record(
    run_id: String,
    decision: String,
    note: Option<String>,
    workbench: State<'_, crate::workbench::WorkbenchState>,
) -> Result<crate::workbench::review::AttemptReview, IpcError> {
    let workbench = workbench.inner().clone();
    off_thread(move || {
        crate::workbench::review::attempt_review(
            &workbench,
            &run_id,
            Some((&decision, note.as_deref())),
        )
    })
    .await
}

/// Turns the review gate on or off for the repository `repo_path` belongs to.
#[tauri::command(async)]
pub async fn cmd_review_gate_save(repo_path: String, enabled: bool) -> Result<(), IpcError> {
    off_thread(move || {
        let dir = crate::harness::review::common_dir(std::path::Path::new(&repo_path))?;
        crate::tool_config::set_review_gate(Some(&dir), Some(enabled)).map_err(CommandError::from)
    })
    .await
}

fn resolve_optional_common_dir(
    repo_path: Option<&str>,
    repo_common_dir: Option<&str>,
) -> Result<Option<String>, CommandError> {
    if let Some(dir) = repo_common_dir.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(Some(dir.to_string()));
    }
    let Some(path) = repo_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let canon = crate::engine::git_cli::validate_repo(path)?;
    let common = crate::engine::git_cli::resolve_git_common_dir(&canon)?;
    let common_str = common
        .to_str()
        .ok_or_else(|| CommandError::from("repository common Git directory is not valid UTF-8"))?;
    Ok(Some(common_str.to_string()))
}

/// Returns the global default and per-repository turn checkpoint capture policy.
#[tauri::command(async)]
pub async fn cmd_turn_checkpoint_policy(
    repo_path: Option<String>,
) -> Result<crate::tool_config::TurnCheckpointPolicyView, IpcError> {
    off_thread(move || {
        let common_dir = resolve_optional_common_dir(repo_path.as_deref(), None)?;
        Ok(crate::tool_config::turn_checkpoint_policy_view(common_dir))
    })
    .await
}

/// Saves the global default and/or a per-repository turn checkpoint capture policy.
#[tauri::command(async)]
pub async fn cmd_turn_checkpoint_policy_save(
    default_enabled: Option<bool>,
    repo_path: Option<String>,
    repo_common_dir: Option<String>,
    repo_enabled: Option<bool>,
    clear_repo_override: Option<bool>,
) -> Result<crate::tool_config::TurnCheckpointPolicyView, IpcError> {
    off_thread(move || {
        let common_dir =
            resolve_optional_common_dir(repo_path.as_deref(), repo_common_dir.as_deref())?;
        crate::tool_config::save_turn_checkpoint_policy(
            default_enabled,
            common_dir.as_deref(),
            repo_enabled,
            clear_repo_override.unwrap_or(false),
        )
        .map_err(CommandError::from)
    })
    .await
}

/// The features turned off in Settings → Features (`tools.json` `features`).
#[tauri::command(async)]
pub async fn cmd_features() -> Result<crate::tool_config::FeaturesView, IpcError> {
    off_thread(move || Ok(crate::tool_config::features_view())).await
}

/// Replaces the list of turned-off features. Refused while the stored block is
/// unreadable, and for an id that fails the shape or bounds.
#[tauri::command(async)]
pub async fn cmd_features_save(
    disabled: Vec<String>,
) -> Result<crate::tool_config::FeaturesView, IpcError> {
    off_thread(move || {
        crate::tool_config::set_features(disabled).map_err(CommandError::from)?;
        Ok(crate::tool_config::features_view())
    })
    .await
}

/// Reports which terminal sessions the user can actually see.
///
/// Plural because a split terminal shows two at once. Only the renderer knows
/// which tabs are on screen; whether the *window* has focus is read natively
/// at decision time, so a renderer that stops running — the case in which a
/// notification matters most — cannot leave a session looking attended.
///
/// `background_ids` names the sessions whose tab is open but not on screen.
/// The same fact answers a second question: a session nobody is looking at has
/// its output delivered in larger, rarer batches. Absent means no session is
/// known to be in the background. Only a session named here is batched harder;
/// one the view never mentioned is shown at full rate.
#[tauri::command(async)]
pub async fn cmd_session_alerts_visible(
    terminals: State<'_, crate::terminal::TerminalSessions>,
    session_ids: Vec<String>,
    background_ids: Option<Vec<String>>,
) -> Result<(), IpcError> {
    crate::alerts::set_visible_sessions(session_ids);
    crate::terminal::set_background_sessions(&terminals, &background_ids.unwrap_or_default());
    Ok(())
}

/// What every agent session stands asking for right now.
///
/// The renderer hears attention as events, and an event emitted while no page
/// was listening — before the listener bound, or across a window reload — is
/// gone. A page reads this once it is listening, so an agent that asked for
/// permission while the window reloaded is still shown asking.
#[tauri::command(async)]
pub async fn cmd_session_attention_standing(
) -> Result<Vec<crate::alerts::StandingAttention>, IpcError> {
    Ok(crate::alerts::standing())
}

/// The user typed into a session that was asking for something.
///
/// Tells the notifier, which owns what stands: without this, an answered
/// question was replayed to the next page, and its banner stayed in the
/// notification centre asking it.
#[tauri::command(async)]
pub async fn cmd_session_attention_answered(session_id: String) -> Result<(), IpcError> {
    crate::alerts::answer(&session_id).map_err(Into::into)
}

#[tauri::command(async)]
pub async fn cmd_tool_ladder(
    tool: crate::tool_install::ExternalTool,
) -> Result<crate::tool_install::LadderAssessment, IpcError> {
    off_thread(move || Ok(crate::tool_install::assess_ladder(tool))).await
}

#[tauri::command(async)]
pub async fn cmd_tool_preflight(
    tool: crate::tool_install::ExternalTool,
) -> Result<crate::tool_install::PreflightReport, IpcError> {
    off_thread(move || Ok(crate::tool_install::preflight(tool))).await
}

#[tauri::command(async)]
pub async fn cmd_tool_verify(
    tool: crate::tool_install::ExternalTool,
) -> Result<crate::tool_install::VerifyReport, IpcError> {
    off_thread(move || Ok(crate::tool_install::verify_connected(tool))).await
}

#[tauri::command(async)]
pub async fn cmd_onboarding_clone_source(
    tool: crate::tool_install::ExternalTool,
    parent_dir: String,
) -> Result<crate::tool_install::CloneSourceOutcome, IpcError> {
    off_thread(move || Ok(crate::tool_install::clone_source(tool, &parent_dir))).await
}

#[tauri::command]
pub fn cmd_tool_capability_refresh() {
    crate::tool_capability::invalidate_all();
}

/// The harness's grant ledger for this repository.
///
/// Read-only, and a file read rather than a protocol op: the serve plane holds
/// no grant ledger, so an op there could only ever answer "none". Revocation is
/// deliberately absent — it mutates state Manvi owns, and a second writer could
/// interleave with the harness's own serialised writes.
#[tauri::command(async)]
pub async fn cmd_grants_view(repo_path: String) -> Result<crate::grants::GrantView, IpcError> {
    off_thread(move || Ok(crate::grants::view(&repo_path))).await
}

/// Discovers the model servers running on this machine.
///
/// Separate from `cmd_ai_status`, which reports the *selected* model. This
/// answers "what could I select", which the AI settings had no way to ask: the
/// harness's capability probe requires a base URL and a model, which is the
/// answer rather than the question.
#[tauri::command(async)]
pub async fn cmd_local_scan() -> Result<crate::harness::ScanResult, IpcError> {
    off_thread(|| crate::ai::scan_local_servers().map_err(CommandError::from)).await
}

// --- provenance freshness ---------------------------------------------

/// Provenance freshness for one commit.
///
/// A verification note is a claim about a tree at a moment. This says how far
/// the world has moved since — and, when it cannot say, says that instead. The
/// `distance`/`confidence` pair is `null` rather than zero on every failure:
/// zero is the strongest claim the type can make, and handing it out because
/// git could not answer is how a stale badge comes to read as a fresh one.
#[tauri::command(async)]
pub async fn cmd_provenance_freshness(
    repo_path: String,
    commit_sha: String,
    base_branch: Option<String>,
) -> Result<crate::engine::ProvenanceFreshness, IpcError> {
    // Checked before the pool, where no producer runs: a path refusal is text.
    let repo = validate_repo(&repo_path).map_err(|e| IpcError::from(e.into_message()))?;
    off_thread(move || {
        Ok(crate::engine::provenance::compute_freshness(
            &repo.to_string_lossy(),
            &commit_sha,
            base_branch.as_deref(),
        ))
    })
    .await
}

/// Provenance freshness for many revisions at once, in input order.
///
/// The branch list and the pull-request list each want a badge per row, and a
/// per-row round trip would be a subprocess per branch. The batch resolves
/// every revision in one `git cat-file`, reads each notes ref once, and only
/// then measures — and only the commits that carry a note, because a commit
/// nobody verified has no verification whose age could decay.
///
/// Accepts ref names as well as shas: pull requests arrive as `head_ref`.
#[tauri::command(async)]
pub async fn cmd_provenance_freshness_batch(
    repo_path: String,
    revisions: Vec<String>,
    base_branch: Option<String>,
) -> Result<Vec<crate::engine::ProvenanceFreshness>, IpcError> {
    // Checked before the pool, where no producer runs: a path refusal is text.
    let repo = validate_repo(&repo_path).map_err(|e| IpcError::from(e.into_message()))?;
    off_thread(move || {
        Ok(crate::engine::provenance::freshness_batch(
            &repo.to_string_lossy(),
            &revisions,
            base_branch.as_deref(),
        ))
    })
    .await
}

#[tauri::command]
pub async fn cmd_cleaner_state() -> Result<crate::storage::hygiene::global::CleanerState, IpcError>
{
    off_thread(|| crate::storage::hygiene::global::service()?.state()).await
}

#[tauri::command]
pub async fn cmd_cleaner_save(
    config: crate::storage::hygiene::global::CleanerConfig,
) -> Result<crate::storage::hygiene::global::CleanerState, IpcError> {
    off_thread(move || crate::storage::hygiene::global::service()?.save(config)).await
}

#[tauri::command]
pub async fn cmd_cleaner_scan(
) -> Result<crate::storage::hygiene::global::CleanerInventory, IpcError> {
    off_thread(|| crate::storage::hygiene::global::service()?.inventory()).await
}

#[tauri::command]
pub async fn cmd_cleaner_run(
    revision: u64,
) -> Result<crate::storage::hygiene::global::CleanerState, IpcError> {
    off_thread(move || {
        crate::storage::hygiene::global::service()?.start(
            false,
            revision,
            crate::storage::hygiene::global::current_time(),
        )
    })
    .await
}

#[tauri::command]
pub async fn cmd_cleaner_cancel() -> Result<crate::storage::hygiene::global::CleanerState, IpcError>
{
    off_thread(|| crate::storage::hygiene::global::service()?.cancel()).await
}
