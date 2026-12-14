//! User configuration helpers and declarative workspace layout engine (`waylode-layout/1`).
//!
//! Strict two-tier security split:
//! - User layouts live in `~/.config/waylode/layouts/*.json`.
//! - Human approval records for executable repository layouts live under
//!   `layout-approvals-v1` (strictly outside Tier-A live reload).

pub mod layouts;

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Environment override for hermetic testing of user config directory.
pub const USER_CONFIG_DIR_ENV: &str = "WAYLODE_CONFIG_DIR";

/// Maximum user config file size read into memory (1 MiB).
const MAX_CONFIG_FILE_BYTES: u64 = 1024 * 1024;

/// Resolves `~/.config/waylode/` (respecting `WAYLODE_CONFIG_DIR` and `XDG_CONFIG_HOME`).
pub fn default_config_dir() -> Option<PathBuf> {
    if let Ok(override_dir) = std::env::var(USER_CONFIG_DIR_ENV) {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    if let Some(dir) = crate::tool_config::default_config_dir() {
        return Some(dir);
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed).join("waylode"));
        }
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    Some(home.join(".config").join("waylode"))
}

/// Resolves the Tier-B approval store directory (`<config_dir>/layout-approvals-v1`).
pub fn approval_store_dir() -> Option<PathBuf> {
    default_config_dir().map(|dir| dir.join(layouts::LAYOUT_APPROVAL_DIR))
}

/// Reads a regular file (refusing symlinks on Unix via `O_NOFOLLOW`) with a size cap.
pub(crate) fn read_regular_file_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let meta =
        fs::symlink_metadata(path).map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink config file {}", path.display()));
    }
    if !meta.file_type().is_file() {
        return Err(format!(
            "config path {} is not a regular file",
            path.display()
        ));
    }
    if meta.len() > MAX_CONFIG_FILE_BYTES {
        return Err(format!(
            "config file {} exceeds {} byte limit",
            path.display(),
            MAX_CONFIG_FILE_BYTES
        ));
    }

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_CONFIG_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if buf.len() as u64 > MAX_CONFIG_FILE_BYTES {
        return Err(format!(
            "config file {} exceeded {} byte limit while reading",
            path.display(),
            MAX_CONFIG_FILE_BYTES
        ));
    }
    Ok(buf)
}

pub(crate) fn read_regular_file_string(path: &Path) -> Result<String, String> {
    let bytes = read_regular_file_bytes(path)?;
    String::from_utf8(bytes).map_err(|e| format!("{} is not valid UTF-8: {e}", path.display()))
}

/// Atomically writes `bytes` with `0600` permissions on Unix and `O_NOFOLLOW` protection.
pub(crate) fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!("refusing to overwrite symlink {}", path.display()));
        }
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("config path {} has no parent directory", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create directory {}: {e}", parent.display()))?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let pid = std::process::id();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{pid}.{nonce}"));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
        opts.custom_flags(libc::O_NOFOLLOW);
    }

    let mut file = opts
        .open(&tmp_path)
        .map_err(|e| format!("cannot create temp file {}: {e}", tmp_path.display()))?;
    if let Err(err) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed writing {}: {err}", tmp_path.display()));
    }
    drop(file);

    fs::rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("cannot atomically replace {}: {e}", path.display())
    })
}
