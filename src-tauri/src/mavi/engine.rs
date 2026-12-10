//! The session-owning Mavi engine.
//!
//! Owns every Mavi [`Session`], its agent process group, its 24 MiB replay
//! ring, worktree fingerprints, and [`wire::Pending`] approval maps. Runs
//! inside `waylode-mavid` on Unix and in-process inside `MaviState` on
//! non-Unix platforms (and in unit tests).

use super::{
    check_mode_for, claude_args, command_for, earlier_turns, owner_key_for, reconnect_args,
    refuse_unattended_remote, relative_to, resolve, session, ssh, ssh_command, wire, worktree,
    worktree_root, MaviAttachmentInput, MaviBackend, MaviFileDiff, MaviReplay, StartRequest,
    MAX_KEPT, MAX_LIVE,
};
use crate::ipc_error::CommandError;
use session::{MaviSummary, MaviTarget, Session};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Owns live and recently ended Mavi [`Session`] instances.
#[derive(Clone)]
pub struct MaviEngine {
    pub(crate) sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
    counter: Arc<AtomicU64>,
    /// Worktrees and conversations a start in progress has claimed, so two
    /// quick starts (a double click) cannot both pass the checks.
    pub(crate) starting: Arc<Mutex<HashSet<String>>>,
    /// True when this engine runs inside the persistent `waylode-mavid` daemon.
    hosted: bool,
}

impl Default for MaviEngine {
    fn default() -> Self {
        Self::new_in_process()
    }
}

/// Releases a start's claims however the start ends.
struct Claim {
    set: Arc<Mutex<HashSet<String>>>,
    keys: Vec<String>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut set = self.set.lock().unwrap_or_else(|p| p.into_inner());
        for key in &self.keys {
            set.remove(key);
        }
    }
}

impl MaviEngine {
    /// An engine whose sessions live inside the Waylode desktop process.
    pub fn new_in_process() -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            counter: Arc::new(AtomicU64::new(0)),
            starting: Arc::new(Mutex::new(HashSet::new())),
            hosted: false,
        }
    }

    /// An engine whose sessions live inside the persistent `waylode-mavid` daemon.
    pub fn new_hosted() -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            counter: Arc::new(AtomicU64::new(0)),
            starting: Arc::new(Mutex::new(HashSet::new())),
            hosted: true,
        }
    }

    pub(crate) fn get(&self, id: &str) -> Result<Arc<Session>, CommandError> {
        self.sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .cloned()
            .ok_or_else(|| CommandError::plain("That Mavi thread is not running in this window."))
    }

    pub(crate) fn all(&self) -> Vec<Arc<Session>> {
        self.sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect()
    }

    /// Number of non-ended Mavi sessions currently owned by this engine.
    pub fn live_count(&self) -> usize {
        self.all().into_iter().filter(|s| s.is_live()).count()
    }

    /// Starts a Mavi thread's agent (`Claude`, `Codex`, or `Acp`, local or SSH).
    pub fn start(
        &self,
        request: StartRequest,
        emit: session::Emit,
    ) -> Result<MaviSummary, CommandError> {
        if request.backend != MaviBackend::Claude && request.host.is_some() {
            return Err(CommandError::plain(
                "Codex and ACP Mavi threads currently run only in a local worktree.",
            ));
        }
        if request.host.is_some() {
            refuse_unattended_remote(&request.mode)?;
        }
        let claude_command_args = if request.backend == MaviBackend::Claude {
            Some(claude_args(&request)?)
        } else {
            None
        };
        let (target, claude_command) = match (&request.repo_path, &request.host) {
            (Some(repo), None) => {
                let root = worktree_root(repo)?;
                crate::repository_trust::require(&root)?;
                let root_text = crate::engine::process::plain_path_text(&root.to_string_lossy());
                let cmd = if let Some(args) = &claude_command_args {
                    let (program, path) = resolve("claude")?;
                    let mut command = command_for(&program, path);
                    command.args(args).current_dir(&root_text);
                    if let Some(owner) = owner_key_for(&request) {
                        command.env(crate::terminal::orchestrate::ORCHESTRATE_CALLER_ENV, owner);
                    }
                    Some(command)
                } else {
                    None
                };
                (MaviTarget::Local { root: root_text }, cmd)
            }
            (None, Some(host)) => {
                let args = claude_command_args.as_ref().ok_or_else(|| {
                    CommandError::plain("SSH is supported only for Claude Mavi threads.")
                })?;
                let dir = request.dir.as_deref().unwrap_or("~").trim().to_owned();
                if !ssh::valid_host(host) {
                    return Err(CommandError::plain(
                        "That is not a host name ssh accepts here.",
                    ));
                }
                if !ssh::valid_remote_dir(&dir) {
                    return Err(CommandError::plain(
                        "Give the remote directory as an absolute or ~/ path.",
                    ));
                }
                let (program, path) = resolve("ssh")?;
                let mut command = ssh_command(&program, path);
                command.args(ssh::ssh_args(
                    host,
                    &ssh::remote_command(&dir, "claude", args),
                ));
                (
                    MaviTarget::Ssh {
                        host: host.clone(),
                        dir,
                    },
                    Some(command),
                )
            }
            _ => {
                return Err(CommandError::plain(
                    "Choose this computer or an ssh host, not both.",
                ))
            }
        };
        let resume_id = request
            .resume
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let mut keys = Vec::new();
        if let MaviTarget::Local { root } = &target {
            keys.push(format!("root:{root}"));
        }
        if let Some(id) = &resume_id {
            keys.push(format!("conv:{id}"));
        }
        // The checks and the claim happen under one lock, and the claim is held
        // until the session is registered, so two quick starts cannot both pass.
        let _claim = {
            let sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
            let mut starting = self.starting.lock().unwrap_or_else(|p| p.into_inner());
            if keys.iter().any(|key| starting.contains(key)) {
                return Err(CommandError::plain(
                    "A thread is already starting for this worktree or conversation.",
                ));
            }
            if let MaviTarget::Local { root } = &target {
                let busy = sessions.values().any(|s| {
                    s.is_live()
                        && matches!(&s.target, MaviTarget::Local { root: other } if other == root)
                });
                if busy {
                    return Err(CommandError::plain(
                        "A Mavi thread is already working in this worktree. Stop it, or start this one in another worktree.",
                    ));
                }
            }
            if let Some(resume) = &resume_id {
                let open_here = sessions.values().any(|s| {
                    let summary = s.summary();
                    summary.phase != session::MaviPhase::Ended
                        && (summary
                            .conversation_id
                            .as_deref()
                            .is_some_and(|id| id.eq_ignore_ascii_case(resume))
                            || s.resumed.as_deref() == Some(resume.as_str()))
                });
                if open_here {
                    return Err(CommandError::plain(
                        "This conversation is already open in another Mavi thread.",
                    ));
                }
            }
            if sessions.values().filter(|s| s.is_live()).count() + starting.len() >= MAX_LIVE {
                return Err(CommandError::plain(format!(
                    "{MAX_LIVE} Mavi threads are already running. Stop one first."
                )));
            }
            for key in &keys {
                starting.insert(key.clone());
            }
            Claim {
                set: Arc::clone(&self.starting),
                keys,
            }
        };
        let id = format!(
            "mavi-{}-{}",
            session::now_ms(),
            self.counter.fetch_add(1, Ordering::Relaxed)
        );
        let mode = request.mode.trim().to_owned();
        let model = request.model.clone().filter(|m| !m.trim().is_empty());
        if let Some(m) = model.as_deref() {
            crate::workbench::terminal_command::validate_model_id("model", m)?;
        }

        let session = match request.backend {
            MaviBackend::Claude => {
                let args = claude_command_args.expect("claude args built");
                let command = claude_command.expect("claude command built");
                let mut history = earlier_turns(&request, &target)?;
                history.resumed = resume_id;
                let reconnect = match &target {
                    MaviTarget::Local { .. } => None,
                    MaviTarget::Ssh { host, dir } => {
                        let host = host.clone();
                        let dir = dir.clone();
                        let base_request = request.clone();
                        let _ = args;
                        let factory: session::ReconnectFactory =
                            Arc::new(move |observed_conv_id, current_mode| {
                                let args =
                                    reconnect_args(&base_request, observed_conv_id, current_mode)?;
                                let (program, path) = resolve("ssh")?;
                                let mut command = ssh_command(&program, path);
                                command.args(ssh::ssh_args(
                                    &host,
                                    &ssh::remote_command(&dir, "claude", &args),
                                ));
                                Ok(command)
                            });
                        Some(session::ReconnectPolicy {
                            delays: ssh::SSH_RECONNECT_DELAYS.to_vec(),
                            factory,
                        })
                    }
                };
                Session::spawn_with_reconnect(
                    id.clone(),
                    target,
                    mode,
                    model,
                    command,
                    emit,
                    history,
                    reconnect,
                )?
            }
            MaviBackend::Codex => {
                let (approval_policy, sandbox_mode) =
                    super::codex::codex_policy_for_mode(&mode, request.acknowledged)?;
                let (program, _) = resolve("codex")?;
                let MaviTarget::Local { root } = &target else {
                    return Err(CommandError::plain("Codex requires a local worktree."));
                };
                let mut cfg =
                    crate::remote::codex_app_server::CodexLaunchConfig::default_for_repo(root);
                cfg.program = PathBuf::from(program);
                cfg.approval_policy = approval_policy;
                cfg.sandbox_mode = sandbox_mode;
                Session::spawn_codex(id.clone(), target, mode, model, cfg, emit, resume_id)?
            }
            MaviBackend::Acp => {
                let launcher_id = request
                    .launcher_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CommandError::plain("Select an ACP custom launcher profile first.")
                    })?;
                let profile =
                    crate::tool_config::custom_launcher(launcher_id).ok_or_else(|| {
                        CommandError::plain(format!("Unknown custom launcher '{launcher_id}'."))
                    })?;
                if profile.mode != crate::tool_config::CustomLauncherMode::Acp {
                    return Err(CommandError::plain(format!(
                        "Custom launcher '{launcher_id}' is configured for Terminal mode, not ACP."
                    )));
                }
                let MaviTarget::Local { root } = &target else {
                    return Err(CommandError::plain("ACP requires a local worktree."));
                };
                let cwd = root.clone();
                let mut cfg = crate::acp::AcpLaunchConfig::new(profile.binary, &cwd);
                cfg.args = profile.args;
                cfg.env = profile.env;
                Session::spawn_acp(id.clone(), target, mode, model, cfg, cwd, emit)?
            }
        };
        if self.hosted {
            session.mark_hosted();
        }
        let summary = session.summary();
        let mut sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        sessions.insert(id, session);
        if sessions.len() > MAX_KEPT {
            let mut ended: Vec<(u64, String)> = sessions
                .values()
                .filter(|s| !s.is_live())
                .map(|s| (s.started_at_ms, s.id.clone()))
                .collect();
            ended.sort();
            for (_, old) in ended.into_iter().take(sessions.len() - MAX_KEPT) {
                sessions.remove(&old);
            }
        }
        Ok(summary)
    }

    /// Sends one user turn with optional attachments.
    pub fn send_with_attachments(
        &self,
        id: &str,
        text: &str,
        attachments: &[MaviAttachmentInput],
    ) -> Result<u64, CommandError> {
        Ok(self.get(id)?.send_with_attachments(text, attachments)?)
    }

    /// Answers one open permission request with `allow` or `deny`.
    pub fn answer(
        &self,
        id: &str,
        request_id: &str,
        decision: &str,
        message: Option<&str>,
    ) -> Result<(), CommandError> {
        let decision = wire::Decision::parse(decision)
            .ok_or_else(|| CommandError::plain("Answer allow or deny."))?;
        if message.is_some_and(|m| m.len() > wire::MAX_TEXT_BYTES) {
            return Err(CommandError::plain("The note is too long."));
        }
        Ok(self.get(id)?.answer(request_id, decision, message)?)
    }

    /// Interrupts the running turn.
    pub fn interrupt(&self, id: &str) -> Result<(), CommandError> {
        Ok(self.get(id)?.interrupt()?)
    }

    /// Changes a running thread's permission mode live over the control stream.
    pub fn set_mode(
        &self,
        id: &str,
        mode: &str,
        acknowledged: bool,
    ) -> Result<MaviSummary, CommandError> {
        let trimmed = mode.trim().to_owned();
        let session = self.get(id)?;
        check_mode_for(&session.target, &trimmed)?;
        let wire_mode = crate::workbench::terminal_command::claude_control_permission_mode(
            &trimmed,
            acknowledged,
        )?;
        Ok(session.set_mode(trimmed, wire_mode)?)
    }

    /// Ends one thread's agent.
    pub fn stop(&self, id: &str) -> Result<(), CommandError> {
        self.get(id)?.stop();
        Ok(())
    }

    /// Stops every live agent, waiting up to [`session::STOP_GRACE`] before
    /// force-killing any remaining process groups.
    pub fn stop_all(&self) {
        let live: Vec<Arc<Session>> = self.all().into_iter().filter(|s| !s.has_exited()).collect();
        for session in &live {
            session.stop();
        }
        let deadline = std::time::Instant::now() + session::STOP_GRACE;
        while std::time::Instant::now() < deadline && live.iter().any(|s| !s.has_exited()) {
            std::thread::sleep(Duration::from_millis(50));
        }
        for session in &live {
            session.kill_now();
        }
    }

    /// Every thread this engine knows, newest first.
    pub fn list(&self) -> Vec<MaviSummary> {
        let mut all: Vec<MaviSummary> = self.all().iter().map(|s| s.summary()).collect();
        all.sort_by_key(|s| std::cmp::Reverse(s.started_at_ms));
        all
    }

    /// Kept timeline lines after `after`, plus current summary.
    pub fn events(&self, id: &str, after: u64) -> Result<MaviReplay, CommandError> {
        let session = self.get(id)?;
        let (entries, next_seq) = session.replay(after);
        Ok(MaviReplay {
            entries,
            next_seq,
            summary: session.summary(),
        })
    }

    /// One file's patch against `HEAD` in a thread's worktree, local or remote.
    pub fn file_diff(&self, id: &str, path: &str) -> Result<MaviFileDiff, CommandError> {
        let session = self.get(id)?;
        match &session.target {
            MaviTarget::Local { root } => {
                let root = PathBuf::from(root);
                let path = relative_to(&root, path);
                let (patch, truncated) = worktree::file_diff(&root, &path)?;
                Ok(MaviFileDiff { patch, truncated })
            }
            MaviTarget::Ssh { host, dir } => {
                if !ssh::valid_remote_path(path) {
                    return Err(CommandError::plain(
                        "That path is not inside the remote repository.",
                    ));
                }
                let (ok, bytes, truncated) = ssh::run_remote(
                    host,
                    &ssh::remote_diff_command(dir, path),
                    Duration::from_secs(30),
                    worktree::MAX_DIFF_BYTES,
                )?;
                if !ok && bytes.is_empty() {
                    return Err(CommandError::plain(
                        "Couldn't read that file's diff from the host.",
                    ));
                }
                let patch = dc_redact::redact_secrets(&String::from_utf8_lossy(&bytes));
                Ok(MaviFileDiff { patch, truncated })
            }
        }
    }
}
