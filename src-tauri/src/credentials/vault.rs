//! Local encrypted vault fallback for desktop environments without an OS
//! keyring daemon (for example headless Linux without Secret Service).
//!
//! Secrets are encrypted at rest with `ring::aead::CHACHA20_POLY1305` using a
//! 256-bit random master key stored beside the vault with owner-only
//! permissions (`0700` directory, `0600` files on Unix; owner-only DACL via
//! [`crate::win_private`] on Windows). Every key and plaintext buffer is
//! wrapped in [`zeroize::Zeroizing`] so material is wiped on drop.
//!
//! Strictly local: no network access, no cloud sync, no interactive prompts.

use crate::secitem::GenericPasswords;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305, NONCE_LEN};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use zeroize::Zeroizing;

const VAULT_MAGIC: &[u8; 4] = b"WLV1";
const KEY_LEN: usize = 32;
const KEY_FILE_NAME: &str = "vault.key";
const DATA_FILE_NAME: &str = "vault.enc";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Default, Serialize, Deserialize)]
struct VaultPayload {
    /// Map of `"<service>\0<account>"` -> UTF-8 or base64-encoded secret bytes.
    entries: BTreeMap<String, Vec<u8>>,
}

impl Drop for VaultPayload {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        for value in self.entries.values_mut() {
            value.zeroize();
        }
    }
}

/// Encrypted local file vault implementing [`GenericPasswords`].
pub(crate) struct LocalVault {
    dir: PathBuf,
    lock: Mutex<()>,
}

impl LocalVault {
    /// Opens or prepares a local vault under `dir`.
    pub(crate) fn at_dir(dir: PathBuf) -> Self {
        Self {
            dir,
            lock: Mutex::new(()),
        }
    }

    /// Default per-user vault directory (`<config_dir>/credentials`).
    pub(crate) fn default_dir() -> Result<PathBuf, String> {
        let base = crate::tool_config::default_config_dir().ok_or_else(|| {
            "No per-user configuration directory available for local vault".to_string()
        })?;
        Ok(base.join("credentials"))
    }

    /// Opens the default per-user local vault.
    pub(crate) fn open_default() -> Result<Self, String> {
        Ok(Self::at_dir(Self::default_dir()?))
    }

    fn key_path(&self) -> PathBuf {
        self.dir.join(KEY_FILE_NAME)
    }

    fn data_path(&self) -> PathBuf {
        self.dir.join(DATA_FILE_NAME)
    }

    fn entry_key(service: &str, account: &str) -> String {
        format!("{service}\0{account}")
    }

    /// Ensures the vault directory exists with owner-only permissions.
    fn ensure_dir(&self) -> Result<(), String> {
        if !self.dir.exists() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&self.dir)
                    .map_err(|e| format!("Could not create local vault directory: {e}"))?;
            }
            #[cfg(not(unix))]
            {
                fs::create_dir_all(&self.dir)
                    .map_err(|e| format!("Could not create local vault directory: {e}"))?;
            }
        }
        enforce_owner_only_dir(&self.dir)?;
        Ok(())
    }

    /// Loads the 32-byte master key from disk, or returns `None` when no vault
    /// has been initialized yet.
    fn load_key(&self) -> Result<Option<Zeroizing<[u8; KEY_LEN]>>, String> {
        let path = self.key_path();
        if !path.exists() {
            return Ok(None);
        }
        verify_owner_only_file(&path)?;
        let raw = Zeroizing::new(
            fs::read(&path).map_err(|e| format!("Could not read local vault key: {e}"))?,
        );
        if raw.len() != KEY_LEN {
            return Err("Local vault key file has an unexpected length".to_string());
        }
        let mut key = Zeroizing::new([0u8; KEY_LEN]);
        key.copy_from_slice(&raw);
        Ok(Some(key))
    }

    /// Loads the existing master key or creates a new random 256-bit key.
    fn load_or_create_key(&self) -> Result<Zeroizing<[u8; KEY_LEN]>, String> {
        self.ensure_dir()?;
        if let Some(existing) = self.load_key()? {
            return Ok(existing);
        }
        let mut key = Zeroizing::new([0u8; KEY_LEN]);
        getrandom::fill(&mut *key)
            .map_err(|e| format!("System randomness unavailable for local vault key: {e}"))?;
        write_private_atomic(&self.dir, &self.key_path(), &*key)?;
        Ok(key)
    }

    fn load_payload(&self) -> Result<VaultPayload, String> {
        let data_path = self.data_path();
        if !data_path.exists() {
            return Ok(VaultPayload::default());
        }
        let Some(key_bytes) = self.load_key()? else {
            return Err("Local vault data exists without its master key".to_string());
        };
        verify_owner_only_file(&data_path)?;
        let raw =
            fs::read(&data_path).map_err(|e| format!("Could not read local vault data: {e}"))?;
        let min_len = VAULT_MAGIC.len() + NONCE_LEN + CHACHA20_POLY1305.tag_len();
        if raw.len() < min_len || &raw[..VAULT_MAGIC.len()] != VAULT_MAGIC {
            return Err("Local vault file is corrupted or has an unsupported format".to_string());
        }
        let nonce_start = VAULT_MAGIC.len();
        let ct_start = nonce_start + NONCE_LEN;
        let nonce = Nonce::try_assume_unique_for_key(&raw[nonce_start..ct_start])
            .map_err(|_| "Local vault nonce is invalid".to_string())?;
        let unbound = UnboundKey::new(&CHACHA20_POLY1305, &*key_bytes)
            .map_err(|_| "Local vault key is invalid".to_string())?;
        let opening_key = LessSafeKey::new(unbound);
        let mut buf = Zeroizing::new(raw[ct_start..].to_vec());
        let plaintext = opening_key
            .open_in_place(nonce, Aad::from(VAULT_MAGIC.as_slice()), &mut buf)
            .map_err(|_| {
                "Local vault authentication failed (wrong key or tampered file)".to_string()
            })?;
        serde_json::from_slice::<VaultPayload>(plaintext)
            .map_err(|e| format!("Local vault payload could not be decoded: {e}"))
    }

    fn save_payload(&self, payload: &VaultPayload) -> Result<(), String> {
        let key_bytes = self.load_or_create_key()?;
        let mut plaintext = Zeroizing::new(
            serde_json::to_vec(payload)
                .map_err(|e| format!("Could not serialize local vault payload: {e}"))?,
        );
        let mut nonce_bytes = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce_bytes)
            .map_err(|e| format!("System randomness unavailable for local vault nonce: {e}"))?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);
        let unbound = UnboundKey::new(&CHACHA20_POLY1305, &*key_bytes)
            .map_err(|_| "Local vault key is invalid".to_string())?;
        let sealing_key = LessSafeKey::new(unbound);
        sealing_key
            .seal_in_place_append_tag(nonce, Aad::from(VAULT_MAGIC.as_slice()), &mut *plaintext)
            .map_err(|_| "Local vault encryption failed".to_string())?;

        let mut encoded = Vec::with_capacity(VAULT_MAGIC.len() + NONCE_LEN + plaintext.len());
        encoded.extend_from_slice(VAULT_MAGIC);
        encoded.extend_from_slice(&nonce_bytes);
        encoded.extend_from_slice(&plaintext);
        write_private_atomic(&self.dir, &self.data_path(), &encoded)
    }
}

impl GenericPasswords for LocalVault {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let payload = self.load_payload()?;
        Ok(payload
            .entries
            .get(&Self::entry_key(service, account))
            .cloned())
    }

    fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if !self.data_path().exists() {
            return Ok(false);
        }
        let payload = self.load_payload()?;
        Ok(payload
            .entries
            .contains_key(&Self::entry_key(service, account)))
    }

    fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut payload = self.load_payload()?;
        let key = Self::entry_key(service, account);
        if payload.entries.contains_key(&key) {
            return Err("duplicate item".to_string());
        }
        payload.entries.insert(key, secret.to_vec());
        self.save_payload(&payload)
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), String> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if !self.data_path().exists() {
            return Ok(());
        }
        let mut payload = self.load_payload()?;
        if payload
            .entries
            .remove(&Self::entry_key(service, account))
            .is_some()
        {
            self.save_payload(&payload)?;
        }
        Ok(())
    }
}

fn enforce_owner_only_dir(dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("Could not restrict local vault directory permissions: {e}"))?;
    }
    #[cfg(windows)]
    {
        crate::win_private::make_private(dir)?;
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = dir;
    }
    Ok(())
}

fn verify_owner_only_file(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::metadata(path)
            .map_err(|e| format!("Could not inspect local vault file permissions: {e}"))?;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("Could not tighten local vault file permissions: {e}"))?;
        }
    }
    #[cfg(windows)]
    {
        let _ = crate::win_private::make_private(path);
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
    }
    Ok(())
}

fn write_private_atomic(dir: &Path, target: &Path, bytes: &[u8]) -> Result<(), String> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp.{}.{seq}",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("vault"),
        std::process::id()
    );
    let tmp_path = dir.join(tmp_name);

    let write_res = (|| -> Result<(), String> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp_path)
            .map_err(|e| format!("Could not create temporary local vault file: {e}"))?;
        file.write_all(bytes)
            .map_err(|e| format!("Could not write temporary local vault file: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("Could not flush temporary local vault file: {e}"))?;
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("Could not set local vault file permissions: {e}"))?;
        }
        #[cfg(windows)]
        {
            crate::win_private::make_private(&tmp_path)?;
        }
        fs::rename(&tmp_path, target)
            .map_err(|e| format!("Could not replace local vault file: {e}"))?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_round_trips_add_exists_read_delete() {
        let dir = tempfile::tempdir().unwrap();
        let vault = LocalVault::at_dir(dir.path().join("creds"));

        assert_eq!(vault.exists("svc", "acct").unwrap(), false);
        assert_eq!(vault.read("svc", "acct").unwrap(), None);

        vault.add("svc", "acct", b"top-secret-token-123").unwrap();
        assert_eq!(vault.exists("svc", "acct").unwrap(), true);
        assert_eq!(
            vault.read("svc", "acct").unwrap().as_deref(),
            Some(b"top-secret-token-123".as_slice())
        );

        // Duplicate add is refused per GenericPasswords contract.
        assert!(vault.add("svc", "acct", b"other").is_err());

        // Plaintext secret must never appear in vault.enc on disk.
        let disk = fs::read(dir.path().join("creds").join(DATA_FILE_NAME)).unwrap();
        assert!(
            !disk
                .windows(b"top-secret-token-123".len())
                .any(|w| w == b"top-secret-token-123"),
            "vault ciphertext must not contain plaintext"
        );

        // Delete removes the entry and deleting again is a no-op.
        vault.delete("svc", "acct").unwrap();
        assert_eq!(vault.exists("svc", "acct").unwrap(), false);
        assert_eq!(vault.read("svc", "acct").unwrap(), None);
        vault.delete("svc", "acct").unwrap();
    }

    #[test]
    fn vault_detects_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let vault = LocalVault::at_dir(dir.path().join("creds"));
        vault.upsert("svc", "acct", b"secret-value").unwrap();

        let enc_path = dir.path().join("creds").join(DATA_FILE_NAME);
        let mut bytes = fs::read(&enc_path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        fs::write(&enc_path, &bytes).unwrap();

        let err = vault.read("svc", "acct").unwrap_err();
        assert!(err.contains("authentication failed"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn vault_enforces_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let vault_dir = dir.path().join("creds");
        let vault = LocalVault::at_dir(vault_dir.clone());
        vault.upsert("svc", "acct", b"secret-value").unwrap();

        let dir_mode = fs::metadata(&vault_dir).unwrap().permissions().mode() & 0o777;
        let key_mode = fs::metadata(vault_dir.join(KEY_FILE_NAME))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let enc_mode = fs::metadata(vault_dir.join(DATA_FILE_NAME))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(key_mode, 0o600);
        assert_eq!(enc_mode, 0o600);
    }
}
