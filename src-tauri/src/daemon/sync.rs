//! Live workspace sync handlers for `waylode-daemon/v1`:
//! - `workspace.sync_status`: live dirty-tree, HEAD, rebase, and `160000` submodule gitlink status
//! - `workspace.put_chunk`: resumable chunked upload staged to `0600` temp files with FIFO/symlink guards
//! - `workspace.get_chunk`: resumable chunked download of staged transfers or hook-free workspace snapshots
//! - `workspace.review_page`: paginated diff inspection past 500 files with divergence & submodule metadata
//!
//! All git invocations run with `core.hooksPath=/dev/null` (via `runner::bundle::hardened`)
//! and every repository path passes [`resolve_trusted_repo`].

use super::handlers::resolve_trusted_repo;
use super::protocol::{
    RpcError, SubmoduleGitlinkChange, SubmoduleGitlinkStatus, WorkspaceGetChunkParams,
    WorkspaceGetChunkResult, WorkspacePutChunkParams, WorkspacePutChunkResult,
    WorkspaceReviewPageParams, WorkspaceReviewPageResult, WorkspaceSyncStatusParams,
    WorkspaceSyncStatusResult, DEFAULT_REVIEW_PAGE_LIMIT, DEFAULT_SYNC_CHUNK_BYTES,
    MAX_REVIEW_PAGE_LIMIT, MAX_SYNC_CHUNK_BYTES,
};
use super::DaemonConfig;
use crate::engine::git_cli::{git_text, git_with_index, git_with_timeout};
use crate::runner::bundle::{git_out, hardened, is_hex_oid, ReviewedFile};
use crate::runner::transport::remote_ops::{normalize_sha256_hex, sha256_hex};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const SYNC_STAGING_SUBDIR: &str = "waylode-sync";
const MAX_DIRTY_FILES_REPORTED: usize = 200;

/// Validates a transfer identifier so it can never escape the staging directory.
pub(crate) fn validate_transfer_id(id: &str) -> Result<(), RpcError> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('.')
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(RpcError::invalid_params(
            "transfer_id must be 1..=64 ASCII alphanumeric/._- characters without '..'",
        ))
    }
}

/// Refuses symlinks, FIFOs, sockets, device nodes, and directories before opening a file path.
pub(crate) fn refuse_unsafe_file_target(path: &Path) -> Result<(), RpcError> {
    match fs::symlink_metadata(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(RpcError::internal(format!(
            "cannot stat staged path '{}': {err}",
            path.display()
        ))),
        Ok(meta) => {
            let ft = meta.file_type();
            if ft.is_symlink() || ft.is_dir() {
                return Err(RpcError::path_traversal_refused(format!(
                    "refusing non-regular staged target '{}'",
                    path.display()
                )));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::FileTypeExt as _;
                if ft.is_fifo() || ft.is_socket() || ft.is_block_device() || ft.is_char_device() {
                    return Err(RpcError::path_traversal_refused(format!(
                        "refusing special file staged target '{}'",
                        path.display()
                    )));
                }
            }
            if !meta.is_file() {
                return Err(RpcError::path_traversal_refused(format!(
                    "refusing non-regular staged target '{}'",
                    path.display()
                )));
            }
            Ok(())
        }
    }
}

/// Ensures the private `0700` sync staging directory exists under `<git-dir>/waylode-sync`.
fn ensure_staging_dir(repo: &Path) -> Result<PathBuf, RpcError> {
    let git_dir_raw = git_out(repo, &["rev-parse", "--path-format=absolute", "--git-dir"])
        .map_err(|e| RpcError::internal(format!("resolve git-dir: {}", e.into_message())))?;
    let git_dir = PathBuf::from(git_dir_raw.trim());
    let staging = git_dir.join(SYNC_STAGING_SUBDIR);

    if let Ok(meta) = fs::symlink_metadata(&staging) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(RpcError::path_traversal_refused(
                "sync staging path is not a regular directory",
            ));
        }
    } else {
        fs::create_dir_all(&staging)
            .map_err(|e| RpcError::internal(format!("create sync staging dir: {e}")))?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&staging, fs::Permissions::from_mode(0o700))
            .map_err(|e| RpcError::internal(format!("chmod 0700 staging dir: {e}")))?;
    }
    Ok(staging)
}

/// Opens a staged file for reading or writing with `O_NOFOLLOW` and `0600` mode on Unix.
fn open_staged_file(path: &Path, write: bool, create: bool) -> Result<File, RpcError> {
    refuse_unsafe_file_target(path)?;
    let mut opts = OpenOptions::new();
    opts.read(true);
    if write {
        opts.write(true);
    }
    if create {
        opts.create(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
        opts.custom_flags(libc_o_nofollow());
    }
    let file = opts
        .open(path)
        .map_err(|e| RpcError::internal(format!("open staged file '{}': {e}", path.display())))?;
    #[cfg(unix)]
    if write {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
    }
    Ok(file)
}

#[cfg(unix)]
fn libc_o_nofollow() -> i32 {
    // O_NOFOLLOW is 0x20000 on Linux x86_64/aarch64 and 0x0100 on macOS.
    #[cfg(target_os = "macos")]
    {
        0x0100
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        #[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
        {
            0o100000
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
        {
            0o400000
        }
    }
}

/// Stream-hashes a file with SHA-256 without loading it into memory.
pub(crate) fn sha256_file(path: &Path) -> Result<(String, u64), RpcError> {
    let mut file = open_staged_file(path, false, false)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| RpcError::internal(format!("read staged file for sha256: {e}")))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok((hex, total))
}

/// Handles `workspace.sync_status`.
pub(crate) fn handle_workspace_sync_status(
    params: Value,
    config: &DaemonConfig,
) -> Result<Value, RpcError> {
    let req: WorkspaceSyncStatusParams = if params.is_null() {
        WorkspaceSyncStatusParams::default()
    } else {
        serde_json::from_value(params)
            .map_err(|e| RpcError::invalid_params(format!("invalid RPC params: {e}")))?
    };
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let status = compute_sync_status(&canonical, req.base_oid.as_deref())?;
    serde_json::to_value(status).map_err(|e| RpcError::internal(e.to_string()))
}

/// Computes live dirty-tree, HEAD, rebase, divergence, and `160000` submodule gitlink status
/// using `core.hooksPath=/dev/null`.
pub fn compute_sync_status(
    repo: &Path,
    base_oid: Option<&str>,
) -> Result<WorkspaceSyncStatusResult, RpcError> {
    if let Some(base) = base_oid {
        if !is_hex_oid(base) {
            return Err(RpcError::invalid_params("base_oid must be a valid hex OID"));
        }
    }

    let head_oid = git_out(repo, &["rev-parse", "--verify", "HEAD^{commit}"])
        .map_err(|e| RpcError::internal(format!("resolve HEAD: {}", e.into_message())))?
        .trim()
        .to_string();
    let head_tree = git_out(repo, &["rev-parse", "--verify", "HEAD^{tree}"])
        .map_err(|e| RpcError::internal(format!("resolve HEAD tree: {}", e.into_message())))?
        .trim()
        .to_string();
    let branch = git_out(repo, &["symbolic-ref", "--short", "-q", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let git_dir_raw = git_out(repo, &["rev-parse", "--path-format=absolute", "--git-dir"])
        .map_err(|e| RpcError::internal(format!("resolve git-dir: {}", e.into_message())))?;
    let git_dir = PathBuf::from(git_dir_raw.trim());
    let rebase_in_progress =
        git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists();

    let porcelain = git_text(repo, &hardened(&["status", "--porcelain=v1", "-z"]))
        .map_err(|e| RpcError::internal(format!("git status failed: {}", e.into_message())))?;
    let mut dirty_files = Vec::new();
    let mut dirty_count = 0usize;
    let mut entries = porcelain.split('\0').peekable();
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        let status_code = &entry[..2];
        let path = &entry[3..];
        if status_code.starts_with('R') || status_code.starts_with('C') {
            let _ = entries.next();
        }
        dirty_count += 1;
        if dirty_files.len() < MAX_DIRTY_FILES_REPORTED {
            dirty_files.push(path.to_string());
        }
    }

    let mut merge_base = None;
    let mut diverged = false;
    let mut ahead = 0u32;
    let mut behind = 0u32;

    if let Some(base) = base_oid {
        let is_ancestor = git_out(repo, &["merge-base", "--is-ancestor", base, &head_oid]).is_ok();
        diverged = !is_ancestor;
        merge_base = git_out(repo, &["merge-base", base, &head_oid])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| is_hex_oid(s));
        if let Ok(counts) = git_out(
            repo,
            &[
                "rev-list",
                "--left-right",
                "--count",
                &format!("{base}...{head_oid}"),
            ],
        ) {
            let mut parts = counts.split_whitespace();
            behind = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            ahead = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        }
    }

    let submodules = collect_submodule_gitlinks(repo)?;

    Ok(WorkspaceSyncStatusResult {
        repo_path: repo.to_string_lossy().into_owned(),
        head_oid,
        head_tree,
        branch,
        dirty: dirty_count > 0 || submodules.iter().any(|s| s.dirty),
        dirty_files,
        dirty_count,
        base_oid: base_oid.map(str::to_string),
        merge_base,
        diverged,
        rebase_in_progress,
        ahead,
        behind,
        submodules,
    })
}

/// Inspects all `160000` gitlink entries in `HEAD` without executing repository hooks.
fn collect_submodule_gitlinks(repo: &Path) -> Result<Vec<SubmoduleGitlinkStatus>, RpcError> {
    let ls_tree = git_out(repo, &["ls-tree", "-r", "-z", "HEAD"]).unwrap_or_default();
    let mut out = Vec::new();
    for entry in ls_tree.split('\0') {
        let Some((meta, path)) = entry.split_once('\t') else {
            continue;
        };
        let mut cols = meta.split_whitespace();
        let (Some(mode), Some(kind), Some(recorded_oid)) = (cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        if mode != "160000" || kind != "commit" {
            continue;
        }
        let sub_dir = repo.join(path);
        let worktree_oid = if sub_dir.is_dir() {
            git_out(&sub_dir, &["rev-parse", "--verify", "HEAD^{commit}"])
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| is_hex_oid(s))
        } else {
            None
        };
        let pointer_changed = worktree_oid.as_deref().is_some_and(|wt| wt != recorded_oid);
        let sub_dirty = if sub_dir.is_dir() {
            git_out(&sub_dir, &["status", "--porcelain=v1"])
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false)
        } else {
            false
        };
        out.push(SubmoduleGitlinkStatus {
            path: path.to_string(),
            mode: mode.to_string(),
            recorded_oid: recorded_oid.to_string(),
            worktree_oid,
            dirty: pointer_changed || sub_dirty,
        });
    }
    Ok(out)
}

/// Handles `workspace.put_chunk`.
pub(crate) fn handle_workspace_put_chunk(
    params: Value,
    config: &DaemonConfig,
) -> Result<Value, RpcError> {
    let req: WorkspacePutChunkParams = serde_json::from_value(params)
        .map_err(|e| RpcError::invalid_params(format!("invalid RPC params: {e}")))?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    validate_transfer_id(&req.transfer_id)?;

    if req.total_chunks == 0 || req.seq >= req.total_chunks {
        return Err(RpcError::invalid_params(format!(
            "invalid chunk sequence {} of {}",
            req.seq, req.total_chunks
        )));
    }
    let expected_chunk_sha =
        normalize_sha256_hex(&req.chunk_sha256).map_err(|e| RpcError::invalid_params(e.message))?;
    let expected_final_sha =
        normalize_sha256_hex(&req.final_sha256).map_err(|e| RpcError::invalid_params(e.message))?;

    let decoded = STANDARD
        .decode(&req.payload_b64)
        .map_err(|_| RpcError::invalid_params("invalid base64 payload in workspace.put_chunk"))?;
    if decoded.len() > MAX_SYNC_CHUNK_BYTES {
        return Err(RpcError::invalid_params(format!(
            "chunk exceeds maximum allowed size of {MAX_SYNC_CHUNK_BYTES} bytes"
        )));
    }
    let actual_chunk_sha = sha256_hex(&decoded);
    if actual_chunk_sha != expected_chunk_sha {
        return Err(RpcError::invalid_params(format!(
            "chunk SHA-256 mismatch: expected {expected_chunk_sha}, got {actual_chunk_sha}"
        )));
    }

    let staging = ensure_staging_dir(&canonical)?;
    let temp_path = staging.join(format!(".{}.part", req.transfer_id));
    let final_path = staging.join(format!("{}.bin", req.transfer_id));
    refuse_unsafe_file_target(&temp_path)?;
    refuse_unsafe_file_target(&final_path)?;

    let mut file = open_staged_file(&temp_path, true, true)?;
    let current_len = file
        .metadata()
        .map_err(|e| RpcError::internal(format!("stat staged temp file: {e}")))?
        .len();

    if req.seq == 0 && req.offset == 0 && current_len > 0 {
        // Idempotent retry of chunk 0: truncate back to 0 only if restarting from seq 0.
        file.set_len(0)
            .map_err(|e| RpcError::internal(format!("truncate staged temp file: {e}")))?;
    } else if req.offset > current_len {
        return Err(RpcError::invalid_params(format!(
            "chunk offset {} is beyond staged length {current_len}",
            req.offset
        )));
    }

    file.seek(SeekFrom::Start(req.offset))
        .map_err(|e| RpcError::internal(format!("seek staged temp file: {e}")))?;
    file.write_all(&decoded)
        .map_err(|e| RpcError::internal(format!("write staged temp file: {e}")))?;
    file.flush()
        .map_err(|e| RpcError::internal(format!("flush staged temp file: {e}")))?;

    let next_offset = req.offset.saturating_add(decoded.len() as u64);
    let received_bytes = file
        .metadata()
        .map_err(|e| RpcError::internal(format!("stat staged temp file: {e}")))?
        .len();
    drop(file);

    let mut completed = false;
    let mut verified_sha256 = None;
    let mut staged_path = None;

    if req.is_last {
        if received_bytes != req.total_bytes {
            let _ = fs::remove_file(&temp_path);
            return Err(RpcError::invalid_params(format!(
                "final size mismatch: expected {} bytes, staged {received_bytes} bytes",
                req.total_bytes
            )));
        }
        let (actual_final_sha, _) = sha256_file(&temp_path)?;
        if actual_final_sha != expected_final_sha {
            let _ = fs::remove_file(&temp_path);
            return Err(RpcError::invalid_params(format!(
                "final SHA-256 mismatch: expected {expected_final_sha}, got {actual_final_sha}"
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = fs::set_permissions(&temp_path, fs::Permissions::from_mode(0o600));
        }
        refuse_unsafe_file_target(&final_path)?;
        fs::rename(&temp_path, &final_path)
            .map_err(|e| RpcError::internal(format!("atomic rename staged file: {e}")))?;
        completed = true;
        verified_sha256 = Some(actual_final_sha);
        staged_path = Some(final_path.to_string_lossy().into_owned());
    }

    let reply = WorkspacePutChunkResult {
        transfer_id: req.transfer_id,
        seq: req.seq,
        received_bytes,
        next_offset,
        chunk_sha256: actual_chunk_sha,
        completed,
        verified_sha256,
        staged_path,
    };
    serde_json::to_value(reply).map_err(|e| RpcError::internal(e.to_string()))
}

/// Prepares a hook-free (`core.hooksPath=/dev/null`) workspace snapshot bundle staged at `dest`,
/// preserving `160000` submodule gitlink entries.
fn prepare_workspace_snapshot_bundle(
    repo: &Path,
    staging: &Path,
    transfer_id: &str,
    base_oid: Option<&str>,
) -> Result<PathBuf, RpcError> {
    if let Some(base) = base_oid {
        if !is_hex_oid(base) {
            return Err(RpcError::invalid_params("base_oid must be a valid hex OID"));
        }
    }
    let final_path = staging.join(format!("{transfer_id}.bin"));
    if final_path.exists() {
        refuse_unsafe_file_target(&final_path)?;
        return Ok(final_path);
    }

    let tmp_index = staging.join(format!(".{transfer_id}.index"));
    let tmp_bundle = staging.join(format!(".{transfer_id}.bundle.tmp"));
    let _ = fs::remove_file(&tmp_index);
    let _ = fs::remove_file(&tmp_bundle);
    refuse_unsafe_file_target(&tmp_bundle)?;

    let head = git_out(repo, &["rev-parse", "--verify", "HEAD^{commit}"])
        .map_err(|e| RpcError::internal(format!("resolve HEAD: {}", e.into_message())))?
        .trim()
        .to_string();
    let head_tree = git_out(repo, &["rev-parse", "--verify", "HEAD^{tree}"])
        .map_err(|e| RpcError::internal(format!("resolve HEAD tree: {}", e.into_message())))?
        .trim()
        .to_string();

    git_with_index(repo, &tmp_index, &hardened(&["read-tree", "HEAD"]), b"")
        .map_err(|e| RpcError::internal(format!("read-tree HEAD: {}", e.into_message())))?;
    git_with_index(repo, &tmp_index, &hardened(&["add", "-A"]), b"")
        .map_err(|e| RpcError::internal(format!("add -A: {}", e.into_message())))?;

    // Synchronize initialized submodule gitlink (`160000`) pointers without running hooks.
    for sub in collect_submodule_gitlinks(repo)? {
        if let Some(wt_oid) = sub.worktree_oid {
            if wt_oid != sub.recorded_oid {
                let cacheinfo = format!("160000,{wt_oid},{}", sub.path);
                let _ = git_with_index(
                    repo,
                    &tmp_index,
                    &hardened(&["update-index", "--cacheinfo", &cacheinfo]),
                    b"",
                );
            }
        }
    }

    let tree_bytes = git_with_index(repo, &tmp_index, &hardened(&["write-tree"]), b"")
        .map_err(|e| RpcError::internal(format!("write-tree: {}", e.into_message())))?;
    let _ = fs::remove_file(&tmp_index);
    let tree = String::from_utf8_lossy(&tree_bytes).trim().to_string();

    let tip = if tree == head_tree {
        head.clone()
    } else {
        git_out(
            repo,
            &[
                "-c",
                "user.name=Waylode",
                "-c",
                "user.email=waylode@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit-tree",
                &tree,
                "-p",
                &head,
                "-m",
                "waylode live workspace snapshot",
            ],
        )
        .map_err(|e| RpcError::internal(format!("commit-tree: {}", e.into_message())))?
        .trim()
        .to_string()
    };

    let ref_name = format!("refs/waylode/sync/{transfer_id}");
    git_out(repo, &["update-ref", &ref_name, &tip])
        .map_err(|e| RpcError::internal(format!("update-ref: {}", e.into_message())))?;

    let tmp_bundle_str = tmp_bundle
        .to_str()
        .ok_or_else(|| RpcError::internal("temp bundle path is not UTF-8"))?;
    let mut bundle_args = vec!["bundle", "create", tmp_bundle_str, &ref_name];
    let exclude_oid;
    if let Some(base) = base_oid {
        if base != tip && git_out(repo, &["cat-file", "-e", &format!("{base}^{{commit}}")]).is_ok()
        {
            exclude_oid = git_out(repo, &["merge-base", base, &tip])
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| is_hex_oid(s) && s != &tip)
                .unwrap_or_else(|| base.to_string());
            if exclude_oid != tip {
                bundle_args.push("--not");
                bundle_args.push(&exclude_oid);
            }
        }
    }

    let bundle_res = git_with_timeout(repo, &hardened(&bundle_args), Duration::from_secs(300));
    let _ = git_out(repo, &["update-ref", "-d", &ref_name]);
    bundle_res.map_err(|e| RpcError::internal(format!("bundle create: {}", e.into_message())))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&tmp_bundle, fs::Permissions::from_mode(0o600));
    }
    refuse_unsafe_file_target(&final_path)?;
    fs::rename(&tmp_bundle, &final_path)
        .map_err(|e| RpcError::internal(format!("atomic rename snapshot bundle: {e}")))?;
    Ok(final_path)
}

/// Handles `workspace.get_chunk`.
pub(crate) fn handle_workspace_get_chunk(
    params: Value,
    config: &DaemonConfig,
) -> Result<Value, RpcError> {
    let req: WorkspaceGetChunkParams = serde_json::from_value(params)
        .map_err(|e| RpcError::invalid_params(format!("invalid RPC params: {e}")))?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    validate_transfer_id(&req.transfer_id)?;

    let chunk_size = req
        .chunk_size
        .unwrap_or(DEFAULT_SYNC_CHUNK_BYTES)
        .clamp(1024, MAX_SYNC_CHUNK_BYTES);

    let staging = ensure_staging_dir(&canonical)?;
    let staged_path = if req.prepare_snapshot {
        prepare_workspace_snapshot_bundle(
            &canonical,
            &staging,
            &req.transfer_id,
            req.base_oid.as_deref(),
        )?
    } else {
        let p = staging.join(format!("{}.bin", req.transfer_id));
        if !p.exists() {
            return Err(RpcError::invalid_params(format!(
                "staged transfer '{}' not found",
                req.transfer_id
            )));
        }
        p
    };

    let (final_sha256, total_bytes) = sha256_file(&staged_path)?;
    if req.offset > total_bytes {
        return Err(RpcError::invalid_params(format!(
            "requested offset {} exceeds total_bytes {total_bytes}",
            req.offset
        )));
    }

    let mut file = open_staged_file(&staged_path, false, false)?;
    file.seek(SeekFrom::Start(req.offset))
        .map_err(|e| RpcError::internal(format!("seek staged file: {e}")))?;
    let remaining = total_bytes.saturating_sub(req.offset);
    let to_read = (remaining as usize).min(chunk_size);
    let mut buf = vec![0u8; to_read];
    file.read_exact(&mut buf)
        .map_err(|e| RpcError::internal(format!("read staged chunk: {e}")))?;

    let chunk_sha256 = sha256_hex(&buf);
    let total_chunks = if total_bytes == 0 {
        1
    } else {
        total_bytes.div_ceil(chunk_size as u64) as u32
    };
    let is_last = req.offset.saturating_add(to_read as u64) >= total_bytes;

    let reply = WorkspaceGetChunkResult {
        transfer_id: req.transfer_id,
        seq: req.seq,
        total_chunks,
        offset: req.offset,
        total_bytes,
        chunk_sha256,
        final_sha256,
        payload_b64: STANDARD.encode(&buf),
        is_last,
    };
    serde_json::to_value(reply).map_err(|e| RpcError::internal(e.to_string()))
}

/// Handles `workspace.review_page`.
pub(crate) fn handle_workspace_review_page(
    params: Value,
    config: &DaemonConfig,
) -> Result<Value, RpcError> {
    let req: WorkspaceReviewPageParams = serde_json::from_value(params)
        .map_err(|e| RpcError::invalid_params(format!("invalid RPC params: {e}")))?;
    let canonical = resolve_trusted_repo(req.repo_path.as_deref(), config.default_repo.as_deref())?;
    let limit = req
        .limit
        .unwrap_or(DEFAULT_REVIEW_PAGE_LIMIT)
        .clamp(1, MAX_REVIEW_PAGE_LIMIT);
    let page = compute_review_page(&canonical, &req.base_oid, &req.tip_oid, req.offset, limit)?;
    serde_json::to_value(page).map_err(|e| RpcError::internal(e.to_string()))
}

fn validate_oid_or_quarantine_ref(value: &str) -> Result<(), RpcError> {
    if is_hex_oid(value) {
        return Ok(());
    }
    if value.starts_with("refs/gitpulse/quarantine/")
        && crate::engine::git_writer::validate_ref_name(value).is_ok()
    {
        return Ok(());
    }
    Err(RpcError::invalid_params(format!(
        "invalid commit OID or quarantine ref '{value}'"
    )))
}

/// Computes a paginated diff between `base_oid` and `tip_oid` without 500-file truncation,
/// including divergence detection and `160000` submodule gitlink changes.
pub fn compute_review_page(
    repo: &Path,
    base_oid: &str,
    tip_oid: &str,
    offset: usize,
    limit: usize,
) -> Result<WorkspaceReviewPageResult, RpcError> {
    validate_oid_or_quarantine_ref(base_oid)?;
    validate_oid_or_quarantine_ref(tip_oid)?;

    let resolved_base = git_out(
        repo,
        &["rev-parse", "--verify", &format!("{base_oid}^{{commit}}")],
    )
    .map_err(|e| RpcError::invalid_params(format!("resolve base_oid: {}", e.into_message())))?
    .trim()
    .to_string();
    let resolved_tip = git_out(
        repo,
        &["rev-parse", "--verify", &format!("{tip_oid}^{{commit}}")],
    )
    .map_err(|e| RpcError::invalid_params(format!("resolve tip_oid: {}", e.into_message())))?
    .trim()
    .to_string();

    let is_ancestor = git_out(
        repo,
        &["merge-base", "--is-ancestor", &resolved_base, &resolved_tip],
    )
    .is_ok();
    let diverged = !is_ancestor;
    let merge_base = git_out(repo, &["merge-base", &resolved_base, &resolved_tip])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| is_hex_oid(s));

    let raw = git_with_timeout(
        repo,
        &hardened(&[
            "diff-tree",
            "-r",
            "--raw",
            "-z",
            "--no-commit-id",
            &resolved_base,
            &resolved_tip,
        ]),
        Duration::from_secs(120),
    )
    .map_err(|e| RpcError::internal(format!("diff-tree failed: {}", e.into_message())))?;

    let (all_files, submodules_changed) = parse_raw_diff_with_submodules(&raw);
    let files_total = all_files.len();
    let effective_limit = limit.clamp(1, MAX_REVIEW_PAGE_LIMIT);
    let page_files: Vec<ReviewedFile> = all_files
        .into_iter()
        .skip(offset)
        .take(effective_limit)
        .collect();
    let end_idx = offset.saturating_add(page_files.len());
    let has_more = end_idx < files_total;
    let next_offset = if has_more { Some(end_idx) } else { None };

    Ok(WorkspaceReviewPageResult {
        base_oid: resolved_base,
        tip_oid: resolved_tip,
        merge_base,
        diverged,
        offset,
        limit: effective_limit,
        files_total,
        has_more,
        next_offset,
        files: page_files,
        submodules_changed,
    })
}

fn parse_raw_diff_with_submodules(
    bytes: &[u8],
) -> (Vec<ReviewedFile>, Vec<SubmoduleGitlinkChange>) {
    let mut fields: Vec<&[u8]> = bytes.split(|b| *b == 0).collect();
    if fields.last().is_some_and(|last| last.is_empty()) {
        fields.pop();
    }
    let mut files = Vec::new();
    let mut submodules = Vec::new();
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
        let old_oid = cols.next().unwrap_or("").to_string();
        let new_oid = cols.next().unwrap_or("").to_string();
        let status = cols.next().unwrap_or("M").to_string();
        let path = String::from_utf8_lossy(fields[i + 1]).into_owned();
        let final_path = if status.starts_with('R') || status.starts_with('C') {
            let new_path = fields
                .get(i + 2)
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or(path);
            i += 3;
            new_path
        } else {
            i += 2;
            path
        };
        if old_mode == "160000" || new_mode == "160000" {
            submodules.push(SubmoduleGitlinkChange {
                path: final_path.clone(),
                status: status.clone(),
                old_mode: old_mode.clone(),
                new_mode: new_mode.clone(),
                old_oid,
                new_oid,
            });
        }
        files.push(ReviewedFile {
            path: final_path,
            status,
            old_mode,
            new_mode,
        });
    }
    (files, submodules)
}
