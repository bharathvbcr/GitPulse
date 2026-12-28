// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
/// async runtime worker, and this one is a network request that may take its
/// full timeout — holding a worker every other command needs.
///
/// `include_betas` is the user's "include beta releases" preference. Absent
/// means stable only, so a caller that predates the preference never offers
/// a beta. It chooses which channel manifest is fetched.
/// `manual` is true for user-initiated "Check now" / menu actions and bypasses
/// the 24h fail-closed backoff cache so a newly published release is detected
/// immediately.
#[tauri::command(async)]
pub async fn cmd_check_app_update(
    include_betas: Option<bool>,
    manual: Option<bool>,
) -> crate::desktop::updater::UpdateCheck {
    let channel = match include_betas {
        Some(true) => crate::desktop::updater::ReleaseChannel::OssBeta,
        Some(false) | None => crate::desktop::updater::load_channel()
            .unwrap_or(crate::desktop::updater::ReleaseChannel::OssStable),
    };
    let manual = manual.unwrap_or(false);
    crate::desktop::updater::check_channel_manifest_async(channel, manual).await
}

/// MCP 2.0 / Agent Plugins 1.0 installer facts: binary path, plugin manifests, tool catalog.
/// Off the main thread: it stats, canonicalizes and reads files, and a plain
/// `#[tauri::command]` runs on the GUI thread.
#[tauri::command(async)]
pub async fn cmd_mcp_info() -> Result<crate::insights::McpInfo, IpcError> {
    off_thread(|| Ok(crate::insights::mcp_info())).await
}

/// What connecting an installed agent to the GitPulse MCP server would do.
/// Read-only: it stats `~/.local/bin` and asks each agent CLI `mcp get`.
#[tauri::command(async)]
pub async fn cmd_agent_connect_plan(
    options: Option<crate::agent_connect::ConnectOptions>,
) -> Result<crate::agent_connect::ConnectPlan, IpcError> {
    let opts = options.unwrap_or_default();
    off_thread(move || Ok(crate::agent_connect::plan_for_this_app_with_options(&opts))).await
}

/// Applies the connect plan after the user confirmed the one shown. Rebuilds
/// the plan itself, so only what is true now is written.
#[tauri::command(async)]
pub async fn cmd_agent_connect_apply(
    options: Option<crate::agent_connect::ConnectOptions>,
) -> Result<crate::agent_connect::ConnectOutcome, IpcError> {
    let opts = options.unwrap_or_default();
    off_thread(move || Ok(crate::agent_connect::apply_for_this_app_with_options(&opts))).await
}

/// Previews offline plugin bundle installation, status, or uninstallation.
/// Always read-only: enforces `dry_run = true` so preview calls never mutate disk.
#[tauri::command(async)]
pub async fn cmd_plugin_bundle_plan(
    options: Option<crate::plugin_bundle::PluginOptions>,
) -> Result<crate::plugin_bundle::PluginPlan, IpcError> {
    let opts = crate::plugin_bundle::read_only_plan_options(options);
    off_thread(move || Ok(crate::plugin_bundle::run_for_this_host(&opts).plan)).await
}

/// Applies an offline plugin bundle operation (install or uninstall) after
/// user confirmation. Re-plans before and after applying so the returned
/// outcome reflects live disk state.
#[tauri::command(async)]
pub async fn cmd_plugin_bundle_apply(
    options: Option<crate::plugin_bundle::PluginOptions>,
) -> Result<crate::plugin_bundle::PluginOutcome, IpcError> {
    let opts = options.unwrap_or_else(|| crate::plugin_bundle::PluginOptions {
        operation: crate::plugin_bundle::PluginOperation::Install,
        ..crate::plugin_bundle::PluginOptions::default()
    });
    off_thread(move || Ok(crate::plugin_bundle::run_for_this_host(&opts))).await
}

/// Probe whether `devmap` / `manvi` are installed, which path answered, and
/// whether a sibling checkout can feed an in-app install.
#[tauri::command(async)]
pub async fn cmd_external_tools_status() -> Result<crate::tool_install::ToolsStatus, IpcError> {
    off_thread(|| {
        let mut status = crate::tool_install::status_all();
        for tool in [&mut status.devmap, &mut status.manvi] {
            tool.reason = tool.reason.take().map(crate::engine::process::for_a_person);
        }
        Ok(status)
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
    base: Option<crate::tool_config::ToolConfig>,
) -> Result<crate::tool_config::ToolConfigView, IpcError> {
    off_thread(move || {
        let indexed = crate::tool_config::mavi_conversation_index();
        crate::tool_config::save_confirmed_from(
            &config,
            base.as_ref(),
            &crate::desktop::confirm::native,
        )?;
        // Turning the conversation index off keeps no copy behind.
        if indexed && !crate::tool_config::mavi_conversation_index() {
            crate::mavi::transcript_index::delete_index()?;
        }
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
    base: Option<crate::tool_config::AgentDefaults>,
) -> Result<AgentDefaultsView, IpcError> {
    let terminals = terminals.inner().clone();
    off_thread(move || {
        crate::tool_config::set_agent_defaults_from(defaults, base)?;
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

/// The Lappi switches, socket availability, and what recording has done this process.
///
/// Backed by [`crate::lappi::backend::ProductionLappiBackend`] so desktop settings
/// read/write `tool_config.rs` and live `lappi::view()` store status directly.
#[tauri::command(async)]
pub async fn cmd_lappi_settings() -> Result<crate::lappi::LappiView, IpcError> {
    off_thread(|| {
        use crate::lappi::backend::{LappiBackend as _, ProductionLappiBackend};
        ProductionLappiBackend::new()
            .load()
            .map_err(CommandError::plain)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_lappi_settings_save(
    settings: crate::tool_config::LappiSettings,
    base: Option<crate::tool_config::LappiSettings>,
) -> Result<crate::lappi::LappiView, IpcError> {
    off_thread(move || {
        use crate::lappi::backend::{LappiBackend as _, ProductionLappiBackend};
        let backend = ProductionLappiBackend::new();
        match base {
            None => backend.save(settings),
            Some(base) => crate::tool_config::set_lappi_settings_from(settings, &base)
                .and_then(|()| backend.load()),
        }
        .map_err(CommandError::plain)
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

/// Recent bounded host-load pulse ring buffer, fetched on demand when the
/// status-bar popover opens or Health mounts.
#[tauri::command(async)]
pub async fn cmd_host_load_history() -> Result<Vec<crate::sysload::HostLoadPulse>, IpcError> {
    off_thread(|| Ok(crate::sysload::history())).await
}

/// The build leases as Health shows them: who holds each slot, who waits, how
/// many may run and why, builds that ran unleased, and heavy builds running
/// with no slot. Read-only: nothing here takes, frees or moves a slot.
#[tauri::command(async)]
pub async fn cmd_host_load_leases(
    queue_only: Option<bool>,
) -> Result<crate::sysload::lease::LeaseStatus, IpcError> {
    // A caller that only wants the queue (the terminal pill) skips the process
    // table and the marker directory; what it did not read says so.
    let full = !queue_only.unwrap_or(false);
    off_thread(move || {
        let report = crate::sysload::governor_report();
        let verdict = &report.verdict;
        let load = if verdict.sensor.governs() {
            crate::sysload::lease::Load::Verdict(crate::sysload::PublishedVerdict::of(verdict))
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
        Ok(crate::sysload::lease::status(
            crate::path_layout::state_dir().as_deref(),
            &crate::tool_config::host_load_leases(),
            &load,
            misses,
            full,
        ))
    })
    .await
}

/// Which agent sessions are idle, and why each other one is not
/// (`sysload::activity`). Read-only.
#[tauri::command(async)]
pub async fn cmd_host_load_idle(
    state: tauri::State<'_, crate::terminal::TerminalSessions>,
) -> Result<crate::sysload::activity::IdleReport, IpcError> {
    let sessions = state.inner().clone();
    off_thread(move || Ok(crate::sysload::activity::report(&sessions))).await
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

/// What the pressure-relief supervisor has published (`host-relief.v1.json`):
/// absent, fresh, stale or unreadable, never a bare "nothing paused" for a
/// file that could not be read. Read-only.
#[tauri::command(async)]
pub async fn cmd_host_relief_status(
) -> Result<crate::sysload::relief_status::ReliefOutcome, IpcError> {
    off_thread(|| {
        let dir = crate::sysload::relief_status::default_dir().ok_or_else(|| {
            CommandError::from("there is no per-user config directory".to_string())
        })?;
        Ok(crate::sysload::relief_status::read_status(&dir))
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

/// Turn checkpoint settings payload exposed to Settings and TurnCheckpointsPanel.
///
/// `enabled` is whether turns are captured on this system, which off macOS
/// needs more than the stored `enabled`
/// ([`crate::tool_config::TurnCheckpointSettings::captures`]). `supported`
/// reports whether hook-driven capture is built for this system, so that other
/// builds can explain why the toggle is disabled without hiding the preference.
/// `direct` is whether the agent's hook writes the checkpoint itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointSettingsView {
    pub enabled: bool,
    pub supported: bool,
    pub direct: bool,
    /// Whether local Mavi threads are captured too, while `enabled`.
    pub mavi: bool,
}

impl TurnCheckpointSettingsView {
    fn from_stored(stored: crate::tool_config::TurnCheckpointSettings) -> Self {
        Self {
            enabled: stored.captures(),
            supported: cfg!(any(
                target_os = "macos",
                target_os = "linux",
                target_os = "windows"
            )),
            direct: !cfg!(target_os = "macos"),
            mavi: stored.mavi,
        }
    }
}

/// Current turn checkpoint settings and host capture support.
#[tauri::command(async)]
pub async fn cmd_turn_checkpoint_settings() -> Result<TurnCheckpointSettingsView, IpcError> {
    off_thread(|| {
        Ok(TurnCheckpointSettingsView::from_stored(
            crate::tool_config::turn_checkpoint_settings(),
        ))
    })
    .await
}

/// Persists `turn_checkpoints.enabled` in `tools.json`.
#[tauri::command(async)]
pub async fn cmd_turn_checkpoint_settings_save(
    enabled: bool,
) -> Result<TurnCheckpointSettingsView, IpcError> {
    off_thread(move || {
        crate::tool_config::set_turn_checkpoints_enabled(enabled).map_err(CommandError::from)?;
        Ok(TurnCheckpointSettingsView::from_stored(
            crate::tool_config::turn_checkpoint_settings(),
        ))
    })
    .await
}

/// Persists `turn_checkpoints.mavi` in `tools.json`.
#[tauri::command(async)]
pub async fn cmd_turn_checkpoint_mavi_save(
    enabled: bool,
) -> Result<TurnCheckpointSettingsView, IpcError> {
    off_thread(move || {
        crate::tool_config::set_turn_checkpoints_mavi(enabled).map_err(CommandError::from)?;
        Ok(TurnCheckpointSettingsView::from_stored(
            crate::tool_config::turn_checkpoint_settings(),
        ))
    })
    .await
}

/// Explicit claim-guard modes exposed to Settings.
///
/// Always serializes both fields even when they match the default `ask`, while
/// leaving `ToolConfig`'s `skip_serializing_if` attributes untouched on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimGuardSettingsView {
    pub shared_checkout_guard: crate::tool_config::SharedCheckoutGuardMode,
    pub cross_worktree_claim_guard: crate::tool_config::SharedCheckoutGuardMode,
}

/// Current shared-checkout and cross-worktree claim-guard modes.
#[tauri::command(async)]
pub async fn cmd_claim_guard_settings() -> Result<ClaimGuardSettingsView, IpcError> {
    off_thread(|| {
        Ok(ClaimGuardSettingsView {
            shared_checkout_guard: crate::tool_config::shared_checkout_guard(),
            cross_worktree_claim_guard: crate::tool_config::cross_worktree_claim_guard(),
        })
    })
    .await
}

/// Persists `shared_checkout_guard` and `cross_worktree_claim_guard` to `tools.json`.
#[tauri::command(async)]
pub async fn cmd_claim_guard_settings_save(
    settings: ClaimGuardSettingsView,
    base: Option<ClaimGuardSettingsView>,
) -> Result<ClaimGuardSettingsView, IpcError> {
    off_thread(move || {
        // With `base`, what the page was showing, only what it changed is saved.
        let changed = |pick: fn(&ClaimGuardSettingsView) -> _| {
            let next = pick(&settings);
            (base.as_ref().map(pick) != Some(next)).then_some(next)
        };
        crate::tool_config::set_claim_guards(
            changed(|view| view.shared_checkout_guard),
            changed(|view| view.cross_worktree_claim_guard),
        )
        .map_err(CommandError::from)?;
        Ok(ClaimGuardSettingsView {
            shared_checkout_guard: crate::tool_config::shared_checkout_guard(),
            cross_worktree_claim_guard: crate::tool_config::cross_worktree_claim_guard(),
        })
    })
    .await
}

fn compiler_cache_status() -> Result<crate::build_cache::CompilerCacheStatus, CommandError> {
    let dir = crate::build_cache::default_build_cache_dir().map_err(CommandError::from)?;
    crate::build_cache::status_of(&dir, crate::tool_config::compiler_cache_enabled())
        .map_err(CommandError::from)
}

/// The compiler cache switch, size and counters.
#[tauri::command(async)]
pub async fn cmd_compiler_cache_status() -> Result<crate::build_cache::CompilerCacheStatus, IpcError>
{
    off_thread(compiler_cache_status).await
}

/// Turns the compiler cache on or off for agent terminals.
#[tauri::command(async)]
pub async fn cmd_compiler_cache_set_enabled(
    enabled: bool,
) -> Result<crate::build_cache::CompilerCacheStatus, IpcError> {
    off_thread(move || {
        crate::tool_config::set_compiler_cache_enabled(enabled).map_err(CommandError::from)?;
        compiler_cache_status()
    })
    .await
}

/// Deletes the cached dependencies. A person's click in the app only.
#[tauri::command(async)]
pub async fn cmd_compiler_cache_clear() -> Result<crate::build_cache::CompilerCacheStatus, IpcError>
{
    off_thread(|| {
        let dir = crate::build_cache::default_build_cache_dir().map_err(CommandError::from)?;
        crate::build_cache::clear(&dir).map_err(CommandError::from)?;
        compiler_cache_status()
    })
    .await
}

/// Whether finished tasks may be checked automatically, and the stored answer.
#[tauri::command(async)]
pub async fn cmd_auto_verify_status(
) -> Result<crate::workbench::auto_verify::AutoVerifyView, IpcError> {
    off_thread(|| Ok(crate::workbench::auto_verify::view()?)).await
}

/// Records the person's answer. A desktop command for the app's window: no MCP
/// tool or workbench method reaches it.
#[tauri::command(async)]
pub async fn cmd_auto_verify_save(
    enabled: bool,
) -> Result<crate::workbench::auto_verify::AutoVerifyView, IpcError> {
    off_thread(move || {
        crate::tool_config::set_auto_verify(enabled)?;
        Ok(crate::workbench::auto_verify::view()?)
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
    repository: String,
    workbench: State<'_, crate::workbench::WorkbenchState>,
) -> Result<crate::workbench::verify_status::PostedVerifyStatus, IpcError> {
    let workbench = workbench.inner().clone();
    off_thread(move || {
        post_verify_status_as_shown(
            &workbench,
            &repo_path,
            &task_id,
            comment,
            dry_run,
            &repository,
        )
    })
    .await
}

/// [`cmd_verify_status_post`] without the app's state: posts only when
/// `repository`, the one named to the person, is still the one written to.
pub(super) fn post_verify_status_as_shown(
    workbench: &crate::workbench::WorkbenchState,
    repo_path: &str,
    task_id: &str,
    comment: bool,
    dry_run: bool,
    repository: &str,
) -> Result<crate::workbench::verify_status::PostedVerifyStatus, CommandError> {
    crate::github::shown_github_remote(repo_path, repository)?;
    crate::workbench::verify_status::post_via_app(workbench, repo_path, task_id, comment, dry_run)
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

/// What is known about the AI review of one agent run, and whether finished runs
/// of its repository are reviewed on their own. Starts nothing.
#[tauri::command(async)]
pub async fn cmd_attempt_ai_review(
    run_id: String,
    workbench: State<'_, crate::workbench::WorkbenchState>,
) -> Result<crate::workbench::attempt_ai_review::AttemptAiReview, IpcError> {
    let workbench = workbench.inner().clone();
    off_thread(move || crate::workbench::attempt_ai_review::view(&workbench, &run_id)).await
}

/// Reviews what an ended agent run committed with AI. `confirmed_model` is the
/// cloud model the person agreed to; another one is refused.
#[tauri::command(async)]
pub async fn cmd_attempt_ai_review_start(
    run_id: String,
    confirmed_model: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
    workbench: State<'_, crate::workbench::WorkbenchState>,
) -> Result<crate::workbench::attempt_ai_review::AttemptAiReview, IpcError> {
    let workbench = workbench.inner().clone();
    off_thread(move || {
        crate::workbench::attempt_ai_review::start(
            &workbench,
            &run_id,
            confirmed_model,
            base_url,
            model,
        )
    })
    .await
}

/// Turns the AI review of finished agent runs on or off for the repository
/// `repo_path` belongs to. On binds it to the model in use now, which for a
/// cloud model must be the one the person agreed to.
#[tauri::command(async)]
pub async fn cmd_attempt_ai_review_settings_save(
    repo_path: String,
    enabled: bool,
    confirmed_model: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
    workbench: State<'_, crate::workbench::WorkbenchState>,
) -> Result<(), IpcError> {
    let workbench = workbench.inner().clone();
    off_thread(move || {
        crate::workbench::attempt_ai_review::set_automatic(
            &workbench,
            &repo_path,
            enabled,
            confirmed_model,
            base_url,
            model,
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
    base: Option<Vec<String>>,
) -> Result<crate::tool_config::FeaturesView, IpcError> {
    off_thread(move || {
        crate::tool_config::set_features_from(disabled, base.as_deref())
            .map_err(CommandError::from)?;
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
///
/// Each window speaks for itself: a report replaces only that window's last.
#[tauri::command(async)]
pub async fn cmd_session_alerts_visible(
    app: AppHandle,
    window: tauri::WebviewWindow,
    session_ids: Vec<String>,
    background_ids: Option<Vec<String>>,
) -> Result<(), IpcError> {
    crate::desktop::report_window_sessions(
        &app,
        window.label(),
        session_ids,
        background_ids.unwrap_or_default(),
    );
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

/// Looks for the ordinary programs Waylode works with, and how to install each.
#[tauri::command(async)]
pub async fn cmd_runtime_deps_preflight(
) -> Result<crate::tool_install::runtime_catalog::RuntimeDepsPreflightReport, IpcError> {
    off_thread(|| Ok(crate::tool_install::runtime_catalog::preflight())).await
}

/// Installs one of them, once the person has said Yes to the exact command in a
/// dialog the system draws. The page chooses which program, and nothing else.
#[tauri::command(async)]
pub async fn cmd_runtime_dep_install_run(
    dep: crate::tool_install::runtime_catalog::RuntimeDepId,
) -> Result<crate::tool_install::runtime_catalog::RuntimeDepInstallOutcome, IpcError> {
    off_thread(move || {
        Ok(crate::tool_install::runtime_catalog::run_install(
            dep,
            &crate::desktop::confirm::native,
        ))
    })
    .await
}

/// Cancel an in-flight [`cmd_runtime_dep_install_run`]. Best-effort.
#[tauri::command]
pub fn cmd_runtime_dep_install_cancel() {
    crate::tool_install::runtime_catalog::request_cancel();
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool_config::SharedCheckoutGuardMode;

    fn with_temp_tool_config(f: impl FnOnce(&std::path::Path)) {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &path)
            .invalidating(crate::tool_config::invalidate_cache);
        f(&path);
    }

    #[test]
    fn turn_checkpoint_settings_commands_round_trip_and_preserve_default_skip_serializing() {
        with_temp_tool_config(|path| {
            let initial = tauri::async_runtime::block_on(cmd_turn_checkpoint_settings())
                .expect("initial read");
            assert!(!initial.enabled && !initial.mavi);
            assert!(initial.supported);
            assert_eq!(initial.direct, !cfg!(target_os = "macos"));

            let enabled = tauri::async_runtime::block_on(cmd_turn_checkpoint_settings_save(true))
                .expect("save enabled=true");
            assert!(enabled.enabled);
            assert!(!enabled.mavi, "Mavi threads are a choice of their own");

            let reread = tauri::async_runtime::block_on(cmd_turn_checkpoint_settings())
                .expect("reread enabled=true");
            assert!(reread.enabled);

            let disk_enabled: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).expect("read tools.json"))
                    .expect("parse tools.json");
            assert_eq!(disk_enabled["turn_checkpoints"]["enabled"], true);

            let mavi = tauri::async_runtime::block_on(cmd_turn_checkpoint_mavi_save(true))
                .expect("save mavi=true");
            assert!(mavi.enabled && mavi.mavi);
            let mavi = tauri::async_runtime::block_on(cmd_turn_checkpoint_mavi_save(false))
                .expect("save mavi=false");
            assert!(mavi.enabled && !mavi.mavi);

            let disabled = tauri::async_runtime::block_on(cmd_turn_checkpoint_settings_save(false))
                .expect("save enabled=false");
            assert!(!disabled.enabled);

            // `ToolConfig.turn_checkpoints` keeps `skip_serializing_if = is_default`.
            let disk_disabled: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).expect("read tools.json"))
                    .expect("parse tools.json");
            assert!(disk_disabled.get("turn_checkpoints").is_none());
        });
    }

    #[test]
    fn claim_guard_settings_commands_round_trip_and_always_return_explicit_defaults() {
        with_temp_tool_config(|path| {
            let initial =
                tauri::async_runtime::block_on(cmd_claim_guard_settings()).expect("initial read");
            assert_eq!(initial.shared_checkout_guard, SharedCheckoutGuardMode::Ask);
            assert_eq!(
                initial.cross_worktree_claim_guard,
                SharedCheckoutGuardMode::Ask
            );
            let serialized = serde_json::to_value(initial).expect("serialize view");
            assert_eq!(serialized["shared_checkout_guard"], "ask");
            assert_eq!(serialized["cross_worktree_claim_guard"], "ask");

            let saved = tauri::async_runtime::block_on(cmd_claim_guard_settings_save(
                ClaimGuardSettingsView {
                    shared_checkout_guard: SharedCheckoutGuardMode::Enforce,
                    cross_worktree_claim_guard: SharedCheckoutGuardMode::Off,
                },
                None,
            ))
            .expect("save claim guards");
            assert_eq!(
                saved.shared_checkout_guard,
                SharedCheckoutGuardMode::Enforce
            );
            assert_eq!(
                saved.cross_worktree_claim_guard,
                SharedCheckoutGuardMode::Off
            );

            let reread =
                tauri::async_runtime::block_on(cmd_claim_guard_settings()).expect("reread");
            assert_eq!(reread, saved);

            let reset = tauri::async_runtime::block_on(cmd_claim_guard_settings_save(
                ClaimGuardSettingsView {
                    shared_checkout_guard: SharedCheckoutGuardMode::Ask,
                    cross_worktree_claim_guard: SharedCheckoutGuardMode::Ask,
                },
                None,
            ))
            .expect("reset to default ask");
            assert_eq!(reset.shared_checkout_guard, SharedCheckoutGuardMode::Ask);
            assert_eq!(
                reset.cross_worktree_claim_guard,
                SharedCheckoutGuardMode::Ask
            );

            // `ToolConfig` still omits default `ask` fields on disk.
            let disk_reset: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).expect("read tools.json"))
                    .expect("parse tools.json");
            assert!(disk_reset.get("shared_checkout_guard").is_none());
            assert!(disk_reset.get("cross_worktree_claim_guard").is_none());
        });
    }
}
