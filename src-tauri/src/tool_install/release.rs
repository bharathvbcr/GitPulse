//! Prebuilt release install rung: download, verify signature/checksum, install.
//!
//! A signature or checksum mismatch is a **refusal** — never a fallback to
//! running the binary anyway. What may be installed is decided in this
//! repository, not by an untrusted server: [`PINNED_RELEASES`] carries the
//! verified compile-time baseline, and [`TRUSTED_MANIFEST_VERIFYING_KEYS`]
//! anchors Ed25519-signed `waylode-sidecar-manifest.json` release manifests so
//! Waylode can adopt newer schema-compatible releases without a desktop rebuild.
//! An unsigned `.sha256` file served beside the archive proves nothing, so it
//! is never consulted. A platform with no pin or verified manifest is
//! unavailable with a reason, and the source installs remain.

use super::{ExternalTool, PUBLIC_DEVMAP_REPO, PUBLIC_MANVI_REPO};
use crate::engine::process;
use crate::ipc_error::CommandError;
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// curl follows redirects (`-L`), and by default would follow one to `http`,
/// `ftp` or `file`. These pin both the first request and every hop to https.
const CURL_HTTPS_ONLY: [&str; 4] = ["--proto", "=https", "--proto-redir", "=https"];

const DOWNLOAD_DEADLINE: Duration = Duration::from_secs(5 * 60);
/// Largest asset accepted. Bounds the file, not curl's captured output: curl
/// writes the body with `-o`, so what `run_bounded_capped` buffers is only its
/// stderr. Passing this as that capture cap exceeded the runner's limit and
/// failed every download before it started.
const DOWNLOAD_CAP: usize = 256 * 1024 * 1024;
const DOWNLOAD_OUTPUT_CAP: usize = 64 * 1024;
/// Maximum size of a fetched `waylode-sidecar-manifest.json` document.
const MANIFEST_DOWNLOAD_CAP: usize = 256 * 1024;
/// Supported schema version of `SignedReleaseManifest`.
pub const SIGNED_MANIFEST_SCHEMA_VERSION: u32 = 1;
/// Release asset filename for the Ed25519-signed sidecar manifest.
pub const SIDECAR_MANIFEST_FILENAME: &str = "waylode-sidecar-manifest.json";

/// Embedded set of active Ed25519 verifying (public) keys (base64-encoded
/// 32-byte raw public keys) trusted to sign `waylode-sidecar-manifest.json`.
///
/// Storing a list allows maintainers to rotate
/// `WAYLODE_RELEASE_MANIFEST_SIGNING_KEY` by adding the new public key before
/// retiring the old one without breaking existing desktop installs.
///
/// Empty until the production release signing keypair is provisioned in CI;
/// verification fails closed when no trusted keys are configured.
pub const TRUSTED_MANIFEST_VERIFYING_KEYS: &[&str] = &[];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseAvailability {
    Available {
        asset_url: String,
        /// Release tag the pin names, e.g. `v0.2.3`.
        version: String,
        /// Expected SHA-256 of the archive, from [`PINNED_RELEASES`].
        sha256: String,
        asset_name: String,
    },
    Unavailable {
        reason: String,
    },
}

/// Target triple fragment used in release asset names.
pub fn platform_target() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "aarch64-apple-darwin"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "x86_64-apple-darwin"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "x86_64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "aarch64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "x86_64-pc-windows-msvc"
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64"),
    )))]
    {
        "unsupported"
    }
}

fn repo_for(tool: ExternalTool) -> &'static str {
    match tool {
        ExternalTool::Devmap => PUBLIC_DEVMAP_REPO,
        ExternalTool::Manvi => PUBLIC_MANVI_REPO,
    }
}

pub(crate) fn binary_name(tool: ExternalTool) -> &'static str {
    if cfg!(windows) {
        match tool {
            ExternalTool::Devmap => "devmap.exe",
            ExternalTool::Manvi => "manvi.exe",
        }
    } else {
        tool.as_str()
    }
}

/// Whether `tool` has a supported prebuilt target on this platform.
#[cfg(test)]
fn platform_supported(tool: ExternalTool) -> Result<(), String> {
    platform_supported_for_target(tool, platform_target())
}

fn platform_supported_for_target(tool: ExternalTool, target: &str) -> Result<(), String> {
    if target == "unsupported" {
        return Err(format!(
            "no prebuilt {} release for this platform",
            tool.as_str()
        ));
    }
    Ok(())
}

/// How a pinned or signed-manifest release asset is packaged. Declared by the
/// pin or signed manifest, never guessed from the file name or bytes: the
/// digest vouches for the asset, and the pin/manifest vouches for what it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetFormat {
    /// `.tar.gz`, unpacked with `tar -xzf`; the binary is found inside.
    TarGz,
    /// `.tar.xz`, unpacked with `tar -xJf`; the binary is found inside.
    TarXz,
    /// `.zip` (Windows `devmap` releases), validated for traversal/symlinks
    /// before extraction; the binary is found inside.
    Zip,
    /// The executable itself (Manvi publishes these): copied, not extracted.
    Raw,
}

impl AssetFormat {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tar.gz" => Ok(Self::TarGz),
            "tar.xz" => Ok(Self::TarXz),
            "zip" => Ok(Self::Zip),
            "raw" => Ok(Self::Raw),
            other => Err(format!("unsupported release asset format: {other:?}")),
        }
    }
}

/// One target asset entry inside a [`SignedReleaseManifest`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedManifestAsset {
    pub target: String,
    pub asset_name: String,
    pub asset_url: String,
    pub sha256: String,
    pub format: String,
}

/// Ed25519-signed release manifest (`waylode-sidecar-manifest.json`) published
/// by DevCouncil (`devmap`) and Manvi (`manvi`) release workflows.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedReleaseManifest {
    pub schema_version: u32,
    pub tool: String,
    pub version: String,
    #[serde(default)]
    pub devmap_store_schema: Option<u32>,
    #[serde(default)]
    pub dc_store_schema: Option<u32>,
    #[serde(default)]
    pub workbench_schema: Option<u32>,
    pub signature: String,
    pub assets: Vec<SignedManifestAsset>,
}

/// Build the canonical UTF-8 payload signed by `generate-sidecar-manifest.mjs`
/// in DevCouncil and Manvi. Must remain byte-for-byte identical to
/// `canonicalSidecarManifestPayload` in both Node.js generators.
pub fn canonical_sidecar_manifest_payload(manifest: &SignedReleaseManifest) -> Vec<u8> {
    let mut sorted: Vec<&SignedManifestAsset> = manifest.assets.iter().collect();
    sorted.sort_by(|a, b| {
        a.target
            .cmp(&b.target)
            .then_with(|| a.asset_name.cmp(&b.asset_name))
    });
    let fmt_opt = |v: Option<u32>| v.map(|n| n.to_string()).unwrap_or_default();
    let mut out = String::new();
    let _ = writeln!(out, "waylode-sidecar-manifest-v{}", manifest.schema_version);
    let _ = writeln!(out, "tool={}", manifest.tool.trim());
    let _ = writeln!(out, "version={}", manifest.version.trim());
    let _ = writeln!(
        out,
        "devmap_store_schema={}",
        fmt_opt(manifest.devmap_store_schema)
    );
    let _ = writeln!(out, "dc_store_schema={}", fmt_opt(manifest.dc_store_schema));
    let _ = writeln!(
        out,
        "workbench_schema={}",
        fmt_opt(manifest.workbench_schema)
    );
    for entry in sorted {
        let _ = writeln!(
            out,
            "asset={}|{}|{}|{}|{}",
            entry.target.trim(),
            entry.asset_name.trim(),
            entry.format.trim().to_ascii_lowercase(),
            entry.asset_url.trim(),
            entry.sha256.trim().to_ascii_lowercase(),
        );
    }
    out.into_bytes()
}

/// Target triples accepted on `host_target`, in preference order.
///
/// Linux `gnu` hosts accept static `*-unknown-linux-musl` binaries (as Manvi
/// publishes) in addition to `*-unknown-linux-gnu` binaries (as DevCouncil
/// publishes), preferring an exact `gnu` match when both are present.
fn compatible_targets(host_target: &str) -> Vec<&str> {
    match host_target {
        "x86_64-unknown-linux-gnu" => {
            vec!["x86_64-unknown-linux-gnu", "x86_64-unknown-linux-musl"]
        }
        "aarch64-unknown-linux-gnu" => {
            vec!["aarch64-unknown-linux-gnu", "aarch64-unknown-linux-musl"]
        }
        other => vec![other],
    }
}

fn decode_verifying_key(encoded: &str) -> Result<VerifyingKey, String> {
    let trimmed = encoded.trim();
    let bytes = BASE64_STANDARD
        .decode(trimmed)
        .map_err(|e| format!("invalid base64 verifying key: {e}"))?;
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| "verifying key must decode to 32 bytes".to_string())?;
    VerifyingKey::from_bytes(&arr).map_err(|e| format!("invalid Ed25519 verifying key: {e}"))
}

fn is_safe_asset_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && !name.contains("..")
}

fn validate_manifest_schemas(
    manifest: &SignedReleaseManifest,
    tool: ExternalTool,
) -> Result<(), String> {
    let min_devmap = devmap_store::schema::MIN_READER_SCHEMA_VERSION;
    let cur_devmap = devmap_store::schema::CURRENT_SCHEMA_VERSION;
    let expected_dc = dc_store::SCHEMA_VERSION;
    let expected_wb = dc_store::workbench::WORKBENCH_SCHEMA;

    match tool {
        ExternalTool::Devmap => {
            let schema = manifest
                .devmap_store_schema
                .ok_or_else(|| "devmap manifest missing devmap_store_schema".to_string())?;
            let schema_i32 = i32::try_from(schema)
                .map_err(|_| format!("devmap_store_schema {schema} out of range"))?;
            if schema_i32 < min_devmap || schema_i32 > cur_devmap {
                return Err(format!(
                    "incompatible devmap_store_schema {schema_i32} (Waylode supports {min_devmap}..={cur_devmap})"
                ));
            }
            if let Some(dc) = manifest.dc_store_schema {
                if dc != expected_dc {
                    return Err(format!(
                        "incompatible dc_store_schema {dc} (Waylode requires {expected_dc})"
                    ));
                }
            }
            if let Some(wb) = manifest.workbench_schema {
                if i64::from(wb) != expected_wb {
                    return Err(format!(
                        "incompatible workbench_schema {wb} (Waylode requires {expected_wb})"
                    ));
                }
            }
        }
        ExternalTool::Manvi => {
            let dc = manifest
                .dc_store_schema
                .ok_or_else(|| "manvi manifest missing dc_store_schema".to_string())?;
            if dc != expected_dc {
                return Err(format!(
                    "incompatible dc_store_schema {dc} (Waylode requires {expected_dc})"
                ));
            }
            let wb = manifest
                .workbench_schema
                .ok_or_else(|| "manvi manifest missing workbench_schema".to_string())?;
            if i64::from(wb) != expected_wb {
                return Err(format!(
                    "incompatible workbench_schema {wb} (Waylode requires {expected_wb})"
                ));
            }
            if let Some(schema) = manifest.devmap_store_schema {
                let schema_i32 = i32::try_from(schema)
                    .map_err(|_| format!("devmap_store_schema {schema} out of range"))?;
                if schema_i32 < min_devmap || schema_i32 > cur_devmap {
                    return Err(format!(
                        "incompatible devmap_store_schema {schema_i32} (Waylode supports {min_devmap}..={cur_devmap})"
                    ));
                }
            }
        }
    }
    Ok(())
}

fn validate_manifest_asset(
    asset: &SignedManifestAsset,
    tool: ExternalTool,
    version: &str,
) -> Result<AssetFormat, String> {
    let name = asset.asset_name.trim();
    if !is_safe_asset_name(name) {
        return Err(format!("unsafe manifest asset_name: {name:?}"));
    }
    let sha = asset.sha256.trim();
    if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("invalid sha256 digest for {name}: {sha:?}"));
    }
    let format = AssetFormat::parse(&asset.format)?;
    let url = asset.asset_url.trim();
    if !url.starts_with("https://") {
        return Err(format!("non-https manifest asset_url: {url:?}"));
    }
    let allowed_repo = repo_for(tool)
        .trim_end_matches(".git")
        .trim_end_matches('/');
    let expected_url = format!("{allowed_repo}/releases/download/{version}/{name}");
    if url != expected_url {
        return Err(format!(
            "manifest asset_url {url:?} is not under allowlisted repository {allowed_repo:?}"
        ));
    }
    Ok(format)
}

/// Verify a [`SignedReleaseManifest`] against `trusted_keys_b64` using strict
/// Ed25519 verification (`verify_strict`), schema compatibility bounds, SemVer
/// tag validation, and strict repository URL allowlisting.
pub fn verify_signed_manifest_with_keys(
    manifest: &SignedReleaseManifest,
    expected_tool: ExternalTool,
    trusted_keys_b64: &[&str],
) -> Result<(), String> {
    if trusted_keys_b64.is_empty() {
        return Err("no trusted manifest verifying keys configured".to_string());
    }
    if manifest.schema_version != SIGNED_MANIFEST_SCHEMA_VERSION {
        return Err(format!(
            "unsupported manifest schema_version {} (expected {SIGNED_MANIFEST_SCHEMA_VERSION})",
            manifest.schema_version
        ));
    }
    if manifest.tool.trim() != expected_tool.as_str() {
        return Err(format!(
            "manifest tool {:?} does not match expected {}",
            manifest.tool,
            expected_tool.as_str()
        ));
    }
    let version = manifest.version.trim();
    if !is_valid_release_tag(version) {
        return Err(format!("invalid manifest release tag: {version:?}"));
    }
    validate_manifest_schemas(manifest, expected_tool)?;
    if manifest.assets.is_empty() {
        return Err("signed manifest contains no assets".to_string());
    }
    for asset in &manifest.assets {
        validate_manifest_asset(asset, expected_tool, version)?;
    }

    let sig_bytes = BASE64_STANDARD
        .decode(manifest.signature.trim())
        .map_err(|e| format!("invalid base64 manifest signature: {e}"))?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "manifest signature must decode to 64 bytes".to_string())?;
    let signature = Signature::from_bytes(&sig_arr);
    let payload = canonical_sidecar_manifest_payload(manifest);

    let mut parsed_any_key = false;
    for key_b64 in trusted_keys_b64 {
        let Ok(vk) = decode_verifying_key(key_b64) else {
            continue;
        };
        parsed_any_key = true;
        if vk.verify_strict(&payload, &signature).is_ok() {
            return Ok(());
        }
    }
    if !parsed_any_key {
        return Err("no valid trusted Ed25519 verifying keys configured".to_string());
    }
    Err("manifest Ed25519 signature verification failed".to_string())
}

/// Verify a [`SignedReleaseManifest`] against [`TRUSTED_MANIFEST_VERIFYING_KEYS`].
pub fn verify_signed_manifest(
    manifest: &SignedReleaseManifest,
    expected_tool: ExternalTool,
) -> Result<(), String> {
    verify_signed_manifest_with_keys(manifest, expected_tool, TRUSTED_MANIFEST_VERIFYING_KEYS)
}

/// Parse JSON and verify the manifest against `trusted_keys_b64`.
pub fn parse_and_verify_manifest(
    json: &str,
    expected_tool: ExternalTool,
    trusted_keys_b64: &[&str],
) -> Result<SignedReleaseManifest, String> {
    let manifest: SignedReleaseManifest =
        serde_json::from_str(json).map_err(|e| format!("invalid manifest JSON: {e}"))?;
    verify_signed_manifest_with_keys(&manifest, expected_tool, trusted_keys_b64)?;
    Ok(manifest)
}

/// Select the best compatible asset from a verified manifest for `host_target`.
pub fn select_manifest_asset<'a>(
    manifest: &'a SignedReleaseManifest,
    host_target: &str,
) -> Option<&'a SignedManifestAsset> {
    for candidate in compatible_targets(host_target) {
        if let Some(asset) = manifest
            .assets
            .iter()
            .find(|a| a.target.trim() == candidate)
        {
            return Some(asset);
        }
    }
    None
}

/// One prebuilt this build of GitPulse will install: a release tag, the asset
/// in it for one target, and that asset's SHA-256 as recorded here.
#[derive(Debug, Clone, Copy)]
pub struct PinnedRelease {
    pub tool: &'static str,
    /// Release tag, `vMAJOR.MINOR.PATCH`.
    pub version: &'static str,
    pub target: &'static str,
    pub asset_name: &'static str,
    pub format: AssetFormat,
    /// 64 lowercase hex characters.
    pub sha256: &'static str,
}

/// The prebuilts GitPulse will install.
///
/// A SHA-256 is only worth pinning for an artifact that was downloaded,
/// checked against its release's published sums, run, and found compatible
/// with what this build reads. The unpacker handles every format the sibling
/// projects publish (`devmap-cli-<target>.tar.xz`, Manvi's raw binaries), but
/// no published release is compatible yet, so the table is empty:
///
/// - devmap: the latest release, v0.2.3, writes store schema 22 and this
///   reader requires at least 29 (`MIN_READER_SCHEMA_VERSION`).
/// - Manvi: the latest release, v0.0.5, was built against DevCouncil
///   `97741aec`, whose dc-store is schema 9 with no workbench schema; this
///   build's profile is dc-store 11 / workbench 17, and the profile migrates
///   one way, so that Manvi would be a stale reader of the shared task store.
///
/// Pin a tool once a release that reads the current schemas is published,
/// downloaded and checked; until then the rung reports itself unavailable and
/// the pinned source installs are used.
pub const PINNED_RELEASES: &[PinnedRelease] = &[];

/// The pin for `tool` on `target`, if the table has one.
fn pinned_for<'a>(
    table: &'a [PinnedRelease],
    tool: ExternalTool,
    target: &str,
) -> Option<&'a PinnedRelease> {
    for candidate in compatible_targets(target) {
        if let Some(pin) = table
            .iter()
            .find(|pin| pin.tool == tool.as_str() && pin.target == candidate)
        {
            return Some(pin);
        }
    }
    None
}

/// Where `pin` is downloaded from: an exact tag, never `latest`.
fn pinned_asset_url(tool: ExternalTool, pin: &PinnedRelease) -> String {
    format!(
        "{}/releases/download/{}/{}",
        repo_for(tool).trim_end_matches(".git"),
        pin.version,
        pin.asset_name
    )
}

fn release_urls_in(table: &[PinnedRelease], tool: ExternalTool) -> ReleaseAvailability {
    release_urls_in_for_target(table, tool, platform_target())
}

fn release_urls_in_for_target(
    table: &[PinnedRelease],
    tool: ExternalTool,
    target: &str,
) -> ReleaseAvailability {
    if let Err(reason) = platform_supported_for_target(tool, target) {
        return ReleaseAvailability::Unavailable { reason };
    }
    match pinned_for(table, tool, target) {
        Some(pin) => ReleaseAvailability::Available {
            asset_url: pinned_asset_url(tool, pin),
            version: pin.version.to_string(),
            sha256: pin.sha256.to_ascii_lowercase(),
            asset_name: pin.asset_name.to_string(),
        },
        None => ReleaseAvailability::Unavailable {
            reason: format!(
                "no pinned prebuilt {} release for {target}; Waylode installs only releases whose \
                 checksum it carries",
                tool.as_str()
            ),
        },
    }
}

pub fn release_urls(tool: ExternalTool) -> ReleaseAvailability {
    release_urls_in(PINNED_RELEASES, tool)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PrereleaseId {
    Numeric(u64),
    AlphaNumeric(String),
}

impl Ord for PrereleaseId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            // SemVer 2.0.0 §11.4.3: numeric identifiers always have lower precedence
            // than non-numeric identifiers.
            (Self::Numeric(_), Self::AlphaNumeric(_)) => Ordering::Less,
            (Self::AlphaNumeric(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNumeric(a), Self::AlphaNumeric(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PrereleaseId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SemVer {
    major: u32,
    minor: u32,
    patch: u32,
    prerelease: Vec<PrereleaseId>,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(
                || match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                    // SemVer 2.0.0 §11.3: a normal version has higher precedence
                    // than a pre-release version.
                    (true, true) => Ordering::Equal,
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    (false, false) => {
                        for (a, b) in self.prerelease.iter().zip(other.prerelease.iter()) {
                            let ord = a.cmp(b);
                            if ord != Ordering::Equal {
                                return ord;
                            }
                        }
                        self.prerelease.len().cmp(&other.prerelease.len())
                    }
                },
            )
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn parse_prerelease(raw: &str) -> Option<Vec<PrereleaseId>> {
    if raw.is_empty() {
        return None;
    }
    let mut ids = Vec::new();
    for part in raw.split('.') {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return None;
        }
        if part.bytes().all(|b| b.is_ascii_digit()) {
            let num = part.parse::<u64>().ok()?;
            ids.push(PrereleaseId::Numeric(num));
        } else {
            ids.push(PrereleaseId::AlphaNumeric(part.to_string()));
        }
    }
    Some(ids)
}

/// Strict validation of a release tag (`vMAJOR.MINOR.PATCH` with optional
/// SemVer 2.0.0 prerelease suffix, e.g. `v0.2.5-rc.1`).
pub(crate) fn is_valid_release_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix('v') else {
        return false;
    };
    let (core, pre) = match rest.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (rest, None),
    };
    let mut parts = core.split('.');
    let (Some(a), Some(b), Some(c), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if ![a, b, c].iter().all(|p| {
        !p.is_empty() && p.bytes().all(|ch| ch.is_ascii_digit()) && p.parse::<u32>().is_ok()
    }) {
        return false;
    }
    match pre {
        Some(p) => parse_prerelease(p).is_some(),
        None => true,
    }
}

/// Extract the first SemVer 2.0.0 version (`MAJOR.MINOR.PATCH[-prerelease]`)
/// from free-form text such as `v0.2.5-rc.1` or `devmap 0.2.4 (store schema 26)`.
fn parse_semver(text: &str) -> Option<SemVer> {
    let bytes = text.as_bytes();
    let mut start = 0;
    while start < bytes.len() {
        if !bytes[start].is_ascii_digit() {
            start += 1;
            continue;
        }
        let mut end = start;
        while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
            end += 1;
        }
        let mut parts = text[start..end].split('.').map(|p| p.parse::<u32>().ok());
        if let (Some(Some(major)), Some(Some(minor)), Some(Some(patch))) =
            (parts.next(), parts.next(), parts.next())
        {
            let mut prerelease = Vec::new();
            if bytes.get(end) == Some(&b'-') {
                let pre_start = end + 1;
                let mut pre_end = pre_start;
                while pre_end < bytes.len()
                    && (bytes[pre_end].is_ascii_alphanumeric()
                        || bytes[pre_end] == b'.'
                        || bytes[pre_end] == b'-')
                {
                    pre_end += 1;
                }
                if let Some(ids) = parse_prerelease(&text[pre_start..pre_end]) {
                    prerelease = ids;
                }
            }
            return Some(SemVer {
                major,
                minor,
                patch,
                prerelease,
            });
        }
        start = end;
    }
    None
}

/// `1.2.3` from the first `MAJOR.MINOR.PATCH` run in `text` (`v0.2.3`,
/// `devmap 0.2.4 (store schema 26 …)`). Pre-release suffixes are ignored.
pub(crate) fn version_triple(text: &str) -> Option<(u32, u32, u32)> {
    parse_semver(text).map(|v| (v.major, v.minor, v.patch))
}

/// Refuses to replace an installed `installed` version with an older
/// `pinned` one, comparing prerelease identifiers per SemVer 2.0.0. An
/// installed binary whose version cannot be read does not block the install; a
/// candidate whose own version cannot be read does.
fn refuse_downgrade(installed: Option<&str>, pinned: &str) -> Result<(), String> {
    let pinned_version = parse_semver(pinned)
        .ok_or_else(|| format!("pinned release version {pinned:?} is not MAJOR.MINOR.PATCH"))?;
    match installed.and_then(parse_semver) {
        Some(current) if current > pinned_version => Err(format!(
            "refusing to downgrade: {} is installed and the candidate release is {pinned}",
            installed.unwrap_or_default().trim()
        )),
        _ => Ok(()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedRelease {
    asset_url: String,
    version: String,
    sha256: String,
    asset_name: String,
    format: AssetFormat,
}

impl ResolvedRelease {
    fn into_availability(self) -> ReleaseAvailability {
        ReleaseAvailability::Available {
            asset_url: self.asset_url,
            version: self.version,
            sha256: self.sha256,
            asset_name: self.asset_name,
        }
    }
}

/// Resolve the best prebuilt release for `tool` on `host_target` from a
/// compile-time `table` and an optional already-verified [`SignedReleaseManifest`].
///
/// A verified signed manifest is preferred when it supplies a version `>=` the
/// pinned baseline (or when no pin exists). A manifest older than a compiled-in
/// pin is refused rather than silently downgrading.
fn resolve_release_from_sources(
    table: &[PinnedRelease],
    manifest: Option<&SignedReleaseManifest>,
    tool: ExternalTool,
    host_target: &str,
) -> Result<ResolvedRelease, String> {
    platform_supported_for_target(tool, host_target)?;

    let pinned = pinned_for(table, tool, host_target).map(|pin| ResolvedRelease {
        asset_url: pinned_asset_url(tool, pin),
        version: pin.version.to_string(),
        sha256: pin.sha256.to_ascii_lowercase(),
        asset_name: pin.asset_name.to_string(),
        format: pin.format,
    });

    if let Some(m) = manifest {
        if let Some(asset) = select_manifest_asset(m, host_target) {
            let format = AssetFormat::parse(&asset.format)?;
            let manifest_candidate = ResolvedRelease {
                asset_url: asset.asset_url.trim().to_string(),
                version: m.version.trim().to_string(),
                sha256: asset.sha256.trim().to_ascii_lowercase(),
                asset_name: asset.asset_name.trim().to_string(),
                format,
            };
            if let Some(ref pin) = pinned {
                if refuse_downgrade(Some(&pin.version), &manifest_candidate.version).is_err() {
                    return Ok(pin.clone());
                }
            }
            return Ok(manifest_candidate);
        }
    }

    pinned.ok_or_else(|| {
        format!(
            "no pinned or verified signed prebuilt {} release for {host_target}",
            tool.as_str()
        )
    })
}

fn manifest_latest_url(tool: ExternalTool) -> String {
    format!(
        "{}/releases/latest/download/{SIDECAR_MANIFEST_FILENAME}",
        repo_for(tool)
            .trim_end_matches(".git")
            .trim_end_matches('/')
    )
}

fn fetch_signed_manifest(tool: ExternalTool) -> Result<SignedReleaseManifest, String> {
    if TRUSTED_MANIFEST_VERIFYING_KEYS.is_empty() {
        return Err("no trusted manifest verifying keys configured".to_string());
    }
    let url = manifest_latest_url(tool);
    let curl =
        process::find_external_tool("curl").ok_or_else(|| "curl is not installed".to_string())?;
    let mut cmd = Command::new(&curl);
    let mut args: Vec<String> = ["-q", "-fsSL", "-L"].map(String::from).into();
    args.extend(CURL_HTTPS_ONLY.map(String::from));
    args.extend([
        "--max-redirs".to_string(),
        MAX_CURL_REDIRS.to_string(),
        "--connect-timeout".to_string(),
        MAX_CURL_CONNECT_SECS.to_string(),
        "--max-time".to_string(),
        DEFAULT_HEAD_TIMEOUT.as_secs().to_string(),
        "--max-filesize".to_string(),
        MANIFEST_DOWNLOAD_CAP.to_string(),
        url,
    ]);
    cmd.args(args);
    #[cfg(test)]
    NETWORK_PROBES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let run = process::run_bounded_capped(
        cmd,
        "curl fetch manifest",
        DEFAULT_HEAD_TIMEOUT,
        None,
        MANIFEST_DOWNLOAD_CAP,
    )
    .map_err(|e| e.message().to_string())?;
    let run = run
        .require_complete("curl fetch manifest")
        .map_err(|e| e.message().to_string())?;
    if !run.success {
        return Err(format!("manifest fetch failed (exit {})", run.status_code));
    }
    let text = String::from_utf8(run.stdout)
        .map_err(|_| "fetched manifest is not valid UTF-8".to_string())?;
    parse_and_verify_manifest(&text, tool, TRUSTED_MANIFEST_VERIFYING_KEYS)
}

fn probe_resolved_release(tool: ExternalTool) -> Result<ResolvedRelease, String> {
    let manifest = fetch_signed_manifest(tool).ok();
    let resolved =
        resolve_release_from_sources(PINNED_RELEASES, manifest.as_ref(), tool, platform_target())?;
    match http_head_ok(&resolved.asset_url) {
        Ok(true) => Ok(resolved),
        Ok(false) => Err(format!(
            "release asset {} ({}) is not published at its URL",
            resolved.asset_name, resolved.version
        )),
        Err(e) => Err(format!(
            "could not check releases for {}: {}",
            tool.as_str(),
            e.message()
        )),
    }
}

/// Probe whether a release asset exists (HEAD / lightweight GET). Soft: a
/// network failure is "unavailable", not an install error yet.
pub fn probe_release(tool: ExternalTool) -> ReleaseAvailability {
    match probe_resolved_release(tool) {
        Ok(resolved) => resolved.into_availability(),
        Err(reason) => ReleaseAvailability::Unavailable { reason },
    }
}

/// Every network round trip this module has made, counted so a test can assert
/// that a path it believes is local really made none.
///
/// A wall-clock bound cannot answer that question: a probe served from a warm
/// DNS cache is fast, and a loaded machine is slow with no probe at all. This
/// counts the thing itself. Callers serialize with [`super::network_serial`],
/// because the count is process-wide and the suite runs in parallel.
#[cfg(test)]
pub(super) static NETWORK_PROBES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(super) fn network_probes() -> usize {
    NETWORK_PROBES.load(std::sync::atomic::Ordering::SeqCst)
}

/// Prefix of the line `curl_head_args` asks curl to print after the headers:
/// the final response's status, after every redirect.
const HEAD_STATUS_PREFIX: &str = "gitpulse-http-status:";

/// Default timeout for a single HTTP HEAD probe.
const DEFAULT_HEAD_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum number of HTTPS redirects curl will follow on a HEAD or download.
const MAX_CURL_REDIRS: &str = "5";

/// Maximum seconds curl may spend establishing a connection before failing.
const MAX_CURL_CONNECT_SECS: u64 = 10;

/// No `-f`: with it a 404 exits with a code (56 on a HEAD to GitHub, measured
/// 2026-10-17) that does not tell "the asset is not there" from "the server
/// could not be asked". The status is read from `-w` instead.
///
/// `-q` MUST be the very first argument: curl ignores `~/.curlrc` only when
/// `-q` is passed first, preventing ambient user config from injecting auth
/// headers, proxies or protocol overrides into anonymous release probes.
#[cfg(test)]
fn curl_head_args(url: &str) -> Vec<String> {
    curl_head_args_with_timeout(url, DEFAULT_HEAD_TIMEOUT)
}

fn curl_head_args_with_timeout(url: &str, timeout: Duration) -> Vec<String> {
    let max_secs = timeout.as_secs().max(1);
    let connect_secs = max_secs.min(MAX_CURL_CONNECT_SECS);
    let mut args: Vec<String> = ["-q", "-sI", "-L"].map(String::from).into();
    args.extend(CURL_HTTPS_ONLY.map(String::from));
    args.extend([
        "--max-redirs".to_string(),
        MAX_CURL_REDIRS.to_string(),
        "--connect-timeout".to_string(),
        connect_secs.to_string(),
        "--max-time".to_string(),
        max_secs.to_string(),
        "-w".to_string(),
        format!("\n{HEAD_STATUS_PREFIX}%{{http_code}}\n"),
        url.to_string(),
    ]);
    args
}

/// What a HEAD answered: `Ok(true)` for a 2xx, `Ok(false)` only when the
/// server said the thing is not there (404, 410), and `Err` for everything
/// else. A DNS failure, a timeout, a 403 or a 5xx is a question that went
/// unanswered, never evidence of absence.
fn head_verdict(success: bool, stdout: &[u8]) -> Result<bool, String> {
    let text = String::from_utf8_lossy(stdout);
    let code = text
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(HEAD_STATUS_PREFIX))
        .map(str::trim)
        .ok_or_else(|| "curl reported no HTTP status".to_string())?;
    let status: u16 = code
        .parse()
        .map_err(|_| format!("curl reported an unreadable HTTP status '{code}'"))?;
    match (success, status) {
        (true, 200..=299) => Ok(true),
        (true, 404 | 410) => Ok(false),
        (_, 0) => Err("no HTTP response (name resolution, connection or deadline)".into()),
        (false, _) => Err(format!("the request ended early after HTTP {status}")),
        (true, _) => Err(format!("HTTP {status}")),
    }
}

fn curl_download_args(url: &str, dest: &Path) -> Vec<String> {
    let mut args: Vec<String> = ["-q", "-fsSL", "-L"].map(String::from).into();
    args.extend(CURL_HTTPS_ONLY.map(String::from));
    args.extend([
        "--max-redirs".to_string(),
        MAX_CURL_REDIRS.to_string(),
        "--connect-timeout".to_string(),
        MAX_CURL_CONNECT_SECS.to_string(),
        "--max-time".to_string(),
        DOWNLOAD_DEADLINE.as_secs().to_string(),
        "--max-filesize".to_string(),
        DOWNLOAD_CAP.to_string(),
        "-o".to_string(),
        dest.display().to_string(),
        url.to_string(),
    ]);
    args
}

pub(crate) fn http_head_ok(url: &str) -> Result<bool, CommandError> {
    http_head_ok_with_timeout(url, DEFAULT_HEAD_TIMEOUT)
}

pub(crate) fn http_head_ok_with_timeout(
    url: &str,
    timeout: Duration,
) -> Result<bool, CommandError> {
    if timeout.is_zero() {
        return Err("HTTP HEAD deadline exhausted before probe could start".into());
    }
    #[cfg(test)]
    NETWORK_PROBES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let curl =
        process::find_external_tool("curl").ok_or_else(|| "curl is not installed".to_string())?;
    let mut cmd = Command::new(&curl);
    cmd.args(curl_head_args_with_timeout(url, timeout));
    let run = process::run_bounded_capped(cmd, "curl head", timeout, None, 64 * 1024)?;
    // Refuse truncated header output loudly: if the response exceeded the
    // 64 KiB capture cap, the `-w` status trailer may have been cut off.
    let run = run.require_complete("curl head")?;
    head_verdict(run.success, &run.stdout)
        .map_err(|e| format!("{e} (curl exit {})", run.status_code))
        .map_err(CommandError::from)
}

fn download_to(url: &str, dest: &Path) -> Result<(), CommandError> {
    let curl =
        process::find_external_tool("curl").ok_or_else(|| "curl is not installed".to_string())?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let mut cmd = Command::new(&curl);
    cmd.args(curl_download_args(url, dest));
    let run = process::run_bounded_capped(
        cmd,
        "curl download",
        DOWNLOAD_DEADLINE,
        None,
        DOWNLOAD_OUTPUT_CAP,
    )?;
    if !run.success {
        let err = String::from_utf8_lossy(&run.stderr);
        return Err(format!(
            "download failed (exit {}): {}",
            run.status_code,
            err.chars().take(240).collect::<String>()
        )
        .into());
    }
    if !dest.is_file() {
        return Err(format!("download produced no file at {}", dest.display()).into());
    }
    // `--max-filesize` only acts on a declared Content-Length, so the file that
    // actually landed is measured too.
    let size = fs::metadata(dest).map_err(|e| e.to_string())?.len();
    if size > DOWNLOAD_CAP as u64 {
        let _ = fs::remove_file(dest);
        return Err(format!("download is {size} bytes, over the {DOWNLOAD_CAP} byte cap").into());
    }
    Ok(())
}

/// Parse a `.sha256` file: either `hex  filename` or a bare 64-char hex.
pub fn parse_checksum_file(text: &str) -> Result<String, String> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .ok_or_else(|| "checksum file is empty".to_string())?;
    // GNU checksum tools prefix the record with one backslash when the
    // filename contains backslashes/newlines. It is not part of the digest.
    // Only accept that marker with the full GNU digest + mode + filename shape.
    let line = if let Some(escaped) = line.strip_prefix('\\') {
        let bytes = escaped.as_bytes();
        if bytes.len() <= 66
            || bytes.get(64) != Some(&b' ')
            || !matches!(bytes.get(65), Some(b' ' | b'*'))
        {
            return Err("malformed escaped checksum record".into());
        }
        escaped
    } else {
        line
    };
    let hex = line
        .split_whitespace()
        .next()
        .ok_or_else(|| "checksum file has no hex digest".to_string())?;
    let hex = hex.to_ascii_lowercase();
    if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("checksum digest is not a 64-char hex: {hex}"));
    }
    Ok(hex)
}

/// Format a SHA-256 digest as 64 lowercase hex characters.
fn sha256_hex(digest: &[u8]) -> String {
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Compute SHA-256 of a file in-process using the `sha2` crate.
pub fn file_sha256_hex(path: &Path) -> Result<String, CommandError> {
    let mut file = File::open(path)
        .map_err(|e| CommandError::from(format!("read {}: {e}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| CommandError::from(format!("read {}: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(sha256_hex(&hasher.finalize()))
}

/// Compute SHA-256 of `bytes` in-process using the `sha2` crate.
pub fn bytes_sha256_hex(bytes: &[u8]) -> Result<String, CommandError> {
    Ok(sha256_hex(&Sha256::digest(bytes)))
}

/// Verify `path`'s digest equals `expected_hex`. Mismatch is a hard error.
pub fn verify_checksum(path: &Path, expected_hex: &str) -> Result<(), CommandError> {
    let actual = file_sha256_hex(path)?;
    let expected = expected_hex.to_ascii_lowercase();
    if actual != expected {
        return Err(format!(
            "checksum mismatch for {}: expected {expected}, got {actual} — refusing to install (will not fall back)",
            path.display()
        ).into());
    }
    Ok(())
}

/// App-owned bin directory path without creating it on disk.
pub(crate) fn app_bin_dir_path() -> Result<PathBuf, String> {
    let cfg = crate::tool_config::config_path()?;
    let base = cfg
        .parent()
        .ok_or_else(|| format!("tools.json path {} has no parent directory", cfg.display()))?;
    Ok(base.join("bin"))
}

/// App-owned bin directory for installed prebuilts.
///
/// Follows `config_path()` so `GITPULSE_TOOL_CONFIG` tests (and anyone who
/// relocates tools.json) keep binaries next to that file instead of writing
/// into the real Application Support directory.
pub fn app_bin_dir() -> Result<PathBuf, String> {
    let dir = app_bin_dir_path()?;
    fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    Ok(dir)
}

#[derive(Debug)]
struct ZipCentralEntry {
    name: String,
    compression_method: u16,
    crc32: u32,
    compressed_size: u32,
    uncompressed_size: u32,
    local_header_offset: u32,
}

fn read_u16_le(buf: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        buf.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn read_u32_le(buf: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        buf.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn zip_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

fn validate_zip_entry_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("zip archive contains an empty entry path".to_string());
    }
    if name.contains('\0') {
        return Err(format!("zip entry contains NUL byte: {name:?}"));
    }
    if name.starts_with('/') || name.starts_with('\\') {
        return Err(format!("zip entry has absolute path: {name:?}"));
    }
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(format!("zip entry has Windows drive prefix: {name:?}"));
    }
    for component in name.split(['/', '\\']) {
        if component == ".." {
            return Err(format!("zip entry contains path traversal: {name:?}"));
        }
    }
    Ok(())
}

/// Inspect the ZIP central directory in pure Rust before extraction, rejecting
/// corrupt structures, absolute paths, `..` traversal components, Unix symlink
/// entries (`S_IFLNK`), and archives whose total uncompressed size exceeds
/// [`DOWNLOAD_CAP`].
fn validate_zip_bytes(data: &[u8]) -> Result<Vec<ZipCentralEntry>, String> {
    const EOCD_SIG: u32 = 0x0605_4b50;
    const CD_SIG: u32 = 0x0201_4b50;
    const MIN_EOCD: usize = 22;

    if data.len() < MIN_EOCD {
        return Err("zip archive is truncated or invalid".to_string());
    }
    let search_start = data.len().saturating_sub(MIN_EOCD + 65_535);
    let eocd_pos = (search_start..=data.len() - MIN_EOCD)
        .rev()
        .find(|&pos| read_u32_le(data, pos) == Some(EOCD_SIG))
        .ok_or_else(|| "zip archive missing end-of-central-directory record".to_string())?;

    let entry_count =
        read_u16_le(data, eocd_pos + 10).ok_or_else(|| "zip EOCD truncated".to_string())? as usize;
    let cd_size =
        read_u32_le(data, eocd_pos + 12).ok_or_else(|| "zip EOCD truncated".to_string())? as usize;
    let cd_offset =
        read_u32_le(data, eocd_pos + 16).ok_or_else(|| "zip EOCD truncated".to_string())? as usize;

    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or_else(|| "zip central directory bounds overflow".to_string())?;
    if cd_end > eocd_pos {
        return Err("zip central directory extends past EOCD".to_string());
    }

    let mut entries = Vec::with_capacity(entry_count);
    let mut cursor = cd_offset;
    let mut total_uncompressed: u64 = 0;

    for _ in 0..entry_count {
        if cursor + 46 > cd_end || read_u32_le(data, cursor) != Some(CD_SIG) {
            return Err("zip central directory header is corrupt".to_string());
        }
        let version_made_by = read_u16_le(data, cursor + 4).unwrap_or(0);
        let compression_method = read_u16_le(data, cursor + 10).unwrap_or(0);
        let crc32 = read_u32_le(data, cursor + 16).unwrap_or(0);
        let compressed_size = read_u32_le(data, cursor + 20).unwrap_or(0);
        let uncompressed_size = read_u32_le(data, cursor + 24).unwrap_or(0);
        let name_len = read_u16_le(data, cursor + 28).unwrap_or(0) as usize;
        let extra_len = read_u16_le(data, cursor + 30).unwrap_or(0) as usize;
        let comment_len = read_u16_le(data, cursor + 32).unwrap_or(0) as usize;
        let external_attr = read_u32_le(data, cursor + 38).unwrap_or(0);
        let local_header_offset = read_u32_le(data, cursor + 42).unwrap_or(0);

        let name_start = cursor + 46;
        let name_end = name_start + name_len;
        let next = name_end + extra_len + comment_len;
        if next > cd_end {
            return Err("zip central directory entry truncated".to_string());
        }

        let name = std::str::from_utf8(&data[name_start..name_end])
            .map_err(|_| "zip entry name is not valid UTF-8".to_string())?
            .to_string();
        validate_zip_entry_name(&name)?;

        // Reject Unix symlink entries (creator OS 3 = Unix, S_IFMT = 0o170000, S_IFLNK = 0o120000).
        let creator_os = version_made_by >> 8;
        let unix_mode = (external_attr >> 16) & 0o170000;
        if creator_os == 3 && unix_mode == 0o120000 {
            return Err(format!("zip archive entry {name:?} is a symlink"));
        }

        total_uncompressed = total_uncompressed.saturating_add(u64::from(uncompressed_size));
        if total_uncompressed > DOWNLOAD_CAP as u64 {
            return Err(format!(
                "zip uncompressed size exceeds {DOWNLOAD_CAP} byte cap"
            ));
        }

        entries.push(ZipCentralEntry {
            name,
            compression_method,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset,
        });
        cursor = next;
    }

    Ok(entries)
}

fn extract_stored_zip_entry<'a>(
    data: &'a [u8],
    entry: &ZipCentralEntry,
) -> Result<&'a [u8], String> {
    const LOCAL_SIG: u32 = 0x0403_4b50;
    let pos = entry.local_header_offset as usize;
    if pos + 30 > data.len() || read_u32_le(data, pos) != Some(LOCAL_SIG) {
        return Err("zip local file header is corrupt".to_string());
    }
    let name_len = read_u16_le(data, pos + 26).unwrap_or(0) as usize;
    let extra_len = read_u16_le(data, pos + 28).unwrap_or(0) as usize;
    let payload_start = pos + 30 + name_len + extra_len;
    let payload_end = payload_start
        .checked_add(entry.compressed_size as usize)
        .ok_or_else(|| "zip entry bounds overflow".to_string())?;
    let payload = data
        .get(payload_start..payload_end)
        .ok_or_else(|| "zip entry payload truncated".to_string())?;
    if payload.len() != entry.uncompressed_size as usize {
        return Err("zip stored entry size mismatch".to_string());
    }
    if zip_crc32(payload) != entry.crc32 {
        return Err(format!("zip CRC-32 mismatch for {}", entry.name));
    }
    Ok(payload)
}

fn unpack_zip_archive(
    archive: &Path,
    expected_binary: &str,
    dest: &Path,
) -> Result<(), CommandError> {
    let data = fs::read(archive).map_err(|e| format!("read zip {}: {e}", archive.display()))?;
    let entries = validate_zip_bytes(&data)?;

    let matching = entries
        .iter()
        .find(|e| {
            !e.name.ends_with('/')
                && !e.name.ends_with('\\')
                && e.name.rsplit(['/', '\\']).next() == Some(expected_binary)
        })
        .ok_or_else(|| format!("archive did not contain {expected_binary}"))?;

    // Fast pure-Rust path for uncompressed (store-mode) zip entries.
    if matching.compression_method == 0 {
        let bytes = extract_stored_zip_entry(&data, matching)?;
        fs::write(dest, bytes).map_err(|e| format!("write binary: {e}"))?;
        return Ok(());
    }

    // For deflated zips, extract into a clean temporary directory after the
    // pure-Rust central-directory safety check, then locate with `find_named_file`
    // (which also refuses symlinks).
    let tmp = archive
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!("extract-zip-{}", expected_binary.replace('.', "_")));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| format!("extract dir: {e}"))?;

    let cmd = if cfg!(windows) {
        let tar =
            process::find_external_tool("tar").ok_or_else(|| "tar is not installed".to_string())?;
        let mut c = Command::new(&tar);
        c.args([
            "-xf",
            &archive.display().to_string(),
            "-C",
            &tmp.display().to_string(),
        ]);
        c
    } else {
        let unzip = process::find_external_tool("unzip")
            .ok_or_else(|| "unzip is not installed".to_string())?;
        let mut c = Command::new(&unzip);
        c.args([
            "-o",
            "-q",
            &archive.display().to_string(),
            "-d",
            &tmp.display().to_string(),
        ]);
        c
    };

    let run = process::run_bounded_capped(
        cmd,
        "zip extract",
        Duration::from_secs(120),
        None,
        64 * 1024,
    )?;
    if !run.success {
        let _ = fs::remove_dir_all(&tmp);
        return Err(format!(
            "zip extract failed: {}",
            String::from_utf8_lossy(&run.stderr)
        )
        .into());
    }
    let found = find_named_file(&tmp, expected_binary)?;
    fs::copy(&found, dest).map_err(|e| format!("copy binary: {e}"))?;
    let _ = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Put the executable from a verified `archive` at `dest`, as `format` says it
/// is packaged. The tar flag is explicit per format (no auto-detection), so an
/// asset that is not what its pin declares fails instead of being guessed at.
fn unpack_asset(
    archive: &Path,
    format: AssetFormat,
    tool: ExternalTool,
    dest: &Path,
) -> Result<(), CommandError> {
    unpack_asset_named(archive, format, binary_name(tool), dest)
}

fn unpack_asset_named(
    archive: &Path,
    format: AssetFormat,
    expected_binary: &str,
    dest: &Path,
) -> Result<(), CommandError> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    match format {
        AssetFormat::Raw => {
            fs::copy(archive, dest).map_err(|e| format!("copy binary: {e}"))?;
        }
        AssetFormat::Zip => {
            unpack_zip_archive(archive, expected_binary, dest)?;
        }
        AssetFormat::TarGz | AssetFormat::TarXz => {
            let flag = if format == AssetFormat::TarGz {
                "-xzf"
            } else {
                "-xJf"
            };
            let tar = process::find_external_tool("tar")
                .ok_or_else(|| "tar is not installed".to_string())?;
            let tmp = archive
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(format!("extract-{}", expected_binary.replace('.', "_")));
            let _ = fs::remove_dir_all(&tmp);
            fs::create_dir_all(&tmp).map_err(|e| format!("extract dir: {e}"))?;
            let mut cmd = Command::new(&tar);
            cmd.args([
                flag,
                &archive.display().to_string(),
                "-C",
                &tmp.display().to_string(),
            ]);
            let run = process::run_bounded_capped(
                cmd,
                "tar extract",
                Duration::from_secs(120),
                None,
                64 * 1024,
            )?;
            if !run.success {
                return Err(format!(
                    "tar extract failed: {}",
                    String::from_utf8_lossy(&run.stderr)
                )
                .into());
            }
            let found = find_named_file(&tmp, expected_binary)?;
            fs::copy(&found, dest).map_err(|e| format!("copy binary: {e}"))?;
            let _ = fs::remove_dir_all(&tmp);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(dest).map_err(|e| e.to_string())?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(dest, perms).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn find_named_file(root: &Path, name: &str) -> Result<PathBuf, String> {
    // The archive is attacker-shaped until proven otherwise, so the walk never
    // follows a link: a symlinked directory could lead out of the extraction
    // root, and a symlinked binary would copy whatever it points at.
    fn walk(dir: &Path, name: &str, out: &mut Option<PathBuf>) -> Result<(), String> {
        for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            let named = path.file_name().and_then(|s| s.to_str()) == Some(name);
            if kind.is_symlink() {
                if named {
                    return Err(format!("archive entry {name} is a symlink"));
                }
            } else if kind.is_dir() {
                walk(&path, name, out)?;
            } else if named {
                *out = Some(path);
            }
            if out.is_some() {
                return Ok(());
            }
        }
        Ok(())
    }
    let mut found = None;
    walk(root, name, &mut found)?;
    found.ok_or_else(|| format!("archive did not contain {name}"))
}

/// A fixed, empty directory the toolchain installs run from, under the app's
/// own data. `cargo` reads `.cargo/config.toml` from every ancestor of its
/// working directory and `go` reads `go.work`/`go.mod`, so running from the
/// launch directory would let a file there redirect the install.
pub fn install_work_dir() -> Result<PathBuf, String> {
    let dir = app_bin_dir()?.join(".install-cwd");
    fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Download the pinned or verified signed-manifest asset, verify it against
/// the expected digest (refuse on mismatch), refuse a downgrade, and install
/// into the app bin dir.
pub fn install_prebuilt(tool: ExternalTool) -> Result<PathBuf, CommandError> {
    let resolved = probe_resolved_release(tool).map_err(CommandError::from)?;

    let dest = app_bin_dir()?.join(binary_name(tool));
    if dest.is_file() {
        let installed = super::probe_version(&dest.display().to_string(), tool);
        refuse_downgrade(installed.as_deref(), &resolved.version)?;
    }

    let work = app_bin_dir()?.join(format!(".download-{}", tool.as_str()));
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let archive = work.join(&resolved.asset_name);
    download_to(&resolved.asset_url, &archive)?;

    // Verify before trusting — mismatch refuses; never fall back.
    verify_checksum(&archive, &resolved.sha256)?;

    unpack_asset(&archive, resolved.format, tool, &dest)?;
    let _ = fs::remove_dir_all(&work);
    Ok(dest)
}

/// Test seam: write bytes and refuse when checksum disagrees.
#[cfg(test)]
pub fn install_bytes_with_checksum(
    bytes: &[u8],
    expected_hex: &str,
    dest: &Path,
) -> Result<(), CommandError> {
    use std::io::Write;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    {
        let mut f = File::create(dest).map_err(|e| e.to_string())?;
        f.write_all(bytes).map_err(|e| e.to_string())?;
    }
    verify_checksum(dest, expected_hex)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn find_named_file_never_follows_a_symlinked_directory_or_returns_a_symlink() {
        use std::os::unix::fs::symlink;
        let outside = tempfile::TempDir::new().unwrap();
        fs::write(outside.path().join("devmap"), b"outside").unwrap();

        // A directory link that leads out of the extraction root.
        let via_dir = tempfile::TempDir::new().unwrap();
        symlink(outside.path(), via_dir.path().join("link")).unwrap();
        assert!(
            super::find_named_file(via_dir.path(), "devmap").is_err(),
            "a binary reachable only through a symlinked directory must not be found"
        );

        // The binary itself being a link to a file outside the root.
        let via_file = tempfile::TempDir::new().unwrap();
        symlink(
            outside.path().join("devmap"),
            via_file.path().join("devmap"),
        )
        .unwrap();
        assert!(
            super::find_named_file(via_file.path(), "devmap").is_err(),
            "a symlinked binary must be refused"
        );

        // A real file in a real subdirectory is still found.
        let honest = tempfile::TempDir::new().unwrap();
        fs::create_dir(honest.path().join("pkg")).unwrap();
        fs::write(honest.path().join("pkg/devmap"), b"ok").unwrap();
        assert_eq!(
            super::find_named_file(honest.path(), "devmap").unwrap(),
            honest.path().join("pkg/devmap")
        );
    }

    #[test]
    fn audit_digest_requires_complete_hex_output() {
        assert!(parse_checksum_file(&"z".repeat(64)).is_err());
        assert!(parse_checksum_file(&"a".repeat(63)).is_err());
    }
    use super::*;
    use std::io::Write;

    #[test]
    fn parse_checksum_accepts_gnu_escaped_filename_marker() {
        let digest = "abcdef0123456789".repeat(4);
        for separator in ["  ", " *"] {
            let record = format!("\\{digest}{separator}C:\\\\temp\\\\blob\\nname\n");
            assert_eq!(parse_checksum_file(&record).unwrap(), digest);
        }
        for malformed in [
            format!("\\{digest}"),
            format!("\\\\{digest}  file"),
            format!("\\{digest} wrong"),
        ] {
            assert!(parse_checksum_file(&malformed).is_err(), "{malformed}");
        }
    }

    #[test]
    fn parse_checksum_accepts_gnu_and_bare() {
        assert_eq!(
            parse_checksum_file(
                "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789  devmap.tar.gz\n"
            )
            .unwrap(),
            "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"
        );
        assert_eq!(
            parse_checksum_file(
                "ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789\n"
            )
            .unwrap(),
            "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"
        );
    }

    #[test]
    fn checksum_mismatch_refuses_without_fallback() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("blob");
        {
            let mut f = File::create(&path).unwrap();
            f.write_all(b"hello").unwrap();
        }
        // Wrong digest — must refuse.
        let err = verify_checksum(
            &path,
            "0000000000000000000000000000000000000000000000000000000000000000",
        )
        .unwrap_err();
        assert!(
            err.contains("checksum mismatch"),
            "{err}",
            err = err.message()
        );
        assert!(err.contains("refusing"), "{err}", err = err.message());
        assert!(
            err.contains("will not fall back"),
            "{err}",
            err = err.message()
        );
    }

    #[test]
    fn install_bytes_refuses_bad_checksum() {
        let dir = tempfile::TempDir::new().unwrap();
        let dest = dir.path().join("bin");
        let err = install_bytes_with_checksum(
            b"payload",
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            &dest,
        )
        .unwrap_err();
        assert!(
            err.contains("checksum mismatch"),
            "{err}",
            err = err.message()
        );
        // File may exist on disk but must not be treated as installed success.
        assert!(err.contains("refusing"));
    }

    #[test]
    fn an_empty_pin_table_makes_the_release_rung_unavailable_not_latest() {
        let ReleaseAvailability::Unavailable { reason } =
            release_urls_in(&[], ExternalTool::Devmap)
        else {
            panic!("no pin must mean unavailable");
        };
        assert!(!platform_target().is_empty());
        assert!(
            reason.contains("pinned") || reason.contains("platform"),
            "{reason}"
        );
    }

    #[test]
    fn a_pinned_release_downloads_a_tag_and_carries_its_own_digest() {
        let digest = "AB".repeat(32);
        let table = [PinnedRelease {
            tool: "devmap",
            version: "v0.2.3",
            target: platform_target(),
            asset_name: "devmap-x.tar.gz",
            format: AssetFormat::TarGz,
            sha256: Box::leak(digest.into_boxed_str()),
        }];
        if platform_supported(ExternalTool::Devmap).is_err() {
            return;
        }
        let ReleaseAvailability::Available {
            asset_url,
            version,
            sha256,
            ..
        } = release_urls_in(&table, ExternalTool::Devmap)
        else {
            panic!("a pinned target is available");
        };
        assert!(
            asset_url.contains("/releases/download/v0.2.3/"),
            "{asset_url}"
        );
        assert!(!asset_url.contains("latest"), "{asset_url}");
        assert_eq!(version, "v0.2.3");
        assert_eq!(sha256, "ab".repeat(32));
        // Another tool on the same target has no pin.
        assert!(matches!(
            release_urls_in(&table, ExternalTool::Manvi),
            ReleaseAvailability::Unavailable { .. }
        ));
    }

    #[test]
    fn every_shipped_pin_is_well_formed() {
        for pin in PINNED_RELEASES {
            assert!(pin.sha256.len() == 64 && pin.sha256.chars().all(|c| c.is_ascii_hexdigit()));
            assert!(version_triple(pin.version).is_some(), "{}", pin.version);
            assert!(pin.version.starts_with('v'));
        }
    }

    #[test]
    fn a_downgrade_is_refused_and_an_upgrade_or_unknown_is_not() {
        assert!(refuse_downgrade(Some("devmap 0.2.4 (store schema 26)"), "v0.2.3").is_err());
        assert!(refuse_downgrade(Some("0.2.3"), "v0.2.3").is_ok());
        assert!(refuse_downgrade(Some("devmap 0.2.2"), "v0.2.3").is_ok());
        assert!(refuse_downgrade(None, "v0.2.3").is_ok());
        assert!(refuse_downgrade(Some("unknown"), "v0.2.3").is_ok());
        assert!(
            refuse_downgrade(Some("1.0.0"), "latest").is_err(),
            "an unreadable pin blocks"
        );
        assert_eq!(version_triple("v10.20.30-rc1"), Some((10, 20, 30)));
        assert_eq!(version_triple("build 06d704b92682"), None);
    }

    #[test]
    fn curl_is_confined_to_https_for_the_request_and_every_redirect() {
        for args in [
            curl_head_args("https://example.com/a"),
            curl_download_args("https://example.com/a", Path::new("/tmp/a")),
        ] {
            // `-q` must be first so curl skips `~/.curlrc`.
            assert_eq!(args.first().map(String::as_str), Some("-q"), "{args:?}");
            let at = args.iter().position(|a| a == "--proto").expect("--proto");
            assert_eq!(args[at + 1], "=https");
            let at = args
                .iter()
                .position(|a| a == "--proto-redir")
                .expect("--proto-redir");
            assert_eq!(args[at + 1], "=https");
            let at = args
                .iter()
                .position(|a| a == "--max-redirs")
                .expect("--max-redirs");
            assert_eq!(args[at + 1], MAX_CURL_REDIRS);
            assert!(
                args.iter().any(|a| a == "--connect-timeout"),
                "expected --connect-timeout in {args:?}"
            );
        }
    }

    #[test]
    fn head_probe_respects_custom_timeout_and_refuses_zero_budget() {
        let short = curl_head_args_with_timeout("https://example.com/a", Duration::from_secs(4));
        let max_at = short
            .iter()
            .position(|a| a == "--max-time")
            .expect("--max-time");
        assert_eq!(short[max_at + 1], "4");
        let conn_at = short
            .iter()
            .position(|a| a == "--connect-timeout")
            .expect("--connect-timeout");
        assert_eq!(short[conn_at + 1], "4");

        let before = network_probes();
        let err = http_head_ok_with_timeout("https://example.com/a", Duration::ZERO)
            .expect_err("zero budget must fail without probing");
        assert!(err.message().contains("deadline"), "{}", err.message());
        assert_eq!(network_probes(), before);
    }

    /// The download used to hand `run_bounded_capped` the 256 MiB asset cap as
    /// its output-capture cap, which the runner refuses (limit 64 MiB), so every
    /// real download failed before curl started. The file is bounded by curl.
    #[test]
    fn the_download_capture_cap_is_accepted_and_the_file_is_bounded_by_curl() {
        let mut cmd = Command::new("true");
        cmd.arg("--version");
        process::run_bounded_capped(
            cmd,
            "curl download",
            DOWNLOAD_DEADLINE,
            None,
            DOWNLOAD_OUTPUT_CAP,
        )
        .expect("the runner must accept the download's capture cap");
        let args = curl_download_args("https://example.com/a", Path::new("/tmp/a"));
        let at = args
            .iter()
            .position(|a| a == "--max-filesize")
            .expect("--max-filesize");
        assert_eq!(args[at + 1], DOWNLOAD_CAP.to_string());
    }

    /// What curl printed for a HEAD, as `head_verdict` reads it: the headers,
    /// then the status line `curl_head_args` asks for.
    fn head_output(final_code: &str) -> Vec<u8> {
        format!(
            "HTTP/2 302 \r\nlocation: https://release-assets.example/a\r\n\r\nHTTP/2 {final_code} \r\n\r\n{HEAD_STATUS_PREFIX}{final_code}\n"
        )
        .into_bytes()
    }

    #[test]
    fn a_head_is_published_only_on_a_2xx_and_absent_only_on_a_404() {
        assert_eq!(head_verdict(true, &head_output("200")), Ok(true));
        assert_eq!(head_verdict(true, &head_output("404")), Ok(false));
        assert_eq!(head_verdict(true, &head_output("410")), Ok(false));
    }

    #[test]
    fn a_head_that_could_not_be_answered_is_an_error_not_an_absent_asset() {
        // These used to read as Ok(false), "not published", and the update
        // check then said "up to date" about a check that never happened.
        for (success, out) in [
            (true, head_output("503")),
            (true, head_output("403")),
            // Name resolution or connection failure: curl reports 000.
            (false, head_output("000")),
            // A deadline cut the transfer after a 200 arrived.
            (false, head_output("200")),
            // No status line at all.
            (false, Vec::new()),
            (true, b"garbage".to_vec()),
        ] {
            let verdict = head_verdict(success, &out);
            assert!(
                verdict.is_err(),
                "{verdict:?} for {:?}",
                String::from_utf8_lossy(&out)
            );
        }
    }

    #[test]
    fn the_head_request_reports_its_status_instead_of_failing_on_it() {
        let args = curl_head_args("https://example.com/a");
        // `-f` turns a 404 into an exit code that a 5xx and a dropped
        // connection share, which is how "absent" and "could not ask" merged.
        assert!(
            !args
                .iter()
                .any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('f')),
            "{args:?}"
        );
        let at = args.iter().position(|a| a == "-w").expect("-w");
        assert!(args[at + 1].contains(HEAD_STATUS_PREFIX));
        assert!(args[at + 1].contains("%{http_code}"));
    }

    #[test]
    fn in_process_sha256_hashes_bytes_and_files_without_external_tools() {
        // Known NIST / FIPS 180-4 SHA-256 vectors.
        assert_eq!(
            bytes_sha256_hex(b"").unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            bytes_sha256_hex(b"hello").unwrap(),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );

        let dir = tempfile::TempDir::new().unwrap();
        let small = dir.path().join("hello.bin");
        fs::write(&small, b"hello").unwrap();
        assert_eq!(
            file_sha256_hex(&small).unwrap(),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        verify_checksum(
            &small,
            "2CF24DBA5FB0A30E26E83B2AC5B9E29E1B161E5C1FA7425E73043362938B9824",
        )
        .unwrap();

        // Multi-chunk file (> 64 KiB) matches in-memory bytes_sha256_hex.
        let large_bytes = vec![0x5au8; 200 * 1024 + 13];
        let large = dir.path().join("large.bin");
        fs::write(&large, &large_bytes).unwrap();
        assert_eq!(
            file_sha256_hex(&large).unwrap(),
            bytes_sha256_hex(&large_bytes).unwrap()
        );
    }

    #[test]
    fn manvi_windows_target_is_supported_when_pinned() {
        assert!(
            platform_supported_for_target(ExternalTool::Manvi, "x86_64-pc-windows-msvc").is_ok()
        );
        assert!(platform_supported_for_target(ExternalTool::Manvi, "unsupported").is_err());

        let digest = "cd".repeat(32);
        let table = [PinnedRelease {
            tool: "manvi",
            version: "v0.1.0",
            target: "x86_64-pc-windows-msvc",
            asset_name: "manvi-v0.1.0-windows-amd64.exe",
            format: AssetFormat::Raw,
            sha256: Box::leak(digest.into_boxed_str()),
        }];
        let ReleaseAvailability::Available {
            asset_url,
            version,
            sha256,
            asset_name,
        } = release_urls_in_for_target(&table, ExternalTool::Manvi, "x86_64-pc-windows-msvc")
        else {
            panic!("a pinned Windows Manvi target must be accepted");
        };
        assert!(asset_url.ends_with("/releases/download/v0.1.0/manvi-v0.1.0-windows-amd64.exe"));
        assert_eq!(version, "v0.1.0");
        assert_eq!(sha256, "cd".repeat(32));
        assert_eq!(asset_name, "manvi-v0.1.0-windows-amd64.exe");
    }

    #[test]
    fn platform_target_is_concrete() {
        assert_ne!(platform_target(), "");
    }

    /// A one-file archive holding `name` (a shell script), made by the system
    /// `tar` with `create_flag` (`-czf` or `-cJf`). Returns the archive path.
    /// Panics with the tool's stderr when this machine cannot produce the
    /// format, so an unsupported format is a loud failure and never a skip.
    #[cfg(unix)]
    fn fixture_archive(dir: &Path, create_flag: &str, archive: &str, name: &str) -> PathBuf {
        let src = dir.join("src").join("nested");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join(name), "#!/bin/sh\necho fixture\n").unwrap();
        let out = dir.join(archive);
        let mut cmd = Command::new("tar");
        cmd.arg(create_flag)
            .arg(&out)
            .arg("-C")
            .arg(dir.join("src"))
            .arg("nested");
        let result = process::run_bounded_capped(
            cmd,
            "tar create",
            Duration::from_secs(30),
            None,
            64 * 1024,
        )
        .expect("run tar");
        assert!(
            result.success,
            "this machine cannot build {archive}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        out
    }

    #[cfg(unix)]
    fn assert_installed_executable(dest: &Path) {
        use std::os::unix::fs::PermissionsExt;
        assert!(dest.is_file(), "{dest:?} was not installed");
        let mode = fs::metadata(dest).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "{dest:?} mode {mode:o}");
        let text = fs::read_to_string(dest).unwrap();
        assert!(text.contains("echo fixture"), "{text}");
    }

    #[cfg(unix)]
    #[test]
    fn a_gzip_tarball_is_unpacked_and_the_binary_found_inside() {
        let dir = tempfile::TempDir::new().unwrap();
        let archive = fixture_archive(dir.path(), "-czf", "asset.tar.gz", "devmap");
        let dest = dir.path().join("out").join("devmap");
        unpack_asset(&archive, AssetFormat::TarGz, ExternalTool::Devmap, &dest).unwrap();
        assert_installed_executable(&dest);
    }

    #[cfg(unix)]
    #[test]
    fn an_xz_tarball_is_unpacked_and_the_binary_found_inside() {
        // `-cJf` needs liblzma/xz; the fixture panics (never skips) without it.
        let dir = tempfile::TempDir::new().unwrap();
        let archive = fixture_archive(dir.path(), "-cJf", "asset.tar.xz", "devmap");
        let dest = dir.path().join("out").join("devmap");
        unpack_asset(&archive, AssetFormat::TarXz, ExternalTool::Devmap, &dest).unwrap();
        assert_installed_executable(&dest);
    }

    #[cfg(unix)]
    #[test]
    fn a_raw_binary_is_copied_not_extracted() {
        let dir = tempfile::TempDir::new().unwrap();
        let asset = dir.path().join("manvi-v0.0.5-darwin-arm64");
        fs::write(&asset, "#!/bin/sh\necho fixture\n").unwrap();
        let dest = dir.path().join("out").join("manvi");
        unpack_asset(&asset, AssetFormat::Raw, ExternalTool::Manvi, &dest).unwrap();
        assert_installed_executable(&dest);
    }

    #[cfg(unix)]
    #[test]
    fn an_asset_that_is_not_the_declared_format_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        // Only bytes that are no archive at all are asserted. A gzip tarball
        // declared as xz (or the reverse) is deliberately not: bsdtar, which
        // macOS ships, sniffs the compression on read and ignores `-z`/`-J`,
        // while GNU tar enforces them, so that outcome is platform-dependent.
        // The pinned SHA-256 is what vouches for the asset's identity.
        let junk = dir.path().join("junk");
        fs::write(&junk, "not an archive").unwrap();
        for (asset, format) in [(&junk, AssetFormat::TarGz), (&junk, AssetFormat::TarXz)] {
            let dest = dir.path().join("out").join("devmap");
            let err = unpack_asset(asset, format, ExternalTool::Devmap, &dest).unwrap_err();
            assert!(err.contains("tar extract failed"), "{}", err.message());
            assert!(!dest.exists(), "a refused asset left {dest:?} behind");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_tarball_without_the_binary_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let archive = fixture_archive(dir.path(), "-cJf", "asset.tar.xz", "something-else");
        let dest = dir.path().join("out").join("devmap");
        let err =
            unpack_asset(&archive, AssetFormat::TarXz, ExternalTool::Devmap, &dest).unwrap_err();
        assert!(err.contains("did not contain devmap"), "{}", err.message());
        assert!(!dest.exists());
    }

    /// Manvi v0.0.5 links dc-store schema 9 (DevCouncil `97741aec`); this
    /// build's task store is newer and migrates one way. Until a Manvi release
    /// that links the current dc-store is pinned, the table must not install a
    /// stale reader of the shared profile.
    #[test]
    fn no_manvi_pin_ships_while_the_published_release_links_an_older_dc_store() {
        const PUBLISHED_MANVI_DC_STORE_SCHEMA: u32 = 9;
        const {
            assert!(
                PUBLISHED_MANVI_DC_STORE_SCHEMA < dc_store::SCHEMA_VERSION,
                "the published Manvi now links the current dc-store: pin it and delete this test"
            );
        }
        assert!(
            PINNED_RELEASES.iter().all(|pin| pin.tool != "manvi"),
            "a manvi pin ships a stale reader of the shared task store"
        );
    }

    #[test]
    fn shipped_pins_name_a_unique_tool_and_target_and_their_own_version_in_the_asset() {
        let mut seen = std::collections::HashSet::new();
        for pin in PINNED_RELEASES {
            assert!(seen.insert((pin.tool, pin.target)), "duplicate {pin:?}");
            assert!(pin.asset_name.contains(pin.version), "{pin:?}");
            assert!(pin.tool == "manvi" || pin.tool == "devmap", "{pin:?}");
        }
    }

    /// Devmap v0.2.3 writes store schema 22; this reader needs 29. Until a
    /// release that writes the current schema is pinned, the table must not
    /// hand out an install that GitPulse then refuses.
    #[test]
    fn no_devmap_pin_ships_while_the_published_release_is_below_the_reader_minimum() {
        const PUBLISHED_DEVMAP_SCHEMA: i32 = 22;
        const {
            assert!(
                PUBLISHED_DEVMAP_SCHEMA < devmap_store::schema::MIN_READER_SCHEMA_VERSION,
                "the published devmap now meets the reader minimum: pin it and delete this test"
            );
        }
        assert!(
            PINNED_RELEASES.iter().all(|pin| pin.tool != "devmap"),
            "a devmap pin ships a binary this build rejects"
        );
    }

    fn build_test_zip(entries: &[(&str, &[u8], u16, u32)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central_dir = Vec::new();
        for &(name, data, version_made_by, external_attr) in entries {
            let name_bytes = name.as_bytes();
            let crc = zip_crc32(data);
            let size = data.len() as u32;
            let local_offset = out.len() as u32;

            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0x0800u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // store
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(data);

            central_dir.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central_dir.extend_from_slice(&version_made_by.to_le_bytes());
            central_dir.extend_from_slice(&20u16.to_le_bytes());
            central_dir.extend_from_slice(&0x0800u16.to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&crc.to_le_bytes());
            central_dir.extend_from_slice(&size.to_le_bytes());
            central_dir.extend_from_slice(&size.to_le_bytes());
            central_dir.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&external_attr.to_le_bytes());
            central_dir.extend_from_slice(&local_offset.to_le_bytes());
            central_dir.extend_from_slice(name_bytes);
        }
        let cd_offset = out.len() as u32;
        let cd_size = central_dir.len() as u32;
        let count = entries.len() as u16;
        out.extend_from_slice(&central_dir);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn sign_manifest_for_test(
        manifest: &mut SignedReleaseManifest,
        signing_key: &ed25519_dalek::SigningKey,
    ) {
        use ed25519_dalek::Signer;
        let payload = canonical_sidecar_manifest_payload(manifest);
        let sig = signing_key.sign(&payload);
        manifest.signature = BASE64_STANDARD.encode(sig.to_bytes());
    }

    #[test]
    fn golden_fixture_matches_canonical_payload_and_ed25519_verification() {
        let golden_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("protocols")
            .join("sidecar-manifest")
            .join("golden.v1.json");
        let raw = fs::read_to_string(&golden_path)
            .unwrap_or_else(|e| panic!("read {}: {e}", golden_path.display()));
        let golden: serde_json::Value = serde_json::from_str(&raw).expect("parse golden.v1.json");
        let pub_b64 = golden["test_keypair"]["public_key_base64"]
            .as_str()
            .expect("public_key_base64");

        for (key, tool) in [
            ("devmap", ExternalTool::Devmap),
            ("manvi", ExternalTool::Manvi),
        ] {
            let entry = &golden[key];
            let manifest: SignedReleaseManifest =
                serde_json::from_value(entry["manifest"].clone()).expect("deserialize manifest");
            let payload = canonical_sidecar_manifest_payload(&manifest);
            assert_eq!(
                String::from_utf8(payload.clone()).unwrap(),
                entry["canonical_payload"].as_str().unwrap(),
                "canonical payload mismatch for {key}"
            );
            assert_eq!(
                bytes_sha256_hex(&payload).unwrap(),
                entry["canonical_payload_sha256"].as_str().unwrap(),
                "canonical payload sha256 mismatch for {key}"
            );
            verify_signed_manifest_with_keys(&manifest, tool, &[pub_b64])
                .unwrap_or_else(|e| panic!("golden {key} manifest must verify: {e}"));
        }
    }

    #[test]
    fn signed_manifest_verification_rejects_tampering_unknown_keys_bad_urls_and_bad_schemas() {
        use ed25519_dalek::SigningKey;

        let key_a = SigningKey::from_bytes(&[0x11u8; 32]);
        let key_b = SigningKey::from_bytes(&[0x22u8; 32]);
        let pub_a = BASE64_STANDARD.encode(key_a.verifying_key().to_bytes());
        let pub_b = BASE64_STANDARD.encode(key_b.verifying_key().to_bytes());
        let digest = "ab".repeat(32);

        let base = || {
            let mut m = SignedReleaseManifest {
                schema_version: 1,
                tool: "devmap".to_string(),
                version: "v0.3.0-rc.1".to_string(),
                devmap_store_schema: Some(devmap_store::schema::CURRENT_SCHEMA_VERSION as u32),
                dc_store_schema: Some(dc_store::SCHEMA_VERSION),
                workbench_schema: Some(dc_store::workbench::WORKBENCH_SCHEMA as u32),
                signature: String::new(),
                assets: vec![SignedManifestAsset {
                    target: "x86_64-unknown-linux-gnu".to_string(),
                    asset_name: "devmap-cli-x86_64-unknown-linux-gnu.tar.xz".to_string(),
                    asset_url: format!(
                        "{PUBLIC_DEVMAP_REPO}/releases/download/v0.3.0-rc.1/devmap-cli-x86_64-unknown-linux-gnu.tar.xz"
                    ),
                    sha256: digest.clone(),
                    format: "tar.xz".to_string(),
                }],
            };
            sign_manifest_for_test(&mut m, &key_a);
            m
        };

        // Valid with key_a and with rotated key list [pub_b, pub_a].
        let valid = base();
        assert!(verify_signed_manifest_with_keys(&valid, ExternalTool::Devmap, &[&pub_a]).is_ok());
        assert!(
            verify_signed_manifest_with_keys(&valid, ExternalTool::Devmap, &[&pub_b, &pub_a])
                .is_ok()
        );

        // Empty trusted key set fails closed.
        assert!(verify_signed_manifest_with_keys(&valid, ExternalTool::Devmap, &[]).is_err());

        // Unknown key fails.
        assert!(verify_signed_manifest_with_keys(&valid, ExternalTool::Devmap, &[&pub_b]).is_err());

        // Tampered payload fails.
        let mut tampered = base();
        tampered.assets[0].sha256 = "00".repeat(32);
        assert!(
            verify_signed_manifest_with_keys(&tampered, ExternalTool::Devmap, &[&pub_a]).is_err()
        );

        // Non-allowlisted URL fails even if properly signed.
        let mut bad_url = base();
        bad_url.assets[0].asset_url =
            "https://evil.example/releases/download/v0.3.0-rc.1/devmap-cli-x86_64-unknown-linux-gnu.tar.xz"
                .to_string();
        sign_manifest_for_test(&mut bad_url, &key_a);
        let err = verify_signed_manifest_with_keys(&bad_url, ExternalTool::Devmap, &[&pub_a])
            .unwrap_err();
        assert!(err.contains("allowlisted"), "{err}");

        // HTTP URL fails even if properly signed.
        let mut http_url = base();
        http_url.assets[0].asset_url = http_url.assets[0]
            .asset_url
            .replacen("https://", "http://", 1);
        sign_manifest_for_test(&mut http_url, &key_a);
        assert!(
            verify_signed_manifest_with_keys(&http_url, ExternalTool::Devmap, &[&pub_a]).is_err()
        );

        // Incompatible devmap_store_schema fails.
        let mut old_schema = base();
        old_schema.devmap_store_schema =
            Some((devmap_store::schema::MIN_READER_SCHEMA_VERSION - 1) as u32);
        sign_manifest_for_test(&mut old_schema, &key_a);
        let err = verify_signed_manifest_with_keys(&old_schema, ExternalTool::Devmap, &[&pub_a])
            .unwrap_err();
        assert!(err.contains("incompatible devmap_store_schema"), "{err}");

        // Incompatible workbench_schema fails.
        let mut bad_wb = base();
        bad_wb.workbench_schema = Some((dc_store::workbench::WORKBENCH_SCHEMA + 1) as u32);
        sign_manifest_for_test(&mut bad_wb, &key_a);
        let err =
            verify_signed_manifest_with_keys(&bad_wb, ExternalTool::Devmap, &[&pub_a]).unwrap_err();
        assert!(err.contains("incompatible workbench_schema"), "{err}");

        // Wrong tool fails.
        assert!(verify_signed_manifest_with_keys(&valid, ExternalTool::Manvi, &[&pub_a]).is_err());

        // Unsupported manifest schema_version fails.
        let mut bad_manifest_ver = base();
        bad_manifest_ver.schema_version = 2;
        sign_manifest_for_test(&mut bad_manifest_ver, &key_a);
        assert!(verify_signed_manifest_with_keys(
            &bad_manifest_ver,
            ExternalTool::Devmap,
            &[&pub_a]
        )
        .is_err());
    }

    #[test]
    fn linux_gnu_hosts_resolve_manvi_musl_and_devmap_gnu_targets() {
        let golden_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("protocols")
            .join("sidecar-manifest")
            .join("golden.v1.json");
        let golden: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(golden_path).unwrap()).unwrap();
        let devmap_manifest: SignedReleaseManifest =
            serde_json::from_value(golden["devmap"]["manifest"].clone()).unwrap();
        let manvi_manifest: SignedReleaseManifest =
            serde_json::from_value(golden["manvi"]["manifest"].clone()).unwrap();

        for (host, expected_devmap, expected_manvi) in [
            (
                "x86_64-unknown-linux-gnu",
                "x86_64-unknown-linux-gnu",
                "x86_64-unknown-linux-musl",
            ),
            (
                "aarch64-unknown-linux-gnu",
                "aarch64-unknown-linux-gnu",
                "aarch64-unknown-linux-musl",
            ),
        ] {
            let dm = select_manifest_asset(&devmap_manifest, host)
                .expect("devmap gnu asset must resolve on Linux gnu host");
            assert_eq!(dm.target, expected_devmap);

            let mv = select_manifest_asset(&manvi_manifest, host)
                .expect("manvi musl asset must resolve on Linux gnu host");
            assert_eq!(mv.target, expected_manvi);

            let resolved_mv =
                resolve_release_from_sources(&[], Some(&manvi_manifest), ExternalTool::Manvi, host)
                    .expect("resolve_release_from_sources must resolve musl manvi");
            assert_eq!(resolved_mv.format, AssetFormat::Raw);
            assert_eq!(resolved_mv.asset_name, mv.asset_name);
        }

        // Also verify pinned_for accepts musl pins on Linux gnu hosts.
        let digest = "ef".repeat(32);
        let table = [PinnedRelease {
            tool: "manvi",
            version: "v0.1.3",
            target: "x86_64-unknown-linux-musl",
            asset_name: "manvi-v0.1.3-linux-amd64",
            format: AssetFormat::Raw,
            sha256: Box::leak(digest.into_boxed_str()),
        }];
        let pin = pinned_for(&table, ExternalTool::Manvi, "x86_64-unknown-linux-gnu")
            .expect("musl pin must match linux-gnu host");
        assert_eq!(pin.target, "x86_64-unknown-linux-musl");
    }

    #[test]
    fn resolve_release_prefers_newer_signed_manifest_and_refuses_downgrade_below_pin() {
        let golden_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("protocols")
            .join("sidecar-manifest")
            .join("golden.v1.json");
        let golden: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(golden_path).unwrap()).unwrap();
        let devmap_manifest: SignedReleaseManifest =
            serde_json::from_value(golden["devmap"]["manifest"].clone()).unwrap(); // v0.3.0

        let older_pin = [PinnedRelease {
            tool: "devmap",
            version: "v0.2.9",
            target: "x86_64-pc-windows-msvc",
            asset_name: "devmap-cli-x86_64-pc-windows-msvc.zip",
            format: AssetFormat::Zip,
            sha256: "1111111111111111111111111111111111111111111111111111111111111111",
        }];
        let resolved = resolve_release_from_sources(
            &older_pin,
            Some(&devmap_manifest),
            ExternalTool::Devmap,
            "x86_64-pc-windows-msvc",
        )
        .unwrap();
        assert_eq!(resolved.version, "v0.3.0");
        assert_eq!(resolved.format, AssetFormat::Zip);

        let newer_pin = [PinnedRelease {
            tool: "devmap",
            version: "v0.4.0",
            target: "x86_64-pc-windows-msvc",
            asset_name: "devmap-cli-x86_64-pc-windows-msvc.zip",
            format: AssetFormat::Zip,
            sha256: "2222222222222222222222222222222222222222222222222222222222222222",
        }];
        let kept_pin = resolve_release_from_sources(
            &newer_pin,
            Some(&devmap_manifest),
            ExternalTool::Devmap,
            "x86_64-pc-windows-msvc",
        )
        .unwrap();
        assert_eq!(kept_pin.version, "v0.4.0");
    }

    #[test]
    fn zip_asset_unpacks_windows_devmap_and_rejects_symlinks_and_traversal() {
        let dir = tempfile::TempDir::new().unwrap();

        // Valid nested Windows devmap.exe zip.
        let valid_zip = dir.path().join("devmap-cli-x86_64-pc-windows-msvc.zip");
        fs::write(
            &valid_zip,
            build_test_zip(&[
                (
                    "devmap-cli-x86_64-pc-windows-msvc/README.md",
                    b"readme",
                    20,
                    0,
                ),
                (
                    "devmap-cli-x86_64-pc-windows-msvc/devmap.exe",
                    b"MZ-fake-windows-devmap",
                    20,
                    0,
                ),
            ]),
        )
        .unwrap();
        let dest = dir.path().join("out").join("devmap.exe");
        unpack_asset_named(&valid_zip, AssetFormat::Zip, "devmap.exe", &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"MZ-fake-windows-devmap");

        // Reject Unix symlink entry (creator OS = 3, mode = 0o120777).
        let symlink_zip = dir.path().join("symlink.zip");
        fs::write(
            &symlink_zip,
            build_test_zip(&[(
                "devmap.exe",
                b"/etc/passwd",
                (3u16 << 8) | 20,
                0o120777u32 << 16,
            )]),
        )
        .unwrap();
        let symlink_dest = dir.path().join("out-sym").join("devmap.exe");
        let err = unpack_asset_named(&symlink_zip, AssetFormat::Zip, "devmap.exe", &symlink_dest)
            .unwrap_err();
        assert!(err.contains("symlink"), "{}", err.message());
        assert!(!symlink_dest.exists());

        // Reject parent-directory traversal entries.
        for evil_name in [
            "../devmap.exe",
            "nested/../../devmap.exe",
            "nested\\..\\..\\devmap.exe",
            "/abs/devmap.exe",
            "C:\\Windows\\devmap.exe",
        ] {
            let evil_zip = dir.path().join("evil.zip");
            fs::write(&evil_zip, build_test_zip(&[(evil_name, b"evil", 20, 0)])).unwrap();
            let evil_dest = dir.path().join("out-evil").join("devmap.exe");
            let err = unpack_asset_named(&evil_zip, AssetFormat::Zip, "devmap.exe", &evil_dest)
                .unwrap_err();
            assert!(
                err.contains("traversal")
                    || err.contains("absolute path")
                    || err.contains("Windows drive"),
                "unexpected error for {evil_name}: {}",
                err.message()
            );
            assert!(!evil_dest.exists());
        }
    }

    #[test]
    fn refuse_downgrade_compares_semver_prereleases() {
        // Stable > prerelease of same triple.
        assert!(refuse_downgrade(Some("v0.2.5"), "v0.2.5-rc.1").is_err());
        assert!(refuse_downgrade(Some("v0.2.5-rc.1"), "v0.2.5").is_ok());

        // Numeric prerelease identifiers compare numerically (rc.10 > rc.2).
        assert!(
            refuse_downgrade(Some("devmap 0.2.5-rc.10 (store schema 45)"), "v0.2.5-rc.2").is_err()
        );
        assert!(
            refuse_downgrade(Some("devmap 0.2.5-rc.2 (store schema 45)"), "v0.2.5-rc.10").is_ok()
        );
        assert!(refuse_downgrade(Some("v0.2.5-rc.2"), "v0.2.5-rc.2").is_ok());

        // Alphanumeric vs numeric and field count precedence (SemVer 2.0.0 §11).
        assert!(refuse_downgrade(Some("v0.2.5-beta.1"), "v0.2.5-alpha.9").is_err());
        assert!(refuse_downgrade(Some("v0.2.5-alpha"), "v0.2.5-1").is_err());
        assert!(refuse_downgrade(Some("v0.2.5-alpha.1"), "v0.2.5-alpha").is_err());
        assert!(refuse_downgrade(Some("v0.2.5-alpha"), "v0.2.5-alpha.1").is_ok());

        // Tag validator checks.
        assert!(is_valid_release_tag("v0.2.5"));
        assert!(is_valid_release_tag("v0.2.5-rc.1"));
        assert!(!is_valid_release_tag("0.2.5"));
        assert!(!is_valid_release_tag("v0.2.5-"));
        assert!(!is_valid_release_tag("v0.2.5-rc..1"));
    }
}
