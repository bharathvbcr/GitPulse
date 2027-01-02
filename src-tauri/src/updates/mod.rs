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
    apply_staged_update_with_health_check, assert_not_placeholder_pubkey,
    authenticate_staged_suite, channel_status, check_channel_manifest_async,
    check_channel_manifest_under_policy_async,
    check_channel_manifest_under_policy_with_target_async,
    check_channel_manifest_with_broker_async, check_channel_manifest_with_options_async,
    check_for_update_with_options, collect_host_busy_workload_snapshot,
    collect_host_busy_workload_snapshot_in, compiled_updater_endpoints, compiled_updater_keyring,
    compiled_updater_pubkey, configured_broker_config, configured_broker_origin,
    current_updater_target, default_channel_path, default_staging_dir, detect_install_method,
    detect_linux_install_method_with, detect_linux_install_method_with_bin_dir,
    download_and_extract_verified_suite_asset_async, download_and_stage_update,
    download_and_stage_update_with_keyring, evaluate_channel_manifest,
    evaluate_channel_manifest_with_keyring, evaluate_channel_manifest_with_keyring_and_broker,
    evaluate_channel_manifest_with_options, evaluate_update_readiness,
    evaluate_update_readiness_with_policy, extract_suite_tar_gz_safe,
    fetch_and_verify_headless_suite_asset_async, fetch_and_verify_suite_lock_async,
    headless_suite_arch_for_platform, headless_suite_archive_name, headless_suite_musl_target,
    headless_suite_platform_candidates, load_channel, load_channel_from, load_channel_with_policy,
    load_staged_update, load_swap_journal, local_install_id, map_manifest_http_404,
    parse_and_validate_suite_lockfile, parse_broker_entitlement_response, parse_minisign_pubkey,
    persist_staged_suite_lock, preflight_verify_channel_manifest,
    preflight_verify_channel_manifest_with_keyring, preflight_verify_channel_manifest_with_options,
    query_broker_entitlement, release_tag_for_version, resolve_headless_suite_target_key,
    resolve_verified_suite_lockfile_asset, rollback_last_swap, rollout_bucket, save_channel,
    save_channel_to, save_channel_with_policy, stage_and_extract_verified_suite_archive,
    stage_verified_payload, stage_verified_payload_with_keyring_and_space_check,
    suite_lockfile_urls, suite_lockfile_workflow_identity, updater_target_for,
    updates_disabled_by_policy, validate_https_url, validate_manifest, validate_manifest_json,
    validate_manifest_with_policy, validate_release_notes_url, validate_sigstore_bundle_structure,
    validate_updater_url, verify_dual_layer_update, verify_dual_layer_update_with_keyring,
    verify_minisign_signature, verify_minisign_signature_box,
    verify_minisign_signature_box_with_keyring, verify_minisign_signature_with_keyring,
    verify_suite_lockfile_sigstore_bundle, verify_suite_lockfile_sigstore_bundle_with_verifier,
    verify_suite_lockfile_with_cosign_binary, ApplySwapOutcome, BusyWorkloadSnapshot,
    ChannelCheckMode, ChannelManifest, ChannelPlatformEntry, ChannelUpdateDecision,
    DowngradePolicy, DowngradeReason, DualLayerError, InstallKind, LabsEntitlementState,
    PlatformTarget, PreflightDecision, ReleaseChannel, ReleaseTrack, RollbackOutcome,
    RolloutConfig, SignedMetaPlatform, SignedPlatformHash, SignedUpdateMeta, StagedUpdate,
    SuiteLockAsset, SuiteLockComponent, SuiteLockSchemas, SuiteLockTarget, SuiteLockfile,
    SuiteSwappedBinary, SwapJournal, UpdateCheck, UpdateManifest, UpdateReadiness,
    UpdaterBrokerConfig, UpdaterChannelStatus, UpdaterError, UpdaterKeyring, UpdaterSessionPhase,
    UpdaterSessionState, UpdaterStatusEvent, ValidatedUpdate, VerifiedSuiteLock,
    VerifiedUpdaterTarget, WaylodeExtension, WaylodeManifestBlock, WaylodeRollout, CURRENT_VERSION,
    EMBEDDED_UPDATER_NEXT_PUBKEY, EMBEDDED_UPDATER_PUBKEY, ENV_ACCOUNT_SESSION_TOKEN,
    ENV_UPDATER_BROKER_URL, KEYCHAIN_PRESERVED_SERVICES, REPOSITORY_URL,
    SIGSTORE_GITHUB_OIDC_ISSUER, UPDATER_STATUS_EVENT, UPDATE_CHANNELS_TAG,
    WAYLODE_MANIFEST_SCHEMA,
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
    let keyring = crate::desktop::updater::UpdaterKeyring::from_verification_key(encoded_pubkey);
    check_readonly_fallback_from_manifest_with_keyring(
        manifest,
        current_version,
        subscribed_channel,
        os,
        arch,
        install_method,
        install_id,
        manual,
        &keyring,
        policy,
    )
}

/// Keyring-aware read-only fallback manifest check (`active` + `next` rotation keys).
#[allow(clippy::too_many_arguments)]
pub fn check_readonly_fallback_from_manifest_with_keyring(
    manifest: &crate::desktop::updater::ChannelManifest,
    current_version: &str,
    subscribed_channel: crate::desktop::updater::ReleaseChannel,
    os: &str,
    arch: &str,
    install_method: &str,
    install_id: &str,
    manual: bool,
    keyring: &crate::desktop::updater::UpdaterKeyring,
    policy: &crate::enterprise_policy::PolicyLoadOutcome,
) -> UpdateCheck {
    let preferred_keys: &[&str] = match (os, arch, install_method) {
        ("macos", "aarch64", _) => &["darwin-aarch64-app"],
        ("macos", "x86_64", _) => &["darwin-x86_64-app"],
        ("linux", "x86_64", "linux_headless_suite") => headless_suite_platform_candidates("x86_64"),
        ("linux", "aarch64", "linux_headless_suite") => {
            headless_suite_platform_candidates("aarch64")
        }
        ("linux", "x86_64", _) => &["linux-x86_64-appimage"],
        ("linux", "aarch64", _) => &["linux-aarch64-appimage"],
        ("windows", "x86_64", _) => &["windows-x86_64-nsis"],
        ("windows", "aarch64", _) => &["windows-aarch64-nsis"],
        _ => &[],
    };
    let platform_key = preferred_keys
        .iter()
        .copied()
        .find(|key| manifest.platforms.contains_key(*key))
        .unwrap_or_else(|| {
            if install_method == "linux_headless_suite" {
                preferred_keys.first().copied().unwrap_or("")
            } else {
                manifest
                    .platforms
                    .keys()
                    .next()
                    .map(String::as_str)
                    .unwrap_or(preferred_keys.first().copied().unwrap_or(""))
            }
        });

    match crate::desktop::updater::preflight_verify_channel_manifest_with_keyring(
        manifest,
        current_version,
        subscribed_channel,
        platform_key,
        install_id,
        manual,
        keyring,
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
                    ("macos", "aarch64", _) => {
                        Some(format!("Waylode_{}_aarch64.dmg", target.version))
                    }
                    ("linux", "x86_64", "linux_headless_suite") => {
                        if target.file_name == "suite-lock.json"
                            || target.file_name.starts_with("waylode-headless-")
                            || target.file_name.starts_with("waylode-suite-")
                        {
                            Some(target.file_name.clone())
                        } else {
                            headless_suite_archive_name(&target.version, "x86_64")
                        }
                    }
                    ("linux", "aarch64", "linux_headless_suite") => {
                        if target.file_name == "suite-lock.json"
                            || target.file_name.starts_with("waylode-headless-")
                            || target.file_name.starts_with("waylode-suite-")
                        {
                            Some(target.file_name.clone())
                        } else {
                            headless_suite_archive_name(&target.version, "aarch64")
                        }
                    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enterprise_policy::PolicyLoadOutcome;
    use base64::Engine;
    use ed25519_dalek::{Signer, SigningKey};
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;

    fn sha256_hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn test_keypair() -> (SigningKey, [u8; 8], String) {
        let sk = SigningKey::from_bytes(&[0x33u8; 32]);
        let key_id = *b"HEADLESS";
        let mut raw_pub = Vec::with_capacity(42);
        raw_pub.extend_from_slice(b"Ed");
        raw_pub.extend_from_slice(&key_id);
        raw_pub.extend_from_slice(sk.verifying_key().as_bytes());
        let pub_body = base64::engine::general_purpose::STANDARD.encode(&raw_pub);
        let pub_text = format!("untrusted comment: minisign public key: test\n{pub_body}\n");
        let pub_b64 = base64::engine::general_purpose::STANDARD.encode(pub_text.as_bytes());
        (sk, key_id, pub_b64)
    }

    fn sign_box(
        sk: &SigningKey,
        key_id: &[u8; 8],
        file_name: &str,
        version: &str,
        data: &[u8],
    ) -> String {
        let sig = sk.sign(data);
        let mut body = Vec::with_capacity(74);
        body.extend_from_slice(b"Ed");
        body.extend_from_slice(key_id);
        body.extend_from_slice(&sig.to_bytes());
        let body_b64 = base64::engine::general_purpose::STANDARD.encode(&body);
        let trusted = format!("timestamp:1700000000\tfile:{file_name}\tversion:{version}");
        let mut global_msg = Vec::with_capacity(64 + trusted.len());
        global_msg.extend_from_slice(&sig.to_bytes());
        global_msg.extend_from_slice(trusted.as_bytes());
        let global_sig = sk.sign(&global_msg);
        let global_b64 = base64::engine::general_purpose::STANDARD.encode(global_sig.to_bytes());
        let text = format!(
            "untrusted comment: test\n{body_b64}\ntrusted comment: {trusted}\n{global_b64}\n"
        );
        base64::engine::general_purpose::STANDARD.encode(text.as_bytes())
    }

    #[test]
    fn check_readonly_fallback_resolves_headless_suite_asset_instead_of_rpm_or_appimage() {
        let (sk, key_id, pub_b64) = test_keypair();
        let version = "0.9.0";
        let notes = "Headless suite release";
        let suite_file = "waylode-headless-v0.9.0-x86_64-unknown-linux-gnu.tar.gz";
        let appimage_file = "Waylode_0.9.0_amd64.AppImage";
        let suite_payload = b"suite-archive-bytes";
        let appimage_payload = b"appimage-bytes";

        let mut meta_platforms = BTreeMap::new();
        meta_platforms.insert(
            "linux-x86_64-appimage".to_string(),
            SignedPlatformHash {
                file: appimage_file.to_string(),
                sha256: sha256_hex(appimage_payload),
            },
        );
        meta_platforms.insert(
            "linux-x86_64-headless-suite".to_string(),
            SignedPlatformHash {
                file: suite_file.to_string(),
                sha256: sha256_hex(suite_payload),
            },
        );
        let meta = SignedUpdateMeta {
            schema: 1,
            version: version.to_string(),
            channels: vec!["oss-stable".to_string()],
            min_supported: None,
            critical: false,
            notes_sha256: sha256_hex(notes.as_bytes()),
            notes_url: Some(format!(
                "https://github.com/bharathvbcr/WayLode/releases/tag/v{version}"
            )),
            platforms: meta_platforms,
        };
        let meta_json = serde_json::to_string(&meta).unwrap();
        let meta_sig = sign_box(
            &sk,
            &key_id,
            &format!("Waylode_{version}_update-meta.json"),
            version,
            meta_json.as_bytes(),
        );

        let mut platforms = BTreeMap::new();
        platforms.insert(
            "linux-x86_64-appimage".to_string(),
            PlatformTarget {
                url: format!("https://github.com/bharathvbcr/WayLode/releases/download/v{version}/{appimage_file}"),
                signature: sign_box(&sk, &key_id, appimage_file, version, appimage_payload),
            },
        );
        platforms.insert(
            "linux-x86_64-headless-suite".to_string(),
            PlatformTarget {
                url: format!("https://github.com/bharathvbcr/WayLode/releases/download/v{version}/{suite_file}"),
                signature: sign_box(&sk, &key_id, suite_file, version, suite_payload),
            },
        );
        let manifest = ChannelManifest {
            version: version.to_string(),
            notes: notes.to_string(),
            pub_date: "2026-12-20T00:00:00Z".to_string(),
            platforms,
            waylode: WaylodeManifestBlock {
                schema: 1,
                channel: "oss-stable".to_string(),
                halted: false,
                halt_reason: String::new(),
                rollout: RolloutConfig { percent: 100 },
                notes_url: format!(
                    "https://github.com/bharathvbcr/WayLode/releases/tag/v{version}"
                ),
                meta: base64::engine::general_purpose::STANDARD.encode(meta_json.as_bytes()),
                meta_sig,
            },
        };

        assert!(!is_readonly_fallback_install("linux_headless_suite"));
        assert_eq!(
            resolve_headless_suite_target_key(&manifest, "x86_64"),
            Some("linux-x86_64-headless-suite")
        );

        let check = check_readonly_fallback_from_manifest(
            &manifest,
            "0.2.0",
            ReleaseChannel::OssStable,
            "linux",
            "x86_64",
            "linux_headless_suite",
            "install-1",
            true,
            &pub_b64,
            &PolicyLoadOutcome::Absent,
        );
        assert!(check.checked);
        assert!(check.update_available);
        assert_eq!(check.install_method, "linux_headless_suite");
        assert_eq!(check.recommended_asset.as_deref(), Some(suite_file));
        assert!(!check
            .recommended_asset
            .as_deref()
            .unwrap_or_default()
            .ends_with(".rpm"));
        assert!(!check
            .recommended_asset
            .as_deref()
            .unwrap_or_default()
            .ends_with(".AppImage"));
    }

    /// A signed stable 0.9.0 manifest that offers one file, and the public key for it.
    fn manifest_offering(platform_key: &str, file: &str) -> (ChannelManifest, String) {
        let (sk, key_id, pub_b64) = test_keypair();
        let version = "0.9.0";
        let notes = "Signed release manifest";
        let payload = b"installer-bytes";

        let mut meta_platforms = BTreeMap::new();
        meta_platforms.insert(
            platform_key.to_string(),
            SignedPlatformHash {
                file: file.to_string(),
                sha256: sha256_hex(payload),
            },
        );
        let meta = SignedUpdateMeta {
            schema: 1,
            version: version.to_string(),
            channels: vec!["oss-stable".to_string()],
            min_supported: None,
            critical: false,
            notes_sha256: sha256_hex(notes.as_bytes()),
            notes_url: Some(format!(
                "https://github.com/bharathvbcr/WayLode/releases/tag/v{version}"
            )),
            platforms: meta_platforms,
        };
        let meta_json = serde_json::to_string(&meta).unwrap();
        let meta_sig = sign_box(
            &sk,
            &key_id,
            &format!("Waylode_{version}_update-meta.json"),
            version,
            meta_json.as_bytes(),
        );

        let mut platforms = BTreeMap::new();
        platforms.insert(
            platform_key.to_string(),
            PlatformTarget {
                url: format!(
                    "https://github.com/bharathvbcr/WayLode/releases/download/v{version}/{file}"
                ),
                signature: sign_box(&sk, &key_id, file, version, payload),
            },
        );
        let manifest = ChannelManifest {
            version: version.to_string(),
            notes: notes.to_string(),
            pub_date: "2026-12-20T00:00:00Z".to_string(),
            platforms,
            waylode: WaylodeManifestBlock {
                schema: 1,
                channel: "oss-stable".to_string(),
                halted: false,
                halt_reason: String::new(),
                rollout: RolloutConfig { percent: 100 },
                notes_url: format!(
                    "https://github.com/bharathvbcr/WayLode/releases/tag/v{version}"
                ),
                meta: base64::engine::general_purpose::STANDARD.encode(meta_json.as_bytes()),
                meta_sig,
            },
        };
        (manifest, pub_b64)
    }

    #[test]
    fn check_readonly_fallback_names_a_mac_file_for_apple_silicon_only() {
        let (manifest, pub_b64) =
            manifest_offering("darwin-aarch64-app", "Waylode_0.9.0_aarch64.app.tar.gz");
        let check = |arch: &str| {
            check_readonly_fallback_from_manifest(
                &manifest,
                "0.2.0",
                ReleaseChannel::OssStable,
                "macos",
                arch,
                "macos_dmg",
                "install-1",
                true,
                &pub_b64,
                &PolicyLoadOutcome::Absent,
            )
        };
        let apple_silicon = check("aarch64");
        assert!(apple_silicon.checked, "{:?}", apple_silicon.error);
        assert!(apple_silicon.update_available);
        assert_eq!(
            apple_silicon.recommended_asset.as_deref(),
            Some("Waylode_0.9.0_aarch64.dmg")
        );
        // No release has a file an Intel Mac can run, so none may be named.
        assert_eq!(check("x86_64").recommended_asset, None);
    }

    #[test]
    fn check_readonly_fallback_recommends_musl_suite_archive_for_desktop_only_manifest() {
        let (manifest, pub_b64) =
            manifest_offering("linux-x86_64-appimage", "Waylode_0.9.0_amd64.AppImage");

        let check_x64 = check_readonly_fallback_from_manifest(
            &manifest,
            "0.2.0",
            ReleaseChannel::OssStable,
            "linux",
            "x86_64",
            "linux_headless_suite",
            "install-1",
            true,
            &pub_b64,
            &PolicyLoadOutcome::Absent,
        );
        assert!(check_x64.checked);
        assert!(check_x64.update_available);
        assert_eq!(
            check_x64.recommended_asset.as_deref(),
            Some("waylode-suite-0.9.0-x86_64-unknown-linux-musl.tar.gz")
        );

        let check_arm64 = check_readonly_fallback_from_manifest(
            &manifest,
            "0.2.0",
            ReleaseChannel::OssStable,
            "linux",
            "aarch64",
            "linux_headless_suite",
            "install-1",
            true,
            &pub_b64,
            &PolicyLoadOutcome::Absent,
        );
        assert!(check_arm64.checked);
        assert!(check_arm64.update_available);
        assert_eq!(
            check_arm64.recommended_asset.as_deref(),
            Some("waylode-suite-0.9.0-aarch64-unknown-linux-musl.tar.gz")
        );
    }
}
