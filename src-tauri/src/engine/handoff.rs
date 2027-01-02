// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Typed agent-to-agent handoff and result envelopes, and the git and bus work behind them.
//!
//! A handoff is a request to take over work from a known commit (`base_oid`), optionally with
//! the sender's uncommitted changes preserved as a commit under `refs/waylode/handoffs/<id>`. A
//! result is the receiver's answer. Both travel as the JSON body of a bus message, so every
//! field is bounded and validated here, once, before it is posted or acted on.
//!
//! Peer content is untrusted. Nothing in this module grants a permission or closes a task: a
//! result is only reported as verified when its commit exists in this repository and descends
//! from the handoff's base, and that check reads the base from the stored bus row, never from
//! the result.

use crate::engine::agent_bus::{self, AgentBusMessage, MAX_MESSAGE_BODY_BYTES};
use crate::engine::git_cli::{
    self, git_captured, git_captured_with_stdin, git_captured_with_stdin_timeout, git_text,
    git_with_index,
};
use crate::engine::git_writer::{
    absent_oid_for_len, is_full_oid, validate_ref_name, SNAPSHOT_IDENTITY_ARGS,
};
use crate::harness::{GateArgv, HostCommand};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The envelope version this build writes and the newest it reads.
pub const ENVELOPE_VERSION: u32 = 1;
/// Thread keys of handoffs are this prefix plus the handoff id.
pub const THREAD_PREFIX: &str = "handoff-";
/// Ref namespace that keeps a handoff's snapshot commit reachable.
pub const REF_PREFIX: &str = "refs/waylode/handoffs/";
/// Bus message kind of a handoff post.
pub const HANDOFF_KIND: &str = "handoff";
/// Bus message kind of a result post.
pub const RESULT_KIND: &str = "result";
/// Kind of the short row an accept, decline or progress leaves on a handoff's thread. It neither
/// opens nor closes the thread, so the offer stays the row a result is verified against.
pub const HANDOFF_UPDATE_KIND: &str = "handoff_update";

const MAX_ID_BYTES: usize = 64;
const MAX_TASK_ID_BYTES: usize = 128;
const MAX_TITLE_BYTES: usize = 256;
const MAX_PEER_BYTES: usize = 128;
const MAX_REPO_ROOT_BYTES: usize = 1024;
const MAX_BRANCH_BYTES: usize = 256;
pub const MAX_FILES: usize = 64;
pub const MAX_FILE_BYTES: usize = 512;
pub const MAX_ACCEPTANCE: usize = 32;
pub const MAX_ACCEPTANCE_BYTES: usize = 512;
pub const MAX_STEPS: usize = 32;
pub const MAX_STEP_BYTES: usize = 8192;
pub const MAX_NOTES_BYTES: usize = 4096;
pub const MAX_EVIDENCE: usize = 16;
pub const MAX_EVIDENCE_BYTES: usize = 512;
pub const MAX_SUMMARY_BYTES: usize = 4000;
/// Most files one snapshot may carry, tracked changes and named files together.
pub const MAX_SNAPSHOT_FILES: usize = 256;
/// Most bytes of file content one snapshot may carry.
pub const MAX_SNAPSHOT_BYTES: u64 = 8 * 1024 * 1024;
/// A handoff ref older than this is abandoned and swept by [`sweep_stale_work_refs`].
pub const WORK_REF_MAX_AGE_SECS: i64 = 14 * 24 * 60 * 60;

fn version_one() -> u32 {
    ENVELOPE_VERSION
}

/// A handoff request. Optional fields are omitted when empty so an older reader sees the same
/// shape it always did, and every optional field reads back as empty from an older writer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffEnvelope {
    #[serde(default = "version_one")]
    pub v: u32,
    pub handoff_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub title: String,
    pub from_peer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_peer: Option<String>,
    pub repo_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The commit the work starts from. A result is verified against it.
    pub base_oid: String,
    /// Ref holding the sender's uncommitted work as a commit, with `work_oid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acceptance: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// What the receiver may edit, and until when, if it accepts. The record is what counts: this
    /// says it to whoever reads the offer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<agent_bus::HandoffAuthority>,
    /// What the sender says is so. Nobody else has checked it: the stored statements say who did
    /// since ([`agent_bus::statements`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub statements: Vec<agent_bus::EnvelopeStatement>,
}

/// How a handoff ended, from the receiver's side. Anything else is refused when parsed.
/// Serialized by hand, as its lowercase name, so the enum is not a wire enum the IPC
/// variant contract would look for a TypeScript twin of: it only ever travels inside a bus body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultStatus {
    Done,
    Blocked,
    Failed,
    Cancelled,
}

impl ResultStatus {
    pub const NAMES: [&'static str; 4] = ["done", "blocked", "failed", "cancelled"];

    pub fn parse(text: &str) -> Result<Self, String> {
        match text.trim() {
            "done" => Ok(Self::Done),
            "blocked" => Ok(Self::Blocked),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(format!(
                "unknown result status {other:?}; expected one of {:?}",
                Self::NAMES
            )),
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl Serialize for ResultStatus {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ResultStatus {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

/// The receiver's answer to a handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultEnvelope {
    #[serde(default = "version_one")]
    pub v: u32,
    pub handoff_id: String,
    pub status: ResultStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    /// As in [`HandoffEnvelope`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub statements: Vec<agent_bus::EnvelopeStatement>,
}

fn text(label: &str, value: &str, max_bytes: usize, required: bool) -> Result<(), String> {
    if required && value.trim().is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    if value.len() > max_bytes {
        return Err(format!("{label} exceeds {max_bytes} bytes"));
    }
    if value.contains('\0') || crate::agent_mailbox::has_disallowed_control(value) {
        return Err(format!(
            "{label} cannot contain control characters other than line breaks and tabs"
        ));
    }
    Ok(())
}

fn optional_text(label: &str, value: Option<&String>, max_bytes: usize) -> Result<(), String> {
    value.map_or(Ok(()), |v| text(label, v, max_bytes, true))
}

fn list(
    label: &str,
    items: &[String],
    max_items: usize,
    max_item_bytes: usize,
) -> Result<(), String> {
    if items.len() > max_items {
        return Err(format!("{label} holds more than {max_items} entries"));
    }
    items
        .iter()
        .try_for_each(|item| text(label, item, max_item_bytes, true))
}

fn oid(label: &str, value: &str) -> Result<(), String> {
    if is_full_oid(value) {
        Ok(())
    } else {
        Err(format!(
            "{label} must be a full 40 or 64 digit hex object id, not {:?}",
            value.chars().take(80).collect::<String>()
        ))
    }
}

fn version(v: u32) -> Result<(), String> {
    if v == 0 || v > ENVELOPE_VERSION {
        return Err(format!(
            "unsupported envelope version {v}; this build reads 1 through {ENVELOPE_VERSION}"
        ));
    }
    Ok(())
}

/// A handoff id names a bus thread and a ref, so it is limited to what both accept.
pub fn validate_handoff_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > MAX_ID_BYTES
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!(
            "handoff_id must be 1 to {MAX_ID_BYTES} ASCII letters, digits, '-' or '_'"
        ));
    }
    Ok(())
}

/// A fresh handoff id: time, process and a counter, so two handoffs never share a thread or ref.
#[must_use]
pub fn new_handoff_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!(
        "ho-{ms:x}-{:x}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )
}

#[must_use]
pub fn thread_key(handoff_id: &str) -> String {
    format!("{THREAD_PREFIX}{handoff_id}")
}

#[must_use]
pub fn work_ref_name(handoff_id: &str) -> String {
    format!("{REF_PREFIX}{handoff_id}")
}

/// Refuses a body the bus would refuse, before any side effect of the caller. The bus counts the
/// JSON-escaped stored form, and a JSON envelope inside a string pays for every quote.
pub fn check_body_fits(body: &str) -> Result<(), String> {
    let stored = serde_json::to_string(body)
        .map_err(|e| format!("cannot encode the envelope: {e}"))?
        .len()
        .saturating_sub(2);
    if stored > MAX_MESSAGE_BODY_BYTES {
        return Err(format!(
            "the envelope is {stored} bytes as stored, over the bus limit of {MAX_MESSAGE_BODY_BYTES}; shorten the lists or notes"
        ));
    }
    Ok(())
}

impl HandoffEnvelope {
    /// Every bound and format rule, in one place.
    pub fn validate(&self) -> Result<(), String> {
        version(self.v)?;
        validate_handoff_id(&self.handoff_id)?;
        optional_text("task_id", self.task_id.as_ref(), MAX_TASK_ID_BYTES)?;
        text("title", &self.title, MAX_TITLE_BYTES, true)?;
        text("from_peer", &self.from_peer, MAX_PEER_BYTES, true)?;
        optional_text("to_peer", self.to_peer.as_ref(), MAX_PEER_BYTES)?;
        text("repo_root", &self.repo_root, MAX_REPO_ROOT_BYTES, true)?;
        optional_text("branch", self.branch.as_ref(), MAX_BRANCH_BYTES)?;
        oid("base_oid", &self.base_oid)?;
        match (&self.work_ref, &self.work_oid) {
            (None, None) => {}
            (Some(reference), Some(work_oid)) => {
                if *reference != work_ref_name(&self.handoff_id) {
                    return Err(format!(
                        "work_ref must be {}",
                        work_ref_name(&self.handoff_id)
                    ));
                }
                validate_ref_name(reference).map_err(|e| e.message().to_string())?;
                oid("work_oid", work_oid)?;
            }
            _ => return Err("work_ref and work_oid are given together or not at all".into()),
        }
        list("files", &self.files, MAX_FILES, MAX_FILE_BYTES)?;
        for file in &self.files {
            git_cli::sandbox_join(Path::new("."), file)?;
        }
        list(
            "acceptance",
            &self.acceptance,
            MAX_ACCEPTANCE,
            MAX_ACCEPTANCE_BYTES,
        )?;
        list("steps", &self.steps, MAX_STEPS, MAX_STEP_BYTES)?;
        optional_text("notes", self.notes.as_ref(), MAX_NOTES_BYTES)?;
        Ok(())
    }

    /// Validates, then serializes. The text is what goes on the bus.
    pub fn to_body(&self) -> Result<String, String> {
        self.validate()?;
        let body = serde_json::to_string(self).map_err(|e| e.to_string())?;
        check_body_fits(&body)?;
        Ok(body)
    }
}

impl ResultEnvelope {
    pub fn validate(&self) -> Result<(), String> {
        version(self.v)?;
        validate_handoff_id(&self.handoff_id)?;
        if let Some(head) = &self.head_oid {
            oid("head_oid", head)?;
        } else if self.status == ResultStatus::Done {
            return Err("a done result must carry the head_oid it is done at".into());
        }
        optional_text("branch", self.branch.as_ref(), MAX_BRANCH_BYTES)?;
        text("summary", &self.summary, MAX_SUMMARY_BYTES, true)?;
        list("evidence", &self.evidence, MAX_EVIDENCE, MAX_EVIDENCE_BYTES)
    }

    pub fn to_body(&self) -> Result<String, String> {
        self.validate()?;
        let body = serde_json::to_string(self).map_err(|e| e.to_string())?;
        check_body_fits(&body)?;
        Ok(body)
    }
}

/// The base commit a stored handoff body names, read from the bus row and nowhere else. A body
/// from before envelopes, or one with a malformed oid, has none.
#[must_use]
pub fn base_oid_from_body(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let base = value.get("base_oid")?.as_str()?;
    is_full_oid(base).then(|| base.to_string())
}

// ── git ──────────────────────────────────────────────────────────────────────────────

const STAGING_FLAGS: [&str; 4] = ["-c", "core.fsmonitor=false", "-c", "core.splitIndex=false"];

fn run_ok(repo: &Path, args: &[&str]) -> Result<String, String> {
    git_text(repo, args)
        .map(|out| out.trim().to_string())
        .map_err(crate::ipc_error::CommandError::into_message)
}

/// HEAD of `repo` as a full object id, or `None` on an unborn branch.
#[must_use]
pub fn try_head_oid(repo: &Path) -> Option<String> {
    run_ok(repo, &["rev-parse", "--verify", "HEAD^{commit}"])
        .ok()
        .filter(|head| is_full_oid(head))
}

pub fn head_oid(repo: &Path) -> Result<String, String> {
    try_head_oid(repo).ok_or_else(|| {
        "the repository has no commit yet, so there is nothing to hand off from".into()
    })
}

/// A private index file beside the worktree's git directory, removed however the snapshot ends.
struct PrivateIndex(PathBuf);

impl PrivateIndex {
    fn new(repo: &Path) -> Result<Self, String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let git_dir =
            git_cli::resolve_git_dir(repo).map_err(crate::ipc_error::CommandError::into_message)?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        Ok(Self(git_dir.join(format!(
            "waylode-handoff-index-{}-{nanos}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ))))
    }

    fn git(&self, repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
        let mut full: Vec<&str> = STAGING_FLAGS.to_vec();
        full.extend_from_slice(args);
        git_with_index(repo, &self.0, &full, b"")
            .map_err(crate::ipc_error::CommandError::into_message)
    }

    /// Runs a command that reads NUL-separated `paths` from its standard input.
    fn git_on_paths(&self, repo: &Path, args: &[&str], paths: &[String]) -> Result<(), String> {
        let mut full: Vec<&str> = STAGING_FLAGS.to_vec();
        full.extend_from_slice(args);
        let mut names = Vec::new();
        for path in paths {
            names.extend_from_slice(path.as_bytes());
            names.push(0);
        }
        git_with_index(repo, &self.0, &full, &names)
            .map(drop)
            .map_err(crate::ipc_error::CommandError::into_message)
    }

    /// Writes what is staged here as a tree and removes the index.
    fn into_tree(self, repo: &Path) -> Result<String, String> {
        let tree_out = self.git(repo, &["write-tree"])?;
        let tree = String::from_utf8_lossy(&tree_out).trim().to_string();
        oid("tree id", &tree)?;
        Ok(tree)
    }
}

impl Drop for PrivateIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let mut lock = self.0.clone().into_os_string();
        lock.push(".lock");
        let _ = std::fs::remove_file(PathBuf::from(lock));
    }
}

/// A snapshot commit and the ref that keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkSnapshot {
    pub base_oid: String,
    pub work_ref: String,
    pub work_oid: String,
}

/// Why a path must never be copied into a shared snapshot, or `None`. A name test only: it
/// catches the common credential files, not every secret, so it is a floor under the caller's
/// own care. Template files (`.env.example`) are not secrets.
#[must_use]
pub fn secret_like_reason(path: &str) -> Option<&'static str> {
    let lower = path.replace('\\', "/").to_ascii_lowercase();
    if lower
        .split('/')
        .any(|part| matches!(part, ".ssh" | ".aws" | ".gnupg"))
    {
        return Some("it sits in a credentials directory");
    }
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    let template = [".example", ".sample", ".template", ".dist"]
        .iter()
        .any(|s| name.ends_with(s));
    let by_name = (name.starts_with(".env") && !template)
        || matches!(
            name,
            ".npmrc"
                | ".pypirc"
                | ".netrc"
                | ".pgpass"
                | ".htpasswd"
                | ".git-credentials"
                | "kubeconfig"
        );
    let by_extension = [
        ".pem",
        ".key",
        ".p12",
        ".pfx",
        ".jks",
        ".keystore",
        ".ppk",
        ".kdbx",
        ".tfstate",
        ".tfvars",
    ]
    .iter()
    .any(|s| name.ends_with(s));
    let ssh_key = ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"]
        .iter()
        .any(|s| name.starts_with(s));
    let json_secret = name.ends_with(".json")
        && [
            "credentials",
            "service-account",
            "service_account",
            "serviceaccount",
        ]
        .iter()
        .any(|s| name.starts_with(s));
    let secrets_file = name
        .split('.')
        .next()
        .is_some_and(|stem| matches!(stem, "secret" | "secrets") && name.contains('.'));
    (by_name || by_extension || ssh_key || json_secret || secrets_file)
        .then_some("its name looks like a credential or secret")
}

fn changed_tracked_paths(repo: &Path) -> Result<Vec<String>, String> {
    let out = git_captured(repo, &["diff", "--name-only", "-z", "HEAD"])
        .map_err(crate::ipc_error::CommandError::into_message)?;
    if !out.success {
        return Err(format!(
            "git diff failed: {}",
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(300)
                .collect::<String>()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect())
}

/// Everything a snapshot would copy is vetted before any object is written: the named files
/// must stay inside the worktree, be regular files, not look like secrets, and not be ignored
/// unless `force_ignored`; and the tracked changes plus named files must fit the file and byte
/// bounds. A tracked change to a secret-like file is refused too, since `add -u` would copy it.
/// Forcing never applies to a secret-like name.
fn vet_snapshot_files(repo: &Path, files: &[String], force_ignored: bool) -> Result<(), String> {
    let tracked = changed_tracked_paths(repo)?;
    for path in &tracked {
        if let Some(reason) = secret_like_reason(path) {
            return Err(format!(
                "tracked change {path} is refused: {reason}; commit or revert it, or hand off without include_uncommitted"
            ));
        }
    }
    let mut all: std::collections::BTreeSet<String> = tracked.into_iter().collect();
    for file in files {
        git_cli::sandbox_join_canonical(repo, file)?;
        if let Some(reason) = secret_like_reason(file) {
            return Err(format!(
                "{file} is refused: {reason}, and a secret is never shared in a snapshot"
            ));
        }
        let meta = std::fs::symlink_metadata(repo.join(file))
            .map_err(|e| format!("{file} cannot be read: {e}"))?;
        if meta.is_dir() {
            return Err(format!("{file} is a directory; name the files in it"));
        }
        if !force_ignored {
            let ignored = git_captured(repo, &["check-ignore", "-q", "--", file])
                .map_err(crate::ipc_error::CommandError::into_message)?;
            match ignored.status_code {
                0 => {
                    return Err(format!(
                        "{file} is ignored by the repository's .gitignore, so it is not shared"
                    ))
                }
                1 => {}
                code => return Err(format!("git check-ignore exited {code} for {file}")),
            }
        }
        all.insert(file.clone());
    }
    if all.len() > MAX_SNAPSHOT_FILES {
        return Err(format!(
            "the snapshot would carry {} files, over the limit of {MAX_SNAPSHOT_FILES}",
            all.len()
        ));
    }
    let bytes: u64 = all
        .iter()
        .filter_map(|p| std::fs::symlink_metadata(repo.join(p)).ok())
        .map(|m| m.len())
        .sum();
    if bytes > MAX_SNAPSHOT_BYTES {
        return Err(format!(
            "the snapshot would carry {bytes} bytes, over the limit of {MAX_SNAPSHOT_BYTES}"
        ));
    }
    Ok(())
}

/// Commits the worktree's tracked changes plus `files` on top of HEAD without touching the
/// worktree, its index or its branch: a private index is seeded from HEAD, `add -u` stages the
/// tracked changes, the named files are added, and the tree is committed as a child of HEAD under
/// `refs/waylode/handoffs/<handoff_id>`. The ref is created only if absent, so a reused id fails
/// instead of replacing an earlier snapshot.
///
/// A file that is new and staged but never committed is not tracked at HEAD, so `add -u` misses
/// it; name it in `files`. The files are vetted first by [`vet_snapshot_files`].
///
/// `gate` judges the one command that changes the repository, as it runs: the
/// `update-ref` that makes the reference. Refused, nothing points at the commit.
pub(crate) fn snapshot_work(
    repo: &Path,
    handoff_id: &str,
    files: &[String],
    force_ignored: bool,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), String>,
) -> Result<WorkSnapshot, String> {
    validate_handoff_id(handoff_id)?;
    let base = head_oid(repo)?;
    let reference = work_ref_name(handoff_id);
    validate_ref_name(&reference).map_err(|e| e.message().to_string())?;
    let existing = git_captured(repo, &["show-ref", "--verify", "--quiet", &reference])
        .map_err(crate::ipc_error::CommandError::into_message)?;
    if existing.success {
        return Err(format!(
            "{reference} already exists; a handoff id is used once"
        ));
    }
    vet_snapshot_files(repo, files, force_ignored)?;

    let index = PrivateIndex::new(repo)?;
    index.git(repo, &["read-tree", "HEAD"])?;
    index.git(repo, &["add", "-u"])?;
    if !files.is_empty() {
        let specs: Vec<String> = files.iter().map(|f| format!(":(literal){f}")).collect();
        let mut args: Vec<&str> = vec!["add"];
        if force_ignored {
            args.push("--force");
        }
        args.push("--");
        args.extend(specs.iter().map(String::as_str));
        index.git(repo, &args)?;
    }
    let tree = index.into_tree(repo)?;
    let message = format!("waylode handoff {handoff_id}\n\nWaylode-Handoff: {handoff_id}\n");
    let commit = commit_snapshot_tree(repo, &tree, &base, &message)?;

    let create = create_ref_argv(&reference, &commit);
    gate(&create.line())?;
    let created =
        git_captured(repo, &create.args()).map_err(crate::ipc_error::CommandError::into_message)?;
    if !created.success {
        return Err(format!(
            "cannot create {reference}: {}",
            String::from_utf8_lossy(&created.stderr)
                .chars()
                .take(500)
                .collect::<String>()
        ));
    }
    Ok(WorkSnapshot {
        base_oid: base,
        work_ref: reference,
        work_oid: commit,
    })
}

/// Commits `tree` as a child of `base` under Waylode's own identity, so it needs no `user.name`,
/// signs nothing and runs no commit hook. No ref holds the commit yet.
pub(crate) fn commit_snapshot_tree(
    repo: &Path,
    tree: &str,
    base: &str,
    message: &str,
) -> Result<String, String> {
    let mut commit_args: Vec<&str> = SNAPSHOT_IDENTITY_ARGS.to_vec();
    commit_args.extend(["commit-tree", tree, "-p", base, "-F", "-"]);
    let commit_run = git_captured_with_stdin(repo, &commit_args, message.as_bytes())
        .map_err(crate::ipc_error::CommandError::into_message)?;
    if !commit_run.success {
        return Err(format!(
            "git commit-tree failed: {}",
            String::from_utf8_lossy(&commit_run.stderr)
                .chars()
                .take(500)
                .collect::<String>()
        ));
    }
    let commit = String::from_utf8_lossy(&commit_run.stdout)
        .trim()
        .to_string();
    oid("commit id", &commit)?;
    Ok(commit)
}

/// The arguments that create `reference` at `commit`, and fail when it exists already.
pub(crate) fn create_ref_argv(reference: &str, commit: &str) -> HostCommand {
    HostCommand::git(["update-ref"])
        .reference(reference)
        .oid(commit)
        .oid(absent_oid_for_len(commit.len()))
}

/// Which paths of a worktree [`tree_of_paths`] takes, and how.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PathsToTake {
    /// Files on the disk, taken as they are there.
    pub present: Vec<String>,
    /// Paths that are no file on the disk any more. One that `base` does not
    /// have either is left out, which is not an error.
    pub absent: Vec<String>,
    /// The worktree has a sparse checkout, so a file can be outside of it.
    pub sparse: bool,
}

/// Writes `base` with the worktree's current state of `paths` as a tree, without touching the
/// worktree, its index or its branch. Unlike [`snapshot_work`] it takes exactly the paths it is
/// given and vets nothing: the caller has. A path Git ignores is taken too, so name only paths
/// `git status` listed. A present path Git cannot find fails the whole tree.
pub(crate) fn tree_of_paths(
    worktree: &Path,
    base: &str,
    paths: &PathsToTake,
) -> Result<String, String> {
    let index = PrivateIndex::new(worktree)?;
    index.git(worktree, &["read-tree", base])?;
    // First, so that a file which took the place of a folder can go in.
    if !paths.absent.is_empty() {
        let remove = ["update-index", "--force-remove", "-z", "--stdin"];
        index.git_on_paths(worktree, &remove, &paths.absent)?;
    }
    if !paths.present.is_empty() {
        let mut add = vec!["--literal-pathspecs", "add", "--force"];
        // Git before 2.34 does not know the option, and does not need it.
        if paths.sparse {
            add.push("--sparse");
        }
        add.extend(["--pathspec-from-file=-", "--pathspec-file-nul"]);
        index.git_on_paths(worktree, &add, &paths.present)?;
    }
    index.into_tree(worktree)
}

/// Writes what the index file `index` holds as a tree, through a copy, so the index itself is
/// not touched. Unresolved conflicts have no tree and are an error.
pub(crate) fn tree_of_index(repo: &Path, index: &Path) -> Result<String, String> {
    let copy = PrivateIndex::new(repo)?;
    std::fs::copy(index, &copy.0).map_err(|e| format!("could not read the index: {e}"))?;
    copy.into_tree(repo)
}

/// Drops a handoff ref after a failed post, so no snapshot is kept for a handoff nobody received.
pub fn drop_work_ref(repo: &Path, handoff_id: &str) {
    let _ = git_captured(repo, &["update-ref", "-d", &work_ref_name(handoff_id)]);
}

/// Drops every handoff ref whose snapshot commit is older than `max_age_secs` at `now_unix`:
/// the work was never answered or never closed, and a ref nobody will read only pins objects.
/// A ref whose handoff is still open (`keep_open`: offered, accepted, in progress or blocked)
/// is kept whatever its age. Returns the refs dropped. Runs from the handoff path, so no
/// thread is needed.
pub fn sweep_stale_work_refs(
    repo: &Path,
    now_unix: i64,
    max_age_secs: i64,
    keep_open: &std::collections::BTreeSet<String>,
) -> Result<Vec<String>, String> {
    let listed = git_captured(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(committerdate:unix)",
            REF_PREFIX,
        ],
    )
    .map_err(crate::ipc_error::CommandError::into_message)?;
    let mut dropped = Vec::new();
    for line in String::from_utf8_lossy(&listed.stdout).lines() {
        let Some((reference, stamp)) = line.split_once('\0') else {
            continue;
        };
        let Some(id) = reference.strip_prefix(REF_PREFIX) else {
            continue;
        };
        let Ok(created) = stamp.trim().parse::<i64>() else {
            continue;
        };
        if validate_handoff_id(id).is_ok()
            && !keep_open.contains(id)
            && now_unix.saturating_sub(created) > max_age_secs
        {
            drop_work_ref(repo, id);
            dropped.push(reference.to_string());
        }
    }
    Ok(dropped)
}

/// What the checks on a claimed head found. `commits_ahead` is `rev-list --count base..head`,
/// present whenever `head` descends from `base`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verification {
    pub verified: bool,
    pub reasons: Vec<String>,
    pub commits_ahead: Option<u64>,
}

/// Why a commit id nobody here has is refused, and the way on: the usual cause is work done in
/// another clone, whose branch was pushed and not fetched here.
fn unknown_commit(what: &str, id: &str) -> String {
    format!(
        "{what} {id} names no commit in this repository; it may exist only in another clone or on a remote: fetch the branch that holds it (git fetch <remote> <branch>), then retry"
    )
}

/// Longest [`base_on_remote`] looks. It is a hint beside an answer, not worth waiting for.
const ON_REMOTE_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);

/// Whether a remote-tracking ref of this repository contains `base`, as last fetched: `Some(true)`
/// means another clone can fetch it, `Some(false)` that no fetched remote branch holds it, and
/// `None`, with the reason, that this could not be told, or not in time. It never contacts a
/// remote.
pub fn base_on_remote(repo: &Path, base: &str) -> (Option<bool>, Option<String>) {
    base_on_remote_within(repo, base, ON_REMOTE_BUDGET)
}

fn base_on_remote_within(
    repo: &Path,
    base: &str,
    budget: std::time::Duration,
) -> (Option<bool>, Option<String>) {
    let until = std::time::Instant::now() + budget;
    // Whether git named anything.
    let ask = |args: &[&str]| -> Result<bool, String> {
        let left = until.saturating_duration_since(std::time::Instant::now());
        let late = || "whether a remote branch holds the commit was not told in time".to_string();
        if left.is_zero() {
            return Err(late());
        }
        let ran = git_captured_with_stdin_timeout(repo, args, &[], left).map_err(|e| {
            if std::time::Instant::now() >= until {
                late()
            } else {
                e.into_message()
            }
        })?;
        if ran.success {
            Ok(!ran.stdout.trim_ascii().is_empty())
        } else {
            Err(String::from_utf8_lossy(&ran.stderr)
                .trim()
                .chars()
                .take(200)
                .collect())
        }
    };
    if let Err(why) = oid("base_oid", base) {
        return (None, Some(why));
    }
    let told = ask(&["for-each-ref", "--count=1", "refs/remotes/"]).and_then(|any| {
        if !any {
            return Err("this clone has no remote-tracking branches".into());
        }
        // One walk down from the base, which ends at the first commit no remote branch holds.
        // Asking each branch whether it contains the base walks once per branch.
        ask(&["rev-list", "--max-count=1", base, "--not", "--remotes"]).map(|ahead| !ahead)
    });
    match told {
        Ok(held) => (Some(held), None),
        Err(why) => (None, Some(why)),
    }
}

/// Checks that `head` is a commit in this repository and descends from `base`. A claim that
/// fails a check is `Ok` with `verified: false`; `Err` is a check that could not run, never a
/// pass and never a failed claim.
pub fn verify_descends(repo: &Path, base: &str, head: &str) -> Result<Verification, String> {
    oid("base_oid", base)?;
    oid("head_oid", head)?;
    let ran =
        |e: crate::ipc_error::CommandError| format!("the check could not run: {}", e.message());
    let object = format!("{head}^{{commit}}");
    let exists = git_captured(repo, &["cat-file", "-e", &object]).map_err(ran)?;
    if !exists.success {
        return Ok(Verification {
            verified: false,
            reasons: vec![unknown_commit("head_oid", head)],
            commits_ahead: None,
        });
    }
    // A clone that never had the base cannot say what descends from it. Git answers that with
    // an error, which would read here as a check that broke.
    let base_object = format!("{base}^{{commit}}");
    if !git_captured(repo, &["cat-file", "-e", &base_object])
        .map_err(ran)?
        .success
    {
        return Ok(Verification {
            verified: false,
            reasons: vec![unknown_commit("base_oid", base)],
            commits_ahead: None,
        });
    }
    let ancestry = git_captured(repo, &["merge-base", "--is-ancestor", base, head]).map_err(ran)?;
    match ancestry.status_code {
        0 => {
            let range = format!("{base}..{head}");
            let counted = run_ok(repo, &["rev-list", "--count", &range])?;
            let ahead: u64 = counted
                .parse()
                .map_err(|_| format!("the check could not run: rev-list printed {counted:?}"))?;
            Ok(Verification {
                verified: true,
                reasons: vec![
                    "head_oid exists as a commit".into(),
                    "head_oid descends from base_oid".into(),
                    format!("commits_ahead is {ahead}"),
                ],
                commits_ahead: Some(ahead),
            })
        }
        1 => Ok(Verification {
            verified: false,
            reasons: vec![format!(
                "head_oid {head} does not descend from the handoff's base_oid {base}"
            )],
            commits_ahead: None,
        }),
        code => Err(format!(
            "the check could not run: git merge-base exited {code}: {}",
            String::from_utf8_lossy(&ancestry.stderr)
                .chars()
                .take(300)
                .collect::<String>()
        )),
    }
}

/// Whether a done result may close the handoff. Descent from the base is necessary and, with
/// no commits ahead, not enough: a head equal to the base is the work not done. The one
/// usable exception is a handoff that shared no snapshot (a review or a question, where no
/// commit is the honest outcome), or that is read-only, so that its receiver may make none, answered
/// with evidence. Any other handoff that shared uncommitted work never closes at its own base.
pub fn done_gate(
    check: &Verification,
    had_work_ref: bool,
    read_only: bool,
    has_evidence: bool,
) -> Result<(), String> {
    if !check.verified {
        return Err(check.reasons.join("; "));
    }
    if check.commits_ahead != Some(0) {
        return Ok(());
    }
    if had_work_ref && !read_only {
        return Err(
            "commits_ahead is 0: head_oid is the handoff's base_oid, but the handoff shared uncommitted work, so done needs a commit that carries it"
                .into(),
        );
    }
    if !has_evidence {
        return Err(
            "commits_ahead is 0: head_oid is the handoff's base_oid, so done needs evidence (a test run, a review note) for work that left no commit"
                .into(),
        );
    }
    Ok(())
}

/// Who may answer a stored handoff, and who hears the answer. The addressee may report any
/// status; the delegator may only cancel; anyone else is refused. `from_peer` is self-asserted
/// on this bus, so this stops a wrong or careless peer, not a determined impostor.
///
/// `peers` says which names are one peer's: a handoff may name the callsign or role its worker
/// was launched as, and the worker answers under its peer id.
pub fn authorize_result(
    ask: &AgentBusMessage,
    peers: &[agent_bus::PeerRecord],
    from_peer: &str,
    status: ResultStatus,
) -> Result<String, String> {
    authorize_answer(
        &ask.from_agent,
        ask.to_agent.as_deref(),
        peers,
        from_peer,
        status,
    )
}

/// [`authorize_result`] for the two ends of a handoff, wherever they are recorded.
pub(crate) fn authorize_answer(
    offerer: &str,
    to: Option<&str>,
    peers: &[agent_bus::PeerRecord],
    from_peer: &str,
    status: ResultStatus,
) -> Result<String, String> {
    let from = from_peer.trim();
    if to.is_some_and(|to| agent_bus::identity::acts_for(peers, to, from)) {
        return Ok(offerer.to_string());
    }
    if status == ResultStatus::Cancelled && agent_bus::identity::is_sender(peers, offerer, from) {
        if let Some(worker) = to {
            return Ok(worker.to_string());
        }
        return Ok(from.to_string());
    }
    let note = if status == ResultStatus::Cancelled {
        agent_bus::identity::role_sender_note(peers, offerer, from)
    } else {
        ""
    };
    Err(match to {
        Some(to) => format!(
            "from_peer {from} is not the peer this handoff was addressed to ({to}); only that peer may answer it, and the delegator ({offerer}) may only cancel it. from_peer is self-asserted on this bus, so this guards against mistakes, not impersonation{note}"
        ),
        None => format!(
            "this handoff names no addressee, so only its delegator ({offerer}) may close it, and only as cancelled{note}"
        ),
    })
}

/// Whether the stored handoff body shared a snapshot ref.
#[must_use]
pub fn had_work_ref(body: &str) -> bool {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("work_ref")?.as_str().map(|r| !r.is_empty()))
        .unwrap_or(false)
}

// ── bus ──────────────────────────────────────────────────────────────────────────────

/// Kinds that open a handoff thread.
pub(crate) fn opens(kind: &str) -> bool {
    matches!(kind, "ask" | HANDOFF_KIND)
}

/// Whether a row closes the thread it is on: a reply, an answer, a withdrawal, or a `result`
/// that ends the handoff. A `blocked` result does not: a blocked handoff is still open, and
/// resumes with a progress update.
fn closes(message: &AgentBusMessage) -> bool {
    match message.kind.as_str() {
        "reply" | "answer" | "withdraw" | "withdrawn" => true,
        RESULT_KIND => {
            serde_json::from_str::<Value>(&message.body)
                .ok()
                .and_then(|v| v.get("status")?.as_str().map(str::to_string))
                .as_deref()
                != Some("blocked")
        }
        _ => false,
    }
}

/// A handoff thread with no answer yet, and the message that asked.
#[derive(Debug, Clone)]
pub struct OpenHandoff {
    pub thread_key: String,
    pub ask: AgentBusMessage,
}

impl OpenHandoff {
    /// The id a reply names: the asking message's id, or the `msg-<seq>` form of an id-less row.
    #[must_use]
    pub fn reply_id(&self) -> String {
        self.ask
            .msg_id
            .clone()
            .unwrap_or_else(|| format!("msg-{}", self.ask.seq))
    }

    #[must_use]
    pub fn handoff_id(&self) -> String {
        self.thread_key
            .strip_prefix(THREAD_PREFIX)
            .unwrap_or(&self.thread_key)
            .to_string()
    }

    /// The board task the asking body names, in the form the delegator gave it.
    #[must_use]
    pub fn task_id(&self) -> Option<String> {
        let value: Value = serde_json::from_str(&self.ask.body).ok()?;
        value.get("task_id")?.as_str().map(str::to_string)
    }

    /// The directory the worker runs in, when the asking body names one.
    #[must_use]
    pub fn worktree_path(&self) -> Option<String> {
        let value: Value = serde_json::from_str(&self.ask.body).ok()?;
        value
            .get("worktree_path")?
            .as_str()
            .map(str::to_string)
            .filter(|p| !p.is_empty())
    }
}

/// Handoff threads (key starting `handoff-`) whose last opening message has not been answered,
/// withdrawn or resulted, oldest first.
pub fn open_handoffs(repo_path: &str) -> Result<Vec<OpenHandoff>, String> {
    let page = agent_bus::read_thread_messages(repo_path, None, None, 0)
        .map_err(crate::ipc_error::CommandError::into_message)?;
    let mut open: Vec<OpenHandoff> = Vec::new();
    for message in page.messages {
        let Some(key) = message.thread_key.clone() else {
            continue;
        };
        if !key.starts_with(THREAD_PREFIX) {
            continue;
        }
        if opens(&message.kind) {
            open.retain(|o| o.thread_key != key);
            open.push(OpenHandoff {
                thread_key: key,
                ask: message,
            });
        } else if closes(&message) {
            open.retain(|o| o.thread_key != key);
        }
    }
    // The record is the truth where one exists: a handoff ended without a result row (a person's
    // completion in the UI posts only a `handoff_update`) is not open.
    let ended = agent_bus::ended_handoff_threads(repo_path)
        .map_err(crate::ipc_error::CommandError::into_message)?;
    open.retain(|o| !ended.contains(&o.thread_key));
    Ok(open)
}

/// The row a recorded handoff was offered with, while the bus still has it. It is known by its id,
/// so what anybody posts on the thread afterwards is never taken for it.
pub(crate) fn find_offer_row(
    repo_path: &str,
    handoff_id: &str,
) -> Result<Option<AgentBusMessage>, String> {
    let key = thread_key(handoff_id);
    let page = agent_bus::read_thread_messages(repo_path, Some(&key), None, 0)
        .map_err(crate::ipc_error::CommandError::into_message)?;
    Ok(page
        .messages
        .into_iter()
        .find(|m| m.kind == HANDOFF_KIND && m.msg_id.as_deref() == Some(handoff_id)))
}

/// The newest asking message of a handoff thread, answered or not. Any agent can post one, so for
/// a handoff with a record it decides nothing: a kickoff, which has none, is answered by it.
pub fn find_handoff_message(
    repo_path: &str,
    handoff_id: &str,
) -> Result<Option<AgentBusMessage>, String> {
    let key = thread_key(handoff_id);
    let page = agent_bus::read_thread_messages(repo_path, Some(&key), None, 0)
        .map_err(crate::ipc_error::CommandError::into_message)?;
    Ok(page.messages.into_iter().rev().find(|m| opens(&m.kind)))
}

// ── kickoff spawn ────────────────────────────────────────────────────────────────────

/// Whether a kickoff actually started an agent, shaped from what the spawn reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnReport {
    pub started: bool,
    pub warning: Option<String>,
}

/// The desktop answers a kickoff spawn with a request, not a running process: the terminal tab
/// that spawns it has not answered yet (`spawn_requested`), the main window is still being
/// woken (`queued_for_main_wake`), or the managed launch runs on a worker thread
/// (`launch_scheduled`). Nothing is running for any of them.
const PENDING_SPAWN_OUTCOMES: [&str; 3] = [
    "spawn_requested",
    "queued_for_main_wake",
    "launch_scheduled",
];

/// `started` is true only for an outcome that proves a process is running.
/// `owner_offline_queued` is what the dispatcher returns when no Waylode app answered. It
/// records nothing for later, so no agent is running and no request waits: say that.
#[must_use]
pub fn spawn_report(spawn_requested: bool, delivery_outcome: Option<&str>) -> SpawnReport {
    match (spawn_requested, delivery_outcome) {
        (false, _) | (true, None) => SpawnReport {
            started: false,
            warning: None,
        },
        (true, Some("owner_offline_queued")) => SpawnReport {
            started: false,
            warning: Some(
                "No agent was started: the Waylode app did not answer, and the spawn request is not recorded anywhere, so nothing will start it later. The handoff is on the bus; start the agent yourself, or repeat the kickoff once the app is running."
                    .into(),
            ),
        },
        (true, Some("no_desktop_on_host")) => SpawnReport {
            started: false,
            warning: Some(
                "No agent was started: this is a headless host with no Waylode desktop app to spawn it, and nothing was queued. The handoff is on the bus; start the agent yourself."
                    .into(),
            ),
        },
        (true, Some(pending)) if PENDING_SPAWN_OUTCOMES.contains(&pending) => SpawnReport {
            started: false,
            warning: Some(format!(
                "No agent is running yet ({pending}): the Waylode app accepted the spawn request and will launch it, or may still refuse it. Check waylode_terminal_list or waylode_agent_peers before relying on it."
            )),
        },
        (true, Some(_)) => SpawnReport {
            started: true,
            warning: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`snapshot_work`] under a gate that allows everything.
    fn snapshot(
        repo: &Path,
        id: &str,
        files: &[String],
        force_ignored: bool,
    ) -> Result<WorkSnapshot, String> {
        snapshot_work(repo, id, files, force_ignored, &mut |_| Ok(()))
    }
    use crate::engine::agent_bus::{post_thread_message, MessageOrigin};
    use crate::test_support::git_in;

    fn repo_with_commit() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        git_in(dir.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(dir.path().join("tracked.txt"), "one\n").unwrap();
        std::fs::write(dir.path().join("other.txt"), "other\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-q", "-m", "base"]);
        let path = dir.path().to_string_lossy().into_owned();
        (dir, path)
    }

    fn envelope() -> HandoffEnvelope {
        HandoffEnvelope {
            v: 1,
            handoff_id: "ho-1".into(),
            task_id: Some("task-1".into()),
            title: "Take over the parser".into(),
            from_peer: "claude:a".into(),
            to_peer: Some("agy:b".into()),
            repo_root: "/repo".into(),
            branch: Some("feat/x".into()),
            base_oid: "a".repeat(40),
            work_ref: None,
            work_oid: None,
            files: vec!["src/lib.rs".into()],
            acceptance: vec!["tests pass".into()],
            steps: vec!["run them".into()],
            notes: None,
            authority: None,
            statements: Vec::new(),
        }
    }

    #[test]
    fn a_valid_envelope_round_trips_and_omits_empty_fields() {
        let mut minimal = envelope();
        minimal.task_id = None;
        minimal.to_peer = None;
        minimal.branch = None;
        minimal.files.clear();
        minimal.acceptance.clear();
        minimal.steps.clear();
        let body = minimal.to_body().expect("valid");
        let value: Value = serde_json::from_str(&body).unwrap();
        for key in [
            "task_id",
            "to_peer",
            "branch",
            "work_ref",
            "work_oid",
            "files",
            "acceptance",
            "steps",
            "notes",
        ] {
            assert!(value.get(key).is_none(), "{key} must be omitted: {body}");
        }
        let back: HandoffEnvelope = serde_json::from_str(&body).unwrap();
        assert_eq!(back, minimal);
        // An older writer's body, with none of the optional fields, still reads.
        let older = serde_json::json!({
            "handoff_id": "ho-1", "title": "t", "from_peer": "p", "repo_root": "/r",
            "base_oid": "b".repeat(40),
        });
        let parsed: HandoffEnvelope = serde_json::from_value(older).unwrap();
        assert_eq!(parsed.v, 1);
        parsed.validate().unwrap();
    }

    #[test]
    fn envelopes_with_bad_fields_are_refused() {
        type Mutation = Box<dyn Fn(&mut HandoffEnvelope)>;
        let cases: Vec<(&str, Mutation)> = vec![
            (
                "abbreviated oid",
                Box::new(|e| e.base_oid = "abc123".into()),
            ),
            ("non hex oid", Box::new(|e| e.base_oid = "z".repeat(40))),
            ("version from the future", Box::new(|e| e.v = 2)),
            ("version zero", Box::new(|e| e.v = 0)),
            ("empty title", Box::new(|e| e.title = "  ".into())),
            (
                "control character",
                Box::new(|e| e.title = "a\u{7}b".into()),
            ),
            (
                "too many files",
                Box::new(|e| e.files = vec!["f".into(); MAX_FILES + 1]),
            ),
            (
                "escaping file",
                Box::new(|e| e.files = vec!["../etc/passwd".into()]),
            ),
            (
                "git metadata file",
                Box::new(|e| e.files = vec![".git/config".into()]),
            ),
            (
                "long acceptance",
                Box::new(|e| e.acceptance = vec!["x".repeat(MAX_ACCEPTANCE_BYTES + 1)]),
            ),
            ("bad handoff id", Box::new(|e| e.handoff_id = "a/b".into())),
            (
                "work_ref without oid",
                Box::new(|e| e.work_ref = Some(work_ref_name("ho-1"))),
            ),
            (
                "foreign work_ref",
                Box::new(|e| {
                    e.work_ref = Some("refs/heads/main".into());
                    e.work_oid = Some("c".repeat(40));
                }),
            ),
        ];
        for (name, mutate) in cases {
            let mut e = envelope();
            mutate(&mut e);
            assert!(e.validate().is_err(), "{name} must be refused");
        }
        let mut huge = envelope();
        huge.steps = vec!["q\"".repeat(MAX_STEP_BYTES / 2); MAX_STEPS];
        huge.acceptance = vec!["q\"".repeat(MAX_ACCEPTANCE_BYTES / 2); MAX_ACCEPTANCE];
        let err = huge.to_body().unwrap_err();
        assert!(err.contains("bus limit"), "{err}");
    }

    #[test]
    fn results_refuse_unknown_status_bad_oid_and_done_without_a_head() {
        assert_eq!(ResultStatus::parse("done").unwrap(), ResultStatus::Done);
        assert!(ResultStatus::parse("finished").is_err());
        assert!(ResultStatus::parse("").is_err());
        assert!(serde_json::from_str::<ResultEnvelope>(
            r#"{"handoff_id":"h","status":"finished","summary":"s"}"#
        )
        .is_err());
        let ok = ResultEnvelope {
            v: 1,
            handoff_id: "h".into(),
            status: ResultStatus::Done,
            head_oid: Some("d".repeat(40)),
            branch: None,
            summary: "did it".into(),
            evidence: vec!["cargo test".into()],
            statements: Vec::new(),
        };
        ok.validate().unwrap();
        let mut bad_oid = ok.clone();
        bad_oid.head_oid = Some("d34db33f".into());
        assert!(bad_oid.validate().is_err());
        let mut no_head = ok.clone();
        no_head.head_oid = None;
        assert!(no_head.validate().is_err());
        no_head.status = ResultStatus::Blocked;
        no_head.validate().unwrap();
        let mut empty_summary = ok;
        empty_summary.summary = String::new();
        assert!(empty_summary.validate().is_err());
    }

    #[test]
    fn base_oid_is_read_only_from_a_well_formed_body() {
        let base = "e".repeat(40);
        assert_eq!(
            base_oid_from_body(&format!(r#"{{"base_oid":"{base}","x":1}}"#)),
            Some(base)
        );
        assert_eq!(base_oid_from_body(r#"{"task_id":"t","steps":[]}"#), None);
        assert_eq!(base_oid_from_body(r#"{"base_oid":"abc"}"#), None);
        assert_eq!(base_oid_from_body("not json"), None);
    }

    #[test]
    fn a_snapshot_keeps_work_without_touching_the_worktree_or_index() {
        let (dir, repo) = repo_with_commit();
        let root = dir.path();
        std::fs::write(root.join("tracked.txt"), "one\ntwo\n").unwrap();
        std::fs::write(root.join("new.txt"), "named\n").unwrap();
        std::fs::write(root.join("unnamed.txt"), "left out\n").unwrap();
        std::fs::write(root.join("staged_new.txt"), "staged\n").unwrap();
        git_in(root, &["add", "staged_new.txt"]);
        let status = || run_ok(root, &["status", "--porcelain"]).unwrap();
        let staged = || run_ok(root, &["diff", "--cached", "--name-only"]).unwrap();
        let (status_before, staged_before) = (status(), staged());
        let head_before = head_oid(root).unwrap();

        let snap = snapshot(root, "ho-snap", &["new.txt".to_string()], false).unwrap();
        assert_eq!(snap.base_oid, head_before);
        assert_eq!(snap.work_ref, "refs/waylode/handoffs/ho-snap");
        assert_eq!(
            run_ok(root, &["rev-parse", &snap.work_ref]).unwrap(),
            snap.work_oid
        );
        assert_eq!(
            run_ok(root, &["rev-parse", &format!("{}^", snap.work_oid)]).unwrap(),
            head_before,
            "the snapshot is a child of HEAD"
        );
        let at = |path: &str| run_ok(root, &["show", &format!("{}:{path}", snap.work_oid)]);
        assert_eq!(at("tracked.txt").unwrap(), "one\ntwo");
        assert_eq!(at("new.txt").unwrap(), "named");
        assert!(
            at("unnamed.txt").is_err(),
            "an unnamed untracked file is not captured"
        );
        // Characterization: a file staged as new but never committed is not tracked at HEAD, so
        // add -u misses it unless it is named.
        assert!(at("staged_new.txt").is_err());

        // The sender's worktree, index, branch and stray files are exactly as they were.
        assert_eq!(status(), status_before);
        assert_eq!(staged(), staged_before);
        assert_eq!(head_oid(root).unwrap(), head_before);
        assert_eq!(
            std::fs::read_to_string(root.join("tracked.txt")).unwrap(),
            "one\ntwo\n"
        );
        let leftovers: Vec<_> = std::fs::read_dir(git_cli::resolve_git_dir(root).unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("waylode-handoff-index")
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "the private index is removed: {leftovers:?}"
        );

        // A handoff id is used once.
        let again = snapshot(root, "ho-snap", &[], false).unwrap_err();
        assert!(again.contains("already exists"), "{again}");
        drop_work_ref(root, "ho-snap");
        assert!(run_ok(root, &["rev-parse", "--verify", "--quiet", &snap.work_ref]).is_err());
        let _ = repo;
    }

    #[test]
    fn a_snapshot_refuses_unsafe_file_names_and_an_unborn_branch() {
        let (dir, _repo) = repo_with_commit();
        for bad in ["../outside", "/abs/path", ".git/config"] {
            assert!(
                snapshot(dir.path(), "ho-bad", &[bad.to_string()], false).is_err(),
                "{bad}"
            );
        }
        assert!(run_ok(
            dir.path(),
            &["rev-parse", "--verify", "--quiet", &work_ref_name("ho-bad")]
        )
        .is_err());
        let empty = tempfile::tempdir().unwrap();
        git_in(empty.path(), &["init", "-q", "-b", "main"]);
        let err = snapshot(empty.path(), "ho-none", &[], false).unwrap_err();
        assert!(err.contains("no commit yet"), "{err}");
        assert_eq!(try_head_oid(empty.path()), None);
    }

    #[test]
    fn secret_like_names_are_caught_and_templates_are_not() {
        for secret in [
            ".env",
            "app/.env.production",
            "tls/server.pem",
            "deploy.KEY",
            "home/id_rsa",
            "id_ed25519.pub",
            "config/credentials.json",
            "service-account-prod.json",
            ".npmrc",
            "x/.aws/config",
            "secrets.yaml",
            "terraform.tfstate",
        ] {
            assert!(secret_like_reason(secret).is_some(), "{secret}");
        }
        for fine in [
            ".env.example",
            "src/keyboard.rs",
            "docs/credentials-howto.md",
            "keys.txt",
            "secret_santa.rs",
            "src/lib.rs",
        ] {
            assert!(secret_like_reason(fine).is_none(), "{fine}");
        }
    }

    #[test]
    fn a_snapshot_refuses_secrets_ignored_files_and_oversized_sets_before_writing_anything() {
        let (dir, _repo) = repo_with_commit();
        let root = dir.path();
        std::fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
        git_in(root, &["add", ".gitignore"]);
        git_in(root, &["commit", "-q", "-m", "ignore"]);
        std::fs::write(root.join("ignored.txt"), "x\n").unwrap();
        std::fs::write(root.join("server.pem"), "key\n").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        let try_snapshot = |files: &[&str], force: bool| {
            let owned: Vec<String> = files.iter().map(|f| (*f).to_string()).collect();
            snapshot(root, "ho-vet", &owned, force)
        };
        assert!(try_snapshot(&["server.pem"], true)
            .unwrap_err()
            .contains("secret"));
        assert!(try_snapshot(&["ignored.txt"], false)
            .unwrap_err()
            .contains("ignored"));
        assert!(try_snapshot(&["sub"], false)
            .unwrap_err()
            .contains("directory"));
        assert!(try_snapshot(&["missing.txt"], false).is_err());

        // A tracked secret that was modified is refused too, since add -u would copy it.
        std::fs::write(root.join(".env"), "A=1\n").unwrap();
        git_in(root, &["add", "-f", ".env"]);
        git_in(root, &["commit", "-q", "-m", "tracked env"]);
        std::fs::write(root.join(".env"), "A=2\n").unwrap();
        assert!(try_snapshot(&[], false).unwrap_err().contains(".env"));
        git_in(root, &["checkout", "--", ".env"]);

        // Forcing takes an ignored file that is not a secret.
        let forced = try_snapshot(&["ignored.txt"], true).expect("forced");
        let shown = run_ok(root, &["show", &format!("{}:ignored.txt", forced.work_oid)]);
        assert_eq!(shown.unwrap(), "x");
        drop_work_ref(root, "ho-vet");

        // Bounds on file count and total bytes.
        let many: Vec<String> = (0..=MAX_SNAPSHOT_FILES)
            .map(|i| {
                let name = format!("f{i}.txt");
                std::fs::write(root.join(&name), "x").unwrap();
                name
            })
            .collect();
        let err = snapshot(root, "ho-vet", &many, false).unwrap_err();
        assert!(err.contains("files"), "{err}");
        let big = usize::try_from(MAX_SNAPSHOT_BYTES).unwrap() + 1;
        std::fs::write(root.join("big.bin"), vec![0u8; big]).unwrap();
        let err = snapshot(root, "ho-vet", &["big.bin".to_string()], false).unwrap_err();
        assert!(err.contains("bytes"), "{err}");
        assert!(
            run_ok(root, &["for-each-ref", "refs/waylode/handoffs/"])
                .unwrap()
                .is_empty(),
            "a refused snapshot keeps no ref"
        );
    }

    #[test]
    fn stale_handoff_refs_are_swept_by_age_and_fresh_ones_kept() {
        let (dir, _repo) = repo_with_commit();
        let root = dir.path();
        let snap = snapshot(root, "ho-old", &[], false).unwrap();
        let now = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        )
        .unwrap();
        let day = 24 * 60 * 60;
        let none_open = std::collections::BTreeSet::new();
        let kept =
            sweep_stale_work_refs(root, now + 13 * day, WORK_REF_MAX_AGE_SECS, &none_open).unwrap();
        assert!(kept.is_empty(), "{kept:?}");
        assert!(run_ok(root, &["rev-parse", "--verify", &snap.work_ref]).is_ok());
        let dropped =
            sweep_stale_work_refs(root, now + 15 * day, WORK_REF_MAX_AGE_SECS, &none_open).unwrap();
        assert_eq!(dropped, vec![snap.work_ref.clone()]);
        assert!(run_ok(root, &["rev-parse", "--verify", "--quiet", &snap.work_ref]).is_err());
    }

    #[test]
    fn the_sweep_keeps_the_ref_of_a_handoff_that_is_still_open_whatever_its_age() {
        let (dir, _repo) = repo_with_commit();
        let root = dir.path();
        let open = snapshot(root, "ho-open", &[], false).unwrap();
        let ended = snapshot(root, "ho-ended", &[], false).unwrap();
        let now = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        )
        .unwrap();
        let keep_open: std::collections::BTreeSet<String> = ["ho-open".to_string()].into();
        let dropped = sweep_stale_work_refs(
            root,
            now + 60 * 24 * 60 * 60,
            WORK_REF_MAX_AGE_SECS,
            &keep_open,
        )
        .unwrap();
        assert_eq!(dropped, vec![ended.work_ref.clone()], "{dropped:?}");
        assert!(run_ok(root, &["rev-parse", "--verify", &open.work_ref]).is_ok());
    }

    #[test]
    fn verification_checks_existence_and_ancestry_separately() {
        let (dir, _repo) = repo_with_commit();
        let root = dir.path();
        let base = head_oid(root).unwrap();
        std::fs::write(root.join("tracked.txt"), "child\n").unwrap();
        git_in(root, &["commit", "-q", "-am", "child"]);
        let child = head_oid(root).unwrap();
        git_in(root, &["checkout", "-q", "-b", "side", &base]);
        std::fs::write(root.join("other.txt"), "side\n").unwrap();
        git_in(root, &["commit", "-q", "-am", "side"]);
        let sibling = head_oid(root).unwrap();

        let ok = verify_descends(root, &base, &child).unwrap();
        assert!(ok.verified, "{ok:?}");
        let same = verify_descends(root, &base, &base).unwrap();
        assert!(same.verified, "a commit descends from itself");
        let unrelated = verify_descends(root, &child, &sibling).unwrap();
        assert!(!unrelated.verified);
        assert!(
            unrelated.reasons[0].contains("does not descend"),
            "{unrelated:?}"
        );
        let missing = verify_descends(root, &base, &"9".repeat(40)).unwrap();
        assert!(!missing.verified);
        assert!(missing.reasons[0].contains("no commit"), "{missing:?}");
        assert!(missing.reasons[0].contains("git fetch"), "{missing:?}");
        // A base from another clone is an unmet claim that names the fetch, not a broken check.
        let foreign = verify_descends(root, &"9".repeat(40), &child).unwrap();
        assert!(!foreign.verified);
        assert!(
            foreign.reasons[0].contains("base_oid") && foreign.reasons[0].contains("git fetch"),
            "{foreign:?}"
        );
        // A tree is an object but not a commit.
        let tree = run_ok(root, &["rev-parse", "HEAD^{tree}"]).unwrap();
        assert!(!verify_descends(root, &base, &tree).unwrap().verified);
        // An abbreviation never reaches git.
        assert!(verify_descends(root, &base, &child[..12]).is_err());
    }

    #[test]
    fn a_base_is_on_a_remote_only_as_last_fetched() {
        let (dir, _repo) = repo_with_commit();
        let root = dir.path();
        let base = head_oid(root).unwrap();
        // Without a remote-tracking branch there is nothing to answer from.
        let (known, why) = base_on_remote(root, &base);
        assert_eq!(known, None);
        assert!(why.unwrap().contains("no remote-tracking"));

        git_in(root, &["update-ref", "refs/remotes/origin/main", &base]);
        assert_eq!(base_on_remote(root, &base), (Some(true), None));
        std::fs::write(root.join("tracked.txt"), "not pushed\n").unwrap();
        git_in(root, &["commit", "-q", "-am", "local only"]);
        let local = head_oid(root).unwrap();
        assert_eq!(base_on_remote(root, &local), (Some(false), None));
        // A remote branch further on holds it too.
        git_in(root, &["update-ref", "refs/remotes/origin/ahead", &local]);
        git_in(root, &["update-ref", "-d", "refs/remotes/origin/main"]);
        assert_eq!(base_on_remote(root, &base), (Some(true), None));

        // Not told in time is neither answer.
        let (late, why) = base_on_remote_within(root, &base, std::time::Duration::ZERO);
        assert_eq!(late, None);
        assert!(why.unwrap().contains("in time"));

        let (unknown, why) = base_on_remote(root, &"9".repeat(40));
        assert_eq!(unknown, None);
        assert!(why.is_some());
    }

    #[test]
    fn only_unanswered_handoff_threads_are_open() {
        let (_dir, repo) = repo_with_commit();
        let post = |thread: &str, kind: &str, from: &str, to: &str| {
            post_thread_message(
                &repo,
                MessageOrigin::Agent,
                from,
                Some(to),
                Some(thread),
                kind,
                r#"{"task_id":"t-1","worktree_path":"/w"}"#,
                None,
            )
            .unwrap()
        };
        post("handoff-open", "ask", "boss", "worker");
        post("handoff-replied", "ask", "boss", "worker");
        post("handoff-replied", "reply", "worker", "boss");
        post("handoff-resulted", "handoff", "boss", "worker");
        post("handoff-resulted", "result", "worker", "boss");
        post("handoff-withdrawn", "ask", "boss", "worker");
        post("handoff-withdrawn", "withdrawn", "boss", "worker");
        post("plain-thread", "ask", "boss", "worker");
        post("handoff-reopened", "ask", "boss", "worker");
        post("handoff-reopened", "result", "worker", "boss");
        post("handoff-reopened", "ask", "boss", "worker");

        let open: Vec<String> = open_handoffs(&repo)
            .unwrap()
            .into_iter()
            .map(|o| o.thread_key)
            .collect();
        assert_eq!(open, vec!["handoff-open", "handoff-reopened"]);
        let first = &open_handoffs(&repo).unwrap()[0];
        assert_eq!(first.task_id().as_deref(), Some("t-1"));
        assert_eq!(first.worktree_path().as_deref(), Some("/w"));
        assert_eq!(first.handoff_id(), "open");
        assert!(find_handoff_message(&repo, "resulted").unwrap().is_some());
        assert!(find_handoff_message(&repo, "nothing").unwrap().is_none());
    }

    #[test]
    fn an_offline_owner_is_reported_as_not_started() {
        let offline = spawn_report(true, Some("owner_offline_queued"));
        assert!(!offline.started);
        assert!(offline.warning.unwrap().contains("No agent was started"));
        let headless = spawn_report(true, Some("no_desktop_on_host"));
        assert!(!headless.started);
        assert!(headless.warning.unwrap().contains("headless host"));
        assert_eq!(
            spawn_report(true, Some("woken_immediately")),
            SpawnReport {
                started: true,
                warning: None
            }
        );
        assert_eq!(
            spawn_report(false, None),
            SpawnReport {
                started: false,
                warning: None
            }
        );
        assert!(!spawn_report(true, None).started);
    }
}
