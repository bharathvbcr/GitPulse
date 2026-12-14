//! Managed versioned bin directory (`~/.devcouncil/releases/<release_id>/bin`)
//! with atomic active pointer switching (`~/.devcouncil/current`).
//!
//! All toolchain installers (DevCouncil, Manvi, Waylode) stage new binaries into
//! a fresh versioned release directory, carry forward sibling binaries from the
//! currently active release, health-check the staged binaries, and flip
//! `~/.devcouncil/current` atomically so failed or interrupted upgrades never
//! leave mixed versions active.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Minimum number of release directories retained so offline rollback always
/// has at least the active and previous releases available.
const MIN_RETAINED_RELEASES: usize = 2;
/// Default number of recent release directories retained to bound disk usage.
const DEFAULT_RETAINED_RELEASES: usize = 3;

static RELEASE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Returns the managed DevCouncil root directory (`$DEVCOUNCIL_HOME` when set
/// and non-empty, otherwise `~/.devcouncil`).
pub fn managed_root() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("DEVCOUNCIL_HOME") {
        let trimmed = root.to_string_lossy().trim().to_string();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    home_dir().map(|home| home.join(".devcouncil"))
}

/// Returns `~/.devcouncil/releases` for the given managed root.
pub fn releases_dir(root: &Path) -> PathBuf {
    root.join("releases")
}

/// Returns `~/.devcouncil/releases/<release_id>`.
pub fn release_dir(root: &Path, release_id: &str) -> PathBuf {
    releases_dir(root).join(release_id)
}

/// Returns `~/.devcouncil/releases/<release_id>/bin`.
pub fn release_bin_dir(root: &Path, release_id: &str) -> PathBuf {
    release_dir(root, release_id).join("bin")
}

/// Returns `~/.devcouncil/current`.
pub fn current_link(root: &Path) -> PathBuf {
    root.join("current")
}

/// Returns `~/.devcouncil/current/bin` for the given managed root.
pub fn active_bin_dir(root: &Path) -> PathBuf {
    current_link(root).join("bin")
}

/// Returns `~/.devcouncil/current/bin` for the process's managed root.
pub fn managed_current_bin_dir() -> Option<PathBuf> {
    managed_root().map(|root| active_bin_dir(&root))
}

/// Resolves `bin_name` inside `~/.devcouncil/current/bin` if that file exists.
pub fn managed_current_bin(bin_name: &str) -> Option<PathBuf> {
    let dir = managed_current_bin_dir()?;
    let candidate = dir.join(bin_name);
    if candidate.is_file() {
        Some(candidate)
    } else {
        None
    }
}

/// Generates a unique, lexically sortable release identifier.
pub fn new_release_id(label: &str) -> String {
    let safe_label: String = label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let prefix = if safe_label.is_empty() {
        "waylode".to_string()
    } else {
        safe_label
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = RELEASE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{nanos}-{seq}")
}

/// A staged release directory under `<root>/releases/<release_id>` that cleans
/// itself up on drop unless [`StagedRelease::activate`] succeeds.
pub struct StagedRelease {
    root: PathBuf,
    release_id: String,
    release_root: PathBuf,
    bin_dir: PathBuf,
    activated: bool,
}

impl StagedRelease {
    /// Creates a new staged release directory `<root>/releases/<release_id>/bin`
    /// and carries forward existing binaries/symlinks from `<root>/current/bin`
    /// so single-tool installs preserve sibling binaries.
    pub fn create(root: &Path, label: &str) -> Result<Self, String> {
        let release_id = new_release_id(label);
        let release_root = release_dir(root, &release_id);
        let bin_dir = release_bin_dir(root, &release_id);
        fs::create_dir_all(&bin_dir)
            .map_err(|e| format!("create staged release {}: {e}", bin_dir.display()))?;
        let prev_bin = active_bin_dir(root);
        if let Err(err) = carry_forward_bin_dir(&prev_bin, &bin_dir) {
            let _ = fs::remove_dir_all(&release_root);
            return Err(format!("carry forward active release binaries: {err}"));
        }
        Ok(Self {
            root: root.to_path_buf(),
            release_id,
            release_root,
            bin_dir,
            activated: false,
        })
    }

    /// Root of the staged release (`<root>/releases/<release_id>`), suitable for
    /// `cargo install --root <release_root>`.
    pub fn release_root(&self) -> &Path {
        &self.release_root
    }

    /// Staged `bin/` directory (`<root>/releases/<release_id>/bin`), suitable
    /// for `GOBIN=<bin_dir>` or prebuilt binary extraction.
    pub fn bin_dir(&self) -> &Path {
        &self.bin_dir
    }

    /// Path to a specific binary inside the staged `bin/` directory.
    pub fn staged_bin(&self, bin_name: &str) -> PathBuf {
        self.bin_dir.join(bin_name)
    }

    /// Atomically switches `<root>/current` to this release, prunes older
    /// releases (retaining at least 2), and returns `<root>/current/bin`.
    pub fn activate(mut self) -> Result<PathBuf, String> {
        let prev = current_release_id(&self.root);
        activate_release(&self.root, &self.release_id)?;
        self.activated = true;
        let _ = prune_releases(
            &self.root,
            DEFAULT_RETAINED_RELEASES,
            &self.release_id,
            prev.as_deref(),
        );
        Ok(active_bin_dir(&self.root))
    }
}

impl Drop for StagedRelease {
    fn drop(&mut self) {
        if !self.activated {
            let _ = fs::remove_dir_all(&self.release_root);
        }
    }
}

fn carry_forward_bin_dir(src_dir: &Path, dst_dir: &Path) -> Result<(), String> {
    let entries = match fs::read_dir(src_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("read {}: {e}", src_dir.display())),
    };
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with(".tmp-") || name_str.contains(".devcouncil-old-") {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst_dir.join(&name);
        let meta = fs::symlink_metadata(&src_path).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            #[cfg(unix)]
            {
                let target = fs::read_link(&src_path).map_err(|e| e.to_string())?;
                std::os::unix::fs::symlink(&target, &dst_path).map_err(|e| e.to_string())?;
            }
            #[cfg(windows)]
            {
                if src_path.is_file() {
                    fs::copy(&src_path, &dst_path).map_err(|e| e.to_string())?;
                }
            }
        } else if meta.is_file() {
            fs::copy(&src_path, &dst_path).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                let perms = meta.permissions();
                let _ = fs::set_permissions(&dst_path, perms);
            }
        }
    }
    Ok(())
}

/// Returns the release ID currently pointed to by `<root>/current`, if any.
pub fn current_release_id(root: &Path) -> Option<String> {
    let resolved = fs::canonicalize(current_link(root)).ok()?;
    let rels = fs::canonicalize(releases_dir(root)).ok()?;
    let rel = resolved.strip_prefix(&rels).ok()?;
    let mut comps = rel.components();
    let first = comps.next()?;
    if comps.next().is_some() {
        return None;
    }
    Some(first.as_os_str().to_string_lossy().into_owned())
}

/// Atomically switches `<root>/current` to `releases/<release_id>`.
///
/// On POSIX, creates a temporary relative symlink inside `<root>` and renames
/// it over `<root>/current`. On Windows, creates a directory junction via
/// `cmd /C mklink /J` (no admin privileges required) and swaps it into place.
pub fn activate_release(root: &Path, release_id: &str) -> Result<(), String> {
    let target_bin = release_bin_dir(root, release_id);
    if !target_bin.is_dir() {
        return Err(format!(
            "cannot activate release {release_id}: missing {}",
            target_bin.display()
        ));
    }
    let link_path = current_link(root);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();

    #[cfg(unix)]
    {
        if let Ok(meta) = fs::symlink_metadata(&link_path) {
            if meta.is_dir() && !meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to replace {}: it is a regular directory, not a symlink",
                    link_path.display()
                ));
            }
        }
        let rel_target = Path::new("releases").join(release_id);
        let tmp_link = root.join(format!(".current.tmp-{nanos}-{pid}"));
        let _ = fs::remove_file(&tmp_link);
        std::os::unix::fs::symlink(&rel_target, &tmp_link)
            .map_err(|e| format!("create temporary release symlink: {e}"))?;
        if let Err(e) = fs::rename(&tmp_link, &link_path) {
            let _ = fs::remove_file(&tmp_link);
            return Err(format!(
                "atomically switch {} -> {}: {e}",
                link_path.display(),
                rel_target.display()
            ));
        }
        Ok(())
    }

    #[cfg(windows)]
    {
        let abs_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let abs_target = release_dir(&abs_root, release_id);
        let tmp_link = abs_root.join(format!(".current.tmp-{nanos}-{pid}"));
        let _ = fs::remove_dir(&tmp_link);

        let mut cmd = std::process::Command::new("cmd");
        cmd.args([
            "/C",
            "mklink",
            "/J",
            &tmp_link.display().to_string(),
            &abs_target.display().to_string(),
        ]);
        let run = crate::engine::process::run_bounded_capped(
            cmd,
            "mklink /J",
            std::time::Duration::from_secs(30),
            None,
            64 * 1024,
        )
        .map_err(|e| e.into_message())?;
        if !run.success {
            return Err(format!(
                "mklink /J failed: {}",
                String::from_utf8_lossy(&run.stderr).trim()
            ));
        }

        let backup = if fs::symlink_metadata(&link_path).is_ok() {
            let b = abs_root.join(format!(".current.prev-{nanos}-{pid}"));
            fs::rename(&link_path, &b).map_err(|e| {
                let _ = fs::remove_dir(&tmp_link);
                format!("move previous {} aside: {e}", link_path.display())
            })?;
            Some(b)
        } else {
            None
        };

        if let Err(e) = fs::rename(&tmp_link, &link_path) {
            let _ = fs::remove_dir(&tmp_link);
            if let Some(ref b) = backup {
                let _ = fs::rename(b, &link_path);
            }
            return Err(format!("activate {}: {e}", link_path.display()));
        }
        if let Some(b) = backup {
            let _ = fs::remove_dir(&b);
        }
        Ok(())
    }
}

/// Prunes old release directories under `<root>/releases`, always keeping at
/// least `max(keep_count, MIN_RETAINED_RELEASES)` newest releases plus the
/// active and previous release IDs.
pub fn prune_releases(
    root: &Path,
    keep_count: usize,
    active_id: &str,
    previous_id: Option<&str>,
) -> Result<Vec<String>, String> {
    let keep_n = keep_count.max(MIN_RETAINED_RELEASES);
    let rels_dir = releases_dir(root);
    let entries = match fs::read_dir(&rels_dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let mut items: Vec<(String, SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if !path.join("bin").is_dir() {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(UNIX_EPOCH);
        items.push((name, mtime));
    }
    items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));

    let mut pruned = Vec::new();
    for (idx, (id, _)) in items.into_iter().enumerate() {
        if idx < keep_n || id == active_id || previous_id == Some(id.as_str()) {
            continue;
        }
        if fs::remove_dir_all(rels_dir.join(&id)).is_ok() {
            pruned.push(id);
        }
    }
    Ok(pruned)
}

/// Scans legacy bin directories (`~/.local/bin`, `~/.cargo/bin`, `~/go/bin`,
/// and `app_bin_dir_path()`) for stale copies of `bin_names` distinct from
/// `~/.devcouncil/current/bin`.
pub fn detect_legacy_copies(bin_names: &[&str]) -> Vec<PathBuf> {
    let active_dir = managed_current_bin_dir();
    let mut dirs = Vec::new();
    if let Some(home) = home_dir() {
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join(".cargo").join("bin"));
        dirs.push(home.join("go").join("bin"));
    }
    if let Ok(app_bin) = super::release::app_bin_dir_path() {
        dirs.push(app_bin);
    }

    let mut found = Vec::new();
    for dir in dirs {
        for name in bin_names {
            let candidate = dir.join(name);
            if !candidate.is_file() {
                continue;
            }
            if let Some(ref active) = active_dir {
                let active_bin = active.join(name);
                if same_canonical_path(&candidate, &active_bin) {
                    continue;
                }
            }
            if !found.contains(&candidate) {
                found.push(candidate);
            }
        }
    }
    found
}

fn same_canonical_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_release_activates_atomically_and_carries_forward_siblings() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();

        // Release 1: devmap
        let stage1 = StagedRelease::create(root, "devmap").unwrap();
        fs::write(stage1.staged_bin("devmap"), b"devmap-v1").unwrap();
        let active1 = stage1.activate().unwrap();
        assert_eq!(fs::read(active1.join("devmap")).unwrap(), b"devmap-v1");
        let rel1 = current_release_id(root).unwrap();

        // Release 2: manvi (devmap must carry forward)
        let stage2 = StagedRelease::create(root, "manvi").unwrap();
        fs::write(stage2.staged_bin("manvi"), b"manvi-v1").unwrap();
        let active2 = stage2.activate().unwrap();
        assert_eq!(fs::read(active2.join("devmap")).unwrap(), b"devmap-v1");
        assert_eq!(fs::read(active2.join("manvi")).unwrap(), b"manvi-v1");
        let rel2 = current_release_id(root).unwrap();
        assert_ne!(rel1, rel2);

        // Simulated mid-install failure: drop stage3 without activating.
        {
            let stage3 = StagedRelease::create(root, "devmap").unwrap();
            fs::write(stage3.staged_bin("devmap"), b"devmap-broken").unwrap();
        }
        // Current must still point to rel2 with intact binaries.
        assert_eq!(current_release_id(root).as_deref(), Some(rel2.as_str()));
        assert_eq!(
            fs::read(active_bin_dir(root).join("devmap")).unwrap(),
            b"devmap-v1"
        );
    }

    #[test]
    fn prune_releases_always_retains_at_least_two() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        for id in ["r1", "r2", "r3", "r4"] {
            fs::create_dir_all(release_bin_dir(root, id)).unwrap();
        }
        let pruned = prune_releases(root, 1, "r4", Some("r3")).unwrap();
        assert_eq!(pruned.len(), 2);
        assert!(release_bin_dir(root, "r4").is_dir());
        assert!(release_bin_dir(root, "r3").is_dir());
    }
}
