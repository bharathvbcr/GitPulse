//! Atomic host-side persistence for active split-group layouts and named split recipes.
//!
//! Stored inside `<host_dir>/layout/` (mode `0700`) as `0600` JSON files written
//! via temp-file + `sync_all` + atomic `rename` with `O_NOFOLLOW`, so webview
//! reloads, cleared `localStorage`, and app restarts restore layouts cleanly
//! against a running protocol-7 `waylode-ptyd`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Maximum JSON snapshot size accepted for a single workspace layout or recipe list.
/// Bounded well below `proto::MAX_HEADER_BYTES` (512 KiB) so no protocol frame can
/// approach the framing ceiling.
pub const MAX_LAYOUT_SNAPSHOT_BYTES: usize = 256 * 1024;
/// Maximum byte length for a repository key identifying a split workspace.
pub const MAX_REPO_KEY_BYTES: usize = 256;

const RECIPES_FILE: &str = "recipes.json";
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Deterministic 128-bit hex digest for mapping an arbitrary `repo_key` to a safe
/// single-component filename without path separators or traversal characters.
fn repo_key_digest(repo_key: &str) -> String {
    fn fnv1a64(seed: u64, bytes: &[u8]) -> u64 {
        let mut h = seed;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }
    let a = fnv1a64(0xcbf2_9ce4_8422_2325, repo_key.as_bytes());
    let b = fnv1a64(0x8422_2325_cbf2_9ce4, repo_key.as_bytes());
    format!("{a:016x}{b:016x}")
}

fn validate_repo_key(repo_key: &str) -> Result<(), String> {
    if repo_key.is_empty() || repo_key.len() > MAX_REPO_KEY_BYTES {
        return Err(format!(
            "repo_key must be 1..={MAX_REPO_KEY_BYTES} bytes, got {}",
            repo_key.len()
        ));
    }
    if repo_key.chars().any(char::is_control) {
        return Err("repo_key must not contain control characters".into());
    }
    Ok(())
}

fn validate_snapshot(snapshot: &str, label: &str) -> Result<(), String> {
    if snapshot.len() > MAX_LAYOUT_SNAPSHOT_BYTES {
        return Err(format!(
            "{label} exceeds maximum size of {MAX_LAYOUT_SNAPSHOT_BYTES} bytes"
        ));
    }
    Ok(())
}

fn read_bounded(path: &Path) -> Result<Option<String>, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
    };
    let mut buf = Vec::new();
    let limit = (MAX_LAYOUT_SNAPSHOT_BYTES + 1) as u64;
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    if buf.len() > MAX_LAYOUT_SNAPSHOT_BYTES {
        return Err(format!(
            "{} exceeds maximum size of {MAX_LAYOUT_SNAPSHOT_BYTES} bytes",
            path.display()
        ));
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|error| format!("{} is not valid UTF-8: {error}", path.display()))
}

fn write_atomic(dir: &Path, target: &Path, data: &str) -> Result<(), String> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".tmp-{}-{seq}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|error| format!("could not stage {}: {error}", target.display()))?;
    let write_res = file
        .write_all(data.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("could not write {}: {error}", target.display()));
    }
    if let Err(error) = std::fs::rename(&tmp, target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("could not replace {}: {error}", target.display()));
    }
    Ok(())
}

fn remove_if_exists(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("could not remove {}: {error}", path.display())),
    }
}

/// Atomic file-backed layout and recipe store inside the terminal host directory.
pub struct LayoutStore {
    dir: PathBuf,
    write_lock: Mutex<()>,
}

impl LayoutStore {
    /// Opens `<host_dir>/layout`, creating it private (`0700`) and refusing symlinks.
    pub fn open(dir: PathBuf) -> Result<Self, String> {
        crate::local_socket::private_dir(&dir)?;
        Ok(Self {
            dir,
            write_lock: Mutex::new(()),
        })
    }

    fn workspace_path(&self, repo_key: &str) -> Result<PathBuf, String> {
        validate_repo_key(repo_key)?;
        Ok(self
            .dir
            .join(format!("workspace-{}.json", repo_key_digest(repo_key))))
    }

    fn recipes_path(&self) -> PathBuf {
        self.dir.join(RECIPES_FILE)
    }

    /// Loads the saved split-group workspace JSON snapshot for `repo_key`, or `None`.
    pub fn load_workspace(&self, repo_key: &str) -> Result<Option<String>, String> {
        let path = self.workspace_path(repo_key)?;
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        read_bounded(&path)
    }

    /// Atomically saves (or deletes when empty) the split-group workspace JSON snapshot for `repo_key`.
    pub fn save_workspace(&self, repo_key: &str, snapshot: &str) -> Result<(), String> {
        validate_snapshot(snapshot, "layout snapshot")?;
        let path = self.workspace_path(repo_key)?;
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if snapshot.is_empty() {
            remove_if_exists(&path)
        } else {
            write_atomic(&self.dir, &path, snapshot)
        }
    }

    /// Loads the saved named split recipes JSON array, or `None` if never saved.
    pub fn load_recipes(&self) -> Result<Option<String>, String> {
        let path = self.recipes_path();
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        read_bounded(&path)
    }

    /// Atomically saves the named split recipes JSON array.
    pub fn save_recipes(&self, recipes: &str) -> Result<(), String> {
        validate_snapshot(recipes, "split recipes")?;
        let path = self.recipes_path();
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if recipes.is_empty() {
            remove_if_exists(&path)
        } else {
            write_atomic(&self.dir, &path, recipes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_and_recipes_persist_atomically_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let store_dir = dir.path().join("layout");
        let store = LayoutStore::open(store_dir.clone()).unwrap();

        assert_eq!(store.load_workspace("repo:/tmp/demo").unwrap(), None);
        assert_eq!(store.load_recipes().unwrap(), None);

        let workspace_json = r#"{"version":2,"groups":[{"id":"g1"}]}"#;
        let recipes_json = r#"[{"id":"r1","name":"Agents + Tests"}]"#;
        store
            .save_workspace("repo:/tmp/demo", workspace_json)
            .unwrap();
        store.save_recipes(recipes_json).unwrap();

        // Reopen from disk to simulate app restart against host directory.
        let reopened = LayoutStore::open(store_dir).unwrap();
        assert_eq!(
            reopened
                .load_workspace("repo:/tmp/demo")
                .unwrap()
                .as_deref(),
            Some(workspace_json)
        );
        assert_eq!(
            reopened.load_recipes().unwrap().as_deref(),
            Some(recipes_json)
        );

        // Empty snapshot removes the persisted workspace entry cleanly.
        reopened.save_workspace("repo:/tmp/demo", "").unwrap();
        assert_eq!(reopened.load_workspace("repo:/tmp/demo").unwrap(), None);
    }

    #[test]
    fn rejects_oversized_snapshots_and_invalid_repo_keys() {
        let dir = tempfile::tempdir().unwrap();
        let store = LayoutStore::open(dir.path().join("layout")).unwrap();

        let huge = "x".repeat(MAX_LAYOUT_SNAPSHOT_BYTES + 1);
        assert!(store.save_workspace("repo:ok", &huge).is_err());
        assert!(store.save_recipes(&huge).is_err());
        assert!(store.save_workspace("", "{}").is_err());
        assert!(store.save_workspace("bad\nkey", "{}").is_err());
    }
}
