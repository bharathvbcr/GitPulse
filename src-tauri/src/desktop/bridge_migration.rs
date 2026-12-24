// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bridge release migration handoff for core `GitPulse`.
//!
//! Writes an atomic `0600` receipt at `~/.config/waylode/migration-state.json`
//! (refusing symlinks via `O_NOFOLLOW`) recording:
//! - read-only SHA-256 checksums of existing `~/.config/waylode` config files
//!   (never deleting or overwriting user data);
//! - non-interactive inventory of OS keychain services (`dev.vbcr.waylode.*`
//!   and `com.gitpulse.remote.signing`);
//! - source signing mode (`ad-hoc` vs `developer-id`) and a handoff notice
//!   directing users to the Developer ID signed unified `Waylode` release.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Migration receipt filename inside `~/.config/waylode/`.
pub const MIGRATION_STATE_FILE: &str = "migration-state.json";

/// Schema version for [`MigrationReceipt`].
pub const MIGRATION_RECEIPT_SCHEMA_VERSION: u32 = 1;

/// Canonical download URL for the Developer ID signed unified Waylode release.
pub const UNIFIED_WAYLODE_DOWNLOAD_URL: &str = "https://github.com/bharathvbcr/GitPulse/releases";

/// Keychain services inventoried by the bridge release for first-launch health
/// verification in the unified signed build.
pub const KNOWN_KEYCHAIN_SERVICES: &[&str] = &[
    "dev.vbcr.waylode.account-session",
    "dev.vbcr.waylode.device-keys",
    "dev.vbcr.waylode.team-secrets",
    "dev.vbcr.waylode.connectors",
    "dev.vbcr.waylode.email-sync",
    "com.gitpulse.remote.signing",
];

/// Non-interactive probe result for a single OS keychain service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeychainProbeOutcome {
    Readable,
    NotFound,
    AclMismatch { detail: String },
    Unavailable { detail: String },
}

impl KeychainProbeOutcome {
    fn status_label(&self) -> &'static str {
        match self {
            Self::Readable => "readable",
            Self::NotFound => "not_found",
            Self::AclMismatch { .. } => "acl_mismatch",
            Self::Unavailable { .. } => "unavailable",
        }
    }

    fn detail(&self) -> Option<String> {
        match self {
            Self::Readable | Self::NotFound => None,
            Self::AclMismatch { detail } | Self::Unavailable { detail } => Some(detail.clone()),
        }
    }
}

/// Recorded state of one keychain service in the migration receipt.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KeychainServiceRecord {
    pub service: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Atomic receipt written by the bridge release under
/// `~/.config/waylode/migration-state.json` (`0600`, `O_NOFOLLOW`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MigrationReceipt {
    pub schema_version: u32,
    pub created_at_unix: u64,
    pub source_app_version: String,
    pub source_signing_mode: String,
    pub target_download_url: String,
    pub handoff_notice: String,
    pub config_checksums: BTreeMap<String, String>,
    pub keychain_services: Vec<KeychainServiceRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_unix: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_app_version: Option<String>,
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn refuse_if_symlink(path: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing symlink at '{}' (O_NOFOLLOW)",
                    path.display()
                ));
            }
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!("failed to stat '{}': {err}", path.display())),
    }
}

/// Reads a regular file into a UTF-8 string, refusing symlinks with `O_NOFOLLOW`
/// on Unix.
fn read_regular_file_string(path: &Path) -> Result<String, String> {
    refuse_if_symlink(path)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts
        .open(path)
        .map_err(|e| format!("failed to open '{}': {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("failed to stat '{}': {e}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!("'{}' is not a regular file", path.display()));
    }
    let mut buf = String::new();
    file.read_to_string(&mut buf)
        .map_err(|e| format!("failed to read '{}': {e}", path.display()))?;
    Ok(buf)
}

/// Writes `bytes` atomically to `path` with `0600` permissions on Unix and
/// `O_NOFOLLOW` symlink refusal.
fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    refuse_if_symlink(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| format!("invalid target path '{}'", path.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create directory '{}': {e}", parent.display()))?;

    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("migration-state"),
        std::process::id()
    );
    let tmp_path = parent.join(tmp_name);
    let _ = std::fs::remove_file(&tmp_path);

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts
        .open(&tmp_path)
        .map_err(|e| format!("failed to create temp file '{}': {e}", tmp_path.display()))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            format!("failed to write temp file '{}': {e}", tmp_path.display())
        })?;
    drop(file);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600)).map_err(
            |e| {
                let _ = std::fs::remove_file(&tmp_path);
                format!("failed to chmod temp file '{}': {e}", tmp_path.display())
            },
        )?;
    }

    // Re-check destination for symlink right before atomic rename.
    refuse_if_symlink(path)?;
    std::fs::rename(&tmp_path, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        format!("failed to atomically replace '{}': {e}", path.display())
    })
}

/// Classifies `codesign -dv --verbose=2` output into `"ad-hoc"`,
/// `"developer-id"`, or `"unknown"`.
pub fn classify_codesign_authority(codesign_output: &str) -> &'static str {
    let lower = codesign_output.to_ascii_lowercase();
    if lower.contains("signature=adhoc") || lower.contains("ad-hoc") {
        "ad-hoc"
    } else if lower.contains("authority=developer id application:") {
        "developer-id"
    } else {
        "unknown"
    }
}

/// The most one system tool may take to answer the handoff. A tool that hangs
/// must not hold the handoff open, nor outlive the app.
#[cfg(target_os = "macos")]
const SYSTEM_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Runs one read-only system tool through the process seam. As the user's own
/// action, because the receipt is written once: a probe shed under load would
/// be recorded as the answer.
#[cfg(target_os = "macos")]
fn system_probe(
    program: &str,
    args: &[&str],
) -> Result<crate::engine::process::CapturedOutput, crate::ipc_error::CommandError> {
    crate::engine::process::run_as_user_action(|| {
        crate::engine::process::capture_command(program, args, None, SYSTEM_PROBE_TIMEOUT, &[])
    })
}

/// Detects whether the running binary is ad-hoc signed or Developer ID signed.
pub fn detect_signing_mode() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        let exe = std::env::current_exe().ok();
        if let Some(exe) = exe.as_deref().and_then(Path::to_str) {
            if let Ok(out) = system_probe("/usr/bin/codesign", &["-dv", "--verbose=2", exe]) {
                let combined = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                return classify_codesign_authority(&combined);
            }
        }
        "unknown"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "non-macos"
    }
}

/// Computes read-only SHA-256 digests of regular files directly under
/// `config_dir` (excluding `migration-state.json`). Never modifies or deletes
/// any file and skips symlinks.
fn snapshot_config_checksums(config_dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut checksums = BTreeMap::new();
    let entries = match std::fs::read_dir(config_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(checksums),
        Err(err) => {
            return Err(format!(
                "failed to list config dir '{}': {err}",
                config_dir.display()
            ));
        }
    };

    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to read config dir entry: {e}"))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == MIGRATION_STATE_FILE || name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let content = read_regular_file_string(&path)?;
        checksums.insert(name, sha256_hex(content.as_bytes()));
    }

    Ok(checksums)
}

fn inventory_keychain_services(
    probe: &dyn Fn(&str) -> KeychainProbeOutcome,
) -> Vec<KeychainServiceRecord> {
    KNOWN_KEYCHAIN_SERVICES
        .iter()
        .map(|service| {
            let outcome = probe(service);
            KeychainServiceRecord {
                service: (*service).to_string(),
                status: outcome.status_label().to_string(),
                detail: outcome.detail(),
            }
        })
        .collect()
}

/// Reads and parses an existing `migration-state.json` under `config_dir` if
/// present, refusing symlinks via `O_NOFOLLOW`. Returns `Ok(None)` when no
/// receipt file exists yet.
fn read_existing_bridge_receipt(config_dir: &Path) -> Result<Option<MigrationReceipt>, String> {
    let receipt_path = config_dir.join(MIGRATION_STATE_FILE);
    if !refuse_if_symlink(&receipt_path)? {
        return Ok(None);
    }
    let existing_raw = read_regular_file_string(&receipt_path)?;
    let existing: MigrationReceipt = serde_json::from_str(&existing_raw)
        .map_err(|e| format!("malformed existing migration-state.json: {e}"))?;
    Ok(Some(existing))
}

/// Writes `~/.config/waylode/migration-state.json` atomically (`0600`,
/// `O_NOFOLLOW`) on behalf of the bridge release.
///
/// Replay-safe: if a valid receipt already exists at `config_dir`, it is
/// returned unchanged without clobbering the original baseline checksums or
/// timestamp.
pub fn write_bridge_receipt(
    config_dir: &Path,
    app_version: &str,
    signing_mode: &str,
    probe: &dyn Fn(&str) -> KeychainProbeOutcome,
) -> Result<MigrationReceipt, String> {
    if let Some(existing) = read_existing_bridge_receipt(config_dir)? {
        return Ok(existing);
    }
    write_new_bridge_receipt(config_dir, app_version, signing_mode, probe)
}

fn write_new_bridge_receipt(
    config_dir: &Path,
    app_version: &str,
    signing_mode: &str,
    probe: &dyn Fn(&str) -> KeychainProbeOutcome,
) -> Result<MigrationReceipt, String> {
    let receipt_path = config_dir.join(MIGRATION_STATE_FILE);
    let config_checksums = snapshot_config_checksums(config_dir)?;
    let keychain_services = inventory_keychain_services(probe);

    let receipt = MigrationReceipt {
        schema_version: MIGRATION_RECEIPT_SCHEMA_VERSION,
        created_at_unix: now_unix_secs(),
        source_app_version: app_version.trim().to_string(),
        source_signing_mode: signing_mode.trim().to_string(),
        target_download_url: UNIFIED_WAYLODE_DOWNLOAD_URL.to_string(),
        handoff_notice: format!(
            "Install the Developer ID signed Waylode release from {UNIFIED_WAYLODE_DOWNLOAD_URL}. \
             Your configuration under ~/.config/waylode and OS keychain items have been preserved."
        ),
        config_checksums,
        keychain_services,
        completed_at_unix: None,
        completed_app_version: None,
    };

    let payload = serde_json::to_string_pretty(&receipt)
        .map_err(|e| format!("failed to serialize migration-state.json: {e}"))?;
    write_private_atomic(&receipt_path, format!("{payload}\n").as_bytes())?;
    Ok(receipt)
}

/// Non-interactive OS keychain probe used during bridge inventory.
fn default_keychain_probe(service: &str) -> KeychainProbeOutcome {
    #[cfg(target_os = "macos")]
    {
        match system_probe(
            "/usr/bin/security",
            &["find-generic-password", "-s", service],
        ) {
            Ok(output) if output.success => KeychainProbeOutcome::Readable,
            Ok(output) => {
                let stderr = output.stderr_text();
                let code = output.status_code;
                if code == 44 || stderr.contains("could not be found") {
                    KeychainProbeOutcome::NotFound
                } else if stderr.contains("-25293")
                    || stderr.contains("-25308")
                    || stderr.to_ascii_lowercase().contains("authorization")
                    || stderr
                        .to_ascii_lowercase()
                        .contains("interaction is not allowed")
                {
                    KeychainProbeOutcome::AclMismatch { detail: stderr }
                } else {
                    KeychainProbeOutcome::Unavailable { detail: stderr }
                }
            }
            Err(err) => KeychainProbeOutcome::Unavailable {
                detail: err.into_message(),
            },
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = service;
        KeychainProbeOutcome::NotFound
    }
}

/// Runs the bridge handoff in `config_dir`, short-circuiting before invoking
/// `detect_signing` (e.g. `/usr/bin/codesign` on macOS) whenever a valid
/// `migration-state.json` receipt already exists.
pub fn run_bridge_handoff_in<FSign>(
    config_dir: &Path,
    app_version: &str,
    detect_signing: FSign,
    probe: &dyn Fn(&str) -> KeychainProbeOutcome,
) -> Result<MigrationReceipt, String>
where
    FSign: FnOnce() -> &'static str,
{
    if let Some(existing) = read_existing_bridge_receipt(config_dir)? {
        return Ok(existing);
    }
    let signing_mode = detect_signing();
    write_new_bridge_receipt(config_dir, app_version, signing_mode, probe)
}

/// Startup entrypoint called from `startup::spawn_post_webview_tasks` in the
/// core `GitPulse` bridge release. Writes the replay-safe migration receipt
/// once and skips signing-mode detection on warm launches.
pub fn run_bridge_handoff_default() -> Result<MigrationReceipt, String> {
    let config_dir = crate::tool_config::default_config_dir()
        .ok_or_else(|| "cannot resolve ~/.config/waylode directory".to_string())?;
    run_bridge_handoff_in(
        &config_dir,
        env!("CARGO_PKG_VERSION"),
        detect_signing_mode,
        &default_keychain_probe,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn warm_launch_skips_detect_signing_mode_when_valid_receipt_exists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_dir = dir.path();
        std::fs::write(config_dir.join("ui.json"), r#"{"theme":"midnight"}"#).unwrap();

        let signing_calls = AtomicUsize::new(0);
        let probe_calls = AtomicUsize::new(0);

        // First launch: no receipt yet -> runs detect_signing once and probes keychain.
        let first = run_bridge_handoff_in(
            config_dir,
            "0.2.0-beta.2",
            || {
                signing_calls.fetch_add(1, Ordering::SeqCst);
                "ad-hoc"
            },
            &|_| {
                probe_calls.fetch_add(1, Ordering::SeqCst);
                KeychainProbeOutcome::NotFound
            },
        )
        .expect("first-launch handoff should succeed");

        assert_eq!(signing_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            probe_calls.load(Ordering::SeqCst),
            KNOWN_KEYCHAIN_SERVICES.len()
        );
        assert_eq!(first.source_signing_mode, "ad-hoc");

        // Warm launch: valid receipt already exists -> zero detect_signing or keychain calls.
        let warm = run_bridge_handoff_in(
            config_dir,
            "0.2.0-beta.2",
            || {
                signing_calls.fetch_add(1, Ordering::SeqCst);
                "developer-id"
            },
            &|_| {
                probe_calls.fetch_add(1, Ordering::SeqCst);
                KeychainProbeOutcome::Readable
            },
        )
        .expect("warm-launch handoff should reuse existing receipt");

        assert_eq!(
            signing_calls.load(Ordering::SeqCst),
            1,
            "detect_signing_mode must not run when a valid migration-state.json exists"
        );
        assert_eq!(
            probe_calls.load(Ordering::SeqCst),
            KNOWN_KEYCHAIN_SERVICES.len(),
            "keychain probes must not run on warm launch"
        );
        assert_eq!(warm, first);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_receipt_is_refused_before_detect_signing_mode() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target.json");
        std::fs::write(&target, "{}").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join(MIGRATION_STATE_FILE)).unwrap();

        let signing_calls = AtomicUsize::new(0);
        let err = run_bridge_handoff_in(
            dir.path(),
            "0.2.0-beta.2",
            || {
                signing_calls.fetch_add(1, Ordering::SeqCst);
                "ad-hoc"
            },
            &|_| KeychainProbeOutcome::NotFound,
        )
        .expect_err("symlink receipt must be refused");

        assert!(err.contains("O_NOFOLLOW"));
        assert_eq!(signing_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn run_bridge_handoff_default_does_not_call_detect_signing_mode_before_receipt_check() {
        let src = include_str!("bridge_migration.rs");
        let fn_start = src
            .find("pub fn run_bridge_handoff_default()")
            .expect("run_bridge_handoff_default in bridge_migration.rs");
        let fn_body = &src[fn_start..];
        let fn_end = fn_body.find("\n#[cfg(test)]").unwrap_or(fn_body.len());
        let body = &fn_body[..fn_end];
        assert!(
            !body.contains("let signing_mode = detect_signing_mode();"),
            "run_bridge_handoff_default must check migration-state.json before invoking detect_signing_mode()"
        );
    }
}
