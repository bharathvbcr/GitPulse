//! Mavi: a chat-first surface for coding agents.
//!
//! Every other agent Waylode hosts is a terminal. Mavi runs Claude Code in
//! its structured mode (`--input-format stream-json --output-format
//! stream-json --permission-prompt-tool stdio`) and hands the page typed
//! lines, so the page can render a timeline, inline permission requests and
//! the files each turn changed, instead of a screen of text.
//!
//! The agent runs on this computer, in a repository Waylode trusts, or on
//! another machine through the system `ssh` ([`ssh`]). The process lives in
//! this app: quitting Waylode ends it, and reopening a thread resumes the
//! conversation by its id (`--resume`), which the agent keeps in its own
//! transcript.
//!
//! **Authority.** The permission mode is expanded only by the shared policy
//! table (`workbench::terminal_command::apply_permission_mode`), so `bypass`
//! needs the same acknowledgement as anywhere else and the default is `ask`.
//! A permission answer carries only a request id and allow or deny; the input
//! the agent proposed is echoed back by this host from the request it
//! received ([`wire::Pending`]). There is no "allow for the session": the
//! suggestion Claude Code sends with a request can raise the whole session's
//! mode, and that choice belongs to the thread's mode, made in the open.
//!
//! **One live local thread per worktree.** Two agents in one checkout would
//! make every "what this turn changed" answer a mix of both. A second thread
//! for the same worktree is refused until the first ends; use a worktree.

pub(crate) mod alerts;
pub mod codex;
pub mod engine;
pub mod history;
#[cfg(unix)]
pub mod host;
pub mod session;
pub mod ssh;
#[cfg(feature = "gui")]
pub mod summary;
pub(crate) mod wire;
pub(crate) mod worktree;

pub use wire::{MaviAttachmentInfo, MaviAttachmentInput};

#[cfg(feature = "gui")]
use crate::commands::off_thread;
use crate::ipc_error::CommandError;
#[cfg(feature = "gui")]
use crate::ipc_error::IpcError;
use serde::{Deserialize, Serialize};
pub use session::MaviBackend;
use session::{MaviSummary, MaviTarget};
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(feature = "gui")]
use tauri::State;

/// The most threads alive at once.
const MAX_LIVE: usize = 12;
/// The most sessions (live or ended) the host remembers.
const MAX_KEPT: usize = 48;

/// The arguments that put Claude Code in Mavi's structured mode.
///
/// `--allow-dangerously-skip-permissions` only enables switching into
/// `bypassPermissions` at runtime via `control_request` `set_permission_mode`;
/// the session still starts in whatever `--permission-mode` `apply_permission_mode`
/// prepends (default `manual`), and Mavi never forwards `updatedPermissions`.
/// The flag that lets a running Claude Code be switched into bypass.
const ALLOW_BYPASS_SWITCH: &str = "--allow-dangerously-skip-permissions";

const CLAUDE_STRUCTURED: [&str; 10] = [
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--include-partial-messages",
    "--allow-dangerously-skip-permissions",
    "--permission-prompt-tool",
    "stdio",
];

#[derive(Clone)]
pub struct MaviState {
    backend: MaviStateBackend,
}

#[derive(Clone)]
enum MaviStateBackend {
    #[cfg(unix)]
    Host(host::client::HostClient),
    InProcess(engine::MaviEngine),
}

impl Default for MaviState {
    fn default() -> Self {
        Self::in_process()
    }
}

impl MaviState {
    /// An in-process Mavi engine (used on non-Unix platforms and in unit tests).
    pub fn in_process() -> Self {
        Self {
            backend: MaviStateBackend::InProcess(engine::MaviEngine::new_in_process()),
        }
    }

    /// Creates the desktop app's `MaviState`: backed by `waylode-mavid` on
    /// Unix and by the in-process `MaviEngine` on non-Unix platforms.
    #[cfg(feature = "gui")]
    pub fn for_app(app: tauri::AppHandle) -> Self {
        #[cfg(unix)]
        {
            let emit = tauri_emit(app);
            let client = match host::client::HostConfig::for_app() {
                Ok(config) => host::client::HostClient::new(config, Some(emit)),
                Err(reason) => host::client::HostClient::unavailable(reason),
            };
            Self {
                backend: MaviStateBackend::Host(client),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = app;
            Self::in_process()
        }
    }

    #[cfg(unix)]
    pub fn from_host_client(client: host::client::HostClient) -> Self {
        Self {
            backend: MaviStateBackend::Host(client),
        }
    }

    pub fn start(
        &self,
        request: StartRequest,
        emit: Option<session::Emit>,
    ) -> Result<MaviSummary, CommandError> {
        match &self.backend {
            #[cfg(unix)]
            MaviStateBackend::Host(client) => {
                if let Some(emit) = emit {
                    client.set_emit(emit);
                }
                client.start(request).map_err(CommandError::plain)
            }
            MaviStateBackend::InProcess(engine) => {
                let emit = emit.unwrap_or_else(|| std::sync::Arc::new(|_, _| {}));
                engine.start(request, emit)
            }
        }
    }

    pub fn send_with_attachments(
        &self,
        id: &str,
        text: &str,
        attachments: Vec<MaviAttachmentInput>,
    ) -> Result<u64, CommandError> {
        match &self.backend {
            #[cfg(unix)]
            MaviStateBackend::Host(client) => client
                .send_with_attachments(id.to_owned(), text.to_owned(), attachments)
                .map_err(CommandError::plain),
            MaviStateBackend::InProcess(engine) => {
                engine.send_with_attachments(id, text, &attachments)
            }
        }
    }

    pub fn answer(
        &self,
        id: &str,
        request_id: &str,
        decision: &str,
        message: Option<&str>,
    ) -> Result<(), CommandError> {
        match &self.backend {
            #[cfg(unix)]
            MaviStateBackend::Host(client) => client
                .answer(
                    id.to_owned(),
                    request_id.to_owned(),
                    decision.to_owned(),
                    message.map(str::to_owned),
                )
                .map_err(CommandError::plain),
            MaviStateBackend::InProcess(engine) => engine.answer(id, request_id, decision, message),
        }
    }

    pub fn interrupt(&self, id: &str) -> Result<(), CommandError> {
        match &self.backend {
            #[cfg(unix)]
            MaviStateBackend::Host(client) => {
                client.interrupt(id.to_owned()).map_err(CommandError::plain)
            }
            MaviStateBackend::InProcess(engine) => engine.interrupt(id),
        }
    }

    pub fn set_mode(
        &self,
        id: &str,
        mode: &str,
        acknowledged: bool,
    ) -> Result<MaviSummary, CommandError> {
        match &self.backend {
            #[cfg(unix)]
            MaviStateBackend::Host(client) => client
                .set_mode(id.to_owned(), mode.to_owned(), acknowledged)
                .map_err(CommandError::plain),
            MaviStateBackend::InProcess(engine) => engine.set_mode(id, mode, acknowledged),
        }
    }

    pub fn stop(&self, id: &str) -> Result<(), CommandError> {
        match &self.backend {
            #[cfg(unix)]
            MaviStateBackend::Host(client) => {
                client.stop(id.to_owned()).map_err(CommandError::plain)
            }
            MaviStateBackend::InProcess(engine) => engine.stop(id),
        }
    }

    pub fn list(&self) -> Result<Vec<MaviSummary>, CommandError> {
        match &self.backend {
            #[cfg(unix)]
            MaviStateBackend::Host(client) => client.list().map_err(CommandError::plain),
            MaviStateBackend::InProcess(engine) => Ok(engine.list()),
        }
    }

    pub fn events(&self, id: &str, after: u64) -> Result<MaviReplay, CommandError> {
        match &self.backend {
            #[cfg(unix)]
            MaviStateBackend::Host(client) => client
                .events(id.to_owned(), after)
                .map_err(CommandError::plain),
            MaviStateBackend::InProcess(engine) => engine.events(id, after),
        }
    }

    pub fn file_diff(&self, id: &str, path: &str) -> Result<MaviFileDiff, CommandError> {
        match &self.backend {
            #[cfg(unix)]
            MaviStateBackend::Host(client) => client
                .file_diff(id.to_owned(), path.to_owned())
                .map_err(CommandError::plain),
            MaviStateBackend::InProcess(engine) => engine.file_diff(id, path),
        }
    }
}

/// Called from `RunEvent::Exit`. On Unix, detaches from `waylode-mavid` so
/// live Mavi sessions keep running across app restarts; on non-Unix
/// platforms, stops every in-process agent cleanly.
pub fn on_app_exit(state: &MaviState) {
    match &state.backend {
        #[cfg(unix)]
        MaviStateBackend::Host(client) => client.detach(),
        MaviStateBackend::InProcess(engine) => engine.stop_all(),
    }
}

/// Stops every agent managed by `state`.
pub fn stop_all(state: &MaviState) {
    match &state.backend {
        #[cfg(unix)]
        MaviStateBackend::Host(client) => {
            let _ = client.stop_all();
        }
        MaviStateBackend::InProcess(engine) => engine.stop_all(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct StartRequest {
    /// Local: the repository or worktree to run in.
    #[serde(default)]
    repo_path: Option<String>,
    /// Remote: an ssh destination and a directory on it.
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    dir: Option<String>,
    mode: String,
    #[serde(default)]
    acknowledged: bool,
    #[serde(default)]
    model: Option<String>,
    /// A conversation to continue.
    #[serde(default)]
    resume: Option<String>,
    /// The page's thread key (a UUID, stable across resumes). On a local start
    /// it becomes the agent's orchestrate owner key.
    #[serde(default)]
    thread_key: Option<String>,
    /// Backend runtime (`claude` default, `codex`, or `acp`).
    #[serde(default)]
    backend: MaviBackend,
    /// Custom BYO ACP launcher profile id in `tools.json` when `backend == Acp`.
    #[serde(default)]
    launcher_id: Option<String>,
}

/// The owner key a local agent orchestrates as, from the page's thread key:
/// `None` for a missing or non-UUID key, so only a stable thread identity is
/// ever handed to the agent's `gitpulse-mcp`.
fn owner_key_for(request: &StartRequest) -> Option<String> {
    request
        .thread_key
        .as_deref()
        .and_then(crate::terminal::orchestrate::mavi_owner_key)
}

/// The only permission modes a thread running over ssh may use. Waylode's
/// command gate does not run on an ssh host, so the modes that let the agent
/// act without a person approving each step (`auto_review`, `preapproved`,
/// `bypass`) are refused there (spec 004 D5, [T-06]). An allow list, so a mode
/// added to the policy table later is refused remotely until it is listed
/// here. The page offers the same list (`MAVI_SSH_MODES` in
/// `src/lib/mavi/client.ts`).
pub(crate) const SSH_MODES: [&str; 3] = ["inspect", "ask", "edit"];

/// Why a remote thread refuses a mode, in the words the spec names.
pub(crate) const SSH_UNGATED_REFUSAL: &str =
    "Waylode's command gate does not run on this host, so a remote thread runs only as Plan only, Ask first or Edit files.";

/// Refuses every mode but [`SSH_MODES`] for a thread that runs over ssh,
/// whatever the acknowledgement says: consent to bypass on this Mac is not
/// consent to an unwatched agent on another machine.
fn refuse_unattended_remote(mode: &str) -> Result<(), String> {
    if SSH_MODES.contains(&mode.trim()) {
        return Ok(());
    }
    Err(SSH_UNGATED_REFUSAL.into())
}

/// [`refuse_unattended_remote`] for a running thread: a local thread may use
/// any mode the policy table accepts, a remote one only [`SSH_MODES`].
fn check_mode_for(target: &MaviTarget, mode: &str) -> Result<(), String> {
    match target {
        MaviTarget::Local { .. } => Ok(()),
        MaviTarget::Ssh { .. } => refuse_unattended_remote(mode),
    }
}

/// The agent's arguments for re-establishing a dropped ssh thread. The mode is
/// the one the thread is in now, not the one it started in: a live
/// `set_mode` may have tightened it (edit to inspect, say), and a transport
/// drop is not the person choosing the looser start mode again. The remote
/// refusal runs again here, so a reconnect can never carry a mode an ssh
/// thread may not use.
fn reconnect_args(
    base: &StartRequest,
    observed_conv_id: Option<&str>,
    current_mode: &str,
) -> Result<Vec<String>, String> {
    let mut req = base.clone();
    if let Some(id) = observed_conv_id {
        req.resume = Some(id.to_owned());
    }
    req.mode = current_mode.to_owned();
    refuse_unattended_remote(&req.mode)?;
    claude_args(&req)
}

fn claude_args(request: &StartRequest) -> Result<Vec<String>, String> {
    let mode = request.mode.trim();
    if mode.is_empty() {
        return Err("Unsupported provider permission mode.".into());
    }
    // An unanswered question is not consent, and a terminal agent waiting on
    // the person must be named to them: said to the agent up front.
    let mut args: Vec<String> = vec![
        "--append-system-prompt".to_owned(),
        wire::AGENT_GUIDANCE.to_owned(),
    ];
    // A remote agent never gets the switch that lets a live control request
    // move it into bypass: the mode refusal is Waylode's, this is the agent's
    // own second wall (spec 004 [T-06]).
    let remote = request.host.is_some();
    args.extend(
        CLAUDE_STRUCTURED
            .iter()
            .filter(|flag| !(remote && **flag == ALLOW_BYPASS_SWITCH))
            .map(|s| (*s).to_owned()),
    );
    if let Some(id) = request
        .resume
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // The resume flags have one owner; Mavi asks it rather than spelling them.
        args.extend(crate::workbench::terminal_command::resume(
            "claude",
            id,
            Path::new(""),
        )?);
    }
    if let Some(model) = request
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        crate::workbench::terminal_command::validate_model_id("model", model)?;
        args.push("--model".into());
        args.push(model.to_owned());
    }
    let expanded = crate::workbench::terminal_command::apply_permission_mode(
        Some("claude"),
        Some(mode),
        request.acknowledged,
        Some(args),
    )?;
    Ok(expanded.unwrap_or_default())
}

/// `program` resolved on the PATH a GUI launch can see, as an absolute path.
fn resolve(program: &str) -> Result<(String, Option<std::ffi::OsString>), String> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let path = crate::engine::process::extended_child_path(
        std::env::var_os("PATH").as_deref(),
        home.as_deref(),
    );
    let resolved = crate::engine::process::resolve_spawn_program_with(
        program,
        path.as_deref().or(std::env::var_os("PATH").as_deref()),
        home.as_deref(),
    );
    if !Path::new(&resolved).is_absolute() || !Path::new(&resolved).is_file() {
        return Err(match program {
            "claude" => "Claude Code is not installed, or not on the PATH Waylode sees.".into(),
            other => format!("{other} is not installed."),
        });
    }
    Ok((resolved, path))
}

fn command_for(program: &str, path: Option<std::ffi::OsString>) -> Command {
    let mut command = Command::new(program);
    if let Some(path) = path {
        command.env("PATH", path);
    }
    // A GitPulse started from inside an agent session must not make the
    // child believe it is nested in that session.
    for name in crate::agent_env::CLAUDE_CODE_ENV {
        command.env_remove(name);
    }
    // Nor may a Waylode started from one of its own terminals hand the agent
    // that terminal's id without its token (or the reverse), or an owner key
    // of its own: the agent's identity is the one `start` sets, or none.
    for name in [
        crate::terminal::TERMINAL_SESSION_ENV,
        crate::terminal::LEGACY_TERMINAL_SESSION_ENV,
        crate::terminal::orchestrate::SESSION_TOKEN_ENV,
        crate::terminal::orchestrate::LEGACY_SESSION_TOKEN_ENV,
        crate::alerts::bridge::SESSION_ENV,
        crate::alerts::bridge::LEGACY_SESSION_ENV,
        crate::terminal::orchestrate::ORCHESTRATE_CALLER_ENV,
        crate::terminal::orchestrate::LEGACY_ORCHESTRATE_CALLER_ENV,
    ] {
        command.env_remove(name);
    }
    command
}

/// The command that runs a remote agent: [`command_for`], then the
/// environment cleared to what ssh needs ([`ssh::confine_env`]), last, so no
/// variable set or kept before it reaches the host through `SendEnv`.
fn ssh_command(program: &str, path: Option<std::ffi::OsString>) -> Command {
    let mut command = command_for(program, path);
    ssh::confine_env(&mut command);
    command
}

fn worktree_root(repo_path: &str) -> Result<PathBuf, String> {
    let dir =
        std::fs::canonicalize(repo_path).map_err(|_| "That folder does not exist.".to_string())?;
    // The nearest ancestor holding `.git` (a directory, or a linked worktree's
    // `.git` file) is what `git rev-parse --show-toplevel` answers. Found
    // without running git, because nothing runs in a repository before its
    // trust is checked, and that check needs the root this finds.
    let root = dir
        .ancestors()
        .find(|candidate| candidate.join(".git").exists())
        .ok_or_else(|| "That folder is not in a Git repository.".to_string())?;
    Ok(root.to_path_buf())
}

/// A resumed conversation's earlier turns, from Claude Code's transcript.
///
/// Refuses a local resume whose transcript was saved for another directory:
/// Claude Code resumes a conversation only from where it was saved, so the
/// agent would start without it and the thread would quietly be a new one.
fn earlier_turns(
    request: &StartRequest,
    target: &MaviTarget,
) -> Result<history::History, CommandError> {
    let Some(id) = request
        .resume
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(history::History::default());
    };
    let id = id.to_ascii_lowercase();
    match target {
        MaviTarget::Local { root } => {
            let root = Path::new(root);
            let found = history::check(root, &id);
            match found.state {
                history::MaviTranscriptState::Found => Ok(history::load(root, &id)
                    .unwrap_or_else(|reason| history::unavailable(&reason))),
                history::MaviTranscriptState::Elsewhere => Err(CommandError::plain(
                    found.reason.unwrap_or_else(|| "This conversation belongs to another directory.".into()),
                )),
                _ => Ok(history::unavailable(
                    found.reason.as_deref().unwrap_or("The transcript could not be found."),
                )),
            }
        }
        MaviTarget::Ssh { host, dir } => match history::load_remote(host, dir, &id) {
            Ok(history::RemoteLoad::Loaded(history)) => Ok(history),
            Ok(history::RemoteLoad::Elsewhere) => Err(CommandError::plain(
                "Claude Code saved this conversation for another directory on the host; it can only continue there.",
            )),
            Err(reason) => Ok(history::unavailable(&reason)),
        },
    }
}

#[cfg(feature = "gui")]
fn tauri_emit(app: tauri::AppHandle) -> session::Emit {
    use tauri::Emitter;
    std::sync::Arc::new(move |name, payload| {
        let _ = app.emit(name, payload);
    })
}

/// Starts a Mavi thread's agent.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mavi_start(
    app: tauri::AppHandle,
    state: tauri::State<'_, MaviState>,
    request: StartRequest,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    let emit = tauri_emit(app);
    off_thread(move || state.start(request, Some(emit))).await
}

/// Sends one user turn; returns the sequence number of its timeline line.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mavi_send(
    state: tauri::State<'_, MaviState>,
    id: String,
    text: String,
    attachments: Option<Vec<MaviAttachmentInput>>,
) -> Result<u64, IpcError> {
    let state = state.inner().clone();
    let attachments = attachments.unwrap_or_default();
    off_thread(move || state.send_with_attachments(&id, &text, attachments)).await
}

/// Opens the native multi-file picker and inspects the selected files/folders.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mavi_pick_files(
    default_dir: Option<String>,
) -> Result<Vec<MaviAttachmentInfo>, IpcError> {
    let mut dialog = rfd::AsyncFileDialog::new().set_title("Attach files");
    if let Some(dir) = default_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !dir.chars().any(char::is_control) {
            let path = Path::new(dir);
            if path.is_dir() {
                dialog = dialog.set_directory(path);
            }
        }
    }
    let Some(handles) = dialog.pick_files().await else {
        return Ok(Vec::new());
    };
    let paths: Vec<String> = handles
        .into_iter()
        .map(|h| h.path().to_string_lossy().into_owned())
        .collect();
    off_thread(move || Ok(wire::inspect_attachment_paths(paths)?)).await
}

/// Inspects local paths and returns attachment metadata (with bounded base64
/// preview data URLs for valid images <= 5 MiB).
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mavi_inspect_attachments(
    paths: Vec<String>,
) -> Result<Vec<MaviAttachmentInfo>, IpcError> {
    off_thread(move || Ok(wire::inspect_attachment_paths(paths)?)).await
}

/// Answers one permission request with `allow` or `deny`.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mavi_answer(
    state: tauri::State<'_, MaviState>,
    id: String,
    request_id: String,
    decision: String,
    message: Option<String>,
) -> Result<(), IpcError> {
    let state = state.inner().clone();
    off_thread(move || state.answer(&id, &request_id, &decision, message.as_deref())).await
}

/// Interrupts the running turn.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mavi_interrupt(
    state: tauri::State<'_, MaviState>,
    id: String,
) -> Result<(), IpcError> {
    let state = state.inner().clone();
    off_thread(move || state.interrupt(&id)).await
}

/// Changes a running thread's permission mode live over the control stream.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mavi_set_mode(
    state: tauri::State<'_, MaviState>,
    id: String,
    mode: String,
    acknowledged: Option<bool>,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    off_thread(move || state.set_mode(&id, &mode, acknowledged.unwrap_or(false))).await
}

/// Ends a thread's agent.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mavi_stop(state: tauri::State<'_, MaviState>, id: String) -> Result<(), IpcError> {
    let state = state.inner().clone();
    off_thread(move || state.stop(&id)).await
}

/// Every thread this window's host knows, live or ended.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mavi_list(
    state: tauri::State<'_, MaviState>,
) -> Result<Vec<MaviSummary>, IpcError> {
    let state = state.inner().clone();
    off_thread(move || state.list()).await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaviReplay {
    pub entries: Vec<session::MaviEntry>,
    pub next_seq: u64,
    pub summary: MaviSummary,
}

/// The kept timeline lines after `after`, for a page that mounts or reloads
/// while a thread runs.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mavi_events(
    state: tauri::State<'_, MaviState>,
    id: String,
    after: u64,
) -> Result<MaviReplay, IpcError> {
    let state = state.inner().clone();
    off_thread(move || state.events(&id, after)).await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaviFileDiff {
    pub patch: String,
    pub truncated: bool,
}

/// One file's patch against `HEAD` in a thread's worktree, local or remote.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mavi_file_diff(
    state: tauri::State<'_, MaviState>,
    id: String,
    path: String,
) -> Result<MaviFileDiff, IpcError> {
    let state = state.inner().clone();
    off_thread(move || state.file_diff(&id, &path)).await
}

/// A path the page holds (absolute, from a tool call, or relative, from the
/// turn's fingerprint) as a path relative to the worktree root.
fn relative_to(root: &Path, path: &str) -> String {
    worktree::relative_text(&root.to_string_lossy(), path).unwrap_or_else(|| path.to_owned())
}

/// Whether a conversation can be resumed in `repo_path`: its transcript is
/// saved for that checkout, for another directory, or not at all. Asked before
/// a terminal tab is ended to move its conversation here.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mavi_conversation_check(
    repo_path: String,
    conversation_id: String,
) -> Result<history::MaviConversationCheck, IpcError> {
    off_thread(move || {
        if !ssh::is_uuid(conversation_id.trim()) {
            return Err(CommandError::plain("A conversation id is a UUID."));
        }
        let root = worktree_root(&repo_path)?;
        Ok(history::check(
            &root,
            &conversation_id.trim().to_ascii_lowercase(),
        ))
    })
    .await
}

/// The concrete hosts in `~/.ssh/config`.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mavi_ssh_hosts() -> Result<Vec<String>, IpcError> {
    off_thread(move || Ok(ssh::list_hosts())).await
}

/// Whether Mavi can run in `dir` on `host`, as a typed answer.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mavi_ssh_probe(host: String, dir: String) -> Result<ssh::MaviProbe, IpcError> {
    off_thread(move || Ok(ssh::probe(&host, &dir))).await
}

/// Summarizes a Mavi thread's session work with a small model.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_mavi_summarize(
    state: State<'_, MaviState>,
    workbench: State<'_, crate::workbench::WorkbenchState>,
    request: summary::SummarizeRequest,
) -> Result<summary::MaviWorkSummary, IpcError> {
    let state = state.inner().clone();
    let workbench = workbench.inner().clone();
    off_thread(move || summary::summarize(&state, &workbench, request)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(mode: &str, acknowledged: bool) -> StartRequest {
        StartRequest {
            repo_path: None,
            host: None,
            dir: None,
            mode: mode.into(),
            acknowledged,
            model: None,
            resume: None,
            thread_key: None,
            backend: MaviBackend::Claude,
            launcher_id: None,
        }
    }

    #[test]
    fn only_a_uuid_thread_key_names_an_owner() {
        let key = "0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b";
        let mut req = request("ask", false);
        assert_eq!(owner_key_for(&req), None);
        req.thread_key = Some("t1795634163229abc".into());
        assert_eq!(owner_key_for(&req), None);
        req.thread_key = Some(key.into());
        assert_eq!(owner_key_for(&req), Some(format!("ext-mavi-{key}")));
        let parsed: StartRequest = serde_json::from_value(
            serde_json::json!({ "repoPath": "/r", "mode": "ask", "threadKey": key }),
        )
        .expect("threadKey is accepted");
        assert_eq!(parsed.thread_key.as_deref(), Some(key));
    }

    #[test]
    fn the_agent_never_inherits_a_terminal_callers_credentials() {
        // A GitPulse started from one of its own terminals carries that
        // terminal's id and token; the Mavi agent must see neither half, nor a
        // stale owner key from the environment GitPulse was started in.
        let command = command_for("claude", None);
        let removed: Vec<_> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        for name in [
            crate::terminal::TERMINAL_SESSION_ENV,
            crate::terminal::LEGACY_TERMINAL_SESSION_ENV,
            crate::terminal::orchestrate::SESSION_TOKEN_ENV,
            crate::terminal::orchestrate::LEGACY_SESSION_TOKEN_ENV,
            crate::alerts::bridge::SESSION_ENV,
            crate::alerts::bridge::LEGACY_SESSION_ENV,
            crate::terminal::orchestrate::ORCHESTRATE_CALLER_ENV,
            crate::terminal::orchestrate::LEGACY_ORCHESTRATE_CALLER_ENV,
        ] {
            assert!(
                removed.iter().any(|r| r == name),
                "{name} is inherited: {removed:?}"
            );
        }
    }

    #[test]
    fn the_agent_is_told_an_unanswered_question_is_not_consent() {
        let args = claude_args(&request("ask", false)).unwrap();
        let at = args
            .iter()
            .position(|a| a == "--append-system-prompt")
            .expect("the agent guidance is appended to the system prompt");
        assert_eq!(args[at + 1], wire::AGENT_GUIDANCE);
    }

    #[test]
    fn the_mode_comes_from_the_shared_policy_table() {
        let args = claude_args(&request("ask", false)).unwrap();
        assert_eq!(&args[..2], ["--permission-mode", "manual"]);
        assert!(args
            .iter()
            .any(|a| a == "--allow-dangerously-skip-permissions"));
        assert!(args.ends_with(&["--permission-prompt-tool".to_string(), "stdio".to_string()]));
        assert!(
            claude_args(&request("bypass", false)).is_err(),
            "bypass needs acknowledgement"
        );
        assert!(
            claude_args(&request("ask", true)).is_err(),
            "only bypass takes one"
        );
        assert!(claude_args(&request("yolo", false)).is_err());
        assert!(claude_args(&request("", false)).is_err());
        assert!(claude_args(&request("   ", false)).is_err());
        let trimmed = claude_args(&request(" ask ", false)).unwrap();
        assert_eq!(&trimmed[..2], ["--permission-mode", "manual"]);
    }

    #[test]
    fn a_reconnect_runs_in_the_threads_current_mode_not_its_start_mode() {
        let mut start = request("edit", false);
        start.host = Some("devbox".into());
        start.dir = Some("/srv/app".into());
        let start_args = claude_args(&start).unwrap();
        let mut tightened = start.clone();
        tightened.mode = "inspect".into();
        let inspect_args = claude_args(&tightened).unwrap();
        assert_ne!(
            start_args, inspect_args,
            "the two modes must differ on the command line for this test to mean anything"
        );
        // The person moved the thread from edit to inspect; the ssh link then
        // dropped. The relaunched agent runs in inspect, not edit.
        assert_eq!(
            reconnect_args(&start, None, "inspect").unwrap(),
            inspect_args
        );
        // The observed conversation is resumed in the current mode.
        let conv = "0d235a3d-03cf-44a9-ad04-effb59321456";
        let resumed = reconnect_args(&start, Some(conv), "inspect").unwrap();
        assert!(resumed.iter().any(|a| a == conv), "{resumed:?}");
        let flag = |args: &[String]| {
            let at = args.iter().position(|a| a == "--permission-mode").unwrap();
            args[at + 1].clone()
        };
        assert_eq!(flag(&resumed), flag(&inspect_args));
        // A mode an ssh thread may not use is refused on reconnect too.
        for mode in ["bypass", "auto_review", "preapproved"] {
            assert_eq!(
                reconnect_args(&start, None, mode).unwrap_err(),
                SSH_UNGATED_REFUSAL,
                "{mode}"
            );
        }
    }

    #[test]
    fn a_remote_agent_command_carries_only_the_kept_environment() {
        let command = ssh_command("ssh", Some("/usr/bin:/bin".into()));
        let envs: Vec<_> = command.get_envs().collect();
        // Cleared last: no removal from command_for survives as an entry, and
        // every value left is one ssh needs.
        for (name, value) in &envs {
            assert!(
                value.is_some(),
                "{name:?} is a leftover removal, so the clear did not run last"
            );
            let name = name.to_string_lossy();
            assert!(
                ssh::kept_env_names().any(|kept| kept == name),
                "{name} reaches the ssh child"
            );
        }
        assert!(envs
            .iter()
            .any(|(name, value)| *name == "PATH"
                && value.map(|v| v == "/usr/bin:/bin") == Some(true)));
    }

    #[test]
    fn mavi_ssh_refuses_unattended_modes() {
        let emit: session::Emit = std::sync::Arc::new(|_, _| {});
        let engine = engine::MaviEngine::new_in_process();
        for mode in [
            "auto_review",
            "preapproved",
            "bypass",
            " bypass ",
            "yolo",
            "",
        ] {
            for acknowledged in [false, true] {
                let mut req = request(mode, acknowledged);
                req.host = Some("devbox".into());
                req.dir = Some("~/repo".into());
                let err = engine.start(req, emit.clone()).expect_err(mode);
                assert_eq!(
                    err.message(),
                    SSH_UNGATED_REFUSAL,
                    "{mode:?} ack={acknowledged}"
                );
            }
        }
        // Refused before anything was claimed or spawned.
        assert!(engine.sessions.lock().unwrap().is_empty());
        assert!(engine.starting.lock().unwrap().is_empty());
        // A running remote thread cannot switch into one either; a local one can.
        let ssh = MaviTarget::Ssh {
            host: "devbox".into(),
            dir: "~/repo".into(),
        };
        let local = MaviTarget::Local { root: "/r".into() };
        for mode in ["auto_review", "preapproved", "bypass"] {
            assert_eq!(
                check_mode_for(&ssh, mode),
                Err(SSH_UNGATED_REFUSAL.to_owned())
            );
            assert_eq!(check_mode_for(&local, mode), Ok(()));
        }
        // Every mode the shared policy table knows is either one of the three
        // remote modes or refused remotely: a new mode is refused until listed.
        for mode in crate::workbench::terminal_command::PERMISSION_MODES {
            let remote = check_mode_for(&ssh, mode).is_ok();
            assert_eq!(remote, ["inspect", "ask", "edit"].contains(&mode), "{mode}");
        }
        // This Mac keeps every mode, bypass still behind its acknowledgement.
        assert!(claude_args(&request("bypass", true)).is_ok());
        assert!(claude_args(&request("preapproved", false)).is_ok());
        // A remote agent is not given the switch into bypass; a local one is.
        let mut remote = request("ask", false);
        remote.host = Some("devbox".into());
        let remote_args = claude_args(&remote).unwrap();
        assert!(!remote_args.iter().any(|a| a == ALLOW_BYPASS_SWITCH));
        assert!(remote_args.iter().any(|a| a == "--permission-prompt-tool"));
        assert!(claude_args(&request("ask", false))
            .unwrap()
            .iter()
            .any(|a| a == ALLOW_BYPASS_SWITCH));
    }

    #[test]
    fn resume_ids_and_models_are_validated() {
        let mut r = request("edit", false);
        r.resume = Some("0D235A3D-03CF-44A9-AD04-EFFB59321456".into());
        let args = claude_args(&r).unwrap();
        let at = args.iter().position(|a| a == "--resume").unwrap();
        assert_eq!(args[at + 1], "0d235a3d-03cf-44a9-ad04-effb59321456");
        r.resume = Some("--dangerously-skip-permissions".into());
        assert!(claude_args(&r).is_err());
        let mut m = request("edit", false);
        m.model = Some("--settings".into());
        assert!(claude_args(&m).is_err());
    }

    #[test]
    fn paths_are_made_relative_to_the_root() {
        let root = Path::new("/r/app");
        assert_eq!(relative_to(root, "/r/app/src/a.rs"), "src/a.rs");
        assert_eq!(relative_to(root, "src/a.rs"), "src/a.rs");
        assert_eq!(relative_to(root, "/elsewhere/x"), "/elsewhere/x");
    }

    #[test]
    fn attachment_types_use_camel_case_and_reject_unknown_fields() {
        let parsed: MaviAttachmentInput = serde_json::from_value(serde_json::json!({
            "path": "/repo/shot.png",
            "name": "shot.png",
            "kind": "image",
            "mimeType": "image/png",
            "sizeBytes": 42
        }))
        .expect("camelCase attachment input parses");
        assert_eq!(parsed.mime_type.as_deref(), Some("image/png"));
        assert_eq!(parsed.size_bytes, Some(42));
        assert_eq!(parsed.data_base64, None);

        let unknown = serde_json::from_value::<MaviAttachmentInput>(serde_json::json!({
            "name": "a.txt",
            "kind": "file",
            "unexpected": true
        }));
        assert!(unknown.is_err(), "deny_unknown_fields rejects extra keys");

        let info = MaviAttachmentInfo {
            path: Some("/repo/a.txt".into()),
            name: "a.txt".into(),
            kind: "file".into(),
            mime_type: Some("text/plain".into()),
            size_bytes: Some(12),
            preview_data_url: None,
            warning: None,
        };
        let serialized = serde_json::to_value(&info).unwrap();
        assert_eq!(serialized["mimeType"], "text/plain");
        assert_eq!(serialized["sizeBytes"], 12);
        assert!(serialized.get("previewDataUrl").is_none());
        assert!(serialized.get("warning").is_none());
    }

    #[test]
    fn inspect_attachments_round_trips_real_files_and_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hello.md");
        let sub = dir.path().join("nested");
        std::fs::write(&file, "# hi\n").unwrap();
        std::fs::create_dir(&sub).unwrap();

        let infos = wire::inspect_attachment_paths(vec![
            file.to_string_lossy().into_owned(),
            sub.to_string_lossy().into_owned(),
        ])
        .unwrap();
        assert_eq!(infos.len(), 2);
        assert_eq!(infos[0].kind, "file");
        assert_eq!(infos[0].name, "hello.md");
        assert_eq!(infos[0].mime_type.as_deref(), Some("text/markdown"));
        assert_eq!(infos[0].size_bytes, Some(5));
        assert_eq!(infos[1].kind, "directory");
        assert_eq!(infos[1].name, "nested");
    }
}
