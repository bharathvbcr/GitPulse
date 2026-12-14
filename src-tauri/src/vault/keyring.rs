//! The vault key: how it is created, wrapped, brought into memory and dropped.
//!
//! The vault key (master) lives on disk only as `master.gpk`, encrypted under a
//! wrapping key that only a Secure Enclave key can reproduce, and the enclave
//! will not run for it until the person passes Touch ID or the device password
//! ([`super::enclave`]). [`Keyring::unlock`] is therefore one enclave call that
//! both asks the person and returns the secret the file needs: there is no
//! separate check to skip. The key then stays in a [`Zeroizing`] buffer until
//! the first of:
//!
//! * [`Keyring::lock`] (the Lock button, and every quit path via teardown),
//! * [`IDLE_TIMEOUT_SECS`](super::IDLE_TIMEOUT_SECS) with no use (checked on
//!   every use and on a supervised five-second tick, so the buffer is wiped
//!   close to the deadline and not at the next launch),
//! * the machine having slept: the monotonic clock does not advance while a Mac
//!   sleeps and the wall clock does, so a wall-clock gap larger than the
//!   monotonic one by more than [`SLEEP_SKEW`] means it slept, and the key is
//!   dropped at the next check. That is detection after the fact (no sleep
//!   notification is observed); the supervised tick makes it prompt after wake.
//!
//! The clock is injected so every one of those is a unit test.

use super::enclave::{Enclave, Opened, PassphrasePrompt, PassphraseProvider};
use super::error::{Result, VaultError};
use super::format;
use super::store::Store;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

/// A wall-clock lead over the monotonic clock beyond which the machine is taken
/// to have slept.
pub const SLEEP_SKEW: Duration = Duration::from_secs(30);

pub trait Clock: Send + Sync {
    /// Time since an arbitrary start that does not advance while the machine
    /// sleeps (macOS `mach_absolute_time` behind `Instant`).
    fn monotonic(&self) -> Duration;
    /// Unix seconds.
    fn wall_secs(&self) -> u64;
}

pub struct SystemClock {
    start: Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn monotonic(&self) -> Duration {
        self.start.elapsed()
    }

    fn wall_secs(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }
}

struct Unlocked {
    key: Zeroizing<[u8; 32]>,
    mono: Duration,
    wall: u64,
}

pub struct Keyring {
    store: Store,
    enclave: Arc<dyn Enclave>,
    passphrase: Option<Arc<dyn PassphraseProvider>>,
    clock: Arc<dyn Clock>,
    idle: Duration,
    state: Mutex<Option<Unlocked>>,
    /// Held while the first key is made and written, never across a prompt, so
    /// two first unlocks cannot each make a key.
    creating: Mutex<()>,
}

impl Keyring {
    pub fn new(
        store: Store,
        enclave: Arc<dyn Enclave>,
        clock: Arc<dyn Clock>,
        idle: Duration,
    ) -> Self {
        Self {
            store,
            enclave,
            passphrase: None,
            clock,
            idle,
            state: Mutex::new(None),
            creating: Mutex::new(()),
        }
    }

    /// Constructs a keyring with an optional Argon2id passphrase fallback
    /// provider used only when the OS presence provider (`enclave`) is
    /// unavailable (e.g. headless Linux/Windows). Never falls back to silent
    /// OS keystore reads (`secret-tool` / `CRYPTPROTECT_UI_FORBIDDEN`).
    pub fn new_with_passphrase(
        store: Store,
        enclave: Arc<dyn Enclave>,
        passphrase: Option<Arc<dyn PassphraseProvider>>,
        clock: Arc<dyn Clock>,
        idle: Duration,
    ) -> Self {
        Self {
            store,
            enclave,
            passphrase,
            clock,
            idle,
            state: Mutex::new(None),
            creating: Mutex::new(()),
        }
    }

    /// Whether the OS presence provider or Argon2id passphrase fallback can
    /// unlock this vault.
    pub fn supported(&self) -> bool {
        if self.enclave.supported() {
            return true;
        }
        self.passphrase.as_ref().is_some_and(|p| p.available())
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn now_secs(&self) -> u64 {
        self.clock.wall_secs()
    }

    pub fn idle(&self) -> Duration {
        self.idle
    }

    fn lock_state(&self) -> MutexGuard<'_, Option<Unlocked>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Drops the key if it has idled out or the machine slept. Returns whether
    /// a key is still held.
    fn expire(&self, state: &mut Option<Unlocked>) -> bool {
        if let Some(held) = state.as_ref() {
            let mono = self.clock.monotonic().saturating_sub(held.mono);
            let wall = Duration::from_secs(self.clock.wall_secs().saturating_sub(held.wall));
            let idled = mono >= self.idle || wall >= self.idle;
            let slept = wall > mono + SLEEP_SKEW;
            if idled || slept {
                *state = None;
            }
        }
        state.is_some()
    }

    /// Whether the key is in memory (after applying the idle and sleep rules).
    pub fn is_unlocked(&self) -> bool {
        let mut state = self.lock_state();
        self.expire(&mut state)
    }

    /// Seconds until the idle timeout wipes the key, or `None` when locked.
    pub fn expires_in(&self) -> Option<Duration> {
        let mut state = self.lock_state();
        if !self.expire(&mut state) {
            return None;
        }
        let held = state.as_ref()?;
        let used = self.clock.monotonic().saturating_sub(held.mono);
        Some(self.idle.saturating_sub(used))
    }

    /// The supervised tick: wipes the key if it has expired.
    pub fn expire_if_due(&self) {
        let mut state = self.lock_state();
        self.expire(&mut state);
    }

    /// Wipes the key now. Idempotent.
    pub fn lock(&self) {
        *self.lock_state() = None;
    }

    /// Brings the key into memory, which is when the person is asked. Already
    /// unlocked is a success that does not ask again (and restarts the idle
    /// clock).
    pub fn unlock(&self, reason: &str, deadline: Duration) -> Result<()> {
        if self.with_key(|_| Ok(())).is_ok() {
            return Ok(());
        }
        // The dialog is awaited with no lock held.
        let key = self.open_master(reason, deadline)?;
        let mut state = self.lock_state();
        *state = Some(Unlocked {
            key,
            mono: self.clock.monotonic(),
            wall: self.clock.wall_secs(),
        });
        Ok(())
    }

    /// Explicitly unlocks (or initializes on first use) a `GPVK` v4 Argon2id
    /// passphrase-wrapped vault with a caller-supplied passphrase.
    pub fn unlock_with_passphrase(&self, passphrase: &[u8]) -> Result<()> {
        if passphrase.is_empty() {
            return Err(VaultError::PresenceRefused);
        }
        if self.with_key(|_| Ok(())).is_ok() {
            return Ok(());
        }
        #[cfg(all(target_os = "macos", not(test)))]
        {
            return Err(VaultError::PresenceUnavailable);
        }
        let key = self.open_or_create_v4_with_passphrase(passphrase)?;
        let mut state = self.lock_state();
        *state = Some(Unlocked {
            key,
            mono: self.clock.monotonic(),
            wall: self.clock.wall_secs(),
        });
        Ok(())
    }

    /// Runs `work` with the key, restarting the idle clock. [`VaultError::Locked`]
    /// when the key is not held.
    pub fn with_key<T>(&self, work: impl FnOnce(&[u8; 32]) -> Result<T>) -> Result<T> {
        let mut state = self.lock_state();
        if !self.expire(&mut state) {
            return Err(VaultError::Locked);
        }
        let held = state.as_mut().ok_or(VaultError::Locked)?;
        held.mono = self.clock.monotonic();
        held.wall = self.clock.wall_secs();
        work(&held.key)
    }

    fn open_or_create_v4_with_passphrase(&self, passphrase: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
        if let Some(bytes) = self.store.read_master()? {
            return self.unwrap_existing_v4(&bytes, passphrase);
        }
        let _creating = self
            .creating
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(bytes) = self.store.read_master()? {
            return self.unwrap_existing_v4(&bytes, passphrase);
        }
        let master = Zeroizing::new(format::random::<32>()?);
        #[cfg(test)]
        let params = format::Argon2Params::FAST_TEST;
        #[cfg(not(test))]
        let params = format::Argon2Params::DEFAULT;
        let bytes = format::wrap_master_v4(passphrase, &master, params)?;
        if self.store.create_master(&bytes)? {
            let wrap = format::parse_master_v4(&bytes)?;
            return format::unwrap_master_v4(&wrap, passphrase);
        }
        let winner = self.store.read_master()?.ok_or(VaultError::Unreadable)?;
        self.unwrap_existing_v4(&winner, passphrase)
    }

    fn unwrap_existing_v4(&self, bytes: &[u8], passphrase: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
        if bytes.len() >= 5 && bytes[4] == format::MASTER_VERSION {
            return Err(VaultError::KeyLost);
        }
        if bytes.len() >= 5 && bytes[4] == 3 {
            // Silent OS-keyring v3 format is retired and never unwrapped silently.
            return Err(VaultError::EarlierFormat);
        }
        let wrap = format::parse_master_v4(bytes)?;
        format::unwrap_master_v4(&wrap, passphrase)
    }

    fn prompt_passphrase(
        &self,
        reason: &str,
        deadline: Duration,
        creating: bool,
    ) -> Result<Zeroizing<String>> {
        let provider = self
            .passphrase
            .as_ref()
            .ok_or(VaultError::PresenceUnavailable)?;
        if !provider.available() {
            return Err(VaultError::PresenceUnavailable);
        }
        match provider.prompt(reason, creating, deadline) {
            PassphrasePrompt::Provided(pw) if !pw.is_empty() => Ok(pw),
            PassphrasePrompt::Provided(_) | PassphrasePrompt::Declined => {
                Err(VaultError::PresenceRefused)
            }
            PassphrasePrompt::Unavailable => Err(VaultError::PresenceUnavailable),
        }
    }

    /// The vault key: read from `master.gpk` through the OS presence provider
    /// (macOS Secure Enclave, Windows Hello / interactive DPAPI, Linux Polkit)
    /// or Argon2id passphrase fallback (`GPVK` v4), or made the first time.
    ///
    /// Legacy silent v3 files are never unwrapped via silent `secret-tool` or
    /// `CRYPTPROTECT_UI_FORBIDDEN` reads.
    fn open_master(&self, reason: &str, deadline: Duration) -> Result<Zeroizing<[u8; 32]>> {
        if let Some(bytes) = self.store.read_master()? {
            return self.unwrap_existing_master(&bytes, reason, deadline);
        }
        if self.enclave.supported() {
            let bytes = self.make_enclave_master()?;
            return self.unwrap_existing_master(&bytes, reason, deadline);
        }
        // OS presence provider is unavailable: fall back to Argon2id v4
        // passphrase prompt if configured (Windows/Linux headless fallback).
        if self.passphrase.as_ref().is_some_and(|p| p.available()) {
            let pw = self.prompt_passphrase(reason, deadline, true)?;
            return self.open_or_create_v4_with_passphrase(pw.as_bytes());
        }
        Err(VaultError::PresenceUnavailable)
    }

    fn unwrap_existing_master(
        &self,
        bytes: &[u8],
        reason: &str,
        deadline: Duration,
    ) -> Result<Zeroizing<[u8; 32]>> {
        if bytes.len() >= 5 && bytes[4] == format::MASTER_V4_VERSION {
            #[cfg(all(target_os = "macos", not(test)))]
            {
                // macOS Secure Enclave zero-fallback invariant.
                return Err(VaultError::PresenceUnavailable);
            }
            let wrap = format::parse_master_v4(bytes)?;
            let pw = self.prompt_passphrase(reason, deadline, false)?;
            return format::unwrap_master_v4(&wrap, pw.as_bytes());
        }
        if bytes.len() >= 5 && bytes[4] == 3 {
            // Never fall back to silent `secret-tool` or `CRYPTPROTECT_UI_FORBIDDEN` reads.
            #[cfg(target_os = "macos")]
            {
                return Err(VaultError::PresenceUnavailable);
            }
            #[cfg(not(target_os = "macos"))]
            {
                return Err(VaultError::EarlierFormat);
            }
        }
        let wrap = format::parse_master(bytes)?;
        let shared = match self
            .enclave
            .open(&wrap.blob, &wrap.ephemeral_public, reason, deadline)
        {
            Opened::Verified(shared) => shared,
            Opened::Declined => return Err(VaultError::PresenceRefused),
            Opened::Unavailable => return Err(VaultError::PresenceUnavailable),
            Opened::KeyInvalid => return Err(VaultError::KeyLost),
            Opened::Failed(why) => return Err(VaultError::KeyStore(why)),
        };
        format::unwrap_master(&wrap, &shared)
    }

    /// Creates and writes an enclave-wrapped `master.gpk` v2 if none exists.
    fn make_enclave_master(&self) -> Result<Vec<u8>> {
        let _creating = self
            .creating
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Another unlock may have written it while this one waited.
        if let Some(bytes) = self.store.read_master()? {
            return Ok(bytes);
        }
        let master = Zeroizing::new(format::random::<32>()?);
        let key = self.enclave.create()?;
        let sealed = self.enclave.seal_to(&key.public)?;
        let bytes = format::wrap_master(
            &key.blob,
            &key.public,
            &sealed.ephemeral,
            &sealed.shared,
            &master,
        )?;
        if self.store.create_master(&bytes)? {
            return Ok(bytes);
        }
        // Another process won the race; its file is the vault's.
        self.store.read_master()?.ok_or(VaultError::Unreadable)
    }

    /// Rotates `master.gpk` to a freshly generated 32-byte master key and
    /// re-seals every kept version across all repositories under the new key.
    pub fn rekey_master(&self, reason: &str, deadline: Duration) -> Result<()> {
        let _creating = self
            .creating
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let old_master = self.open_master(reason, deadline)?;
        let new_master = Zeroizing::new(format::random::<32>()?);

        let new_master_bytes = if self.enclave.supported() {
            let key = self.enclave.create()?;
            let sealed = self.enclave.seal_to(&key.public)?;
            format::wrap_master(
                &key.blob,
                &key.public,
                &sealed.ephemeral,
                &sealed.shared,
                &new_master,
            )?
        } else if self.passphrase.as_ref().is_some_and(|p| p.available()) {
            let pw = self.prompt_passphrase(reason, deadline, true)?;
            #[cfg(test)]
            let params = format::Argon2Params::FAST_TEST;
            #[cfg(not(test))]
            let params = format::Argon2Params::DEFAULT;
            format::wrap_master_v4(pw.as_bytes(), &new_master, params)?
        } else {
            return Err(VaultError::PresenceUnavailable);
        };

        let repos = self.store.repos()?;
        let mut resealed: Vec<(format::RepoId, format::FileId, u32, Vec<u8>)> = Vec::new();
        for repo in repos {
            for file in self.store.files(&repo)? {
                for meta in self.store.versions(&repo, &file)? {
                    let payload = self.store.read(&old_master, &repo, &file, meta.version)?;
                    let sealed = format::seal_file(
                        &new_master,
                        &repo,
                        &file,
                        meta.version,
                        meta.created_at,
                        &payload,
                    )?;
                    resealed.push((repo, file, meta.version, sealed));
                }
            }
        }
        for (repo, file, version, sealed) in resealed {
            self.store
                .write_sealed_version(&repo, &file, version, &sealed)?;
        }
        self.store.replace_master(&new_master_bytes)?;

        let mut state = self.lock_state();
        *state = Some(Unlocked {
            key: new_master,
            mono: self.clock.monotonic(),
            wall: self.clock.wall_secs(),
        });
        Ok(())
    }
}
