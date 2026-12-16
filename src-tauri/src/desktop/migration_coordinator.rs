//! Unified, journaled startup migration transaction coordinator.
//!
//! Replaces scattered per-module migration constants with one declarative
//! contract (`contracts/identity-migration.json`) and executes ordered,
//! resumable, non-destructive migration phases:
//!
//! 1. `webview_stores` — WebView origin data (`identity_migration.rs`)
//! 2. `profile_directory` — `tools.json` and WAL-safe `VACUUM INTO` for
//!    `workbench.sqlite` across `Waylode-Labs` -> `GitPulse-Labs` -> `GitPulse`
//! 3. `core_keychain` — Core keychain aliases (`dev.vbcr.waylode.*` from
//!    `com.gitpulse.desktop.*` and legacy Labs services) with verified canonical
//!    readback before any legacy entry is deleted
//! 4. `extension_post_profile` — Edition-specific post-profile hook
//!    ([`MigrationExtension`]), no-op in Primary and implemented strictly in
//!    `GitPulse-labs` for `task-sidecar.sqlite` and Labs connector/account/vault
//!    keychain items.
//!
//! # Privacy & Logging Invariant
//!
//! `.waylode-migration-journal.json` and all coordinator log lines contain ZERO
//! PII or secret material: no usernames, home-directory paths, file paths,
//! emails, tokens, or secret payloads. Only schema version, coarse phase IDs,
//! RFC3339 UTC timestamps, coarse status enums, and sanitized error categories
//! are ever recorded.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

/// Raw embedded `contracts/identity-migration.json` contract.
pub const EMBEDDED_IDENTITY_MANIFEST_JSON: &str =
    include_str!("../../../contracts/identity-migration.json");

/// Journal filename persisted inside the target profile directory's parent or
/// target profile directory via atomic write.
pub const JOURNAL_FILENAME: &str = ".waylode-migration-journal.json";

/// Current phase journal schema version.
pub const JOURNAL_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Deserialize)]
pub struct IdentityMigrationManifest {
    pub schema_version: u32,
    pub canonical: CanonicalIdentity,
    pub legacy_bundle_identifiers: Vec<String>,
    pub legacy_config_dirs: Vec<LegacyConfigDirSpec>,
    pub keychain: KeychainManifest,
    pub url_schemes: UrlSchemesManifest,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CanonicalIdentity {
    pub product_name: String,
    pub main_binary_name: String,
    pub bundle_identifier: String,
    pub config_dir: PlatformDirNames,
    pub cloud_relay_url: String,
    pub legacy_cloud_relay_urls: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlatformDirNames {
    pub macos: String,
    pub windows: String,
    pub linux: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LegacyConfigDirSpec {
    pub id: String,
    pub macos: String,
    pub windows: String,
    pub linux: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KeychainAliasSpec {
    pub canonical: String,
    pub legacy: Vec<String>,
    #[serde(default)]
    pub account: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KeychainManifest {
    pub access_groups: KeychainAliasSpec,
    pub trust_anchor_services: KeychainAliasSpec,
    pub claude_api_key: KeychainAliasSpec,
    pub claude_setup_token: KeychainAliasSpec,
    pub forge_and_tracker_aliases: BTreeMap<String, KeychainAliasSpec>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UrlSchemesManifest {
    pub canonical: String,
    pub legacy: Vec<String>,
    pub all: Vec<String>,
}

impl IdentityMigrationManifest {
    /// Parses the compile-time embedded `contracts/identity-migration.json`.
    pub fn embedded() -> Result<Self, String> {
        let parsed: Self = serde_json::from_str(EMBEDDED_IDENTITY_MANIFEST_JSON)
            .map_err(|_| "embedded_manifest_invalid".to_string())?;
        if parsed.schema_version != 1 {
            return Err("embedded_manifest_unsupported_version".to_string());
        }
        Ok(parsed)
    }
}

/// Ordered migration phases tracked in `.waylode-migration-journal.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationPhaseId {
    WebviewStores,
    ProfileDirectory,
    CoreKeychain,
    ExtensionPostProfile,
}

impl MigrationPhaseId {
    pub const ALL_ORDERED: [Self; 4] = [
        Self::WebviewStores,
        Self::ProfileDirectory,
        Self::CoreKeychain,
        Self::ExtensionPostProfile,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::WebviewStores => "webview_stores",
            Self::ProfileDirectory => "profile_directory",
            Self::CoreKeychain => "core_keychain",
            Self::ExtensionPostProfile => "extension_post_profile",
        }
    }
}

/// Coarse status recorded in `.waylode-migration-journal.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhaseStatus {
    Pending,
    Completed,
    RolledBack,
}

/// Single phase entry in `.waylode-migration-journal.json`.
///
/// Intentionally contains zero paths, usernames, emails, or secret values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseJournalEntry {
    pub id: MigrationPhaseId,
    pub status: PhaseStatus,
    pub updated_at_utc: String,
}

/// Minimal PII-free phase journal persisted atomically as `.waylode-migration-journal.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationJournal {
    pub schema_version: u32,
    pub phases: Vec<PhaseJournalEntry>,
}

impl MigrationJournal {
    pub fn new_pending(now_utc: &str) -> Self {
        Self {
            schema_version: JOURNAL_SCHEMA_VERSION,
            phases: MigrationPhaseId::ALL_ORDERED
                .into_iter()
                .map(|id| PhaseJournalEntry {
                    id,
                    status: PhaseStatus::Pending,
                    updated_at_utc: now_utc.to_string(),
                })
                .collect(),
        }
    }

    pub fn status(&self, phase: MigrationPhaseId) -> PhaseStatus {
        self.phases
            .iter()
            .find(|p| p.id == phase)
            .map(|p| p.status)
            .unwrap_or(PhaseStatus::Pending)
    }

    pub fn set_status(&mut self, phase: MigrationPhaseId, status: PhaseStatus, now_utc: &str) {
        if let Some(entry) = self.phases.iter_mut().find(|p| p.id == phase) {
            entry.status = status;
            entry.updated_at_utc = now_utc.to_string();
        } else {
            self.phases.push(PhaseJournalEntry {
                id: phase,
                status,
                updated_at_utc: now_utc.to_string(),
            });
        }
    }

    pub fn load_or_default(path: &Path) -> Self {
        let now = utc_now_rfc3339();
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::new_pending(&now);
        };
        match serde_json::from_str::<Self>(&raw) {
            Ok(mut journal) if journal.schema_version == JOURNAL_SCHEMA_VERSION => {
                for id in MigrationPhaseId::ALL_ORDERED {
                    if !journal.phases.iter().any(|p| p.id == id) {
                        journal.phases.push(PhaseJournalEntry {
                            id,
                            status: PhaseStatus::Pending,
                            updated_at_utc: now.clone(),
                        });
                    }
                }
                journal
            }
            _ => Self::new_pending(&now),
        }
    }

    pub fn persist_atomic(&self, path: &Path) -> Result<(), MigrationError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|_| MigrationError::IoError)?;
        }
        let bytes = serde_json::to_vec_pretty(self).map_err(|_| MigrationError::IoError)?;
        devmap_query::write_atomic(path, &bytes)
            .map(|_| ())
            .map_err(|_| MigrationError::IoError)
    }
}

/// Coarse, PII-free error categories returned by migration phases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationError {
    ManifestInvalid,
    BlockedByLiveProcess,
    IoError,
    KeychainReadError,
    KeychainWriteError,
    KeychainReadbackMismatch,
    ExtensionFailed,
}

impl MigrationError {
    pub fn code(self) -> &'static str {
        match self {
            Self::ManifestInvalid => "manifest_invalid",
            Self::BlockedByLiveProcess => "blocked_by_live_process",
            Self::IoError => "io_error",
            Self::KeychainReadError => "keychain_read_error",
            Self::KeychainWriteError => "keychain_write_error",
            Self::KeychainReadbackMismatch => "keychain_readback_mismatch",
            Self::ExtensionFailed => "extension_failed",
        }
    }
}

impl std::fmt::Display for MigrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for MigrationError {}

/// Formats current UTC time as `YYYY-MM-DDTHH:MM:SSZ` without extra crate dependencies.
pub fn utc_now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format_unix_utc(secs)
}

fn format_unix_utc(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil_from_days algorithm (Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Abstract keychain store for non-destructive read/write/verify/delete migration.
///
/// Legacy entries MUST ONLY be deleted after a canonical write succeeds AND a
/// subsequent canonical readback matches byte-for-byte.
pub trait KeychainMigrationStore: Send + Sync {
    fn read(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<String>>, MigrationError>;
    fn write(&self, service: &str, account: &str, secret: &str) -> Result<(), MigrationError>;
    fn delete(&self, service: &str, account: &str) -> Result<(), MigrationError>;
}

/// Production OS keychain adapter backed by `github::forge::keychain` non-interactive helpers.
#[derive(Debug, Default, Clone, Copy)]
pub struct OsKeychainMigrationStore;

impl KeychainMigrationStore for OsKeychainMigrationStore {
    fn read(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<String>>, MigrationError> {
        crate::github::forge::keychain::load_non_interactive_strict(service, account)
            .map_err(|_| MigrationError::KeychainReadError)
    }

    fn write(&self, service: &str, account: &str, secret: &str) -> Result<(), MigrationError> {
        crate::github::forge::keychain::store_non_interactive(service, account, secret)
            .map_err(|_| MigrationError::KeychainWriteError)
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), MigrationError> {
        crate::github::forge::keychain::delete_non_interactive(service, account)
            .map_err(|_| MigrationError::KeychainWriteError)
    }
}

/// Migrates one logical keychain entry from ordered `legacy_services` to
/// `canonical_service` for `account`.
///
/// Guarantee: legacy entries are NEVER deleted unless `store.write` succeeds
/// AND `store.read(canonical_service, account)` returns the exact written secret.
pub fn migrate_keychain_item_verified(
    store: &dyn KeychainMigrationStore,
    canonical_service: &str,
    legacy_services: &[String],
    account: &str,
) -> Result<bool, MigrationError> {
    if let Some(existing) = store.read(canonical_service, account)? {
        if !existing.trim().is_empty() {
            return Ok(false);
        }
    }

    for legacy in legacy_services {
        if legacy == canonical_service {
            continue;
        }
        let Some(secret) = store.read(legacy, account)? else {
            continue;
        };
        if secret.trim().is_empty() {
            continue;
        }

        store.write(canonical_service, account, &secret)?;
        let verified = store.read(canonical_service, account)?;
        let matches = verified
            .as_ref()
            .is_some_and(|readback| readback.as_str() == secret.as_str());
        if !matches {
            // Roll back the unverified canonical entry so a subsequent retry
            // can cleanly re-migrate from the intact legacy entry.
            let _ = store.delete(canonical_service, account);
            return Err(MigrationError::KeychainReadbackMismatch);
        }

        // Only delete legacy entry after verified canonical readback.
        store.delete(legacy, account)?;
        return Ok(true);
    }

    Ok(false)
}

/// Context passed to [`MigrationExtension`] after core profile migration completes.
pub struct MigrationExtensionContext<'a> {
    pub target_profile_dir: &'a Path,
    pub legacy_profile_dirs: &'a [PathBuf],
    pub manifest: &'a IdentityMigrationManifest,
    pub keychain: &'a dyn KeychainMigrationStore,
}

/// Small extension trait defined in Primary so `GitPulse-labs` can register
/// Labs-only post-profile migration steps (`task-sidecar.sqlite` and Labs
/// connector/account/vault keychain services) strictly inside Labs.
pub trait MigrationExtension: Send + Sync {
    /// Runs edition-specific post-profile migration steps. Returns the count of
    /// migrated items on success.
    fn run_post_profile(
        &self,
        ctx: &MigrationExtensionContext<'_>,
    ) -> Result<usize, MigrationError>;

    /// Rolls back edition-specific staged changes if `run_post_profile` fails.
    fn rollback_post_profile(
        &self,
        _ctx: &MigrationExtensionContext<'_>,
    ) -> Result<(), MigrationError> {
        Ok(())
    }
}

/// Default no-op extension used by Waylode Primary.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopMigrationExtension;

impl MigrationExtension for NoopMigrationExtension {
    fn run_post_profile(
        &self,
        _ctx: &MigrationExtensionContext<'_>,
    ) -> Result<usize, MigrationError> {
        Ok(0)
    }
}

/// Platform-agnostic paths configuring a [`MigrationCoordinator`] run.
#[derive(Debug, Clone)]
pub struct MigrationPaths {
    pub journal_path: PathBuf,
    pub target_profile_dir: PathBuf,
    pub legacy_profile_dirs: Vec<PathBuf>,
    pub webview_root: WebviewMigrationRoot,
}

/// Platform WebView root configuration for `webview_stores` phase.
#[derive(Debug, Clone)]
pub enum WebviewMigrationRoot {
    MacOs {
        home: PathBuf,
    },
    Windows {
        local_app_data: PathBuf,
    },
    Linux {
        xdg_data_home: PathBuf,
        xdg_cache_home: PathBuf,
    },
}

/// Core keychain accounts scanned during `core_keychain` phase.
#[derive(Debug, Clone)]
pub struct CoreKeychainItemSpec {
    pub canonical_service: String,
    pub legacy_services: Vec<String>,
    pub account: String,
}

/// Coarse, PII-free summary of a coordinator execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinatorReport {
    pub webview_files: usize,
    pub profile_files: usize,
    pub core_keychain_migrated: usize,
    pub extension_migrated: usize,
    pub journal: MigrationJournal,
}

/// Optional fault-injection hooks for deterministic rollback testing.
#[derive(Debug, Default, Clone, Copy)]
pub struct FaultInjection {
    pub fail_after_webview_stage: bool,
    pub fail_after_profile_stage: bool,
    pub fail_extension: bool,
}

type LogSink<'a> = Box<dyn Fn(&str) + Send + Sync + 'a>;

/// Unified journaled startup migration coordinator.
pub struct MigrationCoordinator<'a> {
    manifest: IdentityMigrationManifest,
    paths: MigrationPaths,
    keychain: &'a dyn KeychainMigrationStore,
    extension: &'a dyn MigrationExtension,
    core_keychain_items: Vec<CoreKeychainItemSpec>,
    fault: FaultInjection,
    log_sink: Option<LogSink<'a>>,
}

impl<'a> MigrationCoordinator<'a> {
    pub fn new(
        manifest: IdentityMigrationManifest,
        paths: MigrationPaths,
        keychain: &'a dyn KeychainMigrationStore,
        extension: &'a dyn MigrationExtension,
    ) -> Self {
        let core_keychain_items = default_core_keychain_items(&manifest);
        Self {
            manifest,
            paths,
            keychain,
            extension,
            core_keychain_items,
            fault: FaultInjection::default(),
            log_sink: None,
        }
    }

    pub fn with_core_keychain_items(mut self, items: Vec<CoreKeychainItemSpec>) -> Self {
        self.core_keychain_items = items;
        self
    }

    pub fn with_fault_injection(mut self, fault: FaultInjection) -> Self {
        self.fault = fault;
        self
    }

    pub fn with_log_sink<F>(mut self, sink: F) -> Self
    where
        F: Fn(&str) + Send + Sync + 'a,
    {
        self.log_sink = Some(Box::new(sink));
        self
    }

    fn emit_log(&self, line: &str) {
        log::info!(target: "migration", "{line}");
        if let Some(sink) = &self.log_sink {
            sink(line);
        }
    }

    /// Executes all unfinished migration phases in strict order, updating
    /// `.waylode-migration-journal.json` atomically after each transition.
    pub fn run(&self) -> Result<CoordinatorReport, MigrationError> {
        let mut journal = MigrationJournal::load_or_default(&self.paths.journal_path);
        let mut report = CoordinatorReport {
            webview_files: 0,
            profile_files: 0,
            core_keychain_migrated: 0,
            extension_migrated: 0,
            journal: journal.clone(),
        };

        // Phase 1: WebView stores
        if journal.status(MigrationPhaseId::WebviewStores) != PhaseStatus::Completed {
            self.emit_log("phase=webview_stores event=start");
            match self.run_webview_phase() {
                Ok(files) => {
                    report.webview_files = files;
                    journal.set_status(
                        MigrationPhaseId::WebviewStores,
                        PhaseStatus::Completed,
                        &utc_now_rfc3339(),
                    );
                    journal.persist_atomic(&self.paths.journal_path)?;
                    self.emit_log(&format!(
                        "phase=webview_stores event=completed files={files}"
                    ));
                }
                Err(err) => {
                    self.rollback_webview_backup();
                    journal.set_status(
                        MigrationPhaseId::WebviewStores,
                        PhaseStatus::RolledBack,
                        &utc_now_rfc3339(),
                    );
                    let _ = journal.persist_atomic(&self.paths.journal_path);
                    self.emit_log(&format!(
                        "phase=webview_stores event=rolled_back reason={}",
                        err.code()
                    ));
                    return Err(err);
                }
            }
        }

        // Phase 2: Profile directory (`tools.json`, WAL-safe `VACUUM INTO` for `workbench.sqlite`)
        if journal.status(MigrationPhaseId::ProfileDirectory) != PhaseStatus::Completed {
            self.emit_log("phase=profile_directory event=start");
            match self.run_profile_phase() {
                Ok(files) => {
                    report.profile_files = files;
                    journal.set_status(
                        MigrationPhaseId::ProfileDirectory,
                        PhaseStatus::Completed,
                        &utc_now_rfc3339(),
                    );
                    journal.persist_atomic(&self.paths.journal_path)?;
                    self.emit_log(&format!(
                        "phase=profile_directory event=completed files={files}"
                    ));
                }
                Err(err) => {
                    self.rollback_profile_backup();
                    journal.set_status(
                        MigrationPhaseId::ProfileDirectory,
                        PhaseStatus::RolledBack,
                        &utc_now_rfc3339(),
                    );
                    let _ = journal.persist_atomic(&self.paths.journal_path);
                    self.emit_log(&format!(
                        "phase=profile_directory event=rolled_back reason={}",
                        err.code()
                    ));
                    return Err(err);
                }
            }
        }

        // Phase 3: Core keychain items (verified canonical readback before legacy deletion)
        if journal.status(MigrationPhaseId::CoreKeychain) != PhaseStatus::Completed {
            self.emit_log("phase=core_keychain event=start");
            match self.run_core_keychain_phase() {
                Ok(count) => {
                    report.core_keychain_migrated = count;
                    journal.set_status(
                        MigrationPhaseId::CoreKeychain,
                        PhaseStatus::Completed,
                        &utc_now_rfc3339(),
                    );
                    journal.persist_atomic(&self.paths.journal_path)?;
                    self.emit_log(&format!(
                        "phase=core_keychain event=completed migrated={count}"
                    ));
                }
                Err(err) => {
                    journal.set_status(
                        MigrationPhaseId::CoreKeychain,
                        PhaseStatus::RolledBack,
                        &utc_now_rfc3339(),
                    );
                    let _ = journal.persist_atomic(&self.paths.journal_path);
                    self.emit_log(&format!(
                        "phase=core_keychain event=rolled_back reason={}",
                        err.code()
                    ));
                    return Err(err);
                }
            }
        }

        // Phase 4: Edition-specific post-profile extension (no-op in Primary; Labs implements)
        if journal.status(MigrationPhaseId::ExtensionPostProfile) != PhaseStatus::Completed {
            self.emit_log("phase=extension_post_profile event=start");
            let ctx = MigrationExtensionContext {
                target_profile_dir: &self.paths.target_profile_dir,
                legacy_profile_dirs: &self.paths.legacy_profile_dirs,
                manifest: &self.manifest,
                keychain: self.keychain,
            };
            let ext_res = if self.fault.fail_extension {
                Err(MigrationError::ExtensionFailed)
            } else {
                self.extension.run_post_profile(&ctx)
            };
            match ext_res {
                Ok(count) => {
                    report.extension_migrated = count;
                    journal.set_status(
                        MigrationPhaseId::ExtensionPostProfile,
                        PhaseStatus::Completed,
                        &utc_now_rfc3339(),
                    );
                    journal.persist_atomic(&self.paths.journal_path)?;
                    self.emit_log(&format!(
                        "phase=extension_post_profile event=completed migrated={count}"
                    ));
                }
                Err(err) => {
                    let _ = self.extension.rollback_post_profile(&ctx);
                    journal.set_status(
                        MigrationPhaseId::ExtensionPostProfile,
                        PhaseStatus::RolledBack,
                        &utc_now_rfc3339(),
                    );
                    let _ = journal.persist_atomic(&self.paths.journal_path);
                    self.emit_log(&format!(
                        "phase=extension_post_profile event=rolled_back reason={}",
                        err.code()
                    ));
                    return Err(err);
                }
            }
        }

        report.journal = journal;
        Ok(report)
    }

    fn run_webview_phase(&self) -> Result<usize, MigrationError> {
        let legacy_refs: Vec<&str> = self
            .manifest
            .legacy_bundle_identifiers
            .iter()
            .map(String::as_str)
            .collect();
        let target_id = &self.manifest.canonical.bundle_identifier;

        if self.fault.fail_after_webview_stage {
            // Simulate a mid-migration swap failure leaving `.pre-migrate-backup`.
            let target_dir = self.primary_webview_target_dir();
            if let Some(parent) = target_dir.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if target_dir.exists() {
                let backup = backup_dir_for(&target_dir)?;
                let _ = fs::remove_dir_all(&backup);
                fs::rename(&target_dir, &backup).map_err(|_| MigrationError::IoError)?;
            }
            return Err(MigrationError::IoError);
        }

        let outcome = match &self.paths.webview_root {
            WebviewMigrationRoot::MacOs { home } => {
                crate::desktop::identity_migration::migrate_macos_stores(
                    home,
                    &legacy_refs,
                    target_id,
                )
            }
            WebviewMigrationRoot::Windows { local_app_data } => {
                crate::desktop::identity_migration::migrate_windows_stores(
                    local_app_data,
                    &legacy_refs,
                    target_id,
                )
            }
            WebviewMigrationRoot::Linux {
                xdg_data_home,
                xdg_cache_home,
            } => crate::desktop::identity_migration::migrate_linux_stores(
                xdg_data_home,
                xdg_cache_home,
                &legacy_refs,
                target_id,
            ),
        }
        .map_err(|_| MigrationError::IoError)?;

        match outcome {
            crate::desktop::identity_migration::Outcome::Copied { files, .. } => Ok(files),
            crate::desktop::identity_migration::Outcome::NothingToMigrate
            | crate::desktop::identity_migration::Outcome::NewStoreInUse => Ok(0),
            crate::desktop::identity_migration::Outcome::BlockedByLiveProcess(_) => {
                Err(MigrationError::BlockedByLiveProcess)
            }
        }
    }

    fn run_profile_phase(&self) -> Result<usize, MigrationError> {
        // Always recover any interrupted `.pre-migrate-backup` before migrating.
        recover_backup_if_needed(&self.paths.target_profile_dir)?;

        if self.fault.fail_after_profile_stage {
            let target = &self.paths.target_profile_dir;
            let backup = backup_dir_for(target)?;
            if target.exists() {
                let _ = fs::remove_dir_all(&backup);
                fs::rename(target, &backup).map_err(|_| MigrationError::IoError)?;
            }
            // Leave a partial staged directory at `target` to verify rollback removes it and restores backup.
            fs::create_dir_all(target).map_err(|_| MigrationError::IoError)?;
            fs::write(target.join(".partial-staged"), b"incomplete")
                .map_err(|_| MigrationError::IoError)?;
            return Err(MigrationError::IoError);
        }

        let outcome = crate::tool_config::migrate_profile_from_candidates(
            &self.paths.legacy_profile_dirs,
            &self.paths.target_profile_dir,
        )
        .map_err(|_| MigrationError::IoError)?;

        match outcome {
            crate::tool_config::ProfileMigrationOutcome::Copied { files } => Ok(files),
            crate::tool_config::ProfileMigrationOutcome::NothingToMigrate
            | crate::tool_config::ProfileMigrationOutcome::TargetAlreadyExists => Ok(0),
            crate::tool_config::ProfileMigrationOutcome::BlockedByLiveProcess(_) => {
                Err(MigrationError::BlockedByLiveProcess)
            }
        }
    }

    fn run_core_keychain_phase(&self) -> Result<usize, MigrationError> {
        let mut migrated = 0usize;
        for item in &self.core_keychain_items {
            if migrate_keychain_item_verified(
                self.keychain,
                &item.canonical_service,
                &item.legacy_services,
                &item.account,
            )? {
                migrated += 1;
            }
        }
        Ok(migrated)
    }

    fn primary_webview_target_dir(&self) -> PathBuf {
        let id = &self.manifest.canonical.bundle_identifier;
        match &self.paths.webview_root {
            WebviewMigrationRoot::MacOs { home } => {
                crate::desktop::identity_migration::webkit_data(home, id)
            }
            WebviewMigrationRoot::Windows { local_app_data } => {
                crate::desktop::identity_migration::windows_webview_data(local_app_data, id)
            }
            WebviewMigrationRoot::Linux { xdg_data_home, .. } => {
                crate::desktop::identity_migration::linux_data_dir(xdg_data_home, id)
            }
        }
    }

    fn rollback_webview_backup(&self) {
        let target = self.primary_webview_target_dir();
        let _ = restore_from_backup(&target);
    }

    fn rollback_profile_backup(&self) {
        let _ = restore_from_backup(&self.paths.target_profile_dir);
    }
}

fn backup_dir_for(target: &Path) -> Result<PathBuf, MigrationError> {
    let parent = target.parent().ok_or(MigrationError::IoError)?;
    let name = target
        .file_name()
        .ok_or(MigrationError::IoError)?
        .to_string_lossy();
    Ok(parent.join(format!("{name}.pre-migrate-backup")))
}

/// Restores `target` from `<target>.pre-migrate-backup` when a phase fails after
/// moving `target` aside or creating a partial target directory.
pub fn restore_from_backup(target: &Path) -> Result<(), MigrationError> {
    let backup = backup_dir_for(target)?;
    if backup.exists() {
        if target.exists() {
            fs::remove_dir_all(target).map_err(|_| MigrationError::IoError)?;
        }
        fs::rename(&backup, target).map_err(|_| MigrationError::IoError)?;
    } else if target.join(".partial-staged").exists() {
        fs::remove_dir_all(target).map_err(|_| MigrationError::IoError)?;
    }
    Ok(())
}

fn recover_backup_if_needed(target: &Path) -> Result<(), MigrationError> {
    let backup = backup_dir_for(target)?;
    if !target.exists() && backup.exists() {
        fs::rename(&backup, target).map_err(|_| MigrationError::IoError)?;
    }
    Ok(())
}

fn default_core_keychain_items(manifest: &IdentityMigrationManifest) -> Vec<CoreKeychainItemSpec> {
    let mut items = Vec::new();
    // Trust anchor accounts
    for account in [
        crate::remote::revocations::IDENTITY_PUB_ACCOUNT,
        crate::remote::revocations::HOST_ED25519_SEED_ACCOUNT,
        crate::remote::revocations::HOST_NOISE_X25519_ACCOUNT,
    ] {
        items.push(CoreKeychainItemSpec {
            canonical_service: manifest.keychain.trust_anchor_services.canonical.clone(),
            legacy_services: manifest.keychain.trust_anchor_services.legacy.clone(),
            account: account.to_string(),
        });
    }
    // Claude API key & setup token
    if let Some(account) = &manifest.keychain.claude_api_key.account {
        items.push(CoreKeychainItemSpec {
            canonical_service: manifest.keychain.claude_api_key.canonical.clone(),
            legacy_services: manifest.keychain.claude_api_key.legacy.clone(),
            account: account.clone(),
        });
    }
    if let Some(account) = &manifest.keychain.claude_setup_token.account {
        items.push(CoreKeychainItemSpec {
            canonical_service: manifest.keychain.claude_setup_token.canonical.clone(),
            legacy_services: manifest.keychain.claude_setup_token.legacy.clone(),
            account: account.clone(),
        });
    }
    // Core tracker default accounts (Linear uses "linear")
    if let Some(linear) = manifest.keychain.forge_and_tracker_aliases.get("linear") {
        items.push(CoreKeychainItemSpec {
            canonical_service: linear.canonical.clone(),
            legacy_services: linear.legacy.clone(),
            account: "linear".to_string(),
        });
    }
    items
}

fn resolve_default_webview_root() -> Option<WebviewMigrationRoot> {
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|home| WebviewMigrationRoot::MacOs {
            home: PathBuf::from(home),
        })
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("LOCALAPPDATA").map(|dir| WebviewMigrationRoot::Windows {
            local_app_data: PathBuf::from(dir),
        })
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let data = crate::env_compat::xdg_base(
            std::env::var_os("XDG_DATA_HOME"),
            std::env::var_os("HOME"),
            ".local/share",
        )?;
        let cache = crate::env_compat::xdg_base(
            std::env::var_os("XDG_CACHE_HOME"),
            std::env::var_os("HOME"),
            ".cache",
        )?;
        Some(WebviewMigrationRoot::Linux {
            xdg_data_home: data,
            xdg_cache_home: cache,
        })
    }
}

/// Runs the startup migration coordinator after single-instance ownership is
/// established, gated strictly to the shipped bundle identifier.
///
/// Never blocks app boot on non-fatal keychain/extension errors; returns
/// `Err(reason)` only when profile migration is blocked by a live legacy
/// process and `on_blocked` declines retry.
pub fn run_startup_migration(
    config_identifier: Option<&str>,
    extension: &dyn MigrationExtension,
    on_blocked: impl FnMut(&str) -> bool,
) -> Result<(), String> {
    // First, honor existing profile migration blocking/retry prompt semantics.
    crate::tool_config::migrate_profile_dir(config_identifier, on_blocked)?;

    // Gate coordinator phases to the shipped bundle identifier.
    let own = crate::tool_config::current_bundle_identifier(config_identifier);
    if own.as_deref() != Some(crate::desktop::identity_migration::SHIPPED_IDENTIFIER) {
        return Ok(());
    }

    let Ok(manifest) = IdentityMigrationManifest::embedded() else {
        log::warn!(target: "migration", "event=manifest_invalid");
        return Ok(());
    };
    let Some(target_profile_dir) = crate::tool_config::default_config_dir() else {
        return Ok(());
    };
    let Some(webview_root) = resolve_default_webview_root() else {
        return Ok(());
    };
    let journal_path = target_profile_dir
        .parent()
        .unwrap_or(&target_profile_dir)
        .join(JOURNAL_FILENAME);
    let paths = MigrationPaths {
        journal_path,
        target_profile_dir,
        legacy_profile_dirs: crate::tool_config::legacy_config_dirs(),
        webview_root,
    };
    let keychain = OsKeychainMigrationStore;
    let coordinator = MigrationCoordinator::new(manifest, paths, &keychain, extension);
    if let Err(err) = coordinator.run() {
        log::warn!(
            target: "migration",
            "event=startup_incomplete reason={}",
            err.code()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MockKeychain {
        items: Mutex<BTreeMap<(String, String), String>>,
        fail_write_for_service: Mutex<Option<String>>,
        corrupt_readback_for_service: Mutex<Option<String>>,
    }

    impl MockKeychain {
        fn insert(&self, service: &str, account: &str, secret: &str) {
            self.items.lock().unwrap().insert(
                (service.to_string(), account.to_string()),
                secret.to_string(),
            );
        }

        fn get(&self, service: &str, account: &str) -> Option<String> {
            self.items
                .lock()
                .unwrap()
                .get(&(service.to_string(), account.to_string()))
                .cloned()
        }
    }

    impl KeychainMigrationStore for MockKeychain {
        fn read(
            &self,
            service: &str,
            account: &str,
        ) -> Result<Option<Zeroizing<String>>, MigrationError> {
            let stored = self.get(service, account);
            if stored.is_some()
                && self.corrupt_readback_for_service.lock().unwrap().as_deref() == Some(service)
            {
                return Ok(Some(Zeroizing::new("corrupted-readback-value".to_string())));
            }
            Ok(stored.map(Zeroizing::new))
        }

        fn write(&self, service: &str, account: &str, secret: &str) -> Result<(), MigrationError> {
            if self.fail_write_for_service.lock().unwrap().as_deref() == Some(service) {
                return Err(MigrationError::KeychainWriteError);
            }
            self.insert(service, account, secret);
            Ok(())
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), MigrationError> {
            self.items
                .lock()
                .unwrap()
                .remove(&(service.to_string(), account.to_string()));
            Ok(())
        }
    }

    fn create_wal_workbench_db(path: &Path, title: &str) {
        let conn = rusqlite::Connection::open(path).expect("open wal sqlite");
        conn.pragma_update(None, "journal_mode", "WAL")
            .expect("enable WAL");
        conn.pragma_update(None, "wal_autocheckpoint", 0)
            .expect("disable autocheckpoint so WAL sidecar holds live frames");
        conn.execute(
            "CREATE TABLE work_items (id TEXT PRIMARY KEY, title TEXT NOT NULL)",
            [],
        )
        .expect("create table");
        conn.execute(
            "INSERT INTO work_items (id, title) VALUES ('W-1', ?1)",
            rusqlite::params![title],
        )
        .expect("insert row");
        // Keep WAL frames uncheckpointed by not running wal_checkpoint.
    }

    fn read_workbench_title(path: &Path) -> String {
        let conn = rusqlite::Connection::open(path).expect("open migrated sqlite");
        conn.query_row("SELECT title FROM work_items WHERE id = 'W-1'", [], |r| {
            r.get(0)
        })
        .expect("read migrated row")
    }

    #[test]
    fn embedded_manifest_parses_and_matches_constants() {
        let manifest = IdentityMigrationManifest::embedded().expect("embedded manifest valid");
        assert_eq!(manifest.schema_version, 1);
        assert_eq!(
            manifest.canonical.bundle_identifier,
            crate::desktop::identity_migration::SHIPPED_IDENTIFIER
        );
        assert_eq!(
            manifest.legacy_bundle_identifiers,
            crate::desktop::identity_migration::LEGACY_IDENTIFIERS
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            manifest.keychain.access_groups.canonical,
            crate::remote::config::DEFAULT_KEYCHAIN_ACCESS_GROUP
        );
        assert_eq!(
            manifest.keychain.trust_anchor_services.canonical,
            crate::remote::revocations::TRUST_ANCHOR_SERVICE
        );
        assert_eq!(
            manifest.url_schemes.all,
            vec!["waylode".to_string(), "gitpulse".to_string()]
        );
    }

    #[test]
    fn end_to_end_migrates_waylode_labs_and_gitpulse_labs_with_wal_sqlite_webview_and_keychain() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home_alice");
        let config_parent = tmp.path().join("config");
        let waylode_labs = config_parent.join("Waylode-Labs");
        let gitpulse_labs = config_parent.join("GitPulse-Labs");
        let target_profile = config_parent.join("Waylode");
        fs::create_dir_all(&waylode_labs).unwrap();
        fs::create_dir_all(&gitpulse_labs).unwrap();

        // Populate both Waylode-Labs and GitPulse-Labs; Waylode-Labs must win precedence.
        fs::write(
            waylode_labs.join("tools.json"),
            r#"{"origin":"waylode-labs"}"#,
        )
        .unwrap();
        create_wal_workbench_db(
            &waylode_labs.join("workbench.sqlite"),
            "From Waylode-Labs WAL",
        );
        fs::write(
            gitpulse_labs.join("tools.json"),
            r#"{"origin":"gitpulse-labs"}"#,
        )
        .unwrap();
        create_wal_workbench_db(
            &gitpulse_labs.join("workbench.sqlite"),
            "From GitPulse-Labs WAL",
        );

        // Populate legacy GitPulse-Labs WebView store (macOS layout).
        let legacy_webview =
            crate::desktop::identity_migration::webkit_data(&home, "dev.vbcr.gitpulse.labs")
                .join("Default");
        fs::create_dir_all(&legacy_webview).unwrap();
        fs::write(
            legacy_webview.join("localstorage.db"),
            b"webview-labs-state",
        )
        .unwrap();

        // Populate legacy com.gitpulse.desktop.* and Labs keychain items.
        let keychain = MockKeychain::default();
        keychain.insert(
            "com.gitpulse.desktop.remote-trust",
            crate::remote::revocations::IDENTITY_PUB_ACCOUNT,
            "secret-identity-key-0123456789",
        );
        keychain.insert(
            "dev.vbcr.waylode.labs.anthropic-api-key",
            "manvi",
            "sk-ant-secret-labs-token-999999",
        );
        keychain.insert(
            "com.gitpulse.desktop.tracker.linear",
            "linear",
            "lin_api_secret_token_888888",
        );

        let captured_logs = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink_logs = Arc::clone(&captured_logs);

        let manifest = IdentityMigrationManifest::embedded().unwrap();
        let journal_path = config_parent.join(JOURNAL_FILENAME);
        let paths = MigrationPaths {
            journal_path: journal_path.clone(),
            target_profile_dir: target_profile.clone(),
            legacy_profile_dirs: vec![waylode_labs.clone(), gitpulse_labs.clone()],
            webview_root: WebviewMigrationRoot::MacOs { home: home.clone() },
        };

        let coordinator = MigrationCoordinator::new(
            manifest.clone(),
            paths.clone(),
            &keychain,
            &NoopMigrationExtension,
        )
        .with_log_sink(move |line| {
            sink_logs.lock().unwrap().push(line.to_string());
        });

        let report = coordinator.run().expect("migration succeeds");
        assert!(report.webview_files >= 1);
        assert!(report.profile_files >= 2);
        assert_eq!(report.core_keychain_migrated, 3);

        // Verify migrated profile data + WAL SQLite frames
        assert_eq!(
            fs::read_to_string(target_profile.join("tools.json")).unwrap(),
            r#"{"origin":"waylode-labs"}"#
        );
        assert_eq!(
            read_workbench_title(&target_profile.join("workbench.sqlite")),
            "From Waylode-Labs WAL"
        );
        // Legacy directories must remain intact (non-destructive).
        assert!(waylode_labs.join("tools.json").is_file());
        assert!(gitpulse_labs.join("tools.json").is_file());

        // Verify WebView migration
        let target_webview =
            crate::desktop::identity_migration::webkit_data(&home, "dev.vbcr.waylode")
                .join("Default")
                .join("localstorage.db");
        assert_eq!(fs::read(&target_webview).unwrap(), b"webview-labs-state");

        // Verify canonical keychain items written and legacy deleted ONLY after readback.
        assert_eq!(
            keychain.get(
                "dev.vbcr.waylode.remote-trust",
                crate::remote::revocations::IDENTITY_PUB_ACCOUNT
            ),
            Some("secret-identity-key-0123456789".to_string())
        );
        assert_eq!(
            keychain.get(
                "com.gitpulse.desktop.remote-trust",
                crate::remote::revocations::IDENTITY_PUB_ACCOUNT
            ),
            None
        );
        assert_eq!(
            keychain.get("dev.vbcr.waylode.anthropic-api-key.app", "manvi"),
            Some("sk-ant-secret-labs-token-999999".to_string())
        );
        assert_eq!(
            keychain.get("dev.vbcr.waylode.tracker.linear", "linear"),
            Some("lin_api_secret_token_888888".to_string())
        );

        // Idempotency: second launch skips all completed phases.
        let second = MigrationCoordinator::new(manifest, paths, &keychain, &NoopMigrationExtension)
            .run()
            .expect("second run is idempotent");
        assert_eq!(second.webview_files, 0);
        assert_eq!(second.profile_files, 0);
        assert_eq!(second.core_keychain_migrated, 0);

        // Privacy / PII audit: journal and logs must contain zero PII, paths, or secrets.
        let journal_raw = fs::read_to_string(&journal_path).expect("journal exists");
        let all_logs = captured_logs.lock().unwrap().join("\n");
        for forbidden in [
            "home_alice",
            tmp.path().to_string_lossy().as_ref(),
            "secret-identity-key-0123456789",
            "sk-ant-secret-labs-token-999999",
            "lin_api_secret_token_888888",
            "Waylode-Labs",
            "GitPulse-Labs",
        ] {
            assert!(
                !journal_raw.contains(forbidden),
                "journal leaked forbidden token: {forbidden}"
            );
            assert!(
                !all_logs.contains(forbidden),
                "logs leaked forbidden token: {forbidden}"
            );
        }
    }

    #[test]
    fn fault_injection_rolls_back_profile_from_backup_and_resumes_idempotently() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let config_parent = tmp.path().join("config");
        let gitpulse_labs = config_parent.join("GitPulse-Labs");
        let target_profile = config_parent.join("Waylode");
        fs::create_dir_all(&gitpulse_labs).unwrap();
        fs::create_dir_all(target_profile.join("bin")).unwrap();
        fs::write(target_profile.join("bin").join("waylode-mcp"), b"helper").unwrap();
        fs::write(gitpulse_labs.join("tools.json"), r#"{"migrated":true}"#).unwrap();

        let keychain = MockKeychain::default();
        let manifest = IdentityMigrationManifest::embedded().unwrap();
        let journal_path = config_parent.join(JOURNAL_FILENAME);
        let paths = MigrationPaths {
            journal_path: journal_path.clone(),
            target_profile_dir: target_profile.clone(),
            legacy_profile_dirs: vec![gitpulse_labs.clone()],
            webview_root: WebviewMigrationRoot::MacOs { home },
        };

        // First launch: inject mid-profile I/O fault.
        let err = MigrationCoordinator::new(
            manifest.clone(),
            paths.clone(),
            &keychain,
            &NoopMigrationExtension,
        )
        .with_fault_injection(FaultInjection {
            fail_after_profile_stage: true,
            ..Default::default()
        })
        .run()
        .expect_err("fault should abort profile phase");
        assert_eq!(err, MigrationError::IoError);

        // Target must be restored from `.pre-migrate-backup` (helper intact, partial removed).
        assert!(target_profile.join("bin").join("waylode-mcp").is_file());
        assert!(!target_profile.join(".partial-staged").exists());
        // Legacy source must remain intact.
        assert!(gitpulse_labs.join("tools.json").is_file());
        // Journal must record webview completed and profile rolled_back.
        let journal = MigrationJournal::load_or_default(&journal_path);
        assert_eq!(
            journal.status(MigrationPhaseId::WebviewStores),
            PhaseStatus::Completed
        );
        assert_eq!(
            journal.status(MigrationPhaseId::ProfileDirectory),
            PhaseStatus::RolledBack
        );

        // Next launch: resumes cleanly from ProfileDirectory and completes.
        let resumed =
            MigrationCoordinator::new(manifest, paths, &keychain, &NoopMigrationExtension)
                .run()
                .expect("resume succeeds");
        assert!(resumed.profile_files >= 1);
        assert_eq!(
            fs::read_to_string(target_profile.join("tools.json")).unwrap(),
            r#"{"migrated":true}"#
        );
        assert_eq!(
            resumed.journal.status(MigrationPhaseId::ProfileDirectory),
            PhaseStatus::Completed
        );
    }

    #[test]
    fn fault_injection_keychain_write_and_readback_retains_legacy_secrets_for_retry() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let config_parent = tmp.path().join("config");
        let target_profile = config_parent.join("Waylode");
        let journal_path = config_parent.join(JOURNAL_FILENAME);

        let keychain = MockKeychain::default();
        keychain.insert(
            "com.gitpulse.desktop.tracker.linear",
            "linear",
            "lin_secret_preserved",
        );
        *keychain.fail_write_for_service.lock().unwrap() =
            Some("dev.vbcr.waylode.tracker.linear".to_string());

        let manifest = IdentityMigrationManifest::embedded().unwrap();
        let paths = MigrationPaths {
            journal_path: journal_path.clone(),
            target_profile_dir: target_profile,
            legacy_profile_dirs: vec![],
            webview_root: WebviewMigrationRoot::MacOs { home },
        };

        // Failure 1: keychain write fails -> legacy secret MUST remain intact.
        let err = MigrationCoordinator::new(
            manifest.clone(),
            paths.clone(),
            &keychain,
            &NoopMigrationExtension,
        )
        .run()
        .expect_err("keychain write failure");
        assert_eq!(err, MigrationError::KeychainWriteError);
        assert_eq!(
            keychain.get("com.gitpulse.desktop.tracker.linear", "linear"),
            Some("lin_secret_preserved".to_string())
        );

        // Failure 2: write succeeds but readback mismatches -> legacy secret STILL retained.
        *keychain.fail_write_for_service.lock().unwrap() = None;
        *keychain.corrupt_readback_for_service.lock().unwrap() =
            Some("dev.vbcr.waylode.tracker.linear".to_string());
        let err2 = MigrationCoordinator::new(
            manifest.clone(),
            paths.clone(),
            &keychain,
            &NoopMigrationExtension,
        )
        .run()
        .expect_err("readback mismatch must not delete legacy");
        assert_eq!(err2, MigrationError::KeychainReadbackMismatch);
        assert_eq!(
            keychain.get("com.gitpulse.desktop.tracker.linear", "linear"),
            Some("lin_secret_preserved".to_string())
        );

        // Retry with healthy keychain -> succeeds and deletes legacy after verified readback.
        *keychain.corrupt_readback_for_service.lock().unwrap() = None;
        let ok = MigrationCoordinator::new(manifest, paths, &keychain, &NoopMigrationExtension)
            .run()
            .expect("retry succeeds");
        assert_eq!(ok.core_keychain_migrated, 1);
        assert_eq!(
            keychain.get("dev.vbcr.waylode.tracker.linear", "linear"),
            Some("lin_secret_preserved".to_string())
        );
        assert_eq!(
            keychain.get("com.gitpulse.desktop.tracker.linear", "linear"),
            None
        );
    }

    #[test]
    fn pty_host_only_legacy_candidate_does_not_block_gitpulse_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let waylode_labs = tmp.path().join("Waylode-Labs");
        let gitpulse = tmp.path().join("GitPulse");
        let target = tmp.path().join("Waylode");

        // Waylode-Labs contains only pty-host transcripts (skipped by copy_profile_tree).
        fs::create_dir_all(waylode_labs.join("pty-host/transcripts")).unwrap();
        fs::write(
            waylode_labs.join("pty-host/transcripts/term-1.log"),
            b"transcript",
        )
        .unwrap();

        // Older GitPulse directory holds real profile state.
        fs::create_dir_all(&gitpulse).unwrap();
        fs::write(gitpulse.join("tools.json"), br#"{"version":1}"#).unwrap();

        let outcome =
            crate::tool_config::migrate_profile_from_candidates(&[waylode_labs, gitpulse], &target)
                .expect("migration succeeds");
        assert!(matches!(
            outcome,
            crate::tool_config::ProfileMigrationOutcome::Copied { files } if files > 0
        ));
        assert_eq!(
            fs::read_to_string(target.join("tools.json")).unwrap(),
            r#"{"version":1}"#
        );
    }

    struct UnavailableKeychainStore;

    impl KeychainMigrationStore for UnavailableKeychainStore {
        fn read(
            &self,
            _service: &str,
            _account: &str,
        ) -> Result<Option<Zeroizing<String>>, MigrationError> {
            Err(MigrationError::KeychainReadError)
        }
        fn write(
            &self,
            _service: &str,
            _account: &str,
            _secret: &str,
        ) -> Result<(), MigrationError> {
            Err(MigrationError::KeychainWriteError)
        }
        fn delete(&self, _service: &str, _account: &str) -> Result<(), MigrationError> {
            Err(MigrationError::KeychainWriteError)
        }
    }

    #[test]
    fn unavailable_keychain_backend_leaves_core_keychain_phase_retryable() {
        let tmp = tempfile::tempdir().unwrap();
        let manifest = IdentityMigrationManifest::embedded().unwrap();
        let paths = MigrationPaths {
            journal_path: tmp.path().join(JOURNAL_FILENAME),
            target_profile_dir: tmp.path().join("Waylode"),
            legacy_profile_dirs: vec![],
            webview_root: WebviewMigrationRoot::MacOs {
                home: tmp.path().join("home"),
            },
        };

        let err = MigrationCoordinator::new(
            manifest,
            paths.clone(),
            &UnavailableKeychainStore,
            &NoopMigrationExtension,
        )
        .run()
        .expect_err("unavailable backend must not mark core_keychain completed");
        assert_eq!(err, MigrationError::KeychainReadError);

        let journal = MigrationJournal::load_or_default(&paths.journal_path);
        assert_eq!(
            journal.status(MigrationPhaseId::CoreKeychain),
            PhaseStatus::RolledBack
        );
    }

    use std::sync::Arc;
}
