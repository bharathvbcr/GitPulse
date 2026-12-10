//! Cross-platform local IPC mailbox lifecycle for the running desktop app.
//!
//! On macOS, [`super::launch`] claims the profile before Tauri starts (for
//! LaunchServices single-instance ownership) and uses [`attach_early_sinks`]
//! and [`attach_app_sinks`] to wire the mailbox handlers. On Linux and Windows,
//! `tauri_plugin_single_instance` owns single-instance enforcement and this
//! module opens and attaches the authenticated local IPC mailbox during startup
//! (UID-authenticated Unix domain sockets on Linux; user-ACL named pipes on
//! Windows).

#[cfg(not(target_os = "macos"))]
use std::sync::OnceLock;
#[cfg(not(target_os = "macos"))]
use std::time::Duration;

use super::instance::Primary;

/// The mailbox guard held on Linux and Windows for the life of the process.
#[cfg(not(target_os = "macos"))]
static MAILBOX: OnceLock<Primary> = OnceLock::new();

/// Attaches the process-wide sinks that do not need a Tauri `AppHandle` yet
/// (hook command gate, collision scan, insights read, pre-op git snapshot
/// recorder, and turn checkpoint recorder).
pub fn attach_early_sinks(primary: &Primary) {
    // Agent hooks' command verdicts, answered here instead of by a
    // `manvi serve` each hook would start.
    primary.attach_gate(std::sync::Arc::new(|cwd, command| {
        crate::hooks::serve_gate(cwd, command)
    }));
    // The collision scan every Edit/Write hook would otherwise run itself,
    // remembered for a few seconds (`insights::collision_memo`).
    primary.attach_collision(std::sync::Arc::new(|repo, path| {
        crate::hooks::serve_collision(repo, path)
    }));
    // The git facets of `waylode_insights`, which every agent session's MCP
    // process would otherwise scan for itself.
    primary.attach_insights(std::sync::Arc::new(|repo| {
        crate::hooks::serve_insights(repo)
    }));
    // App-side git operation log snapshots (`refs/gitpulse/ops/*`) requested
    // over the mailbox by the decide-only command-gate hook.
    primary.attach_op_recorder(std::sync::Arc::new(|request, received| {
        crate::engine::GitWriter::serve_op_record(request, received)
    }));
    // Turn checkpoints (`refs/gitpulse/turns/*`) requested by decide-only
    // hooks or MCP boundary calls when the user enabled them.
    primary.attach_turn_checkpointer(std::sync::Arc::new(|request| {
        crate::engine::turn_checkpoint::serve_turn_checkpoint(request)
    }));
}

/// Attaches the sinks that require a live Tauri `AppHandle`.
pub fn attach_app_sinks(primary: &Primary, app: &tauri::AppHandle) {
    let orchestrate_app = app.clone();
    primary.attach_terminal_orchestrate(std::sync::Arc::new(move |call| {
        use tauri::Manager as _;
        let terminals = orchestrate_app.state::<crate::terminal::TerminalSessions>();
        let ui = crate::terminal::orchestrate::AppOrchestrateUiSink::new(orchestrate_app.clone());
        crate::terminal::orchestrate::execute(&terminals, &ui, call)
    }));
    let forwarded = app.clone();
    primary.attach(move |request| super::answer_forwarded(&forwarded, request));
    let deliver_app = app.clone();
    primary.attach_agent_deliver(std::sync::Arc::new(move |request| {
        super::serve_agent_deliver(&deliver_app, request)
    }));
    primary.attach_awake_status(std::sync::Arc::new(super::awake::mailbox_status_json));
    primary.attach_awake_session(std::sync::Arc::new(|request| match request {
        super::instance::Request::AwakeSession {
            action,
            duration_secs,
            auto_agents,
            screen_awake,
            ..
        } => super::awake::mailbox_session_action(
            action,
            *duration_secs,
            *auto_agents,
            *screen_awake,
        ),
        _ => Err("not an awake session request".into()),
    }));
}

/// Opens the authenticated local IPC mailbox on Linux and Windows and attaches
/// all hook/MCP sinks. Non-fatal if another instance holds the profile or the
/// profile directory cannot be resolved.
#[cfg(not(target_os = "macos"))]
pub fn start_and_attach(app: &tauri::AppHandle) {
    let Some(dir) = crate::tool_config::default_config_dir() else {
        log::warn!(
            target: "desktop",
            "local IPC mailbox did not start: profile directory cannot be resolved"
        );
        return;
    };
    match super::instance::claim(&dir, Duration::from_secs(2)) {
        super::instance::Claim::Primary(primary) => {
            if let Some(error) = primary.mailbox_error() {
                log::warn!(
                    target: "desktop",
                    "local IPC mailbox claimed profile, but endpoint failed to open: {error}"
                );
            }
            attach_early_sinks(&primary);
            attach_app_sinks(&primary, app);
            let _ = MAILBOX.set(primary);
        }
        super::instance::Claim::Secondary(owner) => {
            log::warn!(
                target: "desktop",
                "local IPC mailbox already owned by Waylode {}",
                owner.owner_pid()
            );
        }
        super::instance::Claim::Blocked { pid, reason } => {
            log::warn!(
                target: "desktop",
                "local IPC mailbox blocked by pid {pid:?}: {reason}"
            );
        }
        super::instance::Claim::Unavailable(reason) => {
            log::warn!(
                target: "desktop",
                "local IPC mailbox unavailable: {reason}"
            );
        }
    }
}

/// Stops answering local IPC requests on Linux and Windows during app exit.
#[cfg(not(target_os = "macos"))]
pub fn shutdown() {
    if let Some(primary) = MAILBOX.get() {
        primary.shutdown();
    }
}
