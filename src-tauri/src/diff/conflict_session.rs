//! Conflict writes own a source snapshot, a private index and Git's index lock.
//! Ordinary editor writes must not be used for this transaction: choosing text
//! and staging a later filesystem read can otherwise stage somebody else's edit.

use super::conflict::{ConflictDocument, ConflictResolutionChoice, ConflictResolver, FileSegment};
use crate::engine::git_cli::{
    git, git_captured, git_captured_with_stdin, git_text, git_with_index, git_with_stdin,
    read_objects_batch, resolve_git_dir, sandbox_join, validate_repo, BatchObject,
};
use crate::engine::git_writer::{absent_oid_for_len, repo_mutation_lock};
use crate::engine::land_proposals::{self, ConflictFileKey};
use crate::engine::process::MAX_OUTPUT_BYTES;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_INDEX_BYTES: usize = 64 * 1024 * 1024;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConflictStage {
    pub stage: u8,
    pub mode: String,
    pub oid: String,
    pub size: u64,
    pub text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictSnapshot {
    pub file_path: String,
    pub revision: String,
    pub operation: String,
    pub document: Option<ConflictDocument>,
    pub stages: Vec<ConflictStage>,
    pub reason: Option<String>,
    pub worktree_mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ConflictFileChoice {
    Chunks(Vec<ConflictResolutionChoice>),
    Ours,
    Theirs,
    WorkingTree,
    StageOnly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictSaveRequest {
    pub file_path: String,
    pub revision: String,
    pub choice: ConflictFileChoice,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictSaveOutcome {
    pub written: bool,
    pub staged: bool,
    pub message: String,
    pub recovery_path: Option<String>,
    pub snapshot: Option<ConflictSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Worktree {
    pub bytes: Option<Vec<u8>>,
    pub mode: String,
}

fn bounded_read(path: &Path, cap: usize) -> Result<Vec<u8>, String> {
    use crate::fs_entry::BoundedRead;
    crate::fs_entry::read_bounded_nofollow(path, cap).map_err(|error| match error {
        BoundedRead::Io(e) => format!("Cannot read {}: {e}", path.display()),
        BoundedRead::NotRegular | BoundedRead::TooLarge => format!(
            "{} is not a regular file within the {} MiB limit",
            path.display(),
            cap / 1024 / 1024
        ),
        BoundedRead::Grew => "File grew beyond the resolution size limit; reload".into(),
    })
}

/// Reject metadata paths and symlink ancestors, even links back into the repo.
/// The final entry may be a Git symlink; it is read/replaced as a link, never followed.
fn conflict_path(repo: &Path, relative: &str) -> Result<PathBuf, String> {
    let dest = sandbox_join(repo, relative)?;
    let mut current = repo.to_path_buf();
    let components: Vec<_> = Path::new(relative).components().collect();
    for (index, component) in components.iter().enumerate() {
        let Component::Normal(name) = component else {
            return Err("Conflict paths must be normalized relative paths".into());
        };
        if name.to_string_lossy().eq_ignore_ascii_case(".git") {
            return Err("Git metadata cannot be resolved as a file".into());
        }
        current.push(name);
        if index + 1 < components.len() {
            let meta = fs::symlink_metadata(&current)
                .map_err(|e| format!("Cannot access conflict parent: {e}"))?;
            if !meta.is_dir() || meta.file_type().is_symlink() {
                return Err("Conflict parent must be an existing real directory".into());
            }
        }
    }
    Ok(dest)
}

#[cfg(any(unix, windows))]
fn read_worktree(dest: &Path) -> Result<Worktree, String> {
    super::conflict_fs::read(dest)
}

#[cfg(not(any(unix, windows)))]
fn read_worktree(dest: &Path) -> Result<Worktree, String> {
    let meta = match fs::symlink_metadata(dest) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Worktree {
                bytes: None,
                mode: "missing".into(),
            })
        }
        Err(e) => return Err(e.to_string()),
    };
    if meta.file_type().is_symlink() {
        let target = fs::read_link(dest).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        let bytes = {
            use std::os::unix::ffi::OsStrExt;
            target.as_os_str().as_bytes().to_vec()
        };
        #[cfg(not(unix))]
        let bytes = target
            .to_str()
            .ok_or("Non-UTF-8 symlink target is unsupported on this platform")?
            .as_bytes()
            .to_vec();
        return Ok(Worktree {
            bytes: Some(bytes),
            mode: "120000".into(),
        });
    }
    if meta.is_dir() {
        return Ok(Worktree {
            bytes: None,
            mode: "160000".into(),
        });
    }
    let mode = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 != 0 {
                "100755"
            } else {
                "100644"
            }
        }
        #[cfg(not(unix))]
        {
            "100644"
        }
    };
    Ok(Worktree {
        bytes: Some(bounded_read(dest, MAX_BYTES)?),
        mode: mode.into(),
    })
}

fn hash(repo: &Path, bytes: &[u8]) -> Result<String, CommandError> {
    String::from_utf8(git_with_stdin(
        repo,
        &["hash-object", "--stdin", "--no-filters"],
        bytes,
    )?)
    .map(|text| text.trim().to_owned())
    .map_err(|e| e.to_string())
    .map_err(CommandError::from)
}

/// What names one version of a parked-step file on Windows, standing where
/// Unix has `(dev, ino, ctime)`: the volume and file id its handle reports and
/// NTFS `ChangeTime`, which no user-level call can set back. A handle that
/// cannot say falls back to the creation and last-write times, tagged so the
/// two shapes never hash alike.
#[cfg(windows)]
fn windows_identity(path: &Path, meta: &fs::Metadata) -> (&'static str, u64, [u8; 16], u64, u64) {
    use std::os::windows::fs::MetadataExt;
    let from_handle = fs::File::open(path).ok().and_then(|file| {
        let (volume, id) = crate::fs_entry::windows_file_identity(&file).ok()?;
        let changed = crate::fs_entry::windows_change_time(&file)
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some(("id", volume, id, u64::try_from(changed.as_nanos()).ok()?, 0))
    });
    from_handle.unwrap_or((
        "times",
        0,
        [0; 16],
        meta.creation_time(),
        meta.last_write_time(),
    ))
}

fn operation(repo: &Path) -> Result<String, CommandError> {
    let dir = resolve_git_dir(repo)?;
    let mut parts = vec![git(repo, &["rev-parse", "--verify", "HEAD"])?];
    // Files that identify a parked step. Optional absence is data; a read that
    // failed is not absence. Linked worktrees use their own resolved Git dir.
    for name in [
        "HEAD",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "REBASE_HEAD",
        "rebase-merge/head-name",
        "rebase-merge/onto",
        "rebase-merge/msgnum",
        "rebase-apply/next",
        "rebase-apply/onto",
        "sequencer/head",
        "sequencer/todo",
    ] {
        let path = dir.join(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                let bytes = bounded_read(&path, 1024 * 1024)?;
                let modified = meta
                    .modified()
                    .map_err(|e| e.to_string())?
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|e| e.to_string())?
                    .as_nanos();
                #[cfg(unix)]
                let identity = {
                    use std::os::unix::fs::MetadataExt;
                    (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
                };
                #[cfg(windows)]
                let identity = windows_identity(&path, &meta);
                #[cfg(not(any(unix, windows)))]
                let identity = (0u64, 0u64, 0i64, 0i64);
                parts.push(
                    serde_json::to_vec(&(bytes, modified, identity)).map_err(|e| e.to_string())?,
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => parts.push(Vec::new()),
            Err(e) => return Err(e.to_string().into()),
        }
    }
    hash(
        repo,
        &serde_json::to_vec(&parts).map_err(|e| e.to_string())?,
    )
}

fn index_stages(repo: &Path, file: &str) -> Result<Vec<ConflictStage>, CommandError> {
    let raw = git(
        repo,
        &[
            "ls-files",
            "--stage",
            "-z",
            "--",
            &format!(":(literal){file}"),
        ],
    )?;
    let mut stages = Vec::new();
    for record in raw
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let tab = record
            .iter()
            .position(|byte| *byte == b'\t')
            .ok_or("Invalid Git index record")?;
        if &record[tab + 1..] != file.as_bytes() {
            return Err("Index returned a different path".into());
        }
        let fields: Vec<_> = std::str::from_utf8(&record[..tab])
            .map_err(|e| e.to_string())?
            .split(' ')
            .collect();
        if fields.len() != 3 {
            return Err("Invalid index fields".into());
        }
        let stage: u8 = fields[2].parse().map_err(|_| "Invalid index stage")?;
        if stage == 0 {
            return Err(
                "This file is already staged or is no longer conflicted; refresh the repository"
                    .into(),
            );
        }
        if !(1..=3).contains(&stage)
            || stages
                .iter()
                .any(|value: &ConflictStage| value.stage == stage)
        {
            return Err("Invalid or duplicate conflict stage".into());
        }
        stages.push(ConflictStage {
            mode: fields[0].into(),
            oid: fields[1].into(),
            stage,
            size: 0,
            text: None,
        });
    }
    if stages.is_empty() {
        return Err("This file is no longer conflicted; refresh the repository".into());
    }
    Ok(stages)
}

fn revision(
    repo: &Path,
    operation: &str,
    stages: &[ConflictStage],
    worktree: &Worktree,
) -> Result<String, CommandError> {
    let stages: Vec<_> = stages
        .iter()
        .map(|stage| (&stage.mode, &stage.oid, stage.stage))
        .collect();
    let blob = worktree
        .bytes
        .as_ref()
        .map(|bytes| hash(repo, bytes))
        .transpose()?;
    hash(
        repo,
        &serde_json::to_vec(&(
            repo.to_string_lossy(),
            operation,
            stages,
            &worktree.mode,
            blob,
        ))
        .map_err(|e| e.to_string())?,
    )
}

fn snapshot_inner(repo: &Path, file: &str) -> Result<(ConflictSnapshot, Worktree), CommandError> {
    let dest = conflict_path(repo, file)?;
    let before = operation(repo)?;
    let mut stages = index_stages(repo, file)?;
    let worktree = read_worktree(&dest)?;
    let mut reason = None;
    let marker_size = conflict_marker_size(repo, file)?;
    let mut document = match (&worktree.bytes, worktree.mode.as_str()) {
        (Some(bytes), "100644" | "100755") if !bytes.contains(&0) => {
            match std::str::from_utf8(bytes) {
                Ok(text) => {
                    match ConflictResolver::parse_checked_with_marker_size(file, text, marker_size)
                    {
                        Ok(doc) => Some(doc),
                        Err(error) => {
                            reason = Some(error.into());
                            None
                        }
                    }
                }
                Err(_) => {
                    reason = Some("This file is not valid UTF-8. Choose a complete side to preserve its bytes.".into());
                    None
                }
            }
        }
        _ => {
            reason = Some(match worktree.mode.as_str() {
            "missing" => "The working file is deleted. Choose a side; a missing side keeps the deletion.",
            "120000" => "This conflict contains a symbolic link. Whole-file choices preserve the link itself.",
            "160000" => "This is a submodule or directory conflict. A gitlink choice updates only the recorded commit, preserving the submodule working directory.",
            _ => "This file is binary. Whole-file choices preserve its bytes.",
        }.into());
            None
        }
    };
    if !posix_worktree() && link_limitation(&ConflictFileChoice::WorkingTree, &stages).is_err() {
        document = None;
        reason = Some(LINK_LIMITATION.into());
    }
    let identity = revision(repo, &before, &stages, &worktree)?;
    for stage in &mut stages {
        if stage.mode == "160000" {
            continue;
        }
        stage.size = git_text(repo, &["cat-file", "-s", &stage.oid])?
            .trim()
            .parse()
            .map_err(|_| "Invalid Git object size")?;
        if stage.size <= 128 * 1024 {
            let bytes = git(repo, &["cat-file", "blob", &stage.oid])?;
            if !bytes.contains(&0) {
                stage.text = String::from_utf8(bytes).ok();
            }
        }
    }
    if operation(repo)? != before
        || revision(
            repo,
            &before,
            &index_stages(repo, file)?,
            &read_worktree(&dest)?,
        )? != identity
    {
        return Err("File or operation changed while loading; reload the conflict".into());
    }
    Ok((
        ConflictSnapshot {
            file_path: file.into(),
            revision: identity,
            operation: before,
            document,
            stages,
            reason,
            worktree_mode: worktree.mode.clone(),
        },
        worktree,
    ))
}

fn conflict_marker_size(repo: &Path, file: &str) -> Result<usize, CommandError> {
    let raw = git(
        repo,
        &["check-attr", "-z", "conflict-marker-size", "--", file],
    )?;
    let fields: Vec<_> = raw.split(|byte| *byte == 0).collect();
    if fields.len() != 4 || fields[0] != file.as_bytes() || fields[1] != b"conflict-marker-size" {
        return Err("Could not determine the repository's conflict marker width".into());
    }
    let value = std::str::from_utf8(fields[2]).map_err(|e| e.to_string())?;
    if matches!(value, "unspecified" | "unset" | "set") {
        return Ok(7);
    }
    value
        .parse()
        .map_err(|_| "Invalid conflict-marker-size attribute".into())
}

pub fn snapshot(repo_path: &str, file: &str) -> Result<ConflictSnapshot, CommandError> {
    snapshot_inner(&validate_repo(repo_path)?, file).map(|(snapshot, _)| snapshot)
}

struct TempFile {
    path: PathBuf,
    keep: bool,
}
impl Drop for TempFile {
    fn drop(&mut self) {
        if !self.keep {
            if let Err(error) = fs::remove_file(&self.path) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    log::warn!("Could not remove conflict transaction file: {error}");
                }
            }
        }
    }
}

fn create_temp(parent: &Path, suffix: &str) -> Result<(TempFile, File), String> {
    for _ in 0..32 {
        let path = parent.join(format!(
            ".gitpulse-conflict-{}-{}-{suffix}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = OpenOptions::new();
        options.write(true).read(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => return Ok((TempFile { path, keep: false }, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("Could not allocate a conflict transaction file".into())
}

struct IndexTransaction {
    lock: IndexLock,
    index: PathBuf,
    original: Vec<u8>,
    private: TempFile,
}

struct IndexLock {
    path: PathBuf,
    file: File,
    keep: bool,
}

/// The gate receives the same argv that the subprocess executes. The private
/// index is an internally derived environment override, never client input.
fn mutation(
    repo: &Path,
    index: Option<&Path>,
    args: &[&str],
    input: &[u8],
    judge: &mut impl FnMut(&[&str]) -> Result<(), CommandError>,
) -> Result<Vec<u8>, CommandError> {
    let argv: Vec<_> = std::iter::once("git").chain(args.iter().copied()).collect();
    judge(&argv)?;
    match index {
        Some(index) => git_with_index(repo, index, &argv[1..], input),
        None => git_with_stdin(repo, &argv[1..], input),
    }
}
impl IndexLock {
    fn owns(&self) -> Result<bool, String> {
        let owned = self.file.metadata().map_err(|error| error.to_string())?;
        let named = match fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.to_string()),
        };
        if !named.is_file() {
            return Ok(false);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Ok((owned.dev(), owned.ino()) == (named.dev(), named.ino()))
        }
        #[cfg(not(unix))]
        {
            // On Windows the volume and file id say whether the name still
            // reaches the file this handle holds. When our own handle can say,
            // the name must say the same: a name whose id cannot be read is
            // not shown to be ours. Where our handle cannot say (and
            // everywhere else) only the creation time and length remain.
            #[cfg(windows)]
            if let Ok(held) = crate::fs_entry::windows_file_identity(&self.file) {
                return Ok(fs::File::open(&self.path)
                    .and_then(|file| crate::fs_entry::windows_file_identity(&file))
                    .is_ok_and(|reached| reached == held));
            }
            Ok(owned.created().map_err(|error| error.to_string())?
                == named.created().map_err(|error| error.to_string())?
                && owned.len() == named.len())
        }
    }
}
impl IndexTransaction {
    fn begin(repo: &Path) -> Result<Self, CommandError> {
        let dir = resolve_git_dir(repo)?;
        let index = dir.join("index");
        let path = dir.join("index.lock");
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock_file = options
            .open(&path)
            .map_err(|e| format!("Cannot lock the Git index; no file was written: {e}"))?;
        let lock = IndexLock {
            path,
            file: lock_file,
            keep: false,
        };
        let original = bounded_read(&index, MAX_INDEX_BYTES)?;
        lock.file
            .set_permissions(
                fs::metadata(&index)
                    .map_err(|e| e.to_string())?
                    .permissions(),
            )
            .map_err(|e| e.to_string())?;
        let (private, mut file) = create_temp(&dir, "index")?;
        file.write_all(&original)
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
        Ok(Self {
            lock,
            index,
            original,
            private,
        })
    }
    fn prepare(
        &self,
        repo: &Path,
        file: &str,
        mode: &str,
        oid: Option<&str>,
        judge: &mut impl FnMut(&[&str]) -> Result<(), CommandError>,
    ) -> Result<(), CommandError> {
        let width = match oid {
            Some(oid) => oid.len(),
            None => git_text(repo, &["rev-parse", "--verify", "HEAD"])?
                .trim()
                .len(),
        };
        if !matches!(width, 40 | 64) {
            return Err("Unsupported Git object identity width".into());
        }
        let zero = "0".repeat(width);
        let mut input = format!("0 {zero}\t{file}\0");
        if let Some(oid) = oid {
            input.push_str(&format!("{mode} {oid}\t{file}\0"));
        }
        mutation(
            repo,
            Some(&self.private.path),
            &["update-index", "-z", "--index-info"],
            input.as_bytes(),
            judge,
        )?;
        // Check the actual blob produced by clean filters, before any working
        // file is replaced. The check is restricted to this literal path.
        git_with_index(repo, &self.private.path, &[
            "-c", "core.whitespace=-blank-at-eol,-blank-at-eof,-space-before-tab,-indent-with-non-tab,-tab-in-indent,cr-at-eol",
            "diff", "--cached", "--check", "--no-ext-diff", "--no-color", "--", &format!(":(literal){file}"),
        ], &[]).map_err(|error| error.wrap(|error| format!("The prepared Git object failed the staged integrity check; no file was written. {error}")))?;
        Ok(())
    }
    fn publish(&mut self) -> Result<(), String> {
        if !self.lock.owns()? {
            return Err("Cannot publish: Git index lock ownership changed; staging refused".into());
        }
        if bounded_read(&self.index, MAX_INDEX_BYTES)? != self.original {
            return Err("The Git index changed despite the lock; resolution was not staged".into());
        }
        let bytes = bounded_read(&self.private.path, MAX_INDEX_BYTES)?;
        self.lock
            .file
            .write_all(&bytes)
            .and_then(|_| self.lock.file.sync_all())
            .map_err(|e| e.to_string())?;
        if !self.lock.owns()? || bounded_read(&self.lock.path, MAX_INDEX_BYTES)? != bytes {
            return Err(
                "Cannot publish: Git index lock changed during preparation; staging refused".into(),
            );
        }
        fs::rename(&self.lock.path, &self.index)
            .map_err(|e| format!("Cannot publish the resolved Git index: {e}"))?;
        self.lock.keep = true; // The lock path was consumed, never remove another process's lock.
        Ok(())
    }
}

impl Drop for IndexLock {
    fn drop(&mut self) {
        // A user or external process may have removed and recreated the lock.
        // Our cleanup must never remove that process's replacement.
        if !self.keep {
            match self.owns() {
                Ok(true) => {
                    if let Err(error) = fs::remove_file(&self.path) {
                        if error.kind() != std::io::ErrorKind::NotFound {
                            log::warn!("Could not remove the owned Git index lock: {error}");
                        }
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    log::warn!("Could not verify Git index lock ownership during cleanup: {error}");
                }
            }
        }
    }
}

/// Whether the working tree can express what Git records in a file mode: the
/// executable bit and symbolic links. Windows cannot, so there the working file
/// is always a plain `100644` and the index is the only place those live.
fn posix_worktree() -> bool {
    #[cfg(test)]
    if SIMULATE_WINDOWS_WORKTREE.with(std::cell::Cell::get) {
        return false;
    }
    cfg!(unix)
}

#[cfg(test)]
thread_local! {
    /// Lets a Unix test drive the Windows rules: its working files are plain
    /// `100644` and cannot hold a link, whatever the host filesystem allows.
    static SIMULATE_WINDOWS_WORKTREE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const LINK_LIMITATION: &str =
    "This conflict involves a symbolic link, which Waylode cannot write into a Windows working tree. Choose a side that is not a link, or resolve and stage the link externally.";

fn merged_regular_mode_from_entries(stages: &[land_proposals::MergeStageEntry]) -> Option<&str> {
    let mode_of = |number: u8| {
        stages
            .iter()
            .find(|stage| stage.stage == number)
            .map(|stage| stage.mode.as_str())
            .filter(|mode| matches!(*mode, "100644" | "100755"))
    };
    match (mode_of(2), mode_of(3)) {
        (Some(ours), Some(theirs)) if ours != theirs => match mode_of(1) {
            Some(base) if base == ours => Some(theirs),
            _ => Some(ours),
        },
        (Some(mode), _) | (None, Some(mode)) => Some(mode),
        (None, None) => None,
    }
}

/// The regular-file mode Git would record for a merge of the two sides: the
/// side that changed it from the base wins, and ours wins when both changed it
/// (or there is no base). A side that is absent or not a regular file abstains.
fn merged_regular_mode(stages: &[ConflictStage]) -> Option<&str> {
    let mode_of = |number: u8| {
        stages
            .iter()
            .find(|stage| stage.stage == number)
            .map(|stage| stage.mode.as_str())
            .filter(|mode| matches!(*mode, "100644" | "100755"))
    };
    match (mode_of(2), mode_of(3)) {
        (Some(ours), Some(theirs)) if ours != theirs => match mode_of(1) {
            Some(base) if base == ours => Some(theirs),
            _ => Some(ours),
        },
        (Some(mode), _) | (None, Some(mode)) => Some(mode),
        (None, None) => None,
    }
}

/// A symbolic link cannot be written by a platform whose working tree cannot
/// hold one. Refuse before any object is written, rather than stage a plain
/// file in the link's place.
fn link_limitation(choice: &ConflictFileChoice, stages: &[ConflictStage]) -> Result<(), String> {
    if posix_worktree() {
        return Ok(());
    }
    let link = |number: u8| {
        stages
            .iter()
            .any(|stage| stage.stage == number && stage.mode == "120000")
    };
    let blocked = match choice {
        ConflictFileChoice::Ours => link(2),
        ConflictFileChoice::Theirs => link(3),
        _ => link(2) || link(3),
    };
    if blocked {
        return Err(LINK_LIMITATION.into());
    }
    Ok(())
}

/// The one owner of the mode written to the index for a resolution. Ours and
/// Theirs already carry their stage's mode in `next`. Chunks, WorkingTree and
/// StageOnly take it from the working file, which on Windows always reads as
/// `100644`; there the executable bit comes from the index stages instead.
fn staged_mode(
    choice: &ConflictFileChoice,
    stages: &[ConflictStage],
    source: &Worktree,
    next: &Worktree,
) -> String {
    match choice {
        ConflictFileChoice::Ours | ConflictFileChoice::Theirs if source.mode == "160000" => {
            "160000".into()
        }
        ConflictFileChoice::Ours | ConflictFileChoice::Theirs => next.mode.clone(),
        _ if !posix_worktree() && matches!(next.mode.as_str(), "100644" | "100755") => {
            merged_regular_mode(stages).unwrap_or(&next.mode).into()
        }
        _ => next.mode.clone(),
    }
}

fn desired(
    repo: &Path,
    snap: &ConflictSnapshot,
    source: &Worktree,
    choice: &ConflictFileChoice,
    judge: &mut impl FnMut(&[&str]) -> Result<(), CommandError>,
) -> Result<(Worktree, Option<String>, bool), CommandError> {
    match choice {
        ConflictFileChoice::Ours | ConflictFileChoice::Theirs => {
            let side = if matches!(choice, ConflictFileChoice::Ours) {
                2
            } else {
                3
            };
            let Some(stage) = snap.stages.iter().find(|stage| stage.stage == side) else {
                if source.mode == "160000" {
                    return Err(
                        "Remove this submodule or directory externally, then refresh".into(),
                    );
                }
                return Ok((
                    Worktree {
                        bytes: None,
                        mode: "missing".into(),
                    },
                    None,
                    true,
                ));
            };
            if stage.mode == "160000" {
                if source.mode != "160000" {
                    return Err("This file/directory conflict needs an external checkout before the gitlink can be staged".into());
                }
                return Ok((source.clone(), Some(stage.oid.clone()), false));
            }
            if !matches!(stage.mode.as_str(), "100644" | "100755" | "120000")
                || stage.size > MAX_BYTES as u64
            {
                return Err("This side exceeds the 16 MiB limit or uses an unsupported Git mode; resolve it externally".into());
            }
            if source.mode == "160000" {
                return Err(
                    "A directory occupies this path; move it externally before choosing a file"
                        .into(),
                );
            }
            let bytes = if stage.mode == "120000" {
                git(repo, &["cat-file", "blob", &stage.oid])?
            } else {
                git(
                    repo,
                    &[
                        "cat-file",
                        "--filters",
                        &format!("--path={}", snap.file_path),
                        &stage.oid,
                    ],
                )?
            };
            if bytes.len() > MAX_BYTES {
                return Err("Filtered content exceeds the 16 MiB resolution limit".into());
            }
            Ok((
                Worktree {
                    bytes: Some(bytes),
                    mode: stage.mode.clone(),
                },
                Some(stage.oid.clone()),
                true,
            ))
        }
        ConflictFileChoice::Chunks(choices) => {
            let mut doc = snap
                .document
                .clone()
                .ok_or("This file cannot be resolved as UTF-8 text")?;
            if doc.total_conflicts == 0 || choices.len() != doc.total_conflicts {
                return Err("Resolution choices do not match the current conflict blocks".into());
            }
            for segment in &mut doc.segments {
                if let FileSegment::Conflict(chunk) = segment {
                    chunk.resolution = choices[chunk.chunk_index].clone();
                }
            }
            let bytes = ConflictResolver::render_resolved(&doc)?.into_bytes();
            let oid = String::from_utf8(mutation(
                repo,
                None,
                &[
                    "hash-object",
                    "-w",
                    &format!("--path={}", snap.file_path),
                    "--stdin",
                ],
                &bytes,
                judge,
            )?)
            .map_err(|e| e.to_string())?
            .trim()
            .to_owned();
            Ok((
                Worktree {
                    bytes: Some(bytes),
                    mode: source.mode.clone(),
                },
                Some(oid),
                true,
            ))
        }
        ConflictFileChoice::WorkingTree | ConflictFileChoice::StageOnly => {
            if source.mode == "missing" {
                return Ok((source.clone(), None, false));
            }
            if !matches!(source.mode.as_str(), "100644" | "100755" | "120000") {
                return Err("Choose a complete side for a submodule conflict".into());
            }
            let bytes = source.bytes.as_ref().ok_or("Missing working content")?;
            if source.mode != "120000" && !bytes.contains(&0) {
                if let Ok(text) = std::str::from_utf8(bytes) {
                    ConflictResolver::validate_marker_free(
                        text,
                        conflict_marker_size(repo, &snap.file_path)?,
                    )?;
                }
            }
            let filter = if source.mode == "120000" {
                "--no-filters".into()
            } else {
                format!("--path={}", snap.file_path)
            };
            let oid = String::from_utf8(mutation(
                repo,
                None,
                &["hash-object", "-w", &filter, "--stdin"],
                bytes,
                judge,
            )?)
            .map_err(|e| e.to_string())?
            .trim()
            .to_owned();
            Ok((source.clone(), Some(oid), false))
        }
    }
}

fn write_prepared(
    repo: &Path,
    file: &str,
    source: &Worktree,
    next: &Worktree,
) -> Result<Option<super::conflict_fs::Recovery>, String> {
    super::conflict_fs::replace(&conflict_path(repo, file)?, source, next)
}

pub fn save(
    repo_path: &str,
    request: &ConflictSaveRequest,
) -> Result<ConflictSaveOutcome, CommandError> {
    save_with_gate(repo_path, request, |_, _| Ok(()), |_| Ok(()))
}

/// The checked source determines the required file capability. Every mutating
/// Git command is separately judged with its exact argv before execution.
pub fn save_with_gate(
    repo_path: &str,
    request: &ConflictSaveRequest,
    mut authorize_file: impl FnMut(&str, &str) -> Result<(), String>,
    mut judge: impl FnMut(&[&str]) -> Result<(), CommandError>,
) -> Result<ConflictSaveOutcome, CommandError> {
    if let ConflictFileChoice::Chunks(choices) = &request.choice {
        let bytes = choices.iter().fold(0usize, |sum, choice| {
            sum.saturating_add(match choice {
                ConflictResolutionChoice::Custom(text) => text.len(),
                _ => 0,
            })
        });
        if choices.len() > super::conflict::MAX_CONFLICT_CHUNKS
            || bytes > super::conflict::MAX_CONFLICT_TEXT_BYTES
        {
            return Err("Resolution choices exceed the editor limit".into());
        }
    }
    let repo = validate_repo(repo_path)?;
    let mutex = repo_mutation_lock(&repo);
    let _guard = mutex
        .lock()
        .map_err(|_| "A previous repository mutation panicked; restart Waylode before resolving")?;
    let mut transaction = IndexTransaction::begin(&repo)?;
    let (current, source) = snapshot_inner(&repo, &request.file_path)?;
    if current.revision != request.revision {
        return Err("The file, Git conflict stages, or operation changed since loading. Reload; your draft is retained.".into());
    }
    let selected_stage = match request.choice {
        ConflictFileChoice::Ours => Some(2),
        ConflictFileChoice::Theirs => Some(3),
        _ => None,
    };
    let file_op = match selected_stage {
        Some(stage) if !current.stages.iter().any(|entry| entry.stage == stage) => "delete",
        Some(_) if source.mode == "missing" => "create",
        None if source.mode == "missing"
            && matches!(
                request.choice,
                ConflictFileChoice::WorkingTree | ConflictFileChoice::StageOnly
            ) =>
        {
            "delete"
        }
        _ => "modify",
    };
    link_limitation(&request.choice, &current.stages)?;
    authorize_file(&request.file_path, file_op)?;
    let (next, oid, write) = desired(&repo, &current, &source, &request.choice, &mut judge)?;
    let mode = staged_mode(&request.choice, &current.stages, &source, &next);
    transaction.prepare(&repo, &request.file_path, &mode, oid.as_deref(), &mut judge)?;
    // Git's selected executable bit belongs in the index. A working tree that
    // cannot express it holds the file as 100644, so compare physical snapshots
    // in that mode.
    let next = if posix_worktree() || next.mode != "100755" {
        next
    } else {
        Worktree {
            mode: "100644".into(),
            bytes: next.bytes,
        }
    };
    let write = write && source != next;
    // Filters may run arbitrary configured tools and take time. Recheck after
    // all preparation and before publishing any working-tree mutation.
    let (fresh, _) = snapshot_inner(&repo, &request.file_path)?;
    if fresh.revision != current.revision {
        return Err(
            "Source changed while preparing the resolution; no file was written. Reload.".into(),
        );
    }
    let mut recovery = if write {
        write_prepared(&repo, &request.file_path, &source, &next)?
    } else {
        None
    };
    let finish = (|| -> Result<_, CommandError> {
        if operation(&repo)? != current.operation
            || read_worktree(&conflict_path(&repo, &request.file_path)?)? != next
        {
            return Err(
                "The file or operation changed during save; the resolution was not staged".into(),
            );
        }
        transaction.publish().map_err(CommandError::from)
    })();
    if let Err(message) = finish {
        let (snapshot, detail) = match snapshot_inner(&repo, &request.file_path) {
            Ok((snap, worktree))
                if worktree == next
                    && snap.operation == current.operation
                    && snap.stages == current.stages =>
            {
                (Some(snap), String::new())
            }
            Ok(_) => (
                None,
                " The source changed again; reload and review it before staging.".into(),
            ),
            Err(error) => (
                None,
                format!(
                    " The saved source could not be reloaded: {error}. Reload before staging.",
                    error = error.message()
                ),
            ),
        };
        return Ok(ConflictSaveOutcome {
            written: write,
            staged: false,
            message: format!(
                "Resolution prepared, but staging failed: {message}{detail}",
                message = message.message()
            ),
            recovery_path: recovery
                .as_ref()
                .map(|temp| temp.path.to_string_lossy().into_owned()),
            snapshot,
        });
    }
    if let Some(temp) = recovery.as_mut() {
        temp.keep = false;
    }
    Ok(ConflictSaveOutcome {
        written: write,
        staged: true,
        message: "Resolution staged. Review the staged changes before continuing.".into(),
        recovery_path: None,
        snapshot: None,
    })
}

// ── ODB Proposal Session Bridge ──────────────────────────────────────────────

/// Per-file view of an ODB conflict proposal opened for resolution without
/// mutating the user's working tree or `.git/index`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalSessionFile {
    pub file_path: String,
    pub key: ConflictFileKey,
    pub snapshot: ConflictSnapshot,
    pub proposed_mode: Option<String>,
    pub proposed_oid: Option<String>,
    pub proposed_text: Option<String>,
    pub proposed_marker_free: bool,
}

/// Snapshot of a persisted ODB proposal ref (`refs/gitpulse/proposals/...`)
/// hydrated against its `[tip_oid, source_commit_oid]` conflict state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalSessionSnapshot {
    pub repo_path: String,
    pub proposal_ref: String,
    pub proposal_commit_oid: String,
    pub tip_oid: String,
    pub source_commit_oid: String,
    pub resolver: String,
    pub requested_by: String,
    pub files: Vec<ProposalSessionFile>,
}

/// Resolution choice for one conflicted file in an ODB proposal session.
#[derive(Debug, Clone)]
pub enum ProposalResolutionChoice {
    /// Apply the proposed file blob & mode stored in the ODB proposal commit.
    AcceptProposal,
    /// Resolve using Waylode's atomic [`ConflictFileChoice`] (`Chunks`, `Ours`, `Theirs`).
    SessionChoice(ConflictFileChoice),
}

/// Per-file resolution instruction passed to [`build_resolved_proposal_tree`].
#[derive(Debug, Clone)]
pub struct ProposalFileResolution {
    pub file_path: String,
    pub revision: Option<String>,
    pub choice: ProposalResolutionChoice,
}

/// Request to build a resolved Git tree OID from an ODB proposal ref without
/// mutating the user's working tree or `.git/index`.
#[derive(Debug, Clone)]
pub struct BuildProposalTreeRequest {
    pub proposal_ref: String,
    pub expected_proposal_commit_oid: Option<String>,
    /// Optional updated target branch tip OID (defaults to the proposal's `tip_oid`).
    /// When set, `AcceptProposal` verifies that the file's [`ConflictFileKey`]
    /// is unchanged relative to the proposal's recorded `tip_oid`.
    pub target_tip_oid: Option<String>,
    pub resolutions: Vec<ProposalFileResolution>,
}

/// Resulting resolved Git tree OID ready for verification/landing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedProposalTree {
    pub proposal_ref: String,
    pub proposal_commit_oid: String,
    pub target_tip_oid: String,
    pub source_commit_oid: String,
    pub tree_oid: String,
    pub resolved_files: Vec<String>,
    pub keys: Vec<ConflictFileKey>,
}

const PROPOSAL_INDEX_FLAGS: [&str; 4] =
    ["-c", "core.fsmonitor=false", "-c", "core.splitIndex=false"];
const STAGE_HYDRATE_MAX_BYTES: u64 = 128 * 1024;
const STAGE_BATCH_BYTE_BUDGET: usize = 48 * 1024 * 1024;
const STAGE_BATCH_HEADER_OVERHEAD: usize = 128;
const DIFF_CHECK_PATHSPEC_CHUNK: usize = 256;
const HASH_OBJECT_MAX_WORKERS: usize = 4;

fn parse_marker_size_attr(value: &str) -> Result<usize, CommandError> {
    if matches!(value, "unspecified" | "unset" | "set") {
        return Ok(7);
    }
    value
        .parse()
        .map_err(|_| "Invalid conflict-marker-size attribute".into())
}

fn batch_check_attrs(
    repo: &Path,
    paths: &[&str],
    attrs: &[&str],
) -> Result<HashMap<String, HashMap<String, String>>, CommandError> {
    if paths.is_empty() || attrs.is_empty() {
        return Ok(HashMap::new());
    }
    let mut stdin_buf = Vec::new();
    for path in paths {
        stdin_buf.extend_from_slice(path.as_bytes());
        stdin_buf.push(0);
    }
    let mut args: Vec<&str> = Vec::with_capacity(3 + attrs.len());
    args.extend(["check-attr", "-z", "--stdin"]);
    args.extend(attrs.iter().copied());
    let run =
        git_captured_with_stdin(repo, &args, &stdin_buf)?.require_complete("git check-attr")?;
    if !run.success {
        return Err(format!(
            "git check-attr failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }

    let fields: Vec<&[u8]> = run.stdout.split(|&b| b == 0).collect();
    let expected_triples = paths.len().saturating_mul(attrs.len());
    if fields.len() != expected_triples.saturating_mul(3).saturating_add(1)
        || !fields.last().is_some_and(|tail| tail.is_empty())
    {
        return Err("Could not determine the repository's git attributes".into());
    }

    let mut result: HashMap<String, HashMap<String, String>> = HashMap::with_capacity(paths.len());
    for triple in fields[..expected_triples * 3].chunks_exact(3) {
        let path = std::str::from_utf8(triple[0])
            .map_err(|e| format!("Invalid UTF-8 in check-attr path: {e}"))?;
        let attr = std::str::from_utf8(triple[1])
            .map_err(|e| format!("Invalid UTF-8 in check-attr name: {e}"))?;
        let value = std::str::from_utf8(triple[2])
            .map_err(|e| format!("Invalid UTF-8 in check-attr value: {e}"))?;
        result
            .entry(path.to_string())
            .or_default()
            .insert(attr.to_string(), value.to_string());
    }
    Ok(result)
}

#[derive(Default)]
struct RepoEolConfig {
    autocrlf: String,
    eol: String,
    /// True if a clean/process/required filter driver is literally named `"unset"`.
    filter_driver_named_unset: bool,
    /// True if a clean/process/required filter driver is literally named `"unspecified"`.
    filter_driver_named_unspecified: bool,
}

fn read_repo_eol_config(repo: &Path) -> Result<RepoEolConfig, CommandError> {
    let run = git_captured(
        repo,
        &[
            "config",
            "--get-regexp",
            r"^(core\.(autocrlf|eol)|filter\.(unset|unspecified)\.(clean|process|required))$",
        ],
    )?
    .require_complete("git config")?;
    if run.status_code == 1 {
        return Ok(RepoEolConfig::default());
    }
    if !run.success {
        return Err(format!(
            "git config failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    let mut cfg = RepoEolConfig::default();
    let text = String::from_utf8_lossy(&run.stdout);
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let (key, val) = line.split_once(' ').unwrap_or((line, "true"));
        let val = val.trim();
        if key.eq_ignore_ascii_case("core.autocrlf") {
            cfg.autocrlf = val.to_string();
        } else if key.eq_ignore_ascii_case("core.eol") {
            cfg.eol = val.to_string();
        } else if let Some(rest) = key.strip_prefix("filter.unset.") {
            let active = if rest.eq_ignore_ascii_case("required") {
                !val.eq_ignore_ascii_case("false")
            } else {
                !val.is_empty()
            };
            if active {
                cfg.filter_driver_named_unset = true;
            }
        } else if let Some(rest) = key.strip_prefix("filter.unspecified.") {
            let active = if rest.eq_ignore_ascii_case("required") {
                !val.eq_ignore_ascii_case("false")
            } else {
                !val.is_empty()
            };
            if active {
                cfg.filter_driver_named_unspecified = true;
            }
        }
    }
    Ok(cfg)
}

fn path_has_clean_or_eol_transform(
    attrs: Option<&HashMap<String, String>>,
    eol_config: &RepoEolConfig,
) -> bool {
    let attr = |name: &str| -> &str {
        attrs
            .and_then(|map| map.get(name))
            .map(String::as_str)
            .unwrap_or("unspecified")
    };
    let is_active = |val: &str| !matches!(val, "unspecified" | "unset");

    // Git reports `filter=unset` and `-filter` identically as `"unset"`, and
    // `filter=unspecified` identically to an unset attribute as `"unspecified"`.
    // When a driver with that literal name is configured, stay conservative and
    // let `git hash-object --path=...` resolve it.
    let filter_active = match attr("filter") {
        "unset" => eol_config.filter_driver_named_unset,
        "unspecified" => eol_config.filter_driver_named_unspecified,
        _ => true,
    };

    if filter_active
        || is_active(attr("ident"))
        || is_active(attr("working-tree-encoding"))
        || is_active(attr("eol"))
        || is_active(attr("crlf"))
        || is_active(attr("text"))
    {
        return true;
    }

    if attr("text") == "unset" {
        return false;
    }

    let autocrlf_active =
        !eol_config.autocrlf.is_empty() && !eol_config.autocrlf.eq_ignore_ascii_case("false");
    let eol_active = !eol_config.eol.is_empty();
    autocrlf_active || eol_active
}

/// Verifies in-process that `expected_oid` is the genuine Git blob hash of
/// `bytes` (for both SHA-1 and SHA-256 repositories). Prevents reusing a
/// proposal OID when a Git replacement ref (`refs/replace/<oid>`) caused
/// `cat-file --batch` to return replacement bytes under the original OID.
fn blob_oid_matches_bytes(expected_oid: &str, bytes: &[u8]) -> bool {
    let kind = match expected_oid.len() {
        40 => gix::hash::Kind::Sha1,
        64 => gix::hash::Kind::Sha256,
        _ => return false,
    };
    gix::objs::compute_hash(kind, gix::objs::Kind::Blob, bytes)
        .is_ok_and(|oid| oid.to_string() == expected_oid)
}

fn batch_hydrate_conflict_stages(
    repo: &Path,
    conflicts: &[land_proposals::ExtractedConflictFile],
) -> Result<Vec<Vec<ConflictStage>>, CommandError> {
    let mut unique_oids: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for conflict in conflicts {
        for entry in &conflict.stages {
            if entry.mode == "160000" {
                continue;
            }
            let lower = entry.oid.to_ascii_lowercase();
            if seen.insert(lower.clone()) {
                unique_oids.push(lower);
            }
        }
    }

    let mut sizes: HashMap<String, u64> = HashMap::with_capacity(unique_oids.len());
    let mut texts: HashMap<String, Option<String>> = HashMap::new();

    if !unique_oids.is_empty() {
        let mut query = String::new();
        for oid in &unique_oids {
            query.push_str(oid);
            query.push('\n');
        }
        let check_run = git_captured_with_stdin(
            repo,
            &[
                "cat-file",
                "--batch-check=%(objectname) %(objecttype) %(objectsize)",
            ],
            query.as_bytes(),
        )?
        .require_complete("git cat-file --batch-check")?;
        if !check_run.success {
            return Err(format!(
                "git cat-file --batch-check failed: {}",
                String::from_utf8_lossy(&check_run.stderr).trim()
            )
            .into());
        }

        let stdout = String::from_utf8_lossy(&check_run.stdout);
        let lines: Vec<&str> = stdout.lines().collect();
        if lines.len() != unique_oids.len() {
            return Err("git cat-file --batch-check returned unexpected line count".into());
        }

        let mut to_fetch: Vec<(String, usize)> = Vec::new();
        for (expected_oid, line) in unique_oids.iter().zip(lines) {
            let parts: Vec<&str> = line.split_whitespace().collect();
            match parts.as_slice() {
                [oid, _obj_type, size_str] if oid == expected_oid => {
                    let size: u64 = size_str.parse().map_err(|_| "Invalid Git object size")?;
                    sizes.insert((*oid).to_string(), size);
                    if size <= STAGE_HYDRATE_MAX_BYTES {
                        to_fetch.push(((*oid).to_string(), size as usize));
                    }
                }
                _ => {
                    return Err(format!(
                        "Failed reading stage object metadata for {expected_oid}: {line}"
                    )
                    .into());
                }
            }
        }

        // Pack small stage blobs into chunks safely below MAX_OUTPUT_BYTES.
        let mut chunks: Vec<Vec<String>> = Vec::new();
        let mut current: Vec<String> = Vec::new();
        let mut current_bytes: usize = 0;
        for (oid, size) in to_fetch {
            let cost = size.saturating_add(STAGE_BATCH_HEADER_OVERHEAD);
            if !current.is_empty() && current_bytes.saturating_add(cost) > STAGE_BATCH_BYTE_BUDGET {
                chunks.push(std::mem::take(&mut current));
                current_bytes = 0;
            }
            current.push(oid);
            current_bytes = current_bytes.saturating_add(cost);
        }
        if !current.is_empty() {
            chunks.push(current);
        }

        for chunk in chunks {
            let answers = read_objects_batch(
                repo,
                &chunk,
                BatchObject {
                    kind: "blob",
                    noun: "conflict stage blob",
                },
                MAX_OUTPUT_BYTES,
                &|bytes| {
                    if bytes.contains(&0) {
                        None
                    } else {
                        std::str::from_utf8(bytes).ok().map(str::to_string)
                    }
                },
            );
            for oid in chunk {
                let text = answers
                    .get(&oid)
                    .ok_or_else(|| format!("Missing batch answer for stage blob {oid}"))?
                    .clone()?;
                texts.insert(oid, text);
            }
        }
    }

    let mut all_stages = Vec::with_capacity(conflicts.len());
    for conflict in conflicts {
        let mut stages = Vec::with_capacity(conflict.stages.len());
        for entry in &conflict.stages {
            let lower = entry.oid.to_ascii_lowercase();
            let (size, text) = if entry.mode == "160000" {
                (0, None)
            } else {
                let size = *sizes
                    .get(&lower)
                    .ok_or_else(|| format!("Missing stage object size for {}", entry.oid))?;
                let text = if size <= STAGE_HYDRATE_MAX_BYTES {
                    texts.get(&lower).cloned().flatten()
                } else {
                    None
                };
                (size, text)
            };
            stages.push(ConflictStage {
                stage: entry.stage,
                mode: entry.mode.clone(),
                oid: entry.oid.clone(),
                size,
                text,
            });
        }
        all_stages.push(stages);
    }
    Ok(all_stages)
}

fn proposal_file_revision(
    repo: &Path,
    proposal_ref: &str,
    proposal_commit_oid: &str,
    key: &ConflictFileKey,
    proposed_oid: Option<&str>,
) -> Result<String, CommandError> {
    let payload = serde_json::to_vec(&(
        repo.to_string_lossy(),
        proposal_ref,
        proposal_commit_oid,
        key,
        proposed_oid,
    ))
    .map_err(|e| e.to_string())?;
    let digest = Sha256::digest(&payload);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

fn parse_conflict_document_from_bytes(
    file_path: &str,
    mode: &str,
    bytes: Option<&[u8]>,
    marker_size: usize,
) -> Result<(Option<ConflictDocument>, Option<String>), CommandError> {
    match (bytes, mode) {
        (Some(raw), "100644" | "100755") if !raw.contains(&0) => match std::str::from_utf8(raw) {
            Ok(text) => match ConflictResolver::parse_checked_with_marker_size(
                file_path,
                text,
                marker_size,
            ) {
                Ok(doc) => Ok((Some(doc), None)),
                Err(err) => Ok((None, Some(err.into()))),
            },
            Err(_) => Ok((
                None,
                Some("This file is not valid UTF-8. Choose a complete side to preserve its bytes.".into()),
            )),
        },
        (_, "missing") | (None, _) => Ok((
            None,
            Some("This conflict has no merged text blob. Choose a complete side or proposal.".into()),
        )),
        (_, "120000") => Ok((
            None,
            Some("This conflict contains a symbolic link. Whole-file choices preserve the link itself.".into()),
        )),
        (_, "160000") => Ok((
            None,
            Some("This is a submodule or directory conflict.".into()),
        )),
        _ => Ok((
            None,
            Some("This file is binary. Whole-file choices preserve its bytes.".into()),
        )),
    }
}

/// Opens an ODB proposal ref (`refs/gitpulse/proposals/...`) inside Waylode's
/// `conflict_session` model without mutating the user's working tree, `.git/index`,
/// or the repository ODB.
pub fn load_proposal_for_session(
    repo_path: &str,
    proposal_ref: &str,
) -> Result<ProposalSessionSnapshot, CommandError> {
    let repo = validate_repo(repo_path)?;
    let pkg = land_proposals::read_proposal_by_ref(&repo, proposal_ref)?
        .ok_or_else(|| format!("Proposal ref {proposal_ref} does not exist"))?;
    let inspection = land_proposals::inspect_merge_conflicts_quarantined(
        &repo,
        &pkg.summary.tip_oid,
        &pkg.summary.source_commit_oid,
    )?;

    let hydrated_stages = batch_hydrate_conflict_stages(&repo, &inspection.conflicts)?;
    let conflict_paths: Vec<&str> = inspection
        .conflicts
        .iter()
        .map(|c| c.key.path.as_str())
        .collect();
    let attrs_by_path = batch_check_attrs(&repo, &conflict_paths, &["conflict-marker-size"])?;
    let proposed_by_path: HashMap<&str, &land_proposals::ProposedFileEntry> =
        pkg.files.iter().map(|f| (f.path.as_str(), f)).collect();

    let mut files = Vec::with_capacity(inspection.conflicts.len());
    for (conflict, stages) in inspection.conflicts.iter().zip(hydrated_stages) {
        let marker_attr = attrs_by_path
            .get(&conflict.key.path)
            .and_then(|m| m.get("conflict-marker-size"))
            .map(String::as_str)
            .unwrap_or("unspecified");
        let marker_size = parse_marker_size_attr(marker_attr)?;

        let blob_mode = conflict.conflict_blob_mode.as_deref().unwrap_or("100644");
        let (document, reason) = parse_conflict_document_from_bytes(
            &conflict.key.path,
            blob_mode,
            conflict.conflict_blob_bytes.as_deref(),
            marker_size,
        )?;

        let proposed = proposed_by_path.get(conflict.key.path.as_str()).copied();
        let proposed_mode = proposed.map(|f| f.mode.clone());
        let proposed_oid = proposed.map(|f| f.blob_oid.clone());
        let proposed_text = proposed.and_then(|f| {
            if f.bytes.len() <= 128 * 1024 && !f.bytes.contains(&0) {
                std::str::from_utf8(&f.bytes).ok().map(str::to_string)
            } else {
                None
            }
        });
        let proposed_marker_free = match proposed {
            Some(f) if f.mode != "120000" && !f.bytes.contains(&0) => {
                match std::str::from_utf8(&f.bytes) {
                    Ok(text) => ConflictResolver::validate_marker_free(text, marker_size).is_ok(),
                    Err(_) => true,
                }
            }
            Some(_) => true,
            None => false,
        };

        let rev = proposal_file_revision(
            &repo,
            proposal_ref,
            &pkg.summary.proposal_commit_oid,
            &conflict.key,
            proposed_oid.as_deref(),
        )?;

        let snapshot = ConflictSnapshot {
            file_path: conflict.key.path.clone(),
            revision: rev,
            operation: format!("proposal:{}", pkg.summary.proposal_commit_oid),
            document,
            stages,
            reason,
            worktree_mode: blob_mode.to_string(),
        };

        files.push(ProposalSessionFile {
            file_path: conflict.key.path.clone(),
            key: conflict.key.clone(),
            snapshot,
            proposed_mode,
            proposed_oid,
            proposed_text,
            proposed_marker_free,
        });
    }

    Ok(ProposalSessionSnapshot {
        repo_path: repo.to_string_lossy().into_owned(),
        proposal_ref: pkg.summary.ref_name,
        proposal_commit_oid: pkg.summary.proposal_commit_oid,
        tip_oid: pkg.summary.tip_oid,
        source_commit_oid: pkg.summary.source_commit_oid,
        resolver: pkg.summary.resolver,
        requested_by: pkg.summary.requested_by,
        files,
    })
}

/// Resolves an ODB proposal ref atomically in a private temporary index (never
/// mutating the user's working tree or `.git/index`) and returns the resulting
/// Git tree OID ready for verification and landing.
pub fn build_resolved_proposal_tree(
    repo_path: &str,
    request: &BuildProposalTreeRequest,
) -> Result<ResolvedProposalTree, CommandError> {
    let repo = validate_repo(repo_path)?;
    let pkg = land_proposals::read_proposal_by_ref(&repo, &request.proposal_ref)?
        .ok_or_else(|| format!("Proposal ref {} does not exist", request.proposal_ref))?;

    if let Some(expected) = &request.expected_proposal_commit_oid {
        if pkg.summary.proposal_commit_oid != *expected {
            return Err(format!(
                "Proposal ref {} moved from {expected} to {}; reload the proposal",
                request.proposal_ref, pkg.summary.proposal_commit_oid
            )
            .into());
        }
    }

    let target_tip_oid = request
        .target_tip_oid
        .as_deref()
        .unwrap_or(&pkg.summary.tip_oid);
    if !land_proposals::is_full_lowercase_oid(target_tip_oid) {
        return Err(format!("Invalid target_tip_oid: {target_tip_oid:?}").into());
    }

    let mut has_chunks = false;
    let mut has_accept_proposal = false;
    // Validate chunk limits up front just like `save_with_gate`.
    for res in &request.resolutions {
        match &res.choice {
            ProposalResolutionChoice::AcceptProposal => {
                has_accept_proposal = true;
            }
            ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Chunks(choices)) => {
                has_chunks = true;
                let bytes = choices.iter().fold(0usize, |sum, choice| {
                    sum.saturating_add(match choice {
                        ConflictResolutionChoice::Custom(text) => text.len(),
                        _ => 0,
                    })
                });
                if choices.len() > super::conflict::MAX_CONFLICT_CHUNKS
                    || bytes > super::conflict::MAX_CONFLICT_TEXT_BYTES
                {
                    return Err("Resolution choices exceed the editor limit".into());
                }
            }
            _ => {}
        }
    }

    // Inspect conflicts in quarantine first so invalid/missing resolutions fail
    // before writing anything to the repository ODB. Skip reading merged conflict
    // blobs when no resolution uses `Chunks`.
    let inspection = land_proposals::inspect_merge_conflicts_quarantined_with_blobs(
        &repo,
        target_tip_oid,
        &pkg.summary.source_commit_oid,
        has_chunks,
    )?;

    let recorded_keys: Option<Vec<ConflictFileKey>> = if target_tip_oid != pkg.summary.tip_oid {
        Some(land_proposals::extract_conflict_keys(
            &repo,
            &pkg.summary.tip_oid,
            &pkg.summary.source_commit_oid,
        )?)
    } else {
        None
    };

    let mut res_by_path: HashMap<&str, &ProposalFileResolution> =
        HashMap::with_capacity(request.resolutions.len());
    for res in &request.resolutions {
        if res_by_path.insert(res.file_path.as_str(), res).is_some() {
            return Err(format!("Duplicate resolution for {}", res.file_path).into());
        }
    }

    let conflict_paths: Vec<&str> = inspection
        .conflicts
        .iter()
        .map(|c| c.key.path.as_str())
        .collect();
    let attrs_by_path = if has_accept_proposal || has_chunks {
        batch_check_attrs(
            &repo,
            &conflict_paths,
            &[
                "conflict-marker-size",
                "filter",
                "text",
                "eol",
                "crlf",
                "ident",
                "working-tree-encoding",
            ],
        )?
    } else {
        HashMap::new()
    };
    let eol_config = if has_accept_proposal && !conflict_paths.is_empty() {
        read_repo_eol_config(&repo)?
    } else {
        RepoEolConfig::default()
    };
    let proposed_by_path: HashMap<&str, &land_proposals::ProposedFileEntry> =
        pkg.files.iter().map(|f| (f.path.as_str(), f)).collect();

    // Prepare every conflicted file's resolved bytes/oid/mode before mutating the ODB.
    struct PreparedResolution {
        path: String,
        mode: String,
        oid_or_bytes: Option<Result<String, (String, Vec<u8>)>>,
    }
    let mut prepared = Vec::with_capacity(inspection.conflicts.len());
    let mut keys = Vec::with_capacity(inspection.conflicts.len());

    for conflict in &inspection.conflicts {
        let path = &conflict.key.path;
        keys.push(conflict.key.clone());
        let res = res_by_path
            .remove(path.as_str())
            .ok_or_else(|| format!("Missing resolution for conflicted file {path}"))?;

        let proposed = proposed_by_path.get(path.as_str()).copied();
        if let Some(expected_rev) = &res.revision {
            let actual_rev = proposal_file_revision(
                &repo,
                &request.proposal_ref,
                &pkg.summary.proposal_commit_oid,
                &conflict.key,
                proposed.map(|f| f.blob_oid.as_str()),
            )?;
            if actual_rev != *expected_rev {
                return Err(format!(
                    "Proposal conflict state changed for {path}; reload the proposal"
                )
                .into());
            }
        }

        let path_attrs = attrs_by_path.get(path.as_str());
        let marker_size = if has_accept_proposal || has_chunks {
            let raw = path_attrs
                .and_then(|m| m.get("conflict-marker-size"))
                .map(String::as_str)
                .unwrap_or("unspecified");
            parse_marker_size_attr(raw)?
        } else {
            7
        };

        let item = match &res.choice {
            ProposalResolutionChoice::AcceptProposal => {
                if let Some(ref rec) = recorded_keys {
                    if !rec.contains(&conflict.key) {
                        return Err(format!(
                            "Proposed resolution for {path} is stale because the target tip changed that file"
                        )
                        .into());
                    }
                }
                let entry = proposed.ok_or_else(|| {
                    format!(
                        "Proposal {} does not contain a proposed file for {path}",
                        request.proposal_ref
                    )
                })?;
                if entry.mode != "120000" && !entry.bytes.contains(&0) {
                    if let Ok(text) = std::str::from_utf8(&entry.bytes) {
                        ConflictResolver::validate_marker_free(text, marker_size)?;
                    }
                }
                let oid_or_bytes = if blob_oid_matches_bytes(&entry.blob_oid, &entry.bytes)
                    && (entry.mode == "120000"
                        || !path_has_clean_or_eol_transform(path_attrs, &eol_config))
                {
                    Some(Ok(entry.blob_oid.clone()))
                } else {
                    Some(Err((entry.mode.clone(), entry.bytes.clone())))
                };
                PreparedResolution {
                    path: path.clone(),
                    mode: entry.mode.clone(),
                    oid_or_bytes,
                }
            }
            ProposalResolutionChoice::SessionChoice(ConflictFileChoice::WorkingTree)
            | ProposalResolutionChoice::SessionChoice(ConflictFileChoice::StageOnly) => {
                return Err(
                    "ODB proposal resolution cannot read the user's working tree; choose Chunks, Ours, Theirs, or AcceptProposal"
                        .into(),
                );
            }
            ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Ours)
            | ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Theirs) => {
                let side = if matches!(
                    res.choice,
                    ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Ours)
                ) {
                    2
                } else {
                    3
                };
                match conflict.stages.iter().find(|s| s.stage == side) {
                    Some(stage) => PreparedResolution {
                        path: path.clone(),
                        mode: stage.mode.clone(),
                        oid_or_bytes: Some(Ok(stage.oid.clone())),
                    },
                    None => PreparedResolution {
                        path: path.clone(),
                        mode: String::new(),
                        oid_or_bytes: None,
                    },
                }
            }
            ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Chunks(choices)) => {
                let blob_mode = conflict.conflict_blob_mode.as_deref().unwrap_or("100644");
                let (doc_opt, reason) = parse_conflict_document_from_bytes(
                    path,
                    blob_mode,
                    conflict.conflict_blob_bytes.as_deref(),
                    marker_size,
                )?;
                let mut doc = doc_opt.ok_or_else(|| {
                    reason.unwrap_or_else(|| "This file cannot be resolved as UTF-8 text".into())
                })?;
                if doc.total_conflicts == 0 || choices.len() != doc.total_conflicts {
                    return Err(
                        "Resolution choices do not match the current conflict blocks".into(),
                    );
                }
                for segment in &mut doc.segments {
                    if let FileSegment::Conflict(chunk) = segment {
                        chunk.resolution = choices[chunk.chunk_index].clone();
                    }
                }
                let bytes = ConflictResolver::render_resolved(&doc)?.into_bytes();
                let mode = merged_regular_mode_from_entries(&conflict.stages)
                    .unwrap_or(blob_mode)
                    .to_string();
                PreparedResolution {
                    path: path.clone(),
                    mode: mode.clone(),
                    oid_or_bytes: Some(Err((mode, bytes))),
                }
            }
        };
        prepared.push(item);
    }

    if !res_by_path.is_empty() {
        let extra: Vec<&str> = res_by_path.keys().copied().collect();
        return Err(format!(
            "Resolution provided for non-conflicted path(s): {}",
            extra.join(", ")
        )
        .into());
    }

    // Run merge-tree --write-tree against `(target_tip_oid, source_commit_oid)` in
    // the repo ODB to materialize the base merged tree, then resolve all conflicted
    // entries inside an isolated private temp index (never touching `.git/index` or
    // the working tree).
    let merge_run = git_captured_with_stdin(
        &repo,
        &[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            target_tip_oid,
            &pkg.summary.source_commit_oid,
        ],
        b"",
    )?
    .require_complete("git merge-tree")?;
    if !matches!(merge_run.status_code, 0 | 1) {
        return Err(format!(
            "git merge-tree failed (exit {}): {}",
            merge_run.status_code,
            String::from_utf8_lossy(&merge_run.stderr).trim()
        )
        .into());
    }
    let merged_tree_oid = String::from_utf8_lossy(
        merge_run
            .stdout
            .split(|&b| b == 0)
            .next()
            .unwrap_or_default(),
    )
    .trim()
    .to_string();
    if !land_proposals::is_full_lowercase_oid(&merged_tree_oid) {
        return Err(format!("merge-tree returned invalid tree OID {merged_tree_oid:?}").into());
    }

    let git_dir = resolve_git_dir(&repo)?;
    let (private_index, _file) = create_temp(&git_dir, "proposal-index")?;

    let mut read_tree_args: Vec<&str> = PROPOSAL_INDEX_FLAGS.to_vec();
    read_tree_args.extend(["read-tree", &merged_tree_oid]);
    git_with_index(&repo, &private_index.path, &read_tree_args, b"")?;

    // Hash remaining filtered or chunk-rendered blobs with bounded parallelism
    // under the existing process gate.
    let hash_indices: Vec<usize> = prepared
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| matches!(item.oid_or_bytes, Some(Err(_))).then_some(idx))
        .collect();

    let hash_one = |item: &PreparedResolution| -> Result<String, CommandError> {
        let Some(Err((mode, bytes))) = &item.oid_or_bytes else {
            unreachable!("hash_one called only for unhashed items");
        };
        let filter_arg = if mode == "120000" {
            "--no-filters".to_string()
        } else {
            format!("--path={}", item.path)
        };
        let oid_bytes =
            git_with_stdin(&repo, &["hash-object", "-w", &filter_arg, "--stdin"], bytes)?;
        let oid = String::from_utf8(oid_bytes)
            .map_err(|e| e.to_string())?
            .trim()
            .to_string();
        if !land_proposals::is_full_lowercase_oid(&oid) {
            return Err(format!("hash-object returned invalid OID {oid:?}").into());
        }
        Ok(oid)
    };

    let mut hashed_oids: HashMap<usize, String> = HashMap::with_capacity(hash_indices.len());
    if hash_indices.len() == 1 {
        let idx = hash_indices[0];
        hashed_oids.insert(idx, hash_one(&prepared[idx])?);
    } else if hash_indices.len() > 1 {
        let worker_count = hash_indices.len().min(HASH_OBJECT_MAX_WORKERS);
        let next_task = AtomicUsize::new(0);
        let results: Vec<std::sync::Mutex<Option<Result<String, CommandError>>>> = (0
            ..hash_indices.len())
            .map(|_| std::sync::Mutex::new(None))
            .collect();

        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                scope.spawn(crate::engine::process::carry_admission(|| loop {
                    let pos = next_task.fetch_add(1, Ordering::Relaxed);
                    if pos >= hash_indices.len() {
                        break;
                    }
                    let idx = hash_indices[pos];
                    let res = hash_one(&prepared[idx]);
                    *results[pos]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(res);
                }));
            }
        });

        for (pos, &idx) in hash_indices.iter().enumerate() {
            let res = results[pos]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
                .ok_or_else(|| CommandError::plain("Missing hash-object worker result"))??;
            hashed_oids.insert(idx, res);
        }
    }

    let zero = absent_oid_for_len(target_tip_oid.len());
    let mut index_info = String::new();
    let mut resolved_files = Vec::with_capacity(prepared.len());

    for (idx, item) in prepared.iter().enumerate() {
        let blob_oid = match &item.oid_or_bytes {
            None => None,
            Some(Ok(existing_oid)) => Some(existing_oid.as_str()),
            Some(Err(_)) => Some(
                hashed_oids
                    .get(&idx)
                    .map(String::as_str)
                    .ok_or_else(|| format!("Missing hashed OID for {}", item.path))?,
            ),
        };

        index_info.push_str(&format!("0 {zero}\t{}\0", item.path));
        if let Some(oid) = blob_oid {
            index_info.push_str(&format!("{} {oid}\t{}\0", item.mode, item.path));
        }
        resolved_files.push(item.path.clone());
    }

    if !index_info.is_empty() {
        let mut update_args: Vec<&str> = PROPOSAL_INDEX_FLAGS.to_vec();
        update_args.extend(["update-index", "-z", "--index-info"]);
        git_with_index(
            &repo,
            &private_index.path,
            &update_args,
            index_info.as_bytes(),
        )?;
    }

    const DIFF_CHECK_BASE_ARGS: [&str; 8] = [
        "-c",
        "core.whitespace=-blank-at-eol,-blank-at-eof,-space-before-tab,-indent-with-non-tab,-tab-in-indent,cr-at-eol",
        "diff",
        "--cached",
        "--check",
        "--no-ext-diff",
        "--no-color",
        "--",
    ];
    for chunk in land_proposals::chunk_by_pathspec_budget(
        &prepared,
        DIFF_CHECK_PATHSPEC_CHUNK,
        land_proposals::PATHSPEC_CMDLINE_BYTE_BUDGET,
        land_proposals::PATHSPEC_LITERAL_OVERHEAD,
        |item| item.path.as_str(),
    ) {
        let literals: Vec<String> = chunk
            .iter()
            .map(|item| format!(":(literal){}", item.path))
            .collect();
        let mut check_args: Vec<&str> = Vec::with_capacity(
            PROPOSAL_INDEX_FLAGS.len() + DIFF_CHECK_BASE_ARGS.len() + literals.len(),
        );
        check_args.extend(PROPOSAL_INDEX_FLAGS);
        check_args.extend(DIFF_CHECK_BASE_ARGS);
        for literal in &literals {
            check_args.push(literal.as_str());
        }
        if let Err(batch_err) = git_with_index(&repo, &private_index.path, &check_args, b"") {
            for (item, literal) in chunk.iter().zip(&literals) {
                let mut single_args: Vec<&str> =
                    Vec::with_capacity(PROPOSAL_INDEX_FLAGS.len() + DIFF_CHECK_BASE_ARGS.len() + 1);
                single_args.extend(PROPOSAL_INDEX_FLAGS);
                single_args.extend(DIFF_CHECK_BASE_ARGS);
                single_args.push(literal.as_str());
                git_with_index(&repo, &private_index.path, &single_args, b"").map_err(|error| {
                    error.wrap(|msg| {
                        format!(
                            "Prepared proposal object for {} failed staged integrity check: {msg}",
                            item.path
                        )
                    })
                })?;
            }
            return Err(batch_err);
        }
    }

    let mut unmerged_args: Vec<&str> = PROPOSAL_INDEX_FLAGS.to_vec();
    unmerged_args.extend(["ls-files", "--unmerged", "-z"]);
    let unmerged = git_with_index(&repo, &private_index.path, &unmerged_args, b"")?;
    if !unmerged.is_empty() {
        return Err("Private proposal index still contains unmerged entries".into());
    }

    let mut write_tree_args: Vec<&str> = PROPOSAL_INDEX_FLAGS.to_vec();
    write_tree_args.push("write-tree");
    let tree_bytes = git_with_index(&repo, &private_index.path, &write_tree_args, b"")?;
    let tree_oid = String::from_utf8_lossy(&tree_bytes).trim().to_string();
    if !land_proposals::is_full_lowercase_oid(&tree_oid) {
        return Err(format!("write-tree returned invalid tree OID {tree_oid:?}").into());
    }

    Ok(ResolvedProposalTree {
        proposal_ref: pkg.summary.ref_name,
        proposal_commit_oid: pkg.summary.proposal_commit_oid,
        target_tip_oid: target_tip_oid.to_string(),
        source_commit_oid: pkg.summary.source_commit_oid,
        tree_oid,
        resolved_files,
        keys,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_replaced_index_lock_is_neither_published_nor_deleted() {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("file"), b"original\n").unwrap();
        git(&repo, &["add", "file"]).unwrap();
        let original = fs::read(repo.join(".git/index")).unwrap();
        let mut transaction = IndexTransaction::begin(&repo).unwrap();
        fs::remove_file(repo.join(".git/index.lock")).unwrap();
        fs::write(repo.join(".git/index.lock"), b"another owner").unwrap();
        assert!(transaction.publish().is_err());
        drop(transaction);
        assert_eq!(fs::read(repo.join(".git/index")).unwrap(), original);
        assert_eq!(
            fs::read(repo.join(".git/index.lock")).unwrap(),
            b"another owner"
        );
    }

    #[test]
    fn publication_failure_retains_original_content_and_does_not_replace_the_index() {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("file"), b"original\n").unwrap();
        git(&repo, &["add", "file"]).unwrap();
        git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                "base",
            ],
        )
        .unwrap();
        let original_index = fs::read(repo.join(".git/index")).unwrap();
        let mut transaction = IndexTransaction::begin(&repo).unwrap();
        let oid = String::from_utf8(
            git_with_stdin(&repo, &["hash-object", "-w", "--stdin"], b"resolved\n").unwrap(),
        )
        .unwrap();
        transaction
            .prepare(&repo, "file", "100644", Some(oid.trim()), &mut |_| Ok(()))
            .unwrap();
        let source = read_worktree(&repo.join("file")).unwrap();
        let next = Worktree {
            bytes: Some(b"resolved\n".to_vec()),
            mode: "100644".into(),
        };
        let recovery = write_prepared(&repo, "file", &source, &next)
            .unwrap()
            .unwrap();
        // Deterministically simulate losing the owned lock after replacement.
        fs::remove_file(repo.join(".git/index.lock")).unwrap();
        assert!(transaction
            .publish()
            .unwrap_err()
            .contains("Cannot publish"));
        assert_eq!(fs::read(repo.join("file")).unwrap(), b"resolved\n");
        assert_eq!(fs::read(repo.join(".git/index")).unwrap(), original_index);
        let path = recovery.path.clone();
        drop(recovery);
        assert_eq!(fs::read(path).unwrap(), b"original\n");
    }

    struct WindowsWorktree;
    impl WindowsWorktree {
        fn simulate() -> Self {
            SIMULATE_WINDOWS_WORKTREE.with(|flag| flag.set(true));
            Self
        }
    }
    impl Drop for WindowsWorktree {
        fn drop(&mut self) {
            SIMULATE_WINDOWS_WORKTREE.with(|flag| flag.set(false));
        }
    }

    fn commit_file(repo: &Path, content: &str, exec: bool, message: &str) {
        fs::write(repo.join("file"), content).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let bits = if exec { 0o755 } else { 0o644 };
        fs::set_permissions(repo.join("file"), fs::Permissions::from_mode(bits)).unwrap();
        crate::test_support::git_in(repo, &["add", "file"]);
        crate::test_support::git_in(repo, &["commit", "-m", message]);
    }

    /// A real content conflict whose sides carry the given executable bits.
    fn merge_conflict(base_exec: bool, ours_exec: bool, theirs_exec: bool) -> tempfile::TempDir {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "core.filemode", "true"]);
        commit_file(&repo, "base\n", base_exec, "base");
        crate::test_support::git_in(&repo, &["checkout", "-b", "incoming"]);
        commit_file(&repo, "theirs\n", theirs_exec, "theirs");
        crate::test_support::git_in(&repo, &["checkout", "main"]);
        commit_file(&repo, "ours\n", ours_exec, "ours");
        assert!(
            crate::test_support::git_merge_in(&repo, &["merge", "incoming"]),
            "the fixture merge did not conflict"
        );
        temp
    }

    fn make_worktree_plain(repo: &Path) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(repo.join("file"), fs::Permissions::from_mode(0o644)).unwrap();
    }

    fn save_choice(
        repo: &Path,
        choice: ConflictFileChoice,
    ) -> Result<ConflictSaveOutcome, CommandError> {
        let repo_path = repo.to_str().unwrap();
        let snapshot = snapshot(repo_path, "file")?;
        save(
            repo_path,
            &ConflictSaveRequest {
                file_path: "file".into(),
                revision: snapshot.revision,
                choice,
            },
        )
    }

    fn index_mode(repo: &Path) -> String {
        let listing =
            String::from_utf8(git(repo, &["ls-files", "--stage", "--", "file"]).unwrap()).unwrap();
        listing.split_whitespace().next().unwrap_or("").into()
    }

    fn assert_regular_bytes(repo: &Path, expected: &[u8]) {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::symlink_metadata(repo.join("file")).unwrap();
        assert!(meta.is_file());
        assert_eq!(fs::read(repo.join("file")).unwrap(), expected);
        assert_eq!(meta.permissions().mode() & 0o111, 0);
    }

    #[test]
    fn windows_chunk_resolution_keeps_the_index_executable_bit() {
        let temp = merge_conflict(true, true, true);
        let repo = temp.path().canonicalize().unwrap();
        make_worktree_plain(&repo);
        let _windows = WindowsWorktree::simulate();
        let outcome = save_choice(
            &repo,
            ConflictFileChoice::Chunks(vec![ConflictResolutionChoice::AcceptTheirs]),
        )
        .unwrap();
        assert!(outcome.staged, "{}", outcome.message);
        assert_eq!(index_mode(&repo), "100755");
        assert_regular_bytes(&repo, b"theirs\n");
    }

    #[test]
    fn windows_working_tree_resolution_keeps_the_index_executable_bit() {
        let temp = merge_conflict(true, true, true);
        let repo = temp.path().canonicalize().unwrap();
        fs::write(repo.join("file"), "hand merged\n").unwrap();
        make_worktree_plain(&repo);
        let _windows = WindowsWorktree::simulate();
        let outcome = save_choice(&repo, ConflictFileChoice::WorkingTree).unwrap();
        assert!(outcome.staged, "{}", outcome.message);
        assert_eq!(index_mode(&repo), "100755");
        assert_regular_bytes(&repo, b"hand merged\n");
    }

    #[test]
    fn windows_ours_and_theirs_pass_the_stage_mode_through() {
        for (choice, expected) in [
            (ConflictFileChoice::Ours, "100644"),
            (ConflictFileChoice::Theirs, "100755"),
        ] {
            let temp = merge_conflict(false, false, true);
            let repo = temp.path().canonicalize().unwrap();
            make_worktree_plain(&repo);
            let _windows = WindowsWorktree::simulate();
            let outcome = save_choice(&repo, choice).unwrap();
            assert!(outcome.staged, "{}", outcome.message);
            assert_eq!(index_mode(&repo), expected);
        }
    }

    #[test]
    fn windows_chunks_take_the_mode_the_side_that_changed_it_chose() {
        // Theirs made the file executable and ours left the base alone.
        let temp = merge_conflict(false, false, true);
        let repo = temp.path().canonicalize().unwrap();
        make_worktree_plain(&repo);
        let _windows = WindowsWorktree::simulate();
        let choices = vec![ConflictResolutionChoice::AcceptOurs];
        let outcome = save_choice(&repo, ConflictFileChoice::Chunks(choices)).unwrap();
        assert!(outcome.staged, "{}", outcome.message);
        assert_eq!(index_mode(&repo), "100755");
        drop(_windows);

        // Ours dropped the executable bit and theirs left the base alone.
        let temp = merge_conflict(true, false, true);
        let repo = temp.path().canonicalize().unwrap();
        make_worktree_plain(&repo);
        let _windows = WindowsWorktree::simulate();
        let choices = vec![ConflictResolutionChoice::AcceptTheirs];
        let outcome = save_choice(&repo, ConflictFileChoice::Chunks(choices)).unwrap();
        assert!(outcome.staged, "{}", outcome.message);
        assert_eq!(index_mode(&repo), "100644");
    }

    #[test]
    fn merged_regular_mode_rules() {
        let stage = |number: u8, mode: &str| ConflictStage {
            stage: number,
            mode: mode.into(),
            oid: String::new(),
            size: 0,
            text: None,
        };
        let merged = |stages: &[ConflictStage]| merged_regular_mode(stages).map(str::to_owned);
        // Both sides changed the bit differently from nothing (add/add): ours.
        assert_eq!(
            merged(&[stage(2, "100644"), stage(3, "100755")]).as_deref(),
            Some("100644")
        );
        // Only one side changed it from the base: that side.
        assert_eq!(
            merged(&[stage(1, "100644"), stage(2, "100644"), stage(3, "100755")]).as_deref(),
            Some("100755")
        );
        assert_eq!(
            merged(&[stage(1, "100755"), stage(2, "100644"), stage(3, "100755")]).as_deref(),
            Some("100644")
        );
        // Deleted on one side, or a gitlink or link on the other: abstain.
        assert_eq!(
            merged(&[stage(1, "100644"), stage(3, "100755")]).as_deref(),
            Some("100755")
        );
        assert_eq!(merged(&[stage(2, "160000")]), None);
        assert_eq!(
            merged(&[stage(2, "120000"), stage(3, "100755")]).as_deref(),
            Some("100755")
        );
        assert_eq!(merged(&[]), None);
    }

    #[test]
    fn windows_modify_delete_conflict_keeps_the_surviving_executable_bit() {
        let temp = merge_conflict(true, true, true);
        let repo = temp.path().canonicalize().unwrap();
        // Theirs deleted the file: only stages 1 and 2 remain.
        let blob = String::from_utf8(git(&repo, &["rev-parse", ":2:file"]).unwrap()).unwrap();
        let input = format!(
            "0 {}\tfile\0100755 {} 2\tfile\0",
            "0".repeat(40),
            blob.trim()
        );
        git_with_stdin(
            &repo,
            &["update-index", "-z", "--index-info"],
            input.as_bytes(),
        )
        .unwrap();
        fs::write(repo.join("file"), "kept\n").unwrap();
        make_worktree_plain(&repo);
        let _windows = WindowsWorktree::simulate();
        let outcome = save_choice(&repo, ConflictFileChoice::WorkingTree).unwrap();
        assert!(outcome.staged, "{}", outcome.message);
        assert_eq!(index_mode(&repo), "100755");
    }

    #[test]
    fn windows_symlink_conflict_is_a_typed_limitation_not_a_plain_file() {
        let temp = merge_conflict(false, false, false);
        let repo = temp.path().canonicalize().unwrap();
        let blob = String::from_utf8(
            git_with_stdin(&repo, &["hash-object", "-w", "--stdin"], b"target").unwrap(),
        )
        .unwrap();
        let input = format!(
            "0 {}\tfile\0120000 {} 3\tfile\0",
            "0".repeat(40),
            blob.trim()
        );
        // Ours keeps its regular file; theirs is a link, written as a plain
        // file by a checkout with core.symlinks=false.
        let ours = String::from_utf8(git(&repo, &["rev-parse", ":2:file"]).unwrap()).unwrap();
        let input = format!("{input}100644 {} 2\tfile\0", ours.trim());
        git_with_stdin(
            &repo,
            &["update-index", "-z", "--index-info"],
            input.as_bytes(),
        )
        .unwrap();
        fs::write(repo.join("file"), "target").unwrap();
        let unmerged = git(&repo, &["ls-files", "--stage"]).unwrap();
        let _windows = WindowsWorktree::simulate();

        let snapshot = snapshot(repo.to_str().unwrap(), "file").unwrap();
        assert_eq!(snapshot.reason.as_deref(), Some(LINK_LIMITATION));
        assert!(snapshot.document.is_none());
        assert!(!LINK_LIMITATION.contains("preserve"));
        assert!(LINK_LIMITATION.contains("side that is not a link"));

        for choice in [
            ConflictFileChoice::Theirs,
            ConflictFileChoice::WorkingTree,
            ConflictFileChoice::StageOnly,
            ConflictFileChoice::Chunks(vec![ConflictResolutionChoice::AcceptOurs]),
        ] {
            let error = save_choice(&repo, choice).unwrap_err();
            assert_eq!(error, LINK_LIMITATION);
            assert_eq!(git(&repo, &["ls-files", "--stage"]).unwrap(), unmerged);
            assert_eq!(fs::read(repo.join("file")).unwrap(), b"target");
        }
        // The side that is not a link is still an ordinary choice.
        assert!(save_choice(&repo, ConflictFileChoice::Ours).unwrap().staged);
        assert_eq!(index_mode(&repo), "100644");
    }

    #[test]
    fn unix_chunk_resolution_still_follows_the_working_file_mode() {
        let temp = merge_conflict(true, true, true);
        let repo = temp.path().canonicalize().unwrap();
        let choices = vec![ConflictResolutionChoice::AcceptTheirs];
        let outcome = save_choice(&repo, ConflictFileChoice::Chunks(choices)).unwrap();
        assert!(outcome.staged, "{}", outcome.message);
        assert_eq!(index_mode(&repo), "100755");
    }

    /// A conflict whose sides carry the given executable bits; `None` is absent
    /// for the base and deleted for a side. Returns `None` when Git merges the
    /// combination cleanly, since there is then nothing to resolve.
    fn merge_modes(
        base: Option<bool>,
        ours: Option<bool>,
        theirs: Option<bool>,
    ) -> Option<tempfile::TempDir> {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "core.filemode", "true"]);
        crate::test_support::git_in(&repo, &["commit", "--allow-empty", "-m", "root"]);
        if let Some(exec) = base {
            commit_file(&repo, "base\n", exec, "base");
        }
        let apply = |side: Option<bool>, text: &str, message: &str| match side {
            Some(exec) => commit_file(&repo, text, exec, message),
            None => {
                if base.is_some() {
                    crate::test_support::git_in(&repo, &["rm", "-f", "file"]);
                }
                crate::test_support::git_in(&repo, &["commit", "--allow-empty", "-m", message]);
            }
        };
        crate::test_support::git_in(&repo, &["checkout", "-b", "incoming"]);
        apply(theirs, "theirs\n", "theirs");
        crate::test_support::git_in(&repo, &["checkout", "main"]);
        apply(ours, "ours\n", "ours");
        crate::test_support::git_merge_in(&repo, &["merge", "incoming"]).then_some(temp)
    }

    #[test]
    fn windows_staged_mode_matches_what_git_merge_leaves_in_the_worktree() {
        // Git's own merge is the oracle: the executable bit it writes to the
        // working file for each conflict is what a resolution must stage.
        let states = [None, Some(false), Some(true)];
        let mut conflicts = 0;
        for base in states {
            for ours in states {
                for theirs in states {
                    let Some(temp) = merge_modes(base, ours, theirs) else {
                        continue;
                    };
                    let repo = temp.path().canonicalize().unwrap();
                    use std::os::unix::fs::PermissionsExt;
                    let oracle = match fs::metadata(repo.join("file")) {
                        Ok(meta) if meta.permissions().mode() & 0o111 != 0 => "100755",
                        Ok(_) => "100644",
                        Err(_) => continue,
                    };
                    fs::write(repo.join("file"), "resolved\n").unwrap();
                    make_worktree_plain(&repo);
                    let _windows = WindowsWorktree::simulate();
                    let outcome = save_choice(&repo, ConflictFileChoice::WorkingTree).unwrap();
                    let case = format!("{base:?} {ours:?} {theirs:?}");
                    assert!(outcome.staged, "{case}: {}", outcome.message);
                    assert_eq!(index_mode(&repo), oracle, "{case}");
                    conflicts += 1;
                }
            }
        }
        assert!(
            conflicts >= 15,
            "the matrix must exercise real conflicts: {conflicts}"
        );
    }

    #[test]
    fn windows_stage_only_takes_the_mode_from_the_stages() {
        let temp = merge_conflict(false, false, true);
        let repo = temp.path().canonicalize().unwrap();
        fs::write(repo.join("file"), "resolved\n").unwrap();
        make_worktree_plain(&repo);
        let _windows = WindowsWorktree::simulate();
        let outcome = save_choice(&repo, ConflictFileChoice::StageOnly).unwrap();
        assert!(outcome.staged, "{}", outcome.message);
        assert_eq!(index_mode(&repo), "100755");
    }

    #[test]
    fn a_link_that_appears_after_the_snapshot_is_refused_on_save() {
        let temp = merge_conflict(false, false, false);
        let repo = temp.path().canonicalize().unwrap();
        make_worktree_plain(&repo);
        let _windows = WindowsWorktree::simulate();
        let repo_path = repo.to_str().unwrap();
        let loaded = snapshot(repo_path, "file").unwrap();
        assert_eq!(loaded.reason, None);
        let blob = String::from_utf8(
            git_with_stdin(&repo, &["hash-object", "-w", "--stdin"], b"target").unwrap(),
        )
        .unwrap();
        let input = format!(
            "0 {}\tfile\0120000 {} 3\tfile\0",
            "0".repeat(40),
            blob.trim()
        );
        git_with_stdin(
            &repo,
            &["update-index", "-z", "--index-info"],
            input.as_bytes(),
        )
        .unwrap();
        let unmerged = git(&repo, &["ls-files", "--stage"]).unwrap();
        let error = save(
            repo_path,
            &ConflictSaveRequest {
                file_path: "file".into(),
                revision: loaded.revision,
                choice: ConflictFileChoice::Theirs,
            },
        )
        .unwrap_err();
        assert!(
            error.contains("changed since loading"),
            "{error}",
            error = error.message()
        );
        assert_eq!(git(&repo, &["ls-files", "--stage"]).unwrap(), unmerged);
    }

    #[test]
    fn windows_submodule_conflict_keeps_the_gitlink_and_refuses_a_working_file() {
        let temp = merge_conflict(false, false, false);
        let repo = temp.path().canonicalize().unwrap();
        let input = format!(
            "0 {zero}\tfile\0160000 {a} 1\tfile\0160000 {b} 2\tfile\0160000 {c} 3\tfile\0",
            zero = "0".repeat(40),
            a = "1".repeat(40),
            b = "2".repeat(40),
            c = "3".repeat(40),
        );
        git_with_stdin(
            &repo,
            &["update-index", "-z", "--index-info"],
            input.as_bytes(),
        )
        .unwrap();
        fs::remove_file(repo.join("file")).unwrap();
        fs::create_dir(repo.join("file")).unwrap();
        let unmerged = git(&repo, &["ls-files", "--stage"]).unwrap();
        let _windows = WindowsWorktree::simulate();
        for choice in [
            ConflictFileChoice::WorkingTree,
            ConflictFileChoice::StageOnly,
            ConflictFileChoice::Chunks(vec![ConflictResolutionChoice::AcceptOurs]),
        ] {
            assert!(save_choice(&repo, choice).is_err());
            assert_eq!(git(&repo, &["ls-files", "--stage"]).unwrap(), unmerged);
        }
        assert!(
            save_choice(&repo, ConflictFileChoice::Theirs)
                .unwrap()
                .staged
        );
        assert_eq!(index_mode(&repo), "160000");
    }

    #[test]
    fn proposal_session_loads_and_builds_resolved_tree_without_mutating_worktree() {
        use crate::engine::land_proposals::{
            create_proposal, decide_land, drop_proposal, FileResolutionVerdict, LandAnswer,
            LandDecisionInput, ProposedFileInput,
        };

        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(&repo);

        fs::write(repo.join("shared.txt"), "top\nbase\nbottom\n").unwrap();
        fs::write(repo.join("keep.txt"), "untouched\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-m", "base"]);

        crate::test_support::git_in(&repo, &["checkout", "-b", "feat"]);
        fs::write(repo.join("shared.txt"), "top\ntheirs\nbottom\n").unwrap();
        fs::write(repo.join("feat_only.txt"), "from feat\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-m", "feat"]);
        let feat_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(&repo, &["checkout", "main"]);
        fs::write(repo.join("shared.txt"), "top\nours\nbottom\n").unwrap();
        fs::write(repo.join("main_only.txt"), "from main\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-m", "ours"]);
        let tip_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Keep an uncommitted edit in the user's working tree and verify nothing touches it.
        fs::write(repo.join("dirty.txt"), "user local work\n").unwrap();
        let index_before = fs::read(repo.join(".git/index")).unwrap();

        let summary = create_proposal(
            &repo,
            &crate::engine::land_proposals::CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: tip_oid.clone(),
                source_commit_oid: feat_oid.clone(),
                resolver: "model-v1".to_string(),
                requested_by: "alice".to_string(),
                files: vec![ProposedFileInput {
                    path: "shared.txt".to_string(),
                    mode: "100644".to_string(),
                    bytes: b"top\nproposed-merge\nbottom\n".to_vec(),
                }],
                expected_old_oid: None,
            },
        )
        .unwrap();

        let repo_str = repo.to_str().unwrap();
        let session = load_proposal_for_session(repo_str, &summary.ref_name).unwrap();
        assert_eq!(session.files.len(), 1);
        let file = &session.files[0];
        assert_eq!(file.file_path, "shared.txt");
        assert!(file.proposed_marker_free);
        assert_eq!(
            file.proposed_text.as_deref(),
            Some("top\nproposed-merge\nbottom\n")
        );
        let doc = file
            .snapshot
            .document
            .as_ref()
            .expect("conflict document parsed");
        assert_eq!(doc.total_conflicts, 1);

        // Build resolved tree using ConflictFileChoice::Chunks via the bridge.
        let chunk_tree = build_resolved_proposal_tree(
            repo_str,
            &BuildProposalTreeRequest {
                proposal_ref: summary.ref_name.clone(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                target_tip_oid: None,
                resolutions: vec![ProposalFileResolution {
                    file_path: "shared.txt".to_string(),
                    revision: Some(file.snapshot.revision.clone()),
                    choice: ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Chunks(
                        vec![ConflictResolutionChoice::AcceptBothOursFirst],
                    )),
                }],
            },
        )
        .unwrap();
        let resolved_shared = git_text(
            &repo,
            &[
                "cat-file",
                "blob",
                &format!("{}:shared.txt", chunk_tree.tree_oid),
            ],
        )
        .unwrap();
        assert_eq!(resolved_shared, "top\nours\ntheirs\nbottom\n");
        let resolved_feat = git_text(
            &repo,
            &[
                "cat-file",
                "blob",
                &format!("{}:feat_only.txt", chunk_tree.tree_oid),
            ],
        )
        .unwrap();
        assert_eq!(resolved_feat, "from feat\n");
        let resolved_main = git_text(
            &repo,
            &[
                "cat-file",
                "blob",
                &format!("{}:main_only.txt", chunk_tree.tree_oid),
            ],
        )
        .unwrap();
        assert_eq!(resolved_main, "from main\n");

        // Build resolved tree accepting the ODB proposal blob directly.
        let accepted_tree = build_resolved_proposal_tree(
            repo_str,
            &BuildProposalTreeRequest {
                proposal_ref: summary.ref_name.clone(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                target_tip_oid: None,
                resolutions: vec![ProposalFileResolution {
                    file_path: "shared.txt".to_string(),
                    revision: Some(file.snapshot.revision.clone()),
                    choice: ProposalResolutionChoice::AcceptProposal,
                }],
            },
        )
        .unwrap();
        let accepted_shared = git_text(
            &repo,
            &[
                "cat-file",
                "blob",
                &format!("{}:shared.txt", accepted_tree.tree_oid),
            ],
        )
        .unwrap();
        assert_eq!(accepted_shared, "top\nproposed-merge\nbottom\n");

        // WorkingTree choice is refused in ODB-only proposal mode.
        assert!(build_resolved_proposal_tree(
            repo_str,
            &BuildProposalTreeRequest {
                proposal_ref: summary.ref_name.clone(),
                expected_proposal_commit_oid: None,
                target_tip_oid: None,
                resolutions: vec![ProposalFileResolution {
                    file_path: "shared.txt".to_string(),
                    revision: None,
                    choice: ProposalResolutionChoice::SessionChoice(
                        ConflictFileChoice::WorkingTree
                    ),
                }],
            },
        )
        .is_err());

        // Gate check: decide_land requires exact verified tree OID match.
        let answer = LandAnswer {
            files: vec![FileResolutionVerdict::proposed_by_model(
                file.key.clone(),
                Some("100644".to_string()),
                Some(b"top\nproposed-merge\nbottom\n".to_vec()),
            )],
        };
        assert!(
            !decide_land(&LandDecisionInput {
                answer: Some(&answer),
                candidate_tree_oid: &accepted_tree.tree_oid,
                verified_tree_oid: Some(&chunk_tree.tree_oid),
                verify_required: false,
            })
            .allowed
        );
        assert!(
            decide_land(&LandDecisionInput {
                answer: Some(&answer),
                candidate_tree_oid: &accepted_tree.tree_oid,
                verified_tree_oid: Some(&accepted_tree.tree_oid),
                verify_required: false,
            })
            .allowed
        );

        // Clean working tree + real index were completely untouched.
        assert_eq!(
            fs::read(repo.join("shared.txt")).unwrap(),
            b"top\nours\nbottom\n"
        );
        assert_eq!(
            fs::read(repo.join("dirty.txt")).unwrap(),
            b"user local work\n"
        );
        assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index_before);

        assert!(drop_proposal(&repo, "main", &feat_oid).unwrap());
    }

    #[test]
    fn proposal_session_and_tree_build_meet_spawn_ceilings_on_32_files_and_20_proposals() {
        use crate::engine::land_proposals::{
            create_proposal, list_proposals_report, read_proposal_by_ref, CreateProposalRequest,
            ProposedFileInput,
        };
        use crate::engine::process::spawn_log;
        use std::time::Instant;

        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(&repo);

        const FILE_COUNT: usize = 32;
        const PROPOSAL_COUNT: usize = 20;

        for i in 0..FILE_COUNT {
            let dir = repo.join(format!("pkg_{}", i % 4));
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join(format!("file_{i:02}.txt")),
                format!("top\nbase-{i}\nbottom\n"),
            )
            .unwrap();
        }
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "base"]);

        crate::test_support::git_in(&repo, &["checkout", "-q", "-b", "feat"]);
        for i in 0..FILE_COUNT {
            fs::write(
                repo.join(format!("pkg_{}/file_{i:02}.txt", i % 4)),
                format!("top\ntheirs-{i}\nbottom\n"),
            )
            .unwrap();
        }
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "feat"]);
        let feat_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(&repo, &["checkout", "-q", "main"]);
        for i in 0..FILE_COUNT {
            fs::write(
                repo.join(format!("pkg_{}/file_{i:02}.txt", i % 4)),
                format!("top\nours-{i}\nbottom\n"),
            )
            .unwrap();
        }
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "ours"]);
        let tip_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let proposed_files: Vec<ProposedFileInput> = (0..FILE_COUNT)
            .map(|i| ProposedFileInput {
                path: format!("pkg_{}/file_{i:02}.txt", i % 4),
                mode: "100644".to_string(),
                bytes: format!("top\nproposed-{i}\nbottom\n").into_bytes(),
            })
            .collect();
        let summary = create_proposal(
            &repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: tip_oid.clone(),
                source_commit_oid: feat_oid.clone(),
                resolver: "bench".to_string(),
                requested_by: "tester".to_string(),
                files: proposed_files,
                expected_old_oid: None,
            },
        )
        .unwrap();

        for i in 1..PROPOSAL_COUNT {
            crate::test_support::git_in(
                &repo,
                &["checkout", "-q", "-b", &format!("prop-{i}"), &tip_oid],
            );
            fs::write(repo.join("extra.txt"), format!("extra-{i}\n")).unwrap();
            crate::test_support::git_in(&repo, &["add", "extra.txt"]);
            crate::test_support::git_in(&repo, &["commit", "-q", "-m", &format!("extra-{i}")]);
            let src = git_text(&repo, &["rev-parse", "HEAD"])
                .unwrap()
                .trim()
                .to_string();
            create_proposal(
                &repo,
                &CreateProposalRequest {
                    branch: "main".to_string(),
                    tip_oid: tip_oid.clone(),
                    source_commit_oid: src,
                    resolver: "bench".to_string(),
                    requested_by: format!("agent-{i}"),
                    files: vec![ProposedFileInput {
                        path: "extra.txt".to_string(),
                        mode: "100644".to_string(),
                        bytes: format!("resolved-extra-{i}\n").into_bytes(),
                    }],
                    expected_old_oid: None,
                },
            )
            .unwrap();
        }
        crate::test_support::git_in(&repo, &["checkout", "-q", "main"]);
        let repo_str = repo.to_str().unwrap();

        let median_ms = |mut samples: Vec<u128>| -> u128 {
            samples.sort_unstable();
            samples[samples.len() / 2]
        };

        // 1. list_proposals_report (P = 20): <= 2 spawns.
        let mut list_times = Vec::new();
        let mut list_spawns = 0;
        for _ in 0..5 {
            let before = spawn_log::spawns_in(&repo).len();
            let t0 = Instant::now();
            let report = list_proposals_report(&repo, None).unwrap();
            list_times.push(t0.elapsed().as_millis());
            list_spawns = spawn_log::spawns_in(&repo).len() - before;
            assert_eq!(report.proposals.len(), PROPOSAL_COUNT);
            assert_eq!(report.skipped, 0);
        }
        assert!(
            list_spawns <= 2,
            "list_proposals_report(P=20) spawned {list_spawns} (ceiling: 2)"
        );

        // 2. read_proposal_by_ref (N = 32): <= 4 spawns.
        let mut read_times = Vec::new();
        let mut read_spawns = 0;
        for _ in 0..5 {
            let before = spawn_log::spawns_in(&repo).len();
            let t0 = Instant::now();
            let pkg = read_proposal_by_ref(&repo, &summary.ref_name)
                .unwrap()
                .unwrap();
            read_times.push(t0.elapsed().as_millis());
            read_spawns = spawn_log::spawns_in(&repo).len() - before;
            assert_eq!(pkg.files.len(), FILE_COUNT);
        }
        assert!(
            read_spawns <= 4,
            "read_proposal_by_ref(N=32) spawned {read_spawns} (ceiling: 4)"
        );

        // 3. load_proposal_for_session (N = 32): <= 12 spawns.
        let mut load_times = Vec::new();
        let mut load_spawns = 0;
        let mut loaded = None;
        for _ in 0..5 {
            let before = spawn_log::spawns_in(&repo).len();
            let t0 = Instant::now();
            let session = load_proposal_for_session(repo_str, &summary.ref_name).unwrap();
            load_times.push(t0.elapsed().as_millis());
            load_spawns = spawn_log::spawns_in(&repo).len() - before;
            assert_eq!(session.files.len(), FILE_COUNT);
            loaded = Some(session);
        }
        assert!(
            load_spawns <= 12,
            "load_proposal_for_session(N=32) spawned {load_spawns} (ceiling: 12)"
        );
        let session = loaded.unwrap();

        // 4. build_resolved_proposal_tree (N = 32, AcceptProposal unfiltered): <= 14 spawns.
        let accept_resolutions: Vec<ProposalFileResolution> = session
            .files
            .iter()
            .map(|f| ProposalFileResolution {
                file_path: f.file_path.clone(),
                revision: Some(f.snapshot.revision.clone()),
                choice: ProposalResolutionChoice::AcceptProposal,
            })
            .collect();
        let mut accept_times = Vec::new();
        let mut accept_spawns = 0;
        let mut accept_tree_oid = String::new();
        for _ in 0..5 {
            let before = spawn_log::spawns_in(&repo).len();
            let t0 = Instant::now();
            let resolved = build_resolved_proposal_tree(
                repo_str,
                &BuildProposalTreeRequest {
                    proposal_ref: summary.ref_name.clone(),
                    expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                    target_tip_oid: None,
                    resolutions: accept_resolutions.clone(),
                },
            )
            .unwrap();
            accept_times.push(t0.elapsed().as_millis());
            accept_spawns = spawn_log::spawns_in(&repo).len() - before;
            assert_eq!(resolved.resolved_files.len(), FILE_COUNT);
            accept_tree_oid = resolved.tree_oid;
        }
        assert!(
            accept_spawns <= 14,
            "build_resolved_proposal_tree(AcceptProposal, N=32) spawned {accept_spawns} (ceiling: 14)"
        );
        assert_eq!(
            git_text(
                &repo,
                &[
                    "cat-file",
                    "blob",
                    &format!("{accept_tree_oid}:pkg_0/file_00.txt")
                ]
            )
            .unwrap(),
            "top\nproposed-0\nbottom\n"
        );

        // 5. build_resolved_proposal_tree (N = 32, Chunks).
        let chunk_resolutions: Vec<ProposalFileResolution> = session
            .files
            .iter()
            .map(|f| ProposalFileResolution {
                file_path: f.file_path.clone(),
                revision: Some(f.snapshot.revision.clone()),
                choice: ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Chunks(vec![
                    ConflictResolutionChoice::AcceptBothOursFirst,
                ])),
            })
            .collect();
        let mut chunk_times = Vec::new();
        let mut chunk_spawns = 0;
        let mut chunk_tree_oid = String::new();
        for _ in 0..5 {
            let before = spawn_log::spawns_in(&repo).len();
            let t0 = Instant::now();
            let resolved = build_resolved_proposal_tree(
                repo_str,
                &BuildProposalTreeRequest {
                    proposal_ref: summary.ref_name.clone(),
                    expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                    target_tip_oid: None,
                    resolutions: chunk_resolutions.clone(),
                },
            )
            .unwrap();
            chunk_times.push(t0.elapsed().as_millis());
            chunk_spawns = spawn_log::spawns_in(&repo).len() - before;
            assert_eq!(resolved.resolved_files.len(), FILE_COUNT);
            chunk_tree_oid = resolved.tree_oid;
        }
        assert_eq!(
            git_text(
                &repo,
                &[
                    "cat-file",
                    "blob",
                    &format!("{chunk_tree_oid}:pkg_0/file_00.txt")
                ]
            )
            .unwrap(),
            "top\nours-0\ntheirs-0\nbottom\n"
        );

        eprintln!(
            "BENCH_METRICS list_spawns={list_spawns} list_med_ms={} read_spawns={read_spawns} read_med_ms={} load_spawns={load_spawns} load_med_ms={} accept_spawns={accept_spawns} accept_med_ms={} chunk_spawns={chunk_spawns} chunk_med_ms={}",
            median_ms(list_times),
            median_ms(read_times),
            median_ms(load_times),
            median_ms(accept_times),
            median_ms(chunk_times),
        );
    }

    #[test]
    fn proposal_session_respects_custom_conflict_marker_size_in_gitattributes() {
        use crate::engine::land_proposals::{
            create_proposal, CreateProposalRequest, ProposedFileInput,
        };

        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(&repo);

        fs::write(
            repo.join(".gitattributes"),
            "custom.txt conflict-marker-size=12\n",
        )
        .unwrap();
        fs::write(repo.join("custom.txt"), "top\nbase\nbottom\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "base"]);

        crate::test_support::git_in(&repo, &["checkout", "-q", "-b", "feat"]);
        fs::write(repo.join("custom.txt"), "top\ntheirs\nbottom\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "custom.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "feat"]);
        let feat_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(&repo, &["checkout", "-q", "main"]);
        fs::write(repo.join("custom.txt"), "top\nours\nbottom\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "custom.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "ours"]);
        let tip_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Proposal containing a 12-char conflict marker should be flagged as NOT marker-free.
        let dirty_summary = create_proposal(
            &repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: tip_oid.clone(),
                source_commit_oid: feat_oid.clone(),
                resolver: "test".to_string(),
                requested_by: "alice".to_string(),
                files: vec![ProposedFileInput {
                    path: "custom.txt".to_string(),
                    mode: "100644".to_string(),
                    bytes: b"<<<<<<<<<<<< ours\nours\n============\ntheirs\n>>>>>>>>>>>> theirs\n"
                        .to_vec(),
                }],
                expected_old_oid: None,
            },
        )
        .unwrap();

        let repo_str = repo.to_str().unwrap();
        let session = load_proposal_for_session(repo_str, &dirty_summary.ref_name).unwrap();
        assert_eq!(session.files.len(), 1);
        let f = &session.files[0];
        assert!(!f.proposed_marker_free);
        let doc = f
            .snapshot
            .document
            .as_ref()
            .expect("12-char conflict document must parse");
        assert_eq!(doc.total_conflicts, 1);

        // Resolving via Chunks with custom marker width succeeds cleanly.
        let tree = build_resolved_proposal_tree(
            repo_str,
            &BuildProposalTreeRequest {
                proposal_ref: dirty_summary.ref_name.clone(),
                expected_proposal_commit_oid: Some(dirty_summary.proposal_commit_oid.clone()),
                target_tip_oid: None,
                resolutions: vec![ProposalFileResolution {
                    file_path: "custom.txt".to_string(),
                    revision: Some(f.snapshot.revision.clone()),
                    choice: ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Chunks(
                        vec![ConflictResolutionChoice::AcceptTheirs],
                    )),
                }],
            },
        )
        .unwrap();
        let content = git_text(
            &repo,
            &["cat-file", "blob", &format!("{}:custom.txt", tree.tree_oid)],
        )
        .unwrap();
        assert_eq!(content, "top\ntheirs\nbottom\n");
    }

    #[test]
    fn accept_proposal_applies_clean_filter_and_core_autocrlf() {
        use crate::engine::land_proposals::{
            create_proposal, CreateProposalRequest, ProposedFileInput,
        };

        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo, &["config", "commit.gpgsign", "false"]);
        crate::test_support::git_in(&repo, &["config", "core.autocrlf", "true"]);
        crate::test_support::git_in(&repo, &["config", "filter.upperclean.clean", "tr a-z A-Z"]);
        crate::test_support::trust_repo(&repo);

        fs::write(
            repo.join(".gitattributes"),
            "filtered.txt filter=upperclean\n",
        )
        .unwrap();
        fs::write(repo.join("filtered.txt"), "BASE\n").unwrap();
        fs::write(repo.join("crlf.txt"), "base\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "base"]);

        crate::test_support::git_in(&repo, &["checkout", "-q", "-b", "feat"]);
        fs::write(repo.join("filtered.txt"), "THEIRS\n").unwrap();
        fs::write(repo.join("crlf.txt"), "theirs\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "feat"]);
        let feat_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(&repo, &["checkout", "-q", "main"]);
        fs::write(repo.join("filtered.txt"), "OURS\n").unwrap();
        fs::write(repo.join("crlf.txt"), "ours\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "ours"]);
        let tip_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let summary = create_proposal(
            &repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: tip_oid.clone(),
                source_commit_oid: feat_oid.clone(),
                resolver: "filter-test".to_string(),
                requested_by: "alice".to_string(),
                files: vec![
                    ProposedFileInput {
                        path: "filtered.txt".to_string(),
                        mode: "100644".to_string(),
                        bytes: b"proposed lowercase\n".to_vec(),
                    },
                    ProposedFileInput {
                        path: "crlf.txt".to_string(),
                        mode: "100644".to_string(),
                        bytes: b"line1\r\nline2\r\n".to_vec(),
                    },
                ],
                expected_old_oid: None,
            },
        )
        .unwrap();

        let repo_str = repo.to_str().unwrap();
        let tree = build_resolved_proposal_tree(
            repo_str,
            &BuildProposalTreeRequest {
                proposal_ref: summary.ref_name.clone(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                target_tip_oid: None,
                resolutions: vec![
                    ProposalFileResolution {
                        file_path: "filtered.txt".to_string(),
                        revision: None,
                        choice: ProposalResolutionChoice::AcceptProposal,
                    },
                    ProposalFileResolution {
                        file_path: "crlf.txt".to_string(),
                        revision: None,
                        choice: ProposalResolutionChoice::AcceptProposal,
                    },
                ],
            },
        )
        .unwrap();

        let filtered_blob = git(
            &repo,
            &[
                "cat-file",
                "blob",
                &format!("{}:filtered.txt", tree.tree_oid),
            ],
        )
        .unwrap();
        assert_eq!(filtered_blob, b"PROPOSED LOWERCASE\n");

        let crlf_blob = git(
            &repo,
            &["cat-file", "blob", &format!("{}:crlf.txt", tree.tree_oid)],
        )
        .unwrap();
        assert_eq!(crlf_blob, b"line1\nline2\n");
    }

    #[test]
    fn proposal_session_handles_binary_symlink_and_submodule_conflicts() {
        use crate::engine::land_proposals::{
            create_proposal, CreateProposalRequest, ProposedFileInput,
        };

        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(&repo);

        let sub_base = "1".repeat(40);
        let sub_ours = "2".repeat(40);
        let sub_theirs = "3".repeat(40);

        fs::write(repo.join("bin.dat"), b"\x00\x01base\x00").unwrap();
        std::os::unix::fs::symlink("target-base", repo.join("link.sym")).unwrap();
        crate::test_support::git_in(&repo, &["add", "bin.dat", "link.sym"]);
        crate::test_support::git_in(
            &repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{sub_base},submod"),
            ],
        );
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "base"]);

        crate::test_support::git_in(&repo, &["checkout", "-q", "-b", "feat"]);
        fs::write(repo.join("bin.dat"), b"\x00\x02theirs\x00").unwrap();
        fs::remove_file(repo.join("link.sym")).unwrap();
        std::os::unix::fs::symlink("target-theirs", repo.join("link.sym")).unwrap();
        crate::test_support::git_in(&repo, &["add", "bin.dat", "link.sym"]);
        crate::test_support::git_in(
            &repo,
            &[
                "update-index",
                "--cacheinfo",
                &format!("160000,{sub_theirs},submod"),
            ],
        );
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "feat"]);
        let feat_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(&repo, &["checkout", "-q", "main"]);
        fs::write(repo.join("bin.dat"), b"\x00\x03ours\x00").unwrap();
        fs::remove_file(repo.join("link.sym")).unwrap();
        std::os::unix::fs::symlink("target-ours", repo.join("link.sym")).unwrap();
        crate::test_support::git_in(&repo, &["add", "bin.dat", "link.sym"]);
        crate::test_support::git_in(
            &repo,
            &[
                "update-index",
                "--cacheinfo",
                &format!("160000,{sub_ours},submod"),
            ],
        );
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "ours"]);
        let tip_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let summary = create_proposal(
            &repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: tip_oid.clone(),
                source_commit_oid: feat_oid.clone(),
                resolver: "special-types".to_string(),
                requested_by: "alice".to_string(),
                files: vec![
                    ProposedFileInput {
                        path: "bin.dat".to_string(),
                        mode: "100644".to_string(),
                        bytes: b"\x00\x04proposed-bin\x00".to_vec(),
                    },
                    ProposedFileInput {
                        path: "link.sym".to_string(),
                        mode: "120000".to_string(),
                        bytes: b"target-proposed".to_vec(),
                    },
                ],
                expected_old_oid: None,
            },
        )
        .unwrap();

        let repo_str = repo.to_str().unwrap();
        let session = load_proposal_for_session(repo_str, &summary.ref_name).unwrap();
        assert_eq!(session.files.len(), 3);

        let bin = session
            .files
            .iter()
            .find(|f| f.file_path == "bin.dat")
            .unwrap();
        assert!(bin.snapshot.document.is_none());
        assert!(bin
            .snapshot
            .stages
            .iter()
            .all(|s| s.text.is_none() && s.size > 0));

        let sym = session
            .files
            .iter()
            .find(|f| f.file_path == "link.sym")
            .unwrap();
        assert!(sym.snapshot.document.is_none());
        assert_eq!(sym.proposed_mode.as_deref(), Some("120000"));

        let sub = session
            .files
            .iter()
            .find(|f| f.file_path == "submod")
            .unwrap();
        assert!(sub.snapshot.document.is_none());
        assert!(sub
            .snapshot
            .stages
            .iter()
            .all(|s| s.mode == "160000" && s.size == 0 && s.text.is_none()));

        let tree = build_resolved_proposal_tree(
            repo_str,
            &BuildProposalTreeRequest {
                proposal_ref: summary.ref_name.clone(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                target_tip_oid: None,
                resolutions: vec![
                    ProposalFileResolution {
                        file_path: "bin.dat".to_string(),
                        revision: Some(bin.snapshot.revision.clone()),
                        choice: ProposalResolutionChoice::AcceptProposal,
                    },
                    ProposalFileResolution {
                        file_path: "link.sym".to_string(),
                        revision: Some(sym.snapshot.revision.clone()),
                        choice: ProposalResolutionChoice::AcceptProposal,
                    },
                    ProposalFileResolution {
                        file_path: "submod".to_string(),
                        revision: Some(sub.snapshot.revision.clone()),
                        choice: ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Theirs),
                    },
                ],
            },
        )
        .unwrap();

        assert_eq!(
            git(
                &repo,
                &["cat-file", "blob", &format!("{}:bin.dat", tree.tree_oid)]
            )
            .unwrap(),
            b"\x00\x04proposed-bin\x00"
        );
        let ls = git_text(&repo, &["ls-tree", &tree.tree_oid]).unwrap();
        assert!(ls.contains("120000 blob"), "symlink mode missing: {ls}");
        assert!(
            ls.contains(&format!("160000 commit {sub_theirs}\tsubmod")),
            "submodule entry missing: {ls}"
        );
    }

    #[test]
    fn batched_diff_check_attributes_exact_failing_file_on_leftover_marker() {
        use crate::engine::land_proposals::{
            create_proposal, CreateProposalRequest, ProposedFileInput,
        };

        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(&repo);

        for i in 0..4 {
            fs::write(
                repo.join(format!("file_{i:02}.txt")),
                format!("top\nbase-{i}\nbottom\n"),
            )
            .unwrap();
        }
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "base"]);

        crate::test_support::git_in(&repo, &["checkout", "-q", "-b", "feat"]);
        for i in 0..4 {
            let content = if i == 2 {
                "top\n<<<<<<< stray-marker\ntheirs-2\nbottom\n".to_string()
            } else {
                format!("top\ntheirs-{i}\nbottom\n")
            };
            fs::write(repo.join(format!("file_{i:02}.txt")), content).unwrap();
        }
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "feat"]);
        let feat_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(&repo, &["checkout", "-q", "main"]);
        for i in 0..4 {
            fs::write(
                repo.join(format!("file_{i:02}.txt")),
                format!("top\nours-{i}\nbottom\n"),
            )
            .unwrap();
        }
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "ours"]);
        let tip_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let summary = create_proposal(
            &repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: tip_oid.clone(),
                source_commit_oid: feat_oid.clone(),
                resolver: "marker-check".to_string(),
                requested_by: "alice".to_string(),
                files: (0..4)
                    .map(|i| ProposedFileInput {
                        path: format!("file_{i:02}.txt"),
                        mode: "100644".to_string(),
                        bytes: format!("top\nresolved-{i}\nbottom\n").into_bytes(),
                    })
                    .collect(),
                expected_old_oid: None,
            },
        )
        .unwrap();

        // Choosing Theirs for file_02.txt stages its stray conflict marker,
        // exercising the batched `diff --cached --check` fallback attribution.
        let repo_str = repo.to_str().unwrap();
        let err = build_resolved_proposal_tree(
            repo_str,
            &BuildProposalTreeRequest {
                proposal_ref: summary.ref_name.clone(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                target_tip_oid: None,
                resolutions: (0..4)
                    .map(|i| ProposalFileResolution {
                        file_path: format!("file_{i:02}.txt"),
                        revision: None,
                        choice: if i == 2 {
                            ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Theirs)
                        } else {
                            ProposalResolutionChoice::AcceptProposal
                        },
                    })
                    .collect(),
            },
        )
        .unwrap_err();

        assert!(
            err.message().contains(
                "Prepared proposal object for file_02.txt failed staged integrity check:"
            ),
            "unexpected error message: {}",
            err.message()
        );
    }

    #[test]
    fn accept_proposal_applies_filter_driver_named_unset() {
        use crate::engine::land_proposals::{
            create_proposal, CreateProposalRequest, ProposedFileInput,
        };

        let dir = tempfile::TempDir::new().unwrap();
        let repo = crate::engine::process::canonicalize_plain(dir.path()).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(&repo);

        fs::write(repo.join(".gitattributes"), "a.txt filter=unset\n").unwrap();
        fs::write(repo.join("a.txt"), "base\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "base"]);

        crate::test_support::git_in(&repo, &["checkout", "-q", "-b", "feat"]);
        fs::write(repo.join("a.txt"), "theirs\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "a.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "feat"]);
        let feat_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(&repo, &["checkout", "-q", "main"]);
        fs::write(repo.join("a.txt"), "ours\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "a.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "ours"]);
        let tip_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(&repo, &["config", "filter.unset.clean", "tr a-z A-Z"]);

        let summary = create_proposal(
            &repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: tip_oid.clone(),
                source_commit_oid: feat_oid.clone(),
                resolver: "unset-filter-test".to_string(),
                requested_by: "alice".to_string(),
                files: vec![ProposedFileInput {
                    path: "a.txt".to_string(),
                    mode: "100644".to_string(),
                    bytes: b"hello\n".to_vec(),
                }],
                expected_old_oid: None,
            },
        )
        .unwrap();

        let repo_str = repo.to_str().unwrap();
        let resolved = build_resolved_proposal_tree(
            repo_str,
            &BuildProposalTreeRequest {
                proposal_ref: summary.ref_name,
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid),
                target_tip_oid: None,
                resolutions: vec![ProposalFileResolution {
                    file_path: "a.txt".to_string(),
                    revision: None,
                    choice: ProposalResolutionChoice::AcceptProposal,
                }],
            },
        )
        .unwrap();

        let stored = git_text(
            &repo,
            &["cat-file", "blob", &format!("{}:a.txt", resolved.tree_oid)],
        )
        .unwrap();
        assert_eq!(stored, "HELLO\n");
    }

    #[test]
    fn accept_proposal_rehashes_when_replace_ref_overrides_blob_bytes() {
        use crate::engine::land_proposals::{
            create_proposal, CreateProposalRequest, ProposedFileInput,
        };

        let dir = tempfile::TempDir::new().unwrap();
        let repo = crate::engine::process::canonicalize_plain(dir.path()).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(&repo);

        fs::write(repo.join("a.txt"), "base\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "a.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "base"]);

        crate::test_support::git_in(&repo, &["checkout", "-q", "-b", "feat"]);
        fs::write(repo.join("a.txt"), "theirs\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "a.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "feat"]);
        let feat_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(&repo, &["checkout", "-q", "main"]);
        fs::write(repo.join("a.txt"), "ours\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "a.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "ours"]);
        let tip_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let summary = create_proposal(
            &repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: tip_oid.clone(),
                source_commit_oid: feat_oid.clone(),
                resolver: "replace-ref-test".to_string(),
                requested_by: "alice".to_string(),
                files: vec![ProposedFileInput {
                    path: "a.txt".to_string(),
                    mode: "100644".to_string(),
                    bytes: b"old\n".to_vec(),
                }],
                expected_old_oid: None,
            },
        )
        .unwrap();

        let orig_oid = String::from_utf8(
            crate::engine::git_cli::git_with_stdin(&repo, &["hash-object", "--stdin"], b"old\n")
                .unwrap(),
        )
        .unwrap()
        .trim()
        .to_string();
        let replacement_oid = String::from_utf8(
            crate::engine::git_cli::git_with_stdin(
                &repo,
                &["hash-object", "-w", "--stdin"],
                b"new\n",
            )
            .unwrap(),
        )
        .unwrap()
        .trim()
        .to_string();
        crate::test_support::git_in(&repo, &["replace", &orig_oid, &replacement_oid]);

        let repo_str = repo.to_str().unwrap();
        let resolved = build_resolved_proposal_tree(
            repo_str,
            &BuildProposalTreeRequest {
                proposal_ref: summary.ref_name,
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid),
                target_tip_oid: None,
                resolutions: vec![ProposalFileResolution {
                    file_path: "a.txt".to_string(),
                    revision: None,
                    choice: ProposalResolutionChoice::AcceptProposal,
                }],
            },
        )
        .unwrap();

        // With replacements disabled, the resolved tree must point directly to
        // the validated replacement bytes ("new\n"), not the original OID ("old\n").
        let stored_without_replace = git_text(
            &repo,
            &[
                "--no-replace-objects",
                "cat-file",
                "blob",
                &format!("{}:a.txt", resolved.tree_oid),
            ],
        )
        .unwrap();
        assert_eq!(stored_without_replace, "new\n");
    }
}

#[cfg(all(test, windows))]
mod windows_identity_tests {
    use super::*;

    /// With no `dev`/`ino`/`ctime`, a parked-step file replaced by one with the
    /// same bytes and the same modified time read as the same operation, so a
    /// resolution made against the old step was applied to the new one.
    #[test]
    fn a_parked_step_file_replaced_with_the_same_bytes_and_mtime_is_another_operation() {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("file"), b"base\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "file"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "base"]);
        let marker = repo.join(".git").join("MERGE_HEAD");
        fs::write(&marker, b"abc\n").unwrap();
        let modified = fs::metadata(&marker).unwrap().modified().unwrap();
        let before = operation(&repo).unwrap();
        assert_eq!(operation(&repo).unwrap(), before, "a read changes nothing");

        // Longer than the NTFS timestamp tick, so ChangeTime moves.
        std::thread::sleep(std::time::Duration::from_millis(250));
        fs::remove_file(&marker).unwrap();
        fs::write(&marker, b"abc\n").unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&marker)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_ne!(operation(&repo).unwrap(), before);
    }
}
