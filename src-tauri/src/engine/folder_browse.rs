//! Path resolution and bounded read-only browsing for non-git folders in File Explorer.
//!
//! File Explorer can resolve an arbitrary user-pasted disk path (inside the active
//! repository, inside another Git repository, or inside a plain non-git folder) and,
//! when the path lies outside any Git repository, browse that folder read-only without
//! running Git or weakening `repository_trust`.
//!
//! Security boundaries:
//! - `resolve_path_target` is metadata-only (`stat`/`canonicalize`/`.git` presence): it
//!   never reads file contents or spawns Git.
//! - `list_folder_files` refuses filesystem roots, refuses control/NUL characters, never
//!   recurses through symlinks, skips `.git` directories, and bounds both file count
//!   (`MAX_FOLDER_FILES`) and recursion depth (`MAX_FOLDER_DEPTH`).
//! - Only canonical directories explicitly opened through `list_folder_files` are added
//!   to the bounded in-memory [`BrowseFolderRegistry`]. `get_folder_file_blob` and
//!   `markdown::render` fail closed for any folder not in that registry and reuse
//!   `sandbox_join`, `sandbox_join_canonical`, `sandbox_join_entry`, `read_working_tree_file`,
//!   and `build_file_blob` from `git_cli`/`git_reader`.

use crate::engine::budget;
use crate::engine::git_cli::{
    self, find_git_root, is_git_metadata_component, sandbox_join, sandbox_join_canonical,
    sandbox_join_entry,
};
use crate::engine::git_reader::{build_file_blob, read_working_tree_file, FileBlob};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Maximum files returned by [`list_folder_files`] before truncating.
pub const MAX_FOLDER_FILES: usize = 50_000;
/// Maximum directory depth walked by [`list_folder_files`] (0 = entries directly in folder).
pub const MAX_FOLDER_DEPTH: usize = 32;
/// Maximum simultaneously registered read-only browse folders in the process LRU.
const MAX_REGISTERED_FOLDERS: usize = 64;
/// Maximum accepted raw path input length (guards against pathological allocations).
const MAX_RAW_PATH_BYTES: usize = 4096;

/// Resolution result for a user-entered filesystem path in File Explorer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPathTarget {
    pub exists: bool,
    pub target_kind: String,
    pub canonical_path: String,
    pub folder_path: Option<String>,
    pub file_name: Option<String>,
    pub git_root: Option<String>,
    pub relative_to_git_root: Option<String>,
}

/// Bounded read-only listing of files inside a plain folder on disk.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FolderFileListing {
    pub folder_path: String,
    pub files: Vec<String>,
    pub truncated: bool,
}

/// First-class discriminated workspace target: either a Git repository or a
/// plain local directory opened without creating `.git` on disk.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceTarget {
    GitRepo {
        path: String,
        name: String,
        is_bare: bool,
        common_dir: Option<String>,
    },
    LocalFolder {
        path: String,
        name: String,
        trusted: bool,
    },
}

/// Bounded in-memory LRU of canonical folder roots explicitly opened for read-only
/// browsing in File Explorer. `get_folder_file_blob` and `markdown::render` require
/// membership here so the webview cannot read arbitrary unbrowsed paths on disk.
struct BrowseFolderRegistry {
    roots: VecDeque<PathBuf>,
}

impl BrowseFolderRegistry {
    fn new() -> Self {
        Self {
            roots: VecDeque::new(),
        }
    }

    fn register(&mut self, canonical: PathBuf) {
        if let Some(pos) = self.roots.iter().position(|p| p == &canonical) {
            self.roots.remove(pos);
        }
        self.roots.push_front(canonical);
        while self.roots.len() > MAX_REGISTERED_FOLDERS {
            self.roots.pop_back();
        }
    }

    fn contains(&self, canonical: &Path) -> bool {
        self.roots.iter().any(|p| p == canonical)
    }
}

fn registry() -> &'static Mutex<BrowseFolderRegistry> {
    static REGISTRY: OnceLock<Mutex<BrowseFolderRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(BrowseFolderRegistry::new()))
}

fn register_folder(canonical: &Path) {
    let mut guard = registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.register(canonical.to_path_buf());
}

/// Verifies `folder_path` resolves to an existing non-root directory that was
/// explicitly opened via [`list_folder_files`].
pub(crate) fn require_registered_folder(folder_path: &str) -> Result<PathBuf, CommandError> {
    let canonical = validate_browsable_folder(folder_path)?;
    let admitted = {
        let guard = registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.contains(&canonical)
    };
    if !admitted {
        return Err(format!("Folder is not open for browsing: {}", canonical.display()).into());
    }
    Ok(canonical)
}

fn validate_raw_input(raw: &str, label: &str) -> Result<(), CommandError> {
    if raw.is_empty() || raw.contains('\0') || raw.chars().any(char::is_control) {
        return Err(format!("Invalid {label}").into());
    }
    if raw.len() > MAX_RAW_PATH_BYTES {
        return Err(format!("{label} exceeds maximum length ({MAX_RAW_PATH_BYTES} bytes)").into());
    }
    Ok(())
}

fn home_dir() -> Result<PathBuf, CommandError> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .ok_or("Home directory is unavailable")?;
    let path = PathBuf::from(home);
    if path.as_os_str().is_empty() {
        return Err("Home directory is unavailable".into());
    }
    Ok(path)
}

fn decode_percent_utf8(input: &str) -> Result<String, CommandError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("Invalid percent-encoding in file URI".into());
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                .map_err(|_| "Invalid percent-encoding in file URI")?;
            let val =
                u8::from_str_radix(hex, 16).map_err(|_| "Invalid percent-encoding in file URI")?;
            if val == 0 {
                return Err("Invalid path: contains NUL byte".into());
            }
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "Invalid UTF-8 in file URI".into())
}

fn strip_quotes_and_file_uri(raw: &str) -> Result<String, CommandError> {
    validate_raw_input(raw, "path")?;
    let trimmed = raw.trim();
    validate_raw_input(trimmed, "path")?;

    let unquoted = ['"', '\'']
        .into_iter()
        .find_map(|quote| {
            trimmed
                .strip_prefix(quote)
                .and_then(|rest| rest.strip_suffix(quote))
        })
        .map_or(trimmed, str::trim);
    validate_raw_input(unquoted, "path")?;

    if unquoted.len() >= 7 && unquoted[..7].eq_ignore_ascii_case("file://") {
        let rest = &unquoted[7..];
        let raw_path = if rest.starts_with('/') {
            rest
        } else if rest.len() >= 10 && rest[..10].eq_ignore_ascii_case("localhost/") {
            &rest[9..]
        } else {
            return Err("Unsupported remote file URI host".into());
        };
        let decoded = decode_percent_utf8(raw_path)?;
        validate_raw_input(&decoded, "path")?;
        #[cfg(windows)]
        {
            let bytes = decoded.as_bytes();
            if bytes.len() >= 3
                && bytes[0] == b'/'
                && bytes[1].is_ascii_alphabetic()
                && bytes[2] == b':'
            {
                return Ok(decoded[1..].to_string());
            }
        }
        return Ok(decoded);
    }

    Ok(unquoted.to_string())
}

fn expand_tilde(cleaned: &str) -> Result<PathBuf, CommandError> {
    if cleaned == "~" {
        return home_dir();
    }
    if let Some(rest) = cleaned
        .strip_prefix("~/")
        .or_else(|| cleaned.strip_prefix("~\\"))
    {
        return Ok(home_dir()?.join(rest));
    }
    if cleaned.starts_with('~') {
        return Err("Tilde expansion for another user ('~user') is not supported".into());
    }
    Ok(PathBuf::from(cleaned))
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    None | Some(Component::RootDir | Component::Prefix(_))
                ) {
                    out.pop();
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

pub(crate) fn is_filesystem_root(canonical: &Path) -> bool {
    canonical.parent().is_none()
}

fn slash_relative(base: &Path, target: &Path) -> Option<String> {
    let rel = target.strip_prefix(base).ok()?;
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    Some(parts.join("/"))
}

fn nearest_existing_non_root_dir(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let normalized = normalize_lexical(path);
    let mut tail_parts = Vec::new();
    let mut cursor = normalized.as_path();
    loop {
        if let Ok(meta) = std::fs::metadata(cursor) {
            if meta.is_dir() {
                if let Ok(canon) = cursor.canonicalize() {
                    if !is_filesystem_root(&canon) {
                        let mut full = canon.clone();
                        for part in tail_parts.iter().rev() {
                            full.push(part);
                        }
                        return Some((canon, full));
                    }
                    return None;
                }
            }
        }
        let name = cursor.file_name()?.to_os_string();
        tail_parts.push(name);
        cursor = cursor.parent()?;
    }
}

/// Validates and canonicalizes a folder root suitable for read-only browsing.
/// Refuses missing paths, non-directories, control/NUL characters, and filesystem roots.
pub(crate) fn validate_browsable_folder(folder_path: &str) -> Result<PathBuf, CommandError> {
    let cleaned = strip_quotes_and_file_uri(folder_path)?;
    let expanded = expand_tilde(&cleaned)?;
    if !expanded.is_absolute() {
        return Err("Folder path must be absolute".into());
    }
    let canonical = expanded
        .canonicalize()
        .map_err(|e| format!("Cannot access folder '{}': {e}", expanded.display()))?;
    if !canonical.is_dir() {
        return Err(format!("Not a directory: {}", canonical.display()).into());
    }
    if is_filesystem_root(&canonical) {
        return Err(format!(
            "Refusing to browse filesystem root: {}",
            canonical.display()
        )
        .into());
    }
    Ok(canonical)
}

/// Resolves a user-supplied path (absolute, `~/...`, `file://...`, or relative to
/// `base_dir`) into metadata about whether it exists, its kind, its parent folder,
/// and any enclosing Git repository. Never reads file contents or spawns Git.
pub fn resolve_path_target(
    raw_path: &str,
    base_dir: Option<&str>,
) -> Result<ResolvedPathTarget, CommandError> {
    let cleaned = strip_quotes_and_file_uri(raw_path)?;
    let expanded = expand_tilde(&cleaned)?;

    let candidate = if expanded.is_absolute() {
        expanded
    } else if let Some(base) = base_dir.map(str::trim).filter(|s| !s.is_empty()) {
        let base_cleaned = strip_quotes_and_file_uri(base)?;
        let base_expanded = expand_tilde(&base_cleaned)?;
        if !base_expanded.is_absolute() {
            return Err("Base directory must be absolute".into());
        }
        base_expanded.join(expanded)
    } else {
        return Err("Path must be absolute".into());
    };

    if std::fs::symlink_metadata(&candidate).is_ok() {
        if let Ok(canonical) = candidate.canonicalize() {
            let meta = std::fs::metadata(&canonical)
                .map_err(|e| format!("Cannot inspect '{}': {e}", canonical.display()))?;
            let canonical_str = canonical.to_string_lossy().into_owned();
            if meta.is_dir() {
                let git_root = find_git_root(&canonical);
                let relative_to_git_root = git_root
                    .as_deref()
                    .and_then(|root| slash_relative(root, &canonical));
                let folder_path = (!is_filesystem_root(&canonical)).then(|| canonical_str.clone());
                return Ok(ResolvedPathTarget {
                    exists: true,
                    target_kind: "directory".to_string(),
                    canonical_path: canonical_str,
                    folder_path,
                    file_name: None,
                    git_root: git_root.map(|p| p.to_string_lossy().into_owned()),
                    relative_to_git_root,
                });
            }
            if meta.is_file() {
                let parent = canonical.parent().filter(|p| !is_filesystem_root(p));
                let folder_path = parent.map(|p| p.to_string_lossy().into_owned());
                let file_name = canonical
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned());
                let git_root = find_git_root(&canonical);
                let relative_to_git_root = git_root
                    .as_deref()
                    .and_then(|root| slash_relative(root, &canonical));
                return Ok(ResolvedPathTarget {
                    exists: true,
                    target_kind: "file".to_string(),
                    canonical_path: canonical_str,
                    folder_path,
                    file_name,
                    git_root: git_root.map(|p| p.to_string_lossy().into_owned()),
                    relative_to_git_root,
                });
            }
            return Err(format!(
                "Path is neither a regular file nor a directory: {}",
                canonical.display()
            )
            .into());
        }
    }

    // Missing path (or broken symlink): report cleanly with nearest existing non-root ancestor.
    let (folder_path, normalized_path) = match nearest_existing_non_root_dir(&candidate) {
        Some((ancestor, full)) => (Some(ancestor), full),
        None => (None, normalize_lexical(&candidate)),
    };
    let git_root = folder_path.as_deref().and_then(find_git_root);
    let relative_to_git_root = git_root
        .as_deref()
        .and_then(|root| slash_relative(root, &normalized_path));

    Ok(ResolvedPathTarget {
        exists: false,
        target_kind: "missing".to_string(),
        canonical_path: normalized_path.to_string_lossy().into_owned(),
        folder_path: folder_path.map(|p| p.to_string_lossy().into_owned()),
        file_name: None,
        git_root: git_root.map(|p| p.to_string_lossy().into_owned()),
        relative_to_git_root,
    })
}

/// Lists regular files inside `folder_path` up to [`MAX_FOLDER_FILES`] and
/// [`MAX_FOLDER_DEPTH`], skipping `.git` directories and never following symlinks
/// during traversal. Registers the canonical folder root in the session registry so
/// subsequent [`get_folder_file_blob`] and Markdown preview calls are admitted.
pub fn list_folder_files(folder_path: &str) -> Result<FolderFileListing, CommandError> {
    list_folder_files_with_limits(folder_path, MAX_FOLDER_FILES, MAX_FOLDER_DEPTH)
}

fn list_folder_files_with_limits(
    folder_path: &str,
    max_files: usize,
    max_depth: usize,
) -> Result<FolderFileListing, CommandError> {
    let canonical = validate_browsable_folder(folder_path)?;

    // Verify the root itself is readable before walking or registering.
    let root_entries = std::fs::read_dir(&canonical)
        .map_err(|e| format!("Cannot list folder '{}': {e}", canonical.display()))?;

    let mut files = Vec::new();
    let mut truncated = false;
    let mut stack: Vec<(PathBuf, String, usize)> = Vec::new();

    collect_dir_entries(
        root_entries,
        &canonical,
        "",
        0,
        max_files,
        max_depth,
        &mut files,
        &mut stack,
        &mut truncated,
    );

    while let Some((dir, prefix, depth)) = stack.pop() {
        if files.len() >= max_files {
            truncated = true;
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        collect_dir_entries(
            entries,
            &canonical,
            &prefix,
            depth,
            max_files,
            max_depth,
            &mut files,
            &mut stack,
            &mut truncated,
        );
    }

    files.sort();
    register_folder(&canonical);

    Ok(FolderFileListing {
        folder_path: canonical.to_string_lossy().into_owned(),
        files,
        truncated,
    })
}

#[allow(clippy::too_many_arguments)]
fn collect_dir_entries(
    entries: std::fs::ReadDir,
    canonical_root: &Path,
    prefix: &str,
    depth: usize,
    max_files: usize,
    max_depth: usize,
    files: &mut Vec<String>,
    stack: &mut Vec<(PathBuf, String, usize)>,
    truncated: &mut bool,
) {
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let os_name = entry.file_name();
        if is_git_metadata_component(&os_name) {
            continue;
        }
        let Some(name) = os_name.to_str() else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let ft = meta.file_type();
        let rel = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };

        if ft.is_symlink() {
            // Never recurse into symlinked directories and never include links
            // that escape the browsed folder root.
            if let Ok(target) = path.canonicalize() {
                if target.starts_with(canonical_root) && target.is_file() {
                    if files.len() >= max_files {
                        *truncated = true;
                        break;
                    }
                    files.push(rel);
                }
            }
            continue;
        }

        if ft.is_dir() {
            if depth >= max_depth {
                *truncated = true;
                continue;
            }
            stack.push((path, rel, depth + 1));
        } else if ft.is_file() {
            if files.len() >= max_files {
                *truncated = true;
                break;
            }
            files.push(rel);
        }
    }
}

/// Reads a single file from a folder previously registered via [`list_folder_files`].
/// Enforces the same lexical, symlink-escape, FIFO (`O_NONBLOCK`), and 8 MiB caps
/// as [`crate::engine::GitReader::get_file_blob`].
pub fn get_folder_file_blob(
    folder_path: &str,
    file_path: &str,
    with_base: bool,
) -> Result<FileBlob, CommandError> {
    let root = require_registered_folder(folder_path)?;
    sandbox_join(&root, file_path)?;
    let mut disk_base = None;
    let bytes = match sandbox_join_canonical(&root, file_path) {
        Ok(dest) if dest.exists() => {
            let bytes = read_working_tree_file(&dest, budget::MAX_FILE_BYTES)?;
            if with_base {
                disk_base = Some(crate::diff::content_token(Some(&bytes)));
            }
            bytes
        }
        Ok(_) => return Err(format!("File not found: '{file_path}'").into()),
        Err(err) if git_cli::is_sandbox_symlink_escape(&err) => {
            // Mirror GitReader::read_file_blob: if the entry itself is an outbound
            // symlink (parent still inside root), return the link text, never the
            // target's bytes. If a parent directory symlink escapes, sandbox_join_entry
            // fails closed with Err.
            let entry = sandbox_join_entry(&root, file_path)?;
            std::fs::read_link(&entry)
                .map_err(|e| format!("Cannot read symlink '{file_path}': {e}"))?
                .into_os_string()
                .into_encoded_bytes()
        }
        Err(err) => return Err(err.into()),
    };

    Ok(build_file_blob(file_path, &bytes, disk_base))
}

/// Resolves a local path into either a [`WorkspaceTarget::GitRepo`] or a
/// [`WorkspaceTarget::LocalFolder`] without mutating disk or creating `.git`.
///
/// For a plain local folder, validates that it is an existing non-root
/// directory, registers it for bounded read-only browsing, and reports whether
/// a live folder-scoped trust grant already covers it.
pub fn resolve_workspace_target(raw_path: &str) -> Result<WorkspaceTarget, CommandError> {
    let canonical = validate_browsable_folder(raw_path)?;
    let canonical_str = canonical.to_string_lossy().into_owned();
    if git_cli::is_git_repository(&canonical) {
        let resolved = git_cli::resolve_repo_git_safe(&canonical_str)?;
        return Ok(WorkspaceTarget::GitRepo {
            path: resolved.path,
            name: resolved.name,
            is_bare: resolved.is_bare,
            common_dir: resolved.common_dir,
        });
    }
    register_folder(&canonical);
    let name = canonical
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "folder".to_string());
    let trusted = crate::repository_trust::is_local_folder_trusted(&canonical).unwrap_or(false);
    Ok(WorkspaceTarget::LocalFolder {
        path: canonical_str,
        name,
        trusted,
    })
}

/// Resolves a file or directory dropped or launched from the OS into either the
/// enclosing Git repository root or, if none exists, the canonical non-root
/// local directory itself (or its parent directory when `path` is a file).
pub fn find_workspace_target_root(path: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        return None;
    }
    if let Some(git_root) = find_git_root(path) {
        return Some(git_root);
    }
    let start = if path.is_file() {
        path.parent()?.to_path_buf()
    } else {
        path.to_path_buf()
    };
    let canonical = start.canonicalize().ok()?;
    if !canonical.is_dir() || is_filesystem_root(&canonical) {
        return None;
    }
    Some(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::git_in;
    use std::fs;

    #[test]
    fn resolve_path_target_identifies_non_git_file_and_parent_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("111-how-i-build");
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join("SHORTS.md");
        fs::write(&file, "# Shorts\n").unwrap();

        let target = resolve_path_target(file.to_str().unwrap(), None).expect("resolve");
        assert!(target.exists);
        assert_eq!(target.target_kind, "file");
        assert_eq!(
            target.canonical_path,
            file.canonicalize().unwrap().to_string_lossy()
        );
        assert_eq!(
            target.folder_path.as_deref(),
            Some(folder.canonicalize().unwrap().to_string_lossy().as_ref())
        );
        assert_eq!(target.file_name.as_deref(), Some("SHORTS.md"));
        assert_eq!(target.git_root, None);
        assert_eq!(target.relative_to_git_root, None);
    }

    #[test]
    fn resolve_path_target_identifies_git_repo_and_relative_path() {
        let dir = tempfile::tempdir().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        let nested = dir.path().join("src/lib");
        fs::create_dir_all(&nested).unwrap();
        let file = nested.join("app.ts");
        fs::write(&file, "export const x = 1;\n").unwrap();

        let canon_repo = dir.path().canonicalize().unwrap();
        let file_res = resolve_path_target(file.to_str().unwrap(), None).expect("file in repo");
        assert!(file_res.exists);
        assert_eq!(file_res.target_kind, "file");
        assert_eq!(
            file_res.git_root.as_deref(),
            Some(canon_repo.to_string_lossy().as_ref())
        );
        assert_eq!(
            file_res.relative_to_git_root.as_deref(),
            Some("src/lib/app.ts")
        );
        assert_eq!(file_res.file_name.as_deref(), Some("app.ts"));

        // Resolving the git root itself returns "" as relative_to_git_root.
        let root_res = resolve_path_target(dir.path().to_str().unwrap(), None).expect("repo root");
        assert!(root_res.exists);
        assert_eq!(root_res.target_kind, "directory");
        assert_eq!(root_res.relative_to_git_root.as_deref(), Some(""));
        assert_eq!(root_res.file_name, None);
    }

    #[test]
    fn resolve_path_target_handles_quotes_file_uri_and_relative_base() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("my notes");
        fs::create_dir_all(&sub).unwrap();
        let file = sub.join("draft 1.md");
        fs::write(&file, "hello\n").unwrap();

        let quoted = format!("\"{}\"", file.display());
        let res = resolve_path_target(&quoted, None).expect("quoted path");
        assert!(res.exists);
        assert_eq!(res.file_name.as_deref(), Some("draft 1.md"));

        // A file URI is `file:///C:/dir/f` on Windows, `file:///dir/f` elsewhere.
        let uri = url::Url::from_file_path(&file).unwrap().to_string();
        let uri_res = resolve_path_target(&uri, None).expect("file URI");
        assert!(uri_res.exists);
        assert_eq!(uri_res.canonical_path, res.canonical_path);

        let rel_res =
            resolve_path_target("my notes/draft 1.md", Some(dir.path().to_str().unwrap()))
                .expect("relative to base_dir");
        assert!(rel_res.exists);
        assert_eq!(rel_res.canonical_path, res.canonical_path);

        assert!(resolve_path_target("file://evil.example/etc/passwd", None).is_err());
    }

    #[test]
    fn resolve_path_target_expands_tilde_and_refuses_other_users() {
        // Hermetic HOME is set by test_support; create a file inside it.
        let home = home_dir().expect("home dir");
        let marker_dir = home.join("folder-browse-tilde-test");
        fs::create_dir_all(&marker_dir).unwrap();
        let marker_file = marker_dir.join("note.md");
        fs::write(&marker_file, "hi\n").unwrap();

        let res = resolve_path_target("~/folder-browse-tilde-test/note.md", None)
            .expect("tilde expands against HOME");
        assert!(res.exists);
        assert_eq!(res.target_kind, "file");
        assert_eq!(res.file_name.as_deref(), Some("note.md"));

        let bare = resolve_path_target("~", None).expect("bare tilde");
        assert!(bare.exists);
        assert_eq!(bare.target_kind, "directory");

        let err =
            resolve_path_target("~otheruser/secret.txt", None).expect_err("~user must be refused");
        assert!(err.contains("~user"), "got: {}", err.message());

        let _ = fs::remove_dir_all(&marker_dir);
    }

    #[test]
    fn resolve_path_target_reports_missing_with_nearest_ancestor() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist/SHORTS.md");
        let res = resolve_path_target(missing.to_str().unwrap(), None).expect("missing target");
        assert!(!res.exists);
        assert_eq!(res.target_kind, "missing");
        assert_eq!(res.file_name, None);
        assert_eq!(
            res.folder_path.as_deref(),
            Some(
                dir.path()
                    .canonicalize()
                    .unwrap()
                    .to_string_lossy()
                    .as_ref()
            )
        );
    }

    #[test]
    fn resolve_path_target_rejects_empty_nul_and_control_chars() {
        for bad in ["", "   ", "/tmp/a\0b", "/tmp/a\nb", "/tmp/a\u{7}b"] {
            assert!(resolve_path_target(bad, None).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn list_folder_files_refuses_filesystem_root() {
        #[cfg(unix)]
        let root = "/";
        #[cfg(windows)]
        let root = "C:\\";
        let err = list_folder_files(root).expect_err("root must be refused");
        assert!(
            err.contains("filesystem root"),
            "unexpected error: {}",
            err.message()
        );
    }

    #[test]
    fn list_folder_files_walks_sorted_skips_git_and_caps_truncation() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("sub/nested")).unwrap();
        fs::create_dir_all(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join(".git/config"), "[core]\n").unwrap();
        fs::write(dir.path().join("SHORTS.md"), "# Shorts\n").unwrap();
        fs::write(dir.path().join("sub/a.txt"), "a\n").unwrap();
        fs::write(dir.path().join("sub/nested/b.txt"), "b\n").unwrap();

        let listing = list_folder_files(dir.path().to_str().unwrap()).expect("list");
        assert!(!listing.truncated);
        assert_eq!(
            listing.files,
            vec!["SHORTS.md", "sub/a.txt", "sub/nested/b.txt"]
        );

        // File cap triggers truncated = true.
        let capped = list_folder_files_with_limits(dir.path().to_str().unwrap(), 2, 32)
            .expect("capped list");
        assert!(capped.truncated);
        assert_eq!(capped.files.len(), 2);

        // Depth cap triggers truncated = true and omits deeper files.
        let shallow = list_folder_files_with_limits(dir.path().to_str().unwrap(), 100, 1)
            .expect("shallow list");
        assert!(shallow.truncated);
        assert_eq!(shallow.files, vec!["SHORTS.md", "sub/a.txt"]);
    }

    #[test]
    fn get_folder_file_blob_refuses_unregistered_folder_and_reads_registered() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("SHORTS.md"), "# Build\n").unwrap();
        let path_str = dir.path().to_str().unwrap();

        let err = get_folder_file_blob(path_str, "SHORTS.md", false)
            .expect_err("unregistered folder must be refused");
        assert!(
            err.contains("not open for browsing"),
            "unexpected error: {}",
            err.message()
        );

        let _ = list_folder_files(path_str).expect("register via list");
        let blob = get_folder_file_blob(path_str, "SHORTS.md", false).expect("read");
        assert_eq!(blob.path, "SHORTS.md");
        assert!(!blob.is_binary);
        assert_eq!(blob.text.as_deref(), Some("# Build\n"));
        assert_eq!(blob.disk_base, None);

        let with_digest = get_folder_file_blob(path_str, "SHORTS.md", true).expect("read digest");
        assert!(with_digest.disk_base.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn folder_browse_refuses_symlink_escapes_and_parent_traversal() {
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.txt"), "top secret").unwrap();
        let outside_dir = outside.path().join("outside_dir");
        fs::create_dir_all(&outside_dir).unwrap();
        fs::write(outside_dir.join("hidden.txt"), "do not list").unwrap();

        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("ok.md"), "ok\n").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            dir.path().join("leak.txt"),
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside_dir, dir.path().join("dir-leak")).unwrap();

        let root_str = dir.path().to_str().unwrap();
        let listing = list_folder_files(root_str).expect("list");
        // Neither the escaping file link nor anything inside the escaping dir link is listed.
        assert_eq!(listing.files, vec!["ok.md"]);

        // Traversal via `..` or absolute path is refused.
        assert!(get_folder_file_blob(root_str, "../secret.txt", false).is_err());
        assert!(get_folder_file_blob(root_str, "/etc/hosts", false).is_err());
        assert!(get_folder_file_blob(root_str, ".git/config", false).is_err());

        // Directory symlink escape is refused with Err.
        let dir_err = get_folder_file_blob(root_str, "dir-leak/hidden.txt", false)
            .expect_err("dir symlink escape must be refused");
        assert!(
            dir_err.contains("escapes the repository"),
            "got: {}",
            dir_err.message()
        );

        // Direct file symlink returns link text, NEVER the outside file's secret bytes.
        let link_blob = get_folder_file_blob(root_str, "leak.txt", false)
            .expect("direct outbound symlink returns link text");
        let text = link_blob.text.as_deref().unwrap_or("");
        assert!(!text.contains("top secret"), "leaked outside bytes: {text}");
        assert!(text.contains("secret.txt"), "expected link target: {text}");
    }

    #[test]
    fn resolve_workspace_target_opens_plain_folder_without_creating_git() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("README.md"), "# Plain folder\n").unwrap();
        let root_str = dir.path().to_str().unwrap();

        let target = resolve_workspace_target(root_str).expect("resolve plain folder");
        match target {
            WorkspaceTarget::LocalFolder {
                path,
                name,
                trusted,
            } => {
                assert_eq!(Path::new(&path), fs::canonicalize(dir.path()).unwrap());
                assert!(!name.is_empty());
                assert!(!trusted);
            }
            other => panic!("expected LocalFolder, got {other:?}"),
        }
        assert!(
            !dir.path().join(".git").exists(),
            "opening a plain folder must never create .git"
        );
    }

    #[test]
    fn find_workspace_target_root_accepts_plain_folder_and_nested_file() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("notes").join("draft.md");
        fs::create_dir_all(nested.parent().unwrap()).unwrap();
        fs::write(&nested, "hello\n").unwrap();

        let from_dir = find_workspace_target_root(dir.path()).expect("dir root");
        assert_eq!(Path::new(&from_dir), fs::canonicalize(dir.path()).unwrap());

        let from_file = find_workspace_target_root(&nested).expect("file parent root");
        assert_eq!(
            Path::new(&from_file),
            fs::canonicalize(nested.parent().unwrap()).unwrap()
        );

        #[cfg(unix)]
        assert!(
            find_workspace_target_root(Path::new("/")).is_err(),
            "filesystem root must be rejected"
        );
    }

    #[test]
    fn local_folder_trust_and_git_init_promotion_work_end_to_end() {
        let trust_store = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("todo.txt"), "ship it\n").unwrap();
        let canonical = fs::canonicalize(dir.path()).unwrap();

        // Untrusted plain folder is denied with REQUIRED prefix.
        let err = crate::repository_trust::require_local_folder_in(trust_store.path(), &canonical)
            .expect_err("untrusted plain folder must be refused");
        assert!(
            err.message().starts_with(crate::repository_trust::REQUIRED),
            "expected REQUIRED prefix, got: {}",
            err.message()
        );

        // Explicit Git init promotes the plain folder into a Git repo and rejects re-init.
        let promoted = git_cli::init_local_git_repo(dir.path().to_str().unwrap())
            .expect("init_local_git_repo should succeed");
        assert_eq!(Path::new(&promoted.path), canonical);
        assert!(dir.path().join(".git").exists());
        assert!(
            git_cli::init_local_git_repo(dir.path().to_str().unwrap()).is_err(),
            "re-initializing an existing Git repo must be rejected"
        );
    }
}
