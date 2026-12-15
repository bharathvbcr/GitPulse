//! Native Rust Git LFS client (no external `git-lfs` binary required).
//!
//! Implements the Git LFS v1 pointer specification, `.gitattributes` `filter=lfs`
//! evaluation and safe editing, content-addressed `.git/lfs/objects` storage with
//! mandatory SHA-256 verification, Git credential helper + SSH `git-lfs-authenticate`
//! auth, HTTP Batch API transfers, and the LFS Locks REST API.

pub mod attributes;
pub mod auth;
pub mod batch;
pub mod locks;
pub mod pointer;
pub mod storage;

#[cfg(test)]
mod tests;

use crate::engine::git_cli::{git_text, resolve_git_common_dir, validate_repo};
use crate::engine::git_writer::repo_mutation_lock;
use crate::harness::PolicyVerdict;
use crate::ipc_error::CommandError;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

const MAX_PREVIEW_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_PREVIEW_TEXT_BYTES: usize = 64 * 1024;
const MAX_SCAN_FILES: usize = 4_000;

/// One LFS-tracked object discovered in the repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfsObjectInfo {
    pub path: String,
    pub oid: String,
    pub size: u64,
    pub downloaded: bool,
    pub smudged: bool,
}

/// One active file lock returned by the Git LFS Locks REST API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfsLock {
    pub id: String,
    pub path: String,
    pub owner: String,
    pub locked_at: String,
}

/// Local Git LFS status for a repository (`cmd_lfs_status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfsStatus {
    pub enabled: bool,
    pub endpoint: Option<String>,
    pub tracked_patterns: Vec<String>,
    pub objects: Vec<LfsObjectInfo>,
    pub locks: Vec<LfsLock>,
    pub local_cache_bytes: u64,
    pub local_cache_objects: usize,
    pub locks_error: Option<String>,
}

/// Byte-level progress update emitted during LFS batch downloads and uploads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfsTransferProgress {
    pub oid: String,
    pub path: Option<String>,
    pub operation: String,
    pub bytes_transferred: u64,
    pub bytes_total: u64,
    pub objects_done: usize,
    pub objects_total: usize,
    pub done: bool,
}

/// State-changing or credential-reading Git LFS action (`cmd_lfs_action`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LfsAction {
    Pull {
        path: Option<String>,
        remote: Option<String>,
    },
    Fetch {
        path: Option<String>,
        remote: Option<String>,
    },
    Push {
        remote: Option<String>,
    },
    Track {
        pattern: String,
    },
    Untrack {
        pattern: String,
    },
    Lock {
        path: String,
        remote: Option<String>,
    },
    Unlock {
        id: String,
        force: bool,
        remote: Option<String>,
    },
    ListLocks {
        remote: Option<String>,
    },
    Prune,
}

impl LfsAction {
    /// Canonical `git lfs ...` argv judged by `harness::guard` before execution.
    pub fn argv(&self) -> Vec<String> {
        match self {
            LfsAction::Pull { path, remote } => {
                let mut v = vec!["git".into(), "lfs".into(), "pull".into()];
                if let Some(r) = remote {
                    v.push(r.clone());
                }
                if let Some(p) = path {
                    v.push("--include".into());
                    v.push(p.clone());
                }
                v
            }
            LfsAction::Fetch { path, remote } => {
                let mut v = vec!["git".into(), "lfs".into(), "fetch".into()];
                if let Some(r) = remote {
                    v.push(r.clone());
                }
                if let Some(p) = path {
                    v.push("--include".into());
                    v.push(p.clone());
                }
                v
            }
            LfsAction::Push { remote } => {
                let mut v = vec!["git".into(), "lfs".into(), "push".into()];
                if let Some(r) = remote {
                    v.push(r.clone());
                }
                v
            }
            LfsAction::Track { pattern } => {
                vec!["git".into(), "lfs".into(), "track".into(), pattern.clone()]
            }
            LfsAction::Untrack { pattern } => {
                vec![
                    "git".into(),
                    "lfs".into(),
                    "untrack".into(),
                    pattern.clone(),
                ]
            }
            LfsAction::Lock { path, .. } => {
                vec!["git".into(), "lfs".into(), "lock".into(), path.clone()]
            }
            LfsAction::Unlock { id, force, .. } => {
                let mut v = vec!["git".into(), "lfs".into(), "unlock".into()];
                if *force {
                    v.push("--force".into());
                }
                v.push("--id".into());
                v.push(id.clone());
                v
            }
            LfsAction::ListLocks { .. } => vec!["git".into(), "lfs".into(), "locks".into()],
            LfsAction::Prune => vec!["git".into(), "lfs".into(), "prune".into()],
        }
    }
}

/// Result returned by [`execute_action_with`] / `cmd_lfs_action`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfsActionResult {
    pub summary: String,
    pub transferred_objects: usize,
    pub transferred_bytes: u64,
    pub smudged_files: usize,
    pub pruned_objects: usize,
    pub freed_bytes: u64,
    pub lock: Option<LfsLock>,
    pub locks: Vec<LfsLock>,
}

/// Preview payload returned by `cmd_lfs_smudge_preview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfsPreview {
    pub path: String,
    pub oid: String,
    pub size: u64,
    pub mime: String,
    pub cached: bool,
    pub base64: Option<String>,
    pub text: Option<String>,
    pub truncated: bool,
}

/// Scans tracked files in `repo` to discover Git LFS pointer objects.
///
/// Inspects files matching `.gitattributes` `filter=lfs` patterns (as well as
/// small tracked files <= 1024 bytes when `.gitattributes` is absent or indirect).
pub fn discover_repo_lfs_objects(
    repo: &Path,
    git_common_dir: &Path,
    tracked_patterns: &[String],
) -> Result<Vec<LfsObjectInfo>, CommandError> {
    let raw = git_text(repo, &["ls-files", "-z"]).unwrap_or_default();
    let mut objects = Vec::new();
    let mut seen_paths = HashSet::new();

    for rel_path in raw
        .split('\0')
        .filter(|p| !p.is_empty())
        .take(MAX_SCAN_FILES)
    {
        if !seen_paths.insert(rel_path.to_string()) {
            continue;
        }
        let matches_attr = attributes::matches_any_pattern(rel_path, tracked_patterns);
        let Ok(abs_path) = storage::safe_repo_file_path(repo, rel_path) else {
            continue;
        };

        // 1. Check working-tree file if it is small enough to be a pointer.
        let mut pointer_found: Option<pointer::LfsPointer> = None;
        let mut smudged = false;
        if let Ok(meta) = fs::metadata(&abs_path) {
            if meta.is_file() && meta.len() <= pointer::MAX_POINTER_BYTES as u64 {
                if let Ok(bytes) = fs::read(&abs_path) {
                    pointer_found = pointer::parse_pointer_bytes(&bytes);
                }
            }
        }

        // 2. If working tree is smudged (or missing) and file matches `.gitattributes`,
        //    inspect the Git index blob (`git show :<path>`) for the canonical pointer.
        if pointer_found.is_none() && matches_attr {
            let spec = format!(":{rel_path}");
            if let Ok(index_text) = git_text(repo, &["show", &spec]) {
                if let Some(ptr) = pointer::parse_pointer(&index_text) {
                    pointer_found = Some(ptr);
                    // Determine if working-tree file has been smudged to expected size.
                    if let Ok(meta) = fs::metadata(&abs_path) {
                        if meta.is_file()
                            && meta.len() == pointer_found.as_ref().map_or(0, |p| p.size)
                        {
                            smudged = true;
                        }
                    }
                }
            }
        }

        if let Some(ptr) = pointer_found {
            let downloaded = storage::has_object(git_common_dir, &ptr.oid);
            objects.push(LfsObjectInfo {
                path: rel_path.to_string(),
                oid: ptr.oid,
                size: ptr.size,
                downloaded,
                smudged,
            });
        }
    }

    Ok(objects)
}

/// Reads local Git LFS status for a trusted repository.
///
/// Purely local and fast: never invokes credential helpers or network requests.
pub fn status(repo_path: &str) -> Result<LfsStatus, CommandError> {
    let repo = validate_repo(repo_path)?;
    let git_common_dir = resolve_git_common_dir(&repo)?;
    let tracked_patterns = attributes::list_tracked_patterns(&repo)?;
    let objects = discover_repo_lfs_objects(&repo, &git_common_dir, &tracked_patterns)?;
    let (local_cache_objects, local_cache_bytes) = storage::local_cache_stats(&git_common_dir);
    let endpoint = auth::discover_endpoint_readonly(&repo, None);
    let enabled = !tracked_patterns.is_empty()
        || !objects.is_empty()
        || local_cache_objects > 0
        || git_common_dir.join("lfs").is_dir();

    Ok(LfsStatus {
        enabled,
        endpoint,
        tracked_patterns,
        objects,
        locks: Vec::new(),
        local_cache_bytes,
        local_cache_objects,
        locks_error: None,
    })
}

/// Executes a policy-gated Git LFS action under `validate_repo`, `repo_mutation_lock`,
/// and `harness::guard`.
pub fn execute_action_with<G>(
    repo_path: &str,
    action: &LfsAction,
    mut gate: G,
    on_progress: &mut dyn FnMut(&LfsTransferProgress),
) -> Result<(PolicyVerdict, LfsActionResult), CommandError>
where
    G: FnMut(&[&str]) -> Result<PolicyVerdict, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    let _lock = repo_mutation_lock(&repo);

    let argv_owned = action.argv();
    let argv_refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
    let verdict = gate(&argv_refs)?;

    let git_common_dir = resolve_git_common_dir(&repo)?;
    let result = match action {
        LfsAction::Track { pattern } => {
            let added = attributes::track_pattern(&repo, pattern)?;
            LfsActionResult {
                summary: if added {
                    format!("Tracking {pattern} with Git LFS")
                } else {
                    format!("{pattern} is already tracked by Git LFS")
                },
                transferred_objects: 0,
                transferred_bytes: 0,
                smudged_files: 0,
                pruned_objects: 0,
                freed_bytes: 0,
                lock: None,
                locks: Vec::new(),
            }
        }
        LfsAction::Untrack { pattern } => {
            let removed = attributes::untrack_pattern(&repo, pattern)?;
            LfsActionResult {
                summary: if removed {
                    format!("Stopped tracking {pattern} with Git LFS")
                } else {
                    format!("{pattern} was not tracked by Git LFS")
                },
                transferred_objects: 0,
                transferred_bytes: 0,
                smudged_files: 0,
                pruned_objects: 0,
                freed_bytes: 0,
                lock: None,
                locks: Vec::new(),
            }
        }
        LfsAction::Fetch { path, remote } => {
            let tracked = attributes::list_tracked_patterns(&repo)?;
            let objects = discover_repo_lfs_objects(&repo, &git_common_dir, &tracked)?;
            let specs: Vec<batch::BatchObjectSpec> = objects
                .iter()
                .filter(|obj| path.as_deref().map_or(true, |p| obj.path == p))
                .filter(|obj| !obj.downloaded)
                .map(|obj| batch::BatchObjectSpec {
                    oid: obj.oid.clone(),
                    size: obj.size,
                    path: Some(obj.path.clone()),
                })
                .collect();

            if specs.is_empty() {
                LfsActionResult {
                    summary: "All matching LFS objects are already cached locally".into(),
                    transferred_objects: 0,
                    transferred_bytes: 0,
                    smudged_files: 0,
                    pruned_objects: 0,
                    freed_bytes: 0,
                    lock: None,
                    locks: Vec::new(),
                }
            } else {
                let endpoint_auth =
                    auth::resolve_endpoint_and_auth(&repo, remote.as_deref(), "download")?;
                let outcome =
                    batch::batch_download(&git_common_dir, &endpoint_auth, &specs, on_progress)?;
                LfsActionResult {
                    summary: format!(
                        "Fetched {} LFS object{} ({} bytes)",
                        outcome.transferred_objects,
                        if outcome.transferred_objects == 1 {
                            ""
                        } else {
                            "s"
                        },
                        outcome.transferred_bytes
                    ),
                    transferred_objects: outcome.transferred_objects,
                    transferred_bytes: outcome.transferred_bytes,
                    smudged_files: 0,
                    pruned_objects: 0,
                    freed_bytes: 0,
                    lock: None,
                    locks: Vec::new(),
                }
            }
        }
        LfsAction::Pull { path, remote } => {
            let tracked = attributes::list_tracked_patterns(&repo)?;
            let objects = discover_repo_lfs_objects(&repo, &git_common_dir, &tracked)?;
            let matching: Vec<&LfsObjectInfo> = objects
                .iter()
                .filter(|obj| path.as_deref().map_or(true, |p| obj.path == p))
                .collect();

            let missing_specs: Vec<batch::BatchObjectSpec> = matching
                .iter()
                .filter(|obj| !obj.downloaded)
                .map(|obj| batch::BatchObjectSpec {
                    oid: obj.oid.clone(),
                    size: obj.size,
                    path: Some(obj.path.clone()),
                })
                .collect();

            let outcome = if missing_specs.is_empty() {
                batch::BatchTransferOutcome {
                    transferred_objects: 0,
                    transferred_bytes: 0,
                    skipped_objects: 0,
                }
            } else {
                let endpoint_auth =
                    auth::resolve_endpoint_and_auth(&repo, remote.as_deref(), "download")?;
                batch::batch_download(&git_common_dir, &endpoint_auth, &missing_specs, on_progress)?
            };

            let mut smudged_files = 0usize;
            for obj in matching {
                if !obj.smudged && storage::has_object(&git_common_dir, &obj.oid) {
                    storage::smudge_object_to_worktree(
                        &repo,
                        &git_common_dir,
                        &obj.path,
                        &obj.oid,
                        obj.size,
                    )?;
                    smudged_files += 1;
                }
            }

            LfsActionResult {
                summary: format!(
                    "Pulled {} object{} and checked out {} file{}",
                    outcome.transferred_objects,
                    if outcome.transferred_objects == 1 {
                        ""
                    } else {
                        "s"
                    },
                    smudged_files,
                    if smudged_files == 1 { "" } else { "s" }
                ),
                transferred_objects: outcome.transferred_objects,
                transferred_bytes: outcome.transferred_bytes,
                smudged_files,
                pruned_objects: 0,
                freed_bytes: 0,
                lock: None,
                locks: Vec::new(),
            }
        }
        LfsAction::Push { remote } => {
            let tracked = attributes::list_tracked_patterns(&repo)?;
            let objects = discover_repo_lfs_objects(&repo, &git_common_dir, &tracked)?;
            let mut seen = HashSet::new();
            let specs: Vec<batch::BatchObjectSpec> = objects
                .iter()
                .filter(|obj| obj.downloaded && seen.insert(obj.oid.clone()))
                .map(|obj| batch::BatchObjectSpec {
                    oid: obj.oid.clone(),
                    size: obj.size,
                    path: Some(obj.path.clone()),
                })
                .collect();

            if specs.is_empty() {
                LfsActionResult {
                    summary: "No local LFS objects to push".into(),
                    transferred_objects: 0,
                    transferred_bytes: 0,
                    smudged_files: 0,
                    pruned_objects: 0,
                    freed_bytes: 0,
                    lock: None,
                    locks: Vec::new(),
                }
            } else {
                let endpoint_auth =
                    auth::resolve_endpoint_and_auth(&repo, remote.as_deref(), "upload")?;
                let outcome =
                    batch::batch_upload(&git_common_dir, &endpoint_auth, &specs, on_progress)?;
                LfsActionResult {
                    summary: format!(
                        "Uploaded {} LFS object{} ({} bytes)",
                        outcome.transferred_objects,
                        if outcome.transferred_objects == 1 {
                            ""
                        } else {
                            "s"
                        },
                        outcome.transferred_bytes
                    ),
                    transferred_objects: outcome.transferred_objects,
                    transferred_bytes: outcome.transferred_bytes,
                    smudged_files: 0,
                    pruned_objects: 0,
                    freed_bytes: 0,
                    lock: None,
                    locks: Vec::new(),
                }
            }
        }
        LfsAction::Lock { path, remote } => {
            let endpoint_auth =
                auth::resolve_endpoint_and_auth(&repo, remote.as_deref(), "upload")?;
            let created = locks::create_lock(&endpoint_auth, path)?;
            LfsActionResult {
                summary: format!("Locked {}", created.path),
                transferred_objects: 0,
                transferred_bytes: 0,
                smudged_files: 0,
                pruned_objects: 0,
                freed_bytes: 0,
                lock: Some(created),
                locks: Vec::new(),
            }
        }
        LfsAction::Unlock { id, force, remote } => {
            let endpoint_auth =
                auth::resolve_endpoint_and_auth(&repo, remote.as_deref(), "upload")?;
            let unlocked = locks::delete_lock(&endpoint_auth, id, *force)?;
            LfsActionResult {
                summary: format!("Unlocked {}", unlocked.path),
                transferred_objects: 0,
                transferred_bytes: 0,
                smudged_files: 0,
                pruned_objects: 0,
                freed_bytes: 0,
                lock: Some(unlocked),
                locks: Vec::new(),
            }
        }
        LfsAction::ListLocks { remote } => {
            let endpoint_auth =
                auth::resolve_endpoint_and_auth(&repo, remote.as_deref(), "download")?;
            let active = locks::list_locks(&endpoint_auth)?;
            LfsActionResult {
                summary: format!(
                    "Loaded {} active LFS lock{}",
                    active.len(),
                    if active.len() == 1 { "" } else { "s" }
                ),
                transferred_objects: 0,
                transferred_bytes: 0,
                smudged_files: 0,
                pruned_objects: 0,
                freed_bytes: 0,
                lock: None,
                locks: active,
            }
        }
        LfsAction::Prune => {
            let tracked = attributes::list_tracked_patterns(&repo)?;
            let objects = discover_repo_lfs_objects(&repo, &git_common_dir, &tracked)?;
            let keep: HashSet<String> = objects.into_iter().map(|o| o.oid).collect();
            let (pruned_objects, freed_bytes) =
                storage::prune_unreferenced(&git_common_dir, &keep)?;
            LfsActionResult {
                summary: format!(
                    "Pruned {pruned_objects} unreferenced LFS object{} ({freed_bytes} bytes freed)",
                    if pruned_objects == 1 { "" } else { "s" }
                ),
                transferred_objects: 0,
                transferred_bytes: 0,
                smudged_files: 0,
                pruned_objects,
                freed_bytes,
                lock: None,
                locks: Vec::new(),
            }
        }
    };

    Ok((verdict, result))
}

/// Guesses a MIME type from a repository file path for inline LFS previews.
pub fn guess_mime_from_path(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "txt" | "md" | "log" | "csv" | "tsv" => "text/plain",
        "json" => "application/json",
        "xml" => "application/xml",
        "yaml" | "yml" => "text/yaml",
        _ => "application/octet-stream",
    }
}

/// Returns an inline preview for an LFS pointer object, verifying SHA-256 on read.
///
/// Only reads from `.git/lfs/objects` unless `fetch_if_missing` is `true` (in which
/// case it downloads via the Batch API and verifies SHA-256 before caching).
pub fn smudge_preview(
    repo_path: &str,
    rel_path: &str,
    explicit_oid: Option<&str>,
    explicit_size: Option<u64>,
    fetch_if_missing: bool,
) -> Result<LfsPreview, CommandError> {
    let repo = validate_repo(repo_path)?;
    let abs_path = storage::safe_repo_file_path(&repo, rel_path)?;
    let git_common_dir = resolve_git_common_dir(&repo)?;

    let (oid, size) = match (explicit_oid, explicit_size) {
        (Some(o), Some(s)) => {
            if !pointer::is_valid_oid(o) {
                return Err("Invalid LFS OID".into());
            }
            (o.to_string(), s)
        }
        _ => {
            let mut ptr = None;
            if let Ok(meta) = fs::metadata(&abs_path) {
                if meta.is_file() && meta.len() <= pointer::MAX_POINTER_BYTES as u64 {
                    if let Ok(bytes) = fs::read(&abs_path) {
                        ptr = pointer::parse_pointer_bytes(&bytes);
                    }
                }
            }
            if ptr.is_none() {
                let spec = format!(":{rel_path}");
                if let Ok(index_text) = git_text(&repo, &["show", &spec]) {
                    ptr = pointer::parse_pointer(&index_text);
                }
            }
            let found = ptr.ok_or_else(|| {
                CommandError::from(format!("'{rel_path}' is not a Git LFS pointer"))
            })?;
            (found.oid, found.size)
        }
    };

    if !storage::has_object(&git_common_dir, &oid) && fetch_if_missing {
        let endpoint_auth = auth::resolve_endpoint_and_auth(&repo, None, "download")?;
        let spec = batch::BatchObjectSpec {
            oid: oid.clone(),
            size,
            path: Some(rel_path.to_string()),
        };
        let mut noop = |_p: &LfsTransferProgress| {};
        batch::batch_download(&git_common_dir, &endpoint_auth, &[spec], &mut noop)?;
    }

    let mime = guess_mime_from_path(rel_path).to_string();
    let obj_file = storage::object_path(&git_common_dir, &oid)?;
    if !obj_file.is_file() {
        return Ok(LfsPreview {
            path: rel_path.to_string(),
            oid,
            size,
            mime,
            cached: false,
            base64: None,
            text: None,
            truncated: false,
        });
    }

    let (actual_oid, actual_size) = storage::sha256_file(&obj_file)?;
    if actual_oid != oid || actual_size != size {
        return Err(
            format!("Cached LFS object {oid} failed SHA-256 verification before preview").into(),
        );
    }

    if mime.starts_with("image/") {
        if actual_size as usize <= MAX_PREVIEW_IMAGE_BYTES {
            let bytes =
                fs::read(&obj_file).map_err(|e| format!("Could not read cached LFS image: {e}"))?;
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            return Ok(LfsPreview {
                path: rel_path.to_string(),
                oid,
                size,
                mime,
                cached: true,
                base64: Some(encoded),
                text: None,
                truncated: false,
            });
        }
        return Ok(LfsPreview {
            path: rel_path.to_string(),
            oid,
            size,
            mime,
            cached: true,
            base64: None,
            text: None,
            truncated: true,
        });
    }

    if mime.starts_with("text/") || mime == "application/json" || mime == "application/xml" {
        let bytes = fs::read(&obj_file)
            .map_err(|e| format!("Could not read cached LFS text object: {e}"))?;
        let truncated = bytes.len() > MAX_PREVIEW_TEXT_BYTES;
        let slice = if truncated {
            &bytes[..MAX_PREVIEW_TEXT_BYTES]
        } else {
            &bytes[..]
        };
        let text = String::from_utf8_lossy(slice).into_owned();
        return Ok(LfsPreview {
            path: rel_path.to_string(),
            oid,
            size,
            mime,
            cached: true,
            base64: None,
            text: Some(text),
            truncated,
        });
    }

    Ok(LfsPreview {
        path: rel_path.to_string(),
        oid,
        size,
        mime,
        cached: true,
        base64: None,
        text: None,
        truncated: false,
    })
}

/// Helper used by tests/benchmarks to construct an explicit loopback auth context.
#[cfg(test)]
pub(crate) fn loopback_auth(endpoint: String) -> auth::LfsEndpointAuth {
    auth::LfsEndpointAuth::new(endpoint, HashMap::new())
}
