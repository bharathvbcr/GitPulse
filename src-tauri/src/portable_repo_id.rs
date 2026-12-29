// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Portable repository identity anchored in local Git metadata.
//!
//! A repository's portable ID (`repo:<uuid-v4>` or `repo:root:<sha256>`) lives
//! at `<common_git_dir>/waylode-repo-id`. Because it lives in the common Git
//! directory:
//! - every linked worktree of the same repository shares one portable ID;
//! - reading it requires zero Git subprocesses (preserving `repository_trust`'s
//!   invariant that inspection never starts Git);
//! - moving a checkout or rebuilding a VM with fresh inodes preserves identity.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Filename inside `<common_git_dir>` that stores the portable repository ID.
pub const PORTABLE_REPO_ID_FILE: &str = "waylode-repo-id";
const MAX_ID_FILE_BYTES: u64 = 128;

/// Returns true if `id` is a valid portable repository ID (`repo:<uuid>` or
/// `repo:root:<64-lowercase-hex>`).
pub fn is_valid(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("repo:") else {
        return false;
    };
    if let Some(hex) = rest.strip_prefix("root:") {
        return hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    }
    !rest.is_empty()
        && rest.len() <= 64
        && rest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
}

/// Generate a canonical lowercase UUIDv4 portable repository ID (`repo:<uuid>`).
pub fn mint_uuid() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| format!("random bytes unavailable: {e}"))?;
    // RFC 4122 version 4, variant 1.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format!(
        "repo:{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    ))
}

/// Derive a deterministic root-commit anchor (`repo:root:<sha256>`) from a
/// non-empty set of root commit OIDs.
pub fn from_root_commits<'a>(roots: impl IntoIterator<Item = &'a str>) -> Option<String> {
    use sha2::{Digest, Sha256};
    let mut sorted: Vec<&str> = roots
        .into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_unstable();
    sorted.dedup();
    let mut hasher = Sha256::new();
    hasher.update(b"waylode-repo-root-v1\n");
    for root in sorted {
        hasher.update(root.as_bytes());
        hasher.update(b"\n");
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Some(format!("repo:root:{hex}"))
}

/// Pure filesystem resolution of a checkout's common Git directory without
/// spawning `git`. Handles standard `.git/` directories, bare repositories
/// (`HEAD` + `objects/`), and linked worktree `.git` gitfiles (`gitdir: ...`
/// + `commondir`).
pub fn resolve_common_git_dir_fs(checkout: &Path) -> Option<PathBuf> {
    let dot_git = checkout.join(".git");
    let git_dir = if let Ok(meta) = fs::symlink_metadata(&dot_git) {
        if meta.file_type().is_dir() {
            dot_git.canonicalize().ok()?
        } else if meta.file_type().is_file() && meta.len() <= 16 * 1024 {
            let content = fs::read_to_string(&dot_git).ok()?;
            let first = content.lines().next()?.trim();
            let raw = first.strip_prefix("gitdir:")?.trim();
            if !crate::repository_trust::pointer_may_be_opened(raw) {
                return None;
            }
            let candidate = Path::new(raw);
            let joined = if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                checkout.join(candidate)
            };
            joined.canonicalize().ok()?
        } else {
            return None;
        }
    } else if checkout.join("HEAD").is_file() && checkout.join("objects").is_dir() {
        checkout.canonicalize().ok()?
    } else {
        return None;
    };

    let commondir_file = git_dir.join("commondir");
    if let Ok(meta) = fs::symlink_metadata(&commondir_file) {
        if meta.file_type().is_file() && meta.len() <= 16 * 1024 {
            let rel = fs::read_to_string(&commondir_file).ok()?;
            let trimmed = rel.trim();
            if !crate::repository_trust::pointer_may_be_opened(trimmed) {
                return None;
            }
            if !trimmed.is_empty() {
                let target = Path::new(trimmed);
                let resolved = if target.is_absolute() {
                    target.to_path_buf()
                } else {
                    git_dir.join(target)
                };
                return resolved.canonicalize().ok();
            }
        }
    }
    Some(git_dir)
}

/// In-process index mapping portable repository IDs to their last-seen common
/// Git directory, so `verification_gate::checkout_of("repo:...")` can resolve
/// a checkout even before it appears in `approved_checkouts()`.
fn id_checkout_index() -> &'static std::sync::RwLock<std::collections::HashMap<String, PathBuf>> {
    static INDEX: std::sync::OnceLock<
        std::sync::RwLock<std::collections::HashMap<String, PathBuf>>,
    > = std::sync::OnceLock::new();
    INDEX.get_or_init(|| std::sync::RwLock::new(std::collections::HashMap::new()))
}

fn record_common_dir(repo_id: &str, common_git_dir: &Path) {
    if let Ok(mut map) = id_checkout_index().write() {
        map.insert(repo_id.to_owned(), common_git_dir.to_path_buf());
    }
}

/// Resolve the checkout directory for a portable repository ID from the
/// in-process index (falling back from `common_git_dir` to its parent when
/// named `.git`).
pub fn known_checkout_for_id(repo_id: &str) -> Option<PathBuf> {
    let common = id_checkout_index().read().ok()?.get(repo_id)?.clone();
    let checkout = match common.file_name() {
        Some(name) if name == ".git" => common.parent()?.to_path_buf(),
        _ => common,
    };
    checkout.is_dir().then_some(checkout)
}

/// Read `<common_git_dir>/waylode-repo-id` without following symlinks and
/// without spawning Git.
pub fn read_for_common_dir(common_git_dir: &Path) -> Option<String> {
    let path = common_git_dir.join(PORTABLE_REPO_ID_FILE);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_ID_FILE_BYTES {
        return None;
    }
    let raw = fs::read_to_string(&path).ok()?;
    let trimmed = raw.trim();
    if is_valid(trimmed) {
        record_common_dir(trimmed, common_git_dir);
        Some(trimmed.to_owned())
    } else {
        None
    }
}

/// Read the portable repository ID for a checkout without spawning Git.
pub fn read_for_checkout(checkout: &Path) -> Option<String> {
    let common = resolve_common_git_dir_fs(checkout)?;
    read_for_common_dir(&common)
}

/// Write `repo_id` atomically to `<common_git_dir>/waylode-repo-id`.
pub fn write_for_common_dir(common_git_dir: &Path, repo_id: &str) -> Result<(), String> {
    if !is_valid(repo_id) {
        return Err(format!("invalid portable repository ID: {repo_id:?}"));
    }
    if !common_git_dir.is_dir() {
        return Err(format!(
            "common git directory does not exist: {}",
            common_git_dir.display()
        ));
    }
    let target = common_git_dir.join(PORTABLE_REPO_ID_FILE);
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to write portable repository ID through symlink {}",
                target.display()
            ));
        }
    }
    crate::fs_entry::install_inside(
        common_git_dir,
        &target,
        &mut format!("{repo_id}\n").as_bytes(),
        None,
    )?;
    record_common_dir(repo_id, common_git_dir);
    Ok(())
}

/// Return the existing portable repository ID for `common_git_dir`, or mint and
/// persist a new canonical UUIDv4 if none exists yet. Uses `O_EXCL` creation so
/// concurrent callers converge on the exact same ID.
pub fn ensure_for_common_dir(common_git_dir: &Path) -> Result<String, String> {
    if let Some(existing) = read_for_common_dir(common_git_dir) {
        return Ok(existing);
    }
    if !common_git_dir.is_dir() {
        return Err(format!(
            "common git directory does not exist: {}",
            common_git_dir.display()
        ));
    }
    let minted = mint_uuid()?;
    let target = common_git_dir.join(PORTABLE_REPO_ID_FILE);
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    match opts.open(&target) {
        Ok(mut file) => {
            file.write_all(format!("{minted}\n").as_bytes())
                .and_then(|()| file.sync_all())
                .map_err(|e| {
                    let _ = fs::remove_file(&target);
                    format!("cannot write {}: {e}", target.display())
                })?;
            record_common_dir(&minted, common_git_dir);
            Ok(minted)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // Another thread/process created the file concurrently; wait briefly
            // for its flush if needed and read the winning ID.
            for _ in 0..20 {
                if let Some(existing) = read_for_common_dir(common_git_dir) {
                    return Ok(existing);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            write_for_common_dir(common_git_dir, &minted)?;
            Ok(minted)
        }
        Err(e) => Err(format!("cannot create {}: {e}", target.display())),
    }
}

/// Return or mint the portable repository ID for a checkout directory using
/// pure filesystem `.git` resolution (zero Git spawns).
pub fn ensure_for_checkout(checkout: &Path) -> Result<String, String> {
    let common = resolve_common_git_dir_fs(checkout).ok_or_else(|| {
        format!(
            "cannot resolve common git directory for {}",
            checkout.display()
        )
    })?;
    ensure_for_common_dir(&common)
}

/// Compute a POSIX-normalized path of `target` relative to `repo_root`.
/// Returns `"."` when they name the same directory.
pub fn repo_relative_path(repo_root: &Path, target: &Path) -> Option<String> {
    let root_canon = fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let target_canon = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    if root_canon == target_canon {
        return Some(".".to_owned());
    }
    if let Ok(rel) = target_canon.strip_prefix(&root_canon) {
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        return Some(if parts.is_empty() {
            ".".to_owned()
        } else {
            parts.join("/")
        });
    }
    // Sibling worktree path relative to repo_root (using `..` segments).
    let root_comps: Vec<_> = root_canon.components().collect();
    let target_comps: Vec<_> = target_canon.components().collect();
    let common = root_comps
        .iter()
        .zip(target_comps.iter())
        .take_while(|(a, b)| a == b)
        .count();
    if common == 0 {
        return None;
    }
    let mut parts = Vec::new();
    for _ in common..root_comps.len() {
        parts.push("..".to_owned());
    }
    for comp in &target_comps[common..] {
        parts.push(comp.as_os_str().to_string_lossy().into_owned());
    }
    Some(if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    })
}

/// Resolve a repo-relative path (POSIX `/` separated) against `repo_root`.
/// Refuses absolute paths and rejects escaping above `repo_root` when
/// `allow_parent` is false.
pub fn resolve_relative_path(repo_root: &Path, rel: &str, allow_parent: bool) -> Option<PathBuf> {
    let trimmed = rel.trim();
    if trimmed.is_empty() || trimmed == "." {
        return Some(repo_root.to_path_buf());
    }
    let rel_path = Path::new(trimmed);
    if rel_path.is_absolute() {
        return None;
    }
    let mut out = repo_root.to_path_buf();
    for comp in rel_path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(part) => out.push(part),
            std::path::Component::ParentDir => {
                if !allow_parent {
                    return None;
                }
                out.pop();
            }
            _ => return None,
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mint_and_validate_portable_repo_id() {
        let id = mint_uuid().expect("mint_uuid");
        assert!(id.starts_with("repo:"));
        assert!(is_valid(&id));
        assert!(!is_valid("local:/tmp/foo"));
        assert!(!is_valid("repo:"));
        assert!(!is_valid("repo:../escape"));

        let root_id = from_root_commits(["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]).unwrap();
        assert!(root_id.starts_with("repo:root:"));
        assert!(is_valid(&root_id));
    }

    #[test]
    fn ensure_and_read_roundtrip_on_git_dir() {
        let base =
            std::env::temp_dir().join(format!("waylode-portable-id-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let git_dir = base.join(".git");
        fs::create_dir_all(&git_dir).unwrap();

        assert_eq!(read_for_checkout(&base), None);
        let minted = ensure_for_checkout(&base).expect("ensure");
        assert_eq!(read_for_checkout(&base).as_deref(), Some(minted.as_str()));
        assert_eq!(ensure_for_checkout(&base).unwrap(), minted);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn relative_path_roundtrip() {
        let root = Path::new("/vm/a/repo");
        assert_eq!(repo_relative_path(root, root).as_deref(), Some("."));
        assert_eq!(
            repo_relative_path(root, Path::new("/vm/a/repo/packages/app")).as_deref(),
            Some("packages/app")
        );
        assert_eq!(
            resolve_relative_path(Path::new("/vm/b/repo"), "packages/app", false),
            Some(PathBuf::from("/vm/b/repo/packages/app"))
        );
        assert_eq!(
            resolve_relative_path(Path::new("/vm/b/repo"), ".", false),
            Some(PathBuf::from("/vm/b/repo"))
        );
    }

    /// `\\.\C:\...` is a spelling Windows opens, so only the check on the text keeps it
    /// from being followed. A share nobody has would come to `None` without it as well.
    #[cfg(windows)]
    #[test]
    fn a_pointer_that_names_a_share_or_a_device_is_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let shared = root.join("shared");
        let checkout = root.join("checkout");
        let own = root.join("own");
        for dir in [&shared, &checkout, &own.join(".git")] {
            fs::create_dir_all(dir).unwrap();
        }
        let verbatim = shared.to_str().unwrap();
        let plain = verbatim.strip_prefix(r"\\?\").unwrap();
        let device = format!(r"\\.\{plain}");
        assert!(Path::new(&device).is_dir(), "{device}");

        for (named, followed) in [
            (verbatim, true),
            (plain, true),
            (device.as_str(), false),
            (r"\\waylode.invalid\share\x", false),
        ] {
            let expected = followed.then(|| shared.clone());
            fs::write(checkout.join(".git"), format!("gitdir: {named}\n")).unwrap();
            assert_eq!(resolve_common_git_dir_fs(&checkout), expected, "{named}");
            fs::write(own.join(".git").join("commondir"), format!("{named}\n")).unwrap();
            assert_eq!(resolve_common_git_dir_fs(&own), expected, "{named}");
        }
    }
}
