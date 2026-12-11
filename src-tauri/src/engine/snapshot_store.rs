//! Client-side AEAD-encrypted local snapshot store for Waylode internal snapshots.
//!
//! Stores op snapshots, turn checkpoints, handoff work snapshots, and land
//! proposals outside `.git/objects` and `.git/refs`, inside Waylode's
//! application data directory, encrypted with ChaCha20-Poly1305 using a
//! local-only 256-bit workspace key held in the OS keychain.
//!
//! Security properties:
//! - Zero writes to `.git/objects` or `.git/refs`.
//! - Decrypted payloads stay in bounded [`Zeroizing`] memory buffers and are
//!   never written to unencrypted temporary files on disk.
//! - Deleting or expiring a snapshot unlinks its ciphertext file immediately
//!   without waiting for `git gc` or `git prune`.
//! - Per-namespace advisory file locks plus atomic temp-write + rename
//!   preserve the create-exclusive and CAS update/delete concurrency
//!   guarantees previously provided by `git update-ref`.

use crate::engine::git_cli::{
    git_captured, git_captured_with_stdin, resolve_git_common_dir, validate_repo_git_safe,
};
use crate::ipc_error::CommandError;
use crate::leak_scan::Tally;
use crate::secitem::GenericPasswords;
use chacha20poly1305::{AeadInOut, ChaCha20Poly1305, Key, KeyInit, Nonce};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use zeroize::Zeroizing;

/// Magic header for Waylode encrypted snapshot store files.
const FILE_MAGIC: &[u8; 4] = b"WLSS";
const FILE_VERSION: u8 = 1;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
const HEADER_LEN: usize = 4 + 1 + NONCE_LEN;

/// Hard memory bound for reading a single encrypted snapshot record (64 MiB).
pub const MAX_RECORD_BYTES: usize = 64 * 1024 * 1024;

/// Keychain service identifier for local workspace snapshot encryption keys.
pub const KEYCHAIN_SERVICE: &str = "com.waylode.snapshot-store";

/// Legacy Git ref prefixes migrated to the encrypted local snapshot store.
/// Non-snapshot refs (e.g. `refs/gitpulse/green/*`, `refs/gitpulse/pr-heads/*`,
/// `refs/heads/*`, `refs/tags/*`) are intentionally excluded.
pub const LEGACY_SNAPSHOT_REF_PREFIXES: [&str; 4] = [
    "refs/gitpulse/ops/",
    "refs/gitpulse/turns/",
    "refs/gitpulse/proposals/",
    "refs/waylode/handoffs/",
];

const MIGRATION_MARKER_FILE: &str = ".legacy_refs_migrated";
const MIGRATION_PRUNE_PENDING_FILE: &str = ".legacy_prune_pending";

/// Decrypted snapshot record `(40-char hex digest, zeroizing plaintext bytes)`.
pub type DecryptedRecord = (String, Zeroizing<Vec<u8>>);

/// Outcome of an atomic CAS delete on an encrypted snapshot record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CasDeleteResult {
    Deleted,
    AlreadyGone,
    Moved,
}

/// Errors returned by [`SnapshotStore`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    AlreadyExists(String),
    CasMismatch(String),
    InvalidKey(String),
    Crypto(String),
    Io(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyExists(msg)
            | Self::CasMismatch(msg)
            | Self::InvalidKey(msg)
            | Self::Crypto(msg)
            | Self::Io(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<StoreError> for CommandError {
    fn from(err: StoreError) -> Self {
        CommandError::plain(err.to_string())
    }
}

impl From<StoreError> for String {
    fn from(err: StoreError) -> Self {
        err.to_string()
    }
}

/// Summary of a `leak_scan` pass over snapshot contents (never includes raw secrets).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotScanSummary {
    pub hits_total: u64,
    pub rules: Vec<String>,
    pub paths: Vec<String>,
}

impl SnapshotScanSummary {
    pub fn is_clean(&self) -> bool {
        self.hits_total == 0
    }

    pub fn from_tally(tally: &Tally) -> Self {
        let mut rules_set = BTreeSet::new();
        let mut paths_set = BTreeSet::new();
        for hit in &tally.hits {
            rules_set.insert(hit.rule.to_string());
            paths_set.insert(hit.path.clone());
        }
        Self {
            hits_total: tally.hits_total,
            rules: rules_set.into_iter().collect(),
            paths: paths_set.into_iter().collect(),
        }
    }
}

/// Scans named in-memory file blobs with [`crate::leak_scan::Tally`] (`dc_redact::find_secret`).
pub fn scan_named_blobs<'a>(
    entries: impl IntoIterator<Item = (&'a str, &'a [u8])>,
) -> SnapshotScanSummary {
    let mut tally = Tally::default();
    for (path, bytes) in entries {
        tally.inputs_scanned += 1;
        tally.scan_blob(path, bytes);
    }
    SnapshotScanSummary::from_tally(&tally)
}

/// Formats a refusal error when `leak_scan` blocks restore/materialization of a snapshot
/// containing detected credentials. Never includes secret values.
pub fn format_secret_block_error(action: &str, summary: &SnapshotScanSummary) -> String {
    let rules = if summary.rules.is_empty() {
        "credential pattern".to_string()
    } else {
        summary.rules.join(", ")
    };
    let paths = if summary.paths.is_empty() {
        "snapshot payload".to_string()
    } else {
        summary.paths.join(", ")
    };
    format!(
        "Blocked {action}: leak_scan detected {} potential credential hit(s) ({rules}) in {paths}. Pass explicit confirm_secrets=true to allow restoring these files.",
        summary.hits_total
    )
}

/// Resolves the base directory for encrypted local snapshots inside Waylode's app data directory.
pub fn default_snapshot_store_root() -> Result<PathBuf, StoreError> {
    if let Some(override_dir) = crate::env_compat::absolute_base(crate::env_compat::var_os_compat(
        "WAYLODE_SNAPSHOT_STORE_DIR",
        "GITPULSE_SNAPSHOT_STORE_DIR",
    )) {
        return Ok(override_dir);
    }

    #[cfg(target_os = "macos")]
    let base = crate::env_compat::absolute_base(std::env::var_os("HOME")).map(|home| {
        home.join("Library")
            .join("Application Support")
            .join("Waylode")
            .join("snapshots")
    });

    #[cfg(target_os = "windows")]
    let base = crate::env_compat::absolute_base(std::env::var_os("LOCALAPPDATA"))
        .map(|dir| dir.join("Waylode").join("snapshots"));

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let base = crate::env_compat::xdg_base(
        std::env::var_os("XDG_DATA_HOME"),
        std::env::var_os("HOME"),
        ".local/share",
    )
    .map(|dir| dir.join("waylode").join("snapshots"));

    base.ok_or_else(|| {
        StoreError::Io(
            "cannot resolve Waylode app data directory for encrypted snapshot store (HOME/XDG_DATA_HOME/LOCALAPPDATA unset)".into(),
        )
    })
}

/// Computes a stable 32-hex-char identifier for a repository from its canonical `.git` common dir.
pub fn repo_store_id(repo: &Path) -> Result<String, StoreError> {
    let common = resolve_git_common_dir(repo).map_err(|e| StoreError::Io(e.into_message()))?;
    let canon = fs::canonicalize(&common).unwrap_or(common);
    let digest = Sha256::digest(canon.to_string_lossy().as_bytes());
    let hex = hex_encode(&digest);
    Ok(hex[..32].to_string())
}

/// Computes a 40-char lowercase hex content digest (compatible with Git OID validation).
pub fn content_digest_40(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_encode(&digest)[..40].to_string()
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Private per-user file-backed [`GenericPasswords`] fallback for platforms
/// without macOS `Security.framework` (headless Linux, Windows). Keys are
/// stored strictly locally under `0o600` permissions and never leave the device.
#[cfg(not(target_os = "macos"))]
struct LocalKeyring {
    dir: PathBuf,
}

#[cfg(not(target_os = "macos"))]
impl LocalKeyring {
    fn open(store_root: &Path) -> Self {
        Self {
            dir: store_root.join(".keys"),
        }
    }

    fn key_file(&self, service: &str, account: &str) -> PathBuf {
        let mut h = Sha256::new();
        h.update(service.as_bytes());
        h.update(b":");
        h.update(account.as_bytes());
        let name = hex_encode(&h.finalize());
        self.dir.join(format!("{}.key", &name[..32]))
    }
}

#[cfg(not(target_os = "macos"))]
impl GenericPasswords for LocalKeyring {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
        let path = self.key_file(service, account);
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("failed to read local workspace key: {e}")),
        }
    }

    fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
        Ok(self.key_file(service, account).is_file())
    }

    fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
        create_private_dir(&self.dir).map_err(|e| e.to_string())?;
        let path = self.key_file(service, account);
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&path)
            .map_err(|e| format!("failed to create local workspace key: {e}"))?;
        file.write_all(secret)
            .map_err(|e| format!("failed to write local workspace key: {e}"))?;
        let _ = file.sync_all();
        Ok(())
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), String> {
        let path = self.key_file(service, account);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("failed to delete local workspace key: {e}")),
        }
    }
}

fn default_keyring(store_root: &Path) -> Arc<dyn GenericPasswords> {
    #[cfg(target_os = "macos")]
    {
        let _ = store_root;
        Arc::new(crate::secitem::SecItems)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Arc::new(LocalKeyring::open(store_root))
    }
}

/// Process-local mutex serializing key creation per `(store_root, repo_id)` so
/// concurrent threads opening the same repository never race on initial keygen.
fn keygen_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn create_private_dir(path: &Path) -> Result<(), StoreError> {
    fs::create_dir_all(path)
        .map_err(|e| StoreError::Io(format!("failed to create {}: {e}", path.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn validate_segment(label: &str, seg: &str) -> Result<(), StoreError> {
    if seg.is_empty()
        || seg.len() > 160
        || seg == "."
        || seg == ".."
        || seg.contains('/')
        || seg.contains('\\')
        || seg.contains('\0')
        || seg.starts_with('.')
    {
        return Err(StoreError::InvalidKey(format!(
            "invalid snapshot {label}: {seg:?}"
        )));
    }
    Ok(())
}

fn validate_namespace(namespace: &str) -> Result<Vec<&str>, StoreError> {
    if namespace.is_empty() {
        return Err(StoreError::InvalidKey(
            "snapshot namespace must not be empty".into(),
        ));
    }
    let parts: Vec<&str> = namespace.split('/').collect();
    for part in &parts {
        validate_segment("namespace segment", part)?;
    }
    Ok(parts)
}

/// Validates that `rel_path` inside `repo_root` cannot escape the repository
/// via lexical traversal OR via any symlink along its ancestor directories or
/// destination path. When `allow_replace_symlink` is `false`, an existing
/// symlink at the final destination is also rejected so `fs::write` can never
/// follow it outside the repository.
pub fn validate_restore_destination(
    repo_root: &Path,
    rel_path: &str,
    allow_replace_symlink: bool,
) -> Result<PathBuf, String> {
    let dest = crate::engine::git_cli::sandbox_join(repo_root, rel_path)?;
    let rel = dest
        .strip_prefix(repo_root)
        .map_err(|_| format!("restore path {rel_path:?} escapes repository root"))?;
    let mut cur = repo_root.to_path_buf();
    let components: Vec<_> = rel.components().collect();
    for (idx, comp) in components.iter().enumerate() {
        cur.push(comp);
        let is_last = idx + 1 == components.len();
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() && (!is_last || !allow_replace_symlink) {
                    return Err(format!(
                        "refusing to restore {rel_path:?} through symlink at {}",
                        cur.display()
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Remaining components do not exist yet and will be created as real dirs/files.
                break;
            }
            Err(e) => {
                return Err(format!("failed to inspect restore path {rel_path:?}: {e}"));
            }
        }
    }
    Ok(dest)
}

#[cfg(unix)]
fn atomic_replace_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::rename(src, dst)
}

#[cfg(windows)]
fn atomic_replace_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(source: *const u16, target: *const u16, flags: u32) -> i32;
    }
    fn to_wide(p: &Path) -> std::io::Result<Vec<u16>> {
        let mut wide: Vec<u16> = p.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "path contains NUL byte",
            ));
        }
        wide.push(0);
        Ok(wide)
    }
    let src_w = to_wide(src)?;
    let dst_w = to_wide(dst)?;
    // MOVEFILE_REPLACE_EXISTING (0x1) | MOVEFILE_WRITE_THROUGH (0x8) = 9
    if unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), 9) } == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(any(unix, windows)))]
fn atomic_replace_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::rename(src, dst)
}

/// Advisory file lock guarding atomic operations within one namespace directory.
struct NamespaceLock(File);

impl NamespaceLock {
    fn acquire(dir: &Path) -> Result<Self, StoreError> {
        create_private_dir(dir)?;
        let lock_path = dir.join(".lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| {
                StoreError::Io(format!(
                    "failed to open namespace lock {}: {e}",
                    lock_path.display()
                ))
            })?;
        file.lock().map_err(|e| {
            StoreError::Io(format!(
                "failed to lock namespace {}: {e}",
                lock_path.display()
            ))
        })?;
        Ok(Self(file))
    }
}

impl Drop for NamespaceLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Client-side AEAD-encrypted local snapshot store for a single Git repository.
pub struct SnapshotStore {
    repo_id: String,
    repo_dir: PathBuf,
    key: Zeroizing<[u8; KEY_LEN]>,
}

impl SnapshotStore {
    /// Opens (or initializes) the encrypted snapshot store for `repo` using
    /// Waylode's app data directory and the OS keychain.
    pub fn open(repo: &Path) -> Result<Self, StoreError> {
        let root = default_snapshot_store_root()?;
        let keyring = default_keyring(&root);
        Self::open_with_backend(repo, root, keyring)
    }

    /// Opens the encrypted snapshot store with an explicit root directory and
    /// [`GenericPasswords`] keyring implementation (used in tests to verify
    /// key isolation and wrong-key decryption failure).
    pub(crate) fn open_with_backend(
        repo: &Path,
        store_root: PathBuf,
        keyring: Arc<dyn GenericPasswords>,
    ) -> Result<Self, StoreError> {
        let repo_id = repo_store_id(repo)?;
        let repo_dir = store_root.join(&repo_id);
        create_private_dir(&repo_dir)?;
        let key = load_or_create_workspace_key(&*keyring, &repo_id)?;
        Ok(Self {
            repo_id,
            repo_dir,
            key,
        })
    }

    /// Opens the store with an explicit raw 32-byte key (used in tests).
    #[cfg(test)]
    pub(crate) fn open_with_raw_key(
        repo: &Path,
        store_root: PathBuf,
        raw_key: [u8; KEY_LEN],
    ) -> Result<Self, StoreError> {
        let repo_id = repo_store_id(repo)?;
        let repo_dir = store_root.join(&repo_id);
        create_private_dir(&repo_dir)?;
        Ok(Self {
            repo_id,
            repo_dir,
            key: Zeroizing::new(raw_key),
        })
    }

    pub fn repo_id(&self) -> &str {
        &self.repo_id
    }

    pub fn repo_dir(&self) -> &Path {
        &self.repo_dir
    }

    fn namespace_dir(&self, namespace: &str) -> Result<PathBuf, StoreError> {
        let parts = validate_namespace(namespace)?;
        let mut dir = self.repo_dir.clone();
        for part in parts {
            dir.push(part);
        }
        Ok(dir)
    }

    /// Returns the on-disk ciphertext path for `(namespace, id)`.
    pub fn record_path(&self, namespace: &str, id: &str) -> Result<PathBuf, StoreError> {
        validate_segment("id", id)?;
        Ok(self.namespace_dir(namespace)?.join(format!("{id}.enc")))
    }

    fn aad_for(&self, namespace: &str, id: &str) -> Vec<u8> {
        format!("wlss:v1:{}:{namespace}:{id}", self.repo_id).into_bytes()
    }

    fn encrypt(&self, namespace: &str, id: &str, plaintext: &[u8]) -> Result<Vec<u8>, StoreError> {
        if plaintext.len() > MAX_RECORD_BYTES {
            return Err(StoreError::Io(format!(
                "snapshot payload exceeds maximum size of {MAX_RECORD_BYTES} bytes"
            )));
        }
        let mut nonce_bytes = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce_bytes)
            .map_err(|e| StoreError::Crypto(format!("failed to generate random nonce: {e}")))?;

        let aad = self.aad_for(namespace, id);
        let cipher = ChaCha20Poly1305::new(&Key::from(*self.key));
        let mut buf = Zeroizing::new(Vec::with_capacity(plaintext.len() + 16));
        buf.extend_from_slice(plaintext);
        cipher
            .encrypt_in_place(&Nonce::from(nonce_bytes), &aad, &mut *buf)
            .map_err(|_| StoreError::Crypto("AEAD encryption failed".into()))?;

        let mut out = Vec::with_capacity(HEADER_LEN + buf.len());
        out.extend_from_slice(FILE_MAGIC);
        out.push(FILE_VERSION);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&buf);
        Ok(out)
    }

    fn decrypt(
        &self,
        namespace: &str,
        id: &str,
        sealed: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, StoreError> {
        if sealed.len() < HEADER_LEN + 16 {
            return Err(StoreError::Crypto(
                "encrypted snapshot record is truncated".into(),
            ));
        }
        if &sealed[..4] != FILE_MAGIC || sealed[4] != FILE_VERSION {
            return Err(StoreError::Crypto(
                "encrypted snapshot record has unrecognized header".into(),
            ));
        }
        let mut nonce_bytes = [0u8; NONCE_LEN];
        nonce_bytes.copy_from_slice(&sealed[5..HEADER_LEN]);
        let aad = self.aad_for(namespace, id);
        let cipher = ChaCha20Poly1305::new(&Key::from(*self.key));
        let mut buf = Zeroizing::new(sealed[HEADER_LEN..].to_vec());
        cipher
            .decrypt_in_place(&Nonce::from(nonce_bytes), &aad, &mut *buf)
            .map_err(|_| {
                StoreError::Crypto(
                    "AEAD decryption failed (wrong workspace key or corrupted snapshot)".into(),
                )
            })?;
        Ok(buf)
    }

    fn write_ciphertext_temp(&self, dir: &Path, sealed: &[u8]) -> Result<PathBuf, StoreError> {
        let mut rand_suffix = [0u8; 8];
        getrandom::fill(&mut rand_suffix)
            .map_err(|e| StoreError::Io(format!("random temp suffix failed: {e}")))?;
        let tmp_name = format!(".tmp.{}.{}", std::process::id(), hex_encode(&rand_suffix));
        let tmp_path = dir.join(tmp_name);
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp_path)
            .map_err(|e| StoreError::Io(format!("failed to create temp ciphertext file: {e}")))?;
        if let Err(e) = file.write_all(sealed).and_then(|()| file.sync_all()) {
            let _ = fs::remove_file(&tmp_path);
            return Err(StoreError::Io(format!(
                "failed to write encrypted snapshot: {e}"
            )));
        }
        Ok(tmp_path)
    }

    fn read_unlocked(
        &self,
        namespace: &str,
        id: &str,
        path: &Path,
    ) -> Result<Option<DecryptedRecord>, StoreError> {
        let meta = match fs::metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(StoreError::Io(format!(
                    "failed to stat encrypted snapshot: {e}"
                )))
            }
        };
        if meta.len() as usize > MAX_RECORD_BYTES + HEADER_LEN + 16 {
            return Err(StoreError::Io(format!(
                "encrypted snapshot exceeds maximum size ({MAX_RECORD_BYTES} bytes)"
            )));
        }
        let sealed = match fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(StoreError::Io(format!(
                    "failed to read encrypted snapshot: {e}"
                )))
            }
        };
        let plaintext = self.decrypt(namespace, id, &sealed)?;
        let digest = content_digest_40(&plaintext);
        Ok(Some((digest, plaintext)))
    }

    /// Atomically creates a new encrypted record only if `id` does not already exist.
    /// Returns the 40-char hex content digest of `plaintext`.
    pub fn create_exclusive(
        &self,
        namespace: &str,
        id: &str,
        plaintext: &[u8],
    ) -> Result<String, StoreError> {
        validate_segment("id", id)?;
        let dir = self.namespace_dir(namespace)?;
        let sealed = self.encrypt(namespace, id, plaintext)?;
        let digest = content_digest_40(plaintext);

        let _lock = NamespaceLock::acquire(&dir)?;
        let final_path = dir.join(format!("{id}.enc"));
        if final_path.exists() {
            return Err(StoreError::AlreadyExists(format!(
                "snapshot {namespace}/{id} already exists"
            )));
        }
        let tmp_path = self.write_ciphertext_temp(&dir, &sealed)?;
        if let Err(e) = atomic_replace_file(&tmp_path, &final_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(StoreError::Io(format!(
                "failed to commit encrypted snapshot {namespace}/{id}: {e}"
            )));
        }
        Ok(digest)
    }

    /// Atomically writes an encrypted record iff the existing record's digest matches
    /// `expected_old_digest` (`None` or all-zero digest means the record must not exist).
    pub fn put_cas(
        &self,
        namespace: &str,
        id: &str,
        expected_old_digest: Option<&str>,
        plaintext: &[u8],
    ) -> Result<String, StoreError> {
        validate_segment("id", id)?;
        let dir = self.namespace_dir(namespace)?;
        let sealed = self.encrypt(namespace, id, plaintext)?;
        let new_digest = content_digest_40(plaintext);

        let _lock = NamespaceLock::acquire(&dir)?;
        let final_path = dir.join(format!("{id}.enc"));
        let current_digest = self
            .read_unlocked(namespace, id, &final_path)?
            .map(|(d, _)| d);

        let expect_absent = expected_old_digest
            .map(|s| s.is_empty() || s.bytes().all(|b| b == b'0'))
            .unwrap_or(true);
        let matched = if expect_absent {
            current_digest.is_none()
        } else {
            current_digest.as_deref() == expected_old_digest
        };
        if !matched {
            return Err(StoreError::CasMismatch(format!(
                "CAS update failed for {namespace}/{id}: expected {:?}, observed {:?}",
                expected_old_digest, current_digest
            )));
        }

        let tmp_path = self.write_ciphertext_temp(&dir, &sealed)?;
        if let Err(e) = atomic_replace_file(&tmp_path, &final_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(StoreError::Io(format!(
                "failed to commit encrypted snapshot {namespace}/{id}: {e}"
            )));
        }
        Ok(new_digest)
    }

    /// Atomically writes an encrypted record iff `predicate(existing_plaintext)` returns `true`.
    /// Returns `Ok(true)` if written, `Ok(false)` if the predicate did not match.
    pub fn put_cas_if(
        &self,
        namespace: &str,
        id: &str,
        plaintext: &[u8],
        predicate: impl FnOnce(Option<&[u8]>) -> bool,
    ) -> Result<bool, StoreError> {
        validate_segment("id", id)?;
        let dir = self.namespace_dir(namespace)?;
        let sealed = self.encrypt(namespace, id, plaintext)?;

        let _lock = NamespaceLock::acquire(&dir)?;
        let final_path = dir.join(format!("{id}.enc"));
        let existing = self
            .read_unlocked(namespace, id, &final_path)?
            .map(|(_, bytes)| bytes);
        if !predicate(existing.as_deref().map(Vec::as_slice)) {
            return Ok(false);
        }

        let tmp_path = self.write_ciphertext_temp(&dir, &sealed)?;
        if let Err(e) = atomic_replace_file(&tmp_path, &final_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(StoreError::Io(format!(
                "failed to commit encrypted snapshot {namespace}/{id}: {e}"
            )));
        }
        Ok(true)
    }

    /// Reads and decrypts `(namespace, id)` into a bounded [`Zeroizing`] buffer.
    pub fn read(&self, namespace: &str, id: &str) -> Result<Option<DecryptedRecord>, StoreError> {
        validate_segment("id", id)?;
        let path = self.record_path(namespace, id)?;
        self.read_unlocked(namespace, id, &path)
    }

    /// Returns true if the encrypted record file currently exists on disk.
    pub fn exists(&self, namespace: &str, id: &str) -> Result<bool, StoreError> {
        Ok(self.record_path(namespace, id)?.is_file())
    }

    /// Lists all record IDs in `namespace` (sorted ascending).
    pub fn list(&self, namespace: &str) -> Result<Vec<String>, StoreError> {
        let dir = self.namespace_dir(namespace)?;
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(StoreError::Io(format!(
                    "failed to list snapshot namespace {namespace}: {e}"
                )))
            }
        };
        let mut ids = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if name_str.starts_with('.') {
                continue;
            }
            if let Some(id) = name_str.strip_suffix(".enc") {
                if validate_segment("id", id).is_ok() {
                    ids.push(id.to_string());
                }
            }
        }
        ids.sort();
        Ok(ids)
    }

    /// Lists all immediate child sub-namespaces under `parent_namespace` (sorted ascending).
    pub fn list_subnamespaces(&self, parent_namespace: &str) -> Result<Vec<String>, StoreError> {
        let dir = self.namespace_dir(parent_namespace)?;
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(StoreError::Io(format!(
                    "failed to list subnamespaces under {parent_namespace}: {e}"
                )))
            }
        };
        let mut names = Vec::new();
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if validate_segment("subnamespace", name_str).is_ok() {
                names.push(name_str.to_string());
            }
        }
        names.sort();
        Ok(names)
    }

    /// Immediately unlinks the ciphertext file for `(namespace, id)`.
    /// Returns `Ok(true)` if a file was removed, `Ok(false)` if already absent.
    pub fn delete(&self, namespace: &str, id: &str) -> Result<bool, StoreError> {
        validate_segment("id", id)?;
        let dir = self.namespace_dir(namespace)?;
        if !dir.is_dir() {
            return Ok(false);
        }
        let _lock = NamespaceLock::acquire(&dir)?;
        let path = dir.join(format!("{id}.enc"));
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(StoreError::Io(format!(
                "failed to delete encrypted snapshot {namespace}/{id}: {e}"
            ))),
        }
    }

    /// CAS-safe immediate file unlink: deletes `(namespace, id)` only if its
    /// current content digest matches `expected_digest`.
    pub fn delete_cas(
        &self,
        namespace: &str,
        id: &str,
        expected_digest: &str,
    ) -> Result<CasDeleteResult, StoreError> {
        validate_segment("id", id)?;
        let dir = self.namespace_dir(namespace)?;
        if !dir.is_dir() {
            return Ok(CasDeleteResult::AlreadyGone);
        }
        let _lock = NamespaceLock::acquire(&dir)?;
        let path = dir.join(format!("{id}.enc"));
        let Some((current_digest, _)) = self.read_unlocked(namespace, id, &path)? else {
            return Ok(CasDeleteResult::AlreadyGone);
        };
        if current_digest != expected_digest {
            return Ok(CasDeleteResult::Moved);
        }
        match fs::remove_file(&path) {
            Ok(()) => Ok(CasDeleteResult::Deleted),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(CasDeleteResult::AlreadyGone),
            Err(e) => Err(StoreError::Io(format!(
                "failed to delete encrypted snapshot {namespace}/{id}: {e}"
            ))),
        }
    }

    /// CAS-safe immediate file unlink: deletes `(namespace, id)` only if
    /// `predicate(plaintext)` returns `true`.
    pub fn delete_cas_if(
        &self,
        namespace: &str,
        id: &str,
        predicate: impl FnOnce(&[u8]) -> bool,
    ) -> Result<CasDeleteResult, StoreError> {
        validate_segment("id", id)?;
        let dir = self.namespace_dir(namespace)?;
        if !dir.is_dir() {
            return Ok(CasDeleteResult::AlreadyGone);
        }
        let _lock = NamespaceLock::acquire(&dir)?;
        let path = dir.join(format!("{id}.enc"));
        let Some((_, bytes)) = self.read_unlocked(namespace, id, &path)? else {
            return Ok(CasDeleteResult::AlreadyGone);
        };
        if !predicate(&bytes) {
            return Ok(CasDeleteResult::Moved);
        }
        match fs::remove_file(&path) {
            Ok(()) => Ok(CasDeleteResult::Deleted),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(CasDeleteResult::AlreadyGone),
            Err(e) => Err(StoreError::Io(format!(
                "failed to delete encrypted snapshot {namespace}/{id}: {e}"
            ))),
        }
    }
}

fn load_or_create_workspace_key(
    keyring: &dyn GenericPasswords,
    repo_id: &str,
) -> Result<Zeroizing<[u8; KEY_LEN]>, StoreError> {
    let account = format!("workspace-{repo_id}");
    if let Some(raw) = keyring
        .read(KEYCHAIN_SERVICE, &account)
        .map_err(StoreError::Crypto)?
    {
        return parse_workspace_key(raw);
    }

    let _guard = keygen_lock()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(raw) = keyring
        .read(KEYCHAIN_SERVICE, &account)
        .map_err(StoreError::Crypto)?
    {
        return parse_workspace_key(raw);
    }

    let mut fresh = Zeroizing::new([0u8; KEY_LEN]);
    getrandom::fill(&mut *fresh)
        .map_err(|e| StoreError::Crypto(format!("failed to generate workspace key: {e}")))?;
    match keyring.add(KEYCHAIN_SERVICE, &account, &*fresh) {
        Ok(()) => Ok(fresh),
        Err(add_err) => {
            // Another process may have created the key concurrently; try reading it.
            if let Some(raw) = keyring
                .read(KEYCHAIN_SERVICE, &account)
                .map_err(StoreError::Crypto)?
            {
                return parse_workspace_key(raw);
            }
            Err(StoreError::Crypto(format!(
                "failed to store workspace key in keychain: {add_err}"
            )))
        }
    }
}

fn parse_workspace_key(raw: Vec<u8>) -> Result<Zeroizing<[u8; KEY_LEN]>, StoreError> {
    let raw = Zeroizing::new(raw);
    if raw.len() != KEY_LEN {
        return Err(StoreError::Crypto(format!(
            "stored workspace key has invalid length {} (expected {KEY_LEN})",
            raw.len()
        )));
    }
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    key.copy_from_slice(&raw);
    Ok(key)
}

// ── One-time Legacy Hidden-Ref Migration Sweep ───────────────────────────────

/// Result of running the one-time legacy hidden-ref cleanup sweep.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyMigrationReport {
    pub already_migrated: bool,
    pub deleted_refs: Vec<String>,
    pub pruned_objects: bool,
}

/// Removes legacy plaintext snapshot refs under `refs/gitpulse/{ops,turns,proposals}/*`
/// and `refs/waylode/handoffs/*` and runs `git prune --expire=now` to purge now-unreachable
/// snapshot blobs from `.git/objects`. Never touches `refs/heads/*`, `refs/tags/*`,
/// `refs/remotes/*`, or non-snapshot internal refs like `refs/gitpulse/green/*`.
pub fn migrate_legacy_snapshot_refs(repo: &Path) -> Result<LegacyMigrationReport, CommandError> {
    let repo_str = repo
        .to_str()
        .ok_or_else(|| CommandError::plain("repository path is not valid UTF-8"))?;
    let canon = validate_repo_git_safe(repo_str)?;

    let mut args = vec!["for-each-ref", "--format=%(refname)%00%(objectname)"];
    args.extend_from_slice(&LEGACY_SNAPSHOT_REF_PREFIXES);
    let listed = git_captured(&canon, &args)?;
    if !listed.success {
        return Err(format!(
            "Failed listing legacy snapshot refs: {}",
            String::from_utf8_lossy(&listed.stderr).trim()
        )
        .into());
    }

    let mut to_delete: Vec<(String, String)> = Vec::new();
    for line in String::from_utf8_lossy(&listed.stdout).lines() {
        if line.is_empty() {
            continue;
        }
        let Some((refname, oid)) = line.split_once('\0') else {
            continue;
        };
        if LEGACY_SNAPSHOT_REF_PREFIXES
            .iter()
            .any(|prefix| refname.starts_with(prefix))
        {
            to_delete.push((refname.to_string(), oid.trim().to_string()));
        }
    }

    if to_delete.is_empty() {
        return Ok(LegacyMigrationReport {
            already_migrated: false,
            deleted_refs: Vec::new(),
            pruned_objects: false,
        });
    }

    let mut batch = Vec::new();
    batch.extend_from_slice(b"start\0");
    for (refname, oid) in &to_delete {
        batch.extend_from_slice(b"delete ");
        batch.extend_from_slice(refname.as_bytes());
        batch.push(0);
        batch.extend_from_slice(oid.as_bytes());
        batch.push(0);
    }
    batch.extend_from_slice(b"prepare\0commit\0");

    let del_run = git_captured_with_stdin(
        &canon,
        &["update-ref", "--no-deref", "--stdin", "-z"],
        &batch,
    )?;
    if !del_run.success {
        return Err(format!(
            "Failed deleting legacy snapshot refs: {}",
            String::from_utf8_lossy(&del_run.stderr).trim()
        )
        .into());
    }

    // Immediately repack & prune now-unreachable legacy snapshot blobs (both
    // loose and packed) from `.git/objects`.
    let _ = git_captured(&canon, &["repack", "-a", "-d", "-q"]);
    let prune_run = git_captured(&canon, &["prune", "--expire=now"])?;
    let pruned_objects = prune_run.success;

    Ok(LegacyMigrationReport {
        already_migrated: false,
        deleted_refs: to_delete.into_iter().map(|(r, _)| r).collect(),
        pruned_objects,
    })
}

/// Runs [`migrate_legacy_snapshot_refs`] at most once per repository, recording
/// a marker in the repo's encrypted snapshot store directory only after both
/// ref deletion and object pruning succeed. If a prior run deleted refs but
/// failed to prune, retries the repack+prune pass before marking complete.
pub fn migrate_legacy_snapshot_refs_once(
    repo: &Path,
) -> Result<LegacyMigrationReport, CommandError> {
    let store = SnapshotStore::open(repo)?;
    let marker = store.repo_dir().join(MIGRATION_MARKER_FILE);
    if marker.is_file() {
        return Ok(LegacyMigrationReport {
            already_migrated: true,
            deleted_refs: Vec::new(),
            pruned_objects: false,
        });
    }
    let pending = store.repo_dir().join(MIGRATION_PRUNE_PENDING_FILE);
    let mut report = migrate_legacy_snapshot_refs(repo)?;
    if !report.deleted_refs.is_empty() && !report.pruned_objects {
        let _ = fs::write(&pending, b"v1\n");
        return Err(CommandError::plain(
            "Legacy snapshot refs were deleted, but pruning unreachable Git objects failed; will retry on next access",
        ));
    }
    if report.deleted_refs.is_empty() && pending.is_file() {
        let repo_str = repo
            .to_str()
            .ok_or_else(|| CommandError::plain("repository path is not valid UTF-8"))?;
        let canon = validate_repo_git_safe(repo_str)?;
        let _ = git_captured(&canon, &["repack", "-a", "-d", "-q"]);
        let prune_run = git_captured(&canon, &["prune", "--expire=now"])?;
        if !prune_run.success {
            return Err(CommandError::plain(format!(
                "Retry pruning unreachable legacy snapshot objects failed: {}",
                String::from_utf8_lossy(&prune_run.stderr).trim()
            )));
        }
        report.pruned_objects = true;
    }
    let _ = fs::remove_file(&pending);
    fs::write(&marker, b"v1\n")
        .map_err(|e| CommandError::plain(format!("failed writing migration marker: {e}")))?;
    Ok(report)
}

// ── In-Memory Unified Diff & Numstat Engine ──────────────────────────────────

/// One file's before/after state for in-memory diff rendering.
#[derive(Debug, Clone)]
pub struct DiffFilePair {
    pub path: String,
    pub old_mode: Option<String>,
    pub new_mode: Option<String>,
    pub old_bytes: Option<Vec<u8>>,
    pub new_bytes: Option<Vec<u8>>,
}

/// Computes `(changed_files, additions, deletions)` in memory without invoking `git diff`.
pub fn compute_numstat(pairs: &[DiffFilePair]) -> (usize, u64, u64) {
    let mut files = 0usize;
    let mut additions = 0u64;
    let mut deletions = 0u64;
    for pair in pairs {
        if pair.old_bytes == pair.new_bytes && pair.old_mode == pair.new_mode {
            continue;
        }
        files += 1;
        let old_bin = pair.old_bytes.as_deref().is_some_and(is_binary_bytes);
        let new_bin = pair.new_bytes.as_deref().is_some_and(is_binary_bytes);
        if old_bin || new_bin {
            continue;
        }
        let old_lines = split_diff_lines(pair.old_bytes.as_deref().unwrap_or(&[]));
        let new_lines = split_diff_lines(pair.new_bytes.as_deref().unwrap_or(&[]));
        let ops = diff_line_ops(&old_lines, &new_lines);
        for op in ops {
            match op {
                LineOp::Insert(_) => additions += 1,
                LineOp::Delete(_) => deletions += 1,
                LineOp::Equal(_) => {}
            }
        }
    }
    (files, additions, deletions)
}

/// Renders a bounded unified diff in memory without invoking `git diff` or
/// writing unencrypted temporary files. Returns `(patch, truncated)`.
pub fn render_unified_diff(pairs: &[DiffFilePair], max_bytes: usize) -> (String, bool) {
    let mut out = String::new();
    let mut truncated = false;

    for pair in pairs {
        if pair.old_bytes == pair.new_bytes && pair.old_mode == pair.new_mode {
            continue;
        }
        let mut section = String::new();
        section.push_str(&format!("diff --git a/{0} b/{0}\n", pair.path));
        match (&pair.old_mode, &pair.new_mode) {
            (None, Some(new_m)) => {
                section.push_str(&format!("new file mode {new_m}\n"));
            }
            (Some(old_m), None) => {
                section.push_str(&format!("deleted file mode {old_m}\n"));
            }
            (Some(old_m), Some(new_m)) if old_m != new_m => {
                section.push_str(&format!("old mode {old_m}\nnew mode {new_m}\n"));
            }
            _ => {}
        }

        let old_bin = pair.old_bytes.as_deref().is_some_and(is_binary_bytes);
        let new_bin = pair.new_bytes.as_deref().is_some_and(is_binary_bytes);
        if old_bin || new_bin {
            let old_label = if pair.old_bytes.is_some() {
                format!("a/{}", pair.path)
            } else {
                "/dev/null".to_string()
            };
            let new_label = if pair.new_bytes.is_some() {
                format!("b/{}", pair.path)
            } else {
                "/dev/null".to_string()
            };
            section.push_str(&format!(
                "Binary files {old_label} and {new_label} differ\n"
            ));
        } else {
            let old_lines = split_diff_lines(pair.old_bytes.as_deref().unwrap_or(&[]));
            let new_lines = split_diff_lines(pair.new_bytes.as_deref().unwrap_or(&[]));
            let old_header = if pair.old_bytes.is_some() {
                format!("a/{}", pair.path)
            } else {
                "/dev/null".to_string()
            };
            let new_header = if pair.new_bytes.is_some() {
                format!("b/{}", pair.path)
            } else {
                "/dev/null".to_string()
            };
            section.push_str(&format!("--- {old_header}\n+++ {new_header}\n"));
            let ops = diff_line_ops(&old_lines, &new_lines);
            write_unified_hunks(&mut section, &ops, 3);
        }

        if out.len() + section.len() > max_bytes {
            let remaining = max_bytes.saturating_sub(out.len());
            if remaining > 0 {
                let mut end = remaining.min(section.len());
                while end > 0 && !section.is_char_boundary(end) {
                    end -= 1;
                }
                out.push_str(&section[..end]);
            }
            truncated = true;
            break;
        }
        out.push_str(&section);
    }

    (out, truncated)
}

fn is_binary_bytes(bytes: &[u8]) -> bool {
    let check_len = bytes.len().min(8192);
    bytes[..check_len].contains(&0)
}

fn split_diff_lines(bytes: &[u8]) -> Vec<String> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(bytes);
    text.split_inclusive('\n')
        .map(|s| s.strip_suffix('\n').unwrap_or(s).to_string())
        .collect()
}

#[derive(Debug, Clone)]
enum LineOp<'a> {
    Equal(&'a str),
    Delete(&'a str),
    Insert(&'a str),
}

const MAX_LCS_CELLS: usize = 250_000;

fn diff_line_ops<'a>(old: &'a [String], new: &'a [String]) -> Vec<LineOp<'a>> {
    // Strip common prefix and suffix first so large files with small edits stay fast.
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < (old.len() - prefix)
        && suffix < (new.len() - prefix)
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mut ops = Vec::with_capacity(old.len().max(new.len()));
    for line in &old[..prefix] {
        ops.push(LineOp::Equal(line));
    }

    let old_mid = &old[prefix..old.len() - suffix];
    let new_mid = &new[prefix..new.len() - suffix];

    if old_mid.is_empty() {
        for line in new_mid {
            ops.push(LineOp::Insert(line));
        }
    } else if new_mid.is_empty() {
        for line in old_mid {
            ops.push(LineOp::Delete(line));
        }
    } else if old_mid.len().saturating_mul(new_mid.len()) <= MAX_LCS_CELLS {
        // Exact DP LCS on the differing middle slice.
        let m = old_mid.len();
        let n = new_mid.len();
        let mut dp = vec![0u32; (m + 1) * (n + 1)];
        let stride = n + 1;
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * stride + j] = if old_mid[i] == new_mid[j] {
                    dp[(i + 1) * stride + (j + 1)] + 1
                } else {
                    dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < m && j < n {
            if old_mid[i] == new_mid[j] {
                ops.push(LineOp::Equal(&old_mid[i]));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
                ops.push(LineOp::Delete(&old_mid[i]));
                i += 1;
            } else {
                ops.push(LineOp::Insert(&new_mid[j]));
                j += 1;
            }
        }
        while i < m {
            ops.push(LineOp::Delete(&old_mid[i]));
            i += 1;
        }
        while j < n {
            ops.push(LineOp::Insert(&new_mid[j]));
            j += 1;
        }
    } else {
        // Bounded fallback for very large files: emit full middle block.
        for line in old_mid {
            ops.push(LineOp::Delete(line));
        }
        for line in new_mid {
            ops.push(LineOp::Insert(line));
        }
    }

    for line in &old[old.len() - suffix..] {
        ops.push(LineOp::Equal(line));
    }
    ops
}

fn write_unified_hunks(out: &mut String, ops: &[LineOp<'_>], context: usize) {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (idx, op) in ops.iter().enumerate() {
        if matches!(op, LineOp::Delete(_) | LineOp::Insert(_)) {
            let start = idx.saturating_sub(context);
            let end = (idx + context + 1).min(ops.len());
            if let Some(last) = ranges.last_mut() {
                if start <= last.1 {
                    last.1 = last.1.max(end);
                    continue;
                }
            }
            ranges.push((start, end));
        }
    }

    let mut old_line_at = vec![1usize; ops.len() + 1];
    let mut new_line_at = vec![1usize; ops.len() + 1];
    let (mut o, mut n) = (1usize, 1usize);
    for (idx, op) in ops.iter().enumerate() {
        old_line_at[idx] = o;
        new_line_at[idx] = n;
        match op {
            LineOp::Equal(_) => {
                o += 1;
                n += 1;
            }
            LineOp::Delete(_) => o += 1,
            LineOp::Insert(_) => n += 1,
        }
    }
    old_line_at[ops.len()] = o;
    new_line_at[ops.len()] = n;

    for (start, end) in ranges {
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        for op in &ops[start..end] {
            match op {
                LineOp::Equal(_) => {
                    old_count += 1;
                    new_count += 1;
                }
                LineOp::Delete(_) => old_count += 1,
                LineOp::Insert(_) => new_count += 1,
            }
        }
        let old_start = if old_count == 0 {
            old_line_at[start].saturating_sub(1)
        } else {
            old_line_at[start]
        };
        let new_start = if new_count == 0 {
            new_line_at[start].saturating_sub(1)
        } else {
            new_line_at[start]
        };
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));
        for op in &ops[start..end] {
            match op {
                LineOp::Equal(line) => {
                    out.push(' ');
                    out.push_str(line);
                    out.push('\n');
                }
                LineOp::Delete(line) => {
                    out.push('-');
                    out.push_str(line);
                    out.push('\n');
                }
                LineOp::Insert(line) => {
                    out.push('+');
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
    }
}

/// Helper to read a file's mode and bytes from a Git commit tree (100% read-only).
pub fn read_commit_blob_map(
    repo: &Path,
    commit_oid: &str,
    paths: &BTreeSet<String>,
) -> HashMap<String, (String, Vec<u8>)> {
    let mut out = HashMap::new();
    for path in paths {
        let Ok(ls) = git_captured(
            repo,
            &[
                "--literal-pathspecs",
                "ls-tree",
                "-z",
                commit_oid,
                "--",
                path,
            ],
        ) else {
            continue;
        };
        if !ls.success || ls.stdout.is_empty() {
            continue;
        }
        let Some(rec) = ls.stdout.split(|&b| b == 0).next() else {
            continue;
        };
        let Some(tab) = rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let Ok(meta) = std::str::from_utf8(&rec[..tab]) else {
            continue;
        };
        let mut fields = meta.split_whitespace();
        let mode = fields.next().unwrap_or("100644").to_string();
        let obj_type = fields.next().unwrap_or("");
        let oid = fields.next().unwrap_or("");
        if obj_type != "blob" || oid.is_empty() {
            continue;
        }
        if let Ok(blob) = git_captured(repo, &["cat-file", "blob", oid]) {
            if blob.success {
                out.insert(path.clone(), (mode, blob.stdout));
            }
        }
    }
    out
}

/// Builds a sorted `Vec<DiffFilePair>` comparing two file maps `(path -> Option<(mode, bytes)>)`.
pub fn build_diff_pairs(
    old_map: &BTreeMap<String, (String, Vec<u8>)>,
    new_map: &BTreeMap<String, (String, Vec<u8>)>,
) -> Vec<DiffFilePair> {
    let mut all_paths = BTreeSet::new();
    all_paths.extend(old_map.keys().cloned());
    all_paths.extend(new_map.keys().cloned());
    all_paths
        .into_iter()
        .map(|path| {
            let old = old_map.get(&path);
            let new = new_map.get(&path);
            DiffFilePair {
                path,
                old_mode: old.map(|(m, _)| m.clone()),
                new_mode: new.map(|(m, _)| m.clone()),
                old_bytes: old.map(|(_, b)| b.clone()),
                new_bytes: new.map(|(_, b)| b.clone()),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_cli::git_text;
    use tempfile::TempDir;

    fn init_repo() -> TempDir {
        let dir = TempDir::new().unwrap();
        let p = dir.path();
        crate::test_support::git_in(p, &["init", "-q", "-b", "main"]);
        crate::test_support::git_in(p, &["config", "user.name", "Test"]);
        crate::test_support::git_in(p, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(p, &["config", "commit.gpgsign", "false"]);
        fs::write(p.join("README.md"), "hello\n").unwrap();
        crate::test_support::git_in(p, &["add", "README.md"]);
        crate::test_support::git_in(p, &["commit", "-q", "-m", "init"]);
        dir
    }

    fn count_git_objects(repo: &Path) -> usize {
        let objects_dir = repo.join(".git/objects");
        let mut count = 0usize;
        if let Ok(entries) = fs::read_dir(&objects_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let s = name.to_string_lossy();
                if s.len() == 2 && s.chars().all(|c| c.is_ascii_hexdigit()) {
                    if let Ok(sub) = fs::read_dir(entry.path()) {
                        count += sub.flatten().count();
                    }
                }
            }
        }
        count
    }

    #[test]
    fn encrypted_store_requires_workspace_key_and_unlinks_immediately() {
        let repo = init_repo();
        let store_dir = TempDir::new().unwrap();
        let key_a = [0x11u8; KEY_LEN];
        let key_b = [0x22u8; KEY_LEN];

        let store_a =
            SnapshotStore::open_with_raw_key(repo.path(), store_dir.path().to_path_buf(), key_a)
                .unwrap();
        let store_b =
            SnapshotStore::open_with_raw_key(repo.path(), store_dir.path().to_path_buf(), key_b)
                .unwrap();

        let secret_payload = b"top-secret-workspace-payload-12345";
        let digest = store_a
            .create_exclusive("ops", "1", secret_payload)
            .unwrap();
        assert_eq!(digest.len(), 40);

        // Ciphertext on disk must not contain plaintext.
        let path = store_a.record_path("ops", "1").unwrap();
        assert!(path.is_file());
        let raw_on_disk = fs::read(&path).unwrap();
        assert!(
            !raw_on_disk
                .windows(secret_payload.len())
                .any(|w| w == secret_payload),
            "plaintext leaked to disk"
        );

        // Correct key decrypts cleanly.
        let (read_digest, decrypted) = store_a.read("ops", "1").unwrap().unwrap();
        assert_eq!(read_digest, digest);
        assert_eq!(&*decrypted, secret_payload);

        // Wrong workspace key MUST fail decryption.
        assert!(store_b.read("ops", "1").is_err());

        // Cross-ID ciphertext transplant MUST fail AAD verification.
        let transplanted = store_a.record_path("ops", "2").unwrap();
        fs::copy(&path, &transplanted).unwrap();
        assert!(store_a.read("ops", "2").is_err());
        let _ = fs::remove_file(&transplanted);

        // Duplicate create_exclusive fails atomically.
        assert!(matches!(
            store_a.create_exclusive("ops", "1", b"other"),
            Err(StoreError::AlreadyExists(_))
        ));

        // Immediate file unlink on delete.
        assert!(store_a.delete("ops", "1").unwrap());
        assert!(!path.exists(), "ciphertext file must unlink immediately");
        assert!(store_a.read("ops", "1").unwrap().is_none());
    }

    #[test]
    fn cas_put_and_cas_delete_preserve_atomic_semantics() {
        let repo = init_repo();
        let store_dir = TempDir::new().unwrap();
        let store = SnapshotStore::open_with_raw_key(
            repo.path(),
            store_dir.path().to_path_buf(),
            [0x33u8; KEY_LEN],
        )
        .unwrap();

        let d1 = store
            .put_cas("proposals/abcd", "item1", None, b"v1")
            .unwrap();
        // Expecting absent now fails.
        assert!(matches!(
            store.put_cas("proposals/abcd", "item1", None, b"v2"),
            Err(StoreError::CasMismatch(_))
        ));
        // Updating with matching digest succeeds.
        let d2 = store
            .put_cas("proposals/abcd", "item1", Some(&d1), b"v2")
            .unwrap();
        assert_ne!(d1, d2);

        // CAS delete with stale digest reports Moved and preserves file.
        assert_eq!(
            store.delete_cas("proposals/abcd", "item1", &d1).unwrap(),
            CasDeleteResult::Moved
        );
        assert!(store.exists("proposals/abcd", "item1").unwrap());

        // CAS delete with current digest unlinks immediately.
        assert_eq!(
            store.delete_cas("proposals/abcd", "item1", &d2).unwrap(),
            CasDeleteResult::Deleted
        );
        assert!(!store.exists("proposals/abcd", "item1").unwrap());
        assert_eq!(
            store.delete_cas("proposals/abcd", "item1", &d2).unwrap(),
            CasDeleteResult::AlreadyGone
        );
    }

    #[test]
    fn legacy_migration_removes_hidden_snapshot_refs_and_prunes_without_touching_branches_or_tags()
    {
        let repo = init_repo();
        let p = repo.path();
        let head = git_text(p, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Create a user branch, a user tag, and a non-snapshot internal green ref.
        assert!(
            git_captured(p, &["branch", "feature/keep"])
                .unwrap()
                .success
        );
        assert!(git_captured(p, &["tag", "v1.0.0"]).unwrap().success);
        assert!(
            git_captured(p, &["update-ref", "refs/gitpulse/green/main", &head])
                .unwrap()
                .success
        );

        // Plant unreachable plaintext blob + legacy commits under all 4 legacy prefixes.
        let blob_out = git_captured_with_stdin(
            p,
            &["hash-object", "-w", "--stdin"],
            b"legacy-plaintext-snapshot-secret\n",
        )
        .unwrap();
        let blob_oid = String::from_utf8_lossy(&blob_out.stdout).trim().to_string();
        let tree_line = format!("100644 blob {blob_oid}\tlegacy.txt\n");
        let tree_out = git_captured_with_stdin(p, &["mktree"], tree_line.as_bytes()).unwrap();
        let tree_oid = String::from_utf8_lossy(&tree_out.stdout).trim().to_string();
        let commit_out = git_captured_with_stdin(
            p,
            &["commit-tree", &tree_oid, "-p", &head, "-m", "legacy"],
            b"",
        )
        .unwrap();
        let legacy_commit = String::from_utf8_lossy(&commit_out.stdout)
            .trim()
            .to_string();

        let legacy_refs = [
            "refs/gitpulse/ops/1",
            "refs/gitpulse/turns/abc/0000000000000001",
            "refs/gitpulse/proposals/0123456789abcdef/deadbeef",
            "refs/waylode/handoffs/ho-legacy",
        ];
        for r in legacy_refs {
            assert!(
                git_captured(p, &["update-ref", r, &legacy_commit])
                    .unwrap()
                    .success
            );
        }
        let objects_before = count_git_objects(p);

        let report = migrate_legacy_snapshot_refs(p).unwrap();
        assert_eq!(report.deleted_refs.len(), 4);
        assert!(report.pruned_objects);

        // All 4 legacy refs are gone.
        for r in legacy_refs {
            assert!(
                !git_captured(p, &["show-ref", "--verify", "-q", r])
                    .unwrap()
                    .success,
                "legacy ref {r} should be deleted"
            );
        }

        // Unreachable legacy objects were pruned from `.git/objects`.
        let objects_after = count_git_objects(p);
        assert!(
            objects_after < objects_before,
            "expected pruned objects ({objects_after} < {objects_before})"
        );
        assert!(
            !git_captured(p, &["cat-file", "-e", &blob_oid])
                .unwrap()
                .success,
            "legacy plaintext blob must be pruned from .git/objects"
        );

        // User branch, tag, and non-snapshot green ref are completely intact.
        assert!(
            git_captured(p, &["show-ref", "--verify", "-q", "refs/heads/main"])
                .unwrap()
                .success
        );
        assert!(
            git_captured(
                p,
                &["show-ref", "--verify", "-q", "refs/heads/feature/keep"]
            )
            .unwrap()
            .success
        );
        assert!(
            git_captured(p, &["show-ref", "--verify", "-q", "refs/tags/v1.0.0"])
                .unwrap()
                .success
        );
        assert!(
            git_captured(
                p,
                &["show-ref", "--verify", "-q", "refs/gitpulse/green/main"]
            )
            .unwrap()
            .success
        );
    }

    #[test]
    fn in_memory_unified_diff_and_numstat_work() {
        let pairs = vec![DiffFilePair {
            path: "a.txt".into(),
            old_mode: Some("100644".into()),
            new_mode: Some("100644".into()),
            old_bytes: Some(b"one\ntwo\nthree\n".to_vec()),
            new_bytes: Some(b"one\ntwo-edited\nthree\nfour\n".to_vec()),
        }];
        let (files, add, del) = compute_numstat(&pairs);
        assert_eq!((files, add, del), (1, 2, 1));
        let (patch, truncated) = render_unified_diff(&pairs, 64 * 1024);
        assert!(!truncated);
        assert!(patch.contains("diff --git a/a.txt b/a.txt"));
        assert!(patch.contains("-two\n"));
        assert!(patch.contains("+two-edited\n"));
        assert!(patch.contains("+four\n"));
    }

    #[test]
    fn all_four_snapshot_types_write_zero_git_objects_and_zero_hidden_refs() {
        let repo = init_repo();
        let p = repo.path();
        crate::test_support::trust_repo(p);
        let head = git_text(p, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Create a second commit on a feature branch for land_proposals.
        assert!(
            git_captured(p, &["checkout", "-q", "-b", "feat"])
                .unwrap()
                .success
        );
        fs::write(p.join("README.md"), "feat-version\n").unwrap();
        assert!(
            git_captured(p, &["commit", "-q", "-am", "feat"])
                .unwrap()
                .success
        );
        let feat = git_text(p, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        assert!(
            git_captured(p, &["checkout", "-q", "main"])
                .unwrap()
                .success
        );

        // Make dirty tracked + untracked changes so all snapshot types actually capture diffs/files.
        fs::write(p.join("README.md"), "dirty-worktree\n").unwrap();
        fs::write(p.join("extra.txt"), "untracked-file\n").unwrap();

        let objects_before = count_git_objects(p);

        // 1. Op snapshot
        let op = crate::engine::GitWriter::record_op_snapshot_with_limits(
            p.to_str().unwrap(),
            "git checkout feat",
            None,
            None,
            1_700_000_000_000,
            10,
            7 * 24 * 3600,
        )
        .expect("record op snapshot");
        assert!(op.op_ref.starts_with("refs/gitpulse/ops/"));
        assert_eq!(
            count_git_objects(p),
            objects_before,
            "op snapshot wrote to .git/objects"
        );

        // 2. Turn checkpoint
        let index_dir = TempDir::new().unwrap();
        let cfg = crate::engine::turn_checkpoint::CaptureConfig {
            now_ms: 1_700_000_000_500,
            index_dir: Some(index_dir.path().to_path_buf()),
            ..crate::engine::turn_checkpoint::CaptureConfig::production()
        };
        let cp = crate::engine::turn_checkpoint::capture_turn_checkpoint(
            p.to_str().unwrap(),
            &crate::engine::turn_checkpoint::CaptureRequest {
                event: crate::engine::turn_checkpoint::TurnEvent::TurnEnd,
                session_id: Some("sess-1"),
                label: Some("turn-1"),
            },
            &cfg,
        );
        assert_eq!(
            cp.outcome,
            crate::engine::turn_checkpoint::CaptureOutcome::Captured
        );
        assert_eq!(
            count_git_objects(p),
            objects_before,
            "turn checkpoint wrote to .git/objects"
        );

        // 3. Handoff work snapshot
        let ho = crate::engine::handoff::snapshot_work(
            p,
            "ho-zero-odb",
            &["extra.txt".to_string()],
            false,
        )
        .expect("handoff snapshot");
        assert_eq!(ho.work_ref, "refs/waylode/handoffs/ho-zero-odb");
        assert_eq!(
            count_git_objects(p),
            objects_before,
            "handoff snapshot wrote to .git/objects"
        );

        // 4. Land proposal
        let prop = crate::engine::land_proposals::create_proposal(
            p,
            &crate::engine::land_proposals::CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: head,
                source_commit_oid: feat,
                resolver: "test".to_string(),
                requested_by: "agent".to_string(),
                files: vec![crate::engine::land_proposals::ProposedFileInput {
                    path: "README.md".to_string(),
                    mode: "100644".to_string(),
                    bytes: b"resolved\n".to_vec(),
                }],
                expected_old_oid: None,
            },
        )
        .expect("create proposal");
        assert!(prop.ref_name.starts_with("refs/gitpulse/proposals/"));
        assert_eq!(
            count_git_objects(p),
            objects_before,
            "land proposal wrote to .git/objects"
        );

        // Zero refs under refs/gitpulse/* or refs/waylode/*
        let hidden_refs =
            git_text(p, &["for-each-ref", "refs/gitpulse/", "refs/waylode/"]).unwrap();
        assert!(
            hidden_refs.trim().is_empty(),
            "expected zero hidden refs in .git/refs, got: {hidden_refs}"
        );
    }

    #[test]
    fn restore_paths_run_leak_scan_and_block_secrets_unless_confirmed() {
        let repo = init_repo();
        let p = repo.path();
        crate::test_support::trust_repo(p);
        let repo_str = p.to_str().unwrap();

        // Construct a synthetic credential dynamically (never a literal token).
        let synthetic_token = format!("{}_{}", "ghp", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
        fs::write(
            p.join("README.md"),
            format!("api_token={synthetic_token}\n"),
        )
        .unwrap();

        // 1. Capture op snapshot and turn checkpoint containing the tracked secret edit.
        let op = crate::engine::GitWriter::record_op_snapshot_with_limits(
            repo_str,
            "git checkout -- README.md",
            None,
            None,
            1_700_000_000_000,
            10,
            7 * 24 * 3600,
        )
        .expect("record op snapshot");

        let index_dir = TempDir::new().unwrap();
        let cfg = crate::engine::turn_checkpoint::CaptureConfig {
            now_ms: 1_700_000_000_500,
            index_dir: Some(index_dir.path().to_path_buf()),
            ..crate::engine::turn_checkpoint::CaptureConfig::production()
        };
        let cp = crate::engine::turn_checkpoint::capture_turn_checkpoint(
            repo_str,
            &crate::engine::turn_checkpoint::CaptureRequest {
                event: crate::engine::turn_checkpoint::TurnEvent::TurnEnd,
                session_id: Some("sess-sec"),
                label: Some("with-secret"),
            },
            &cfg,
        );
        let cp_ref = cp.ref_name.expect("checkpoint ref");

        // Clean worktree before testing restore gates.
        assert!(
            git_captured(p, &["checkout", "--", "README.md"])
                .unwrap()
                .success
        );
        assert_eq!(fs::read_to_string(p.join("README.md")).unwrap(), "hello\n");

        // Op undo without confirm_secrets MUST be blocked by leak_scan.
        let mut plan = crate::engine::GitWriter::prepare_op_undo(repo_str, op.seq).unwrap();
        plan.confirm_dirty = true;
        plan.confirm_secrets = false;
        let blocked_op =
            crate::engine::GitWriter::undo_op_snapshot_with_gate(repo_str, &plan, &mut |_| Ok(()));
        assert!(
            blocked_op.is_err(),
            "op undo must block secret re-materialization"
        );
        assert_eq!(fs::read_to_string(p.join("README.md")).unwrap(), "hello\n");

        // Op undo WITH confirm_secrets = true MUST succeed.
        plan.confirm_secrets = true;
        crate::engine::GitWriter::undo_op_snapshot_with_gate(repo_str, &plan, &mut |_| Ok(()))
            .expect("confirmed op undo succeeds");
        assert!(fs::read_to_string(p.join("README.md"))
            .unwrap()
            .contains("api_token="));

        // Clean worktree again for turn checkpoint restore check.
        assert!(
            git_captured(p, &["checkout", "--", "README.md"])
                .unwrap()
                .success
        );

        // Turn checkpoint restore without confirm_secrets MUST be blocked by leak_scan.
        let blocked_cp = crate::engine::turn_checkpoint::restore_turn_checkpoint_with_options(
            p, p, &cp_ref, true, false,
        );
        assert!(
            blocked_cp.is_err(),
            "turn checkpoint restore must block secret re-materialization"
        );
        assert_eq!(fs::read_to_string(p.join("README.md")).unwrap(), "hello\n");

        // Turn checkpoint restore WITH confirm_secrets = true MUST succeed.
        crate::engine::turn_checkpoint::restore_turn_checkpoint_with_options(
            p, p, &cp_ref, true, true,
        )
        .expect("confirmed turn checkpoint restore succeeds");
        assert!(fs::read_to_string(p.join("README.md"))
            .unwrap()
            .contains("api_token="));
    }
}
