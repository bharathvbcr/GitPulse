// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Facade over [`crate::desktop::updater`], the single unified custom Rust
//! updater owner backed by signed `update-channels` manifests, production
//! minisign keyring rotation, and atomic swaps with automatic rollback.
//!
//! All live update checks, channel persistence, signed `waylode.meta`
//! verification, rollout bucketing, streaming downloads, atomic swaps, and
//! enterprise policy enforcement live in `crate::desktop::updater`. This module
//! re-exports those symbols for headless-safe callers and retains pure
//! version-parsing and read-only fallback helpers used by existing unit and
//! integration tests.

pub use crate::desktop::updater::{
    apply_staged_update_with_health_check, assert_not_placeholder_pubkey, channel_status,
    check_channel_manifest_async, check_channel_manifest_with_broker_async,
    check_channel_manifest_with_options_async, check_for_update_with_options,
    compiled_updater_endpoints, compiled_updater_keyring, compiled_updater_pubkey,
    configured_broker_config, configured_broker_origin, current_updater_target,
    default_channel_path, default_staging_dir, detect_install_method, download_and_stage_update,
    download_and_stage_update_with_keyring, evaluate_channel_manifest,
    evaluate_channel_manifest_with_keyring, evaluate_channel_manifest_with_keyring_and_broker,
    evaluate_channel_manifest_with_options, evaluate_update_readiness,
    evaluate_update_readiness_with_policy, load_channel, load_channel_from,
    load_channel_with_policy, load_staged_update, local_install_id, map_manifest_http_404,
    parse_broker_entitlement_response, parse_minisign_pubkey, preflight_verify_channel_manifest,
    preflight_verify_channel_manifest_with_options, query_broker_entitlement, rollback_last_swap,
    rollout_bucket, save_channel, save_channel_to, save_channel_with_policy,
    stage_verified_payload, stage_verified_payload_with_keyring_and_space_check,
    validate_https_url, validate_manifest, validate_manifest_json, validate_manifest_with_policy,
    validate_updater_url, verify_dual_layer_update, verify_minisign_signature,
    verify_minisign_signature_box, verify_minisign_signature_box_with_keyring,
    verify_minisign_signature_with_keyring, ApplySwapOutcome, BusyWorkloadSnapshot,
    ChannelCheckMode, ChannelManifest, ChannelPlatformEntry, ChannelUpdateDecision,
    DowngradePolicy, DowngradeReason, DualLayerError, InstallKind, LabsEntitlementState,
    PlatformTarget, PreflightDecision, ReleaseChannel, ReleaseTrack, RollbackOutcome,
    RolloutConfig, SignedMetaPlatform, SignedPlatformHash, SignedUpdateMeta, StagedUpdate,
    UpdateCheck, UpdateManifest, UpdateReadiness, UpdaterBrokerConfig, UpdaterChannelStatus,
    UpdaterError, UpdaterKeyring, ValidatedUpdate, VerifiedUpdaterTarget, WaylodeExtension,
    WaylodeManifestBlock, WaylodeRollout, CURRENT_VERSION, EMBEDDED_UPDATER_NEXT_PUBKEY,
    EMBEDDED_UPDATER_PUBKEY, ENV_ACCOUNT_SESSION_TOKEN, ENV_UPDATER_BROKER_URL,
    KEYCHAIN_PRESERVED_SERVICES, REPOSITORY_URL, UPDATE_CHANNELS_TAG, WAYLODE_MANIFEST_SCHEMA,
};

/// Alias for [`ReleaseChannel`] kept for call-site compatibility.
pub type Channel = ReleaseChannel;

/// Upper bound on ref lines parsed by the pure tag-list helper.
const MAX_TAG_LINES: usize = 5_000;

/// Canonical GitHub releases URL for this repository.
pub fn releases_url() -> String {
    format!("{}/releases", REPOSITORY_URL.trim_end_matches(".git"))
}

/// Returns `true` when `install_method` is a package-managed or read-only
/// installation where the custom updater cannot self-replace the binary
/// (`linux_deb`, `linux_rpm`, `macos_translocated`) and must fall back to the
/// read-only signed-manifest notifier.
pub fn is_readonly_fallback_install(install_method: &str) -> bool {
    matches!(
        install_method,
        "linux_deb" | "linux_rpm" | "macos_translocated"
    )
}

/// Builds the signed channel manifest URL (`oss-stable.json`, `oss-beta.json`,
/// `labs-stable.json`, or `labs-beta.json`) from either an enterprise mirror
/// base URL or the build-time [`REPOSITORY_URL`].
pub fn channel_manifest_url(
    channel: crate::desktop::updater::ReleaseChannel,
    custom_base_url: Option<&str>,
) -> String {
    channel.manifest_url(custom_base_url)
}

/// Evaluates a signed [`crate::desktop::updater::ChannelManifest`] for a
/// read-only fallback installation (`linux_deb`, `linux_rpm`,
/// `macos_translocated`), verifying the manifest through the same authoritative
/// Rust pre-flight gate (`desktop::updater::preflight_verify_channel_manifest`)
/// without invoking `git ls-remote`.
#[allow(clippy::too_many_arguments)]
pub fn check_readonly_fallback_from_manifest(
    manifest: &crate::desktop::updater::ChannelManifest,
    current_version: &str,
    subscribed_channel: crate::desktop::updater::ReleaseChannel,
    os: &str,
    arch: &str,
    install_method: &str,
    install_id: &str,
    manual: bool,
    encoded_pubkey: &str,
    policy: &crate::enterprise_policy::PolicyLoadOutcome,
) -> UpdateCheck {
    let preferred_key = match (os, arch) {
        ("macos", "aarch64") => "darwin-aarch64-app",
        ("macos", "x86_64") => "darwin-x86_64-app",
        ("linux", "x86_64") => "linux-x86_64-appimage",
        ("linux", "aarch64") => "linux-aarch64-appimage",
        ("windows", "x86_64") => "windows-x86_64-nsis",
        ("windows", "aarch64") => "windows-aarch64-nsis",
        _ => "",
    };
    let platform_key = if manifest.platforms.contains_key(preferred_key) {
        preferred_key
    } else {
        manifest
            .platforms
            .keys()
            .next()
            .map(String::as_str)
            .unwrap_or(preferred_key)
    };

    match crate::desktop::updater::preflight_verify_channel_manifest(
        manifest,
        current_version,
        subscribed_channel,
        platform_key,
        install_id,
        manual,
        encoded_pubkey,
        policy,
    ) {
        Ok(crate::desktop::updater::PreflightDecision::Eligible(target)) => {
            let tag = if target.version.contains("-labs.") {
                format!("labs-{}", target.version)
            } else if let Some((_, date)) = target.version.split_once("-nightly.") {
                format!("nightly-{date}")
            } else {
                format!("v{}", target.version)
            };
            let recommended_asset = if install_method == "dev_build" {
                None
            } else {
                match (os, arch, install_method) {
                    ("macos", _, _) => Some(format!("Waylode_{}_universal.dmg", target.version)),
                    ("linux", "x86_64", "linux_deb") => {
                        Some(format!("Waylode_{}_amd64.deb", target.version))
                    }
                    ("linux", "aarch64", "linux_deb") => {
                        Some(format!("Waylode_{}_arm64.deb", target.version))
                    }
                    ("linux", "x86_64", "linux_rpm") => {
                        Some(format!("Waylode-{}-1.x86_64.rpm", target.version))
                    }
                    ("linux", "aarch64", "linux_rpm") => {
                        Some(format!("Waylode-{}-1.aarch64.rpm", target.version))
                    }
                    ("linux", "x86_64", "linux_appimage") => {
                        Some(format!("Waylode_{}_amd64.AppImage", target.version))
                    }
                    ("linux", "aarch64", "linux_appimage") => {
                        Some(format!("Waylode_{}_aarch64.AppImage", target.version))
                    }
                    ("windows", "x86_64", _) => {
                        Some(format!("Waylode_{}_x64-setup.exe", target.version))
                    }
                    ("windows", "aarch64", _) => {
                        Some(format!("Waylode_{}_arm64-setup.exe", target.version))
                    }
                    _ => None,
                }
            };
            let checksums_url = Some(format!(
                "{}/releases/download/{}/Waylode_{}_SHA256SUMS.txt",
                REPOSITORY_URL.trim_end_matches(".git"),
                crate::github::percent_encode_tag(&tag),
                target.version
            ));
            UpdateCheck {
                current_version: current_version.to_string(),
                latest_version: target.version,
                update_available: true,
                release_url: target.notes_url,
                checked: true,
                error: None,
                channel: subscribed_channel.as_str().to_string(),
                arch: arch.to_string(),
                install_method: install_method.to_string(),
                recommended_asset,
                checksums_url,
            }
        }
        Ok(
            crate::desktop::updater::PreflightDecision::UpToDate { latest, .. }
            | crate::desktop::updater::PreflightDecision::Halted {
                version: latest, ..
            }
            | crate::desktop::updater::PreflightDecision::DeferredRollout {
                version: latest, ..
            },
        ) => UpdateCheck {
            current_version: current_version.to_string(),
            latest_version: latest,
            update_available: false,
            release_url: releases_url(),
            checked: true,
            error: None,
            channel: subscribed_channel.as_str().to_string(),
            arch: arch.to_string(),
            install_method: install_method.to_string(),
            recommended_asset: None,
            checksums_url: None,
        },
        Err(err) => UpdateCheck {
            current_version: current_version.to_string(),
            latest_version: String::new(),
            update_available: false,
            release_url: releases_url(),
            checked: false,
            error: Some(err.to_string()),
            channel: subscribed_channel.as_str().to_string(),
            arch: arch.to_string(),
            install_method: install_method.to_string(),
            recommended_asset: None,
            checksums_url: None,
        },
    }
}

/// Parsed 3-component SemVer version with optional `-beta.N` prerelease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub beta: Option<u64>,
}

impl Version {
    pub fn is_beta(self) -> bool {
        self.beta.is_some()
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.beta, other.beta) {
                (None, None) => std::cmp::Ordering::Equal,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (Some(_), None) => std::cmp::Ordering::Less,
                (Some(a), Some(b)) => a.cmp(&b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.beta {
            Some(n) => write!(f, "{}.{}.{}-beta.{n}", self.major, self.minor, self.patch),
            None => write!(f, "{}.{}.{}", self.major, self.minor, self.patch),
        }
    }
}

/// Parses a strict `X.Y.Z` or `X.Y.Z-beta.N` release version.
pub fn parse_version(raw: &str) -> Option<Version> {
    if raw.is_empty() || raw.contains('+') || raw.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    let (core, beta) = match raw.split_once('-') {
        Some((c, rest)) => {
            let num_str = rest.strip_prefix("beta.")?;
            if num_str.is_empty() || num_str.starts_with('0') {
                return None;
            }
            let n = num_str.parse::<u64>().ok()?;
            if n == 0 {
                return None;
            }
            (c, Some(n))
        }
        None => (raw, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(Version {
        major,
        minor,
        patch,
        beta,
    })
}

/// Parses a release tag (`vX.Y.Z`, `X.Y.Z`, `vX.Y.Z-beta.N`, `X.Y.Z-beta.N`).
pub fn parse_release_tag(tag: &str) -> Option<Version> {
    let trimmed = tag.trim();
    let bare = trimmed.strip_prefix('v').unwrap_or(trimmed);
    parse_version(bare)
}

/// Extracts the highest stable release tag from a `git ls-remote --tags` text listing.
pub fn latest_stable_tag(ls_remote_output: &str) -> Result<Option<(String, Version)>, String> {
    let mut best: Option<(String, Version)> = None;
    let mut seen = 0usize;
    for line in ls_remote_output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        seen += 1;
        if seen > MAX_TAG_LINES {
            return Err(format!(
                "remote published more than {MAX_TAG_LINES} tags; refusing to scan further"
            ));
        }
        let Some((_, ref_name)) = line.split_once('\t') else {
            continue;
        };
        let Some(raw_tag) = ref_name.strip_prefix("refs/tags/") else {
            continue;
        };
        let clean_tag = raw_tag.strip_suffix("^{}").unwrap_or(raw_tag);
        let Some(version) = parse_release_tag(clean_tag) else {
            continue;
        };
        if version.is_beta() {
            continue;
        }
        if best.as_ref().is_none_or(|(_, v)| version > *v) {
            best = Some((clean_tag.to_string(), version));
        }
    }
    Ok(best)
}

/// Pure comparison helper preserved for `tests/updates_integration.rs`.
pub fn evaluate<F>(current_version: &str, ls_remote_output: &str, is_published: &F) -> UpdateCheck
where
    F: Fn(&str, Version) -> Result<bool, String>,
{
    let Some(current) = parse_version(current_version.trim()) else {
        return UpdateCheck::failed_on(
            ReleaseChannel::OssStable,
            format!("invalid current version '{current_version}'"),
        );
    };
    let latest = match latest_stable_tag(ls_remote_output) {
        Ok(Some(found)) => found,
        Ok(None) => {
            return UpdateCheck::failed_on(
                ReleaseChannel::OssStable,
                "no published release tags found".to_string(),
            );
        }
        Err(err) => return UpdateCheck::failed_on(ReleaseChannel::OssStable, err),
    };
    let (tag, version) = latest;
    if version > current {
        match is_published(&tag, version) {
            Ok(true) => {}
            Ok(false) => {
                return UpdateCheck {
                    current_version: current_version.to_string(),
                    latest_version: current_version.to_string(),
                    update_available: false,
                    release_url: releases_url(),
                    checked: true,
                    error: None,
                    channel: ReleaseChannel::OssStable.as_str().to_string(),
                    arch: std::env::consts::ARCH.to_string(),
                    install_method: detect_install_method().to_string(),
                    recommended_asset: None,
                    checksums_url: None,
                };
            }
            Err(err) => return UpdateCheck::failed_on(ReleaseChannel::OssStable, err),
        }
    }
    UpdateCheck {
        current_version: current_version.to_string(),
        latest_version: version.to_string(),
        update_available: version > current,
        release_url: format!("{REPOSITORY_URL}/releases/tag/{tag}"),
        checked: true,
        error: None,
        channel: ReleaseChannel::OssStable.as_str().to_string(),
        arch: std::env::consts::ARCH.to_string(),
        install_method: detect_install_method().to_string(),
        recommended_asset: None,
        checksums_url: None,
    }
}
