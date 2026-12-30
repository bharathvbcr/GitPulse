// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Conflict writes own a source snapshot, a private index and Git's index lock.
//! Ordinary editor writes must not be used for this transaction: choosing text
//! and staging a later filesystem read can otherwise stage somebody else's edit.

use super::conflict::{ConflictDocument, ConflictResolutionChoice, ConflictResolver, FileSegment};
use crate::engine::git_cli::{
    git, git_captured_with_stdin, git_captured_with_stdin_timeout, git_text, git_with_index,
    git_with_stdin, read_objects_batch, resolve_git_dir, sandbox_join, validate_repo, BatchObject,
};
use crate::engine::git_writer::{absent_oid_for_len, worktree_mutation_lock};
use crate::engine::land_proposals::{self, ConflictFileKey};
use crate::engine::process::MAX_OUTPUT_BYTES;
use crate::harness::{GateArgv, HostCommand};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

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
    Content(String),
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
    read_stage_contents(repo, &mut stages)?;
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

/// Refuses content for `file` that still has a conflict marker line of the width
/// this repository uses there. A link's content is a path, not lines.
pub(crate) fn refuse_conflict_markers(
    repo: &Path,
    file: &str,
    mode: &str,
    bytes: &[u8],
) -> Result<(), CommandError> {
    if mode != "120000" {
        ConflictResolver::validate_bytes_marker_free(bytes, conflict_marker_size(repo, file)?)
            .map_err(|error| format!("{file}: {error}. {MEANT_TO_HAVE_MARKERS}"))?;
    }
    Ok(())
}

/// What to do about a file whose own text looks like a conflict.
const MEANT_TO_HAVE_MARKERS: &str = "If this file is meant to have such lines, give it a larger conflict-marker-size in .gitattributes";

/// [`refuse_conflict_markers`] for a complete side. Marker lines that the base
/// version has as well are the file's own text, so they may stay. Returns whether
/// there are any: `git diff --check` cannot tell them from leftover ones.
fn check_side_for_markers(
    repo: &Path,
    file: &str,
    mode: &str,
    side: &[u8],
    base: impl FnOnce() -> Result<Option<Vec<u8>>, CommandError>,
) -> Result<bool, CommandError> {
    let Err(refused) = refuse_conflict_markers(repo, file, mode, side) else {
        return Ok(false);
    };
    let size = conflict_marker_size(repo, file)?;
    match base()? {
        Some(base) if ConflictResolver::marker_lines_are_in_base(&base, side, size) => Ok(true),
        _ => Err(refused),
    }
}

pub(crate) fn conflict_marker_size(repo: &Path, file: &str) -> Result<usize, CommandError> {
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

/// [`snapshot`] for the editor: conflicts whose markers leave out the common
/// ancestor get it from the index, where Git can still tell what it was.
///
/// It costs a merge of the file, so a caller that goes through many files uses
/// [`snapshot`]. The ancestor is extra: when it cannot be had, there is none.
pub fn snapshot_with_bases(repo_path: &str, file: &str) -> Result<ConflictSnapshot, CommandError> {
    let repo = validate_repo(repo_path)?;
    let (mut snapshot, _) = snapshot_inner(&repo, file)?;
    let wanted = snapshot.document.as_ref().is_some_and(|doc| {
        doc.diagnostics.is_empty()
            && doc.segments.iter().any(|segment| {
                matches!(segment, FileSegment::Conflict(chunk) if chunk.base_content.is_none())
            })
    });
    if wanted {
        match merge_with_ancestor(&repo, file, &snapshot.stages) {
            Ok(Some(merged)) => {
                if let Some(doc) = snapshot.document.as_mut() {
                    ConflictResolver::fill_stage_bases(doc, &merged);
                }
            }
            Ok(None) => {}
            Err(error) => log::debug!("no common ancestor for a conflict: {}", error.message()),
        }
    }
    Ok(snapshot)
}

/// Why a rule may not replace the working file of `snap`: it no longer holds the
/// conflict as Git wrote it, so somebody's own work on it would be lost.
pub(crate) fn edited_since_the_merge(
    repo_path: &str,
    snap: &ConflictSnapshot,
) -> Result<Option<String>, CommandError> {
    let Some(doc) = &snap.document else {
        return Ok(Some(snap.reason.clone().unwrap_or_else(|| {
            "The working file cannot be read as a text conflict".into()
        })));
    };
    if doc.total_conflicts == 0 {
        return Ok(Some(
            "The working file has no conflict markers left, so it was resolved by hand and is not staged yet"
                .into(),
        ));
    }
    let merged = merge_with_ancestor(&validate_repo(repo_path)?, &snap.file_path, &snap.stages)?;
    Ok(match merged {
        Some(merged) if ConflictResolver::same_sides(doc, &merged) => None,
        Some(_) => Some(
            "The working file was edited after the merge, and a rule would overwrite that".into(),
        ),
        None => Some("The working file could not be compared with what Git wrote".into()),
    })
}

/// The marker width [`merge_with_ancestor`] asks for: the widest the parser
/// reads, so that the file's own text is not taken for a marker.
const ANCESTOR_MARKER_SIZE: usize = 256;

/// The three versions in the index merged again by Git, with the ancestor
/// written into each conflict. `None` when the versions are not three text files
/// the editor could show, or Git finds no conflict or cannot merge them.
fn merge_with_ancestor(
    repo: &Path,
    file: &str,
    stages: &[ConflictStage],
) -> Result<Option<ConflictDocument>, CommandError> {
    let mut sides = Vec::with_capacity(3);
    // The order `git merge-file` takes them in: ours, base, theirs.
    for number in [2, 1, 3] {
        let Some(stage) = stages.iter().find(|stage| stage.stage == number) else {
            return Ok(None);
        };
        if !matches!(stage.mode.as_str(), "100644" | "100755")
            || stage.size > super::conflict::MAX_CONFLICT_TEXT_BYTES as u64
        {
            return Ok(None);
        }
        sides.push(stage);
    }
    let mut unread: Vec<String> = sides
        .iter()
        .filter(|stage| stage.text.is_none())
        .map(|stage| stage.oid.to_ascii_lowercase())
        .collect();
    unread.dedup();
    let blobs = if unread.is_empty() {
        Default::default()
    } else {
        read_objects_batch(repo, &unread, STAGE_BLOB, MAX_OUTPUT_BYTES, &<[u8]>::to_vec)
    };
    let mut files = Vec::with_capacity(3);
    for stage in sides {
        let bytes = match &stage.text {
            Some(text) => text.clone().into_bytes(),
            None => match blobs.get(&stage.oid.to_ascii_lowercase()) {
                Some(answer) => answer.clone()?,
                None => return Ok(None),
            },
        };
        let readable = !bytes.contains(&0)
            && std::str::from_utf8(&bytes)
                .is_ok_and(|text| !ConflictResolver::has_marker_line(text, ANCESTOR_MARKER_SIZE));
        if !readable {
            return Ok(None);
        }
        // Not in the Git directory: opening a file must not look like a change
        // to the repository.
        let (temp, mut handle) = create_temp(&std::env::temp_dir(), "side")?;
        handle.write_all(&bytes).map_err(|e| e.to_string())?;
        files.push(temp);
    }
    let paths: Option<Vec<&str>> = files.iter().map(|temp| temp.path.to_str()).collect();
    let Some(paths) = paths else {
        return Ok(None);
    };
    let marker_size = format!("--marker-size={ANCESTOR_MARKER_SIZE}");
    // `git merge` compares with histogram. `git merge-file` can do that from Git
    // 2.44 on, and an older one refuses the option.
    for algorithm in [Some("--diff-algorithm=histogram"), None] {
        let mut args = vec!["merge-file", "-p", "-q", "--diff3", &marker_size];
        args.extend(algorithm);
        args.extend(&paths);
        let run = git_captured_with_stdin_timeout(repo, &args, b"", Duration::from_secs(10))?;
        if run.incomplete.is_some() || run.status_code == 0 {
            return Ok(None);
        }
        // The exit code is the number of conflicts, 127 at most.
        if (1..=127).contains(&run.status_code) {
            let Ok(text) = String::from_utf8(run.stdout) else {
                return Ok(None);
            };
            let merged = ConflictResolver::parse_checked_with_marker_size(
                file,
                &text,
                ANCESTOR_MARKER_SIZE,
            )?;
            return Ok(Some(merged));
        }
    }
    Ok(None)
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
/// `git hash-object -w --path=<file> --stdin`: stores the bytes as git would for
/// `file`, through that path's clean filters.
fn hash_object_filtered(file: &str) -> HostCommand {
    HostCommand::git(["hash-object", "-w"])
        .option_path("--path=", file)
        .word("--stdin")
}

fn mutation(
    repo: &Path,
    index: Option<&Path>,
    command: &HostCommand,
    input: &[u8],
    judge: &mut impl FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<Vec<u8>, CommandError> {
    judge(&command.line())?;
    match index {
        Some(index) => git_with_index(repo, index, &command.args(), input),
        None => git_with_stdin(repo, &command.args(), input),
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
        keeps_marker_lines: bool,
        judge: &mut impl FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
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
            &HostCommand::git(["update-index", "-z", "--index-info"]),
            input.as_bytes(),
            judge,
        )?;
        if keeps_marker_lines {
            return Ok(());
        }
        // Check the actual blob produced by clean filters, before any working
        // file is replaced. The check is restricted to this literal path.
        git_with_index(repo, &self.private.path, &[
            "-c", "core.whitespace=-blank-at-eol,-blank-at-eof,-space-before-tab,-indent-with-non-tab,-tab-in-indent,cr-at-eol",
            "diff", "--cached", "--check", "--no-ext-diff", "--no-color", "--", &format!(":(literal){file}"),
        ], &[]).map_err(|error| error.wrap(|error| format!("The prepared Git object failed the staged integrity check; no file was written. {error}. {MEANT_TO_HAVE_MARKERS}")))?;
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

struct Desired {
    next: Worktree,
    oid: Option<String>,
    write: bool,
    /// A complete side with marker lines its base version had too.
    keeps_marker_lines: bool,
}

fn desired(
    repo: &Path,
    snap: &ConflictSnapshot,
    source: &Worktree,
    choice: &ConflictFileChoice,
    judge: &mut impl FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<Desired, CommandError> {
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
                return Ok(Desired {
                    next: Worktree {
                        bytes: None,
                        mode: "missing".into(),
                    },
                    oid: None,
                    write: true,
                    keeps_marker_lines: false,
                });
            };
            if stage.mode == "160000" {
                if source.mode != "160000" {
                    return Err("This file/directory conflict needs an external checkout before the gitlink can be staged".into());
                }
                return Ok(Desired {
                    next: source.clone(),
                    oid: Some(stage.oid.clone()),
                    write: false,
                    keeps_marker_lines: false,
                });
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
            let filtered = |stage: &ConflictStage| {
                let path = format!("--path={}", snap.file_path);
                git(repo, &["cat-file", "--filters", &path, &stage.oid])
            };
            let bytes = if stage.mode == "120000" {
                git(repo, &["cat-file", "blob", &stage.oid])?
            } else {
                filtered(stage)?
            };
            if bytes.len() > MAX_BYTES {
                return Err("Filtered content exceeds the 16 MiB resolution limit".into());
            }
            let keeps_marker_lines =
                check_side_for_markers(repo, &snap.file_path, &stage.mode, &bytes, || {
                    base_to_compare(&snap.stages, MAX_BYTES)
                        .map(filtered)
                        .transpose()
                })?;
            Ok(Desired {
                next: Worktree {
                    bytes: Some(bytes),
                    mode: stage.mode.clone(),
                },
                oid: Some(stage.oid.clone()),
                write: true,
                keeps_marker_lines,
            })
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
                &hash_object_filtered(&snap.file_path),
                &bytes,
                judge,
            )?)
            .map_err(|e| e.to_string())?
            .trim()
            .to_owned();
            Ok(Desired {
                next: Worktree {
                    bytes: Some(bytes),
                    mode: source.mode.clone(),
                },
                oid: Some(oid),
                write: true,
                keeps_marker_lines: false,
            })
        }
        ConflictFileChoice::Content(text) => {
            if text.len() > MAX_BYTES {
                return Err("Resolved content exceeds the 16 MiB resolution limit".into());
            }
            if source.mode == "160000" {
                return Err(
                    "A directory or submodule occupies this path; resolve it externally".into(),
                );
            }
            if source.mode == "120000" {
                return Err("Symbolic links cannot be resolved with text content".into());
            }
            let bytes = text.as_bytes().to_vec();
            refuse_conflict_markers(repo, &snap.file_path, &source.mode, &bytes)?;
            let oid = String::from_utf8(mutation(
                repo,
                None,
                &hash_object_filtered(&snap.file_path),
                &bytes,
                judge,
            )?)
            .map_err(|e| e.to_string())?
            .trim()
            .to_owned();
            let mode = if matches!(source.mode.as_str(), "100644" | "100755") {
                source.mode.clone()
            } else {
                merged_regular_mode(&snap.stages)
                    .unwrap_or("100644")
                    .to_string()
            };
            Ok(Desired {
                next: Worktree {
                    bytes: Some(bytes),
                    mode,
                },
                oid: Some(oid),
                write: true,
                keeps_marker_lines: false,
            })
        }
        ConflictFileChoice::WorkingTree | ConflictFileChoice::StageOnly => {
            if source.mode == "missing" {
                return Ok(Desired {
                    next: source.clone(),
                    oid: None,
                    write: false,
                    keeps_marker_lines: false,
                });
            }
            if !matches!(source.mode.as_str(), "100644" | "100755" | "120000") {
                return Err("Choose a complete side for a submodule conflict".into());
            }
            let bytes = source.bytes.as_ref().ok_or("Missing working content")?;
            refuse_conflict_markers(repo, &snap.file_path, &source.mode, bytes)?;
            let command = if source.mode == "120000" {
                HostCommand::git(["hash-object", "-w", "--no-filters", "--stdin"])
            } else {
                hash_object_filtered(&snap.file_path)
            };
            let oid = String::from_utf8(mutation(repo, None, &command, bytes, judge)?)
                .map_err(|e| e.to_string())?
                .trim()
                .to_owned();
            Ok(Desired {
                next: source.clone(),
                oid: Some(oid),
                write: false,
                keeps_marker_lines: false,
            })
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

/// Lists all currently unmerged (conflicted) relative paths in `repo`, sorted
/// and deduplicated.
pub fn list_conflicted_paths(repo_path: &str) -> Result<Vec<String>, CommandError> {
    let repo = validate_repo(repo_path)?;
    let raw = git_text(&repo, &["diff", "--name-only", "--diff-filter=U"])?;
    let mut paths: Vec<String> = raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// Whether [`extract_stage_blobs`] reads this side.
fn readable(entry: &&ConflictStage) -> bool {
    entry.mode != "160000" && entry.size <= MAX_BYTES as u64
}

/// The bytes [`extract_stage_blobs`] would read.
pub(crate) fn stage_bytes(snap: &ConflictSnapshot) -> usize {
    snap.stages
        .iter()
        .filter(readable)
        .map(|entry| entry.size as usize)
        .sum()
}

/// A conflict file key with its `base`, `ours` and `theirs` stage blobs, each
/// `None` when that index stage is absent.
pub type StageBlobs = (
    ConflictFileKey,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
);

/// Reads the 3-way index stage blobs (`base`, `ours`, `theirs`) for a conflict
/// snapshot and builds the corresponding [`ConflictFileKey`].
pub fn extract_stage_blobs(
    repo_path: &str,
    snap: &ConflictSnapshot,
) -> Result<StageBlobs, CommandError> {
    let repo = validate_repo(repo_path)?;
    let stage = |num: u8| snap.stages.iter().find(|s| s.stage == num);
    // Every side that is read is read in one `cat-file --batch` (three sides
    // of at most 16 MiB each fit its 64 MiB output bound); a side git did
    // not name in full is read on its own, as all of them used to be.
    let batched: Vec<String> = [1, 2, 3]
        .into_iter()
        .filter_map(stage)
        .filter(readable)
        .map(|entry| entry.oid.to_ascii_lowercase())
        .filter(|oid| full_object_id(oid))
        .collect();
    let blobs = if batched.is_empty() {
        Default::default()
    } else {
        read_objects_batch(
            &repo,
            &batched,
            STAGE_BLOB,
            MAX_OUTPUT_BYTES,
            &<[u8]>::to_vec,
        )
    };
    let read_stage = |entry: Option<&ConflictStage>| -> Result<Option<Vec<u8>>, CommandError> {
        let Some(entry) = entry.filter(readable) else {
            return Ok(None);
        };
        let oid = entry.oid.to_ascii_lowercase();
        if let Some(answer) = blobs.get(&oid) {
            return answer.clone().map(Some);
        }
        let bytes = git(&repo, &["cat-file", "blob", &entry.oid])?;
        Ok(Some(bytes))
    };

    let base_stage = stage(1);
    let ours_stage = stage(2);
    let theirs_stage = stage(3);

    let key = ConflictFileKey::new(
        &snap.file_path,
        base_stage.map(|s| s.oid.as_str()).unwrap_or(""),
        ours_stage.map(|s| s.oid.as_str()).unwrap_or(""),
        theirs_stage.map(|s| s.oid.as_str()).unwrap_or(""),
        base_stage.map(|s| s.mode.as_str()).unwrap_or(""),
        ours_stage.map(|s| s.mode.as_str()).unwrap_or(""),
        theirs_stage.map(|s| s.mode.as_str()).unwrap_or(""),
    );

    let base_bytes = read_stage(base_stage)?;
    let ours_bytes = read_stage(ours_stage)?;
    let theirs_bytes = read_stage(theirs_stage)?;
    Ok((key, base_bytes, ours_bytes, theirs_bytes))
}

/// The checked source determines the required file capability. Every mutating
/// Git command is separately judged with its exact argv before execution.
pub fn save_with_gate(
    repo_path: &str,
    request: &ConflictSaveRequest,
    mut authorize_file: impl FnMut(&str, &str) -> Result<(), String>,
    mut judge: impl FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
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
    if let ConflictFileChoice::Content(text) = &request.choice {
        if text.len() > MAX_BYTES {
            return Err("Resolved content exceeds the 16 MiB resolution limit".into());
        }
    }
    let repo = validate_repo(repo_path)?;
    let mutex = worktree_mutation_lock(&repo);
    let _guard = mutex.lock()?;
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
            && matches!(request.choice, ConflictFileChoice::Content(_)) =>
        {
            "create"
        }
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
    let Desired {
        next,
        oid,
        write,
        keeps_marker_lines,
    } = desired(&repo, &current, &source, &request.choice, &mut judge)?;
    let mode = staged_mode(&request.choice, &current.stages, &source, &next);
    transaction.prepare(
        &repo,
        &request.file_path,
        &mode,
        oid.as_deref(),
        keeps_marker_lines,
        &mut judge,
    )?;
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

/// What a proposal holds for one conflicted file.
///
/// "Holds no markers" says nothing about whether anyone resolved the file or
/// could read it, so a client may preselect [`Self::Resolved`] only. The other
/// acceptable states need an explicit choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProposedFileState {
    /// Marker-free text that differs from what Git left behind, sent in full.
    Resolved,
    /// Text that still contains conflict markers. It cannot be accepted.
    HasMarkers,
    /// Exactly the version `git merge-tree` left in place when it could not
    /// merge: one side of a binary, link or modify/delete conflict. Accepting it
    /// drops the other side.
    LeftByGit,
    /// Content that cannot be shown as text: binary, a link, or too large.
    NotShown,
    /// The proposal has no entry for this path.
    Absent,
}

/// Largest stage or proposed text sent to a client.
const MAX_SHOWN_TEXT_BYTES: usize = 128 * 1024;

/// The state of one proposed file, whether its text was checked and holds no
/// markers, and that text when it can be shown.
fn classify_proposed_file(
    proposed: Option<&land_proposals::ProposedFileEntry>,
    conflict: &land_proposals::ExtractedConflictFile,
    marker_size: usize,
) -> (ProposedFileState, bool, Option<String>) {
    let Some(file) = proposed else {
        return (ProposedFileState::Absent, false, None);
    };
    let regular = matches!(file.mode.as_str(), "100644" | "100755");
    let text = (regular && !file.bytes.contains(&0))
        .then(|| std::str::from_utf8(&file.bytes).ok())
        .flatten();
    let shown = text
        .filter(|text| text.len() <= MAX_SHOWN_TEXT_BYTES)
        .map(str::to_string);
    if regular && ConflictResolver::validate_bytes_marker_free(&file.bytes, marker_size).is_err() {
        return (ProposedFileState::HasMarkers, false, shown);
    }
    let left_by_git = conflict.conflict_blob_bytes.as_deref() == Some(file.bytes.as_slice())
        && conflict
            .conflict_blob_mode
            .as_deref()
            .is_none_or(|mode| mode == file.mode);
    let state = if left_by_git {
        ProposedFileState::LeftByGit
    } else if shown.is_some() {
        ProposedFileState::Resolved
    } else {
        ProposedFileState::NotShown
    };
    (state, text.is_some(), shown)
}

/// The mode for a resolution written as text (`Chunks` or `Content`).
///
/// Text can only replace a regular file. Written at a submodule's mode it
/// becomes a gitlink naming a blob, and at a link's mode the whole text becomes
/// the target; both pass `git diff --check`, so they are refused here, before
/// any object is written. Matches what [`desired`] refuses in a working tree.
fn text_resolution_mode(
    path: &str,
    stages: &[ConflictStage],
    conflict_mode: Option<&str>,
) -> Result<String, CommandError> {
    let sides = stages
        .iter()
        .filter(|stage| stage.stage != 1)
        .map(|stage| stage.mode.as_str());
    for mode in sides.chain(conflict_mode) {
        let kind = match mode {
            "100644" | "100755" => continue,
            "160000" => "a submodule",
            "120000" => "a symbolic link",
            _ => "not a regular file",
        };
        return Err(format!(
            "{path} is {kind} (Git mode {mode}) and cannot be resolved with text; choose Ours or Theirs"
        )
        .into());
    }
    Ok(merged_regular_mode(stages)
        .or(conflict_mode)
        .unwrap_or("100644")
        .to_string())
}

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
    /// Text that was checked and holds no markers. `false` for content that
    /// could not be checked as text; see `proposed_state` for what it is.
    pub proposed_marker_free: bool,
    pub proposed_state: ProposedFileState,
}

/// Snapshot of a persisted ODB proposal ref (`refs/gitpulse/proposals/...`)
/// hydrated against its `[tip_oid, source_commit_oid]` conflict state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalSessionSnapshot {
    pub repo_path: String,
    pub proposal_ref: String,
    pub target_branch: Option<String>,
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

fn hydrate_conflict_stages(
    repo: &Path,
    raw_stages: &[land_proposals::MergeStageEntry],
) -> Result<Vec<ConflictStage>, CommandError> {
    let mut stages: Vec<ConflictStage> = raw_stages
        .iter()
        .map(|entry| ConflictStage {
            stage: entry.stage,
            mode: entry.mode.clone(),
            oid: entry.oid.clone(),
            size: 0,
            text: None,
        })
        .collect();
    read_stage_contents(repo, &mut stages)?;
    Ok(stages)
}

/// The largest side whose text a snapshot carries for the editor.
const STAGE_TEXT_MAX: u64 = 128 * 1024;

const STAGE_BLOB: BatchObject = BatchObject {
    kind: "blob",
    noun: "conflict side",
};

fn full_object_id(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Fills each non-gitlink stage's `size`, and its `text` when it is at most
/// [`STAGE_TEXT_MAX`] bytes, NUL-free and UTF-8.
///
/// This was a `cat-file -s` and then a `cat-file blob` per stage, up to six
/// spawns per conflicted file. It is now one `cat-file --batch-check` for
/// every size and one `cat-file --batch` for the blobs small enough to show,
/// with the same answers: the size comes from the same object header
/// whatever the object's type (as `-s` did), a missing object is an error
/// (as `-s` failing was), and a side read for its text must be a blob (as
/// `cat-file blob` required). A stage id git did not print in full is asked
/// the old way.
fn read_stage_contents(repo: &Path, stages: &mut [ConflictStage]) -> Result<(), CommandError> {
    let wanted: Vec<usize> = (0..stages.len())
        .filter(|&i| stages[i].mode != "160000")
        .collect();
    if wanted.is_empty() {
        return Ok(());
    }
    if !wanted.iter().all(|&i| full_object_id(&stages[i].oid)) {
        for &i in &wanted {
            read_stage_content_alone(repo, &mut stages[i])?;
        }
        return Ok(());
    }
    let oids: Vec<String> = wanted
        .iter()
        .map(|&i| stages[i].oid.to_ascii_lowercase())
        .collect();
    let sizes = object_sizes(repo, &oids)?;
    let mut small: Vec<String> = Vec::new();
    for (&i, size) in wanted.iter().zip(sizes) {
        stages[i].size = size;
        if size <= STAGE_TEXT_MAX {
            small.push(stages[i].oid.to_ascii_lowercase());
        }
    }
    if small.is_empty() {
        return Ok(());
    }
    let blobs = read_objects_batch(repo, &small, STAGE_BLOB, MAX_OUTPUT_BYTES, &<[u8]>::to_vec);
    for &i in &wanted {
        let stage = &mut stages[i];
        if stage.size > STAGE_TEXT_MAX {
            continue;
        }
        let oid = stage.oid.to_ascii_lowercase();
        let bytes = blobs
            .get(&oid)
            .cloned()
            .unwrap_or_else(|| Err(format!("git cat-file answered nothing for {oid}").into()))?;
        if !bytes.contains(&0) {
            stage.text = String::from_utf8(bytes).ok();
        }
    }
    Ok(())
}

/// [`read_stage_contents`] for one stage, one spawn per question.
fn read_stage_content_alone(repo: &Path, stage: &mut ConflictStage) -> Result<(), CommandError> {
    stage.size = git_text(repo, &["cat-file", "-s", &stage.oid])?
        .trim()
        .parse()
        .map_err(|_| "Invalid Git object size")?;
    if stage.size <= STAGE_TEXT_MAX {
        let bytes = git(repo, &["cat-file", "blob", &stage.oid])?;
        if !bytes.contains(&0) {
            stage.text = String::from_utf8(bytes).ok();
        }
    }
    Ok(())
}

/// The size of each of `oids` (full lowercase ids), in order, from one
/// `git cat-file --batch-check`. A missing object, an answer for another id,
/// or a short answer is an error, never a size of zero.
fn object_sizes(repo: &Path, oids: &[String]) -> Result<Vec<u64>, CommandError> {
    let mut query = String::new();
    for oid in oids {
        query.push_str(oid);
        query.push('\n');
    }
    let run = git_captured_with_stdin(
        repo,
        &["cat-file", "--batch-check=%(objectname) %(objectsize)"],
        query.as_bytes(),
    )?
    .require_complete("git cat-file --batch-check")?;
    if !run.success {
        return Err(format!(
            "git cat-file --batch-check failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    let out = String::from_utf8_lossy(&run.stdout);
    let mut lines = out.lines();
    oids.iter()
        .map(|oid| {
            let line = lines
                .next()
                .ok_or_else(|| format!("git cat-file answered nothing for {oid}"))?;
            match line.split_once(' ') {
                Some((name, size)) if name == oid => size
                    .trim()
                    .parse()
                    .map_err(|_| CommandError::from("Invalid Git object size")),
                _ => Err(format!("Git object {oid} could not be read: {line}").into()),
            }
        })
        .collect()
}

/// The base version, when it is a file of at most `limit` bytes.
fn base_to_compare(stages: &[ConflictStage], limit: usize) -> Option<&ConflictStage> {
    stages.iter().find(|stage| {
        stage.stage == 1
            && matches!(stage.mode.as_str(), "100644" | "100755")
            && stage.size <= limit as u64
    })
}

/// [`check_side_for_markers`] for a side of a proposal, which lands as the blob it is.
fn check_proposal_side(
    repo: &Path,
    path: &str,
    stages: &[ConflictStage],
    stage: &ConflictStage,
) -> Result<bool, CommandError> {
    if !matches!(stage.mode.as_str(), "100644" | "100755") {
        return Ok(false);
    }
    if stage.size > MAX_OUTPUT_BYTES as u64 {
        return Err(format!(
            "{path} is larger than 64 MiB, so this side cannot be checked for conflict markers; resolve it in a checkout"
        )
        .into());
    }
    let blob = |stage: &ConflictStage| git(repo, &["cat-file", "blob", &stage.oid]);
    check_side_for_markers(repo, path, &stage.mode, &blob(stage)?, || {
        base_to_compare(stages, MAX_OUTPUT_BYTES)
            .map(blob)
            .transpose()
    })
}

fn proposal_file_revision(
    repo: &Path,
    proposal_ref: &str,
    proposal_commit_oid: &str,
    key: &ConflictFileKey,
    proposed_oid: Option<&str>,
) -> Result<String, CommandError> {
    hash(
        repo,
        &serde_json::to_vec(&(
            repo.to_string_lossy(),
            proposal_ref,
            proposal_commit_oid,
            key,
            proposed_oid,
        ))
        .map_err(|e| e.to_string())?,
    )
}

fn parse_conflict_document_from_bytes(
    repo: &Path,
    file_path: &str,
    mode: &str,
    bytes: Option<&[u8]>,
) -> Result<(Option<ConflictDocument>, Option<String>), CommandError> {
    let marker_size = conflict_marker_size(repo, file_path)?;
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

    let mut files = Vec::with_capacity(inspection.conflicts.len());
    for conflict in &inspection.conflicts {
        let stages = hydrate_conflict_stages(&repo, &conflict.stages)?;
        let blob_mode = conflict.conflict_blob_mode.as_deref().unwrap_or("100644");
        let (document, reason) = parse_conflict_document_from_bytes(
            &repo,
            &conflict.key.path,
            blob_mode,
            conflict.conflict_blob_bytes.as_deref(),
        )?;

        let proposed = pkg.files.iter().find(|f| f.path == conflict.key.path);
        let proposed_mode = proposed.map(|f| f.mode.clone());
        let proposed_oid = proposed.map(|f| f.blob_oid.clone());
        let marker_size = conflict_marker_size(&repo, &conflict.key.path)?;
        let (proposed_state, proposed_marker_free, proposed_text) =
            classify_proposed_file(proposed, conflict, marker_size);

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
            proposed_state,
        });
    }

    let target_branch = git_text(
        &repo,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads/"],
    )
    .ok()
    .and_then(|raw| {
        raw.lines().find_map(|branch| {
            let branch = branch.trim();
            if branch.is_empty() {
                return None;
            }
            land_proposals::branch_proposal_hash(branch)
                .ok()
                .filter(|h| h == &pkg.summary.branch_hash)
                .map(|_| branch.to_string())
        })
    });

    Ok(ProposalSessionSnapshot {
        repo_path: repo.to_string_lossy().into_owned(),
        proposal_ref: pkg.summary.ref_name,
        target_branch,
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

    // Validate chunk limits up front just like `save_with_gate`.
    for res in &request.resolutions {
        if let ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Chunks(choices)) =
            &res.choice
        {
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
    }

    // Inspect conflicts in quarantine first so invalid/missing resolutions fail
    // before writing anything to the repository ODB.
    let inspection = land_proposals::inspect_merge_conflicts_quarantined(
        &repo,
        target_tip_oid,
        &pkg.summary.source_commit_oid,
    )?;
    if inspection.conflict_without_file {
        return Err(
            "Git also reports a conflict that names no file, which a proposal cannot settle. \
             Merge the two branches in a checkout instead"
                .into(),
        );
    }

    let recorded_keys: Option<Vec<ConflictFileKey>> = if target_tip_oid != pkg.summary.tip_oid {
        Some(land_proposals::extract_conflict_keys(
            &repo,
            &pkg.summary.tip_oid,
            &pkg.summary.source_commit_oid,
        )?)
    } else {
        None
    };

    let mut res_by_path: std::collections::HashMap<&str, &ProposalFileResolution> =
        std::collections::HashMap::with_capacity(request.resolutions.len());
    for res in &request.resolutions {
        if res_by_path.insert(res.file_path.as_str(), res).is_some() {
            return Err(format!("Duplicate resolution for {}", res.file_path).into());
        }
    }

    // Prepare every conflicted file's resolved bytes/oid/mode before mutating the ODB.
    struct PreparedResolution {
        path: String,
        mode: String,
        oid_or_bytes: Option<Result<String, (String, Vec<u8>)>>,
        /// See [`check_side_for_markers`].
        keeps_marker_lines: bool,
    }
    let mut prepared = Vec::with_capacity(inspection.conflicts.len());
    let mut keys = Vec::with_capacity(inspection.conflicts.len());

    for conflict in &inspection.conflicts {
        let path = &conflict.key.path;
        keys.push(conflict.key.clone());
        let res = res_by_path
            .remove(path.as_str())
            .ok_or_else(|| format!("Missing resolution for conflicted file {path}"))?;

        let proposed = pkg.files.iter().find(|f| f.path == *path);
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

        let stages = hydrate_conflict_stages(&repo, &conflict.stages)?;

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
                refuse_conflict_markers(&repo, path, &entry.mode, &entry.bytes)?;
                PreparedResolution {
                    path: path.clone(),
                    mode: entry.mode.clone(),
                    oid_or_bytes: Some(Err((entry.mode.clone(), entry.bytes.clone()))),
                    keeps_marker_lines: false,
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
                match stages.iter().find(|s| s.stage == side) {
                    Some(stage) => {
                        let keeps_marker_lines = check_proposal_side(&repo, path, &stages, stage)?;
                        PreparedResolution {
                            path: path.clone(),
                            mode: stage.mode.clone(),
                            oid_or_bytes: Some(Ok(stage.oid.clone())),
                            keeps_marker_lines,
                        }
                    }
                    None => PreparedResolution {
                        path: path.clone(),
                        mode: String::new(),
                        oid_or_bytes: None,
                        keeps_marker_lines: false,
                    },
                }
            }
            ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Chunks(choices)) => {
                let blob_mode = conflict.conflict_blob_mode.as_deref().unwrap_or("100644");
                let (doc_opt, reason) = parse_conflict_document_from_bytes(
                    &repo,
                    path,
                    blob_mode,
                    conflict.conflict_blob_bytes.as_deref(),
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
                let mode =
                    text_resolution_mode(path, &stages, conflict.conflict_blob_mode.as_deref())?;
                let bytes = ConflictResolver::render_resolved(&doc)?.into_bytes();
                PreparedResolution {
                    path: path.clone(),
                    mode: mode.clone(),
                    oid_or_bytes: Some(Err((mode, bytes))),
                    keeps_marker_lines: false,
                }
            }
            ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Content(text)) => {
                if text.len() > MAX_BYTES {
                    return Err("Resolved content exceeds the 16 MiB resolution limit".into());
                }
                let mode =
                    text_resolution_mode(path, &stages, conflict.conflict_blob_mode.as_deref())?;
                refuse_conflict_markers(&repo, path, &mode, text.as_bytes())?;
                PreparedResolution {
                    path: path.clone(),
                    mode: mode.clone(),
                    oid_or_bytes: Some(Err((mode, text.as_bytes().to_vec()))),
                    keeps_marker_lines: false,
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

    let zero = absent_oid_for_len(target_tip_oid.len());
    let mut resolved_files = Vec::with_capacity(prepared.len());

    for item in prepared {
        let blob_oid = match item.oid_or_bytes {
            None => None,
            Some(Ok(existing_oid)) => Some(existing_oid),
            Some(Err((mode, bytes))) => {
                let filter_arg = if mode == "120000" {
                    "--no-filters".to_string()
                } else {
                    format!("--path={}", item.path)
                };
                let oid_bytes = git_with_stdin(
                    &repo,
                    &["hash-object", "-w", &filter_arg, "--stdin"],
                    &bytes,
                )?;
                let oid = String::from_utf8(oid_bytes)
                    .map_err(|e| e.to_string())?
                    .trim()
                    .to_string();
                if !land_proposals::is_full_lowercase_oid(&oid) {
                    return Err(format!("hash-object returned invalid OID {oid:?}").into());
                }
                Some(oid)
            }
        };

        let mut index_info = format!("0 {zero}\t{}\0", item.path);
        if let Some(oid) = &blob_oid {
            index_info.push_str(&format!("{} {oid}\t{}\0", item.mode, item.path));
        }
        let mut update_args: Vec<&str> = PROPOSAL_INDEX_FLAGS.to_vec();
        update_args.extend(["update-index", "-z", "--index-info"]);
        git_with_index(
            &repo,
            &private_index.path,
            &update_args,
            index_info.as_bytes(),
        )?;

        if item.keeps_marker_lines {
            resolved_files.push(item.path);
            continue;
        }
        let literal = format!(":(literal){}", item.path);
        let mut check_args: Vec<&str> = PROPOSAL_INDEX_FLAGS.to_vec();
        check_args.extend([
            "-c",
            "core.whitespace=-blank-at-eol,-blank-at-eof,-space-before-tab,-indent-with-non-tab,-tab-in-indent,cr-at-eol",
            "diff",
            "--cached",
            "--check",
            "--no-ext-diff",
            "--no-color",
            "--",
            &literal,
        ]);
        git_with_index(&repo, &private_index.path, &check_args, b"").map_err(|error| {
            error.wrap(|msg| {
                format!(
                    "Prepared proposal object for {} failed staged integrity check: {msg}. {MEANT_TO_HAVE_MARKERS}",
                    item.path
                )
            })
        })?;
        resolved_files.push(item.path);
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

/// The tree a landing may use: always rebuilt here from the proposal and the
/// per-file resolutions.
///
/// A tree OID supplied by a client is only a claim about that result. It may
/// have been built from another proposal or from choices that changed since, and
/// the landing answer is derived from `resolutions`, so a mismatch is refused.
pub fn build_proposal_tree_for_landing(
    repo_path: &str,
    request: &BuildProposalTreeRequest,
    claimed_tree_oid: Option<&str>,
) -> Result<ResolvedProposalTree, CommandError> {
    let built = build_resolved_proposal_tree(repo_path, request)?;
    match claimed_tree_oid {
        Some(claimed) if claimed != built.tree_oid => Err(format!(
            "The supplied tree {claimed} does not match the resolutions for {}, which build {}. Nothing was landed; build the tree again",
            request.proposal_ref, built.tree_oid
        )
        .into()),
        _ => Ok(built),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Writes `bytes` as a blob and returns its id.
    fn blob(repo: &Path, bytes: &[u8]) -> String {
        let run = git_captured_with_stdin(repo, &["hash-object", "-w", "--stdin"], bytes).unwrap();
        assert!(run.success);
        String::from_utf8(run.stdout).unwrap().trim().to_string()
    }

    fn side(stage: u8, mode: &str, oid: &str) -> ConflictStage {
        ConflictStage {
            stage,
            mode: mode.into(),
            oid: oid.into(),
            size: 0,
            text: None,
        }
    }

    /// The batched read of a conflict's sides must fill exactly what one
    /// `cat-file -s` and one `cat-file blob` per side did — text sides, a NUL
    /// side, a side over the 128 KiB text bound, a non-UTF-8 side, a repeated
    /// blob, a gitlink left alone — in two spawns, not two per side; and a
    /// side whose object is missing is an error either way.
    #[test]
    fn batched_stage_reads_match_one_read_per_side() {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        let text = blob(&repo, b"base\nline\n");
        let binary = blob(&repo, b"bin\0ary");
        let large = blob(&repo, "x\n".repeat(70 * 1024).as_bytes());
        let latin1 = blob(&repo, b"caf\xe9\n");
        let empty = blob(&repo, b"");
        let head_like = "0123456789abcdef0123456789abcdef01234567";
        let cases: Vec<Vec<ConflictStage>> = vec![
            vec![
                side(1, "100644", &text),
                side(2, "100644", &binary),
                side(3, "100755", &large),
            ],
            vec![
                side(1, "100644", &latin1),
                side(2, "120000", &text),
                side(3, "100644", &text),
            ],
            vec![side(2, "160000", head_like), side(3, "100644", &empty)],
            vec![side(1, "160000", head_like)],
            // Upper case is still the object; git answers in lower case.
            vec![side(2, "100644", &text.to_ascii_uppercase())],
        ];
        for (index, case) in cases.into_iter().enumerate() {
            let mut alone = case.clone();
            for stage in alone.iter_mut().filter(|s| s.mode != "160000") {
                read_stage_content_alone(&repo, stage).unwrap();
            }
            let mut batched = case.clone();
            let (result, labels) = crate::engine::process::spawn_labels_during(|| {
                read_stage_contents(&repo, &mut batched)
            });
            result.unwrap();
            assert_eq!(batched, alone, "case {index}");
            let read = case.iter().filter(|s| s.mode != "160000").count();
            assert!(
                labels.len() <= 2 && (read == 0) == labels.is_empty(),
                "case {index}: {labels:?}"
            );
        }

        let missing = "fedcba9876543210fedcba9876543210fedcba98";
        let mut alone = side(1, "100644", missing);
        assert!(read_stage_content_alone(&repo, &mut alone).is_err());
        let mut batched = vec![side(1, "100644", &text), side(2, "100644", missing)];
        assert!(read_stage_contents(&repo, &mut batched).is_err());
    }

    /// `extract_stage_blobs` reads every side in one `cat-file --batch` and
    /// returns the bytes a per-side `cat-file blob` returns.
    #[test]
    fn stage_blobs_are_read_in_one_batch() {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::trust_repo(&repo);
        let sides = [
            b"base\n".to_vec(),
            b"ours\0bin".to_vec(),
            b"theirs\n".to_vec(),
        ];
        let mut stages: Vec<ConflictStage> = sides
            .iter()
            .zip(1u8..)
            .map(|(bytes, stage)| side(stage, "100644", &blob(&repo, bytes)))
            .collect();
        read_stage_contents(&repo, &mut stages).unwrap();
        let snap = ConflictSnapshot {
            file_path: "f.txt".into(),
            revision: String::new(),
            operation: String::new(),
            document: None,
            stages,
            reason: None,
            worktree_mode: "100644".into(),
        };
        let (blobs, labels) = crate::engine::process::spawn_labels_during(|| {
            extract_stage_blobs(repo.to_str().unwrap(), &snap)
        });
        let (_, base, ours, theirs) = blobs.unwrap();
        assert_eq!(base.as_deref(), Some(&sides[0][..]));
        assert_eq!(ours.as_deref(), Some(&sides[1][..]));
        assert_eq!(theirs.as_deref(), Some(&sides[2][..]));
        let cat_files = labels
            .iter()
            .filter(|l| l.as_str() == "git cat-file")
            .count();
        assert_eq!(cat_files, 1, "{labels:?}");
    }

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
            .prepare(
                &repo,
                "file",
                "100644",
                Some(oid.trim()),
                false,
                &mut |_| Ok(()),
            )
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

    /// `f.txt` in conflict between two branches, with Git's default markers.
    fn text_conflict(base: &str, ours: &str, theirs: &str) -> tempfile::TempDir {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        let commit = |content: &str| {
            fs::write(repo.join("f.txt"), content).unwrap();
            crate::test_support::git_in(&repo, &["add", "f.txt"]);
            crate::test_support::git_in(&repo, &["commit", "-m", "change"]);
        };
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        commit(base);
        crate::test_support::git_in(&repo, &["checkout", "-b", "incoming"]);
        commit(theirs);
        crate::test_support::git_in(&repo, &["checkout", "main"]);
        commit(ours);
        assert!(
            crate::test_support::git_merge_in(&repo, &["merge", "incoming"]),
            "the fixture merge did not conflict"
        );
        temp
    }

    fn conflict_chunks(snapshot: &ConflictSnapshot) -> Vec<&crate::diff::conflict::ConflictChunk> {
        let doc = snapshot.document.as_ref().unwrap();
        doc.segments
            .iter()
            .filter_map(|segment| match segment {
                FileSegment::Conflict(chunk) => Some(&**chunk),
                FileSegment::Normal(_) => None,
            })
            .collect()
    }

    /// The ancestor shown for default markers is the one Git writes when asked
    /// for it, block by block, in files small enough to travel with the snapshot
    /// and in larger ones.
    #[test]
    fn default_markers_get_the_ancestor_git_itself_would_write() {
        let long: String = (0..20_000).map(|n| format!("line {n}\n")).collect();
        assert!(long.len() as u64 > STAGE_TEXT_MAX);
        for tail in ["", long.as_str()] {
            let gap = "a\nb\nc\nd\ne\nf\n";
            let version = |first: &str, second: &str, third: &str| {
                format!("{first}{gap}{second}{gap}{third}{gap}{tail}")
            };
            let temp = text_conflict(
                &version("one\n", "two\n\n", ""),
                &version("x\n", "x\n", "added here\n"),
                &version("y\n", "y\n", "added there\n"),
            );
            let repo = temp.path().canonicalize().unwrap();
            let path = repo.to_str().unwrap();

            let plain = snapshot(path, "f.txt").unwrap();
            let shown = snapshot_with_bases(path, "f.txt").unwrap();
            assert_eq!(shown.revision, plain.revision);
            let bases: Vec<_> = conflict_chunks(&shown)
                .iter()
                .map(|chunk| {
                    assert_eq!(chunk.base_content, None);
                    chunk.stage_base.as_deref()
                })
                .collect();
            assert_eq!(bases, [Some("one"), Some("two\n"), Some("")]);

            crate::test_support::git_in(&repo, &["checkout", "--conflict=diff3", "--", "f.txt"]);
            let written = snapshot_with_bases(path, "f.txt").unwrap();
            let written: Vec<_> = conflict_chunks(&written)
                .iter()
                .map(|chunk| {
                    assert_eq!(chunk.stage_base, None);
                    chunk.base_content.as_deref()
                })
                .collect();
            assert_eq!(bases, written);
        }
    }

    /// Git's default style leaves lines both sides added out of the block, so
    /// the ancestor's block is another one, and none is shown.
    #[test]
    fn a_conflict_cut_differently_shows_no_ancestor() {
        let temp = text_conflict(
            "top\nold\nend\n",
            "top\nshared\nmine\nend\n",
            "top\nshared\nyours\nend\n",
        );
        let repo = temp.path().canonicalize().unwrap();
        let shown = snapshot_with_bases(repo.to_str().unwrap(), "f.txt").unwrap();
        let chunks = conflict_chunks(&shown);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].ours_content, "mine");
        assert_eq!(chunks[0].stage_base, None);
    }

    /// A file each side added on its own has no common ancestor to show.
    #[test]
    fn a_file_added_on_both_sides_shows_no_ancestor() {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["commit", "--allow-empty", "-m", "root"]);
        for (from, branch, content) in [("main", "a", "mine\n"), ("main", "b", "yours\n")] {
            crate::test_support::git_in(&repo, &["checkout", "-b", branch, from]);
            fs::write(repo.join("f.txt"), content).unwrap();
            crate::test_support::git_in(&repo, &["add", "f.txt"]);
            crate::test_support::git_in(&repo, &["commit", "-m", branch]);
        }
        assert!(crate::test_support::git_merge_in(&repo, &["merge", "a"]));
        let shown = snapshot_with_bases(repo.to_str().unwrap(), "f.txt").unwrap();
        let chunks = conflict_chunks(&shown);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].stage_base, None);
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

    /// A repository whose merge of `feat` into `main` conflicts in one file of
    /// each kind, parked the way the land queue parks it: Git's own version of
    /// every file it could not merge.
    fn special_file_conflicts() -> (tempfile::TempDir, PathBuf, String, String) {
        fn put(repo: &Path, side: &str, gitlink: &str) {
            fs::write(repo.join("logo.bin"), [0u8, side.as_bytes()[0]]).unwrap();
            fs::write(repo.join("text.txt"), format!("{side}\n")).unwrap();
            fs::write(repo.join("big.txt"), format!("{side}\n").repeat(40_000)).unwrap();
            let _ = fs::remove_file(repo.join("link"));
            std::os::unix::fs::symlink(format!("target-{side}"), repo.join("link")).unwrap();
            let cache = format!("160000,{},sub", gitlink.repeat(40));
            crate::test_support::git_in(
                repo,
                &["add", "logo.bin", "text.txt", "big.txt", "link", "kept.txt"],
            );
            crate::test_support::git_in(repo, &["update-index", "--add", "--cacheinfo", &cache]);
            crate::test_support::git_in(repo, &["commit", "-m", side]);
        }
        let head = |repo: &Path| {
            git_text(repo, &["rev-parse", "HEAD"])
                .unwrap()
                .trim()
                .to_string()
        };

        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        for (key, value) in [
            ("user.name", "Test"),
            ("user.email", "test@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            crate::test_support::git_in(&repo, &["config", key, value]);
        }
        crate::test_support::trust_repo(&repo);
        fs::write(repo.join("kept.txt"), "old\n").unwrap();
        put(&repo, "base", "a");
        crate::test_support::git_in(&repo, &["checkout", "-b", "feat"]);
        fs::write(repo.join("kept.txt"), "changed by theirs\n").unwrap();
        put(&repo, "theirs!", "b");
        let feat = head(&repo);
        crate::test_support::git_in(&repo, &["checkout", "-f", "main"]);
        crate::test_support::git_in(&repo, &["rm", "-q", "kept.txt"]);
        fs::write(repo.join("kept.txt"), "").unwrap();
        crate::test_support::git_in(&repo, &["add", "kept.txt"]);
        put(&repo, "ours", "c");
        crate::test_support::git_in(&repo, &["rm", "-q", "kept.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "delete kept"]);
        let tip = head(&repo);
        (temp, repo, tip, feat)
    }

    fn park(
        repo: &Path,
        tip: &str,
        feat: &str,
        resolved: &[(&str, &[u8])],
    ) -> land_proposals::ProposalSummary {
        let inspection =
            land_proposals::inspect_merge_conflicts_quarantined(repo, tip, feat).unwrap();
        let files = inspection
            .conflicts
            .into_iter()
            .filter_map(|conflict| {
                let bytes = resolved
                    .iter()
                    .find(|(path, _)| *path == conflict.key.path)
                    .map(|(_, bytes)| bytes.to_vec())
                    .or(conflict.conflict_blob_bytes)?;
                Some(land_proposals::ProposedFileInput {
                    path: conflict.key.path,
                    mode: conflict.conflict_blob_mode?,
                    bytes,
                })
            })
            .collect();
        land_proposals::create_proposal(
            repo,
            &land_proposals::CreateProposalRequest {
                branch: "main".into(),
                tip_oid: tip.into(),
                source_commit_oid: feat.into(),
                resolver: "land-queue".into(),
                requested_by: "test".into(),
                files,
                expected_old_oid: None,
            },
        )
        .unwrap()
    }

    #[test]
    fn a_proposed_file_nobody_resolved_or_could_read_is_not_reported_as_resolved() {
        let (_temp, repo, tip, feat) = special_file_conflicts();
        let big = "resolved\n".repeat(20_000);
        let summary = park(
            &repo,
            &tip,
            &feat,
            &[("text.txt", b"merged\n"), ("big.txt", big.as_bytes())],
        );
        let session = load_proposal_for_session(repo.to_str().unwrap(), &summary.ref_name).unwrap();
        let file = |path: &str| {
            session
                .files
                .iter()
                .find(|file| file.file_path == path)
                .unwrap_or_else(|| panic!("{path} is not in the proposal"))
        };
        // Not text, so "no markers found" was never established.
        assert!(!file("logo.bin").proposed_marker_free);
        assert!(!file("link").proposed_marker_free);
        assert!(!file("sub").proposed_marker_free);
        assert!(file("text.txt").proposed_marker_free);

        let state = |path: &str| file(path).proposed_state;
        assert_eq!(state("text.txt"), ProposedFileState::Resolved);
        assert_eq!(state("logo.bin"), ProposedFileState::LeftByGit);
        assert_eq!(state("link"), ProposedFileState::LeftByGit);
        assert_eq!(state("kept.txt"), ProposedFileState::LeftByGit);
        assert_eq!(state("big.txt"), ProposedFileState::NotShown);
        assert_eq!(state("sub"), ProposedFileState::Absent);
        for path in ["logo.bin", "link", "big.txt", "sub"] {
            assert_eq!(file(path).proposed_text, None, "{path}");
        }
        // The surviving side of a modify/delete is readable, just not decided.
        assert_eq!(
            file("kept.txt").proposed_text.as_deref(),
            Some("changed by theirs\n")
        );
    }

    /// A conflict in `f.txt` between two complete versions of it.
    fn whole_file_conflict(
        attributes: &str,
        ours: &[u8],
        theirs: &[u8],
    ) -> (tempfile::TempDir, PathBuf, String, String) {
        whole_file_conflict_from(attributes, b"base\n", ours, theirs)
    }

    fn whole_file_conflict_from(
        attributes: &str,
        base: &[u8],
        ours: &[u8],
        theirs: &[u8],
    ) -> (tempfile::TempDir, PathBuf, String, String) {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::trust_repo(&repo);
        let commit = |bytes: &[u8]| {
            fs::write(repo.join("f.txt"), bytes).unwrap();
            crate::test_support::git_in(&repo, &["add", "."]);
            crate::test_support::git_in(&repo, &["commit", "-m", "change"]);
            git_text(&repo, &["rev-parse", "HEAD"])
                .unwrap()
                .trim()
                .to_string()
        };
        fs::write(repo.join(".gitattributes"), format!("f.txt {attributes}\n")).unwrap();
        commit(base);
        crate::test_support::git_in(&repo, &["checkout", "-b", "feat"]);
        let feat = commit(theirs);
        crate::test_support::git_in(&repo, &["checkout", "main"]);
        let tip = commit(ours);
        (temp, repo, tip, feat)
    }

    /// `(name, attributes, content, whether it has a marker line)`. `-diff` is
    /// what silences `git diff --check`.
    fn marker_contents() -> Vec<(&'static str, &'static str, Vec<u8>, bool)> {
        let text = "caf\u{e9}\n<<<<<<< ours\na\n=======\nb\n>>>>>>> theirs\n";
        let latin1 = |text: &str| -> Vec<u8> { text.chars().map(|c| c as u8).collect() };
        let utf16 = |text: &str, to_bytes: fn(u16) -> [u8; 2]| -> Vec<u8> {
            text.encode_utf16().flat_map(to_bytes).collect()
        };
        let wide = text
            .replace("<<<<<<<", "<<<<<<<<<<<<")
            .replace(">>>>>>>", ">>>>>>>>>>>>");
        vec![
            ("Latin-1", "-diff", latin1(text), true),
            (
                "Latin-1 CRLF",
                "-diff",
                latin1(&text.replace('\n', "\r\n")),
                true,
            ),
            (
                "UTF-16LE with a BOM",
                "-diff",
                utf16(&format!("\u{feff}{text}"), u16::to_le_bytes),
                true,
            ),
            (
                "UTF-16BE with a BOM, on the first line",
                "-diff",
                utf16("\u{feff}<<<<<<< ours\r\n", u16::to_be_bytes),
                true,
            ),
            (
                "UTF-16LE without a BOM",
                "-diff",
                utf16(text, u16::to_le_bytes),
                true,
            ),
            (
                "UTF-16BE without a BOM",
                "-diff",
                utf16(text, u16::to_be_bytes),
                true,
            ),
            (
                "binary with a marker Git wrote",
                "-diff",
                b"\0\x01\n>>>>>>> theirs\n\0".to_vec(),
                true,
            ),
            (
                "a wider marker",
                "-diff conflict-marker-size=12",
                latin1(&wide),
                true,
            ),
            (
                "a marker narrower than the file uses",
                "-diff conflict-marker-size=12",
                latin1(text),
                false,
            ),
            (
                "binary with near misses",
                "-diff",
                b"\0<<<<<<< a\n\0\n<<<<<< b\n<<<<<<<\x01\n x>>>>>>> c\n|||||||\0\n>>>>>>>\r\0"
                    .to_vec(),
                false,
            ),
            (
                "UTF-16 near misses",
                "-diff",
                utf16("a <<<<<<< b\n<<<<<<<c\n", u16::to_le_bytes),
                false,
            ),
        ]
    }

    fn assert_marker_check<T: std::fmt::Debug>(
        what: &str,
        refused: bool,
        result: Result<T, CommandError>,
    ) {
        match result {
            Err(error) if refused => {
                let error = error.into_message();
                assert!(error.contains("conflict markers"), "{what}: {error}");
            }
            result => assert_eq!(result.is_err(), refused, "{what}: {result:?}"),
        }
    }

    #[test]
    fn a_proposal_with_a_marker_line_never_builds_in_any_encoding() {
        for (name, attributes, bytes, refused) in marker_contents() {
            let build = |ours: &[u8], theirs: &[u8], proposed: &[u8], choice| {
                let (_temp, repo, tip, feat) = whole_file_conflict(attributes, ours, theirs);
                let summary = park(&repo, &tip, &feat, &[("f.txt", proposed)]);
                build_resolved_proposal_tree(
                    repo.to_str().unwrap(),
                    &BuildProposalTreeRequest {
                        proposal_ref: summary.ref_name,
                        expected_proposal_commit_oid: None,
                        target_tip_oid: None,
                        resolutions: vec![ProposalFileResolution {
                            file_path: "f.txt".into(),
                            revision: None,
                            choice,
                        }],
                    },
                )
            };
            let side = ProposalResolutionChoice::SessionChoice;
            let accept = build(
                b"ours\n",
                b"theirs\n",
                &bytes,
                ProposalResolutionChoice::AcceptProposal,
            );
            assert_marker_check(&format!("{name}, accept"), refused, accept);
            let ours = build(
                &bytes,
                b"theirs\n",
                b"done\n",
                side(ConflictFileChoice::Ours),
            );
            assert_marker_check(&format!("{name}, ours"), refused, ours);
            let theirs = build(
                b"ours\n",
                &bytes,
                b"done\n",
                side(ConflictFileChoice::Theirs),
            );
            assert_marker_check(&format!("{name}, theirs"), refused, theirs);
            if let Ok(text) = String::from_utf8(bytes.clone()) {
                let typed = side(ConflictFileChoice::Content(text));
                let typed = build(b"ours\n", b"theirs\n", b"done\n", typed);
                assert_marker_check(&format!("{name}, typed"), refused, typed);
            }
        }
    }

    #[test]
    fn a_proposed_file_with_a_marker_line_is_reported_in_any_encoding() {
        for (name, attributes, bytes, refused) in marker_contents() {
            let (_temp, repo, tip, feat) = whole_file_conflict(attributes, b"ours\n", b"theirs\n");
            let summary = park(&repo, &tip, &feat, &[("f.txt", &bytes)]);
            let session =
                load_proposal_for_session(repo.to_str().unwrap(), &summary.ref_name).unwrap();
            let state = session.files[0].proposed_state;
            assert_eq!(
                state == ProposedFileState::HasMarkers,
                refused,
                "{name}: {state:?}"
            );
        }
    }

    #[test]
    fn saving_a_file_with_a_marker_line_is_refused_in_any_encoding() {
        for (name, attributes, bytes, refused) in marker_contents() {
            let save = |ours: &[u8], theirs: &[u8], choice| {
                let (_temp, repo, _tip, _feat) = whole_file_conflict(attributes, ours, theirs);
                assert!(crate::test_support::git_merge_in(&repo, &["merge", "feat"]));
                if matches!(choice, ConflictFileChoice::WorkingTree) {
                    fs::write(repo.join("f.txt"), &bytes).unwrap();
                }
                let path = repo.to_str().unwrap();
                let revision = snapshot(path, "f.txt")?.revision;
                save(
                    path,
                    &ConflictSaveRequest {
                        file_path: "f.txt".into(),
                        revision,
                        choice,
                    },
                )
            };
            let working = save(b"ours\n", b"theirs\n", ConflictFileChoice::WorkingTree);
            assert_marker_check(&format!("{name}, working file"), refused, working);
            let ours = save(&bytes, b"theirs\n", ConflictFileChoice::Ours);
            assert_marker_check(&format!("{name}, ours"), refused, ours);
            let theirs = save(b"ours\n", &bytes, ConflictFileChoice::Theirs);
            assert_marker_check(&format!("{name}, theirs"), refused, theirs);
        }
    }

    /// This repository has such a file: a test that writes conflicts out in full.
    #[test]
    fn a_side_may_keep_the_marker_lines_its_base_version_had() {
        let source = include_str!("../../tests/stress_test.rs");
        assert!(ConflictResolver::validate_marker_free(source, 7).is_err());
        let edited = |by: &str| source.replacen("use ", &format!("// {by}\nuse "), 1);
        let (ours, theirs) = (edited("ours"), edited("theirs"));
        // One leftover marker more than the file is meant to have.
        let leftover = format!("{theirs}>>>>>>> feature-calc\n");
        let utf16 =
            |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        for (what, base, ours, theirs, takes) in [
            (
                "both sides keep them",
                source.as_bytes().to_vec(),
                ours.as_bytes().to_vec(),
                theirs.as_bytes().to_vec(),
                [true, true],
            ),
            (
                "in UTF-16",
                utf16(source),
                utf16(&ours),
                utf16(&theirs),
                [true, true],
            ),
            (
                // `git diff --check` compares with the checkout, where theirs adds them.
                "ours removed them",
                source.as_bytes().to_vec(),
                b"nothing\n".to_vec(),
                theirs.as_bytes().to_vec(),
                [true, true],
            ),
            (
                "theirs has one more",
                source.as_bytes().to_vec(),
                ours.as_bytes().to_vec(),
                leftover.into_bytes(),
                [true, false],
            ),
            (
                "the base had none",
                b"base\n".to_vec(),
                b"ours\n".to_vec(),
                theirs.as_bytes().to_vec(),
                [true, false],
            ),
        ] {
            for (choice, bytes, takes) in [
                (ConflictFileChoice::Ours, &ours, takes[0]),
                (ConflictFileChoice::Theirs, &theirs, takes[1]),
            ] {
                let what = format!("{what}, {choice:?}");
                // `-diff` would silence the check Git makes of the staged file.
                let attributes = if base.contains(&0) { "-diff" } else { "diff" };
                let (_temp, repo, tip, feat) =
                    whole_file_conflict_from(attributes, &base, &ours, &theirs);
                let path = repo.to_str().unwrap();
                let summary = park(&repo, &tip, &feat, &[("f.txt", b"done\n")]);
                let built = build_resolved_proposal_tree(
                    path,
                    &BuildProposalTreeRequest {
                        proposal_ref: summary.ref_name,
                        expected_proposal_commit_oid: None,
                        target_tip_oid: None,
                        resolutions: vec![ProposalFileResolution {
                            file_path: "f.txt".into(),
                            revision: None,
                            choice: ProposalResolutionChoice::SessionChoice(choice.clone()),
                        }],
                    },
                );
                assert!(crate::test_support::git_merge_in(&repo, &["merge", "feat"]));
                let saved = save(
                    path,
                    &ConflictSaveRequest {
                        file_path: "f.txt".into(),
                        revision: snapshot(path, "f.txt").unwrap().revision,
                        choice,
                    },
                );
                if !takes {
                    for error in [built.unwrap_err(), saved.unwrap_err()] {
                        let error = error.into_message();
                        assert!(
                            error.contains("conflict markers")
                                && error.contains("conflict-marker-size"),
                            "{what}: {error}"
                        );
                    }
                    continue;
                }
                let tree = built
                    .unwrap_or_else(|error| panic!("{what}, proposal: {}", error.into_message()))
                    .tree_oid;
                let saved = saved.unwrap_or_else(|error| {
                    panic!("{what}, working tree: {}", error.into_message())
                });
                assert!(saved.staged, "{what}: {}", saved.message);
                for object in [format!("{tree}:f.txt"), ":f.txt".into()] {
                    let landed = git(&repo, &["cat-file", "blob", &object]).unwrap();
                    assert!(landed == *bytes, "{what}: {object}");
                }
            }
        }
    }

    #[test]
    fn a_text_resolution_never_lands_at_a_submodule_or_link_mode() {
        let (_temp, repo, tip, feat) = special_file_conflicts();
        let summary = park(&repo, &tip, &feat, &[]);
        let build = |special: &str, choice: ConflictFileChoice| {
            let resolutions = ["big.txt", "kept.txt", "link", "logo.bin", "sub", "text.txt"]
                .into_iter()
                .map(|path| ProposalFileResolution {
                    file_path: path.into(),
                    revision: None,
                    choice: ProposalResolutionChoice::SessionChoice(if path == special {
                        choice.clone()
                    } else {
                        ConflictFileChoice::Theirs
                    }),
                })
                .collect();
            build_resolved_proposal_tree(
                repo.to_str().unwrap(),
                &BuildProposalTreeRequest {
                    proposal_ref: summary.ref_name.clone(),
                    expected_proposal_commit_oid: None,
                    target_tip_oid: None,
                    resolutions,
                },
            )
        };
        let entry = |tree: &str, path: &str| git_text(&repo, &["ls-tree", tree, path]).unwrap();

        for path in ["sub", "link"] {
            for choice in [
                ConflictFileChoice::Content("typed text\n".into()),
                ConflictFileChoice::Chunks(vec![ConflictResolutionChoice::AcceptOurs]),
            ] {
                let built = build(path, choice.clone());
                assert!(
                    built.is_err(),
                    "{choice:?} on {path} built {}",
                    entry(&built.unwrap().tree_oid, path)
                );
            }
        }
        // Whole sides keep the object and its mode.
        let ours = build("sub", ConflictFileChoice::Ours).unwrap();
        assert!(
            entry(&ours.tree_oid, "sub").starts_with(&format!("160000 commit {}", "c".repeat(40)))
        );
        assert!(entry(&ours.tree_oid, "link").starts_with("120000 blob"));
        // Text still resolves a file one side deleted.
        let typed = build("kept.txt", ConflictFileChoice::Content("typed\n".into())).unwrap();
        assert!(entry(&typed.tree_oid, "kept.txt").starts_with("100644 blob"));
    }

    #[test]
    fn text_resolution_mode_refuses_every_mix_with_a_submodule_or_link() {
        let stage = |number: u8, mode: &str| ConflictStage {
            stage: number,
            mode: mode.into(),
            oid: String::new(),
            size: 0,
            text: None,
        };
        let mode = |stages: &[ConflictStage], conflict: Option<&str>| {
            text_resolution_mode("path", stages, conflict).ok()
        };
        for special in ["160000", "120000"] {
            // `merged_regular_mode` alone answers with the regular side here.
            assert_eq!(mode(&[stage(2, special), stage(3, "100755")], None), None);
            assert_eq!(mode(&[stage(2, "100644"), stage(3, special)], None), None);
            assert_eq!(mode(&[stage(2, special)], Some(special)), None);
            assert_eq!(mode(&[], Some(special)), None);
            // Only the base was special: both sides are files now.
            assert_eq!(
                mode(&[stage(1, special), stage(3, "100755")], Some("100755")).as_deref(),
                Some("100755")
            );
        }
        assert_eq!(mode(&[], None).as_deref(), Some("100644"));
    }

    #[test]
    fn mechanical_proposal_loads_marker_free_and_builds_resolved_tree_via_accept_proposal() {
        use crate::engine::land_proposals::{
            create_proposal, inspect_merge_conflicts_quarantined, CreateProposalRequest,
            ProposedFileInput, MECHANICAL_RESOLVER_ID,
        };

        let temp = tempfile::TempDir::new().unwrap();
        let repo = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(&repo);

        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(
            repo.join("src/index.ts"),
            "import { base } from './base';\n\nexport const ready = true;\n",
        )
        .unwrap();
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-m", "base"]);

        crate::test_support::git_in(&repo, &["checkout", "-b", "feat"]);
        fs::write(
            repo.join("src/index.ts"),
            "import { base } from './base';\nimport { feat } from './feat';\n\nexport const ready = true;\n",
        )
        .unwrap();
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-m", "feat"]);
        let feat_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(&repo, &["checkout", "main"]);
        fs::write(
            repo.join("src/index.ts"),
            "import { base } from './base';\nimport { mainFn } from './main';\n\nexport const ready = true;\n",
        )
        .unwrap();
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-m", "main"]);
        let tip_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let index_before = fs::read(repo.join(".git/index")).unwrap();
        let inspection = inspect_merge_conflicts_quarantined(&repo, &tip_oid, &feat_oid).unwrap();
        assert_eq!(inspection.conflicts.len(), 1);
        let key = &inspection.conflicts[0].key;
        let blob = |oid: &str| {
            crate::engine::git_cli::git_captured(&repo, &["cat-file", "blob", oid])
                .unwrap()
                .stdout
        };
        let resolved = crate::engine::conflict_resolver::resolve_conflict_file(
            &repo,
            key,
            Some(&blob(&key.base_oid)),
            Some(&blob(&key.ours_oid)),
            Some(&blob(&key.theirs_oid)),
        )
        .verdict;

        let summary = create_proposal(
            &repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: tip_oid.clone(),
                source_commit_oid: feat_oid.clone(),
                resolver: MECHANICAL_RESOLVER_ID.to_string(),
                requested_by: "feat".to_string(),
                files: vec![ProposedFileInput {
                    path: "src/index.ts".to_string(),
                    mode: resolved.resolved_mode.unwrap(),
                    bytes: resolved
                        .resolved_bytes
                        .expect("import block conflict should resolve"),
                }],
                expected_old_oid: None,
            },
        )
        .unwrap();

        let repo_str = repo.to_str().unwrap();
        let session = load_proposal_for_session(repo_str, &summary.ref_name).unwrap();
        assert_eq!(session.resolver, MECHANICAL_RESOLVER_ID);
        assert_eq!(session.files.len(), 1);
        assert!(session.files[0].proposed_marker_free);

        let tree = build_resolved_proposal_tree(
            repo_str,
            &BuildProposalTreeRequest {
                proposal_ref: summary.ref_name.clone(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                target_tip_oid: None,
                resolutions: vec![ProposalFileResolution {
                    file_path: "src/index.ts".to_string(),
                    revision: Some(session.files[0].snapshot.revision.clone()),
                    choice: ProposalResolutionChoice::AcceptProposal,
                }],
            },
        )
        .unwrap();

        let blob = git_text(
            &repo,
            &[
                "cat-file",
                "blob",
                &format!("{}:src/index.ts", tree.tree_oid),
            ],
        )
        .unwrap();
        assert_eq!(
            blob,
            "import { base } from './base';\nimport { feat } from './feat';\nimport { mainFn } from './main';\n\nexport const ready = true;\n"
        );
        assert_eq!(
            fs::read(repo.join(".git/index")).unwrap(),
            index_before,
            "proposal loading and tree building must not mutate .git/index"
        );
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
