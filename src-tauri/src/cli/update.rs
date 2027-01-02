// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `wl update check [--json]` and `wl update apply [--yes] [--json]` commands.
//!
//! Performs fail-closed cryptographic verification of signed channel manifests,
//! optional `suite-lock.json` lockfiles, and suite archives over `rustls`-backed
//! HTTPS (or local test fixtures), then atomically swaps all suite binaries with
//! automatic rollback if the post-swap `wl --version` health check fails.

use crate::daemon::{
    call_daemon_rpc_with_timeout, resolve_socket_path, DaemonRpcError, PingResult,
    WorkloadStatusResult,
};
use crate::desktop::updater::{
    apply_staged_update_with_health_check, check_for_update_with_options,
    collect_local_busy_workload_snapshot, compiled_updater_keyring, configured_broker_origin,
    current_updater_target, default_staging_dir, detect_install_method,
    download_and_extract_verified_suite_asset_async, download_and_stage_update_with_keyring,
    evaluate_channel_manifest_with_keyring, extract_suite_tar_gz_safe,
    fetch_and_verify_headless_suite_asset_async, headless_suite_archive_name, load_channel,
    local_install_id, parse_and_validate_suite_lockfile, resolve_headless_suite_target_key,
    stage_verified_payload, updater_http_client, updates_disabled_by_policy, validate_updater_url,
    verify_minisign_signature, BusyWorkloadSnapshot, ChannelCheckMode, ChannelManifest,
    DowngradePolicy, InstallKind, LabsEntitlementState, ReleaseChannel, StagedUpdate, UpdaterError,
    UpdaterKeyring, VerifiedUpdaterTarget, CURRENT_VERSION, MAX_PAYLOAD_BYTES,
};
use crate::engine::process::capture_command;
use crate::enterprise_policy::{load_enterprise_policy, PolicyLoadOutcome};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCommand {
    Check {
        json: bool,
        channel: Option<String>,
        manifest: Option<String>,
        pubkey: Option<String>,
    },
    Apply {
        yes: bool,
        force: bool,
        json: bool,
        channel: Option<String>,
        manifest: Option<String>,
        pubkey: Option<String>,
        bin_dir: Option<String>,
        payload: Option<String>,
    },
    Help(&'static str),
}

pub const UPDATE_USAGE: &str = "\
wl update — Check for and apply signed Waylode headless Linux suite updates

USAGE:
    wl update check [--json] [--channel <channel>]
    wl update apply [--yes] [--force] [--json] [--channel <channel>]

SUBCOMMANDS:
    check    Verify the signed release channel manifest and report suite update metadata
    apply    Verify, stage, atomically swap suite binaries, and roll back on health-check failure

OPTIONS:
    --yes                Skip interactive confirmation prompt during `apply`
    --force              Bypass busy-workload deferral (policy and signature checks remain mandatory)
    --json               Emit machine-readable JSON output
    --channel <channel>  Release channel (`oss-stable`, `oss-beta`, `labs-stable`, `labs-beta`)
    --bin-dir <path>     Override target suite binary directory for `apply`
    -h, --help           Print this help message
";

#[derive(Debug, Serialize)]
pub struct UpdateCheckReport {
    pub ok: bool,
    pub checked: bool,
    pub install_method: String,
    pub install_kind: InstallKind,
    pub self_swap_supported: bool,
    pub channel: String,
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub target: String,
    pub recommended_asset: Option<String>,
    pub asset_url: Option<String>,
    pub sha256: Option<String>,
    pub release_url: String,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct UpdateApplyReport {
    pub ok: bool,
    pub applied: bool,
    pub rolled_back: bool,
    pub up_to_date: bool,
    pub deferred_busy: bool,
    pub defer_reasons: Vec<String>,
    pub daemon_restarted: bool,
    pub install_method: String,
    pub install_kind: InstallKind,
    pub channel: String,
    pub current_version: String,
    pub target_version: String,
    pub bin_dir: String,
    pub backup_path: Option<String>,
    pub error: Option<String>,
}

impl UpdateApplyReport {
    fn failure(
        install_method: String,
        install_kind: InstallKind,
        channel: String,
        target_version: String,
        bin_dir: String,
        error: String,
    ) -> Self {
        Self {
            ok: false,
            applied: false,
            rolled_back: false,
            up_to_date: false,
            deferred_busy: false,
            defer_reasons: Vec::new(),
            daemon_restarted: false,
            install_method,
            install_kind,
            channel,
            current_version: CURRENT_VERSION.to_string(),
            target_version,
            bin_dir,
            backup_path: None,
            error: Some(error),
        }
    }
}

/// Whether `--manifest`, `--pubkey` and `--payload` may be honoured. Together
/// they let a caller verify a suite update against a key it supplies itself,
/// bypassing the compiled-in updater trust root, so they exist only for the
/// integration tests that drive the `wl` binary end to end. Those tests run the
/// binary cargo builds for them, which `cfg(test)` never reaches; this is the
/// same `debug_assertions` seam `insights::live_sessions` uses for its session
/// fixture. A release build refuses the flags rather than ignoring them.
const TEST_OVERRIDES_ENABLED: bool = cfg!(debug_assertions);

/// The test-only override flags `cmd` carries, by their command-line name.
fn test_overrides_in(cmd: &UpdateCommand) -> Vec<&'static str> {
    let (manifest, pubkey, payload) = match cmd {
        UpdateCommand::Check {
            manifest, pubkey, ..
        } => (manifest, pubkey, &None),
        UpdateCommand::Apply {
            manifest,
            pubkey,
            payload,
            ..
        } => (manifest, pubkey, payload),
        UpdateCommand::Help(_) => return Vec::new(),
    };
    [
        ("--manifest", manifest.is_some()),
        ("--pubkey", pubkey.is_some()),
        ("--payload", payload.is_some()),
    ]
    .into_iter()
    .filter_map(|(flag, set)| set.then_some(flag))
    .collect()
}

fn test_override_refusal(flags: &[&str]) -> String {
    format!(
        "{} {} test-only override{} and {} refused in release builds: `wl update` verifies \
         updates only against the built-in updater trust root",
        flags.join(", "),
        if flags.len() == 1 { "is a" } else { "are" },
        if flags.len() == 1 { "" } else { "s" },
        if flags.len() == 1 { "is" } else { "are" },
    )
}

/// Refuses `cmd` when it carries a test-only override and `enabled` is false.
/// Takes the build mode as a parameter so a debug-build test can exercise the
/// release branch.
fn gate_test_overrides(cmd: &UpdateCommand, enabled: bool) -> Result<(), String> {
    let flags = test_overrides_in(cmd);
    if enabled || flags.is_empty() {
        Ok(())
    } else {
        Err(test_override_refusal(&flags))
    }
}

pub fn parse(args: &[OsString]) -> Result<UpdateCommand, String> {
    parse_with(args, TEST_OVERRIDES_ENABLED)
}

fn parse_with(args: &[OsString], test_overrides_enabled: bool) -> Result<UpdateCommand, String> {
    let cmd = parse_unchecked(args)?;
    gate_test_overrides(&cmd, test_overrides_enabled)?;
    Ok(cmd)
}

fn parse_unchecked(args: &[OsString]) -> Result<UpdateCommand, String> {
    let Some(first) = args.first() else {
        return Ok(UpdateCommand::Help(UPDATE_USAGE));
    };
    let sub = first
        .to_str()
        .ok_or_else(|| "non-UTF-8 argument to `wl update`".to_string())?;
    let rest = &args[1..];
    match sub {
        "-h" | "--help" => Ok(UpdateCommand::Help(UPDATE_USAGE)),
        "check" => parse_check(rest),
        "apply" => parse_apply(rest),
        other => Err(format!(
            "unknown subcommand `{other}` for `wl update` (expected `check` or `apply`)"
        )),
    }
}

fn parse_check(args: &[OsString]) -> Result<UpdateCommand, String> {
    let mut json = false;
    let mut channel: Option<String> = None;
    let mut manifest: Option<String> = None;
    let mut pubkey: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `wl update check`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(UpdateCommand::Help(UPDATE_USAGE)),
            "--json" => json = true,
            "--channel" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "`--channel` requires a value".to_string())?;
                channel = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--channel=") => {
                let val = &arg["--channel=".len()..];
                if val.is_empty() {
                    return Err("`--channel=` requires a non-empty value".to_string());
                }
                channel = Some(val.to_string());
            }
            "--manifest" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "`--manifest` requires a path".to_string())?;
                manifest = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--manifest=") => {
                let val = &arg["--manifest=".len()..];
                if val.is_empty() {
                    return Err("`--manifest=` requires a non-empty path".to_string());
                }
                manifest = Some(val.to_string());
            }
            "--pubkey" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        "`--pubkey` requires a base64 minisign public key".to_string()
                    })?;
                pubkey = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--pubkey=") => {
                let val = &arg["--pubkey=".len()..];
                if val.is_empty() {
                    return Err("`--pubkey=` requires a non-empty value".to_string());
                }
                pubkey = Some(val.to_string());
            }
            other => {
                return Err(format!("unknown option `{other}` for `wl update check`"));
            }
        }
        i += 1;
    }
    Ok(UpdateCommand::Check {
        json,
        channel,
        manifest,
        pubkey,
    })
}

fn parse_apply(args: &[OsString]) -> Result<UpdateCommand, String> {
    let mut yes = false;
    let mut force = false;
    let mut json = false;
    let mut channel: Option<String> = None;
    let mut manifest: Option<String> = None;
    let mut pubkey: Option<String> = None;
    let mut bin_dir: Option<String> = None;
    let mut payload: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `wl update apply`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(UpdateCommand::Help(UPDATE_USAGE)),
            "-y" | "--yes" => yes = true,
            "--force" => force = true,
            "--json" => json = true,
            "--channel" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "`--channel` requires a value".to_string())?;
                channel = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--channel=") => {
                let val = &arg["--channel=".len()..];
                if val.is_empty() {
                    return Err("`--channel=` requires a non-empty value".to_string());
                }
                channel = Some(val.to_string());
            }
            "--manifest" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "`--manifest` requires a path".to_string())?;
                manifest = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--manifest=") => {
                let val = &arg["--manifest=".len()..];
                if val.is_empty() {
                    return Err("`--manifest=` requires a non-empty path".to_string());
                }
                manifest = Some(val.to_string());
            }
            "--pubkey" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        "`--pubkey` requires a base64 minisign public key".to_string()
                    })?;
                pubkey = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--pubkey=") => {
                let val = &arg["--pubkey=".len()..];
                if val.is_empty() {
                    return Err("`--pubkey=` requires a non-empty value".to_string());
                }
                pubkey = Some(val.to_string());
            }
            "--bin-dir" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "`--bin-dir` requires a directory path".to_string())?;
                bin_dir = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--bin-dir=") => {
                let val = &arg["--bin-dir=".len()..];
                if val.is_empty() {
                    return Err("`--bin-dir=` requires a non-empty directory path".to_string());
                }
                bin_dir = Some(val.to_string());
            }
            "--payload" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "`--payload` requires a file path".to_string())?;
                payload = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--payload=") => {
                let val = &arg["--payload=".len()..];
                if val.is_empty() {
                    return Err("`--payload=` requires a non-empty file path".to_string());
                }
                payload = Some(val.to_string());
            }
            other => {
                return Err(format!("unknown option `{other}` for `wl update apply`"));
            }
        }
        i += 1;
    }
    Ok(UpdateCommand::Apply {
        yes,
        force,
        json,
        channel,
        manifest,
        pubkey,
        bin_dir,
        payload,
    })
}

fn read_non_symlink_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("cannot access '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink path '{}'", path.display()));
    }
    if !meta.file_type().is_file() {
        return Err(format!("'{}' is not a regular file", path.display()));
    }
    std::fs::read(path).map_err(|e| format!("failed to read '{}': {e}", path.display()))
}

fn resolve_channel(raw: Option<&str>) -> Result<ReleaseChannel, String> {
    match raw {
        Some(s) => ReleaseChannel::parse(s).map_err(|e| e.to_string()),
        None => Ok(load_channel().unwrap_or(ReleaseChannel::OssStable)),
    }
}

fn resolve_keyring(pubkey_override: Option<&str>) -> Result<UpdaterKeyring, String> {
    match pubkey_override {
        Some(pk) if TEST_OVERRIDES_ENABLED => {
            UpdaterKeyring::single(pk).map_err(|e| format!("invalid --pubkey value: {e}"))
        }
        Some(_) => Err(test_override_refusal(&["--pubkey"])),
        None => compiled_updater_keyring().map_err(|e| e.to_string()),
    }
}

fn select_manifest_target_key(manifest_json: &str) -> String {
    if let Ok(parsed) = serde_json::from_str::<ChannelManifest>(manifest_json) {
        if let Some(key) = resolve_headless_suite_target_key(&parsed, std::env::consts::ARCH) {
            return key.to_string();
        }
    }
    current_updater_target().to_string()
}

fn default_entitlement(channel: ReleaseChannel) -> LabsEntitlementState {
    if channel.requires_labs_entitlement() {
        LabsEntitlementState::NotEntitled {
            reason: "Labs channels require a verified Waylode Labs account entitlement".to_string(),
        }
    } else {
        LabsEntitlementState::NotEntitled {
            reason: "OSS channel does not require Labs entitlement".to_string(),
        }
    }
}

fn emit_check_report(report: &UpdateCheckReport, json: bool) -> i32 {
    if json {
        let rendered = serde_json::to_string_pretty(report)
            .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":{e:?}}}"));
        let _ = writeln!(std::io::stdout().lock(), "{rendered}");
    } else {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(
            out,
            "Waylode v{} (install_method={}, channel={})",
            report.current_version, report.install_method, report.channel
        );
        if let Some(err) = &report.error {
            let mut err_out = std::io::stderr().lock();
            let _ = writeln!(err_out, "wl update check: {err}");
            if let Some(asset) = &report.recommended_asset {
                let _ = writeln!(err_out, "Release page: {}", report.release_url);
                let _ = writeln!(err_out, "Suite archive: {asset}");
            }
        } else if report.update_available {
            let _ = writeln!(
                out,
                "Update available: {} -> {} (target={})",
                report.current_version, report.latest_version, report.target
            );
            if let Some(asset) = &report.recommended_asset {
                let _ = writeln!(out, "Suite archive: {asset}");
            }
            if report.self_swap_supported {
                let _ = writeln!(out, "Run `wl update apply` to upgrade in place.");
            }
        } else {
            let _ = writeln!(out, "Up to date (latest={}).", report.latest_version);
        }
    }
    if report.ok {
        0
    } else {
        1
    }
}

fn run_check(
    json: bool,
    channel_arg: Option<&str>,
    manifest_arg: Option<&str>,
    pubkey_arg: Option<&str>,
) -> i32 {
    let install_method = detect_install_method().to_string();
    let install_kind = InstallKind::from_install_method(&install_method);
    let channel = match resolve_channel(channel_arg) {
        Ok(c) => c,
        Err(err) => {
            return emit_check_report(
                &UpdateCheckReport {
                    ok: false,
                    checked: false,
                    install_method,
                    install_kind,
                    self_swap_supported: install_kind.supports_self_swap(),
                    channel: channel_arg.unwrap_or("oss-stable").to_string(),
                    current_version: CURRENT_VERSION.to_string(),
                    latest_version: String::new(),
                    update_available: false,
                    target: current_updater_target().to_string(),
                    recommended_asset: None,
                    asset_url: None,
                    sha256: None,
                    release_url: crate::updates::releases_url(),
                    error: Some(err),
                },
                json,
            );
        }
    };

    if let Some(manifest_path) = manifest_arg {
        let manifest_bytes = match read_non_symlink_bytes(Path::new(manifest_path)) {
            Ok(b) => b,
            Err(err) => {
                return emit_check_report(
                    &UpdateCheckReport {
                        ok: false,
                        checked: false,
                        install_method,
                        install_kind,
                        self_swap_supported: install_kind.supports_self_swap(),
                        channel: channel.as_str().to_string(),
                        current_version: CURRENT_VERSION.to_string(),
                        latest_version: String::new(),
                        update_available: false,
                        target: current_updater_target().to_string(),
                        recommended_asset: None,
                        asset_url: None,
                        sha256: None,
                        release_url: crate::updates::releases_url(),
                        error: Some(err),
                    },
                    json,
                );
            }
        };
        let manifest_json = match String::from_utf8(manifest_bytes) {
            Ok(s) => s,
            Err(e) => {
                return emit_check_report(
                    &UpdateCheckReport {
                        ok: false,
                        checked: false,
                        install_method,
                        install_kind,
                        self_swap_supported: install_kind.supports_self_swap(),
                        channel: channel.as_str().to_string(),
                        current_version: CURRENT_VERSION.to_string(),
                        latest_version: String::new(),
                        update_available: false,
                        target: current_updater_target().to_string(),
                        recommended_asset: None,
                        asset_url: None,
                        sha256: None,
                        release_url: crate::updates::releases_url(),
                        error: Some(format!("manifest is not valid UTF-8: {e}")),
                    },
                    json,
                );
            }
        };
        let keyring = match resolve_keyring(pubkey_arg) {
            Ok(k) => k,
            Err(err) => {
                return emit_check_report(
                    &UpdateCheckReport {
                        ok: false,
                        checked: false,
                        install_method,
                        install_kind,
                        self_swap_supported: install_kind.supports_self_swap(),
                        channel: channel.as_str().to_string(),
                        current_version: CURRENT_VERSION.to_string(),
                        latest_version: String::new(),
                        update_available: false,
                        target: current_updater_target().to_string(),
                        recommended_asset: None,
                        asset_url: None,
                        sha256: None,
                        release_url: crate::updates::releases_url(),
                        error: Some(err),
                    },
                    json,
                );
            }
        };
        let target_key = select_manifest_target_key(&manifest_json);
        let policy = load_enterprise_policy();
        let entitlement = default_entitlement(channel);
        let install_id = local_install_id();
        return match evaluate_channel_manifest_with_keyring(
            &manifest_json,
            CURRENT_VERSION,
            channel,
            channel,
            &target_key,
            &keyring,
            &install_id,
            ChannelCheckMode::Manual,
            &policy,
            &entitlement,
            DowngradePolicy::Disallow,
        ) {
            Ok(decision) => emit_check_report(
                &UpdateCheckReport {
                    ok: true,
                    checked: true,
                    install_method,
                    install_kind,
                    self_swap_supported: install_kind.supports_self_swap(),
                    channel: channel.as_str().to_string(),
                    current_version: CURRENT_VERSION.to_string(),
                    latest_version: decision.validated.version.clone(),
                    update_available: decision.offer_update,
                    target: target_key,
                    recommended_asset: Some(decision.installer_file),
                    asset_url: Some(decision.validated.url),
                    sha256: Some(decision.validated.sha256),
                    release_url: decision.notes_url,
                    error: None,
                },
                json,
            ),
            Err(err) => emit_check_report(
                &UpdateCheckReport {
                    ok: false,
                    checked: false,
                    install_method,
                    install_kind,
                    self_swap_supported: install_kind.supports_self_swap(),
                    channel: channel.as_str().to_string(),
                    current_version: CURRENT_VERSION.to_string(),
                    latest_version: String::new(),
                    update_available: false,
                    target: target_key,
                    recommended_asset: None,
                    asset_url: None,
                    sha256: None,
                    release_url: crate::updates::releases_url(),
                    error: Some(err.to_string()),
                },
                json,
            ),
        };
    }

    let check = check_for_update_with_options(channel, true);
    let ok = check.checked && check.error.is_none();
    emit_check_report(
        &UpdateCheckReport {
            ok,
            checked: check.checked,
            install_method: check.install_method,
            install_kind,
            self_swap_supported: install_kind.supports_self_swap(),
            channel: check.channel,
            current_version: check.current_version,
            latest_version: check.latest_version,
            update_available: check.update_available,
            target: current_updater_target().to_string(),
            recommended_asset: check.recommended_asset,
            asset_url: None,
            sha256: None,
            release_url: check.release_url,
            error: check.error,
        },
        json,
    )
}

fn emit_apply_report(report: &UpdateApplyReport, json: bool) -> i32 {
    if json {
        let rendered = serde_json::to_string_pretty(report)
            .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":{e:?}}}"));
        let _ = writeln!(std::io::stdout().lock(), "{rendered}");
    } else if report.deferred_busy {
        let mut err_out = std::io::stderr().lock();
        if report.defer_reasons.is_empty() {
            let _ = writeln!(
                err_out,
                "wl update apply: deferred due to active workloads."
            );
        } else {
            let _ = writeln!(
                err_out,
                "wl update apply: deferred due to active workloads: {}",
                report.defer_reasons.join(", ")
            );
        }
        let _ = writeln!(
            err_out,
            "wl update apply: installed binaries in {} were left untouched (pass --force to override busy deferral).",
            report.bin_dir
        );
    } else if let Some(err) = &report.error {
        let _ = writeln!(std::io::stderr().lock(), "wl update apply: {err}");
        if report.rolled_back {
            let _ = writeln!(
                std::io::stderr().lock(),
                "wl update apply: previous suite binaries in {} were restored.",
                report.bin_dir
            );
        }
    } else if report.up_to_date {
        let _ = writeln!(
            std::io::stdout().lock(),
            "Waylode v{} is already up to date (latest={}).",
            report.current_version,
            report.target_version
        );
    } else {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(
            out,
            "Updated Waylode suite in {} from {} to {}.",
            report.bin_dir, report.current_version, report.target_version
        );
        if report.daemon_restarted {
            let _ = writeln!(
                out,
                "Restarted wayloded on v{} (waylode-ptyd terminals preserved).",
                report.target_version
            );
        }
    }
    if report.ok {
        0
    } else {
        1
    }
}

fn stdin_is_tty() -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::isatty(libc::STDIN_FILENO) == 1 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn confirm_apply(version: &str, bin_dir: &Path) -> Result<bool, String> {
    if !stdin_is_tty() {
        return Ok(true);
    }
    let mut out = std::io::stdout().lock();
    let _ = write!(
        out,
        "Apply Waylode suite update to v{version} in {}? [y/N] ",
        bin_dir.display()
    );
    let _ = out.flush();
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("failed to read confirmation: {e}"))?;
    let trimmed = line.trim().to_ascii_lowercase();
    Ok(trimmed == "y" || trimmed == "yes")
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn resolve_lockfile_staged_dir(
    staging_dir: &Path,
    lock_bytes: &[u8],
    channel: ReleaseChannel,
    custom_base_url: Option<&str>,
) -> Result<PathBuf, UpdaterError> {
    let raw = std::str::from_utf8(lock_bytes).map_err(|e| {
        UpdaterError::InvalidManifestJson(format!("suite-lock.json is not UTF-8: {e}"))
    })?;
    let lock = parse_and_validate_suite_lockfile(raw)?;
    let musl_target = crate::desktop::updater::headless_suite_musl_target(std::env::consts::ARCH)?;
    let target_entry = lock
        .targets
        .get(musl_target)
        .ok_or_else(|| UpdaterError::MissingPlatform(musl_target.to_string()))?;

    let extracted_dir = staging_dir.join("suite-lock-extracted");
    let _ = std::fs::remove_dir_all(&extracted_dir);
    std::fs::create_dir_all(&extracted_dir).map_err(|e| {
        UpdaterError::StagingIo(format!(
            "failed to create suite lock staging dir '{}': {e}",
            extracted_dir.display()
        ))
    })?;

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| UpdaterError::Network(format!("failed to create async runtime: {e}")))?;
    let client = updater_http_client(Duration::from_secs(120))?;
    let broker_origin = configured_broker_origin();

    for asset in &target_entry.assets {
        let url = validate_updater_url(
            &asset.url,
            channel,
            custom_base_url,
            broker_origin.as_deref(),
        )?;
        let bytes = rt.block_on(async {
            let mut resp = client
                .get(&url)
                .send()
                .await
                .map_err(|e| UpdaterError::Network(format!("asset download failed: {e}")))?;
            if !resp.status().is_success() {
                return Err(UpdaterError::Network(format!(
                    "asset '{}' download returned HTTP {}",
                    asset.name,
                    resp.status()
                )));
            }
            if let Some(len) = resp.content_length() {
                if len > MAX_PAYLOAD_BYTES {
                    return Err(UpdaterError::PayloadTooLarge {
                        size: len,
                        max: MAX_PAYLOAD_BYTES,
                    });
                }
            }
            let mut buf = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| UpdaterError::Network(format!("asset read failed: {e}")))?
            {
                if (buf.len() as u64).saturating_add(chunk.len() as u64) > MAX_PAYLOAD_BYTES {
                    return Err(UpdaterError::PayloadTooLarge {
                        size: (buf.len() as u64).saturating_add(chunk.len() as u64),
                        max: MAX_PAYLOAD_BYTES,
                    });
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(buf)
        })?;
        let actual_sha = sha256_hex(&bytes);
        if actual_sha != asset.sha256.trim().to_ascii_lowercase() {
            return Err(UpdaterError::PayloadDigestMismatch {
                expected: asset.sha256.clone(),
                actual: actual_sha,
            });
        }
        if asset.format == "tar.gz" {
            extract_suite_tar_gz_safe(&bytes, &extracted_dir)?;
        } else if asset.format == "binary" {
            let bin_name = asset.binaries.first().ok_or_else(|| {
                UpdaterError::InvalidManifestJson(format!(
                    "binary asset '{}' missing binary name",
                    asset.name
                ))
            })?;
            let out_path = extracted_dir.join(bin_name);
            std::fs::write(&out_path, &bytes).map_err(|e| {
                UpdaterError::StagingIo(format!("failed to write '{}': {e}", out_path.display()))
            })?;
        } else {
            return Err(UpdaterError::StagingIo(format!(
                "unsupported Linux suite archive format '{}'",
                asset.format
            )));
        }
    }
    Ok(extracted_dir)
}

/// Runs the new `wl` in `bin_dir`: what a swap must pass before it is kept.
pub(crate) fn verify_swapped_suite_health(bin_dir: &Path) -> Result<(), String> {
    let wl_path = bin_dir.join("wl");
    if !wl_path.exists() {
        return Err(format!(
            "post-swap health check failed: '{}' is missing",
            wl_path.display()
        ));
    }
    let wl_str = wl_path.to_string_lossy().into_owned();
    let out = capture_command(&wl_str, &["--version"], None, Duration::from_secs(5), &[]).map_err(
        |e| {
            format!(
                "failed to execute `{wl_str} --version`: {}",
                e.into_message()
            )
        },
    )?;
    if !out.success {
        return Err(format!(
            "`{wl_str} --version` exited with status {}: {}",
            out.status_code,
            out.stderr_text().trim()
        ));
    }
    Ok(())
}

/// Result of probing a live `wayloded` socket before swapping suite binaries.
enum DaemonWorkloadProbe {
    /// No `wayloded` process is listening (offline or stopped host).
    NotRunning,
    /// A live `wayloded` answered `daemon.workload_status`.
    Running {
        socket_path: PathBuf,
        status: WorkloadStatusResult,
    },
    /// `wayloded.sock` accepted a connection, but `daemon.workload_status`
    /// failed or is unsupported. Callers fail closed unless `--force` is set.
    ProbeFailed { socket_path: PathBuf, error: String },
}

fn probe_running_daemon_workload() -> DaemonWorkloadProbe {
    let Ok(socket_path) = resolve_socket_path(None) else {
        return DaemonWorkloadProbe::NotRunning;
    };
    match call_daemon_rpc_with_timeout(
        "daemon.workload_status",
        serde_json::json!({}),
        Some(&socket_path),
        Duration::from_secs(5),
    ) {
        Ok(value) => match serde_json::from_value::<WorkloadStatusResult>(value) {
            Ok(status) if status.ok => DaemonWorkloadProbe::Running {
                socket_path,
                status,
            },
            Ok(_) => DaemonWorkloadProbe::ProbeFailed {
                socket_path,
                error: "wayloded daemon.workload_status returned ok=false".to_string(),
            },
            Err(err) => DaemonWorkloadProbe::ProbeFailed {
                socket_path,
                error: format!("invalid daemon.workload_status response: {err}"),
            },
        },
        Err(DaemonRpcError::Unavailable(_)) => DaemonWorkloadProbe::NotRunning,
        Err(DaemonRpcError::RpcFailed(error)) => {
            DaemonWorkloadProbe::ProbeFailed { socket_path, error }
        }
    }
}

#[cfg(unix)]
fn socket_accepts_connections(socket_path: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(socket_path).is_ok()
}

#[cfg(not(unix))]
fn socket_accepts_connections(_socket_path: &Path) -> bool {
    false
}

#[cfg(unix)]
fn pid_is_alive(pid: u32) -> bool {
    let Ok(pid_i32) = i32::try_from(pid) else {
        return false;
    };
    // SAFETY: `kill(pid, 0)` only checks process existence/permission without
    // delivering a signal.
    let rc = unsafe { libc::kill(pid_i32, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn pid_is_alive(_pid: u32) -> bool {
    false
}

/// Post-swap health verification for `wl update apply`:
/// 1. Runs `verify_swapped_suite_health(bin_dir)` (`wl --version`).
/// 2. If `wayloded` was running before the swap, drains and shuts down the old
///    daemon, launches (or awaits a supervisor launching) the upgraded
///    `wayloded`, and confirms `daemon.ping` reports `target_version`.
///    Any failure returns `Err(...)`, triggering `rollback_suite_binaries`.
fn verify_swapped_suite_health_with_daemon(
    bin_dir: &Path,
    target_version: &str,
    daemon_target: Option<(&Path, Option<u32>)>,
    daemon_restarted: &mut bool,
) -> Result<(), String> {
    verify_swapped_suite_health(bin_dir)?;

    let Some((socket_path, old_pid)) = daemon_target else {
        return Ok(());
    };

    // 1. Drain and shut down the previously running `wayloded`.
    let drain_res = call_daemon_rpc_with_timeout(
        "daemon.drain_and_shutdown",
        serde_json::json!({ "timeout_ms": 5_000 }),
        Some(socket_path),
        Duration::from_secs(7),
    );
    match drain_res {
        Ok(_) | Err(DaemonRpcError::Unavailable(_)) => {}
        Err(DaemonRpcError::RpcFailed(msg)) if msg.contains("method_not_found") => {
            // Upgrading from an older `wayloded` under `--force`: fall back to
            // legacy `daemon.shutdown`.
            if let Err(DaemonRpcError::RpcFailed(shut_err)) = call_daemon_rpc_with_timeout(
                "daemon.shutdown",
                serde_json::json!({}),
                Some(socket_path),
                Duration::from_secs(5),
            ) {
                return Err(format!(
                    "failed to shut down previous wayloded before restart: {shut_err}"
                ));
            }
        }
        Err(DaemonRpcError::RpcFailed(msg)) => {
            return Err(format!(
                "failed to drain previous wayloded before restart: {msg}"
            ));
        }
    }

    // 2. Wait for the old daemon to stop listening and release its process lock.
    let stop_deadline = Instant::now() + Duration::from_secs(5);
    while socket_accepts_connections(socket_path) && Instant::now() < stop_deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    if socket_accepts_connections(socket_path) {
        return Err(format!(
            "timed out waiting for previous wayloded to close '{}'",
            socket_path.display()
        ));
    }
    if let Some(pid) = old_pid {
        let exit_deadline = Instant::now() + Duration::from_secs(2);
        while pid_is_alive(pid) && Instant::now() < exit_deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    // 3. Give an external supervisor (systemd/launchd) a brief window to
    //    respawn `wayloded`; otherwise spawn the upgraded binary directly.
    std::thread::sleep(Duration::from_millis(100));
    let mut spawned_pid: Option<u32> = None;
    if !socket_accepts_connections(socket_path) {
        let wayloded_path = bin_dir.join("wayloded");
        if !wayloded_path.exists() {
            return Err(format!(
                "post-swap daemon restart failed: '{}' is missing",
                wayloded_path.display()
            ));
        }
        let args = [
            OsString::from("--listen"),
            OsString::from("--socket"),
            socket_path.as_os_str().to_os_string(),
        ];
        let pid = crate::procguard::spawn_detached(&wayloded_path, &args).map_err(|e| {
            format!(
                "failed to launch upgraded wayloded '{}': {e}",
                wayloded_path.display()
            )
        })?;
        spawned_pid = Some(pid);
    }

    // 4. Poll `daemon.ping` until the upgraded `wayloded` reports `target_version`.
    let ping_deadline = Instant::now() + Duration::from_secs(5);
    let mut last_err = "daemon did not become ready before timeout".to_string();
    while Instant::now() < ping_deadline {
        match call_daemon_rpc_with_timeout(
            "daemon.ping",
            serde_json::json!({}),
            Some(socket_path),
            Duration::from_secs(2),
        ) {
            Ok(val) => match serde_json::from_value::<PingResult>(val) {
                Ok(ping) if ping.ok && ping.version == target_version => {
                    *daemon_restarted = true;
                    return Ok(());
                }
                Ok(ping) => {
                    last_err = format!(
                        "upgraded wayloded reported version '{}' (expected '{target_version}')",
                        ping.version
                    );
                }
                Err(err) => {
                    last_err =
                        format!("invalid daemon.ping response from upgraded wayloded: {err}");
                }
            },
            Err(err) => {
                last_err = err.into_message();
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // Best-effort cleanup of a newly spawned daemon that failed verification so
    // rollback does not leave a broken background process behind.
    if let Some(pid) = spawned_pid {
        let _ = call_daemon_rpc_with_timeout(
            "daemon.shutdown",
            serde_json::json!({}),
            Some(socket_path),
            Duration::from_millis(500),
        );
        let _ = crate::procguard::terminate_process(pid, "wayloded post-swap health rollback");
    }

    Err(format!(
        "upgraded wayloded failed post-swap health verification for v{target_version}: {last_err}"
    ))
}

/// Whether `wl update apply` may go on: only from a headless Linux suite. The
/// integration tests run `wl` from Cargo's target folder, which is no install
/// at all, so a debug build given a local `--payload` is let through; a release
/// build refuses that flag, and this never asks it.
fn require_suite_install(
    install_kind: InstallKind,
    local_payload: bool,
    overrides_enabled: bool,
) -> Result<(), UpdaterError> {
    if overrides_enabled && local_payload {
        return Ok(());
    }
    install_kind.require_self_swap()
}

/// The channel manifest `apply` works from: the test-only file, or the one the
/// channel publishes.
///
/// The enterprise policy is asked first, so a machine whose updates are off (or
/// whose policy did not validate) neither reads a manifest nor sends a request.
fn apply_manifest(
    policy: &PolicyLoadOutcome,
    channel: ReleaseChannel,
    manifest_arg: Option<&str>,
) -> Result<String, String> {
    if let Some(refused) = updates_disabled_by_policy(policy) {
        return Err(refused.to_string());
    }
    if let Some(path) = manifest_arg {
        return read_non_symlink_bytes(Path::new(path))
            .and_then(|b| String::from_utf8(b).map_err(|e| format!("manifest not UTF-8: {e}")));
    }
    let custom_base = match policy {
        PolicyLoadOutcome::Loaded { policy, .. } => policy.custom_update_base_url.as_deref(),
        _ => None,
    };
    let url = channel.manifest_url(custom_base);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to initialize async runtime: {e}"))?;
    let client = updater_http_client(Duration::from_secs(20)).map_err(|e| e.to_string())?;
    rt.block_on(async {
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("manifest fetch failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("manifest fetch returned HTTP {}", resp.status()));
        }
        resp.text()
            .await
            .map_err(|e| format!("failed to read manifest body: {e}"))
    })
}

#[allow(clippy::too_many_arguments)]
fn run_apply(
    yes: bool,
    force: bool,
    json: bool,
    channel_arg: Option<&str>,
    manifest_arg: Option<&str>,
    pubkey_arg: Option<&str>,
    bin_dir_arg: Option<&str>,
    payload_arg: Option<&str>,
) -> i32 {
    let install_method = detect_install_method().to_string();
    let install_kind = InstallKind::from_install_method(&install_method);
    let bin_dir = match bin_dir_arg {
        Some(p) => PathBuf::from(p),
        None => match std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
        {
            Some(dir) => dir,
            None => {
                return emit_apply_report(
                    &UpdateApplyReport::failure(
                        install_method,
                        install_kind,
                        channel_arg.unwrap_or("oss-stable").to_string(),
                        String::new(),
                        String::new(),
                        "cannot determine current binary directory; pass --bin-dir".to_string(),
                    ),
                    json,
                );
            }
        },
    };
    let bin_dir_str = bin_dir.to_string_lossy().into_owned();

    // Only the headless Linux suite is updated in place. Refused before anything
    // is downloaded, staged or read.
    if let Err(err) =
        require_suite_install(install_kind, payload_arg.is_some(), TEST_OVERRIDES_ENABLED)
    {
        return emit_apply_report(
            &UpdateApplyReport::failure(
                install_method,
                install_kind,
                channel_arg.unwrap_or("oss-stable").to_string(),
                String::new(),
                bin_dir_str,
                err.to_string(),
            ),
            json,
        );
    }

    let channel = match resolve_channel(channel_arg) {
        Ok(c) => c,
        Err(err) => {
            return emit_apply_report(
                &UpdateApplyReport::failure(
                    install_method,
                    install_kind,
                    channel_arg.unwrap_or("oss-stable").to_string(),
                    String::new(),
                    bin_dir_str,
                    err,
                ),
                json,
            );
        }
    };

    let keyring = match resolve_keyring(pubkey_arg) {
        Ok(k) => k,
        Err(err) => {
            return emit_apply_report(
                &UpdateApplyReport::failure(
                    install_method,
                    install_kind,
                    channel.as_str().to_string(),
                    String::new(),
                    bin_dir_str,
                    err,
                ),
                json,
            );
        }
    };

    let policy = load_enterprise_policy();
    let entitlement = default_entitlement(channel);

    let manifest_json = match apply_manifest(&policy, channel, manifest_arg) {
        Ok(s) => s,
        Err(err) => {
            return emit_apply_report(
                &UpdateApplyReport::failure(
                    install_method,
                    install_kind,
                    channel.as_str().to_string(),
                    String::new(),
                    bin_dir_str,
                    err,
                ),
                json,
            );
        }
    };

    let target_key = select_manifest_target_key(&manifest_json);
    let install_id = local_install_id();
    let decision = match evaluate_channel_manifest_with_keyring(
        &manifest_json,
        CURRENT_VERSION,
        channel,
        channel,
        &target_key,
        &keyring,
        &install_id,
        ChannelCheckMode::Manual,
        &policy,
        &entitlement,
        DowngradePolicy::Disallow,
    ) {
        Ok(d) => d,
        Err(err) => {
            return emit_apply_report(
                &UpdateApplyReport::failure(
                    install_method,
                    install_kind,
                    channel.as_str().to_string(),
                    String::new(),
                    bin_dir_str,
                    err.to_string(),
                ),
                json,
            );
        }
    };

    if !decision.offer_update {
        return emit_apply_report(
            &UpdateApplyReport {
                ok: true,
                applied: false,
                rolled_back: false,
                up_to_date: true,
                deferred_busy: false,
                defer_reasons: Vec::new(),
                daemon_restarted: false,
                install_method,
                install_kind,
                channel: channel.as_str().to_string(),
                current_version: CURRENT_VERSION.to_string(),
                target_version: decision.validated.version,
                bin_dir: bin_dir_str,
                backup_path: None,
                error: None,
            },
            json,
        );
    }

    if !yes {
        match confirm_apply(&decision.validated.version, &bin_dir) {
            Ok(true) => {}
            Ok(false) => {
                return emit_apply_report(
                    &UpdateApplyReport::failure(
                        install_method,
                        install_kind,
                        channel.as_str().to_string(),
                        decision.validated.version,
                        bin_dir_str,
                        "update cancelled by user".to_string(),
                    ),
                    json,
                );
            }
            Err(err) => {
                return emit_apply_report(
                    &UpdateApplyReport::failure(
                        install_method,
                        install_kind,
                        channel.as_str().to_string(),
                        decision.validated.version,
                        bin_dir_str,
                        err,
                    ),
                    json,
                );
            }
        }
    }

    let custom_base = match &policy {
        crate::enterprise_policy::PolicyLoadOutcome::Loaded { policy, .. } => {
            policy.custom_update_base_url.as_deref()
        }
        _ => None,
    };

    let staging_dir = match default_staging_dir() {
        Ok(d) => d,
        Err(err) => {
            return emit_apply_report(
                &UpdateApplyReport::failure(
                    install_method,
                    install_kind,
                    channel.as_str().to_string(),
                    decision.validated.version,
                    bin_dir_str,
                    err.to_string(),
                ),
                json,
            );
        }
    };

    let parsed_manifest: ChannelManifest = match serde_json::from_str(&manifest_json) {
        Ok(m) => m,
        Err(e) => {
            return emit_apply_report(
                &UpdateApplyReport::failure(
                    install_method,
                    install_kind,
                    channel.as_str().to_string(),
                    decision.validated.version,
                    bin_dir_str,
                    format!("malformed manifest: {e}"),
                ),
                json,
            );
        }
    };

    let mut staged: StagedUpdate =
        if let Some(platform_entry) = parsed_manifest.platforms.get(&target_key) {
            let target = VerifiedUpdaterTarget {
                version: decision.validated.version.clone(),
                channel,
                platform: target_key,
                url: decision.validated.url.clone(),
                signature: platform_entry.signature.clone(),
                sha256: decision.validated.sha256.clone(),
                file_name: decision.installer_file.clone(),
                notes_url: decision.notes_url.clone(),
                critical: decision.critical,
            };
            match payload_arg {
                Some(path) => {
                    let bytes = match read_non_symlink_bytes(Path::new(path)) {
                        Ok(b) => b,
                        Err(err) => {
                            return emit_apply_report(
                                &UpdateApplyReport::failure(
                                    install_method,
                                    install_kind,
                                    channel.as_str().to_string(),
                                    target.version,
                                    bin_dir_str,
                                    err,
                                ),
                                json,
                            );
                        }
                    };
                    let verified_key = keyring
                        .keys()
                        .into_iter()
                        .find(|k| {
                            verify_minisign_signature(
                                k,
                                &target.signature,
                                &bytes,
                                &target.file_name,
                                &target.version,
                            )
                            .is_ok()
                        })
                        .unwrap_or(keyring.active.as_str());
                    match stage_verified_payload(
                        &staging_dir,
                        &target,
                        &bytes,
                        verified_key,
                        &entitlement,
                        decision.is_downgrade,
                    ) {
                        Ok(s) => s,
                        Err(err) => {
                            return emit_apply_report(
                                &UpdateApplyReport::failure(
                                    install_method,
                                    install_kind,
                                    channel.as_str().to_string(),
                                    target.version,
                                    bin_dir_str,
                                    err.to_string(),
                                ),
                                json,
                            );
                        }
                    }
                }
                None => {
                    let res = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|e| {
                            UpdaterError::Network(format!("failed to create async runtime: {e}"))
                        })
                        .and_then(|rt| {
                            rt.block_on(download_and_stage_update_with_keyring(
                                &staging_dir,
                                &target,
                                &keyring,
                                &policy,
                                &entitlement,
                                decision.is_downgrade,
                            ))
                        });
                    match res {
                        Ok(s) => s,
                        Err(err) => {
                            return emit_apply_report(
                                &UpdateApplyReport::failure(
                                    install_method,
                                    install_kind,
                                    channel.as_str().to_string(),
                                    target.version,
                                    bin_dir_str,
                                    err.to_string(),
                                ),
                                json,
                            );
                        }
                    }
                }
            }
        } else {
            // Desktop-only channel manifest: resolve the headless Linux suite
            // archive through Sigstore-verified `suite-lock.json`.
            let expected_asset =
                headless_suite_archive_name(&decision.validated.version, std::env::consts::ARCH)
                    .unwrap_or_else(|| decision.installer_file.clone());
            // The verified channel: a policy pin can differ from the one asked
            // for. No broker config is loaded, so the session token stays
            // local: this command never holds a Labs entitlement.
            let effective_channel = decision.validated.channel;
            let res = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| UpdaterError::Network(format!("failed to create async runtime: {e}")))
                .and_then(|rt| {
                    rt.block_on(async {
                        let asset = fetch_and_verify_headless_suite_asset_async(
                            &decision.validated.version,
                            std::env::consts::ARCH,
                            effective_channel,
                            custom_base,
                            None,
                        )
                        .await?;
                        let extracted_dir = download_and_extract_verified_suite_asset_async(
                            &staging_dir,
                            &asset,
                            effective_channel,
                            custom_base,
                            None,
                        )
                        .await?;
                        Ok((asset, extracted_dir))
                    })
                });
            match res {
                Ok((asset, extracted_dir)) => StagedUpdate {
                    version: decision.validated.version.clone(),
                    channel: effective_channel,
                    platform: target_key,
                    file_name: asset.name,
                    sha256: asset.sha256,
                    signature: String::new(),
                    staged_path: extracted_dir,
                    size_bytes: 0,
                    staged_at_unix: 0,
                    is_downgrade: decision.is_downgrade,
                },
                Err(err) => {
                    return emit_apply_report(
                        &UpdateApplyReport::failure(
                            install_method,
                            install_kind,
                            channel.as_str().to_string(),
                            decision.validated.version,
                            bin_dir_str,
                            format!(
                                "{err}; download {expected_asset} manually from {}",
                                decision.notes_url
                            ),
                        ),
                        json,
                    );
                }
            }
        };

    if staged.file_name == "suite-lock.json" {
        match read_non_symlink_bytes(&staged.staged_path)
            .map_err(UpdaterError::StagingIo)
            .and_then(|bytes| {
                resolve_lockfile_staged_dir(&staging_dir, &bytes, channel, custom_base)
            }) {
            Ok(extracted_dir) => {
                staged.staged_path = extracted_dir;
            }
            Err(err) => {
                return emit_apply_report(
                    &UpdateApplyReport::failure(
                        install_method,
                        install_kind,
                        channel.as_str().to_string(),
                        staged.version,
                        bin_dir_str,
                        err.to_string(),
                    ),
                    json,
                );
            }
        }
    }

    // Probe local on-disk host workloads and merge live `wayloded` workload
    // counts when `wayloded.sock` is listening. Fail closed when the socket
    // accepts connections but `daemon.workload_status` fails or is unsupported,
    // unless `--force` is set.
    let mut workload = collect_local_busy_workload_snapshot();
    let mut daemon_active_rpcs = 0usize;
    let daemon_target: Option<(PathBuf, Option<u32>)> = match probe_running_daemon_workload() {
        DaemonWorkloadProbe::NotRunning => None,
        DaemonWorkloadProbe::Running {
            socket_path,
            status,
        } => {
            workload.active_git_mutations = workload
                .active_git_mutations
                .saturating_add(status.active_git_mutations);
            daemon_active_rpcs = status.active_rpc_count;
            Some((socket_path, Some(status.pid)))
        }
        DaemonWorkloadProbe::ProbeFailed { socket_path, error } => {
            if !force {
                let reason = format!("wayloded workload probe failed: {error}");
                return emit_apply_report(
                    &UpdateApplyReport {
                        ok: false,
                        applied: false,
                        rolled_back: false,
                        up_to_date: false,
                        deferred_busy: true,
                        defer_reasons: vec![reason.clone()],
                        daemon_restarted: false,
                        install_method,
                        install_kind: InstallKind::LinuxHeadlessSuite,
                        channel: channel.as_str().to_string(),
                        current_version: CURRENT_VERSION.to_string(),
                        target_version: staged.version,
                        bin_dir: bin_dir_str,
                        backup_path: None,
                        error: Some(format!(
                            "refusing update because running wayloded workload status could not be verified ({error}); re-run with --force to override"
                        )),
                    },
                    json,
                );
            }
            Some((socket_path, None))
        }
    };

    if !force && daemon_active_rpcs > 0 {
        let mut reasons = Vec::new();
        if workload.active_build_leases > 0 {
            reasons.push(format!(
                "{} active build lease(s)",
                workload.active_build_leases
            ));
        }
        if workload.active_agent_runs > 0 {
            reasons.push(format!(
                "{} active agent run(s)",
                workload.active_agent_runs
            ));
        }
        if workload.active_git_mutations > 0 {
            reasons.push(format!(
                "{} git mutation(s) in progress",
                workload.active_git_mutations
            ));
        }
        reasons.push(format!("{daemon_active_rpcs} active wayloded RPC(s)"));
        return emit_apply_report(
            &UpdateApplyReport {
                ok: false,
                applied: false,
                rolled_back: false,
                up_to_date: false,
                deferred_busy: true,
                defer_reasons: reasons.clone(),
                daemon_restarted: false,
                install_method,
                install_kind: InstallKind::LinuxHeadlessSuite,
                channel: channel.as_str().to_string(),
                current_version: CURRENT_VERSION.to_string(),
                target_version: staged.version,
                bin_dir: bin_dir_str,
                backup_path: None,
                error: Some(format!(
                    "update deferred because active workloads are running: {}",
                    reasons.join(", ")
                )),
            },
            json,
        );
    }

    // `--force` bypasses only busy-workload deferral; enterprise policy,
    // downgrade refusal, symlink checks, SHA-256, and minisign checks remain
    // enforced inside `apply_staged_update_with_health_check`.
    let effective_workload = if force {
        BusyWorkloadSnapshot::default()
    } else {
        workload
    };

    let target_version_for_health = staged.version.clone();
    let mut daemon_restarted = false;
    let apply_res = apply_staged_update_with_health_check(
        &staging_dir,
        &staged,
        InstallKind::LinuxHeadlessSuite,
        &bin_dir,
        CURRENT_VERSION,
        &keyring,
        &effective_workload,
        &policy,
        |installed_bin_dir| {
            let target_ref = daemon_target
                .as_ref()
                .map(|(sock, pid)| (sock.as_path(), *pid));
            verify_swapped_suite_health_with_daemon(
                installed_bin_dir,
                &target_version_for_health,
                target_ref,
                &mut daemon_restarted,
            )
        },
    );

    match apply_res {
        Ok(outcome) => emit_apply_report(
            &UpdateApplyReport {
                ok: true,
                applied: outcome.applied,
                rolled_back: outcome.rolled_back,
                up_to_date: false,
                deferred_busy: false,
                defer_reasons: Vec::new(),
                daemon_restarted,
                install_method,
                install_kind: outcome.install_kind,
                channel: channel.as_str().to_string(),
                current_version: CURRENT_VERSION.to_string(),
                target_version: outcome.version,
                bin_dir: outcome.install_target,
                backup_path: Some(outcome.backup_path),
                error: None,
            },
            json,
        ),
        Err(UpdaterError::DeferredBusy(reasons)) => emit_apply_report(
            &UpdateApplyReport {
                ok: false,
                applied: false,
                rolled_back: false,
                up_to_date: false,
                deferred_busy: true,
                defer_reasons: reasons.clone(),
                daemon_restarted: false,
                install_method,
                install_kind: InstallKind::LinuxHeadlessSuite,
                channel: channel.as_str().to_string(),
                current_version: CURRENT_VERSION.to_string(),
                target_version: staged.version,
                bin_dir: bin_dir_str,
                backup_path: None,
                error: Some(format!(
                    "update deferred because active workloads are running: {}",
                    reasons.join(", ")
                )),
            },
            json,
        ),
        Err(UpdaterError::SwapRolledBack {
            reason,
            rollback_succeeded,
        }) => emit_apply_report(
            &UpdateApplyReport {
                ok: false,
                applied: false,
                rolled_back: rollback_succeeded,
                up_to_date: false,
                deferred_busy: false,
                defer_reasons: Vec::new(),
                daemon_restarted: false,
                install_method,
                install_kind: InstallKind::LinuxHeadlessSuite,
                channel: channel.as_str().to_string(),
                current_version: CURRENT_VERSION.to_string(),
                target_version: staged.version,
                bin_dir: bin_dir_str,
                backup_path: None,
                error: Some(format!(
                    "post-swap health check failed ({reason}); rollback_succeeded={rollback_succeeded}"
                )),
            },
            json,
        ),
        Err(err) => emit_apply_report(
            &UpdateApplyReport::failure(
                install_method,
                InstallKind::LinuxHeadlessSuite,
                channel.as_str().to_string(),
                staged.version,
                bin_dir_str,
                err.to_string(),
            ),
            json,
        ),
    }
}

pub fn run(cmd: UpdateCommand) -> i32 {
    // `parse` already refuses these; this covers a command built any other way.
    if let Err(err) = gate_test_overrides(&cmd, TEST_OVERRIDES_ENABLED) {
        let _ = writeln!(std::io::stderr().lock(), "wl: {err}");
        return 2;
    }
    match cmd {
        UpdateCommand::Help(text) => {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
            0
        }
        UpdateCommand::Check {
            json,
            channel,
            manifest,
            pubkey,
        } => run_check(
            json,
            channel.as_deref(),
            manifest.as_deref(),
            pubkey.as_deref(),
        ),
        UpdateCommand::Apply {
            yes,
            force,
            json,
            channel,
            manifest,
            pubkey,
            bin_dir,
            payload,
        } => run_apply(
            yes,
            force,
            json,
            channel.as_deref(),
            manifest.as_deref(),
            pubkey.as_deref(),
            bin_dir.as_deref(),
            payload.as_deref(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_update_check_and_apply_options() {
        assert_eq!(
            parse(&os(&["check", "--json", "--channel", "oss-beta"])),
            Ok(UpdateCommand::Check {
                json: true,
                channel: Some("oss-beta".into()),
                manifest: None,
                pubkey: None,
            })
        );
        assert_eq!(
            parse(&os(&[
                "apply",
                "--yes",
                "--force",
                "--json",
                "--bin-dir=/opt/waylode/bin"
            ])),
            Ok(UpdateCommand::Apply {
                yes: true,
                force: true,
                json: true,
                channel: None,
                manifest: None,
                pubkey: None,
                bin_dir: Some("/opt/waylode/bin".into()),
                payload: None,
            })
        );
        assert!(matches!(parse(&os(&[])), Ok(UpdateCommand::Help(_))));
        assert!(matches!(
            parse(&os(&["--help"])),
            Ok(UpdateCommand::Help(_))
        ));
        assert!(parse(&os(&["bogus"])).is_err());
        assert!(parse(&os(&["check", "--unknown"])).is_err());
        assert!(parse(&os(&["apply", "--unknown"])).is_err());
    }

    /// Every spelling of every test-only override, on each subcommand that has it.
    const OVERRIDE_FORMS: [&[&str]; 10] = [
        &["check", "--manifest", "m.json"],
        &["check", "--manifest=m.json"],
        &["check", "--pubkey", "KEY"],
        &["check", "--pubkey=KEY"],
        &["apply", "--manifest", "m.json"],
        &["apply", "--manifest=m.json"],
        &["apply", "--pubkey", "KEY"],
        &["apply", "--pubkey=KEY"],
        &["apply", "--payload", "p.tar.gz"],
        &["apply", "--payload=p.tar.gz"],
    ];

    /// A release build must refuse, with a reason, every override that would
    /// let a caller verify an update against a key of its own choosing.
    #[test]
    fn release_build_refuses_every_test_only_override_flag() {
        for form in OVERRIDE_FORMS {
            let Err(err) = parse_with(&os(form), false) else {
                panic!("release build accepted {form:?}");
            };
            let flag = form[1].split('=').next().unwrap();
            assert!(
                err.contains(flag) && err.contains("test-only") && err.contains("trust root"),
                "{form:?}: {err}"
            );
        }
        let all = parse_with(
            &os(&[
                "apply",
                "--manifest",
                "m.json",
                "--pubkey",
                "KEY",
                "--payload",
                "p.tar.gz",
            ]),
            false,
        )
        .unwrap_err();
        assert!(
            all.starts_with("--manifest, --pubkey, --payload are test-only overrides"),
            "{all}"
        );
        // The release path still accepts every flag that is not an override.
        assert!(parse_with(
            &os(&[
                "apply",
                "--yes",
                "--force",
                "--json",
                "--channel",
                "oss-beta",
                "--bin-dir=/opt/waylode/bin"
            ]),
            false
        )
        .is_ok());
    }

    /// `run` refuses an override however the command was built, and the key
    /// override never reaches the keyring in a release build.
    #[test]
    fn release_gate_covers_commands_not_built_by_parse() {
        let cmd = UpdateCommand::Check {
            json: true,
            channel: None,
            manifest: None,
            pubkey: Some("KEY".into()),
        };
        assert!(gate_test_overrides(&cmd, false).is_err());
        assert!(gate_test_overrides(&cmd, true).is_ok());
        assert!(gate_test_overrides(&UpdateCommand::Help(UPDATE_USAGE), false).is_ok());
        if !TEST_OVERRIDES_ENABLED {
            assert!(resolve_keyring(Some("KEY"))
                .unwrap_err()
                .contains("test-only"));
        }
    }

    /// Only the headless Linux suite is updated in place, whatever `--bin-dir`
    /// names, and a release build has no way past that.
    #[test]
    fn apply_refuses_every_install_but_the_headless_suite() {
        for kind in [
            InstallKind::MacOsAppBundle,
            InstallKind::MacOsTranslocated,
            InstallKind::WindowsNsis,
            InstallKind::WindowsMsi,
            InstallKind::LinuxAppImage,
            InstallKind::PackageManagedDeb,
            InstallKind::PackageManagedRpm,
            InstallKind::Unknown,
        ] {
            assert!(
                require_suite_install(kind, false, true).is_err(),
                "{kind:?}"
            );
            assert!(
                require_suite_install(kind, true, false).is_err(),
                "{kind:?}"
            );
        }
        assert!(require_suite_install(InstallKind::LinuxHeadlessSuite, false, false).is_ok());
    }

    /// A policy that turns updates off is the answer before the manifest is read
    /// or fetched: the manifest named here does not exist, and the mirror named
    /// here is a closed local port, so reaching either gives another error.
    #[test]
    fn apply_asks_the_policy_before_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-such-manifest.json");
        let missing = missing.to_str().unwrap();
        let loaded = |disabled: bool| PolicyLoadOutcome::Loaded {
            policy: serde_json::from_value(serde_json::json!({
                "updates_disabled": disabled,
                "custom_update_base_url": "https://127.0.0.1:1",
            }))
            .unwrap(),
            path: PathBuf::from("/managed/policy.json"),
        };
        let rejected = PolicyLoadOutcome::Rejected {
            path: PathBuf::from("/managed/policy.json"),
            reason: "not admin-owned".into(),
        };
        let run = |policy: &PolicyLoadOutcome, manifest: Option<&str>| {
            apply_manifest(policy, ReleaseChannel::OssStable, manifest).unwrap_err()
        };
        for manifest in [Some(missing), None] {
            let err = run(&loaded(true), manifest);
            assert!(err.contains("updates_disabled is true"), "{err}");
            let err = run(&rejected, manifest);
            assert!(err.contains("not admin-owned"), "{err}");
        }
        // Allowed, the same call gets as far as the file.
        for policy in [loaded(false), PolicyLoadOutcome::Absent] {
            assert!(!run(&policy, Some(missing)).contains("policy"));
        }
    }

    /// The overrides follow the build mode: on in a debug build (the
    /// integration tests need them), refused in a release build.
    #[test]
    fn test_overrides_follow_the_build_mode() {
        assert_eq!(TEST_OVERRIDES_ENABLED, cfg!(debug_assertions));
        for form in OVERRIDE_FORMS {
            assert_eq!(parse(&os(form)).is_ok(), cfg!(debug_assertions), "{form:?}");
        }
    }
}
