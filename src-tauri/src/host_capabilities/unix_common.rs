//! Shared POSIX helpers used by `macos.rs` and `linux.rs`.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{CliBinaryInspection, CliBinaryState};

const UNIX_PATH_NOTE: &str = "The MCP registration uses the full path and works either way; \
     Claude Code hooks call waylode-hook by name, so ~/.local/bin must be on your shell's PATH.";

pub(crate) fn effective_uid() -> u32 {
    // SAFETY: `geteuid` takes no arguments and cannot fail.
    unsafe { libc::geteuid() }
}

/// Verifies that `path` is owned by the current effective user and writable by
/// no one else (preserving the T-57 user-private group rule via `fs_entry`).
pub(crate) fn verify_private_ownership_posix(path: &Path, what: &str) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|error| format!("cannot inspect {what}: {error}"))?;
    verify_metadata_private_posix(&meta, effective_uid(), &crate::fs_entry::user_private_group, what)
}

pub(crate) fn verify_metadata_private_posix(
    meta: &fs::Metadata,
    euid: u32,
    group_holds_only_this_user: &dyn Fn(u32) -> bool,
    what: &str,
) -> Result<(), String> {
    if meta.uid() != euid {
        return Err(format!("{what} is not owned by this user"));
    }
    if meta.mode() & 0o002 != 0 {
        return Err(format!("{what} is writable by every user"));
    }
    if !crate::fs_entry::writable_by_this_user_only_with(meta, group_holds_only_this_user) {
        return Err(format!(
            "{what} is writable by a group other users can be in"
        ));
    }
    Ok(())
}

pub(crate) fn unix_cli_bin_dir(home: &Path) -> PathBuf {
    home.join(".local").join("bin")
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (fs::canonicalize(a), fs::canonicalize(b)),
            (Ok(x), Ok(y)) if x == y
        )
}

pub(crate) fn is_repointable_symlink(target: &Path) -> bool {
    let target_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(
        target_name.as_str(),
        "waylode-mcp"
            | "waylode-mcp.exe"
            | "waylode-hook"
            | "waylode-hook.exe"
            | "gitpulse-mcp"
            | "gitpulse-mcp.exe"
            | "gitpulse-hook"
            | "gitpulse-hook.exe"
    ) {
        return true;
    }
    target.components().any(|c| {
        c.as_os_str().to_str().is_some_and(|seg| {
            matches!(
                seg.to_ascii_lowercase().as_str(),
                "waylode.app" | "gitpulse.app" | "waylode" | "gitpulse"
            )
        })
    })
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@%_+=:,./-".contains(&b))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub(crate) fn inspect_unix_cli_binary(dest: &Path, source: &Path) -> CliBinaryInspection {
    if let Some(dir) = dest.parent() {
        if dir.exists() && !dir.is_dir() {
            return CliBinaryInspection {
                state: CliBinaryState::Blocked,
                detail: format!("{} exists and is not a directory", dir.display()),
                commands: Vec::new(),
            };
        }
    }
    match fs::symlink_metadata(dest) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => CliBinaryInspection {
            state: CliBinaryState::Todo,
            detail: format!("Creates a link to {}. {UNIX_PATH_NOTE}", source.display()),
            commands: Vec::new(),
        },
        Err(e) => CliBinaryInspection {
            state: CliBinaryState::Blocked,
            detail: format!("could not inspect {}: {e}", dest.display()),
            commands: Vec::new(),
        },
        Ok(meta) if meta.file_type().is_symlink() => match fs::read_link(dest) {
            Ok(target) if same_file(&target, source) => CliBinaryInspection {
                state: CliBinaryState::Done,
                detail: format!("Already linked to this app. {UNIX_PATH_NOTE}"),
                commands: Vec::new(),
            },
            Ok(target) if is_repointable_symlink(&target) => CliBinaryInspection {
                state: CliBinaryState::Todo,
                detail: format!(
                    "Updates stale link from {} to {}. {UNIX_PATH_NOTE}",
                    target.display(),
                    source.display()
                ),
                commands: Vec::new(),
            },
            Ok(target) => CliBinaryInspection {
                state: CliBinaryState::Blocked,
                detail: format!(
                    "Left alone: it is a link to {}, not to this app.",
                    target.display()
                ),
                commands: vec![format!(
                    "ln -sfn {} {}",
                    shell_quote(&source.to_string_lossy()),
                    shell_quote(&dest.to_string_lossy())
                )],
            },
            Err(e) => CliBinaryInspection {
                state: CliBinaryState::Blocked,
                detail: format!("could not read the link {}: {e}", dest.display()),
                commands: vec![format!(
                    "ln -sfn {} {}",
                    shell_quote(&source.to_string_lossy()),
                    shell_quote(&dest.to_string_lossy())
                )],
            },
        },
        Ok(_) => CliBinaryInspection {
            state: CliBinaryState::Blocked,
            detail: "Left alone: a file you put there is not a link.".into(),
            commands: Vec::new(),
        },
    }
}

pub(crate) fn install_unix_cli_binary(dest: &Path, source: &Path) -> Result<(), String> {
    static LINK_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    if let Some(dir) = dest.parent() {
        fs::create_dir_all(dir)
            .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    }

    match fs::symlink_metadata(dest) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::os::unix::fs::symlink(source, dest)
                .map_err(|e| format!("could not link {}: {e}", dest.display()))
        }
        Ok(meta) if meta.file_type().is_symlink() => {
            let target = fs::read_link(dest)
                .map_err(|e| format!("could not read existing link {}: {e}", dest.display()))?;
            if !same_file(&target, source) && !is_repointable_symlink(&target) {
                return Err(format!(
                    "refusing to overwrite foreign symlink {} pointing to {}",
                    dest.display(),
                    target.display()
                ));
            }
            let parent = dest.parent().unwrap_or_else(|| Path::new("."));
            let name = dest
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("waylode-link");
            let seq = LINK_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let tmp = parent.join(format!(".{name}.waylode-link-{}-{seq}", std::process::id()));
            std::os::unix::fs::symlink(source, &tmp)
                .map_err(|e| format!("could not stage link {}: {e}", tmp.display()))?;
            fs::rename(&tmp, dest).map_err(|e| {
                let _ = fs::remove_file(&tmp);
                format!("could not replace link {}: {e}", dest.display())
            })
        }
        Ok(_) => Err(format!(
            "refusing to overwrite non-symlink at {}",
            dest.display()
        )),
        Err(e) => Err(format!("could not inspect {}: {e}", dest.display())),
    }
}

pub(crate) fn is_dir_on_posix_path(bin_dir: &Path) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    let canonical_target = fs::canonicalize(bin_dir).ok();
    std::env::split_paths(&path_var).any(|entry| {
        entry == bin_dir
            || canonical_target
                .as_ref()
                .is_some_and(|canon| fs::canonicalize(&entry).ok().as_ref() == Some(canon))
    })
}

pub(crate) fn has_linked_agent_binaries(bin_dir: &Path) -> bool {
    fs::symlink_metadata(bin_dir.join("waylode-mcp")).is_ok()
        && fs::symlink_metadata(bin_dir.join("waylode-hook")).is_ok()
}
