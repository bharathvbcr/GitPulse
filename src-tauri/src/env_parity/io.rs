//! Safe, symlink-refusing, worktree-contained file I/O for `.env*` files.

use crate::ipc_error::CommandError;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Returns true when a file name is a `.env` file (`.env` or `.env.*`).
pub fn is_env_filename(name: &str) -> bool {
    name == ".env" || name.starts_with(".env.")
}

/// Returns true when a file name is a template/example env file that is
/// expected to be committed to Git rather than ignored.
pub fn is_template_env_filename(name: &str) -> bool {
    matches!(
        name,
        ".env.example" | ".env.sample" | ".env.template" | ".env.dist"
    )
}

/// Validates and resolves `relative_path` inside `worktree_root`.
///
/// Enforces:
/// - `relative_path` is strictly relative (no `..`, no root/prefix components).
/// - The target file name is `.env` or `.env.*`.
/// - No component along the path (nor the target file itself) is a symlink.
/// - The resolved parent directory stays contained within canonical
///   `worktree_root`.
pub fn resolve_contained_env_path(
    worktree_root: &Path,
    relative_path: &str,
) -> Result<PathBuf, CommandError> {
    if relative_path.is_empty() || relative_path.contains('\0') {
        return Err("Environment file path cannot be empty.".into());
    }

    let rel = Path::new(relative_path);
    if rel.is_absolute() {
        return Err("Environment file path must be relative to the worktree root.".into());
    }

    let mut clean_components: Vec<std::ffi::OsString> = Vec::new();
    for component in rel.components() {
        match component {
            Component::Normal(part) => clean_components.push(part.to_os_string()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(
                    "Environment file path cannot traverse outside the worktree root.".into(),
                );
            }
        }
    }

    let Some(file_name) = clean_components.last().and_then(|s| s.to_str()) else {
        return Err("Environment file path must name a file.".into());
    };
    if !is_env_filename(file_name) {
        return Err(format!(
            "Refused to access `{relative_path}`: only `.env` and `.env.*` files are permitted."
        )
        .into());
    }

    let canonical_root = fs::canonicalize(worktree_root)
        .map_err(|e| CommandError::from(format!("Worktree root could not be resolved: {e}")))?;

    // Walk every component from canonical_root and refuse any symlink.
    let mut current = canonical_root.clone();
    for (idx, part) in clean_components.iter().enumerate() {
        current.push(part);
        let is_last = idx + 1 == clean_components.len();
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "Refused to access `{relative_path}`: symbolic links are not allowed."
                    )
                    .into());
                }
                if is_last && !meta.file_type().is_file() {
                    return Err(format!(
                        "Refused to access `{relative_path}`: target is not a regular file."
                    )
                    .into());
                }
                if !is_last && !meta.file_type().is_dir() {
                    return Err(format!(
                        "Refused to access `{relative_path}`: parent path is not a directory."
                    )
                    .into());
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if !is_last {
                    return Err(
                        format!("Parent directory for `{relative_path}` does not exist.").into(),
                    );
                }
            }
            Err(err) => {
                return Err(format!("Could not inspect `{relative_path}`: {err}").into());
            }
        }
    }

    // Verify parent containment via canonicalize as defense-in-depth.
    let parent = current
        .parent()
        .ok_or_else(|| CommandError::from("Environment file has no parent directory."))?;
    let canonical_parent = fs::canonicalize(parent)
        .map_err(|e| CommandError::from(format!("Could not resolve parent directory: {e}")))?;
    if !canonical_parent.starts_with(&canonical_root) {
        return Err("Environment file escapes the worktree root.".into());
    }

    Ok(current)
}

/// Reads a contained `.env*` file as UTF-8, refusing symlinks and files over 2 MiB.
pub fn read_env_file_safe(
    worktree_root: &Path,
    relative_path: &str,
) -> Result<String, CommandError> {
    let target = resolve_contained_env_path(worktree_root, relative_path)?;
    let meta = fs::symlink_metadata(&target)
        .map_err(|e| CommandError::from(format!("Could not read `{relative_path}`: {e}")))?;
    if meta.file_type().is_symlink() {
        return Err(
            format!("Refused to read `{relative_path}`: symbolic links are not allowed.").into(),
        );
    }
    const MAX_ENV_BYTES: u64 = 2 * 1024 * 1024;
    if meta.len() > MAX_ENV_BYTES {
        return Err(format!(
            "Refused to read `{relative_path}`: file exceeds the 2 MiB safety limit."
        )
        .into());
    }
    fs::read_to_string(&target)
        .map_err(|e| CommandError::from(format!("Could not read `{relative_path}`: {e}")))
}

/// Atomically writes `content` to a contained `.env*` file via a temp file in
/// the same directory followed by rename, refusing symlinks.
pub fn write_env_file_atomic(
    worktree_root: &Path,
    relative_path: &str,
    content: &str,
) -> Result<(), CommandError> {
    let target = resolve_contained_env_path(worktree_root, relative_path)?;

    // Capture existing permissions if the file already exists (and re-check symlink).
    let existing_perms = match fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "Refused to write `{relative_path}`: symbolic links are not allowed."
                )
                .into());
            }
            Some(meta.permissions())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            return Err(format!("Could not inspect `{relative_path}` before write: {err}").into());
        }
    };

    let parent = target
        .parent()
        .ok_or_else(|| CommandError::from("Environment file has no parent directory."))?;

    let (temp_path, mut temp_file) = create_unique_temp_file(parent)?;

    if let Some(perms) = existing_perms {
        let _ = fs::set_permissions(&temp_path, perms);
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&temp_path, fs::Permissions::from_mode(0o600));
        }
    }

    let write_res = (|| -> std::io::Result<()> {
        temp_file.write_all(content.as_bytes())?;
        temp_file.sync_all()?;
        Ok(())
    })();
    drop(temp_file);

    if let Err(e) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(CommandError::from(format!(
            "Could not write temp file for `{relative_path}`: {e}"
        )));
    }

    // Final symlink check immediately before atomic rename.
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() {
            let _ = fs::remove_file(&temp_path);
            return Err(format!(
                "Refused to overwrite `{relative_path}`: target became a symbolic link."
            )
            .into());
        }
    }

    if let Err(e) = fs::rename(&temp_path, &target) {
        let _ = fs::remove_file(&temp_path);
        return Err(CommandError::from(format!(
            "Could not atomically replace `{relative_path}`: {e}"
        )));
    }

    Ok(())
}

fn create_unique_temp_file(parent: &Path) -> Result<(PathBuf, fs::File), CommandError> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    for _ in 0..32 {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".waylode-env-{pid}-{nanos}-{seq}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(CommandError::from(format!(
                    "Could not create temp file: {err}"
                )));
            }
        }
    }

    Err("Could not allocate a unique temporary file for atomic .env write.".into())
}
