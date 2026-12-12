//! Standalone private (`0o600` on Unix) atomic file writes.
//!
//! Writes bytes into a sibling temporary file created with `O_CREAT | O_EXCL`
//! (and `O_NOFOLLOW` + mode `0o600` on Unix), optionally fsyncs the file,
//! explicitly drops the handle before renaming over the target, optionally
//! fsyncs the parent directory on Unix, and removes the temporary file on any
//! failure.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_TEMP_ATTEMPTS: usize = 16;

/// Maximum UTF-8 byte length of the target-derived stem embedded in the
/// sibling temporary filename. Combined with the leading `.` and worst-case
/// `.{u32::MAX}.{u64::MAX}.tmp` suffix (37 bytes), the staging component stays
/// <= 101 bytes — well within the 255-byte POSIX `NAME_MAX` limit even when
/// the target basename itself is near 255 bytes.
const MAX_TEMP_STEM_BYTES: usize = 64;

static FALLBACK_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Options controlling [`write_private_atomic`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PrivateWriteOptions {
    /// Call `File::sync_all` before closing and renaming the temporary file.
    pub fsync: bool,
    /// Best-effort `File::sync_all` on the parent directory after rename (Unix only).
    pub sync_parent: bool,
    /// Create missing parent directories with `fs::create_dir_all` before staging.
    pub create_parent_dir: bool,
}

impl Default for PrivateWriteOptions {
    fn default() -> Self {
        Self::DURABLE
    }
}

impl PrivateWriteOptions {
    /// Durable private write: creates missing parent directories, fsyncs the
    /// staged file, and best-effort fsyncs the parent directory after rename.
    pub(crate) const DURABLE: Self = Self {
        fsync: true,
        sync_parent: true,
        create_parent_dir: true,
    };

    /// Ephemeral private write: creates missing parent directories and skips
    /// file and parent-directory fsyncs.
    pub(crate) const EPHEMERAL: Self = Self {
        fsync: false,
        sync_parent: false,
        create_parent_dir: true,
    };
}

/// Step-specific errors returned by [`write_private_atomic`].
#[derive(Debug)]
pub(crate) enum AtomicWriteError {
    /// The target path has no parent directory.
    MissingParent { path: PathBuf },
    /// Creating the parent directory failed.
    CreateDir { path: PathBuf, source: io::Error },
    /// Creating or opening the sibling temporary file failed.
    OpenTemp { path: PathBuf, source: io::Error },
    /// Writing bytes to or fsyncing the temporary file failed.
    WriteOrSync { path: PathBuf, source: io::Error },
    /// Atomically renaming the temporary file onto the target failed.
    Rename {
        from: PathBuf,
        to: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for AtomicWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingParent { path } => {
                write!(f, "{} has no parent directory", path.display())
            }
            Self::CreateDir { path, source } => {
                write!(f, "could not create {}: {source}", path.display())
            }
            Self::OpenTemp { path, source } => {
                write!(f, "could not create temp file {}: {source}", path.display())
            }
            Self::WriteOrSync { path, source } => {
                write!(f, "could not write temp file {}: {source}", path.display())
            }
            Self::Rename { from, to, source } => {
                write!(
                    f,
                    "could not rename {} -> {}: {source}",
                    from.display(),
                    to.display()
                )
            }
        }
    }
}

impl std::error::Error for AtomicWriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::MissingParent { .. } => None,
            Self::CreateDir { source, .. }
            | Self::OpenTemp { source, .. }
            | Self::WriteOrSync { source, .. }
            | Self::Rename { source, .. } => Some(source),
        }
    }
}

impl From<AtomicWriteError> for io::Error {
    fn from(err: AtomicWriteError) -> Self {
        match err {
            AtomicWriteError::MissingParent { path } => io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} has no parent directory", path.display()),
            ),
            AtomicWriteError::CreateDir { source, .. }
            | AtomicWriteError::OpenTemp { source, .. }
            | AtomicWriteError::WriteOrSync { source, .. }
            | AtomicWriteError::Rename { source, .. } => source,
        }
    }
}

/// Atomically writes `bytes` to `path` via a sibling `0o600` temporary file.
///
/// The temporary file is opened with `create_new(true)` (and `mode(0o600)` +
/// `O_NOFOLLOW` on Unix), written, optionally fsynced, explicitly closed before
/// `fs::rename`, and removed on any write, sync, or rename error.
pub(crate) fn write_private_atomic(
    path: &Path,
    bytes: &[u8],
    options: PrivateWriteOptions,
) -> Result<(), AtomicWriteError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| AtomicWriteError::MissingParent {
            path: path.to_path_buf(),
        })?;

    if options.create_parent_dir {
        fs::create_dir_all(parent).map_err(|source| AtomicWriteError::CreateDir {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let (tmp_path, file) = open_unique_temp_file(parent, path)?;
    finish_atomic_write(parent, &tmp_path, path, file, bytes, options)
}

fn next_temp_nonce() -> u64 {
    let mut buf = [0u8; 8];
    if getrandom::fill(&mut buf).is_ok() {
        u64::from_ne_bytes(buf)
    } else {
        FALLBACK_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    }
}

fn bounded_temp_stem(target: &Path) -> &str {
    let raw = target
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("state");
    if raw.len() <= MAX_TEMP_STEM_BYTES {
        return raw;
    }
    let mut end = MAX_TEMP_STEM_BYTES;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    if end == 0 {
        "state"
    } else {
        &raw[..end]
    }
}

fn temp_path_for(parent: &Path, target: &Path) -> PathBuf {
    let stem = bounded_temp_stem(target);
    let pid = std::process::id();
    let nonce = next_temp_nonce();
    // Base-10 `<pid>.<nonce>.tmp` suffix keeps temp names compatible with
    // stale-temp sweepers that parse `.tmp` filenames by PID and numeric suffix.
    parent.join(format!(".{stem}.{pid}.{nonce}.tmp"))
}

fn open_private_temp_file(tmp_path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(tmp_path)
}

fn open_unique_temp_file(
    parent: &Path,
    target: &Path,
) -> Result<(PathBuf, File), AtomicWriteError> {
    let mut last_attempt = None;
    for _ in 0..MAX_TEMP_ATTEMPTS {
        let tmp_path = temp_path_for(parent, target);
        match open_private_temp_file(&tmp_path) {
            Ok(file) => return Ok((tmp_path, file)),
            Err(source) if source.kind() == io::ErrorKind::AlreadyExists => {
                last_attempt = Some((tmp_path, source));
            }
            Err(source) => {
                return Err(AtomicWriteError::OpenTemp {
                    path: tmp_path,
                    source,
                });
            }
        }
    }
    let (path, source) = last_attempt.expect("MAX_TEMP_ATTEMPTS > 0");
    Err(AtomicWriteError::OpenTemp { path, source })
}

fn finish_atomic_write(
    parent: &Path,
    tmp_path: &Path,
    target: &Path,
    mut file: File,
    bytes: &[u8],
    options: PrivateWriteOptions,
) -> Result<(), AtomicWriteError> {
    let write_res = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        if options.fsync {
            file.sync_all()?;
        }
        Ok(())
    })();
    // Explicitly close the temp file handle before renaming (required on
    // Windows and avoids holding the descriptor open across rename on Unix).
    drop(file);

    if let Err(source) = write_res {
        let _ = fs::remove_file(tmp_path);
        return Err(AtomicWriteError::WriteOrSync {
            path: tmp_path.to_path_buf(),
            source,
        });
    }

    if let Err(source) = fs::rename(tmp_path, target) {
        let _ = fs::remove_file(tmp_path);
        return Err(AtomicWriteError::Rename {
            from: tmp_path.to_path_buf(),
            to: target.to_path_buf(),
            source,
        });
    }

    #[cfg(unix)]
    if options.sync_parent {
        if let Ok(dir_fd) = File::open(parent) {
            let _ = dir_fd.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = parent;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_with_fixed_temp(
        target: &Path,
        tmp_path: &Path,
        bytes: &[u8],
        options: PrivateWriteOptions,
    ) -> Result<(), AtomicWriteError> {
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| AtomicWriteError::MissingParent {
                path: target.to_path_buf(),
            })?;
        let file =
            open_private_temp_file(tmp_path).map_err(|source| AtomicWriteError::OpenTemp {
                path: tmp_path.to_path_buf(),
                source,
            })?;
        finish_atomic_write(parent, tmp_path, target, file, bytes, options)
    }

    #[test]
    fn writes_and_replaces_file_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nested").join("state.json");

        write_private_atomic(&target, b"first", PrivateWriteOptions::DURABLE).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"first");

        write_private_atomic(&target, b"second", PrivateWriteOptions::EPHEMERAL).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"second");

        // No stray `.tmp` files left behind in the parent directory.
        let entries: Vec<_> = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn sets_private_0600_mode_on_unix() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("secret.json");
        write_private_atomic(&target, b"secret", PrivateWriteOptions::DURABLE).unwrap();

        let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_at_temp_path_with_o_nofollow() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let decoy = dir.path().join("decoy.txt");
        fs::write(&decoy, b"untouched").unwrap();

        let tmp = dir.path().join(".target.tmp");
        symlink(&decoy, &tmp).unwrap();
        let target = dir.path().join("target.txt");

        let err = write_with_fixed_temp(&target, &tmp, b"payload", PrivateWriteOptions::DURABLE)
            .unwrap_err();
        assert!(matches!(err, AtomicWriteError::OpenTemp { .. }));
        assert_eq!(fs::read(&decoy).unwrap(), b"untouched");
        assert!(!target.exists());
    }

    #[test]
    fn missing_parent_error_and_io_conversion() {
        let err =
            write_private_atomic(Path::new(""), b"data", PrivateWriteOptions::DURABLE).unwrap_err();
        assert!(matches!(err, AtomicWriteError::MissingParent { .. }));
        let io_err: io::Error = err.into();
        assert_eq!(io_err.kind(), io::ErrorKind::InvalidInput);

        let err = write_private_atomic(
            Path::new("bare-file.txt"),
            b"data",
            PrivateWriteOptions::DURABLE,
        )
        .unwrap_err();
        assert!(matches!(err, AtomicWriteError::MissingParent { .. }));
    }

    #[test]
    fn create_dir_error_when_parent_is_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-dir");
        fs::write(&blocker, b"x").unwrap();
        let target = blocker.join("child.json");

        let err = write_private_atomic(&target, b"data", PrivateWriteOptions::DURABLE).unwrap_err();
        assert!(matches!(err, AtomicWriteError::CreateDir { .. }));
    }

    #[test]
    fn open_temp_error_when_parent_missing_and_create_parent_dir_false() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("missing-dir").join("child.json");
        let opts = PrivateWriteOptions {
            create_parent_dir: false,
            ..PrivateWriteOptions::DURABLE
        };

        let err = write_private_atomic(&target, b"data", opts).unwrap_err();
        assert!(matches!(err, AtomicWriteError::OpenTemp { .. }));
    }

    #[test]
    fn cleans_up_temp_file_when_rename_fails() {
        let dir = tempfile::tempdir().unwrap();
        // Make target a non-empty directory so `fs::rename(file, target)` fails.
        let target = dir.path().join("target-dir");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep"), b"x").unwrap();

        let err = write_private_atomic(&target, b"data", PrivateWriteOptions::DURABLE).unwrap_err();
        let tmp_path = match &err {
            AtomicWriteError::Rename { from, to, .. } => {
                assert_eq!(to, &target);
                from.clone()
            }
            other => panic!("expected Rename error, got {other:?}"),
        };
        assert!(
            !tmp_path.exists(),
            "temp file must be removed on rename error"
        );

        let io_err: io::Error = err.into();
        assert_ne!(io_err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn writes_long_ascii_and_multibyte_utf8_basenames_within_fs_limits() {
        let dir = tempfile::tempdir().unwrap();

        let long_ascii = "a".repeat(250);
        let ascii_target = dir.path().join(&long_ascii);
        let ascii_tmp = temp_path_for(dir.path(), &ascii_target);
        assert!(
            ascii_tmp.file_name().unwrap().len() <= 255,
            "temp basename must stay within 255-byte component limit"
        );
        write_private_atomic(&ascii_target, b"long-ascii", PrivateWriteOptions::DURABLE).unwrap();
        assert_eq!(fs::read(&ascii_target).unwrap(), b"long-ascii");

        // 1 ASCII byte + 62 4-byte emoji = 249 UTF-8 bytes; truncation at
        // MAX_TEMP_STEM_BYTES lands mid-character and must walk back safely.
        let long_utf8 = format!("a{}", "🦀".repeat(62));
        assert_eq!(long_utf8.len(), 249);
        let utf8_target = dir.path().join(&long_utf8);
        let utf8_tmp = temp_path_for(dir.path(), &utf8_target);
        assert!(
            utf8_tmp.file_name().unwrap().len() <= 255,
            "UTF-8 temp basename must stay within 255-byte component limit"
        );
        write_private_atomic(&utf8_target, b"long-utf8", PrivateWriteOptions::DURABLE).unwrap();
        assert_eq!(fs::read(&utf8_target).unwrap(), b"long-utf8");
    }
}
