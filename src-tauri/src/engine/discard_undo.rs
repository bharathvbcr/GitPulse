//! Bounded in-memory undo snapshot registry for whole-file discard and
//! `.gitignore` pattern validation.

use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// Maximum per-file size (10 MiB) captured for whole-file discard undo.
pub const DISCARD_UNDO_MAX_BYTES: u64 = 10 * 1024 * 1024;
const MAX_REGISTRY_ENTRIES: usize = 32;
const MAX_REGISTRY_TOTAL_BYTES: usize = 50 * 1024 * 1024;

static NEXT_TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

/// Wire result of `cmd_discard_changes`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscardChangesResult {
    pub undo_token: Option<String>,
    pub undo_skipped_reason: Option<String>,
    pub was_untracked: bool,
}

/// Wire result of `cmd_add_to_gitignore`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AddToGitignoreResult {
    pub pattern: String,
    pub added: bool,
    pub already_present: bool,
    pub created_file: bool,
}

/// Pre-discard file state stored in the undo registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotContent {
    File {
        bytes: Vec<u8>,
        mode: Option<u32>,
    },
    /// A tracked file was deleted in the working tree before discard restored it.
    Deleted,
}

impl SnapshotContent {
    fn byte_len(&self) -> usize {
        match self {
            Self::File { bytes, .. } => bytes.len(),
            Self::Deleted => 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DiscardSnapshot {
    pub repo_path: PathBuf,
    pub file_path: String,
    pub was_untracked: bool,
    pub content: SnapshotContent,
}

impl DiscardSnapshot {
    /// File-gate operation required to restore this snapshot.
    pub fn restore_file_op(&self) -> &'static str {
        match self.content {
            SnapshotContent::Deleted => "delete",
            SnapshotContent::File { .. } if self.was_untracked => "create",
            SnapshotContent::File { .. } => "modify",
        }
    }
}

#[derive(Debug)]
struct RegistryEntry {
    token: String,
    snapshot: DiscardSnapshot,
}

/// Bounded FIFO registry of pre-discard working-tree snapshots.
#[derive(Debug, Default)]
pub struct DiscardUndoRegistry {
    entries: VecDeque<RegistryEntry>,
    total_bytes: usize,
    max_entries: usize,
    max_total_bytes: usize,
}

impl DiscardUndoRegistry {
    pub fn new(max_entries: usize, max_total_bytes: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            total_bytes: 0,
            max_entries,
            max_total_bytes,
        }
    }

    pub fn insert(&mut self, snapshot: DiscardSnapshot) -> String {
        let seq = NEXT_TOKEN_SEQ.fetch_add(1, Ordering::Relaxed);
        let token = format!("discard-undo-{seq}");
        let incoming = snapshot.content.byte_len();
        self.total_bytes = self.total_bytes.saturating_add(incoming);
        self.entries.push_back(RegistryEntry {
            token: token.clone(),
            snapshot,
        });
        self.evict_excess();
        token
    }

    pub fn peek(&self, repo_path: &Path, token: &str) -> Option<DiscardSnapshot> {
        self.entries
            .iter()
            .find(|entry| entry.token == token && entry.snapshot.repo_path == repo_path)
            .map(|entry| entry.snapshot.clone())
    }

    pub fn take(&mut self, repo_path: &Path, token: &str) -> Option<DiscardSnapshot> {
        let pos = self
            .entries
            .iter()
            .position(|entry| entry.token == token && entry.snapshot.repo_path == repo_path)?;
        let entry = self.entries.remove(pos)?;
        self.total_bytes = self
            .total_bytes
            .saturating_sub(entry.snapshot.content.byte_len());
        Some(entry.snapshot)
    }

    fn evict_excess(&mut self) {
        while self.entries.len() > 1
            && (self.entries.len() > self.max_entries || self.total_bytes > self.max_total_bytes)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(evicted.snapshot.content.byte_len());
            }
        }
    }
}

pub fn global_registry() -> &'static Mutex<DiscardUndoRegistry> {
    static REGISTRY: OnceLock<Mutex<DiscardUndoRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        Mutex::new(DiscardUndoRegistry::new(
            MAX_REGISTRY_ENTRIES,
            MAX_REGISTRY_TOTAL_BYTES,
        ))
    })
}

#[derive(Debug)]
pub enum CaptureOutcome {
    Captured(SnapshotContent),
    Skipped(String),
}

/// Inspects `dest` before discard to check whether an undo snapshot will fit
/// within [`DISCARD_UNDO_MAX_BYTES`]. Does not read file contents.
pub fn check_undo_eligible(dest: &Path) -> Result<bool, CommandError> {
    match std::fs::symlink_metadata(dest) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Ok(false);
            }
            Ok(meta.len() <= DISCARD_UNDO_MAX_BYTES)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(err) => Err(format!("Cannot inspect '{}': {err}", dest.display()).into()),
    }
}

/// Captures a pre-discard snapshot of `dest`, skipping symlinks, directories,
/// and files above [`DISCARD_UNDO_MAX_BYTES`].
pub fn capture_snapshot(dest: &Path, was_untracked: bool) -> Result<CaptureOutcome, CommandError> {
    let meta = match std::fs::symlink_metadata(dest) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if was_untracked {
                return Ok(CaptureOutcome::Skipped(
                    "File did not exist on disk before discard.".to_string(),
                ));
            }
            return Ok(CaptureOutcome::Captured(SnapshotContent::Deleted));
        }
        Err(err) => return Err(format!("Cannot inspect '{}': {err}", dest.display()).into()),
    };

    if meta.file_type().is_symlink() {
        return Ok(CaptureOutcome::Skipped(
            "Undo is not available for symbolic links.".to_string(),
        ));
    }
    if !meta.is_file() {
        return Ok(CaptureOutcome::Skipped(
            "Undo is not available for directories.".to_string(),
        ));
    }
    if meta.len() > DISCARD_UNDO_MAX_BYTES {
        return Ok(CaptureOutcome::Skipped(format!(
            "Undo is unavailable because the file exceeds {} MiB.",
            DISCARD_UNDO_MAX_BYTES / (1024 * 1024)
        )));
    }

    let bytes = std::fs::read(dest)
        .map_err(|err| format!("Cannot read '{}' before discard: {err}", dest.display()))?;
    if bytes.len() as u64 > DISCARD_UNDO_MAX_BYTES {
        return Ok(CaptureOutcome::Skipped(format!(
            "Undo is unavailable because the file exceeds {} MiB.",
            DISCARD_UNDO_MAX_BYTES / (1024 * 1024)
        )));
    }

    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        Some(meta.permissions().mode())
    };
    #[cfg(not(unix))]
    let mode = None;

    Ok(CaptureOutcome::Captured(SnapshotContent::File {
        bytes,
        mode,
    }))
}

/// Validates a `.gitignore` rule pattern against newline injection, path
/// traversal (`..`), and `.git/` targets.
pub fn validate_gitignore_pattern(raw: &str) -> Result<String, CommandError> {
    if raw.contains('\n') || raw.contains('\r') || raw.contains('\0') {
        return Err("Ignore pattern must be a single line without control characters.".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Ignore pattern cannot be empty.".into());
    }
    if trimmed.starts_with('#') {
        return Err("Ignore pattern cannot start with '#'.".into());
    }
    if trimmed.contains('\\') {
        return Err("Ignore pattern must use forward slashes ('/').".into());
    }
    let body = trimmed.strip_prefix('!').unwrap_or(trimmed);
    if body.is_empty() {
        return Err("Ignore pattern cannot be empty.".into());
    }
    // Reject Windows drive-letter roots like `C:/foo`.
    if body.as_bytes().len() >= 2
        && body.as_bytes()[0].is_ascii_alphabetic()
        && body.as_bytes()[1] == b':'
    {
        return Err("Ignore pattern must be repository-relative, not an absolute path.".into());
    }
    for segment in body.split('/') {
        if segment == ".." {
            return Err("Ignore pattern cannot contain parent directory traversal ('..').".into());
        }
        if segment.eq_ignore_ascii_case(".git") {
            return Err("Ignore pattern cannot target '.git/'.".into());
        }
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_evicts_oldest_entries_when_over_capacity() {
        let mut reg = DiscardUndoRegistry::new(2, 1024);
        let repo = PathBuf::from("/repo");
        let t1 = reg.insert(DiscardSnapshot {
            repo_path: repo.clone(),
            file_path: "a.txt".into(),
            was_untracked: false,
            content: SnapshotContent::File {
                bytes: vec![1; 10],
                mode: None,
            },
        });
        let t2 = reg.insert(DiscardSnapshot {
            repo_path: repo.clone(),
            file_path: "b.txt".into(),
            was_untracked: false,
            content: SnapshotContent::File {
                bytes: vec![2; 10],
                mode: None,
            },
        });
        let t3 = reg.insert(DiscardSnapshot {
            repo_path: repo.clone(),
            file_path: "c.txt".into(),
            was_untracked: true,
            content: SnapshotContent::File {
                bytes: vec![3; 10],
                mode: None,
            },
        });

        assert!(reg.peek(&repo, &t1).is_none());
        assert!(reg.peek(&repo, &t2).is_some());
        assert!(reg.peek(&repo, &t3).is_some());
        assert!(reg.peek(Path::new("/other"), &t2).is_none());
    }

    #[test]
    fn registry_evicts_when_total_bytes_exceed_limit() {
        let mut reg = DiscardUndoRegistry::new(10, 100);
        let repo = PathBuf::from("/repo");
        let t1 = reg.insert(DiscardSnapshot {
            repo_path: repo.clone(),
            file_path: "a.bin".into(),
            was_untracked: false,
            content: SnapshotContent::File {
                bytes: vec![0; 70],
                mode: None,
            },
        });
        let t2 = reg.insert(DiscardSnapshot {
            repo_path: repo.clone(),
            file_path: "b.bin".into(),
            was_untracked: false,
            content: SnapshotContent::File {
                bytes: vec![0; 70],
                mode: None,
            },
        });

        assert!(reg.peek(&repo, &t1).is_none());
        assert!(reg.peek(&repo, &t2).is_some());
    }

    #[test]
    fn validate_gitignore_pattern_accepts_valid_rules() {
        assert_eq!(validate_gitignore_pattern(".env").unwrap(), ".env");
        assert_eq!(validate_gitignore_pattern("*.log").unwrap(), "*.log");
        assert_eq!(validate_gitignore_pattern("dist/").unwrap(), "dist/");
        assert_eq!(
            validate_gitignore_pattern("src/generated/out.js").unwrap(),
            "src/generated/out.js"
        );
        assert_eq!(validate_gitignore_pattern("/build/").unwrap(), "/build/");
    }

    #[test]
    fn validate_gitignore_pattern_rejects_unsafe_rules() {
        assert!(validate_gitignore_pattern("").is_err());
        assert!(validate_gitignore_pattern("   ").is_err());
        assert!(validate_gitignore_pattern("# comment").is_err());
        assert!(validate_gitignore_pattern("foo\nbar").is_err());
        assert!(validate_gitignore_pattern("foo\rbar").is_err());
        assert!(validate_gitignore_pattern("foo\0bar").is_err());
        assert!(validate_gitignore_pattern("../secret").is_err());
        assert!(validate_gitignore_pattern("a/../b").is_err());
        assert!(validate_gitignore_pattern("..").is_err());
        assert!(validate_gitignore_pattern(".git").is_err());
        assert!(validate_gitignore_pattern(".git/").is_err());
        assert!(validate_gitignore_pattern("/.git/config").is_err());
        assert!(validate_gitignore_pattern("**/.GIT/hooks").is_err());
        assert!(validate_gitignore_pattern("!.git/").is_err());
        assert!(validate_gitignore_pattern("C:/Users/me").is_err());
        assert!(validate_gitignore_pattern("foo\\bar").is_err());
    }
}
