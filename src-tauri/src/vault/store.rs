//! The vault's files on disk.
//!
//! ```text
//! <root>/master.gpk                          the vault key, sealed to a Secure Enclave key
//! <root>/repos/<repo_id hex>/<file_id hex>/v00000003.gpv   one file per version
//! ```
//!
//! `<root>` is `vault/` under GitPulse's app data directory, never inside a
//! repository. Directories are `0700` and files `0600`, created that way
//! rather than tightened after; every write is a temp file in the same
//! directory, synced, and renamed over, so a crash leaves the old version or
//! the new one and never half of either. Nothing here holds a key: callers pass
//! the vault key per call.
//!
//! A file keeps at most [`MAX_VERSIONS`] versions; storing another deletes the
//! oldest. Version numbers only grow, so a restore is a new version holding
//! old content and history is append-only.

use super::error::{Result, VaultError};
use super::format::{self, FileId, Payload, RepoId};
use super::{MAX_FILES_PER_REPOSITORY, MAX_VERSIONS};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// One kept version, as its header says (unauthenticated: for display).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionMeta {
    pub version: u32,
    pub created_at: u64,
    /// Bytes of the encoded payload, which is within a few bytes of the file.
    pub size: u32,
}

#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

pub const MASTER_FILE: &str = "master.gpk";
const AUDIT_LOG_FILE: &str = "audit.jsonl";
const MAX_AUDIT_LOG_BYTES: u64 = 512 * 1024;
const MAX_AUDIT_ENTRIES: usize = 500;
const REPOS: &str = "repos";
const VERSION_EXT: &str = ".gpv";

fn version_name(version: u32) -> String {
    format!("v{version:08}{VERSION_EXT}")
}

fn parse_version_name(name: &str) -> Option<u32> {
    let digits = name.strip_prefix('v')?.strip_suffix(VERSION_EXT)?;
    (digits.len() == 8 && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| digits.parse().ok())
        .flatten()
}

#[cfg(unix)]
fn private_dir_builder() -> fs::DirBuilder {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder
}

#[cfg(not(unix))]
fn private_dir_builder() -> fs::DirBuilder {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    builder
}

/// Creates `path` (and parents) as `0700` directories, refusing a symlink or
/// a non-directory at `path` itself.
pub(crate) fn ensure_private_dir(path: &Path) -> Result<()> {
    private_dir_builder()
        .create(path)
        .map_err(|e| VaultError::io(&e))?;
    let meta = fs::symlink_metadata(path).map_err(|e| VaultError::io(&e))?;
    if !meta.is_dir() {
        return Err(VaultError::Io("NotADirectory".into()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                .map_err(|e| VaultError::io(&e))?;
        }
    }
    Ok(())
}

/// Writes `bytes` to `path` atomically, `0600`, over whatever is there.
pub(crate) fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    write_private(path, bytes, true).map(|_| ())
}

/// Writes `bytes` to `path` atomically, `0600`, only if nothing is there:
/// `Ok(false)` when something already is (the temp file is linked into place,
/// and a link refuses to replace, so two writers cannot both win).
pub(crate) fn create_private_file(path: &Path, bytes: &[u8]) -> Result<bool> {
    write_private(path, bytes, false)
}

fn write_private(path: &Path, bytes: &[u8], replace: bool) -> Result<bool> {
    let dir = path.parent().ok_or(VaultError::Io("NoParent".into()))?;
    let tmp = dir.join(format!(".tmp-{}", format::hex(&format::random::<8>()?)));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = (|| {
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        if replace {
            fs::rename(&tmp, path).map(|()| true)
        } else {
            match fs::hard_link(&tmp, path) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
                Err(e) => Err(e),
            }
        }
    })();
    match written {
        Ok(placed) => {
            if !replace {
                // The data is under `path` now (or was never wanted).
                let _ = fs::remove_file(&tmp);
            }
            Ok(placed)
        }
        Err(error) => {
            let _ = fs::remove_file(&tmp);
            Err(VaultError::io(&error))
        }
    }
}

fn read_bounded(path: &Path, cap: usize) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            VaultError::NotFound
        } else {
            VaultError::io(&e)
        }
    })?;
    if !meta.is_file() || usize::try_from(meta.len()).map_or(true, |len| len > cap) {
        return Err(VaultError::Unreadable);
    }
    fs::read(path).map_err(|e| VaultError::io(&e))
}

/// The largest version file: header, the largest payload (kind, length, a
/// maximum name and a maximum file) and the tag.
const MAX_VERSION_FILE_BYTES: usize =
    format::FILE_HEADER_LEN + 3 + format::MAX_NAME_BYTES + super::MAX_FILE_BYTES + format::TAG_LEN;

impl Store {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn master_path(&self) -> PathBuf {
        self.root.join(MASTER_FILE)
    }

    /// The sealed vault key, or `None` before the vault was first unlocked.
    /// Bounded by the largest file the format allows.
    pub fn read_master(&self) -> Result<Option<Vec<u8>>> {
        match read_bounded(&self.master_path(), format::MAX_MASTER_FILE_LEN) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(VaultError::NotFound) => Ok(None),
            Err(other) => Err(other),
        }
    }

    /// Stores the sealed vault key only if there is none: `Ok(false)` when one
    /// already exists, which is left exactly as it was. A second key written
    /// over the first would orphan every file the first one protects.
    pub fn create_master(&self, bytes: &[u8]) -> Result<bool> {
        ensure_private_dir(&self.root)?;
        create_private_file(&self.master_path(), bytes)
    }

    /// Atomically replaces `master.gpk` during an explicit `rekey_master` operation
    /// after all kept version files have been re-sealed under the new master key.
    pub fn replace_master(&self, bytes: &[u8]) -> Result<()> {
        ensure_private_dir(&self.root)?;
        write_private_file(&self.master_path(), bytes)
    }

    /// Lists every repository slot id present in the store.
    pub fn repos(&self) -> Result<Vec<RepoId>> {
        let dir = self.root.join(REPOS);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(VaultError::io(&e)),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| VaultError::io(&e))?;
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if let (true, Some(name)) = (is_dir, entry.file_name().to_str()) {
                if let Some(id) = format::parse_id(name) {
                    ids.push(id);
                }
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    /// Overwrites an existing version file atomically (used during `rekey_master`
    /// or sync conflict-free restore).
    pub fn write_sealed_version(
        &self,
        repo: &RepoId,
        file: &FileId,
        version: u32,
        sealed: &[u8],
    ) -> Result<()> {
        let dir = self.file_dir(repo, file);
        ensure_private_dir(&dir)?;
        write_private_file(&dir.join(version_name(version)), sealed)
    }

    /// Appends a redacted vault audit entry (never any secret value) to `audit.jsonl`.
    pub fn append_audit_event(&self, entry: &super::wire::VaultAuditEntry) -> Result<()> {
        ensure_private_dir(&self.root)?;
        let path = self.root.join(AUDIT_LOG_FILE);
        let mut existing = self.read_audit_events(MAX_AUDIT_ENTRIES)?;
        existing.push(entry.clone());
        if existing.len() > MAX_AUDIT_ENTRIES {
            let drop_count = existing.len() - MAX_AUDIT_ENTRIES;
            existing.drain(0..drop_count);
        }
        let mut buf = Vec::new();
        for item in &existing {
            let line = serde_json::to_vec(item).map_err(|_| VaultError::Unreadable)?;
            buf.extend_from_slice(&line);
            buf.push(b'\n');
        }
        write_private_file(&path, &buf)
    }

    /// Reads the newest redacted vault audit entries (newest first, up to `limit`).
    pub fn read_audit_events(&self, limit: usize) -> Result<Vec<super::wire::VaultAuditEntry>> {
        let path = self.root.join(AUDIT_LOG_FILE);
        let bytes = match read_bounded(&path, MAX_AUDIT_LOG_BYTES as usize) {
            Ok(b) => b,
            Err(VaultError::NotFound) => return Ok(Vec::new()),
            Err(other) => return Err(other),
        };
        let text = std::str::from_utf8(&bytes).map_err(|_| VaultError::Unreadable)?;
        let mut out = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(entry) = serde_json::from_str::<super::wire::VaultAuditEntry>(trimmed) {
                out.push(entry);
            }
        }
        if out.len() > limit {
            out.drain(0..(out.len() - limit));
        }
        Ok(out)
    }

    fn repo_dir(&self, repo: &RepoId) -> PathBuf {
        self.root.join(REPOS).join(format::hex(repo))
    }

    fn file_dir(&self, repo: &RepoId, file: &FileId) -> PathBuf {
        self.repo_dir(repo).join(format::hex(file))
    }

    /// Whether any repository has any slot at all. A cheap "nothing was ever
    /// added" for the launch path, so an ordinary launch costs no git and no
    /// prompt. An unreadable directory counts as "yes": it is never taken as
    /// empty.
    pub fn has_any_files(&self) -> bool {
        match fs::read_dir(self.root.join(REPOS)) {
            Ok(mut entries) => entries.next().is_some(),
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        }
    }

    /// The ids of the files in `repo`'s slot, sorted. No key needed: this is
    /// directory names.
    pub fn files(&self, repo: &RepoId) -> Result<Vec<FileId>> {
        let dir = self.repo_dir(repo);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(VaultError::io(&e)),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| VaultError::io(&e))?;
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if let (true, Some(name)) = (is_dir, entry.file_name().to_str()) {
                if let Some(id) = format::parse_id(name) {
                    ids.push(id);
                }
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    /// The versions kept for `file`, newest first. A file that is not a vault
    /// file is skipped rather than failing the listing; opening it still
    /// refuses.
    pub fn versions(&self, repo: &RepoId, file: &FileId) -> Result<Vec<VersionMeta>> {
        let dir = self.file_dir(repo, file);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(VaultError::NotFound),
            Err(e) => return Err(VaultError::io(&e)),
        };
        let mut found = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| VaultError::io(&e))?;
            let Some(number) = entry.file_name().to_str().and_then(parse_version_name) else {
                continue;
            };
            let Ok(bytes) = read_bounded(&entry.path(), MAX_VERSION_FILE_BYTES) else {
                continue;
            };
            if let Ok(header) = format::peek_header(&bytes) {
                found.push(VersionMeta {
                    version: number,
                    created_at: header.created_at,
                    size: header.payload_len,
                });
            }
        }
        found.sort_by_key(|v| std::cmp::Reverse(v.version));
        Ok(found)
    }

    fn write_version(
        &self,
        master: &[u8; 32],
        repo: &RepoId,
        file: &FileId,
        payload: &Payload,
        now: u64,
    ) -> Result<u32> {
        let dir = self.file_dir(repo, file);
        ensure_private_dir(&dir)?;
        let newest = self.versions(repo, file)?.first().map_or(0, |v| v.version);
        let version = newest.checked_add(1).ok_or(VaultError::TooLarge)?;
        let sealed = format::seal_file(master, repo, file, version, now, payload)?;
        write_private_file(&dir.join(version_name(version)), &sealed)?;
        self.prune(repo, file);
        Ok(version)
    }

    /// Deletes versions beyond [`MAX_VERSIONS`], oldest first. A delete that
    /// fails leaves an extra version, which the next write prunes again.
    fn prune(&self, repo: &RepoId, file: &FileId) {
        let Ok(versions) = self.versions(repo, file) else {
            return;
        };
        for old in versions.iter().skip(MAX_VERSIONS) {
            let _ = fs::remove_file(self.file_dir(repo, file).join(version_name(old.version)));
        }
    }

    /// Stores `payload` as a new file in `repo`'s slot.
    pub fn create(
        &self,
        master: &[u8; 32],
        repo: &RepoId,
        payload: &Payload,
        now: u64,
    ) -> Result<(FileId, u32)> {
        if self.files(repo)?.len() >= MAX_FILES_PER_REPOSITORY {
            return Err(VaultError::TooManyFiles);
        }
        let file: FileId = format::random()?;
        let version = self.write_version(master, repo, &file, payload, now)?;
        Ok((file, version))
    }

    /// Stores `payload` as the next version of an existing file.
    pub fn append(
        &self,
        master: &[u8; 32],
        repo: &RepoId,
        file: &FileId,
        payload: &Payload,
        now: u64,
    ) -> Result<u32> {
        if !self.file_dir(repo, file).is_dir() {
            return Err(VaultError::NotFound);
        }
        self.write_version(master, repo, file, payload, now)
    }

    /// Opens one version.
    pub fn read(
        &self,
        master: &[u8; 32],
        repo: &RepoId,
        file: &FileId,
        version: u32,
    ) -> Result<Payload> {
        let bytes = read_bounded(
            &self.file_dir(repo, file).join(version_name(version)),
            MAX_VERSION_FILE_BYTES,
        )?;
        format::open_file(master, repo, file, version, &bytes).map(|(_, payload)| payload)
    }

    /// Opens the newest version, returning its number.
    pub fn read_current(
        &self,
        master: &[u8; 32],
        repo: &RepoId,
        file: &FileId,
    ) -> Result<(u32, Payload)> {
        let newest = self
            .versions(repo, file)?
            .first()
            .map(|v| v.version)
            .ok_or(VaultError::NotFound)?;
        self.read(master, repo, file, newest).map(|p| (newest, p))
    }

    /// Deletes a file and every version of it.
    pub fn remove(&self, repo: &RepoId, file: &FileId) -> Result<()> {
        let dir = self.file_dir(repo, file);
        if !dir.is_dir() {
            return Err(VaultError::NotFound);
        }
        fs::remove_dir_all(&dir).map_err(|e| VaultError::io(&e))
    }
}
