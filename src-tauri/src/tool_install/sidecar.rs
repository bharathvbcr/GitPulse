//! Resolution of Tauri `externalBin` sidecars bundled inside the Waylode app.
//!
//! Tauri copies each declared `externalBin` beside the main executable inside
//! the application bundle (`Waylode.app/Contents/MacOS/<name>`, `/usr/bin/<name>`,
//! or `<InstallDir>/<name>.exe`) with the target-triple suffix stripped.
//!
//! Local developer and CI builds without `WAYLODE_REQUIRE_SIDECARS=1` synthesize
//! 0-byte placeholder files so `tauri-build` succeeds; this resolver strictly
//! requires a non-empty executable file so placeholders are never treated as
//! installed companion tools.

use std::path::{Path, PathBuf};

#[cfg(test)]
use std::sync::Mutex;

#[cfg(test)]
static TEST_SIDECAR_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Expected executable filename for a bundled sidecar on the current platform.
pub fn sidecar_filename(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

#[cfg(unix)]
fn is_usable_sidecar(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.len() > 0 && (meta.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_usable_sidecar(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.len() > 0)
        .unwrap_or(false)
}

/// Look up a usable bundled sidecar `name` inside `dir`.
pub fn find_bundled_sidecar_in(dir: &Path, name: &str) -> Option<PathBuf> {
    let candidate = dir.join(sidecar_filename(name));
    is_usable_sidecar(&candidate).then_some(candidate)
}

/// Directory containing the Waylode executable (and Tauri `externalBin` sidecars).
pub fn bundled_sidecar_dir() -> Option<PathBuf> {
    #[cfg(test)]
    {
        if let Some(dir) = TEST_SIDECAR_DIR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            return Some(dir);
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
}

/// Resolve a bundled sidecar binary next to the running Waylode executable.
pub fn resolve_bundled_sidecar(name: &str) -> Option<String> {
    let dir = bundled_sidecar_dir()?;
    find_bundled_sidecar_in(&dir, name).map(|p| p.display().to_string())
}

/// RAII test guard for overriding the bundled sidecar directory.
///
/// Use [`TestBundledSidecarDir::with_env_guard`] when the test already holds
/// `crate::test_support::env::env_serial()`, or [`bind_test_sidecar_dir`] when
/// it does not.
#[cfg(test)]
pub(crate) struct TestBundledSidecarDir {
    _env_serial: Option<crate::test_support::env::EnvGuard>,
}

#[cfg(test)]
impl TestBundledSidecarDir {
    pub(crate) fn with_env_guard(
        _guard: &crate::test_support::env::EnvGuard,
        dir: Option<PathBuf>,
    ) -> Self {
        *TEST_SIDECAR_DIR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = dir;
        Self { _env_serial: None }
    }
}

#[cfg(test)]
impl Drop for TestBundledSidecarDir {
    fn drop(&mut self) {
        *TEST_SIDECAR_DIR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

#[cfg(test)]
pub(crate) fn bind_test_sidecar_dir(dir: Option<PathBuf>) -> TestBundledSidecarDir {
    let guard = crate::test_support::env::env_serial();
    *TEST_SIDECAR_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = dir;
    TestBundledSidecarDir {
        _env_serial: Some(guard),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_sidecar(dir: &Path, name: &str, bytes: &[u8], executable: bool) -> PathBuf {
        let path = dir.join(sidecar_filename(name));
        std::fs::write(&path, bytes).expect("write sidecar");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if executable { 0o755 } else { 0o644 };
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
                .expect("chmod sidecar");
        }
        let _ = executable;
        path
    }

    #[test]
    fn rejects_zero_byte_placeholder_and_accepts_real_sidecar() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_sidecar(dir.path(), "devmap", b"", true);
        assert_eq!(find_bundled_sidecar_in(dir.path(), "devmap"), None);

        let real = write_sidecar(dir.path(), "dcstore", b"#!/bin/sh\necho ok\n", true);
        assert_eq!(find_bundled_sidecar_in(dir.path(), "dcstore"), Some(real));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_non_executable_sidecar_on_unix() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_sidecar(dir.path(), "manvi", b"#!/bin/sh\necho ok\n", false);
        assert_eq!(find_bundled_sidecar_in(dir.path(), "manvi"), None);
    }

    #[test]
    fn test_override_resolves_bundled_sidecar() {
        let dir = tempfile::tempdir().expect("tempdir");
        let expected = write_sidecar(dir.path(), "dcgrep", b"#!/bin/sh\necho ok\n", true);
        let _guard = bind_test_sidecar_dir(Some(dir.path().to_path_buf()));
        assert_eq!(
            resolve_bundled_sidecar("dcgrep").as_deref(),
            Some(expected.to_string_lossy().as_ref())
        );
    }
}
