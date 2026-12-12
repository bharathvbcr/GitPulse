//! Pure terminal contract types, process inspection, and host wire protocol
//! shared between `waylode-radar-core` and `src-tauri` without pulling
//! `portable-pty` or `vt100` into the standalone CLI crate.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

#[path = "../../../../src-tauri/src/terminal/foreground.rs"]
pub mod foreground;

#[path = "../../../../src-tauri/src/terminal/lifecycle.rs"]
pub mod lifecycle;

pub use lifecycle::KillOrigin;

pub const DEFAULT_PTY_SESSIONS: usize = 32;
pub const MAX_PTY_SESSIONS: usize = 128;
pub const TERMINAL_SESSION_ENV: &str = "WAYLODE_TERMINAL_SESSION";
pub const LEGACY_TERMINAL_SESSION_ENV: &str = "GITPULSE_TERMINAL_SESSION";
pub const AGENT_LAUNCHERS: [&str; 5] = ["claude", "manvi", "codex", "grok", "agy"];
pub const AGENT_HOME_ENV: &str = "WAYLODE_AGENT_HOME";

pub mod session_ledger {
    pub const SESSION_LEDGER_FILE: &str = "terminal-sessions.v1.jsonl";
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSpawned {
    pub id: String,
    pub shell: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<crate::isolation::policy::EffectiveIsolation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalLossPayload {
    pub id: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalExitPayload {
    pub id: String,
    pub exit_code: Option<i32>,
    pub signal: String,
    pub error: Option<String>,
    pub reaped: bool,
    pub ended_by_gitpulse: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSessionMeta {
    pub agent: String,
    pub conversation_id: String,
    pub artifact_dir: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TerminalContext {
    pub process: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    pub busy: Option<bool>,
    pub jobs: Option<bool>,
    pub cwd: Option<String>,
    pub repo_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalListing {
    pub id: String,
    pub shell: String,
    pub cwd: String,
    pub repo: String,
    pub launcher: Option<String>,
    pub run_id: Option<String>,
    pub detached: bool,
    #[serde(default)]
    pub ending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub quiet_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub protected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<crate::isolation::policy::EffectiveIsolation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Place {
    Repo {
        repo_path: String,
        start_dir: Option<String>,
    },
    Task {
        cwd: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpawnRequest {
    pub session_id: String,
    pub place: Place,
    pub rows: u16,
    pub cols: u16,
    pub program: Option<String>,
    pub args: Option<Vec<String>>,
    pub env: Option<HashMap<String, String>>,
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_launcher: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_hash_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<crate::isolation::policy::IsolationSpawnSpec>,
}

pub fn checkout_root(
    path: &str,
) -> Result<(std::path::PathBuf, std::path::PathBuf, Option<String>), String> {
    let dir = Path::new(path)
        .canonicalize()
        .map_err(|e| format!("Cannot access path '{path}': {e}"))?;
    if !dir.is_dir() {
        return Err(format!("Not a directory: {}", dir.display()));
    }
    let root = crate::engine::git_cli::find_git_root(&dir)
        .ok_or_else(|| format!("Not inside a Git checkout: {}", dir.display()))?;
    let relative = dir
        .strip_prefix(&root)
        .map_err(|_| format!("{} is outside its checkout", dir.display()))?
        .to_str()
        .ok_or("The directory path is not valid Unicode")?
        .to_owned();
    Ok((dir, root, (!relative.is_empty()).then_some(relative)))
}

pub fn launcher_kind(program: &str) -> Option<&'static str> {
    let stem = Path::new(program).file_stem()?.to_str()?;
    AGENT_LAUNCHERS.into_iter().find(|kind| *kind == stem)
}

pub fn agent_launcher(program: &str) -> Option<&'static str> {
    let kind = launcher_kind(program)?;
    crate::alerts::bridge::AGENTS
        .iter()
        .find(|(name, _)| *name == kind)
        .map(|(_, label)| *label)
}

fn agent_home_for_launch(
    program: Option<&str>,
    caller_env: &HashMap<String, String>,
    configured: Option<&std::ffi::OsStr>,
) -> Result<Option<String>, String> {
    let Some(configured) = configured.filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let sets_home = |key: &String| {
        if cfg!(windows) {
            key.eq_ignore_ascii_case("HOME")
        } else {
            key == "HOME"
        }
    };
    if program.and_then(launcher_kind).is_none() || caller_env.keys().any(sets_home) {
        return Ok(None);
    }
    let path = Path::new(configured);
    if !path.is_absolute() || !path.is_dir() {
        return Err(format!(
            "{AGENT_HOME_ENV} must name an existing directory by absolute path; it is {}",
            path.display()
        ));
    }
    configured
        .to_str()
        .map(|home| Some(home.to_owned()))
        .ok_or_else(|| format!("{AGENT_HOME_ENV} is not valid UTF-8: {}", path.display()))
}

pub fn configured_agent_home(program: &str) -> Result<Option<String>, String> {
    agent_home_for_launch(
        Some(program),
        &HashMap::new(),
        std::env::var_os(AGENT_HOME_ENV).as_deref(),
    )
}

/// Optional desktop hook registered by `src-tauri` to retire an idle terminal
/// host socket when settings change.
static RETIRE_IDLE_SOCKET_HOOK: OnceLock<fn(&Path) -> bool> = OnceLock::new();

pub fn register_retire_idle_socket_hook(hook: fn(&Path) -> bool) {
    let _ = RETIRE_IDLE_SOCKET_HOOK.set(hook);
}

pub mod host;

pub mod orchestrate {
    use serde::{Deserialize, Serialize};
    use serde_json::Value;
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::OnceLock;

    pub const SESSION_TOKEN_ENV: &str = "WAYLODE_SESSION_TOKEN";
    pub const LEGACY_SESSION_TOKEN_ENV: &str = "GITPULSE_SESSION_TOKEN";
    pub const ORCHESTRATE_CALLER_ENV: &str = "WAYLODE_ORCHESTRATE_CALLER";
    pub const LEGACY_ORCHESTRATE_CALLER_ENV: &str = "GITPULSE_ORCHESTRATE_CALLER";

    pub const MAX_WAIT_TIMEOUT_MS: u64 = 60_000;
    pub const MAX_CHILD_NAME_BYTES: usize = 64;
    pub const MAX_CHILD_LABELS: usize = 16;
    pub const MAX_CHILD_LABEL_KEY_BYTES: usize = 64;
    pub const MAX_CHILD_LABEL_VAL_BYTES: usize = 128;
    pub const MAX_FANIN_CHILDREN: usize = 16;
    pub const MAX_QUIESCE_MS: u64 = 30_000;
    pub const MAX_READ_LINES: usize = 1_000;
    pub const MAX_READ_BYTES: usize = 64 * 1024;
    pub const MAX_SEND_BYTES: usize = 16 * 1024;
    pub const MAX_PROMPT_BYTES: usize = 8 * 1024;
    pub const MAX_PATTERN_BYTES: usize = 512;
    pub const MAX_CHILD_TITLE_BYTES: usize = 120;
    pub const MAX_CHILDREN_PER_PARENT: usize = 8;
    pub const MAX_EXTERNAL_ORCHESTRATED_CHILDREN: usize = 16;
    pub const MAX_ORCHESTRATE_DEPTH: usize = 2;
    pub const MAX_TOTAL_ORCHESTRATED_CHILDREN: usize = 24;

    const PARSER_SCROLLBACK_ROWS: usize = MAX_READ_LINES * 2;
    const CREDENTIAL_REFUSAL: &str = "invalid or expired terminal session credentials";
    const MAX_EXTERNAL_CALLER_SUFFIX_LEN: usize = 48;

    pub const CHILD_PERMISSION_MODES: [&str; 5] =
        ["inspect", "ask", "edit", "auto_review", "preapproved"];
    pub const ALLOWED_CHILD_LAUNCHERS: [&str; 6] =
        ["shell", "claude", "agy", "codex", "manvi", "grok"];

    const MAVI_OWNER_PREFIX: &str = "ext-mavi-";

    fn is_canonical_uuid(s: &str) -> bool {
        s.len() == 36
            && s.bytes().enumerate().all(|(i, b)| match i {
                8 | 13 | 18 | 23 => b == b'-',
                _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
            })
    }

    pub fn canonical_readable_repo(repo_path: &str) -> Result<std::path::PathBuf, String> {
        crate::repository_trust::require_git_safe(Path::new(repo_path))
            .map_err(|e| e.into_message())?;
        let validated = crate::engine::git_cli::validate_repo_git_safe(repo_path)
            .map_err(|e| e.into_message())?;
        Ok(std::fs::canonicalize(&validated).unwrap_or(validated))
    }

    pub fn is_valid_external_caller_id(id: &str) -> bool {
        let suffix = if let Some(s) = id.strip_prefix("mcp-") {
            s
        } else if let Some(s) = id.strip_prefix("ext-") {
            s
        } else {
            return false;
        };
        !suffix.is_empty()
            && suffix.len() <= MAX_EXTERNAL_CALLER_SUFFIX_LEN
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }

    fn is_session_id(s: &str) -> bool {
        s.strip_prefix("term-")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
    }

    pub fn is_valid_child_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= MAX_CHILD_NAME_BYTES
            && name != "all"
            && !is_session_id(name)
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    }

    fn validate_labels(labels: &BTreeMap<String, String>) -> Result<(), String> {
        if labels.len() > MAX_CHILD_LABELS {
            return Err(format!(
                "orchestrate labels exceed limit ({MAX_CHILD_LABELS})"
            ));
        }
        for (k, v) in labels {
            let kt = k.trim();
            if kt.is_empty()
                || kt.len() > MAX_CHILD_LABEL_KEY_BYTES
                || k.chars().any(char::is_control)
            {
                return Err(
                    "orchestrate label key is empty, too long, or has control chars".into(),
                );
            }
            if v.len() > MAX_CHILD_LABEL_VAL_BYTES || v.chars().any(char::is_control) {
                return Err("orchestrate label value is too long or has control chars".into());
            }
        }
        Ok(())
    }

    fn validate_pool_id(pool_id: &str) -> Result<(), String> {
        if pool_id.is_empty()
            || pool_id.len() > MAX_CHILD_NAME_BYTES
            || !pool_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err("orchestrate pool_id must be 1..=64 chars of [A-Za-z0-9_-]".into());
        }
        Ok(())
    }

    fn validate_pool_token(pool_token: &str) -> Result<(), String> {
        if pool_token.len() < 16
            || pool_token.len() > 128
            || pool_token.chars().any(char::is_control)
        {
            return Err("orchestrate pool_token is invalid".into());
        }
        Ok(())
    }

    fn validate_worktree_branch(branch: &str) -> Result<(), String> {
        let trimmed = branch.trim();
        if trimmed.is_empty()
            || trimmed.len() > 120
            || trimmed.contains("..")
            || trimmed.contains('\\')
            || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
            || trimmed.starts_with('-')
        {
            return Err("orchestrate worktree_branch is invalid".into());
        }
        Ok(())
    }

    fn send_key_bytes(key: &str) -> Result<&'static [u8], String> {
        match key.trim().to_ascii_lowercase().as_str() {
            "ctrl+c" | "ctrl-c" => Ok(b"\x03"),
            "ctrl+d" | "ctrl-d" => Ok(b"\x04"),
            "enter" | "return" => Ok(b"\r"),
            "escape" | "esc" => Ok(b"\x1b"),
            "tab" => Ok(b"\t"),
            "shift+tab" | "shift-tab" | "backtab" => Ok(b"\x1b[Z"),
            "up" => Ok(b"\x1b[A"),
            "down" => Ok(b"\x1b[B"),
            "right" => Ok(b"\x1b[C"),
            "left" => Ok(b"\x1b[D"),
            other => Err(format!(
                "unsupported key {other:?}; expected one of ctrl+c, ctrl+d, enter, escape, tab, shift+tab, up, down, left, right"
            )),
        }
    }

    pub fn mavi_owner_key(thread_key: &str) -> Option<String> {
        let lower = thread_key.trim().to_ascii_lowercase();
        is_canonical_uuid(&lower).then(|| format!("{MAVI_OWNER_PREFIX}{lower}"))
    }

    pub fn mavi_thread_of_owner(owner_key: &str) -> Option<&str> {
        owner_key
            .strip_prefix(MAVI_OWNER_PREFIX)
            .filter(|rest| is_canonical_uuid(rest))
    }

    pub fn standalone_caller_id(fallback: impl FnOnce() -> String) -> Result<String, String> {
        let raw =
            crate::env_compat::var_compat(ORCHESTRATE_CALLER_ENV, LEGACY_ORCHESTRATE_CALLER_ENV);
        standalone_caller_id_from(raw.as_deref(), fallback)
    }

    pub fn standalone_caller_id_from(
        raw: Option<&str>,
        fallback: impl FnOnce() -> String,
    ) -> Result<String, String> {
        let Some(value) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
            return Ok(fallback());
        };
        if mavi_thread_of_owner(value).is_some() {
            return Ok(value.to_owned());
        }
        let shown: String = value.chars().take(64).collect();
        Err(format!(
            "{ORCHESTRATE_CALLER_ENV} must be ext-mavi-<thread uuid> (got {shown:?}); unset it to orchestrate as a standalone caller"
        ))
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct AgentLaunchOptions {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub settings: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub resume_conversation_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub resume_row_id: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
    #[allow(clippy::large_enum_variant)]
    pub enum OrchestrateCall {
        Spawn {
            repo_path: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_session_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_token: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            external_caller_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            launcher: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            cwd: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            command: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            prompt: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            title: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            split: Option<bool>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            rows: Option<u16>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            cols: Option<u16>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            agent: Option<AgentLaunchOptions>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            name: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            labels: Option<BTreeMap<String, String>>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            outlive_parent: Option<bool>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            isolate_worktree: Option<bool>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            worktree_branch: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pool_id: Option<String>,
        },
        Exec {
            repo_path: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_session_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_token: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            external_caller_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            child_session_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            cwd: Option<String>,
            command: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            timeout_ms: Option<u64>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pattern: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            keep_open: Option<bool>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            split: Option<bool>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            title: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            max_lines: Option<usize>,
        },
        OpenFile {
            repo_path: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_session_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_token: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            external_caller_id: Option<String>,
            path: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            line: Option<u32>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            column: Option<u32>,
        },
        List {
            repo_path: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_session_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_token: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            external_caller_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            include_repo_shells: Option<bool>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            label: Option<String>,
        },
        Wait {
            repo_path: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_session_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_token: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            external_caller_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            child_session_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            child_session_ids: Option<Vec<String>>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            mode: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            wait_for_ready: Option<bool>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            quiesce_ms: Option<u64>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            timeout_ms: Option<u64>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pattern: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            wait_for_idle: Option<bool>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            since_seq: Option<u64>,
        },
        Read {
            repo_path: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_session_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_token: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            external_caller_id: Option<String>,
            child_session_id: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            max_lines: Option<usize>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            offset_lines: Option<usize>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            grep: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            last_command_only: Option<bool>,
        },
        Send {
            repo_path: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_session_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_token: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            external_caller_id: Option<String>,
            child_session_id: String,
            #[serde(default)]
            input: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            append_newline: Option<bool>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            submit: Option<bool>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            key: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            if_idle: Option<bool>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            allow_raw_multiline: Option<bool>,
        },
        Close {
            repo_path: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_session_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_token: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            external_caller_id: Option<String>,
            child_session_id: String,
        },
        AdoptPool {
            repo_path: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_session_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            caller_token: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            external_caller_id: Option<String>,
            pool_id: String,
            pool_token: String,
        },
    }

    impl OrchestrateCall {
        /// Structural wire validation run at the socket boundary before dispatch.
        pub fn validate(&self) -> Result<(), String> {
            let check_common = |repo: &str,
                                sid: Option<&str>,
                                tok: Option<&str>,
                                ext: Option<&str>|
             -> Result<(), String> {
                if repo.is_empty()
                    || repo.len() > 4096
                    || repo.contains('\0')
                    || !Path::new(repo).is_absolute()
                {
                    return Err("orchestrate repo_path must be an absolute path".into());
                }
                if sid.is_some() != tok.is_some() {
                    return Err(
                        "orchestrate caller_session_id and caller_token must be provided together"
                            .into(),
                    );
                }
                if let (Some(sid), Some(tok)) = (sid, tok) {
                    if sid.is_empty() || sid.len() > 64 || sid.chars().any(char::is_control) {
                        return Err("orchestrate caller_session_id is invalid".into());
                    }
                    if tok.is_empty() || tok.len() > 128 || tok.chars().any(char::is_control) {
                        return Err("orchestrate caller_token is invalid".into());
                    }
                } else {
                    let Some(ext) = ext else {
                        return Err(CREDENTIAL_REFUSAL.into());
                    };
                    if !is_valid_external_caller_id(ext) {
                        return Err(CREDENTIAL_REFUSAL.into());
                    }
                }
                Ok(())
            };
            let check_child = |cid: &str| -> Result<(), String> {
                if cid.is_empty() || cid.len() > 64 || cid.chars().any(char::is_control) {
                    return Err("orchestrate child_session_id is invalid".into());
                }
                Ok(())
            };
            let check_pattern = |pat: &str, label: &str| -> Result<(), String> {
                if pat.is_empty() || pat.len() > MAX_PATTERN_BYTES || pat.contains('\0') {
                    return Err(format!("orchestrate {label} is empty or exceeds 512 bytes"));
                }
                Ok(())
            };

            match self {
                Self::Spawn {
                    repo_path,
                    caller_session_id,
                    caller_token,
                    external_caller_id,
                    launcher,
                    cwd,
                    command,
                    prompt,
                    title,
                    agent,
                    name,
                    labels,
                    worktree_branch,
                    pool_id,
                    ..
                } => {
                    check_common(
                        repo_path,
                        caller_session_id.as_deref(),
                        caller_token.as_deref(),
                        external_caller_id.as_deref(),
                    )?;
                    if let Some(l) = launcher {
                        if !ALLOWED_CHILD_LAUNCHERS.contains(&l.trim()) {
                            return Err(format!(
                                "unsupported launcher '{l}'; expected one of {}",
                                ALLOWED_CHILD_LAUNCHERS.join(", ")
                            ));
                        }
                    }
                    if let Some(dir) = cwd {
                        if dir.len() > 1024 || dir.contains('\0') {
                            return Err("orchestrate cwd is invalid".into());
                        }
                    }
                    if let Some(cmd) = command {
                        if cmd.is_empty() || cmd.len() > MAX_SEND_BYTES {
                            return Err("orchestrate command is empty or exceeds 16 KiB".into());
                        }
                    }
                    if let Some(p) = prompt {
                        if p.is_empty() || p.len() > MAX_PROMPT_BYTES || p.contains('\0') {
                            return Err("orchestrate prompt is empty or exceeds 8 KiB".into());
                        }
                    }
                    if let Some(t) = title {
                        if t.len() > MAX_CHILD_TITLE_BYTES || t.chars().any(char::is_control) {
                            return Err(
                                "orchestrate title exceeds 120 bytes or has control chars".into()
                            );
                        }
                    }
                    if let Some(n) = name {
                        if !is_valid_child_name(n.trim()) {
                            return Err(format!(
                                "orchestrate name '{n}' is invalid; expected 1..={MAX_CHILD_NAME_BYTES} chars of [A-Za-z0-9_-] and not 'all' or a session id"
                            ));
                        }
                    }
                    if let Some(lmap) = labels {
                        validate_labels(lmap)?;
                    }
                    if let Some(branch) = worktree_branch {
                        validate_worktree_branch(branch)?;
                    }
                    if let Some(pid) = pool_id {
                        validate_pool_id(pid)?;
                    }
                    if let Some(opts) = agent {
                        if opts.resume_conversation_id.is_some() && opts.resume_row_id.is_some() {
                            return Err(
                                "specify at most one of agent.resume_conversation_id or agent.resume_row_id"
                                    .into(),
                            );
                        }
                    }
                    Ok(())
                }
                Self::Exec {
                    repo_path,
                    caller_session_id,
                    caller_token,
                    external_caller_id,
                    child_session_id,
                    cwd,
                    command,
                    timeout_ms,
                    pattern,
                    title,
                    max_lines,
                    ..
                } => {
                    check_common(
                        repo_path,
                        caller_session_id.as_deref(),
                        caller_token.as_deref(),
                        external_caller_id.as_deref(),
                    )?;
                    if let Some(cid) = child_session_id {
                        check_child(cid)?;
                    }
                    if let Some(dir) = cwd {
                        if dir.len() > 1024 || dir.contains('\0') {
                            return Err("orchestrate cwd is invalid".into());
                        }
                    }
                    if command.is_empty() || command.len() > MAX_SEND_BYTES {
                        return Err("orchestrate command is empty or exceeds 16 KiB".into());
                    }
                    if timeout_ms.is_some_and(|ms| ms == 0 || ms > MAX_WAIT_TIMEOUT_MS) {
                        return Err(format!(
                            "orchestrate timeout_ms must be in 1..={MAX_WAIT_TIMEOUT_MS}"
                        ));
                    }
                    if let Some(pat) = pattern {
                        check_pattern(pat, "pattern")?;
                    }
                    if let Some(t) = title {
                        if t.len() > MAX_CHILD_TITLE_BYTES || t.chars().any(char::is_control) {
                            return Err(
                                "orchestrate title exceeds 120 bytes or has control chars".into()
                            );
                        }
                    }
                    if max_lines.is_some_and(|n| n == 0 || n > MAX_READ_LINES) {
                        return Err(format!(
                            "orchestrate max_lines must be in 1..={MAX_READ_LINES}"
                        ));
                    }
                    Ok(())
                }
                Self::OpenFile {
                    repo_path,
                    caller_session_id,
                    caller_token,
                    external_caller_id,
                    path,
                    line,
                    column,
                } => {
                    check_common(
                        repo_path,
                        caller_session_id.as_deref(),
                        caller_token.as_deref(),
                        external_caller_id.as_deref(),
                    )?;
                    let candidate = Path::new(path);
                    if path.trim().is_empty()
                        || path.len() > 4096
                        || path.contains('\0')
                        || candidate.is_absolute()
                        || candidate.components().any(|c| {
                            matches!(
                                c,
                                std::path::Component::ParentDir
                                    | std::path::Component::RootDir
                                    | std::path::Component::Prefix(_)
                            )
                        })
                    {
                        return Err(
                            "orchestrate file path must be a non-empty repository-relative path without '..'"
                                .into(),
                        );
                    }
                    if line.is_some_and(|l| l == 0 || l > 1_000_000) {
                        return Err("orchestrate line must be in 1..=1000000".into());
                    }
                    if column.is_some_and(|c| c == 0 || c > 10_000) {
                        return Err("orchestrate column must be in 1..=10000".into());
                    }
                    Ok(())
                }
                Self::List {
                    repo_path,
                    caller_session_id,
                    caller_token,
                    external_caller_id,
                    ..
                } => check_common(
                    repo_path,
                    caller_session_id.as_deref(),
                    caller_token.as_deref(),
                    external_caller_id.as_deref(),
                ),
                Self::Wait {
                    repo_path,
                    caller_session_id,
                    caller_token,
                    external_caller_id,
                    child_session_id,
                    child_session_ids,
                    mode,
                    quiesce_ms,
                    timeout_ms,
                    pattern,
                    ..
                } => {
                    check_common(
                        repo_path,
                        caller_session_id.as_deref(),
                        caller_token.as_deref(),
                        external_caller_id.as_deref(),
                    )?;
                    match (child_session_id.as_deref(), child_session_ids.as_deref()) {
                        (Some(cid), None) => check_child(cid)?,
                        (None, Some(cids)) => {
                            if cids.is_empty() || cids.len() > MAX_FANIN_CHILDREN {
                                return Err(format!(
                                    "orchestrate child_session_ids must contain 1..={MAX_FANIN_CHILDREN} entries"
                                ));
                            }
                            for cid in cids {
                                check_child(cid)?;
                            }
                        }
                        (Some(_), Some(_)) => {
                            return Err(
                                "specify either child_session_id or child_session_ids, not both"
                                    .into(),
                            );
                        }
                        (None, None) => {
                            return Err(
                                "wait requires child_session_id or child_session_ids".into()
                            );
                        }
                    }
                    if let Some(m) = mode {
                        if !matches!(m.as_str(), "any" | "all" | "ready") {
                            return Err(format!(
                                "unsupported wait mode {m:?}; expected 'any', 'all', or 'ready'"
                            ));
                        }
                    }
                    if quiesce_ms.is_some_and(|ms| ms > MAX_QUIESCE_MS) {
                        return Err(format!(
                            "orchestrate quiesce_ms must be in 0..={MAX_QUIESCE_MS}"
                        ));
                    }
                    if timeout_ms.is_some_and(|ms| ms == 0 || ms > MAX_WAIT_TIMEOUT_MS) {
                        return Err(format!(
                            "orchestrate timeout_ms must be in 1..={MAX_WAIT_TIMEOUT_MS}"
                        ));
                    }
                    if let Some(pat) = pattern {
                        check_pattern(pat, "pattern")?;
                    }
                    Ok(())
                }
                Self::Read {
                    repo_path,
                    caller_session_id,
                    caller_token,
                    external_caller_id,
                    child_session_id,
                    max_lines,
                    offset_lines,
                    grep,
                    ..
                } => {
                    check_common(
                        repo_path,
                        caller_session_id.as_deref(),
                        caller_token.as_deref(),
                        external_caller_id.as_deref(),
                    )?;
                    check_child(child_session_id)?;
                    if max_lines.is_some_and(|n| n == 0 || n > MAX_READ_LINES) {
                        return Err(format!(
                            "orchestrate max_lines must be in 1..={MAX_READ_LINES}"
                        ));
                    }
                    if offset_lines.is_some_and(|o| o > PARSER_SCROLLBACK_ROWS) {
                        return Err(format!(
                            "orchestrate offset_lines must be in 0..={PARSER_SCROLLBACK_ROWS}"
                        ));
                    }
                    if let Some(pat) = grep {
                        check_pattern(pat, "grep")?;
                    }
                    Ok(())
                }
                Self::Send {
                    repo_path,
                    caller_session_id,
                    caller_token,
                    external_caller_id,
                    child_session_id,
                    input,
                    key,
                    ..
                } => {
                    check_common(
                        repo_path,
                        caller_session_id.as_deref(),
                        caller_token.as_deref(),
                        external_caller_id.as_deref(),
                    )?;
                    check_child(child_session_id)?;
                    if let Some(k) = key {
                        let _ = send_key_bytes(k)?;
                        if !input.is_empty() {
                            return Err("send accepts either input or key, not both".into());
                        }
                    } else if input.is_empty() || input.len() > MAX_SEND_BYTES {
                        return Err("orchestrate input is empty or exceeds 16 KiB".into());
                    }
                    Ok(())
                }
                Self::Close {
                    repo_path,
                    caller_session_id,
                    caller_token,
                    external_caller_id,
                    child_session_id,
                } => {
                    check_common(
                        repo_path,
                        caller_session_id.as_deref(),
                        caller_token.as_deref(),
                        external_caller_id.as_deref(),
                    )?;
                    check_child(child_session_id)
                }
                Self::AdoptPool {
                    repo_path,
                    caller_session_id,
                    caller_token,
                    external_caller_id,
                    pool_id,
                    pool_token,
                } => {
                    check_common(
                        repo_path,
                        caller_session_id.as_deref(),
                        caller_token.as_deref(),
                        external_caller_id.as_deref(),
                    )?;
                    validate_pool_id(pool_id)?;
                    validate_pool_token(pool_token)
                }
            }
        }
    }

    /// Optional headless orchestrator hook registered by `src-tauri` when
    /// running `waylode-mcp` bundled with the desktop build.
    static HEADLESS_EXECUTOR: OnceLock<fn(OrchestrateCall) -> Result<Value, String>> =
        OnceLock::new();

    pub fn register_headless_executor(executor: fn(OrchestrateCall) -> Result<Value, String>) {
        let _ = HEADLESS_EXECUTOR.set(executor);
    }

    pub fn run_headless_orchestrate(call: OrchestrateCall) -> Result<Value, String> {
        if let Some(executor) = HEADLESS_EXECUTOR.get() {
            return executor(call);
        }
        Err(
            "Waylode desktop window is not running, so there is no terminal orchestrator to reach"
                .to_string(),
        )
    }
}
