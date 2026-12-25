// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pure local git/bundle/scratch-fetch and quarantine review primitives for `runner/`.
//!
//! Self-contained Primary implementation with zero edition feature-gating
//! or account checks. Every git invocation runs with `core.hooksPath` disabled
//! ([`hardened`]), and every unpublished blob is scanned via `dc_redact` before
//! anything touches the network.

use crate::engine::git_cli::{
    git_bytes_capped, git_text, git_text_capped, git_with_index, git_with_stdin, git_with_timeout,
    validate_repo,
};
use crate::engine::git_writer::{
    absent_oid_for_len, repo_mutation_lock, validate_ref_name, validate_short_ref_name,
};
use crate::harness::{GateArgv, HostCommand};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::PoisonError;
use std::time::Duration;

pub const FORMAT_VERSION: u32 = 1;
const MAX_OBJECTS: usize = 200_000;
const MAX_SCAN_BLOBS: usize = 20_000;
const MAX_SCAN_BLOB_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SCAN_TOTAL_BYTES: u64 = 40 * 1024 * 1024;
const MAX_BUNDLE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const RAW_CAP: usize = 4 * 1024 * 1024;
/// The most of a brought-back patch a review carries.
const REVIEW_DIFF_CAP: usize = 256 * 1024;
const MAX_REVIEW_SECRETS: usize = 100;
const NAMED: usize = 10;
const BUNDLE_TIMEOUT: Duration = Duration::from_secs(600);
/// `<prefix><id>/<lane>`: one brought-back tip, waiting to be reviewed.
const QUARANTINE_PREFIX: &str = "refs/gitpulse/quarantine-runner/";
/// `<prefix><id>`: a blob, the [`QuarantineRecord`] of that tip.
const QUARANTINE_META_PREFIX: &str = "refs/gitpulse/quarantine-runner-meta/";
/// Where work was put before entries had an id and a record:
/// `<prefix>runners/<alias>/<session>`. Nothing is written here any more.
const LEGACY_QUARANTINE_PREFIX: &str = "refs/gitpulse/quarantine/";
const LEGACY_QUARANTINE_LANES: &str = "refs/gitpulse/quarantine/runners/";

#[cfg(windows)]
const NO_HOOKS: &str = "core.hooksPath=NUL";
#[cfg(not(windows))]
const NO_HOOKS: &str = "core.hooksPath=/dev/null";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub format_version: u32,
    pub source_repo_fingerprint: String,
    pub lane: String,
    pub base_oid: String,
    pub tip_oid: String,
    pub created_at: String,
    pub files_changed: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReviewedFile {
    pub path: String,
    pub status: String,
    pub old_mode: String,
    pub new_mode: String,
}

/// Something in brought-back work that looks like a secret. Names the place,
/// never the text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RunnerSecretFinding {
    pub path: String,
    /// `None` when the file's own name is the finding.
    pub line: Option<u32>,
    pub reason: String,
}

/// Brought-back work that was neither accepted nor discarded yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RunnerQuarantineEntry {
    pub id: String,
    pub lane: String,
    pub quarantine_ref: String,
    pub tip_oid: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RunnerQuarantineAccepted {
    pub branch: String,
    pub after_oid: String,
    pub created: bool,
}

/// What an entry's metadata blob holds.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct QuarantineRecord {
    manifest: SnapshotManifest,
    diverged: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct SnapshotReview {
    pub id: String,
    pub lane: String,
    pub quarantine_ref: String,
    pub manifest: SnapshotManifest,
    pub merge_base: String,
    pub files: Vec<ReviewedFile>,
    pub files_total: usize,
    pub files_truncated: bool,
    pub diff: String,
    pub diff_truncated: bool,
    pub secrets: Vec<RunnerSecretFinding>,
    /// What the secret scan did not cover, when it did not cover everything.
    pub secrets_scan_incomplete: Option<String>,
    /// Whether the runner rewrote the commit the session started from.
    pub diverged: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalBundleError {
    SecretsFound(String),
    SnapshotRefused(String),
    Declined(String),
    Command(CommandError),
}

impl LocalBundleError {
    pub fn message(&self) -> &str {
        match self {
            Self::SecretsFound(msg) | Self::SnapshotRefused(msg) | Self::Declined(msg) => msg,
            Self::Command(err) => err.message(),
        }
    }

    pub fn into_command_error(self) -> CommandError {
        match self {
            Self::SecretsFound(msg) | Self::SnapshotRefused(msg) | Self::Declined(msg) => {
                CommandError::plain(msg)
            }
            Self::Command(err) => err,
        }
    }
}

impl fmt::Display for LocalBundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for LocalBundleError {}

fn snapshot_refused(message: impl Into<String>) -> LocalBundleError {
    LocalBundleError::SnapshotRefused(message.into())
}

fn git_failed(error: CommandError) -> LocalBundleError {
    snapshot_refused(format!("git refused: {}", error.into_message()))
}

pub(crate) fn hardened<'a>(args: &'a [&'a str]) -> Vec<&'a str> {
    let mut out = Vec::with_capacity(args.len() + 2);
    out.push("-c");
    out.push(NO_HOOKS);
    out.extend_from_slice(args);
    out
}

pub(crate) fn git_out(repo: &Path, args: &[&str]) -> Result<String, CommandError> {
    git_text(repo, &hardened(args))
}

pub(crate) fn is_hex_oid(text: &str) -> bool {
    let len = text.len();
    (len == 40 || len == 64) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn validate_lane(repo: &Path, lane: &str) -> Result<(), CommandError> {
    if lane.is_empty()
        || lane.starts_with('/')
        || lane.ends_with('/')
        || lane.contains("//")
        || lane.contains("..")
    {
        return Err(CommandError::plain("Invalid snapshot lane name."));
    }
    let full = format!("{QUARANTINE_PREFIX}probe/{lane}");
    validate_ref_name(&full)?;
    let _ = repo;
    Ok(())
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

/// A private temporary directory, removed when dropped.
pub struct Scratch {
    path: PathBuf,
}

impl Scratch {
    pub fn new() -> Result<Self, LocalBundleError> {
        let mut random = [0u8; 8];
        getrandom::fill(&mut random)
            .map_err(|_| snapshot_refused("no randomness for a temp folder"))?;
        let path = std::env::temp_dir().join(format!("gitpulse-snap-{}", hex_encode(&random)));
        let made = std::fs::create_dir(&path);
        #[cfg(unix)]
        let made = made.and_then(|()| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
        });
        made.map_err(|_| snapshot_refused("could not make a private temp folder"))?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub fn repo_key(repo: &Path) -> Result<String, LocalBundleError> {
    let roots = git_out(repo, &["rev-list", "--max-parents=0", "HEAD"])
        .map_err(|_| snapshot_refused("This repository has no commits yet."))?;
    let mut roots: Vec<&str> = roots.lines().map(str::trim).collect();
    roots.sort_unstable();
    match roots.first() {
        Some(root) if is_hex_oid(root) => Ok((*root).to_string()),
        _ => Err(snapshot_refused("This repository has no root commit.")),
    }
}

pub struct Built {
    #[allow(dead_code)]
    pub scratch: Scratch,
    pub bundle: PathBuf,
    #[allow(dead_code)]
    pub manifest: SnapshotManifest,
    pub commit: String,
}

pub fn remote_tips(repo: &Path) -> Result<Vec<String>, LocalBundleError> {
    let out = git_out(
        repo,
        &["for-each-ref", "--format=%(objectname)", "refs/remotes"],
    )
    .map_err(git_failed)?;
    let tips: BTreeSet<&str> = out
        .lines()
        .map(str::trim)
        .filter(|l| is_hex_oid(l))
        .collect();
    Ok(tips.into_iter().map(str::to_string).collect())
}

fn nul_split(bytes: &[u8]) -> Vec<&[u8]> {
    let mut parts: Vec<&[u8]> = bytes.split(|b| *b == 0).collect();
    if parts.last().is_some_and(|last| last.is_empty()) {
        parts.pop();
    }
    parts
}

fn apply_worktreeinclude(repo: &Path, index: &Path, head: &str) -> Result<(), LocalBundleError> {
    let list = repo.join(".worktreeinclude");
    match std::fs::symlink_metadata(&list) {
        Err(_) => return Ok(()),
        Ok(meta) if !meta.is_file() => return Ok(()),
        Ok(_) => {}
    }
    let listed = git_with_index(
        repo,
        index,
        &hardened(&[
            "ls-files",
            "-z",
            "-c",
            "-i",
            "--exclude-from=.worktreeinclude",
        ]),
        b"",
    )
    .map_err(git_failed)?;
    let paths = nul_split(&listed);
    if paths.is_empty() {
        return Ok(());
    }
    let wanted: BTreeSet<&[u8]> = paths.iter().copied().collect();
    let tree = git_with_index(repo, index, &hardened(&["ls-tree", "-r", "-z", head]), b"")
        .map_err(git_failed)?;
    let mut in_head: BTreeMap<&[u8], (&[u8], &[u8])> = BTreeMap::new();
    for entry in nul_split(&tree) {
        let Some(tab) = entry.iter().position(|b| *b == b'\t') else {
            continue;
        };
        let (meta, path) = (&entry[..tab], &entry[tab + 1..]);
        let mut fields = meta.split(|b| *b == b' ');
        if let (Some(mode), Some(_kind), Some(oid)) = (fields.next(), fields.next(), fields.next())
        {
            if wanted.contains(path) {
                in_head.insert(path, (mode, oid));
            }
        }
    }
    let zero = "0".repeat(head.len());
    let mut info = Vec::new();
    for path in &paths {
        match in_head.get(path) {
            Some((mode, oid)) => {
                info.extend_from_slice(mode);
                info.push(b' ');
                info.extend_from_slice(oid);
            }
            None => {
                info.extend_from_slice(b"0 ");
                info.extend_from_slice(zero.as_bytes());
            }
        }
        info.push(b'\t');
        info.extend_from_slice(path);
        info.push(0);
    }
    git_with_index(
        repo,
        index,
        &hardened(&["update-index", "-z", "--index-info"]),
        &info,
    )
    .map_err(git_failed)?;
    Ok(())
}

/// The suffixes after `.env` that mark a template people commit on purpose:
/// `.env.example`, `.env.sample` and `.env.template` (and, the same way,
/// `.env.local.example`). Any other `.env.<anything>` is a real environment file.
const ENV_TEMPLATE_SUFFIXES: [&[u8]; 3] = [b".example", b".sample", b".template"];

/// Whether one path component names an environment file: `.env`, or `.env.`
/// followed by anything that is not a template suffix. Case-insensitive, because
/// the folders people work in on macOS and Windows are.
fn is_env_name(component: &[u8]) -> bool {
    let name = component.to_ascii_lowercase();
    if name == b".env" {
        return true;
    }
    if !name.starts_with(b".env.") {
        return false;
    }
    !ENV_TEMPLATE_SUFFIXES
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

/// The paths among `paths` that have an environment-file name in any component,
/// so `.env`, `app/.env.local` and `.env.d/settings` all count. Control
/// characters are shown as `?`.
fn env_named<'a>(paths: impl Iterator<Item = &'a [u8]>) -> Vec<String> {
    paths
        .filter(|path| path.split(|b| *b == b'/').any(is_env_name))
        .map(|path| {
            String::from_utf8_lossy(path)
                .chars()
                .map(|c| if c.is_control() { '?' } else { c })
                .collect()
        })
        .collect()
}

fn refuse_env_named(found: &[String]) -> LocalBundleError {
    snapshot_refused(format!(
        "Nothing was sent. The snapshot would carry environment files, which are never sent \
         to a runner: {}. Remove them from the repository (git rm --cached), or rename a \
         template to .env.example. A file deleted again in a later unpushed commit is still \
         in that commit's history.",
        name_list(found)
    ))
}

/// Refuses a snapshot whose index holds an environment file, by name, whatever
/// `.gitignore` or `.worktreeinclude` says. A file the repository ignores is not
/// in the index and stays on this machine; one that is tracked or force-added is
/// in it, and ships unless this refuses. Nothing has been built when it does.
/// (`check_for_secrets` does the same for the unpublished history.)
fn refuse_env_files(repo: &Path, index: &Path) -> Result<(), LocalBundleError> {
    let listed = git_with_index(repo, index, &hardened(&["ls-files", "-z", "-c"]), b"")
        .map_err(git_failed)?;
    let found = env_named(nul_split(&listed).into_iter());
    if found.is_empty() {
        Ok(())
    } else {
        Err(refuse_env_named(&found))
    }
}

fn unpublished_objects(
    repo: &Path,
    commit: &str,
    remotes: &[String],
) -> Result<Vec<(String, String)>, LocalBundleError> {
    let mut input = format!("{commit}\n");
    for tip in remotes {
        input.push_str(&format!("^{tip}\n"));
    }
    let out = git_with_stdin(
        repo,
        &hardened(&["rev-list", "--objects", "--stdin"]),
        input.as_bytes(),
    )
    .map_err(git_failed)?;
    let text = String::from_utf8_lossy(&out);
    let mut objects = Vec::new();
    for line in text.lines() {
        let (oid, path) = line.split_once(' ').unwrap_or((line, ""));
        if !is_hex_oid(oid) {
            continue;
        }
        if objects.len() >= MAX_OBJECTS {
            return Err(LocalBundleError::SecretsFound(
                "This snapshot carries too many objects to check for secrets, so it was not sent."
                    .to_string(),
            ));
        }
        objects.push((oid.to_string(), path.to_string()));
    }
    Ok(objects)
}

fn looks_like_secret(line: &str) -> bool {
    if line.is_empty() {
        return false;
    }
    if dc_redact::contains_secret(line) {
        return true;
    }
    // PEM private key header fallback.
    line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----")
}

/// What [`scan_blobs`] saw.
#[derive(Default)]
struct BlobScan {
    /// `(name, line)` of each line that looks like a credential.
    findings: Vec<(String, u32)>,
    unreadable: Vec<String>,
    /// Over the scan's limits: no content was read.
    too_much: bool,
}

/// Reads every blob among `objects` and looks for credentials with `dc_redact`.
fn scan_blobs(repo: &Path, objects: &[(String, String)]) -> Result<BlobScan, LocalBundleError> {
    let mut ids = String::new();
    for (oid, _) in objects {
        ids.push_str(oid);
        ids.push('\n');
    }
    let checked = git_with_stdin(
        repo,
        &hardened(&[
            "cat-file",
            "--batch-check=%(objectname) %(objecttype) %(objectsize)",
        ]),
        ids.as_bytes(),
    )
    .map_err(git_failed)?;
    let paths: BTreeMap<&str, &str> = objects
        .iter()
        .map(|(o, p)| (o.as_str(), p.as_str()))
        .collect();
    let mut unreadable: Vec<String> = Vec::new();
    let mut blobs: Vec<(&str, u64)> = Vec::new();
    let checked_text = String::from_utf8_lossy(&checked);
    for line in checked_text.lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        let (oid, kind, size) = match fields.as_slice() {
            [oid, kind, size] => (*oid, *kind, *size),
            _ => {
                let oid = fields.first().copied().unwrap_or("");
                unreadable.push(paths.get(oid).copied().unwrap_or(oid).to_string());
                continue;
            }
        };
        if kind != "blob" {
            continue;
        }
        let name = paths.get(oid).copied().unwrap_or(oid);
        match size.parse::<u64>() {
            Ok(size) if size <= MAX_SCAN_BLOB_BYTES => blobs.push((oid, size)),
            _ => unreadable.push(format!("{name} (too large to check)")),
        }
    }
    let mut total = 0u64;
    for (_, size) in &blobs {
        total = total.saturating_add(*size);
    }
    if blobs.len() > MAX_SCAN_BLOBS || total > MAX_SCAN_TOTAL_BYTES {
        return Ok(BlobScan {
            too_much: true,
            ..BlobScan::default()
        });
    }
    let mut findings: Vec<(String, u32)> = Vec::new();
    if !blobs.is_empty() {
        let mut want = String::new();
        for (oid, _) in &blobs {
            want.push_str(oid);
            want.push('\n');
        }
        let batch = git_with_stdin(repo, &hardened(&["cat-file", "--batch"]), want.as_bytes())
            .map_err(git_failed)?;
        let mut at = 0usize;
        for (oid, size) in &blobs {
            let name = paths.get(oid).copied().unwrap_or(oid);
            let header_end = batch[at..].iter().position(|b| *b == b'\n').map(|n| at + n);
            let Some(header_end) = header_end else {
                unreadable.push(format!("{name} (unreadable)"));
                break;
            };
            let header = String::from_utf8_lossy(&batch[at..header_end]).into_owned();
            let start = header_end + 1;
            let end = start + *size as usize;
            let well_formed = header.starts_with(oid) && header.ends_with(&format!(" {size}"));
            if !well_formed || end > batch.len() {
                unreadable.push(format!("{name} (unreadable)"));
                break;
            }
            let text = String::from_utf8_lossy(&batch[start..end]);
            for (n, line) in text.lines().enumerate() {
                if looks_like_secret(line) {
                    let line_no = u32::try_from(n + 1).unwrap_or(u32::MAX);
                    findings.push((name.to_string(), line_no));
                }
            }
            at = end + 1;
        }
    }
    Ok(BlobScan {
        findings,
        unreadable,
        too_much: false,
    })
}

/// Scans every unpublished blob using `dc_redact`, failing closed on findings or unreadable objects.
pub fn check_for_secrets(
    repo: &Path,
    commit: &str,
    remotes: &[String],
) -> Result<(), LocalBundleError> {
    let objects = unpublished_objects(repo, commit, remotes)?;
    if objects.is_empty() {
        return Ok(());
    }
    // The bundle carries every unpublished commit, so a name that was added in
    // one and removed in the next still ships in the history.
    let in_history = env_named(objects.iter().map(|(_, path)| path.as_bytes()));
    if !in_history.is_empty() {
        let mut found = in_history;
        found.sort();
        found.dedup();
        return Err(refuse_env_named(&found));
    }
    let BlobScan {
        findings,
        unreadable,
        too_much,
    } = scan_blobs(repo, &objects)?;
    if too_much {
        return Err(LocalBundleError::SecretsFound(
            "This snapshot carries too much new content to check for secrets, so it was not sent."
                .to_string(),
        ));
    }
    let findings: Vec<String> = findings
        .into_iter()
        .map(|(name, line)| format!("{name} (line {line}, credential)"))
        .collect();
    if findings.is_empty() && unreadable.is_empty() {
        return Ok(());
    }
    let mut parts: Vec<String> = Vec::new();
    if !findings.is_empty() {
        parts.push(format!(
            "looks like a credential in: {}",
            name_list(&findings)
        ));
    }
    if !unreadable.is_empty() {
        parts.push(format!("could not be checked: {}", name_list(&unreadable)));
    }
    Err(LocalBundleError::SecretsFound(format!(
        "Nothing was sent. The snapshot {}.",
        parts.join("; and ")
    )))
}

fn name_list(items: &[String]) -> String {
    let shown: Vec<&str> = items.iter().take(NAMED).map(String::as_str).collect();
    let more = items.len().saturating_sub(NAMED);
    let mut text = shown.join(", ");
    if more > 0 {
        text.push_str(&format!(" and {more} more"));
    }
    text
}

fn choose_base(repo: &Path, head: &str, remotes: &[String]) -> Result<String, LocalBundleError> {
    if remotes.is_empty() {
        return Ok(head.to_string());
    }
    let mut input = format!("{head}\n");
    for tip in remotes {
        input.push_str(&format!("^{tip}\n"));
    }
    let listing = git_with_stdin(
        repo,
        &hardened(&["rev-list", "--boundary", "--stdin"]),
        input.as_bytes(),
    )
    .map_err(git_failed)?;
    let listing = String::from_utf8_lossy(&listing);
    let boundary: Vec<&str> = listing
        .lines()
        .filter_map(|line| line.strip_prefix('-'))
        .map(str::trim)
        .filter(|oid| is_hex_oid(oid))
        .collect();
    if boundary.is_empty() {
        return Ok(head.to_string());
    }
    let mut ids = String::new();
    for oid in &boundary {
        ids.push_str(oid);
        ids.push('\n');
    }
    let dated = git_with_stdin(
        repo,
        &hardened(&["log", "--no-walk=unsorted", "--format=%ct %H", "--stdin"]),
        ids.as_bytes(),
    )
    .map_err(git_failed)?;
    let dated = String::from_utf8_lossy(&dated);
    let mut best: Option<(i64, &str)> = None;
    for line in dated.lines() {
        let Some((time, oid)) = line.split_once(' ') else {
            continue;
        };
        let (Ok(time), true) = (time.parse::<i64>(), is_hex_oid(oid)) else {
            continue;
        };
        let better = match best {
            None => true,
            Some((t, o)) => time > t || (time == t && oid < o),
        };
        if better {
            best = Some((time, oid));
        }
    }
    best.map(|(_, oid)| oid.to_string())
        .ok_or_else(|| snapshot_refused("git did not describe the base commit"))
}

fn read_manifest(bundle: &Path) -> Result<SnapshotManifest, LocalBundleError> {
    let mut path = bundle.to_path_buf().into_os_string();
    path.push(".manifest.json");
    let manifest_path = PathBuf::from(path);
    let meta = std::fs::symlink_metadata(&manifest_path)
        .map_err(|_| snapshot_refused("Missing snapshot manifest."))?;
    if !meta.is_file() || meta.len() > MAX_MANIFEST_BYTES {
        return Err(snapshot_refused("Snapshot manifest is invalid."));
    }
    let bytes =
        std::fs::read(&manifest_path).map_err(|_| snapshot_refused("Cannot read manifest."))?;
    serde_json::from_slice(&bytes).map_err(|_| snapshot_refused("Invalid snapshot manifest JSON."))
}

fn parse_raw_diff_z(bytes: &[u8]) -> Vec<ReviewedFile> {
    let fields = nul_split(bytes);
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < fields.len() {
        let header = String::from_utf8_lossy(fields[i]);
        if !header.starts_with(':') {
            i += 1;
            continue;
        }
        let mut cols = header.trim_start_matches(':').split_whitespace();
        let old_mode = cols.next().unwrap_or("000000").to_string();
        let new_mode = cols.next().unwrap_or("000000").to_string();
        let _old_oid = cols.next();
        let _new_oid = cols.next();
        let status = cols.next().unwrap_or("M").to_string();
        let path = String::from_utf8_lossy(fields[i + 1]).into_owned();
        if status.starts_with('R') || status.starts_with('C') {
            let new_path = fields
                .get(i + 2)
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or(path);
            out.push(ReviewedFile {
                path: new_path,
                status,
                old_mode,
                new_mode,
            });
            i += 3;
        } else {
            out.push(ReviewedFile {
                path,
                status,
                old_mode,
                new_mode,
            });
            i += 2;
        }
    }
    out
}

/// Looks for secrets in what `tip` adds to `base`. Never refuses: the work is
/// already here, so what was found, and what could not be looked at, is told.
fn scan_inbound(repo: &Path, tip: &str, base: &str) -> (Vec<RunnerSecretFinding>, Option<String>) {
    const TOO_MUCH: &str = "there is too much new content to check for secrets";
    let scanned = unpublished_objects(repo, tip, &[base.to_string()]).and_then(|objects| {
        let mut env_files = env_named(objects.iter().map(|(_, path)| path.as_bytes()));
        env_files.sort();
        env_files.dedup();
        Ok((env_files, scan_blobs(repo, &objects)?))
    });
    let (env_files, scan) = match scanned {
        Ok(scanned) => scanned,
        Err(LocalBundleError::SecretsFound(_)) => return (Vec::new(), Some(TOO_MUCH.to_string())),
        Err(error) => return (Vec::new(), Some(error.message().to_string())),
    };
    let mut found: Vec<RunnerSecretFinding> = env_files
        .into_iter()
        .map(|path| RunnerSecretFinding {
            path,
            line: None,
            reason: "environment file".to_string(),
        })
        .collect();
    found.extend(
        scan.findings
            .into_iter()
            .map(|(path, line)| RunnerSecretFinding {
                path,
                line: Some(line),
                reason: "looks like a credential".to_string(),
            }),
    );
    let mut notes: Vec<String> = Vec::new();
    if scan.too_much {
        notes.push(TOO_MUCH.to_string());
    }
    if !scan.unreadable.is_empty() {
        notes.push(format!(
            "could not be checked: {}",
            name_list(&scan.unreadable)
        ));
    }
    if found.len() > MAX_REVIEW_SECRETS {
        notes.push(format!(
            "{} more findings are not listed",
            found.len() - MAX_REVIEW_SECRETS
        ));
        found.truncate(MAX_REVIEW_SECRETS);
    }
    (found, (!notes.is_empty()).then(|| notes.join("; ")))
}

/// Whether `id` has the form [`next_quarantine_id`] gives: `<hex>-<hex>`.
pub(crate) fn is_quarantine_id(id: &str) -> bool {
    let hex = |part: &str| {
        (1..=20).contains(&part.len())
            && part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    id.split_once('-')
        .is_some_and(|(time, random)| hex(time) && hex(random))
}

/// The time first, so ids sort by when the work came back.
fn next_quarantine_id() -> Result<String, LocalBundleError> {
    let mut random = [0u8; 6];
    getrandom::fill(&mut random)
        .map_err(|_| snapshot_refused("no randomness for a quarantine id"))?;
    Ok(format!(
        "{:x}-{}",
        crate::ledger::ids::now_millis(),
        hex_encode(&random)
    ))
}

/// Every entry waiting for a review, the newest first and then the ones from
/// before entries had an id. Such an entry's lane is its id.
fn entries_in(repo: &Path) -> Result<Vec<RunnerQuarantineEntry>, LocalBundleError> {
    let listed = git_out(
        repo,
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            QUARANTINE_PREFIX,
            LEGACY_QUARANTINE_LANES,
        ],
    )
    .map_err(git_failed)?;
    let mut entries: Vec<RunnerQuarantineEntry> = listed
        .lines()
        .filter_map(|line| {
            let (oid, name) = line.trim().split_once(' ')?;
            let (id, lane) = match name.strip_prefix(QUARANTINE_PREFIX) {
                Some(rest) => rest
                    .split_once('/')
                    .filter(|(id, _)| is_quarantine_id(id))?,
                None => {
                    let lane = name.strip_prefix(LEGACY_QUARANTINE_PREFIX)?;
                    (lane, lane)
                }
            };
            is_hex_oid(oid).then(|| RunnerQuarantineEntry {
                id: id.to_string(),
                lane: lane.to_string(),
                quarantine_ref: name.to_string(),
                tip_oid: oid.to_string(),
            })
        })
        .collect();
    entries.sort_by(|a, b| (is_quarantine_id(&b.id), &b.id).cmp(&(is_quarantine_id(&a.id), &a.id)));
    Ok(entries)
}

/// The entry `id` names. The id is only compared with the ones listed, so it
/// never becomes part of a ref name.
fn entry_in(repo: &Path, id: &str) -> Result<RunnerQuarantineEntry, LocalBundleError> {
    entries_in(repo)?
        .into_iter()
        .find(|entry| entry.id == id)
        .ok_or_else(|| {
            snapshot_refused(
                "That work is not in quarantine any more. It was accepted or discarded already.",
            )
        })
}

/// The ref and object id of an entry's record, when it has one.
fn record_ref(
    repo: &Path,
    entry: &RunnerQuarantineEntry,
) -> Result<Option<(String, String)>, LocalBundleError> {
    if !is_quarantine_id(&entry.id) {
        return Ok(None);
    }
    let name = format!("{QUARANTINE_META_PREFIX}{}", entry.id);
    let listed = git_out(repo, &["for-each-ref", "--format=%(objectname)", &name])
        .map_err(git_failed)?
        .trim()
        .to_string();
    Ok(is_hex_oid(&listed).then_some((name, listed)))
}

fn read_record(
    repo: &Path,
    entry: &RunnerQuarantineEntry,
) -> Result<Option<QuarantineRecord>, LocalBundleError> {
    let Some((_, blob)) = record_ref(repo, entry)? else {
        return Ok(None);
    };
    let (bytes, cut) = git_bytes_capped(
        repo,
        &hardened(&["cat-file", "blob", &blob]),
        MAX_MANIFEST_BYTES as usize,
    )
    .map_err(git_failed)?;
    let record: Option<QuarantineRecord> = match cut {
        None => serde_json::from_slice(&bytes).ok(),
        Some(_) => None,
    };
    record
        .filter(|r| is_hex_oid(&r.manifest.base_oid) && r.manifest.tip_oid == entry.tip_oid)
        .map(Some)
        .ok_or_else(|| {
            snapshot_refused(format!(
                "The record of this work is unreadable. The work itself is still in {}.",
                entry.quarantine_ref
            ))
        })
}

/// A record for an entry that has none: its base is the newest commit it
/// shares with a branch, a remote branch or a tag here.
fn derive_record(
    repo: &Path,
    entry: &RunnerQuarantineEntry,
) -> Result<QuarantineRecord, LocalBundleError> {
    let tip = entry.tip_oid.as_str();
    let mut named = remote_tips(repo)?;
    let heads = git_out(
        repo,
        &["for-each-ref", "--format=%(objectname)", "refs/heads"],
    )
    .map_err(git_failed)?;
    named.extend(
        heads
            .lines()
            .map(str::trim)
            .filter(|l| is_hex_oid(l))
            .map(str::to_string),
    );
    let base = choose_base(repo, tip, &named)?;
    // `choose_base` answers with the tip itself both when a branch already has
    // it and when nothing is shared; the second would show as "no changes".
    if base == tip {
        let holder = git_out(
            repo,
            &[
                "for-each-ref",
                "--contains",
                tip,
                "--count=1",
                "--format=%(refname)",
                "refs/heads",
                "refs/remotes",
            ],
        )
        .map_err(git_failed)?;
        if holder.trim().is_empty() {
            return Err(snapshot_refused(format!(
                "This work shares no commit with any branch here, so there is nothing to compare \
                 it with. It is still in {}.",
                entry.quarantine_ref
            )));
        }
    }
    let created_at = git_out(repo, &["log", "-1", "--format=%cI", tip])
        .map_err(git_failed)?
        .trim()
        .to_string();
    Ok(QuarantineRecord {
        manifest: SnapshotManifest {
            format_version: FORMAT_VERSION,
            source_repo_fingerprint: repo_key(repo)?,
            lane: entry.lane.clone(),
            base_oid: base,
            tip_oid: entry.tip_oid.clone(),
            created_at,
            files_changed: 0,
        },
        diverged: false,
    })
}

fn review_in(
    repo: &Path,
    entry: RunnerQuarantineEntry,
) -> Result<SnapshotReview, LocalBundleError> {
    let QuarantineRecord {
        mut manifest,
        diverged,
    } = match read_record(repo, &entry)? {
        Some(record) => record,
        None => derive_record(repo, &entry)?,
    };
    let (raw, raw_cut) = git_bytes_capped(
        repo,
        &hardened(&[
            "diff-tree",
            "-r",
            "--raw",
            "-z",
            "--no-commit-id",
            &manifest.base_oid,
            &entry.tip_oid,
        ]),
        RAW_CAP,
    )
    .map_err(git_failed)?;
    let mut files = parse_raw_diff_z(&raw);
    let files_total = files.len();
    let files_truncated = files_total > 500 || raw_cut.is_some();
    files.truncate(500);
    manifest.files_changed = u32::try_from(files_total).unwrap_or(u32::MAX);

    let (diff, diff_cut) = git_text_capped(
        repo,
        &hardened(&[
            "diff",
            "--no-renames",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--submodule=short",
            &manifest.base_oid,
            &entry.tip_oid,
            "--",
        ]),
        REVIEW_DIFF_CAP,
    )
    .map_err(git_failed)?;
    let (secrets, secrets_scan_incomplete) = scan_inbound(repo, &entry.tip_oid, &manifest.base_oid);

    Ok(SnapshotReview {
        id: entry.id,
        lane: entry.lane,
        quarantine_ref: entry.quarantine_ref,
        merge_base: manifest.base_oid.clone(),
        manifest,
        files,
        files_total,
        files_truncated,
        diff,
        diff_truncated: diff_cut.is_some(),
        secrets,
        secrets_scan_incomplete,
        diverged,
    })
}

/// Deletes an entry's refs in one transaction, and only while the work is the
/// one `entry` names.
fn delete_entry(repo: &Path, entry: &RunnerQuarantineEntry) -> Result<(), LocalBundleError> {
    let mut script = format!("start\ndelete {} {}\n", entry.quarantine_ref, entry.tip_oid);
    if let Some((name, blob)) = record_ref(repo, entry)? {
        script.push_str(&format!("delete {name} {blob}\n"));
    }
    script.push_str("prepare\ncommit\n");
    git_with_stdin(
        repo,
        &hardened(&["update-ref", "--stdin"]),
        script.as_bytes(),
    )
    .map_err(git_failed)?;
    Ok(())
}

/// Imports a runner bundle into a quarantine ref of its own
/// (`refs/gitpulse/quarantine-runner/<id>/<lane>`), with a record beside it so it
/// can be reviewed again later. `diverged` says that the runner's history no
/// longer holds the commit the session started from.
/// Never writes any branch, remote ref, working tree file, or index entry.
pub fn import_into_quarantine(
    repo_text: &str,
    bundle: &Path,
    diverged: bool,
) -> Result<SnapshotReview, LocalBundleError> {
    let repo = validate_repo(repo_text).map_err(LocalBundleError::Command)?;
    let lock = repo_mutation_lock(&repo);
    let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let meta = std::fs::symlink_metadata(bundle)
        .map_err(|_| snapshot_refused("Bundle file does not exist."))?;
    if !meta.is_file() || meta.len() > MAX_BUNDLE_BYTES {
        return Err(snapshot_refused("Bundle exceeds maximum allowed size."));
    }
    let manifest = read_manifest(bundle)?;
    if manifest.format_version != FORMAT_VERSION
        || !is_hex_oid(&manifest.base_oid)
        || !is_hex_oid(&manifest.tip_oid)
    {
        return Err(snapshot_refused("Invalid snapshot manifest."));
    }
    validate_lane(&repo, &manifest.lane).map_err(LocalBundleError::Command)?;

    let bundle_str = bundle
        .to_str()
        .ok_or_else(|| snapshot_refused("Bundle path is not UTF-8."))?;
    let id = next_quarantine_id()?;
    let entry = RunnerQuarantineEntry {
        quarantine_ref: format!("{QUARANTINE_PREFIX}{id}/{}", manifest.lane),
        id,
        lane: manifest.lane.clone(),
        tip_oid: manifest.tip_oid.clone(),
    };
    validate_ref_name(&entry.quarantine_ref).map_err(git_failed)?;

    let spec = format!("+refs/heads/{}:{}", manifest.lane, entry.quarantine_ref);
    git_with_timeout(
        &repo,
        &hardened(&[
            "-c",
            "transfer.fsckObjects=true",
            "-c",
            "fetch.fsckObjects=true",
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-auto-gc",
            bundle_str,
            &spec,
        ]),
        BUNDLE_TIMEOUT,
    )
    .map_err(git_failed)?;

    if let Err(error) = record_import(&repo, &entry, manifest, diverged) {
        let _ = git_out(&repo, &["update-ref", "-d", &entry.quarantine_ref]);
        return Err(error);
    }
    drop(guard);
    review_in(&repo, entry)
}

/// Checks what was fetched against the manifest, and writes the entry's record.
fn record_import(
    repo: &Path,
    entry: &RunnerQuarantineEntry,
    manifest: SnapshotManifest,
    diverged: bool,
) -> Result<(), LocalBundleError> {
    let fetched_tip = git_out(
        repo,
        &[
            "rev-parse",
            "--verify",
            &format!("{}^{{commit}}", entry.quarantine_ref),
        ],
    )
    .map_err(git_failed)?;
    if fetched_tip.trim() != entry.tip_oid {
        return Err(snapshot_refused("Fetched tip does not match manifest."));
    }
    let record = serde_json::to_vec(&QuarantineRecord { manifest, diverged })
        .map_err(|_| snapshot_refused("could not write the quarantine record"))?;
    let blob = git_with_stdin(
        repo,
        &hardened(&["hash-object", "-w", "--no-filters", "--stdin"]),
        &record,
    )
    .map_err(git_failed)?;
    let blob = String::from_utf8_lossy(&blob).trim().to_string();
    if !is_hex_oid(&blob) {
        return Err(snapshot_refused("git did not store the quarantine record"));
    }
    git_out(
        repo,
        &[
            "update-ref",
            &format!("{QUARANTINE_META_PREFIX}{}", entry.id),
            &blob,
            absent_oid_for_len(blob.len()),
        ],
    )
    .map_err(git_failed)?;
    Ok(())
}

/// The brought-back work of `repo_text` that waits for a review.
pub fn quarantine_list(repo_text: &str) -> Result<Vec<RunnerQuarantineEntry>, LocalBundleError> {
    let repo = validate_repo(repo_text).map_err(LocalBundleError::Command)?;
    entries_in(&repo)
}

/// The review of one entry, made again from the repository.
pub fn quarantine_review(repo_text: &str, id: &str) -> Result<SnapshotReview, LocalBundleError> {
    let repo = validate_repo(repo_text).map_err(LocalBundleError::Command)?;
    let entry = entry_in(&repo, id)?;
    review_in(&repo, entry)
}

fn short(oid: &str) -> &str {
    &oid[..oid.len().min(12)]
}

/// Refuses a branch that a checkout is on, or that a rebase or bisect will
/// write again: moving it would change that checkout under the person.
fn refuse_held_branch(repo: &Path, branch: &str) -> Result<(), LocalBundleError> {
    let busy = crate::engine::restack_facts::operation_on(repo, branch)
        .map_err(LocalBundleError::Command)?;
    if let Some(why) = busy {
        return Err(snapshot_refused(format!(
            "'{branch}': {why}. Pick another branch name."
        )));
    }
    let checked_out = crate::engine::worktree::read_worktree_entries(repo)
        .map_err(LocalBundleError::Command)?
        .iter()
        .any(|tree| tree.branch.as_deref() == Some(branch));
    if checked_out {
        return Err(snapshot_refused(format!(
            "'{branch}' is checked out in a working tree, and moving it would change that tree's \
             status. Pick another branch name."
        )));
    }
    Ok(())
}

/// Puts `branch` at an entry's work, and then removes the entry.
///
/// `confirm` asks the person first, outside this process's page. A new branch is
/// created; an existing one only moves from the very commit the review compares
/// with, so nothing unreviewed comes along. `judge` is asked about the one line
/// that writes the branch, right before it runs, and git itself refuses that
/// line when the branch is no longer where it was read. No working tree or index
/// changes. Answers without a verdict when the branch had the work already.
pub fn quarantine_accept<V>(
    repo_text: &str,
    id: &str,
    branch: &str,
    confirm: &dyn Fn(&str, &str) -> bool,
    judge: &mut dyn FnMut(&GateArgv<'_>) -> Result<V, CommandError>,
) -> Result<(Option<V>, RunnerQuarantineAccepted), LocalBundleError> {
    let repo = validate_repo(repo_text).map_err(LocalBundleError::Command)?;
    validate_short_ref_name(branch).map_err(LocalBundleError::Command)?;
    let full = format!("refs/heads/{branch}");
    let entry = entry_in(&repo, id)?;
    let review = review_in(&repo, entry.clone())?;
    // A derived base is a guess that can change, so it never moves a branch.
    let recorded = read_record(&repo, &entry)?.is_some();

    let mut prompt = format!(
        "Put the work brought back from '{}' ({}) on the branch '{branch}'?\n\n\
         {} changed file(s), {} possible secret(s).",
        entry.lane,
        short(&entry.tip_oid),
        review.files_total,
        review.secrets.len()
    );
    if review.secrets_scan_incomplete.is_some() {
        prompt.push_str(" Not everything could be checked for secrets.");
    }
    if review.diverged {
        prompt.push_str("\n\nThe runner rewrote the commit the session started from.");
    }
    prompt.push_str("\n\nYour working tree does not change, and nothing of it is run.");
    if !confirm("Accept the runner's work?", &prompt) {
        return Err(LocalBundleError::Declined(
            "You declined, so the work stays in quarantine.".to_string(),
        ));
    }

    let lock = repo_mutation_lock(&repo);
    let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let tip = entry.tip_oid.as_str();
    if entry_in(&repo, id)?.tip_oid != tip {
        return Err(snapshot_refused(
            "The work in quarantine changed while you were asked. Review it again.",
        ));
    }
    let listed = git_out(
        &repo,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname) %(symref)",
            &full,
        ],
    )
    .map_err(git_failed)?;
    // The pattern also matches refs below it, so take the one with this name.
    let current = listed.lines().find_map(|line| {
        let mut fields = line.split(' ');
        (fields.next() == Some(full.as_str()))
            .then(|| (fields.next().unwrap_or(""), fields.next().unwrap_or("")))
    });
    if let Some((_, target)) = current.filter(|(_, target)| !target.is_empty()) {
        return Err(snapshot_refused(format!(
            "'{branch}' is another name for {target}. Pick another branch name."
        )));
    }
    let current = current.map(|(oid, _)| oid);
    let verdict = if current == Some(tip) {
        None
    } else {
        refuse_held_branch(&repo, branch)?;
        if let Some(at) = current {
            if !recorded || at != review.merge_base {
                return Err(snapshot_refused(format!(
                    "'{branch}' is at {}, not at the commit this review compares with ({}), so \
                     moving it could drop or add commits nobody reviewed. Pick another branch name.",
                    short(at),
                    short(&review.merge_base)
                )));
            }
        }
        // Without `--no-deref` a symbolic name that leads to no branch yet, which
        // the listing above leaves out, would make the branch it leads to.
        let write = HostCommand::git(["update-ref", "--no-deref"])
            .text_for("-m", "waylode: accept work brought back from a runner")
            .reference(&full)
            .oid(tip)
            .oid(current.unwrap_or(absent_oid_for_len(tip.len())));
        let verdict = judge(&write.line()).map_err(LocalBundleError::Command)?;
        git_out(&repo, &write.args()).map_err(git_failed)?;
        Some(verdict)
    };
    delete_entry(&repo, &entry).map_err(|error| {
        snapshot_refused(format!(
            "'{branch}' has the work now, but it is still listed in quarantine: {}",
            error.message()
        ))
    })?;
    Ok((
        verdict,
        RunnerQuarantineAccepted {
            branch: branch.to_string(),
            after_oid: tip.to_string(),
            created: current.is_none(),
        },
    ))
}

/// Discards an entry after the person confirmed it. No branch or working tree
/// changes.
pub fn quarantine_reject(
    repo_text: &str,
    id: &str,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<(), LocalBundleError> {
    let repo = validate_repo(repo_text).map_err(LocalBundleError::Command)?;
    let entry = entry_in(&repo, id)?;
    let prompt = format!(
        "This deletes the copy here of the work brought back from '{}' ({}). What is on the \
         runner stays until you clean up its session, which does not ask again about work \
         that was brought back.\n\nDiscard it?",
        entry.lane,
        short(&entry.tip_oid)
    );
    if !confirm("Discard the runner's work?", &prompt) {
        return Err(LocalBundleError::Declined(
            "You declined, so the work stays in quarantine.".to_string(),
        ));
    }
    let lock = repo_mutation_lock(&repo);
    let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
    delete_entry(&repo, &entry)
}

fn init_scratch_bare(repo: &Path, scratch: &Scratch) -> Result<PathBuf, LocalBundleError> {
    let bare = scratch.path().join("bundle.git");
    let bare_text = bare
        .to_str()
        .ok_or_else(|| snapshot_refused("temp path is not UTF-8"))?;
    git_with_timeout(
        repo,
        &hardened(&["init", "--bare", "-q", bare_text]),
        Duration::from_secs(60),
    )
    .map_err(git_failed)?;
    let common = git_out(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .map_err(git_failed)?;
    let objects = Path::new(common.trim()).join("objects");
    let alternates = bare.join("objects").join("info").join("alternates");
    let objects_text = objects
        .to_str()
        .ok_or_else(|| snapshot_refused("the objects folder is not UTF-8"))?;
    std::fs::write(&alternates, format!("{objects_text}\n"))
        .map_err(|_| snapshot_refused("could not link the scratch repository"))?;
    Ok(bare)
}

fn bundle_from_bare(
    repo: &Path,
    scratch: &Scratch,
    bare: &Path,
    branch: &str,
    commit: &str,
    exclude: &[String],
) -> Result<PathBuf, LocalBundleError> {
    let bare_text = bare
        .to_str()
        .ok_or_else(|| snapshot_refused("temp path is not UTF-8"))?;
    let head_ref = format!("refs/heads/{branch}");
    git_with_timeout(
        repo,
        &hardened(&["--git-dir", bare_text, "update-ref", &head_ref, commit]),
        Duration::from_secs(60),
    )
    .map_err(git_failed)?;

    let bundle = scratch.path().join("lane.bundle");
    let bundle_text = bundle
        .to_str()
        .ok_or_else(|| snapshot_refused("temp path is not UTF-8"))?;
    let mut args = vec![
        "--git-dir",
        bare_text,
        "bundle",
        "create",
        bundle_text,
        &head_ref,
    ];
    if !exclude.is_empty() {
        args.push("--not");
        args.extend(exclude.iter().map(String::as_str));
    }
    git_with_timeout(repo, &hardened(&args), BUNDLE_TIMEOUT).map_err(git_failed)?;
    Ok(bundle)
}

fn bundle_in_scratch(
    repo: &Path,
    scratch: &Scratch,
    branch: &str,
    commit: &str,
    exclude: &[String],
) -> Result<PathBuf, LocalBundleError> {
    let bare = init_scratch_bare(repo, scratch)?;
    bundle_from_bare(repo, scratch, &bare, branch, commit, exclude)
}

pub struct Fetched {
    pub scratch: Scratch,
    pub bare: PathBuf,
    pub tip: String,
}

pub fn fetch_into_scratch(
    repo: &Path,
    url: &str,
    ssh_command: &str,
    upload_pack: &str,
    src_ref: &str,
    lane: &str,
    known: &[String],
) -> Result<Fetched, LocalBundleError> {
    validate_ref_name(src_ref).map_err(git_failed)?;
    validate_lane(repo, lane).map_err(git_failed)?;
    let scratch = Scratch::new()?;
    let bare = init_scratch_bare(repo, &scratch)?;
    let bare_text = bare
        .to_str()
        .ok_or_else(|| snapshot_refused("temp path is not UTF-8"))?
        .to_string();
    if !known.is_empty() {
        let mut refs = String::from("start\n");
        for (n, oid) in known.iter().enumerate() {
            refs.push_str(&format!("create refs/gitpulse/known/k{n} {oid}\n"));
        }
        refs.push_str("prepare\ncommit\n");
        git_with_stdin(
            repo,
            &hardened(&["--git-dir", &bare_text, "update-ref", "--stdin"]),
            refs.as_bytes(),
        )
        .map_err(git_failed)?;
    }
    let sshc = format!("core.sshCommand={ssh_command}");
    let upload = format!("--upload-pack={upload_pack}");
    let spec = format!("+{src_ref}:refs/heads/{lane}");
    git_with_timeout(
        repo,
        &hardened(&[
            "--git-dir",
            &bare_text,
            "-c",
            &sshc,
            "-c",
            "ssh.variant=ssh",
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.ssh.allow=always",
            "-c",
            "transfer.fsckObjects=true",
            "-c",
            "fetch.fsckObjects=true",
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-auto-gc",
            &upload,
            "--",
            url,
            &spec,
        ]),
        BUNDLE_TIMEOUT,
    )
    .map_err(git_failed)?;
    let tip = git_out(
        repo,
        &[
            "--git-dir",
            &bare_text,
            "rev-parse",
            "--verify",
            &format!("refs/heads/{lane}^{{commit}}"),
        ],
    )
    .map_err(git_failed)?
    .trim()
    .to_string();
    if !is_hex_oid(&tip) {
        return Err(snapshot_refused("git did not return the fetched commit"));
    }
    Ok(Fetched { scratch, bare, tip })
}

pub fn bundle_fetched(
    repo: &Path,
    fetched: &Fetched,
    branch: &str,
    base: &str,
    repo_key: &str,
    created_at_ms: u64,
) -> Result<(PathBuf, SnapshotManifest), LocalBundleError> {
    validate_lane(repo, branch).map_err(git_failed)?;
    if !is_hex_oid(base) {
        return Err(snapshot_refused("the base commit is not a commit id"));
    }
    let bare_text = fetched
        .bare
        .to_str()
        .ok_or_else(|| snapshot_refused("temp path is not UTF-8"))?;
    let files = git_out(
        repo,
        &[
            "--git-dir",
            bare_text,
            "diff-tree",
            "-r",
            "--name-only",
            "-z",
            base,
            &fetched.tip,
        ],
    )
    .map_err(git_failed)?;
    let files_changed = nul_split(files.as_bytes()).len();
    let bundle = bundle_from_bare(
        repo,
        &fetched.scratch,
        &fetched.bare,
        branch,
        &fetched.tip,
        &[base.to_string()],
    )?;
    let manifest = SnapshotManifest {
        format_version: FORMAT_VERSION,
        source_repo_fingerprint: repo_key.to_string(),
        lane: branch.to_string(),
        base_oid: base.to_string(),
        tip_oid: fetched.tip.clone(),
        created_at: crate::ledger::ids::iso8601_utc(created_at_ms),
        files_changed: u32::try_from(files_changed).unwrap_or(u32::MAX),
    };
    write_manifest(&bundle, &manifest)?;
    Ok((bundle, manifest))
}

pub fn write_manifest(bundle: &Path, manifest: &SnapshotManifest) -> Result<(), LocalBundleError> {
    let mut path = bundle.to_path_buf().into_os_string();
    path.push(".manifest.json");
    let bytes = serde_json::to_vec(manifest)
        .map_err(|_| snapshot_refused("could not write the manifest"))?;
    std::fs::write(path, bytes).map_err(|_| snapshot_refused("could not write the manifest"))
}

fn seed_skip_worktree(repo: &Path, index: &Path) -> Result<(), LocalBundleError> {
    let listing = git_out(repo, &["ls-files", "-t", "-z"]).map_err(git_failed)?;
    let mut skipped = Vec::new();
    for path in listing
        .split('\0')
        .filter_map(|entry| entry.strip_prefix("S "))
    {
        skipped.extend_from_slice(path.as_bytes());
        skipped.push(0);
    }
    if skipped.is_empty() {
        return Ok(());
    }
    git_with_index(
        repo,
        index,
        &hardened(&["update-index", "--skip-worktree", "-z", "--stdin"]),
        &skipped,
    )
    .map_err(git_failed)?;
    Ok(())
}

pub fn build_snapshot_into(
    repo: &Path,
    hidden: &str,
    created_at_ms: u64,
    allow_empty: bool,
) -> Result<Option<Built>, LocalBundleError> {
    validate_ref_name(hidden).map_err(git_failed)?;
    let head = git_out(repo, &["rev-parse", "--verify", "HEAD^{commit}"])
        .map_err(|_| snapshot_refused("This repository has no commits yet."))?
        .trim()
        .to_string();
    let head_tree = git_out(repo, &["rev-parse", "--verify", "HEAD^{tree}"])
        .map_err(git_failed)?
        .trim()
        .to_string();
    let repo_key = repo_key(repo)?;
    let branch = git_out(repo, &["symbolic-ref", "--short", "-q", "HEAD"])
        .ok()
        .map(|b| b.trim().to_string())
        .filter(|b| !b.is_empty() && validate_lane(repo, b).is_ok())
        .unwrap_or_else(|| format!("detached-{}", &head[..12.min(head.len())]));
    validate_lane(repo, &branch).map_err(git_failed)?;
    let remotes = remote_tips(repo)?;
    let base = choose_base(repo, &head, &remotes)?;

    let scratch = Scratch::new()?;
    let index = scratch.path().join("index");
    let run = |args: &[&str], stdin: &[u8]| {
        git_with_index(repo, &index, &hardened(args), stdin).map_err(git_failed)
    };
    run(&["read-tree", "HEAD"], b"")?;
    seed_skip_worktree(repo, &index)?;
    run(&["add", "-A"], b"")?;
    apply_worktreeinclude(repo, &index, &head)?;
    refuse_env_files(repo, &index)?;
    let tree = String::from_utf8_lossy(&run(&["write-tree"], b"")?)
        .trim()
        .to_string();
    if !is_hex_oid(&tree) {
        return Err(snapshot_refused("git did not return a tree"));
    }
    let unpushed = git_out(repo, &{
        let mut args = vec!["rev-list", "--count", "HEAD"];
        if !remotes.is_empty() {
            args.push("--not");
            args.extend(remotes.iter().map(String::as_str));
        }
        args
    })
    .map_err(git_failed)?;
    if tree == head_tree && unpushed.trim() == "0" {
        if allow_empty {
            return Ok(None);
        }
        return Err(snapshot_refused(
            "Nothing to send: the working tree matches HEAD and every commit is on a remote.",
        ));
    }
    let commit = git_out(
        repo,
        &[
            "-c",
            "user.name=GitPulse",
            "-c",
            "user.email=gitpulse@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit-tree",
            &tree,
            "-p",
            &head,
            "-m",
            "gitpulse sync snapshot",
        ],
    )
    .map_err(git_failed)?
    .trim()
    .to_string();
    if !is_hex_oid(&commit) {
        return Err(snapshot_refused("git did not return a commit"));
    }
    git_out(repo, &["update-ref", hidden, &commit]).map_err(git_failed)?;

    let built = (|| {
        check_for_secrets(repo, &commit, &remotes)?;
        let bundle = bundle_in_scratch(repo, &scratch, &branch, &commit, &remotes)?;
        let files = git_with_index(
            repo,
            &index,
            &hardened(&["diff-tree", "-r", "--name-only", "-z", &base, &commit]),
            b"",
        )
        .map_err(git_failed)?;
        Ok::<_, LocalBundleError>((bundle, nul_split(&files).len()))
    })();
    let (bundle, files_changed) = match built {
        Ok(done) => done,
        Err(error) => {
            let _ = git_out(repo, &["update-ref", "-d", hidden]);
            return Err(error);
        }
    };
    let manifest = SnapshotManifest {
        format_version: FORMAT_VERSION,
        source_repo_fingerprint: repo_key,
        lane: branch,
        base_oid: base,
        tip_oid: commit.clone(),
        created_at: crate::ledger::ids::iso8601_utc(created_at_ms),
        files_changed: u32::try_from(files_changed).unwrap_or(u32::MAX),
    };
    Ok(Some(Built {
        scratch,
        bundle,
        manifest,
        commit,
    }))
}
