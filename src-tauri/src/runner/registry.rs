// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `runners.json`: the registry of the runners the person added and the
//! sessions GitPulse started on them. It sits beside `cloud-vms.json` in the
//! per-user config directory and holds nothing secret: SSH keys stay in
//! `~/.ssh` and the agent, and a provisioned runner's cloud account is the
//! person's own AWS profile (named in `cloud-vms.json`, see `runner::cloud`),
//! so GitPulse keeps no provider token anywhere.
//!
//! The file is read bounded (256 KiB) and checked field by field. One that
//! exists but cannot be used is an error ([`Unusable`], `state_unusable` on the
//! wire), never an empty registry: a runner list that could not be read must
//! not read as "no runners", because the next write would erase the real one.
//! The version must be the one this build writes. A session this build cannot
//! read (a launcher it does not run, a field or state it does not know, a value
//! that fails the checks on what reaches a command line) is unsupported on its
//! own: it is kept in `Runner::unsupported` exactly as written, written back on
//! save, and never acted on, while every other runner and session stays usable.
//! Writes are atomic (a private temp file in the same directory, then a rename).

use super::bundle::is_hex_oid;
use super::provision::BudgetCapConfig;
pub use super::provision::RunnerTransport;
use super::ssh::{is_local_ssh_path, is_remote_text};
use super::types::RunnerProbe;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "runners.json";
pub const VERSION: u32 = 1;
/// A registry is a few kilobytes; anything larger is not one.
pub const MAX_FILE_BYTES: u64 = 256 * 1024;
pub const MAX_RUNNERS: usize = 32;
pub const MAX_SESSIONS_PER_RUNNER: usize = 64;

/// Why the file cannot be used: a sentence for the person, never built from the
/// file's contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unusable(pub String);

impl std::fmt::Display for Unusable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnersFile {
    pub version: u32,
    #[serde(default)]
    pub runners: Vec<Runner>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provision_budget: Option<BudgetCapConfig>,
}

impl Default for RunnersFile {
    fn default() -> Self {
        Self {
            version: VERSION,
            runners: Vec::new(),
            provision_budget: None,
        }
    }
}

/// Defined in `runner::types` beside the wire payloads that also use them, and
/// re-exported here for the registry's callers.
pub use super::types::{Origin, SessionState};

/// How ssh finds its configuration for this runner.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshRef {
    /// `"user"`: the person's own `~/.ssh/config`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<String>,
    /// A GitPulse-owned `ssh_config` (a provisioned runner).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_hosts_file: Option<String>,
}

impl SshRef {
    pub fn user() -> Self {
        Self {
            config: Some("user".into()),
            config_file: None,
            known_hosts_file: None,
        }
    }

    /// Empty SSH reference used by exec-backed local OCI runners.
    pub fn none() -> Self {
        Self::default()
    }
}

/// What the seam for provisioned runners records (never provider secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvisionerRecord {
    pub kind: String,
    pub resource_id: String,
    pub created_at: i64,
    pub idle_destroy_after_s: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hourly_cost_cents: Option<u64>,
    /// What this VM added to the monthly spend at launch. Absent for a VM
    /// recorded by an older build, which counted one hour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved_cents: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
}

/// Absolute runner paths the probe resolved once, through the login shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tools {
    pub git: String,
    pub git_receive_pack: String,
    pub git_upload_pack: String,
    pub tmux: String,
    /// Optional `waylode-ptyd` binary supporting `waylode-ptyd connect`.
    /// When present, `tmux` may be empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waylode_ptyd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex: Option<String>,
    /// The login shell's `PATH`, for `start.sh`.
    pub login_path: String,
    /// `claude --version`'s first line, as the probe saw it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_version: Option<String>,
    /// Claude Code's sign-in at the last probe, from `claude auth status`'s
    /// exit code: `Some(true)` signed in, `Some(false)` signed out, `None`
    /// not known (no `claude`, a timeout, any other exit code).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_signed_in: Option<bool>,
}

impl Tools {
    /// The recorded `claude` version as `(major, minor, patch)`, or `None` when
    /// it was not recorded or has no such number.
    pub fn claude_semver(&self) -> Option<(u32, u32, u32)> {
        let text = self.claude_version.as_deref()?;
        let token = text
            .split_whitespace()
            .find(|t| t.starts_with(|c: char| c.is_ascii_digit()))?;
        let mut parts = token.split('.').map(|p| {
            p.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse::<u32>()
                .ok()
        });
        Some((parts.next()??, parts.next()??, parts.next()??))
    }

    /// Whether the recorded `claude` is at least `min`: `None` when its version
    /// is not known (so a caller never treats "unknown" as "new enough").
    pub fn claude_at_least(&self, min: (u32, u32, u32)) -> Option<bool> {
        self.claude_semver().map(|found| found >= min)
    }

    pub fn agent(&self, launcher: &str) -> Option<&str> {
        match launcher {
            "claude" => self.claude.as_deref(),
            "codex" => self.codex.as_deref(),
            _ => None,
        }
    }
}

/// `deny_unknown_fields`: a record carrying a field this build does not know was
/// written by a build that means more by it than this one does, so it is
/// unsupported, not read with the field dropped (and lost on the next save).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    /// 16 lowercase hex characters.
    pub id: String,
    /// The laptop repository the work came from.
    pub repo_path: String,
    /// The repository's root commit.
    pub repo_key: String,
    /// The laptop's HEAD when the session started.
    pub head: String,
    pub launcher: String,
    #[serde(default)]
    pub mode: Option<String>,
    pub created_at: i64,
    pub state: SessionState,
    /// The tree the runner's checkout had when its work was last brought back.
    #[serde(default)]
    pub brought_back_tree: Option<String>,
    /// The task attempt this session was started for, when there is one. The
    /// attempt's own record names the session (`session_id`); this is the
    /// other half of that link.
    #[serde(default)]
    pub run_id: Option<String>,
    /// When its first tab opened (Unix ms). `None` while it is starting, and on
    /// a record written before this field, where `created_at` stands in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_since: Option<i64>,
    /// Looks at the runner in a row that did not find its tmux session, each a
    /// spacing apart (see `service::record_miss`). Reset by a look that does.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub missed: u32,
    /// When the last counted miss was (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_missed_at: Option<i64>,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Runner {
    /// `r-` and 12 lowercase hex characters.
    pub id: String,
    pub alias: String,
    pub label: String,
    pub added_at: i64,
    pub origin: Origin,
    #[serde(default, skip_serializing_if = "RunnerTransport::is_ssh")]
    pub transport: RunnerTransport,
    #[serde(default)]
    pub ssh: SshRef,
    /// `user@host:port` as `ssh -G` resolved it when the runner was added (or
    /// `<runtime>://<container>` for local OCI exec runners).
    pub target: String,
    #[serde(default)]
    pub provisioner: Option<ProvisionerRecord>,
    #[serde(default)]
    pub last_probe: Option<RunnerProbe>,
    #[serde(default)]
    pub tools: Option<Tools>,
    #[serde(default)]
    pub last_used_at: Option<i64>,
    #[serde(default)]
    pub sessions: Vec<Session>,
    /// Session records this build cannot read, as they were written. They sit in
    /// the file's `sessions` array: [`load`] sets them aside and [`save`] puts
    /// them back, so this field is never serialised on its own.
    #[serde(skip)]
    pub unsupported: Vec<serde_json::Value>,
}

/// Where the file lives, beside `account-state.json` and `team-state.json`
/// in the effective per-user config directory.
pub fn default_path() -> Option<PathBuf> {
    crate::insights::spend::effective_config_dir().map(|dir| dir.join(FILE_NAME))
}

fn unusable(why: impl Into<String>) -> Unusable {
    Unusable(format!(
        "runners.json cannot be used: {}. Fix or remove it and try again.",
        why.into()
    ))
}

/// Reads the registry at `path`. A missing file is an empty registry; any other
/// way of not being able to read it is [`Unusable`].
pub fn load(path: Option<&Path>) -> Result<RunnersFile, Unusable> {
    let Some(path) = path else {
        return Err(unusable(
            "the per-user config directory could not be resolved",
        ));
    };
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RunnersFile::default())
        }
        Err(error) => return Err(unusable(format!("it could not be read ({})", error.kind()))),
    };
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return Err(unusable("it is not a regular file under 256 KiB"));
    }
    // The size above was read from the directory entry; the read itself is
    // bounded too, so a file that grew after the check (or a special file) can
    // never be read whole.
    let opened = std::fs::File::open(path)
        .map_err(|error| unusable(format!("it could not be read ({})", error.kind())))?;
    let bytes = read_bounded(opened, MAX_FILE_BYTES).map_err(|why| match why {
        BoundedReadError::TooLarge => unusable("it is not a regular file under 256 KiB"),
        BoundedReadError::Io(kind) => unusable(format!("it could not be read ({kind})")),
    })?;
    let text = String::from_utf8(bytes).map_err(|_| unusable("it is not valid UTF-8 text"))?;
    let mut value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| unusable("it is not valid JSON of the expected shape"))?;
    // The version is read first and stays strict: a file in another shape is
    // refused whole, whatever its sessions hold.
    if let Some(version) = value.get("version").and_then(serde_json::Value::as_u64) {
        if version != u64::from(VERSION) {
            return Err(unusable(format!(
                "its version is {version}, this build reads {VERSION}"
            )));
        }
    }
    let unsupported = set_aside_unsupported(&mut value);
    let mut file: RunnersFile = serde_json::from_value(value)
        .map_err(|_| unusable("it is not valid JSON of the expected shape"))?;
    for (runner, held) in file.runners.iter_mut().zip(unsupported) {
        runner.unsupported = held;
    }
    validate(&file)?;
    Ok(file)
}

/// Takes every session record this build cannot use out of each runner's
/// `sessions` array and returns them per runner, in file order. A record is
/// unusable when it is not a [`Session`] (an unknown launcher is checked below,
/// an unknown field or state fails the parse) or fails [`validate_session`].
/// A runner entry that is not an object with a `sessions` array is left alone
/// for the strict parse to refuse.
fn set_aside_unsupported(value: &mut serde_json::Value) -> Vec<Vec<serde_json::Value>> {
    let Some(runners) = value
        .get_mut("runners")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return Vec::new();
    };
    runners
        .iter_mut()
        .map(|runner| {
            let Some(sessions) = runner
                .get_mut("sessions")
                .and_then(serde_json::Value::as_array_mut)
            else {
                return Vec::new();
            };
            let mut kept = Vec::new();
            let mut aside = Vec::new();
            for record in std::mem::take(sessions) {
                let readable = serde_json::from_value::<Session>(record.clone())
                    .is_ok_and(|session| validate_session(&session).is_ok());
                if readable {
                    kept.push(record);
                } else {
                    aside.push(record);
                }
            }
            *sessions = kept;
            aside
        })
        .collect()
}

/// Why [`read_bounded`] stopped.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BoundedReadError {
    /// The source held more than the limit.
    TooLarge,
    /// The read failed; the kind is all that is kept.
    Io(std::io::ErrorKind),
}

/// Everything `source` holds, refusing once it holds more than `max` bytes. It
/// never reads past `max + 1`, whatever the source is.
pub(crate) fn read_bounded(
    source: impl std::io::Read,
    max: u64,
) -> Result<Vec<u8>, BoundedReadError> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    source
        .take(max.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| BoundedReadError::Io(error.kind()))?;
    if bytes.len() as u64 > max {
        return Err(BoundedReadError::TooLarge);
    }
    Ok(bytes)
}

fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Every field GitPulse will later put on a command line or in a script is
/// checked here, so a hand-edited file cannot smuggle one in.
fn validate(file: &RunnersFile) -> Result<(), Unusable> {
    if file.version != VERSION {
        return Err(unusable(format!(
            "its version is {}, this build reads {VERSION}",
            file.version
        )));
    }
    if file.runners.len() > MAX_RUNNERS {
        return Err(unusable("it lists too many runners"));
    }
    if let Some(period_ym) = file
        .provision_budget
        .as_ref()
        .and_then(|b| b.period_ym.as_deref())
    {
        if crate::insights::spend::validate_period_ym(period_ym).is_err() {
            return Err(unusable("the budget month is not YYYY-MM"));
        }
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut aliases = std::collections::BTreeSet::new();
    for runner in &file.runners {
        let id_ok = runner
            .id
            .strip_prefix("r-")
            .is_some_and(|rest| is_hex(rest, 12));
        if !id_ok || !ids.insert(runner.id.as_str()) {
            return Err(unusable("a runner has a bad or repeated id"));
        }
        if super::ssh::validate_alias(&runner.alias).is_err()
            || !aliases.insert(runner.alias.as_str())
        {
            return Err(unusable("a runner has a bad or repeated host alias"));
        }
        if runner.label.len() > 80 || runner.label.chars().any(char::is_control) {
            return Err(unusable("a runner has a bad label"));
        }
        if runner.target.len() > 300 || runner.target.chars().any(char::is_control) {
            return Err(unusable("a runner has a bad target"));
        }
        if let Some(prov) = &runner.provisioner {
            if prov.kind.len() > 64
                || prov.kind.chars().any(char::is_control)
                || prov.resource_id.len() > 128
                || prov.resource_id.chars().any(char::is_control)
            {
                return Err(unusable("a provisioned runner record is malformed"));
            }
            for opt in [prov.region.as_deref(), prov.size.as_deref()]
                .into_iter()
                .flatten()
            {
                if opt.len() > 64 || opt.chars().any(char::is_control) {
                    return Err(unusable(
                        "a provisioned runner record has a bad region or size",
                    ));
                }
            }
        }
        match &runner.transport {
            RunnerTransport::Ssh => validate_ssh(&runner.ssh)?,
            RunnerTransport::OciExec { .. } => {
                runner
                    .transport
                    .container_via()
                    .map_err(|_| unusable("a runner has an invalid OCI exec transport"))?;
            }
            RunnerTransport::OciRemoteExec { container, .. } => {
                // Only a complete GitPulse-owned pin: the host must never be
                // reached through the person's own config or known_hosts.
                match (
                    &runner.ssh.config,
                    &runner.ssh.config_file,
                    &runner.ssh.known_hosts_file,
                ) {
                    (None, Some(config), Some(known))
                        if is_local_ssh_path(config) && is_local_ssh_path(known) => {}
                    _ => {
                        return Err(unusable(
                            "a remote container runner has no GitPulse-owned ssh pin",
                        ))
                    }
                }
                if !super::ssh::is_container_id(container) {
                    return Err(unusable(
                        "a remote container runner is not pinned by its full container ID",
                    ));
                }
                runner
                    .transport
                    .container_via()
                    .map_err(|_| unusable("a runner has an invalid OCI exec transport"))?;
            }
        }
        if let Some(tools) = &runner.tools {
            for path in [&tools.git, &tools.git_receive_pack, &tools.git_upload_pack]
                .into_iter()
                .chain(tools.waylode_ptyd.iter())
                .chain(tools.claude.iter())
                .chain(tools.codex.iter())
            {
                if !path.starts_with('/') || !is_remote_text(path) {
                    return Err(unusable(
                        "a recorded tool path is not an absolute path on one line",
                    ));
                }
            }
            let tmux_ok = if tools.tmux.is_empty() {
                tools.waylode_ptyd.is_some()
            } else {
                tools.tmux.starts_with('/') && is_remote_text(&tools.tmux)
            };
            if !tmux_ok {
                return Err(unusable(
                    "a recorded tool path is not an absolute path on one line",
                ));
            }
            if !is_remote_text(&tools.login_path) {
                return Err(unusable(
                    "the recorded login PATH is empty, too long or on more than one line",
                ));
            }
        }
        if runner.sessions.len() + runner.unsupported.len() > MAX_SESSIONS_PER_RUNNER {
            return Err(unusable("a runner lists too many sessions"));
        }
        let mut sids = std::collections::BTreeSet::new();
        for session in &runner.sessions {
            if !sids.insert(session.id.as_str()) {
                return Err(unusable("a session has a bad or repeated id"));
            }
            validate_session(session)?;
        }
    }
    Ok(())
}

/// The checks on one session's values, each of which reaches a command line or
/// a script. A session that fails them is unsupported when read ([`load`]) and
/// refused when written ([`save`]), never trusted.
fn validate_session(session: &Session) -> Result<(), Unusable> {
    if !is_hex(&session.id, 16) {
        return Err(unusable("a session has a bad or repeated id"));
    }
    if !is_hex_oid(&session.repo_key) || !is_hex_oid(&session.head) {
        return Err(unusable("a session has a bad commit id"));
    }
    if let Some(tree) = &session.brought_back_tree {
        if !is_hex_oid(tree) {
            return Err(unusable("a session has a bad tree id"));
        }
    }
    if session.launcher != "claude" && session.launcher != "codex" {
        return Err(unusable("a session has an unknown launcher"));
    }
    if session.repo_path.len() > 4096 || session.repo_path.contains('\0') {
        return Err(unusable("a session has a bad repository path"));
    }
    Ok(())
}

fn validate_ssh(ssh: &SshRef) -> Result<(), Unusable> {
    match (&ssh.config, &ssh.config_file, &ssh.known_hosts_file) {
        (Some(config), None, None) if config == "user" => Ok(()),
        (Some(config), None, Some(known)) if config == "user" && is_local_ssh_path(known) => Ok(()),
        (None, Some(config), Some(known))
            if is_local_ssh_path(config) && is_local_ssh_path(known) =>
        {
            Ok(())
        }
        _ => Err(unusable(
            "a runner's ssh entry is neither the user's config nor a complete GitPulse-owned one",
        )),
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Writes `file` atomically: a private temp file in the same directory, flushed,
/// then renamed over `path`. The file is validated first, so GitPulse never
/// writes a registry it would refuse to read.
pub fn save(path: Option<&Path>, file: &RunnersFile) -> Result<(), Unusable> {
    let Some(path) = path else {
        return Err(unusable(
            "the per-user config directory could not be resolved",
        ));
    };
    validate(file)?;
    let mut value =
        serde_json::to_value(file).map_err(|_| unusable("it could not be serialised"))?;
    // Records this build cannot read go back in as they were written.
    if let Some(runners) = value
        .get_mut("runners")
        .and_then(serde_json::Value::as_array_mut)
    {
        for (runner, written) in runners.iter_mut().zip(&file.runners) {
            if let Some(sessions) = runner
                .get_mut("sessions")
                .and_then(serde_json::Value::as_array_mut)
            {
                sessions.extend(written.unsupported.iter().cloned());
            }
        }
    }
    let bytes =
        serde_json::to_vec_pretty(&value).map_err(|_| unusable("it could not be serialised"))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(unusable("it would grow past 256 KiB"));
    }
    let dir = path.parent().ok_or_else(|| unusable("it has no folder"))?;
    std::fs::create_dir_all(dir).map_err(|_| unusable("its folder could not be created"))?;
    let mut random = [0u8; 6];
    getrandom::fill(&mut random).map_err(|_| unusable("no randomness for a temp file"))?;
    let temp = dir.join(format!(".{FILE_NAME}.{}.tmp", hex_encode(&random)));
    let written = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut handle = options.open(&temp)?;
        handle.write_all(&bytes)?;
        handle.sync_all()?;
        std::fs::rename(&temp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
        return Err(unusable("it could not be written"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn tools() -> Tools {
        Tools {
            git: "/usr/bin/git".into(),
            git_receive_pack: "/usr/lib/git-core/git-receive-pack".into(),
            git_upload_pack: "/usr/lib/git-core/git-upload-pack".into(),
            tmux: "/usr/bin/tmux".into(),
            waylode_ptyd: None,
            claude: Some("/home/a/.local/bin/claude".into()),
            codex: None,
            login_path: "/usr/local/bin:/usr/bin".into(),
            claude_version: None,
            claude_signed_in: None,
        }
    }

    pub(crate) fn sample() -> RunnersFile {
        RunnersFile {
            version: VERSION,
            provision_budget: Some(BudgetCapConfig {
                monthly_cap_cents: 5000,
                current_spend_cents: 120,
                hard_stop: Some(true),
                period_ym: Some("2026-11".into()),
            }),
            runners: vec![Runner {
                id: "r-0123456789ab".into(),
                alias: "mini".into(),
                label: "Mac mini".into(),
                added_at: 1_800_000_000_000,
                origin: Origin::User,
                transport: RunnerTransport::Ssh,
                ssh: SshRef::user(),
                target: "me@192.168.1.5:22".into(),
                provisioner: Some(ProvisionerRecord {
                    kind: "hetzner".into(),
                    resource_id: "42".into(),
                    created_at: 1_800_000_000_000,
                    idle_destroy_after_s: 3600,
                    hourly_cost_cents: Some(12),
                    reserved_cents: Some(288),
                    region: Some("us-east".into()),
                    size: Some("small".into()),
                }),
                last_probe: Some(RunnerProbe {
                    at: "2026-11-15T00:00:00Z".into(),
                    ready: true,
                    checks: vec![],
                    os: Some("Linux".into()),
                    arch: Some("x86_64".into()),
                    free_bytes: Some(1 << 40),
                }),
                tools: Some(tools()),
                last_used_at: Some(1_800_000_001_000),
                sessions: vec![Session {
                    id: "0123456789abcdef".into(),
                    repo_path: "/Users/a/repo".into(),
                    repo_key: "a".repeat(40),
                    head: "b".repeat(40),
                    launcher: "claude".into(),
                    mode: Some("edit".into()),
                    created_at: 1_800_000_000_500,
                    state: SessionState::Active,
                    brought_back_tree: Some("c".repeat(40)),
                    run_id: None,
                    active_since: Some(1_800_000_000_900),
                    missed: 1,
                    last_missed_at: Some(1_800_000_001_000),
                }],
                unsupported: Vec::new(),
            }],
        }
    }

    fn write(dir: &TempDir, text: &str) -> PathBuf {
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn a_registry_round_trips_atomically_and_privately() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(FILE_NAME);
        assert_eq!(
            load(Some(&path)).unwrap(),
            RunnersFile::default(),
            "absent is empty"
        );
        save(Some(&path), &sample()).unwrap();
        assert_eq!(load(Some(&path)).unwrap(), sample());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n != FILE_NAME)
            .collect();
        assert!(
            leftovers.is_empty(),
            "no temp file survives a save: {leftovers:?}"
        );
    }

    #[test]
    fn an_unusable_file_refuses_and_is_never_read_as_no_runners() {
        let dir = TempDir::new().unwrap();
        let broken: Vec<String> = vec![
            "not json".into(),
            "[]".into(),
            r#"{"version":2,"runners":[]}"#.into(),
            r#"{"version":"1","runners":[]}"#.into(),
            r#"{"version":1,"runners":[{"id":"r-nothex"}]}"#.into(),
            " ".repeat(300_000),
            // A well-formed runner whose alias would be an ssh option.
            serde_json::to_string(&{
                let mut file = sample();
                file.runners[0].alias = "-oProxyCommand=x".into();
                file
            })
            .unwrap(),
            // A tool path that is not absolute.
            serde_json::to_string(&{
                let mut file = sample();
                file.runners[0].tools.as_mut().unwrap().tmux = "tmux".into();
                file
            })
            .unwrap(),
            // Two runners sharing an alias.
            serde_json::to_string(&{
                let mut file = sample();
                let mut second = file.runners[0].clone();
                second.id = "r-ba9876543210".into();
                second.sessions.clear();
                file.runners.push(second);
                file
            })
            .unwrap(),
        ];
        for text in &broken {
            let path = write(&dir, text);
            let error = load(Some(&path)).unwrap_err();
            assert!(
                error.0.contains("runners.json cannot be used"),
                "{}",
                error.0
            );
        }
        assert!(
            load(None).is_err(),
            "no config directory is not an empty registry"
        );
        let path = write(&dir, "{}");
        assert!(
            load(Some(&path)).is_err(),
            "a file with no version is not version 1"
        );
    }

    #[test]
    fn a_directory_or_link_is_not_a_registry() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(FILE_NAME);
        std::fs::create_dir(&path).unwrap();
        assert!(load(Some(&path)).is_err());
        std::fs::remove_dir(&path).unwrap();
        let real = write(&dir, r#"{"version":1,"runners":[]}"#);
        let link = dir.path().join("link.json");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert!(
                load(Some(&link)).is_err(),
                "a link is refused, not followed"
            );
        }
        let _ = (real, link);
    }

    /// Unknown fields on the file and on a runner are ignored; on a session
    /// they make that session unsupported (kept as written), because the
    /// session's own fields are what reaches a command line.
    #[test]
    fn unknown_fields_are_ignored_except_on_a_session() {
        let dir = TempDir::new().unwrap();
        let mut value = serde_json::to_value(sample()).unwrap();
        value["future"] = serde_json::json!({"a": 1});
        value["runners"][0]["future_field"] = serde_json::json!(true);
        let path = write(&dir, &value.to_string());
        assert_eq!(load(Some(&path)).unwrap(), sample());

        value["runners"][0]["sessions"][0]["also"] = serde_json::json!("x");
        let path = write(&dir, &value.to_string());
        let file = load(Some(&path)).unwrap();
        assert!(file.runners[0].sessions.is_empty());
        assert_eq!(
            file.runners[0].unsupported,
            [value["runners"][0]["sessions"][0].clone()]
        );
    }

    /// The size check reads the directory entry; the read itself is bounded
    /// too, so a source that holds more than it said (a file that grew, a
    /// special file) is never read whole.
    #[test]
    fn a_read_stops_one_byte_past_the_limit_whatever_the_source_is() {
        // An endless source: an unbounded read would never come back.
        assert_eq!(
            read_bounded(std::io::repeat(b'a'), 16).unwrap_err(),
            BoundedReadError::TooLarge
        );
        assert_eq!(read_bounded(&b"abcd"[..], 4).unwrap(), b"abcd");
        assert_eq!(
            read_bounded(&b"abcde"[..], 4).unwrap_err(),
            BoundedReadError::TooLarge
        );
        assert_eq!(read_bounded(&b""[..], 4).unwrap(), b"");

        struct Failing;
        impl std::io::Read for Failing {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            }
        }
        assert_eq!(
            read_bounded(Failing, 4).unwrap_err(),
            BoundedReadError::Io(std::io::ErrorKind::PermissionDenied)
        );
    }

    #[test]
    fn a_file_that_is_not_utf8_is_unusable_not_empty() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, [0xff, 0xfe, 0xfd]).unwrap();
        let error = load(Some(&path)).unwrap_err();
        assert!(error.0.contains("runners.json"), "{error}");
    }

    #[test]
    fn nothing_secret_is_ever_serialised() {
        fn keys(value: &serde_json::Value, out: &mut std::collections::BTreeSet<String>) {
            match value {
                serde_json::Value::Object(map) => {
                    for (key, inner) in map {
                        out.insert(key.clone());
                        keys(inner, out);
                    }
                }
                serde_json::Value::Array(items) => items.iter().for_each(|i| keys(i, out)),
                _ => {}
            }
        }
        let mut seen = std::collections::BTreeSet::new();
        keys(&serde_json::to_value(sample()).unwrap(), &mut seen);
        let allowed: std::collections::BTreeSet<String> = [
            "version",
            "runners",
            "id",
            "alias",
            "label",
            "added_at",
            "origin",
            "ssh",
            "target",
            "provisioner",
            "last_probe",
            "tools",
            "last_used_at",
            "sessions",
            "config",
            "config_file",
            "known_hosts_file",
            "kind",
            "resource_id",
            "created_at",
            "idle_destroy_after_s",
            "hourly_cost_cents",
            "reserved_cents",
            "region",
            "size",
            "provision_budget",
            "monthly_cap_cents",
            "current_spend_cents",
            "hard_stop",
            "period_ym",
            "at",
            "ready",
            "checks",
            "os",
            "arch",
            "free_bytes",
            "git",
            "git_receive_pack",
            "git_upload_pack",
            "tmux",
            "waylode_ptyd",
            "claude",
            "codex",
            "login_path",
            "repo_path",
            "repo_key",
            "head",
            "launcher",
            "mode",
            "state",
            "brought_back_tree",
            "run_id",
            "active_since",
            "missed",
            "last_missed_at",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let unexpected: Vec<_> = seen.difference(&allowed).collect();
        assert!(
            unexpected.is_empty(),
            "keys outside the allowlist: {unexpected:?}"
        );
        for key in &seen {
            for forbidden in [
                "token",
                "secret",
                "password",
                "passphrase",
                "private",
                "credential",
                "identity",
            ] {
                assert!(!key.contains(forbidden), "{key}");
            }
        }
    }

    #[test]
    fn legacy_runners_json_without_transport_defaults_to_ssh_and_oci_exec_validates_without_ssh_refs(
    ) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(FILE_NAME);
        let legacy_json = serde_json::to_value(sample()).unwrap();
        // Ensure legacy JSON has no `transport` field.
        assert!(legacy_json["runners"][0].get("transport").is_none());
        std::fs::write(&path, serde_json::to_vec_pretty(&legacy_json).unwrap()).unwrap();
        let loaded = load(Some(&path)).unwrap();
        assert_eq!(loaded.runners[0].transport, RunnerTransport::Ssh);

        // An OciExec runner validates and round-trips without ssh config/known_hosts paths.
        let mut oci_file = sample();
        oci_file.runners[0].ssh = SshRef::none();
        oci_file.runners[0].transport = RunnerTransport::OciExec {
            runtime: "podman".into(),
            container: "waylode-devbox".into(),
            user: Some("waylode".into()),
            workdir: Some("/home/waylode/workspace".into()),
        };
        save(Some(&path), &oci_file).unwrap();
        let reloaded = load(Some(&path)).unwrap();
        assert_eq!(reloaded.runners[0].transport, oci_file.runners[0].transport);
        assert_eq!(reloaded.runners[0].ssh, SshRef::none());
    }
}
