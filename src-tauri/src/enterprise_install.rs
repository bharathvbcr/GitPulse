// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode policy install`: puts a policy file where Waylode reads it from, so
//! that the reader will accept it.
//!
//! It runs as an administrator, in a place where on Windows any user can have
//! made the folder first. So a folder that is there already is checked and never
//! changed, and on Windows the check and everything after it go through the same
//! open handle (see [`windows`]), which leaves nothing to swap in between.

use crate::enterprise_policy::{
    check_policy, load_enterprise_policy, parse_policy, read_policy_text, PolicyLoadOutcome,
    ENTERPRISE_POLICY_FILE,
};
use crate::isolation::effective::managed_enterprise_dirs;
use std::path::{Path, PathBuf};

#[cfg(windows)]
mod windows;

/// What [`install`] did.
#[derive(Debug)]
pub struct Installed {
    pub path: PathBuf,
    /// Entries of the policy that will not be in force.
    pub problems: Vec<String>,
}

/// Checks `file` and installs exactly the text that was checked. A policy that
/// would be rejected is not installed, and the one in force stays.
pub fn install(file: &Path) -> Result<Installed, String> {
    let text = read_policy_text(file)?;
    let check = check_policy(parse_policy(&text));
    if let Some(error) = check.error {
        return Err(format!(
            "'{}' would be rejected, so it is not installed: {error}",
            file.display()
        ));
    }
    let path = destination()?;
    let dir = path.parent().ok_or("the policy folder has no parent")?;
    write(dir, text.as_bytes())?;
    Ok(Installed {
        path,
        problems: check.problems,
    })
}

/// The installed policy, or where the first one belongs.
fn destination() -> Result<PathBuf, String> {
    match load_enterprise_policy() {
        PolicyLoadOutcome::Loaded { path, .. } | PolicyLoadOutcome::Rejected { path, .. } => {
            Ok(path)
        }
        // The last one: on Windows that is in the `ProgramData` Windows has on
        // record. The system drive's may not exist, or be a folder a user made.
        PolicyLoadOutcome::Absent => managed_enterprise_dirs()
            .last()
            .map(|dir| dir.join(ENTERPRISE_POLICY_FILE))
            .ok_or_else(|| "this platform has no folder for an organization policy".into()),
    }
}

#[cfg(windows)]
fn write(dir: &Path, bytes: &[u8]) -> Result<(), String> {
    windows::write(dir, bytes, || {})
}

#[cfg(unix)]
fn write(dir: &Path, bytes: &[u8]) -> Result<(), String> {
    // SAFETY: `geteuid` takes nothing, cannot fail and touches no memory.
    if unsafe { libc::geteuid() } != 0 {
        return Err("the policy has to belong to root: run this with sudo".into());
    }
    write_checked(
        dir,
        bytes,
        crate::isolation::effective::is_admin_owned_non_writable,
    )
}

#[cfg(not(any(unix, windows)))]
fn write(_dir: &Path, _bytes: &[u8]) -> Result<(), String> {
    Err("this platform has no folder for an organization policy".into())
}

/// Only root can add to the folders these are in, so names are safe to use here:
/// once a folder passed the check, nobody else can replace it.
#[cfg(unix)]
fn write_checked(
    dir: &Path,
    bytes: &[u8],
    check: impl Fn(&Path) -> Result<bool, String>,
) -> Result<(), String> {
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};

    let failed = |what: &str, path: &Path, e: std::io::Error| {
        format!("failed to {what} '{}': {e}", path.display())
    };
    for folder in dir.parent().into_iter().chain([dir]) {
        match std::fs::DirBuilder::new().mode(0o755).create(folder) {
            // The umask may have taken away the reading that everyone needs.
            Ok(()) => std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| failed("set the permissions of", folder, e))?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(failed("create", folder, e)),
        }
    }
    crate::isolation::effective::verify_managed_paths_ownership(dir, &[], check)?;
    // Waylode reads the policy as the person using it, and refuses to run on one
    // it can see but not reach.
    for folder in dir.parent().into_iter().chain([dir]) {
        let mode = std::fs::metadata(folder)
            .map_err(|e| failed("examine", folder, e))?
            .permissions()
            .mode();
        if mode & 0o011 != 0o011 {
            return Err(format!(
                "users cannot open '{}', so they could not read the policy. Set its mode to 755 and run this again",
                folder.display()
            ));
        }
    }

    let path = dir.join(ENTERPRISE_POLICY_FILE);
    let staged = dir.join(format!("{ENTERPRISE_POLICY_FILE}.{}", std::process::id()));
    let written = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&staged)
            .map_err(|e| failed("create", &staged, e))?;
        file.set_permissions(std::fs::Permissions::from_mode(0o644))
            .and_then(|()| file.write_all(bytes))
            .and_then(|()| file.sync_all())
            .map_err(|e| failed("write", &staged, e))?;
        std::fs::rename(&staged, &path).map_err(|e| failed("replace", &path, e))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    written
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn names(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn makes_the_folders_and_replaces_the_policy() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("Waylode/managed");
        for text in ["one", "two"] {
            write_checked(&dir, text.as_bytes(), |_| Ok(true)).unwrap();
            let path = dir.join(ENTERPRISE_POLICY_FILE);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
            assert_eq!(mode(&path), 0o644);
        }
        assert_eq!(mode(&dir), 0o755);
        assert_eq!(mode(dir.parent().unwrap()), 0o755);
        assert_eq!(names(&dir), [ENTERPRISE_POLICY_FILE]);
    }

    #[test]
    fn a_folder_that_fails_the_check_is_left_as_it_is() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("Waylode/managed");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let path = dir.join(ENTERPRISE_POLICY_FILE);
        std::fs::write(&path, "old").unwrap();
        let checked = |path: &Path| Ok(mode(path) & 0o022 == 0);
        assert!(write_checked(&dir, b"new", checked).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        assert_eq!(mode(&dir), 0o777);
        assert_eq!(names(&dir), [ENTERPRISE_POLICY_FILE]);
    }

    #[test]
    fn a_folder_that_users_cannot_open_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("Waylode/managed");
        std::fs::create_dir_all(&dir).unwrap();
        for folder in [&dir, dir.parent().unwrap()] {
            for closed in [0o700, 0o750] {
                std::fs::set_permissions(folder, std::fs::Permissions::from_mode(closed)).unwrap();
                let error = write_checked(&dir, b"new", |_| Ok(true)).unwrap_err();
                assert!(error.contains("users cannot open"), "{error}");
                assert_eq!(mode(folder), closed);
            }
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(names(&dir).is_empty());
    }

    #[test]
    fn a_policy_that_cannot_be_replaced_leaves_no_copy() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("Waylode/managed");
        let path = dir.join(ENTERPRISE_POLICY_FILE);
        std::fs::create_dir_all(path.join("in the way")).unwrap();
        assert!(write_checked(&dir, b"new", |_| Ok(true)).is_err());
        assert_eq!(names(&dir), [ENTERPRISE_POLICY_FILE]);
    }

    #[test]
    fn a_policy_that_would_be_rejected_is_not_installed() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("policy.json");
        std::fs::write(&file, r#"{"schema_version":9}"#).unwrap();
        let error = install(&file).unwrap_err();
        assert!(error.contains("not installed"), "{error}");
    }
}
