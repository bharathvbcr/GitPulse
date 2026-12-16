//! Content-addressed `.git/lfs/objects` storage with mandatory SHA-256 verification.
//!
//! Every downloaded or smudged object is hashed incrementally with SHA-256 and
//! verified against its expected OID before being moved into `.git/lfs/objects`
//! or written to the working tree.

use crate::engine::lfs::pointer::{self, is_valid_oid};
use crate::ipc_error::CommandError;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Returns `<git_common_dir>/lfs/objects/<oid[0..2]>/<oid[2..4]>/<oid>`.
pub fn object_path(git_common_dir: &Path, oid: &str) -> Result<PathBuf, CommandError> {
    if !is_valid_oid(oid) {
        return Err("Invalid LFS object ID".into());
    }
    Ok(git_common_dir
        .join("lfs")
        .join("objects")
        .join(&oid[0..2])
        .join(&oid[2..4])
        .join(oid))
}

/// Returns `<git_common_dir>/lfs/tmp`.
pub fn tmp_dir(git_common_dir: &Path) -> PathBuf {
    git_common_dir.join("lfs").join("tmp")
}

/// Checks whether the object exists in `.git/lfs/objects`.
pub fn has_object(git_common_dir: &Path, oid: &str) -> bool {
    object_path(git_common_dir, oid)
        .map(|p| p.is_file())
        .unwrap_or(false)
}

/// Formats a SHA-256 digest as lowercase 64-char hex.
pub fn hex_encode_digest(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(digest.len() * 2);
    for &b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Computes the SHA-256 hex digest of a byte slice.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_encode_digest(&hasher.finalize())
}

/// Computes the SHA-256 hex digest and byte length of a file on disk.
pub fn sha256_file(path: &Path) -> Result<(String, u64), CommandError> {
    let mut file = File::open(path).map_err(|e| format!("Could not open file: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Could not read file: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok((hex_encode_digest(&hasher.finalize()), total))
}

/// Creates a unique temporary file inside `<git_common_dir>/lfs/tmp` for streaming downloads.
pub struct StagedObjectWriter {
    tmp_path: PathBuf,
    file: File,
    hasher: Sha256,
    written: u64,
    committed: bool,
}

impl StagedObjectWriter {
    pub fn create(git_common_dir: &Path) -> Result<Self, CommandError> {
        let dir = tmp_dir(git_common_dir);
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Could not create .git/lfs/tmp directory: {e}"))?;
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = dir.join(format!("obj-{}-{seq}.tmp", std::process::id()));
        let file = File::create(&tmp_path)
            .map_err(|e| format!("Could not create LFS temporary file: {e}"))?;
        Ok(Self {
            tmp_path,
            file,
            hasher: Sha256::new(),
            written: 0,
            committed: false,
        })
    }

    pub fn write_chunk(&mut self, chunk: &[u8]) -> Result<(), CommandError> {
        self.file
            .write_all(chunk)
            .map_err(|e| format!("Failed writing LFS object chunk: {e}"))?;
        self.hasher.update(chunk);
        self.written = self.written.saturating_add(chunk.len() as u64);
        Ok(())
    }

    pub fn bytes_written(&self) -> u64 {
        self.written
    }

    /// Verifies SHA-256 and expected size, then atomically moves the temp file into
    /// `.git/lfs/objects/<oid[0..2]>/<oid[2..4]>/<oid>`. Deletes temp file on mismatch.
    pub fn verify_and_commit(
        mut self,
        git_common_dir: &Path,
        expected_oid: &str,
        expected_size: Option<u64>,
    ) -> Result<PathBuf, CommandError> {
        if !is_valid_oid(expected_oid) {
            return Err("Invalid expected LFS OID".into());
        }
        self.file
            .flush()
            .map_err(|e| format!("Failed flushing LFS object file: {e}"))?;

        let actual_oid = hex_encode_digest(&self.hasher.finalize_reset());
        if actual_oid != expected_oid {
            return Err(format!(
                "LFS SHA-256 verification failed: expected {expected_oid}, got {actual_oid}"
            )
            .into());
        }
        if let Some(size) = expected_size {
            if self.written != size {
                return Err(format!(
                    "LFS size verification failed: expected {size} bytes, got {} bytes",
                    self.written
                )
                .into());
            }
        }

        let dest = object_path(git_common_dir, expected_oid)?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Could not create LFS object directory: {e}"))?;
        }
        fs::rename(&self.tmp_path, &dest)
            .map_err(|e| format!("Could not move verified LFS object into store: {e}"))?;
        self.committed = true;
        Ok(dest)
    }
}

impl Drop for StagedObjectWriter {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.tmp_path);
        }
    }
}

/// Stores `bytes` into `.git/lfs/objects` only after verifying SHA-256 and optional size.
pub fn store_verified_bytes(
    git_common_dir: &Path,
    expected_oid: &str,
    expected_size: Option<u64>,
    bytes: &[u8],
) -> Result<PathBuf, CommandError> {
    let mut writer = StagedObjectWriter::create(git_common_dir)?;
    writer.write_chunk(bytes)?;
    writer.verify_and_commit(git_common_dir, expected_oid, expected_size)
}

/// Resolves a repository-relative path safely, preventing path traversal outside `repo`.
pub fn safe_repo_file_path(repo: &Path, rel_path: &str) -> Result<PathBuf, CommandError> {
    if rel_path.is_empty() || rel_path.contains('\0') {
        return Err("Invalid repository file path".into());
    }
    let rel = Path::new(rel_path);
    if rel.is_absolute() {
        return Err("LFS file path must be relative to the repository".into());
    }
    for comp in rel.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("LFS file path cannot traverse outside the repository".into());
            }
            Component::Normal(seg) if seg == ".git" => {
                return Err("LFS file path cannot target .git metadata".into());
            }
            _ => {}
        }
    }
    Ok(repo.join(rel))
}

/// Outcome of attempting to materialize a cached LFS object into the working tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmudgeOutcome {
    /// Destination was missing or an unchanged pointer for the expected OID and was materialized.
    Smudged,
    /// Destination exists with modified or non-placeholder content and was left untouched.
    SkippedModified,
}

/// Verifies the cached object's SHA-256 and writes it atomically into the working tree.
///
/// Rechecks the destination immediately before replacement: only overwrites when the
/// destination is missing or is still an unchanged LFS pointer for `expected_oid`.
/// Modified working-tree files (or non-regular files) are left untouched and reported
/// as [`SmudgeOutcome::SkippedModified`].
pub fn smudge_object_to_worktree(
    repo: &Path,
    git_common_dir: &Path,
    rel_path: &str,
    expected_oid: &str,
    expected_size: u64,
) -> Result<SmudgeOutcome, CommandError> {
    let cached = object_path(git_common_dir, expected_oid)?;
    if !cached.is_file() {
        return Err(format!("LFS object {expected_oid} is not in local cache").into());
    }
    let (actual_oid, actual_size) = sha256_file(&cached)?;
    if actual_oid != expected_oid || actual_size != expected_size {
        return Err(format!(
            "Cached LFS object {expected_oid} failed integrity check (got {actual_oid}, {actual_size} bytes)"
        )
        .into());
    }

    let dest = safe_repo_file_path(repo, rel_path)?;
    match fs::symlink_metadata(&dest) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(format!("Could not inspect working-tree file before Pull: {err}").into());
        }
        Ok(meta) => {
            let is_expected_pointer = meta.is_file()
                && meta.len() <= pointer::MAX_POINTER_BYTES as u64
                && fs::read(&dest)
                    .ok()
                    .and_then(|bytes| pointer::parse_pointer_bytes(&bytes))
                    .is_some_and(|ptr| ptr.oid == expected_oid);
            if !is_expected_pointer {
                return Ok(SmudgeOutcome::SkippedModified);
            }
        }
    }

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create parent directory for smudge: {e}"))?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dest.with_file_name(format!(".waylode-smudge-{}-{seq}.tmp", std::process::id()));
    if let Err(err) = fs::copy(&cached, &tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Could not stage smudged LFS file: {err}").into());
    }
    if let Err(err) = fs::rename(&tmp, &dest) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Could not move smudged LFS file into working tree: {err}").into());
    }
    Ok(SmudgeOutcome::Smudged)
}

/// Counts objects and total bytes currently cached under `<git_common_dir>/lfs/objects`.
pub fn local_cache_stats(git_common_dir: &Path) -> (usize, u64) {
    let root = git_common_dir.join("lfs").join("objects");
    if !root.is_dir() {
        return (0, 0);
    }
    let mut count = 0usize;
    let mut bytes = 0u64;
    let Ok(lvl1) = fs::read_dir(&root) else {
        return (0, 0);
    };
    for e1 in lvl1.flatten() {
        if !e1.path().is_dir() {
            continue;
        }
        let Ok(lvl2) = fs::read_dir(e1.path()) else {
            continue;
        };
        for e2 in lvl2.flatten() {
            if !e2.path().is_dir() {
                continue;
            }
            let Ok(objs) = fs::read_dir(e2.path()) else {
                continue;
            };
            for obj in objs.flatten() {
                if let Ok(meta) = obj.metadata() {
                    if meta.is_file() {
                        count += 1;
                        bytes = bytes.saturating_add(meta.len());
                    }
                }
            }
        }
    }
    (count, bytes)
}

/// Deletes cached objects in `.git/lfs/objects` not present in `keep_oids`.
/// Returns `(removed_count, freed_bytes)`.
///
/// Distinguishes an absent object store (`NotFound`) from I/O errors reading an existing
/// store, and reports any per-object removal failures instead of returning a silent success.
pub fn prune_unreferenced(
    git_common_dir: &Path,
    keep_oids: &HashSet<String>,
) -> Result<(usize, u64), CommandError> {
    let root = git_common_dir.join("lfs").join("objects");
    match fs::metadata(&root) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(err) => {
            return Err(format!("Could not inspect LFS object store: {err}").into());
        }
        Ok(meta) if !meta.is_dir() => {
            return Err("LFS object store path is not a directory".into());
        }
        Ok(_) => {}
    }

    let mut removed = 0usize;
    let mut freed = 0u64;
    let mut failures: Vec<String> = Vec::new();
    let lvl1 = fs::read_dir(&root)
        .map_err(|e| CommandError::from(format!("Could not read LFS object store: {e}")))?;

    for e1_res in lvl1 {
        let e1 = match e1_res {
            Ok(entry) => entry,
            Err(err) => {
                failures.push(format!("read_dir error: {err}"));
                continue;
            }
        };
        if !e1.path().is_dir() {
            continue;
        }
        let lvl2 = match fs::read_dir(e1.path()) {
            Ok(iter) => iter,
            Err(err) => {
                failures.push(format!("could not read {}: {err}", e1.path().display()));
                continue;
            }
        };
        for e2_res in lvl2 {
            let e2 = match e2_res {
                Ok(entry) => entry,
                Err(err) => {
                    failures.push(format!("read_dir error: {err}"));
                    continue;
                }
            };
            if !e2.path().is_dir() {
                continue;
            }
            let objs = match fs::read_dir(e2.path()) {
                Ok(iter) => iter,
                Err(err) => {
                    failures.push(format!("could not read {}: {err}", e2.path().display()));
                    continue;
                }
            };
            for obj_res in objs {
                let obj = match obj_res {
                    Ok(entry) => entry,
                    Err(err) => {
                        failures.push(format!("read_dir error: {err}"));
                        continue;
                    }
                };
                let path = obj.path();
                let name = obj.file_name();
                let Some(oid) = name.to_str() else {
                    continue;
                };
                if !keep_oids.contains(oid) {
                    match obj.metadata() {
                        Ok(meta) if meta.is_file() => match fs::remove_file(&path) {
                            Ok(()) => {
                                removed += 1;
                                freed = freed.saturating_add(meta.len());
                            }
                            Err(err) => {
                                failures.push(format!("{oid}: {err}"));
                            }
                        },
                        Ok(_) => {}
                        Err(err) => {
                            failures.push(format!("{oid}: {err}"));
                        }
                    }
                }
            }
        }
    }

    if !failures.is_empty() {
        return Err(format!(
            "Pruned {removed} LFS object{} ({freed} bytes), but {} error{} occurred: {}",
            if removed == 1 { "" } else { "s" },
            failures.len(),
            if failures.len() == 1 { "" } else { "s" },
            failures.join("; ")
        )
        .into());
    }

    Ok((removed, freed))
}
