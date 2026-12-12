//! Pure local git/bundle/scratch-fetch and quarantine review primitives for `runner/`.
//!
//! Self-contained Primary implementation with zero edition feature-gating
//! or account checks. Every git invocation runs with `core.hooksPath` disabled
//! ([`hardened`]), and every unpublished blob is scanned via `dc_redact` before
//! anything touches the network.

use crate::engine::git_cli::{
    git_bytes_capped, git_text, git_with_index, git_with_stdin, git_with_timeout, validate_repo,
};
use crate::engine::git_writer::{repo_mutation_lock, validate_ref_name};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub const FORMAT_VERSION: u32 = 1;
const MAX_OBJECTS: usize = 200_000;
const MAX_SCAN_BLOBS: usize = 20_000;
const MAX_SCAN_BLOB_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_BUNDLE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const RAW_CAP: usize = 16 * 1024 * 1024;
pub const DEFAULT_REVIEW_PAGE_SIZE: usize = 500;
const NAMED: usize = 10;
const BUNDLE_TIMEOUT: Duration = Duration::from_secs(600);
const QUARANTINE_PREFIX: &str = "refs/gitpulse/quarantine/";

#[cfg(windows)]
const NO_HOOKS: &str = "core.hooksPath=NUL";
#[cfg(not(windows))]
const NO_HOOKS: &str = "core.hooksPath=/dev/null";

static ID_SEQ: AtomicU64 = AtomicU64::new(0);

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
    pub diverged: bool,
    pub divergence_note: Option<String>,
}

/// One page of changed files between `merge_base` and a quarantine ref.
#[derive(Clone, Debug, Serialize)]
pub struct SnapshotFilePage {
    pub quarantine_ref: String,
    pub merge_base: String,
    pub offset: usize,
    pub limit: usize,
    pub files: Vec<ReviewedFile>,
    pub files_total: usize,
    pub has_more: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalBundleError {
    SecretsFound(String),
    SnapshotRefused(String),
    Command(CommandError),
}

impl LocalBundleError {
    pub fn message(&self) -> &str {
        match self {
            Self::SecretsFound(msg) | Self::SnapshotRefused(msg) => msg,
            Self::Command(err) => err.message(),
        }
    }

    pub fn into_command_error(self) -> CommandError {
        match self {
            Self::SecretsFound(msg) | Self::SnapshotRefused(msg) => CommandError::plain(msg),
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
    if dc_redact::redact_secrets(line) != line {
        return true;
    }
    // PEM private key header fallback.
    line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----")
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
    let mut ids = String::new();
    for (oid, _) in &objects {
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
    if blobs.len() > MAX_SCAN_BLOBS {
        return Err(LocalBundleError::SecretsFound(
            "This snapshot carries too many new blobs to check for secrets, so it was not sent."
                .to_string(),
        ));
    }
    // Stream blobs through `git cat-file --batch` in bounded memory batches
    // capped at `MAX_SCAN_BLOB_BYTES` (8 MiB per batch) instead of buffering
    // all blobs in memory under a 40 MiB total ceiling.
    let mut findings: Vec<String> = Vec::new();
    let mut idx = 0usize;
    while idx < blobs.len() {
        let mut batch_blobs: Vec<(&str, u64)> = Vec::new();
        let mut batch_bytes = 0u64;
        while idx < blobs.len() {
            let (oid, size) = blobs[idx];
            if !batch_blobs.is_empty() && batch_bytes.saturating_add(size) > MAX_SCAN_BLOB_BYTES {
                break;
            }
            batch_blobs.push((oid, size));
            batch_bytes = batch_bytes.saturating_add(size);
            idx += 1;
            if batch_bytes >= MAX_SCAN_BLOB_BYTES {
                break;
            }
        }
        let mut want = String::new();
        for (oid, _) in &batch_blobs {
            want.push_str(oid);
            want.push('\n');
        }
        let batch = git_with_stdin(repo, &hardened(&["cat-file", "--batch"]), want.as_bytes())
            .map_err(git_failed)?;
        let mut at = 0usize;
        for (oid, size) in &batch_blobs {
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
                    findings.push(format!("{name} (line {line_no}, credential)"));
                }
            }
            at = end + 1;
        }
    }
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

/// Imports a runner bundle into a local quarantine ref (`refs/gitpulse/quarantine/...`).
/// Never writes any branch, remote ref, working tree file, or index entry.
pub fn import_into_quarantine(
    repo_text: &str,
    bundle: &Path,
) -> Result<SnapshotReview, LocalBundleError> {
    let repo = validate_repo(repo_text).map_err(LocalBundleError::Command)?;
    let _guard = repo_mutation_lock(&repo);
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
    let id = format!("run-{}", ID_SEQ.fetch_add(1, Ordering::Relaxed) + 1);
    let quarantine_ref = format!("{QUARANTINE_PREFIX}{}", manifest.lane);
    validate_ref_name(&quarantine_ref).map_err(git_failed)?;

    let spec = format!("+refs/heads/{}:{quarantine_ref}", manifest.lane);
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

    let fetched_tip = git_out(
        &repo,
        &[
            "rev-parse",
            "--verify",
            &format!("{quarantine_ref}^{{commit}}"),
        ],
    )
    .map_err(git_failed)?
    .trim()
    .to_string();
    if fetched_tip != manifest.tip_oid {
        let _ = git_out(&repo, &["update-ref", "-d", &quarantine_ref]);
        return Err(snapshot_refused("Fetched tip does not match manifest."));
    }

    let raw = git_bytes_capped(
        &repo,
        &hardened(&[
            "diff-tree",
            "-r",
            "--raw",
            "-z",
            "--no-commit-id",
            &manifest.base_oid,
            &fetched_tip,
        ]),
        RAW_CAP,
    )
    .map(|(bytes, _)| bytes)
    .map_err(git_failed)?;

    let mut files = parse_raw_diff_z(&raw);
    let files_total = files.len();
    let files_truncated = files_total > DEFAULT_REVIEW_PAGE_SIZE;
    files.truncate(DEFAULT_REVIEW_PAGE_SIZE);

    Ok(SnapshotReview {
        id,
        lane: manifest.lane.clone(),
        quarantine_ref,
        merge_base: manifest.base_oid.clone(),
        manifest,
        files,
        files_total,
        files_truncated,
        diverged: false,
        divergence_note: None,
    })
}

/// Lists one page of changed files between `merge_base` and a quarantine ref,
/// allowing callers to paginate cleanly past 500 changed files with accurate
/// `files_total` counts.
pub fn list_quarantine_files(
    repo_text: &str,
    quarantine_ref: &str,
    merge_base: &str,
    offset: usize,
    limit: usize,
) -> Result<SnapshotFilePage, LocalBundleError> {
    let repo = validate_repo(repo_text).map_err(LocalBundleError::Command)?;
    if !quarantine_ref.starts_with(QUARANTINE_PREFIX) {
        return Err(snapshot_refused(
            "Only quarantine refs under refs/gitpulse/quarantine/ can be listed.",
        ));
    }
    validate_ref_name(quarantine_ref).map_err(git_failed)?;
    if !is_hex_oid(merge_base) {
        return Err(snapshot_refused("Invalid merge_base commit id."));
    }
    let effective_limit = limit.clamp(1, DEFAULT_REVIEW_PAGE_SIZE);
    let (raw, truncated) = git_bytes_capped(
        &repo,
        &hardened(&[
            "diff-tree",
            "-r",
            "--raw",
            "-z",
            "--no-commit-id",
            merge_base,
            quarantine_ref,
        ]),
        RAW_CAP,
    )
    .map_err(git_failed)?;
    if truncated.is_some() {
        return Err(snapshot_refused(
            "Changed file list exceeded the diff output cap and cannot be safely paginated.",
        ));
    }

    let all = parse_raw_diff_z(&raw);
    let files_total = all.len();
    let start = offset.min(files_total);
    let end = start.saturating_add(effective_limit).min(files_total);
    let files = all[start..end].to_vec();
    let has_more = end < files_total;

    Ok(SnapshotFilePage {
        quarantine_ref: quarantine_ref.to_string(),
        merge_base: merge_base.to_string(),
        offset: start,
        limit: effective_limit,
        files,
        files_total,
        has_more,
    })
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

fn capture_submodule_gitlinks(repo: &Path, index: &Path) -> Result<(), LocalBundleError> {
    let gitmodules = repo.join(".gitmodules");
    match std::fs::symlink_metadata(&gitmodules) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {}
        _ => return Ok(()),
    }
    let Ok(out) = git_out(
        repo,
        &[
            "config",
            "-f",
            ".gitmodules",
            "--null",
            "--get-regexp",
            r"^submodule\..*\.path$",
        ],
    ) else {
        return Ok(());
    };
    for record in out.split('\0') {
        let Some((_, subpath)) = record.split_once('\n') else {
            continue;
        };
        let subpath = subpath.trim();
        if subpath.is_empty()
            || subpath.starts_with('/')
            || subpath.split('/').any(|seg| seg == "..")
        {
            continue;
        }
        let sub_dir = repo.join(subpath);
        // Only preserve gitlinks for existing non-symlink directories; do not
        // restore a stale gitlink over a deleted submodule or a regular-file /
        // symlink replacement already captured by `git add -A`.
        match std::fs::symlink_metadata(&sub_dir) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
            _ => continue,
        }
        let mut oid: Option<String> = None;
        if sub_dir.join(".git").exists() {
            if let Ok(head) = git_out(repo, &["-C", subpath, "rev-parse", "--verify", "HEAD"]) {
                let trimmed = head.trim();
                if is_hex_oid(trimmed) {
                    oid = Some(trimmed.to_string());
                }
            }
        }
        if oid.is_none() {
            let snap_entry = git_with_index(
                repo,
                index,
                &hardened(&["ls-files", "--stage", "--", subpath]),
                b"",
            )
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .unwrap_or_default();
            let snap_mode = snap_entry
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().next());
            if snap_mode.is_none() || snap_mode == Some("160000") {
                if let Ok(staged) = git_out(repo, &["ls-files", "--stage", "--", subpath]) {
                    for entry in staged.lines() {
                        let mut parts = entry.split_whitespace();
                        if let (Some("160000"), Some(staged_oid)) = (parts.next(), parts.next()) {
                            if is_hex_oid(staged_oid) {
                                oid = Some(staged_oid.to_string());
                                break;
                            }
                        }
                    }
                }
            }
        }
        if let Some(sub_oid) = oid {
            let cacheinfo = format!("160000,{sub_oid},{subpath}");
            git_with_index(
                repo,
                index,
                &hardened(&["update-index", "--add", "--cacheinfo", &cacheinfo]),
                b"",
            )
            .map_err(git_failed)?;
        }
    }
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
    capture_submodule_gitlinks(repo, &index)?;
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
