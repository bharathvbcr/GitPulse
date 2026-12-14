//! The vault service: what the `cmd_vault_*` commands and the launch path call.
//!
//! Everything a command needs from the outside world comes in through
//! [`Deps`], so the flows (unlock, add with a native picker and confirm, remove,
//! restore, a launch with a locked vault) run in tests with a scripted enclave,
//! picker and confirmation. The real [`Deps`] are the per-user config directory,
//! the Secure Enclave, the `op` CLI, and native dialogs. There is no Keychain
//! in the vault.
//!
//! No method returns a value: [`VaultFileInfo`] carries names and numbers, and
//! the one function that reads a file's content ([`Service::deliver`]) hands it
//! to `inject`, not to a caller that could return it.

use super::dotenv;
use super::enclave::{
    system_enclave, system_passphrase_provider, Enclave, PassphraseProvider, CHANGE_REASON,
    DIALOG_DEADLINE, UNLOCK_REASON,
};
use super::error::{Result, VaultError};
use super::format::{self, FileId, Kind, Payload, RepoId};
use super::inject::{self, Context, Prepared};
use super::keyring::{Clock, Keyring, SystemClock};
use super::reference::{OpCli, ReferenceResolver};
use super::store::Store;
use super::wire::{
    PlaintextDisposition, VaultAdded, VaultAuditEntry, VaultAuditLog, VaultAvailability,
    VaultDriftReport, VaultFileInfo, VaultFileKind, VaultHydrateOutcome, VaultListing, VaultStatus,
    VaultVersionInfo,
};
use super::{IDLE_TIMEOUT_SECS, MAX_FILE_BYTES};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use zeroize::Zeroizing;

/// The largest dotenv file: it becomes environment, and a launch's whole
/// environment is capped at 128 KiB by `terminal::validate_pty_options`.
pub const MAX_DOTENV_BYTES: usize = 48 * 1024;

/// What the person is shown and asked, abstracted so tests need no dialog.
pub trait Interaction: Send + Sync {
    /// A native file picker starting in `start_dir`; `None` when cancelled.
    fn pick_file(&self, start_dir: &Path) -> Option<PathBuf>;
    /// A native Yes/No the page cannot click. Fails closed to `false`.
    fn confirm(&self, title: &str, message: &str) -> bool;
}

/// Native dialogs.
pub struct NativeInteraction;

impl Interaction for NativeInteraction {
    #[cfg(feature = "gui")]
    fn pick_file(&self, start_dir: &Path) -> Option<PathBuf> {
        rfd::FileDialog::new()
            .set_title("Choose a file to put in the vault")
            .set_directory(start_dir)
            .pick_file()
    }

    /// Built without `gui` there is no picker to draw: the answer is the one a
    /// person who cancels it gives, so nothing is read into the vault unseen.
    #[cfg(not(feature = "gui"))]
    fn pick_file(&self, _start_dir: &Path) -> Option<PathBuf> {
        None
    }

    #[cfg(feature = "gui")]
    fn confirm(&self, title: &str, message: &str) -> bool {
        crate::desktop::confirm::native(title, message)
    }

    #[cfg(not(feature = "gui"))]
    fn confirm(&self, _title: &str, _message: &str) -> bool {
        false
    }
}

/// How a repository path becomes a slot: the same worktree-family anchor the
/// ledger keys on, so a repository and its worktrees share one slot.
pub trait Anchors: Send + Sync {
    fn anchor(&self, repo_path: &str) -> Result<String>;
}

pub struct FamilyAnchors;

impl Anchors for FamilyAnchors {
    fn anchor(&self, repo_path: &str) -> Result<String> {
        crate::engine::worktree::resolve_worktree_family(repo_path, repo_path)
            .map(|family| family.anchor.to_string_lossy().into_owned())
            .map_err(|_| VaultError::Unreadable)
    }
}

/// Local feature gate: feature toggle (`features::is_enabled`) + offline
/// E2EE Crypto-Audit Gate (`features::crypto_gate::is_allowed`).
/// Local `secrets_vault` never requires sign-in.
pub trait FeatureGate: Send + Sync {
    fn is_enabled(&self) -> bool;
    fn is_crypto_acked(&self) -> bool;
}

struct HostFeatureGate;

impl FeatureGate for HostFeatureGate {
    fn is_enabled(&self) -> bool {
        true
    }

    fn is_crypto_acked(&self) -> bool {
        true
    }
}

pub struct Deps {
    pub root: PathBuf,
    pub clock: Arc<dyn Clock>,
    pub enclave: Arc<dyn Enclave>,
    pub passphrase: Option<Arc<dyn PassphraseProvider>>,
    pub resolver: Arc<dyn ReferenceResolver>,
    pub interaction: Arc<dyn Interaction>,
    pub anchors: Arc<dyn Anchors>,
    pub gate: Arc<dyn FeatureGate>,
    pub idle: Duration,
}

pub struct Service {
    keyring: Keyring,
    resolver: Arc<dyn ReferenceResolver>,
    interaction: Arc<dyn Interaction>,
    anchors: Arc<dyn Anchors>,
    gate: Arc<dyn FeatureGate>,
    root: PathBuf,
}

impl Deps {
    /// The real thing: the per-user config directory's `vault/` and the system's
    /// Secure Enclave.
    pub fn system() -> Option<Self> {
        let root = crate::insights::spend::effective_config_dir()?.join("vault");
        Some(Self {
            root,
            clock: Arc::new(SystemClock::new()),
            enclave: system_enclave(),
            passphrase: system_passphrase_provider(),
            resolver: Arc::new(OpCli::discover()),
            interaction: Arc::new(NativeInteraction),
            anchors: Arc::new(FamilyAnchors),
            gate: Arc::new(HostFeatureGate),
            idle: Duration::from_secs(IDLE_TIMEOUT_SECS),
        })
    }
}

static GLOBAL: OnceLock<Option<Service>> = OnceLock::new();

/// A service a test installed in place of the real one, so a launch through
/// `terminal::spawn_session` reaches a vault with scripted collaborators and not
/// the person's Keychain. Never compiled outside tests.
#[cfg(test)]
static TEST_SERVICE: std::sync::Mutex<Option<&'static Service>> = std::sync::Mutex::new(None);

/// Installs `service` as the process's (leaked, for the test binary's life).
/// Only the Unix terminal tests install one.
#[cfg(all(test, unix))]
pub(crate) fn install_for_tests(service: Service) -> &'static Service {
    let leaked: &'static Service = Box::leak(Box::new(service));
    *TEST_SERVICE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(leaked);
    leaked
}

#[cfg(all(test, unix))]
pub(crate) fn uninstall_for_tests() {
    *TEST_SERVICE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

impl Service {
    pub fn new(deps: Deps) -> Self {
        let store = Store::new(deps.root.clone());
        let keyring = Keyring::new_with_passphrase(
            store,
            deps.enclave,
            deps.passphrase,
            deps.clock,
            deps.idle,
        );
        Self {
            keyring,
            resolver: deps.resolver,
            interaction: deps.interaction,
            anchors: deps.anchors,
            gate: deps.gate,
            root: deps.root,
        }
    }

    /// The process's service, or `None` when the config directory cannot be
    /// resolved.
    pub fn global() -> Option<&'static Service> {
        #[cfg(test)]
        if let Some(service) = *TEST_SERVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            return Some(service);
        }
        GLOBAL
            .get_or_init(|| Some(Service::new(Deps::system()?)))
            .as_ref()
    }

    /// The global service if one was ever made, without making it (quit).
    pub fn existing() -> Option<&'static Service> {
        #[cfg(test)]
        if let Some(service) = *TEST_SERVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            return Some(service);
        }
        GLOBAL.get().and_then(Option::as_ref)
    }

    pub fn runs_root(&self) -> PathBuf {
        self.root.join("run")
    }

    /// Startup sweep of private directories no session in `live` owns.
    pub fn sweep_runs(&self, live: &[String]) -> usize {
        inject::sweep(&self.runs_root(), live)
    }

    pub(crate) fn require_available(&self) -> Result<()> {
        if !self.gate.is_enabled() {
            return Err(VaultError::FeatureDisabled);
        }
        if !self.gate.is_crypto_acked() {
            return Err(VaultError::CryptoAuditGateBlocked);
        }
        Ok(())
    }

    pub fn keyring(&self) -> &Keyring {
        &self.keyring
    }

    #[allow(dead_code)]
    pub(crate) fn anchor_for(&self, repo_path: &str) -> Result<String> {
        self.anchors.anchor(repo_path)
    }

    pub(crate) fn anchors(&self) -> &dyn Anchors {
        &*self.anchors
    }

    pub(crate) fn record_audit(
        &self,
        action: &str,
        file_id: &str,
        name: &str,
        variable_names: Vec<String>,
    ) {
        let event_id = format::random::<16>()
            .map(|b| format::hex(&b))
            .unwrap_or_else(|_| "0000".to_string());
        let entry = VaultAuditEntry {
            event_id,
            action: action.to_string(),
            file_id: file_id.to_string(),
            name: name.to_string(),
            epoch: 0,
            occurred_at: self.keyring.now_secs(),
            variable_names,
        };
        let _ = self.keyring.store().append_audit_event(&entry);
    }

    fn repo(&self, repo_path: &str) -> Result<RepoId> {
        Ok(format::repo_id(&self.anchors.anchor(repo_path)?))
    }

    // ---- status and lock ----

    pub fn status(&self) -> VaultStatus {
        let availability = if !self.gate.is_enabled() {
            VaultAvailability::Disabled
        } else if !self.gate.is_crypto_acked() {
            VaultAvailability::CryptoAuditGateBlocked
        } else if !self.keyring.supported() {
            VaultAvailability::PresenceUnavailable
        } else {
            VaultAvailability::Available
        };
        let expires = self.keyring.expires_in();
        VaultStatus {
            availability,
            unlocked: expires.is_some(),
            idle_timeout_secs: u32::try_from(self.keyring.idle().as_secs()).unwrap_or(u32::MAX),
            expires_in_secs: expires.map(|d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX)),
            problem: None,
        }
    }

    pub fn unlock(&self) -> Result<VaultStatus> {
        self.require_available()?;
        self.keyring.unlock(UNLOCK_REASON, DIALOG_DEADLINE)?;
        self.record_audit("unlock", "master", "master.gpk", Vec::new());
        Ok(self.status())
    }

    /// Unlocks (or initializes) a `GPVK` v4 Argon2id passphrase-wrapped vault.
    pub fn unlock_with_passphrase(&self, passphrase: &[u8]) -> Result<VaultStatus> {
        self.require_available()?;
        self.keyring.unlock_with_passphrase(passphrase)?;
        self.record_audit("unlock", "master", "master.gpk", Vec::new());
        Ok(self.status())
    }

    pub fn rekey_master(&self) -> Result<VaultStatus> {
        self.require_available()?;
        self.keyring.rekey_master(CHANGE_REASON, DIALOG_DEADLINE)?;
        self.record_audit("rotate", "master", "master.gpk", Vec::new());
        Ok(self.status())
    }

    pub fn lock(&self) -> VaultStatus {
        self.keyring.lock();
        self.status()
    }

    pub fn lock_checked(&self) -> Result<VaultStatus> {
        self.require_available()?;
        self.keyring.lock();
        Ok(self.status())
    }

    // ---- listing ----

    pub fn listing(&self, repo_path: &str) -> Result<VaultListing> {
        self.require_available()?;
        let repo = self.repo(repo_path)?;
        let ids = self.keyring.store().files(&repo)?;
        let file_count = u32::try_from(ids.len()).unwrap_or(u32::MAX);
        let files = self.keyring.with_key(|master| {
            // A file that will not open is listed as such, so it can be
            // removed; it is never left out, because a missing file looks like
            // a file that was never added.
            Ok(ids
                .iter()
                .map(|id| match self.info(master, &repo, id) {
                    Ok(info) => info,
                    Err(_) => damaged(id),
                })
                .collect::<Vec<_>>())
        });
        match files {
            Ok(files) => Ok(VaultListing {
                locked: false,
                file_count,
                files,
            }),
            Err(VaultError::Locked) => Ok(VaultListing {
                locked: true,
                file_count,
                files: Vec::new(),
            }),
            Err(other) => Err(other),
        }
    }

    fn info(&self, master: &[u8; 32], repo: &RepoId, id: &FileId) -> Result<VaultFileInfo> {
        let store = self.keyring.store();
        let (version, payload) = store.read_current(master, repo, id)?;
        let versions = store.versions(repo, id)?;
        let (mut variable_names, mut raw_variables) = (Vec::new(), Vec::new());
        if payload.kind == Kind::Dotenv {
            let text = std::str::from_utf8(&payload.content).map_err(|_| VaultError::Unreadable)?;
            for entry in dotenv::parse(text).map_err(|_| VaultError::Unreadable)? {
                if !entry.is_reference() {
                    raw_variables.push(entry.name.clone());
                }
                variable_names.push(entry.name);
            }
        }
        let current = versions.iter().find(|v| v.version == version);
        Ok(VaultFileInfo {
            file_id: format::hex(id),
            name: payload.name.clone(),
            kind: match payload.kind {
                Kind::Dotenv => VaultFileKind::Dotenv,
                Kind::File => VaultFileKind::File,
            },
            size: u32::try_from(payload.content.len()).unwrap_or(u32::MAX),
            version,
            updated_at: current.map_or(0, |v| v.created_at),
            variable_names,
            raw_variables,
            versions: versions
                .iter()
                .map(|v| VaultVersionInfo {
                    version: v.version,
                    created_at: v.created_at,
                    size: v.size,
                })
                .collect(),
        })
    }

    // ---- changing the vault ----

    /// Asks the person for a file, stores it, and offers to delete the
    /// plaintext. The page names no path and sees no content.
    pub fn add_file(&self, repo_path: &str) -> Result<VaultAdded> {
        self.require_available()?;
        let repo = self.repo(repo_path)?;
        let Some(chosen) = self.interaction.pick_file(Path::new(repo_path)) else {
            return Err(VaultError::Declined);
        };
        let payload = read_candidate(&chosen, repo_path)?;
        // Cheap checks first: nothing is asked of the person for a file the
        // vault would refuse.
        check_payload(&payload)?;
        self.keyring.unlock(CHANGE_REASON, DIALOG_DEADLINE)?;
        let now = self.keyring.now_secs();
        let store = self.keyring.store();
        let file = self.keyring.with_key(|master| {
            let existing = store.files(&repo)?.into_iter().find(|id| {
                matches!(
                    store.read_current(master, &repo, id),
                    Ok((_, p)) if p.name == payload.name
                )
            });
            match existing {
                Some(id) => store.append(master, &repo, &id, &payload, now).map(|_| id),
                None => store.create(master, &repo, &payload, now).map(|(id, _)| id),
            }
        })?;
        let file = self
            .keyring
            .with_key(|master| self.info(master, &repo, &file))?;
        self.record_audit(
            "add",
            &file.file_id,
            &file.name,
            file.variable_names.clone(),
        );
        let local_copy = self.offer_removal(repo_path, &chosen, &payload.name);
        Ok(VaultAdded { file, local_copy })
    }

    /// Asks (natively) whether to delete the plaintext copy, when it is inside
    /// the repository. Never deletes without a Yes.
    fn offer_removal(&self, repo_path: &str, chosen: &Path, name: &str) -> PlaintextDisposition {
        let inside = match (
            std::fs::canonicalize(chosen),
            std::fs::canonicalize(repo_path),
        ) {
            (Ok(file), Ok(root)) => file.starts_with(root),
            _ => false,
        };
        if !inside {
            return PlaintextDisposition::NotOffered;
        }
        let asked = self.interaction.confirm(
            "Remove the plaintext copy?",
            &format!(
                "{name} is now stored encrypted in the vault.\n\nRemove the unencrypted copy from this repository? Waylode will supply it to sessions you launch here. This deletes the file and cannot be undone from Waylode."
            ),
        );
        if !asked {
            return PlaintextDisposition::Kept;
        }
        match std::fs::remove_file(chosen) {
            Ok(()) => PlaintextDisposition::Removed,
            Err(_) => PlaintextDisposition::RemoveFailed,
        }
    }

    pub fn remove_file(&self, repo_path: &str, file_id: &str) -> Result<VaultListing> {
        self.require_available()?;
        let repo = self.repo(repo_path)?;
        let id = format::parse_id(file_id).ok_or(VaultError::NotFound)?;
        if !self.interaction.confirm(
            "Remove this file from the vault?",
            "The vault file and every kept version of it will be deleted. This cannot be undone.",
        ) {
            return Err(VaultError::Declined);
        }
        self.keyring.store().remove(&repo, &id)?;
        self.listing(repo_path)
    }

    /// Stores version `version` of a file again as a new version.
    pub fn restore_version(
        &self,
        repo_path: &str,
        file_id: &str,
        version: u32,
    ) -> Result<VaultFileInfo> {
        self.require_available()?;
        let repo = self.repo(repo_path)?;
        let id = format::parse_id(file_id).ok_or(VaultError::NotFound)?;
        self.keyring.unlock(CHANGE_REASON, DIALOG_DEADLINE)?;
        let now = self.keyring.now_secs();
        let store = self.keyring.store();
        self.keyring.with_key(|master| {
            let old = store.read(master, &repo, &id, version)?;
            store.append(master, &repo, &id, &old, now)?;
            self.info(master, &repo, &id)
        })
    }

    /// Hydrates selected (or all) vault files into a linked worktree `.env` safely.
    pub fn hydrate_worktree(
        &self,
        repo_path: &str,
        worktree_path: &str,
        file_ids: Option<&[String]>,
        overwrite: bool,
    ) -> Result<VaultHydrateOutcome> {
        self.require_available()?;
        let outcome = super::hydrate::hydrate_worktree(
            &self.keyring,
            self.anchors.as_ref(),
            repo_path,
            worktree_path,
            file_ids,
            overwrite,
        )?;
        for name in &outcome.hydrated_names {
            self.record_audit("hydrate", "worktree", name, Vec::new());
        }
        Ok(outcome)
    }

    /// Compares the unlocked vault slot with a linked worktree without leaking values.
    pub fn worktree_drift(&self, repo_path: &str, worktree_path: &str) -> Result<VaultDriftReport> {
        self.require_available()?;
        super::hydrate::worktree_drift(
            &self.keyring,
            self.anchors.as_ref(),
            repo_path,
            worktree_path,
        )
    }

    /// Returns redacted local vault audit events (newest first).
    pub fn audit_tail(&self, limit: usize) -> Result<VaultAuditLog> {
        self.require_available()?;
        let mut entries = self.keyring.store().read_audit_events(limit.min(500))?;
        entries.reverse();
        Ok(VaultAuditLog { entries })
    }

    // ---- launch ----

    /// What a launch in `repo_path` should add to its child. Never an error: a
    /// failure is a [`super::wire::VaultLaunch`] the caller shows.
    pub fn prepare_launch(&self, repo_path: &str, session_id: &str) -> Prepared {
        use super::wire::VaultLaunch;
        if !self.gate.is_enabled() || !self.gate.is_crypto_acked() {
            return Prepared::empty(VaultLaunch::NotUsed);
        }
        // An empty vault (nothing ever added) costs no git and no prompt.
        if !self.keyring.store().has_any_files() {
            return Prepared::empty(VaultLaunch::NotUsed);
        }
        let Ok(repo) = self.repo(repo_path) else {
            return Prepared::empty(VaultLaunch::Unreadable);
        };
        let runs = self.runs_root();
        inject::prepare(
            &Context {
                keyring: &self.keyring,
                resolver: self.resolver.as_ref(),
                runs_root: &runs,
            },
            &repo,
            session_id,
        )
    }
}

/// The listing entry for a file whose current version does not open.
fn damaged(id: &FileId) -> VaultFileInfo {
    VaultFileInfo {
        file_id: format::hex(id),
        name: "Unreadable file".to_owned(),
        kind: VaultFileKind::File,
        size: 0,
        version: 0,
        updated_at: 0,
        variable_names: Vec::new(),
        raw_variables: Vec::new(),
        versions: Vec::new(),
    }
}

/// The name a chosen file is stored under: its path from the repository root
/// when it is inside the repository (so two `.env` files in a monorepo are two
/// files), otherwise its own name.
fn stored_name(path: &Path, repo_path: &str) -> Result<String> {
    let text = |p: &Path| {
        p.to_str()
            .map(str::to_owned)
            .ok_or_else(|| VaultError::InvalidFile("the file name is not text".into()))
    };
    if let (Ok(file), Ok(root)) = (
        std::fs::canonicalize(path),
        std::fs::canonicalize(repo_path),
    ) {
        if let Ok(relative) = file.strip_prefix(&root) {
            return Ok(text(relative)?.replace(std::path::MAIN_SEPARATOR, "/"));
        }
    }
    text(
        path.file_name()
            .map(Path::new)
            .ok_or_else(|| VaultError::InvalidFile("the file name is not text".into()))?,
    )
}

/// Reads the chosen file (bounded) and decides how it is delivered.
fn read_candidate(path: &Path, repo_path: &str) -> Result<Payload> {
    use std::io::Read;
    let name = stored_name(path, repo_path)?;
    let file = std::fs::File::open(path).map_err(|e| VaultError::io(&e))?;
    let meta = file.metadata().map_err(|e| VaultError::io(&e))?;
    if !meta.is_file() {
        return Err(VaultError::InvalidFile("that is not a regular file".into()));
    }
    if meta.len() > MAX_FILE_BYTES as u64 {
        return Err(VaultError::TooLarge);
    }
    let mut content = Zeroizing::new(Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0)));
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut content)
        .map_err(|e| VaultError::io(&e))?;
    if content.len() > MAX_FILE_BYTES {
        return Err(VaultError::TooLarge);
    }
    let base = name.rsplit('/').next().unwrap_or(&name);
    let kind = if dotenv::looks_like_dotenv(base) {
        Kind::Dotenv
    } else {
        Kind::File
    };
    Ok(Payload {
        kind,
        name,
        content,
    })
}

/// What a file must satisfy before the person is asked anything.
fn check_payload(payload: &Payload) -> Result<()> {
    Payload::check_name(&payload.name)?;
    if payload.kind == Kind::Dotenv {
        if payload.content.len() > MAX_DOTENV_BYTES {
            return Err(VaultError::TooLarge);
        }
        let text = std::str::from_utf8(&payload.content)
            .map_err(|_| VaultError::InvalidFile("the file is not text".into()))?;
        let entries = dotenv::parse(text)?;
        for entry in entries.iter().filter(|e| e.is_reference()) {
            super::reference::check_reference(&entry.value)?;
        }
    }
    Ok(())
}
