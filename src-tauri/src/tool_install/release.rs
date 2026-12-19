//! Prebuilt release install rung: download, verify checksum, install.
//!
//! A checksum mismatch is a **refusal** — never a fallback to running the
//! binary anyway. What may be installed is decided in this repository, not by
//! the server: the compile-time embedded [`DIST_MANIFEST_JSON`] lockfile
//! (`waylode-dist-manifest.json`) names the exact version, schema bounds,
//! asset URL, archive format, and SHA-256 of each prebuilt. A `releases/latest`
//! redirect, unpinned remote manifest, or `.sha256` file served beside the
//! archive proves nothing (whoever can replace the archive can replace its
//! checksum), so none of those are consulted. A platform with no pin is
//! unavailable with an actionable reason pointing to local-checkout builds or
//! environment overrides (`WAYLODE_DEVMAP_BIN` / `WAYLODE_MANVI_BIN`).

use super::{ExternalTool, PUBLIC_DEVMAP_REPO, PUBLIC_MANVI_REPO};
use crate::engine::process;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseAvailability {
    Available {
        asset_url: String,
        /// Release tag the pin names, e.g. `v0.2.3`.
        version: String,
        /// Expected SHA-256 of the archive, from `waylode-dist-manifest.json`.
        sha256: String,
        asset_name: String,
    },
    Unavailable {
        reason: String,
    },
}

/// All five first-class prebuilt target triples supported by Waylode's
/// sidecar release distribution (macOS arm64/x64, static Linux musl x64/arm64,
/// and Windows x64 MSVC).
pub const SUPPORTED_TARGET_TRIPLES: [&str; 5] = [
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "x86_64-pc-windows-msvc",
];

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

/// Ordered target triple candidates for a given host target triple.
///
/// Linux hosts prefer their native ABI (`gnu` or `musl`) and fall back to the
/// other so static `manvi` `linux-musl` binaries resolve cleanly on glibc Linux
/// hosts while `devmap` resolves its `linux-gnu` archives.
pub fn target_triple_candidates_for(target: &str) -> Vec<&str> {
    match target {
        "x86_64-unknown-linux-gnu" => {
            vec!["x86_64-unknown-linux-gnu", "x86_64-unknown-linux-musl"]
        }
        "x86_64-unknown-linux-musl" => {
            vec!["x86_64-unknown-linux-musl", "x86_64-unknown-linux-gnu"]
        }
        "aarch64-unknown-linux-gnu" => {
            vec!["aarch64-unknown-linux-gnu", "aarch64-unknown-linux-musl"]
        }
        "aarch64-unknown-linux-musl" => {
            vec!["aarch64-unknown-linux-musl", "aarch64-unknown-linux-gnu"]
        }
        "unsupported" | "" => Vec::new(),
        other => vec![other],
    }
}

/// Ordered target triple candidates for the current build target.
pub fn target_triple_candidates() -> Vec<&'static str> {
    target_triple_candidates_for(platform_target())
}

fn repo_for(tool: ExternalTool) -> &'static str {
    match tool {
        ExternalTool::Devmap => PUBLIC_DEVMAP_REPO,
        ExternalTool::Manvi => PUBLIC_MANVI_REPO,
    }
}

fn env_override_hint(tool: ExternalTool) -> &'static str {
    match tool {
        ExternalTool::Devmap => "WAYLODE_DEVMAP_BIN",
        ExternalTool::Manvi => "WAYLODE_MANVI_BIN",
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
    if target == "unsupported" || target.is_empty() {
        return Err(format!(
            "no prebuilt {} release for this platform; build from a local checkout or set {}",
            tool.as_str(),
            env_override_hint(tool)
        ));
    }
    if tool == ExternalTool::Manvi && target.contains("windows") {
        return Err(format!(
            "no prebuilt manvi release for Windows (syscall::O_NOFOLLOW is Unix-only); build from a local checkout or set {}",
            env_override_hint(tool)
        ));
    }
    Ok(())
}

/// How a pinned release asset is packaged. Declared by the lockfile, never
/// guessed from the file name or the bytes: the digest vouches for the asset,
/// and the lockfile vouches for what it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssetFormat {
    /// `.tar.gz`, unpacked with `tar -xzf`; the binary is found inside.
    #[serde(rename = "tar.gz")]
    TarGz,
    /// `.tar.xz`, unpacked with `tar -xJf`; the binary is found inside.
    #[serde(rename = "tar.xz")]
    TarXz,
    /// `.zip`, unpacked into an isolated temporary directory; the binary is found inside.
    #[serde(rename = "zip")]
    Zip,
    /// The executable itself (Manvi publishes these): copied, not extracted.
    #[serde(rename = "raw")]
    Raw,
}

impl AssetFormat {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tar.gz" | "tar_gz" | "tgz" => Ok(Self::TarGz),
            "tar.xz" | "tar_xz" | "txz" => Ok(Self::TarXz),
            "zip" => Ok(Self::Zip),
            "raw" => Ok(Self::Raw),
            other => Err(format!("unsupported asset format '{other}'")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::TarGz => "tar.gz",
            Self::TarXz => "tar.xz",
            Self::Zip => "zip",
            Self::Raw => "raw",
        }
    }
}

/// Expected store schema versions recorded in `waylode-dist-manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedSchemas {
    pub devmap_store_schema: i32,
    pub dc_store_schema: u32,
    pub workbench_schema: i64,
}

/// One target asset entry inside a sidecar release pin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarAssetPin {
    pub target: String,
    pub asset_name: String,
    pub asset_url: String,
    pub format: AssetFormat,
    /// 64 lowercase hex characters.
    pub sha256: String,
}

/// One sidecar release record in `waylode-dist-manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarReleasePin {
    /// Release tag, `vMAJOR.MINOR.PATCH`.
    pub version: String,
    #[serde(default)]
    pub devmap_store_schema: Option<i32>,
    #[serde(default)]
    pub dc_store_schema: Option<u32>,
    #[serde(default)]
    pub workbench_schema: Option<i64>,
    pub assets: Vec<SidecarAssetPin>,
}

/// Filename of the Ed25519-signed sidecar release manifest attached to
/// DevCouncil and Manvi GitHub Releases.
pub const SIDECAR_MANIFEST_FILENAME: &str = "waylode-sidecar-manifest.json";

/// Maximum accepted size of a fetched `waylode-sidecar-manifest.json` file.
const MANIFEST_FETCH_CAP: usize = 256 * 1024;

/// One compiled-in Ed25519 public verifying key trusted to sign
/// `waylode-sidecar-manifest.json` release manifests.
///
/// Private signing keys live exclusively in CI secrets
/// (`WAYLODE_RELEASE_MANIFEST_SIGNING_KEY`) and are never committed to any
/// repository. Supporting a slice enables active + rotation key transitions
/// without breaking existing installations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SidecarVerifyingKey {
    /// Human-readable key identifier for diagnostics and key rotation.
    pub id: &'static str,
    /// Raw 32-byte Ed25519 public verifying key.
    pub bytes: [u8; 32],
}

/// Compiled-in production Ed25519 verifying keys (active and optional rotation
/// keys) for `waylode-sidecar-manifest.json`.
///
/// Populate with the public key(s) corresponding to the CI secret
/// `WAYLODE_RELEASE_MANIFEST_SIGNING_KEY`. While empty, remote signed-manifest
/// resolution fails closed without making network requests.
pub const PRODUCTION_SIDECAR_VERIFYING_KEYS: &[SidecarVerifyingKey] = &[];

/// One target entry inside a [`SignedReleaseManifest`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManifestAssetEntry {
    pub target: String,
    pub asset_name: String,
    pub asset_url: String,
    pub sha256: String,
    pub format: String,
}

/// Signed prebuilt sidecar release manifest for `devmap` or `manvi`.
///
/// Carries explicit schema-parity metadata so Waylode never downloads or
/// installs a prebuilt binary whose store/workbench schema disagrees with the
/// vendored readers compiled into this build.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedReleaseManifest {
    pub schema_version: u32,
    pub tool: String,
    pub version: String,
    #[serde(default)]
    pub devmap_store_schema: Option<i32>,
    #[serde(default)]
    pub dc_store_schema: Option<u32>,
    #[serde(default)]
    pub workbench_schema: Option<u32>,
    pub signature: String,
    pub assets: Vec<ManifestAssetEntry>,
}

/// Result of resolving a prebuilt binary across pinned releases and an optional
/// signed release manifest, with explicit fallback reason when compilers/source
/// install rungs must be used instead.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseResolution {
    pub availability: ReleaseAvailability,
    pub source: String,
    pub requires_toolchain_fallback: bool,
}

/// Verified prebuilt asset metadata including its declared archive format.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedPrebuilt {
    asset_url: String,
    version: String,
    sha256: String,
    asset_name: String,
    format: AssetFormat,
}

/// Deterministic canonical payload signed by the release signing key for a
/// [`SignedReleaseManifest`].
///
/// Byte-for-byte identical to `canonicalSidecarManifestPayload` in
/// `DevCouncil/scripts/generate-sidecar-manifest.mjs` and
/// `Manvi/scripts/generate-sidecar-manifest.mjs`.
pub fn canonical_sidecar_manifest_payload(manifest: &SignedReleaseManifest) -> Vec<u8> {
    let mut entries: Vec<&ManifestAssetEntry> = manifest.assets.iter().collect();
    entries.sort_by(|a, b| {
        a.target
            .cmp(&b.target)
            .then(a.asset_name.cmp(&b.asset_name))
    });
    let mut out = format!(
        "waylode-sidecar-manifest-v{}\ntool={}\nversion={}\ndevmap_store_schema={}\ndc_store_schema={}\nworkbench_schema={}\n",
        manifest.schema_version,
        manifest.tool.trim(),
        manifest.version.trim(),
        manifest
            .devmap_store_schema
            .map(|v| v.to_string())
            .unwrap_or_default(),
        manifest
            .dc_store_schema
            .map(|v| v.to_string())
            .unwrap_or_default(),
        manifest
            .workbench_schema
            .map(|v| v.to_string())
            .unwrap_or_default(),
    );
    for entry in entries {
        out.push_str(&format!(
            "asset={}|{}|{}|{}|{}\n",
            entry.target.trim(),
            entry.asset_name.trim(),
            entry.format.trim().to_ascii_lowercase(),
            entry.asset_url.trim(),
            entry.sha256.trim().to_ascii_lowercase(),
        ));
    }
    out.into_bytes()
}

/// Verifies the Ed25519 signature over [`canonical_sidecar_manifest_payload`]
/// against a slice of trusted verifying keys (active + rotation keys).
/// Returns the matching key ID on success, or fails closed on empty/invalid keys
/// or signature mismatch.
pub fn verify_sidecar_manifest_signature_with_keys(
    manifest: &SignedReleaseManifest,
    verifying_keys: &[SidecarVerifyingKey],
) -> Result<&'static str, String> {
    use base64::Engine;
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};

    if manifest.schema_version != 1 {
        return Err(format!(
            "unsupported sidecar manifest schema_version {} (expected 1)",
            manifest.schema_version
        ));
    }
    if verifying_keys.is_empty() {
        return Err("no trusted sidecar manifest verifying keys configured".to_string());
    }
    let sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(manifest.signature.trim())
        .map_err(|e| format!("invalid base64 sidecar manifest signature: {e}"))?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "sidecar manifest Ed25519 signature must decode to 64 bytes".to_string())?;
    let sig = Signature::from_bytes(&sig_arr);
    let payload = canonical_sidecar_manifest_payload(manifest);

    let mut parsed_any = false;
    for candidate in verifying_keys {
        let Ok(key) = VerifyingKey::from_bytes(&candidate.bytes) else {
            continue;
        };
        parsed_any = true;
        if key.verify(&payload, &sig).is_ok() {
            return Ok(candidate.id);
        }
    }
    if !parsed_any {
        return Err("invalid sidecar verifying key table".to_string());
    }
    Err("sidecar release manifest Ed25519 signature mismatch".to_string())
}

/// Verifies the Ed25519 signature over [`canonical_sidecar_manifest_payload`]
/// against a single 32-byte verifying key.
pub fn verify_sidecar_manifest_signature(
    manifest: &SignedReleaseManifest,
    verifying_key_bytes: &[u8; 32],
) -> Result<(), String> {
    let key = [SidecarVerifyingKey {
        id: "inline",
        bytes: *verifying_key_bytes,
    }];
    verify_sidecar_manifest_signature_with_keys(manifest, &key).map(|_| ())
}

/// Verifies that a sidecar release's declared schema versions match the
/// vendored `devmap-store` / `dc-store` / `workbench` schemas compiled into
/// this build.
pub fn verify_schema_parity(
    tool: ExternalTool,
    manifest: &SignedReleaseManifest,
) -> Result<(), String> {
    match tool {
        ExternalTool::Devmap => {
            let Some(schema) = manifest.devmap_store_schema else {
                return Err(
                    "devmap release manifest omitted devmap_store_schema; refusing unverified binary"
                        .to_string(),
                );
            };
            if schema < devmap_store::schema::MIN_READER_SCHEMA_VERSION {
                return Err(format!(
                    "devmap release schema {schema} is below reader minimum {}",
                    devmap_store::schema::MIN_READER_SCHEMA_VERSION
                ));
            }
            if schema > devmap_store::schema::CURRENT_SCHEMA_VERSION {
                return Err(format!(
                    "devmap release schema {schema} is newer than this build's reader {}",
                    devmap_store::schema::CURRENT_SCHEMA_VERSION
                ));
            }
            Ok(())
        }
        ExternalTool::Manvi => {
            let Some(schema) = manifest.dc_store_schema else {
                return Err(
                    "manvi release manifest omitted dc_store_schema; refusing unverified binary"
                        .to_string(),
                );
            };
            if schema != dc_store::SCHEMA_VERSION {
                return Err(format!(
                    "manvi release dc_store schema {schema} does not match this build's schema {}",
                    dc_store::SCHEMA_VERSION
                ));
            }
            let Some(workbench_schema) = manifest.workbench_schema else {
                return Err(
                    "manvi release manifest omitted workbench_schema; refusing unverified binary"
                        .to_string(),
                );
            };
            if i64::from(workbench_schema) != dc_store::workbench::WORKBENCH_SCHEMA {
                return Err(format!(
                    "manvi release workbench_schema {workbench_schema} does not match this build's workbench schema {}",
                    dc_store::workbench::WORKBENCH_SCHEMA
                ));
            }
            Ok(())
        }
    }
}

fn validate_manifest_asset(
    entry: &ManifestAssetEntry,
) -> Result<(String, String, AssetFormat), String> {
    if !entry.asset_url.starts_with("https://")
        || entry
            .asset_url
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!(
            "release asset URL '{}' must be a clean https:// URL",
            entry.asset_url
        ));
    }
    let parsed_url = url::Url::parse(&entry.asset_url)
        .map_err(|e| format!("malformed release asset URL: {e}"))?;
    if !parsed_url.username().is_empty() || parsed_url.password().is_some() {
        return Err("release asset URL must not contain userinfo".to_string());
    }
    let sha256 = entry.sha256.trim().to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "release asset SHA-256 '{}' is not a 64-char hex digest",
            entry.sha256
        ));
    }
    let format = AssetFormat::parse(&entry.format)?;
    Ok((parsed_url.to_string(), sha256, format))
}

fn resolve_manifest_prebuilt_with_keys(
    manifest: &SignedReleaseManifest,
    tool: ExternalTool,
    target: &str,
    installed_version: Option<&str>,
    verifying_keys: &[SidecarVerifyingKey],
) -> Result<ResolvedPrebuilt, String> {
    if target == "unsupported" || target.trim().is_empty() {
        return Err(format!(
            "no prebuilt {} release for this platform",
            tool.as_str()
        ));
    }
    if matches!(tool, ExternalTool::Manvi) && target.contains("windows") {
        return Err(
            "manvi has no Windows prebuilt (syscall::O_NOFOLLOW); use go install or a checkout"
                .to_string(),
        );
    }
    if manifest.tool.trim() != tool.as_str() {
        return Err(format!(
            "manifest is for '{}', not '{}'",
            manifest.tool,
            tool.as_str()
        ));
    }
    verify_sidecar_manifest_signature_with_keys(manifest, verifying_keys)?;
    verify_schema_parity(tool, manifest)?;
    refuse_downgrade(installed_version, &manifest.version)?;

    let candidates = target_triple_candidates_for(target);
    let found = candidates.iter().find_map(|candidate| {
        manifest
            .assets
            .iter()
            .find(|asset| asset.target == *candidate)
    });
    let Some(entry) = found else {
        return Err(format!(
            "signed manifest for {} {} has no prebuilt asset for {target}",
            tool.as_str(),
            manifest.version
        ));
    };

    let (asset_url, sha256, format) = validate_manifest_asset(entry)?;
    Ok(ResolvedPrebuilt {
        asset_url,
        version: manifest.version.clone(),
        sha256,
        asset_name: entry.asset_name.clone(),
        format,
    })
}

/// Resolves a prebuilt asset for `tool` and `target` from a signed manifest
/// verified against `verifying_keys` (active + rotation keys), enforcing
/// platform rules, Ed25519 signature, schema parity, non-downgrade,
/// HTTPS-only URL, and 64-hex SHA-256.
pub fn resolve_manifest_release_with_keys(
    manifest: &SignedReleaseManifest,
    tool: ExternalTool,
    target: &str,
    installed_version: Option<&str>,
    verifying_keys: &[SidecarVerifyingKey],
) -> ReleaseAvailability {
    match resolve_manifest_prebuilt_with_keys(
        manifest,
        tool,
        target,
        installed_version,
        verifying_keys,
    ) {
        Ok(resolved) => ReleaseAvailability::Available {
            asset_url: resolved.asset_url,
            version: resolved.version,
            sha256: resolved.sha256,
            asset_name: resolved.asset_name,
        },
        Err(reason) => ReleaseAvailability::Unavailable { reason },
    }
}

/// Resolves a prebuilt asset for `tool` and `target` from a signed manifest,
/// enforcing platform rules, Ed25519 signature, schema parity, non-downgrade,
/// HTTPS-only URL, and 64-hex SHA-256.
pub fn resolve_manifest_release(
    manifest: &SignedReleaseManifest,
    tool: ExternalTool,
    target: &str,
    installed_version: Option<&str>,
    verifying_key_bytes: &[u8; 32],
) -> ReleaseAvailability {
    let key = [SidecarVerifyingKey {
        id: "inline",
        bytes: *verifying_key_bytes,
    }];
    resolve_manifest_release_with_keys(manifest, tool, target, installed_version, &key)
}

/// Resolves a prebuilt release by consulting `dist_manifest` first, then an
/// optional verified `signed_manifest`, and returning a structured fallback
/// verdict when neither yields a verified compatible prebuilt.
pub fn resolve_with_fallback(
    dist_manifest: &DistManifest,
    signed_manifest: Option<(&SignedReleaseManifest, &[u8; 32])>,
    tool: ExternalTool,
    target: &str,
    installed_version: Option<&str>,
) -> ReleaseResolution {
    if matches!(tool, ExternalTool::Manvi) && target.contains("windows") {
        return ReleaseResolution {
            availability: ReleaseAvailability::Unavailable {
                reason: "manvi has no Windows prebuilt (syscall::O_NOFOLLOW); use go install or a checkout"
                    .to_string(),
            },
            source: "platform_unsupported".to_string(),
            requires_toolchain_fallback: true,
        };
    }

    if let Some((release, asset)) = resolve_asset_in(dist_manifest, tool, target) {
        if let Err(reason) = refuse_downgrade(installed_version, &release.version) {
            return ReleaseResolution {
                availability: ReleaseAvailability::Unavailable { reason },
                source: "pinned_table".to_string(),
                requires_toolchain_fallback: false,
            };
        }
        return ReleaseResolution {
            availability: ReleaseAvailability::Available {
                asset_url: asset.asset_url.clone(),
                version: release.version.clone(),
                sha256: asset.sha256.to_ascii_lowercase(),
                asset_name: asset.asset_name.clone(),
            },
            source: "pinned_table".to_string(),
            requires_toolchain_fallback: false,
        };
    }

    if let Some((manifest, key)) = signed_manifest {
        let availability = resolve_manifest_release(manifest, tool, target, installed_version, key);
        let requires_toolchain_fallback =
            matches!(availability, ReleaseAvailability::Unavailable { .. });
        return ReleaseResolution {
            availability,
            source: "signed_manifest".to_string(),
            requires_toolchain_fallback,
        };
    }

    ReleaseResolution {
        availability: ReleaseAvailability::Unavailable {
            reason: format!(
                "no verified prebuilt {} release for {target}; falling back to local checkout install or {}",
                tool.as_str(),
                env_override_hint(tool)
            ),
        },
        source: "fallback_toolchain".to_string(),
        requires_toolchain_fallback: true,
    }
}

/// Raw `waylode-dist-manifest.json` lockfile embedded at compile time.
///
/// A SHA-256 is only worth pinning for an artifact that was downloaded,
/// checked against its release's published sums, run, and found compatible
/// with what this build reads. The unpacker handles every format the sibling
/// projects publish (`devmap-cli-<target>.tar.xz`, `.zip`, Manvi's raw
/// binaries), but no published release is compatible yet, so `sidecars` is
/// empty:
///
/// BEGIN GENERATED: gitpulse-release-rs-compat
/// - devmap: the latest published release, v0.2.3, writes store schema 22 and this
///   reader requires at least 30 (`MIN_READER_SCHEMA_VERSION`) and host contract 3.
/// - Manvi: the latest published release, v0.0.5, was built against DevCouncil
///   `97741aec`, whose dc-store is schema 9 with no workbench schema; this
///   build's profile is dc-store 11 / workbench 19, and the profile migrates
///   one way, so that Manvi would be a stale reader of the shared task store.
/// END GENERATED: gitpulse-release-rs-compat
///
/// Pin a tool via `scripts/sync-sidecar-manifest.mjs` once a signed release
/// that reads the current schemas is published.
pub const DIST_MANIFEST_JSON: &str = include_str!("../../../waylode-dist-manifest.json");

/// Committed distribution lockfile (`waylode-dist-manifest.json`) embedded at
/// compile time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DistManifest {
    pub schema_version: u32,
    #[serde(default)]
    pub expected_schemas: Option<ExpectedSchemas>,
    #[serde(default)]
    pub sidecars: BTreeMap<String, SidecarReleasePin>,
}

fn is_valid_semver_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix('v') else {
        return false;
    };
    let mut parts = rest.split('.');
    let Some(a) = parts.next() else { return false };
    let Some(b) = parts.next() else { return false };
    let Some(c) = parts.next() else { return false };
    if parts.next().is_some() {
        return false;
    }
    [a, b, c]
        .iter()
        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Parse a `waylode-dist-manifest.json` document without validating bounds.
pub fn parse_dist_manifest(raw: &str) -> Result<DistManifest, String> {
    serde_json::from_str::<DistManifest>(raw)
        .map_err(|e| format!("failed to parse waylode-dist-manifest.json: {e}"))
}

/// Validate a parsed [`DistManifest`] against this build's vendored store
/// schema constants and strict URL/digest invariants.
pub fn validate_dist_manifest(manifest: &DistManifest) -> Result<(), String> {
    if manifest.schema_version != 1 {
        return Err(format!(
            "unsupported dist manifest schema_version {} (expected 1)",
            manifest.schema_version
        ));
    }

    let min_devmap = devmap_store::schema::MIN_READER_SCHEMA_VERSION;
    let cur_devmap = devmap_store::schema::CURRENT_SCHEMA_VERSION;
    let expected_dc = dc_store::SCHEMA_VERSION;
    let expected_wb = dc_store::workbench::WORKBENCH_SCHEMA;

    if let Some(expected) = &manifest.expected_schemas {
        if expected.devmap_store_schema != cur_devmap {
            return Err(format!(
                "expected_schemas.devmap_store_schema ({}) != vendored CURRENT_SCHEMA_VERSION ({cur_devmap})",
                expected.devmap_store_schema
            ));
        }
        if expected.dc_store_schema != expected_dc {
            return Err(format!(
                "expected_schemas.dc_store_schema ({}) != vendored dc_store::SCHEMA_VERSION ({expected_dc})",
                expected.dc_store_schema
            ));
        }
        if expected.workbench_schema != expected_wb {
            return Err(format!(
                "expected_schemas.workbench_schema ({}) != vendored dc_store::workbench::WORKBENCH_SCHEMA ({expected_wb})",
                expected.workbench_schema
            ));
        }
    }

    for (tool, release) in &manifest.sidecars {
        if tool != "devmap" && tool != "manvi" {
            return Err(format!(
                "unsupported sidecar tool {tool:?} in dist manifest"
            ));
        }
        if !is_valid_semver_tag(&release.version) {
            return Err(format!(
                "sidecars.{tool}.version ({:?}) must be vMAJOR.MINOR.PATCH",
                release.version
            ));
        }

        if tool == "devmap" {
            let schema = release
                .devmap_store_schema
                .ok_or_else(|| "sidecars.devmap.devmap_store_schema is required".to_string())?;
            if !(min_devmap..=cur_devmap).contains(&schema) {
                return Err(format!(
                    "sidecars.devmap.devmap_store_schema ({schema}) outside vendored bounds [{min_devmap}..={cur_devmap}]"
                ));
            }
        } else if let Some(schema) = release.devmap_store_schema {
            if !(min_devmap..=cur_devmap).contains(&schema) {
                return Err(format!(
                    "sidecars.{tool}.devmap_store_schema ({schema}) outside vendored bounds [{min_devmap}..={cur_devmap}]"
                ));
            }
        }

        if tool == "manvi" {
            let dc = release
                .dc_store_schema
                .ok_or_else(|| "sidecars.manvi.dc_store_schema is required".to_string())?;
            if dc != expected_dc {
                return Err(format!(
                    "sidecars.manvi.dc_store_schema ({dc}) != vendored dc_store::SCHEMA_VERSION ({expected_dc})"
                ));
            }
            let wb = release
                .workbench_schema
                .ok_or_else(|| "sidecars.manvi.workbench_schema is required".to_string())?;
            if wb != expected_wb {
                return Err(format!(
                    "sidecars.manvi.workbench_schema ({wb}) != vendored dc_store::workbench::WORKBENCH_SCHEMA ({expected_wb})"
                ));
            }
        } else {
            if let Some(dc) = release.dc_store_schema {
                if dc != expected_dc {
                    return Err(format!(
                        "sidecars.{tool}.dc_store_schema ({dc}) != vendored dc_store::SCHEMA_VERSION ({expected_dc})"
                    ));
                }
            }
            if let Some(wb) = release.workbench_schema {
                if wb != expected_wb {
                    return Err(format!(
                        "sidecars.{tool}.workbench_schema ({wb}) != vendored dc_store::workbench::WORKBENCH_SCHEMA ({expected_wb})"
                    ));
                }
            }
        }

        if release.assets.is_empty() {
            return Err(format!("sidecars.{tool}.assets must not be empty"));
        }

        let mut seen_targets = HashSet::new();
        let expected_suffix = format!("/releases/download/{}/", release.version);
        for asset in &release.assets {
            if asset.target.is_empty() || !seen_targets.insert(asset.target.as_str()) {
                return Err(format!(
                    "duplicate or empty target {:?} in sidecars.{tool}",
                    asset.target
                ));
            }
            if tool == "manvi" && asset.target.contains("windows") {
                return Err(format!(
                    "Windows manvi prebuilt target {:?} is unsupported (syscall::O_NOFOLLOW is Unix-only)",
                    asset.target
                ));
            }
            if asset.asset_name.is_empty()
                || asset.asset_name.contains('/')
                || asset.asset_name.contains('\\')
                || asset.asset_name.contains("..")
            {
                return Err(format!(
                    "invalid asset_name {:?} in sidecars.{tool}",
                    asset.asset_name
                ));
            }
            if !asset.asset_url.starts_with("https://")
                || asset
                    .asset_url
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control())
                || asset.asset_url.contains("/releases/latest")
                || asset.asset_url.ends_with(".sha256")
                || !asset
                    .asset_url
                    .ends_with(&format!("{expected_suffix}{}", asset.asset_name))
            {
                return Err(format!(
                    "invalid asset_url {:?} in sidecars.{tool}",
                    asset.asset_url
                ));
            }
            if asset.sha256.len() != 64 || !asset.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!(
                    "invalid sha256 {:?} in sidecars.{tool} ({})",
                    asset.sha256, asset.target
                ));
            }
        }
    }

    Ok(())
}

/// Return the compile-time embedded and validated [`DistManifest`].
pub fn embedded_dist_manifest() -> &'static DistManifest {
    static MANIFEST: OnceLock<DistManifest> = OnceLock::new();
    MANIFEST.get_or_init(|| {
        let parsed = parse_dist_manifest(DIST_MANIFEST_JSON)
            .unwrap_or_else(|e| panic!("embedded waylode-dist-manifest.json invalid: {e}"));
        validate_dist_manifest(&parsed).unwrap_or_else(|e| {
            panic!("embedded waylode-dist-manifest.json failed validation: {e}")
        });
        parsed
    })
}

/// Resolve the pinned release and target asset for `tool` on `target`,
/// consulting [`target_triple_candidates_for`] in priority order.
fn resolve_asset_in<'a>(
    manifest: &'a DistManifest,
    tool: ExternalTool,
    target: &str,
) -> Option<(&'a SidecarReleasePin, &'a SidecarAssetPin)> {
    let release = manifest.sidecars.get(tool.as_str())?;
    for candidate in target_triple_candidates_for(target) {
        if let Some(asset) = release.assets.iter().find(|a| a.target == candidate) {
            return Some((release, asset));
        }
    }
    None
}

/// HTTPS URL of the signed `waylode-sidecar-manifest.json` for `tool`.
/// Security comes from Ed25519 verification against [`PRODUCTION_SIDECAR_VERIFYING_KEYS`]
/// plus schema-parity, non-downgrade, and SHA-256 checks — never from the redirect.
pub fn sidecar_manifest_url(tool: ExternalTool) -> String {
    format!(
        "{}/releases/latest/download/{}",
        repo_for(tool).trim_end_matches(".git"),
        SIDECAR_MANIFEST_FILENAME
    )
}

fn release_urls_in(manifest: &DistManifest, tool: ExternalTool) -> ReleaseAvailability {
    release_urls_in_for_target(manifest, tool, platform_target())
}

fn release_urls_in_for_target(
    manifest: &DistManifest,
    tool: ExternalTool,
    target: &str,
) -> ReleaseAvailability {
    if let Err(reason) = platform_supported_for_target(tool, target) {
        return ReleaseAvailability::Unavailable { reason };
    }
    match resolve_asset_in(manifest, tool, target) {
        Some((release, asset)) => ReleaseAvailability::Available {
            asset_url: asset.asset_url.clone(),
            version: release.version.clone(),
            sha256: asset.sha256.to_ascii_lowercase(),
            asset_name: asset.asset_name.clone(),
        },
        None => ReleaseAvailability::Unavailable {
            reason: format!(
                "no pinned prebuilt {} release for {target} in waylode-dist-manifest.json; build from a local checkout or set {}",
                tool.as_str(),
                env_override_hint(tool)
            ),
        },
    }
}

pub fn release_urls(tool: ExternalTool) -> ReleaseAvailability {
    release_urls_in(embedded_dist_manifest(), tool)
}

/// `1.2.3` from the first `MAJOR.MINOR.PATCH` run in `text` (`v0.2.3`,
/// `devmap 0.2.4 (store schema 26 …)`). Pre-release suffixes are ignored.
pub(crate) fn version_triple(text: &str) -> Option<(u32, u32, u32)> {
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
        if let (Some(Some(a)), Some(Some(b)), Some(Some(c))) =
            (parts.next(), parts.next(), parts.next())
        {
            return Some((a, b, c));
        }
        start = end;
    }
    None
}

/// Refuses to replace an installed `installed` version with an older
/// `pinned` one. An installed binary whose version cannot be read does not
/// block the install; a pin whose own version cannot be read does.
fn refuse_downgrade(installed: Option<&str>, pinned: &str) -> Result<(), String> {
    let pinned_version = version_triple(pinned)
        .ok_or_else(|| format!("pinned release version {pinned:?} is not MAJOR.MINOR.PATCH"))?;
    match installed.and_then(version_triple) {
        Some(current) if current > pinned_version => Err(format!(
            "refusing to downgrade: {}.{}.{} is installed and the pinned release is {pinned}",
            current.0, current.1, current.2
        )),
        _ => Ok(()),
    }
}

fn curl_fetch_manifest_args(url: &str, timeout: Duration) -> Vec<String> {
    let max_secs = timeout.as_secs().max(1);
    let connect_secs = max_secs.min(MAX_CURL_CONNECT_SECS);
    let mut args: Vec<String> = ["-q", "-fsSL"].map(String::from).into();
    args.extend(CURL_HTTPS_ONLY.map(String::from));
    args.extend([
        "--max-redirs".to_string(),
        MAX_CURL_REDIRS.to_string(),
        "--connect-timeout".to_string(),
        connect_secs.to_string(),
        "--max-time".to_string(),
        max_secs.to_string(),
        "--max-filesize".to_string(),
        MANIFEST_FETCH_CAP.to_string(),
        url.to_string(),
    ]);
    args
}

fn fetch_signed_manifest(tool: ExternalTool) -> Result<SignedReleaseManifest, String> {
    #[cfg(test)]
    NETWORK_PROBES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let curl =
        process::find_external_tool("curl").ok_or_else(|| "curl is not installed".to_string())?;
    let url = sidecar_manifest_url(tool);
    let mut cmd = Command::new(&curl);
    cmd.args(curl_fetch_manifest_args(&url, DEFAULT_HEAD_TIMEOUT));
    let run = process::run_bounded_capped(
        cmd,
        "curl sidecar manifest",
        DEFAULT_HEAD_TIMEOUT,
        None,
        MANIFEST_FETCH_CAP,
    )
    .map_err(|e| format!("fetch sidecar manifest: {}", e.message()))?;
    let run = run
        .require_complete("curl sidecar manifest")
        .map_err(|e| format!("fetch sidecar manifest: {}", e.message()))?;
    if !run.success {
        return Err(format!(
            "could not fetch signed sidecar manifest for {} (curl exit {})",
            tool.as_str(),
            run.status_code
        ));
    }
    serde_json::from_slice(&run.stdout)
        .map_err(|e| format!("invalid signed sidecar manifest JSON: {e}"))
}

fn resolve_prebuilt_with_keys(
    manifest: &DistManifest,
    tool: ExternalTool,
    target: &str,
    installed_version: Option<&str>,
    verifying_keys: &[SidecarVerifyingKey],
) -> Result<ResolvedPrebuilt, String> {
    platform_supported_for_target(tool, target)?;
    if let Some((release, asset)) = resolve_asset_in(manifest, tool, target) {
        refuse_downgrade(installed_version, &release.version)?;
        return Ok(ResolvedPrebuilt {
            asset_url: asset.asset_url.clone(),
            version: release.version.clone(),
            sha256: asset.sha256.to_ascii_lowercase(),
            asset_name: asset.asset_name.clone(),
            format: asset.format,
        });
    }
    if verifying_keys.is_empty() {
        return Err(format!(
            "no pinned prebuilt {} release for {target} in waylode-dist-manifest.json; build from a local checkout or set {}",
            tool.as_str(),
            env_override_hint(tool)
        ));
    }
    let manifest = fetch_signed_manifest(tool)?;
    resolve_manifest_prebuilt_with_keys(&manifest, tool, target, installed_version, verifying_keys)
}

/// Probe whether a verified prebuilt release asset exists (embedded lockfile
/// first, then Ed25519-signed sidecar manifest verified against `verifying_keys`).
/// Soft: a network failure is "unavailable", not an install error yet.
pub fn probe_release_with_keys(
    tool: ExternalTool,
    verifying_keys: &[SidecarVerifyingKey],
) -> ReleaseAvailability {
    let resolved = match resolve_prebuilt_with_keys(
        embedded_dist_manifest(),
        tool,
        platform_target(),
        None,
        verifying_keys,
    ) {
        Ok(resolved) => resolved,
        Err(reason) => return ReleaseAvailability::Unavailable { reason },
    };
    match http_head_ok(&resolved.asset_url) {
        Ok(true) => ReleaseAvailability::Available {
            asset_url: resolved.asset_url,
            version: resolved.version,
            sha256: resolved.sha256,
            asset_name: resolved.asset_name,
        },
        Ok(false) => ReleaseAvailability::Unavailable {
            reason: format!(
                "verified release asset {} ({}) is not published at its URL",
                resolved.asset_name, resolved.version
            ),
        },
        Err(e) => ReleaseAvailability::Unavailable {
            reason: format!(
                "could not check releases for {}: {e}",
                tool.as_str(),
                e = e.message()
            ),
        },
    }
}

/// Probe whether a release asset exists (HEAD / lightweight GET). Soft: a
/// network failure is "unavailable", not an install error yet.
pub fn probe_release(tool: ExternalTool) -> ReleaseAvailability {
    probe_release_with_keys(tool, PRODUCTION_SIDECAR_VERIFYING_KEYS)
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

/// Put the executable from a verified `archive` at `dest`, as `format` says it
/// is packaged. The tar flag is explicit per format (no auto-detection), so an
/// asset that is not what its pin declares fails instead of being guessed at.
fn unpack_asset(
    archive: &Path,
    format: AssetFormat,
    tool: ExternalTool,
    dest: &Path,
) -> Result<(), CommandError> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    match format {
        AssetFormat::Raw => {
            fs::copy(archive, dest).map_err(|e| format!("copy binary: {e}"))?;
        }
        AssetFormat::TarGz | AssetFormat::TarXz => {
            let flag = match format {
                AssetFormat::TarGz => "-xzf",
                AssetFormat::TarXz => "-xJf",
                AssetFormat::Zip | AssetFormat::Raw => unreachable!(),
            };
            let tar = process::find_external_tool("tar")
                .ok_or_else(|| "tar is not installed".to_string())?;
            let tmp = archive
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(format!("extract-{}", tool.as_str()));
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
            let found = find_named_file(&tmp, binary_name(tool))?;
            fs::copy(&found, dest).map_err(|e| format!("copy binary: {e}"))?;
            let _ = fs::remove_dir_all(&tmp);
        }
        AssetFormat::Zip => {
            let tmp = archive
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(format!("extract-{}", tool.as_str()));
            let _ = fs::remove_dir_all(&tmp);
            fs::create_dir_all(&tmp).map_err(|e| format!("extract dir: {e}"))?;
            extract_zip_archive(archive, &tmp)?;
            let found = find_named_file(&tmp, binary_name(tool))?;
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

fn extract_zip_archive(archive: &Path, dest_dir: &Path) -> Result<(), CommandError> {
    let cmd = if cfg!(windows) {
        if let Some(tar) = process::find_external_tool("tar") {
            let mut c = Command::new(tar);
            c.args([
                "-xf",
                &archive.display().to_string(),
                "-C",
                &dest_dir.display().to_string(),
            ]);
            c
        } else if let Some(ps) = process::find_external_tool("powershell") {
            let mut c = Command::new(ps);
            let archive_q = archive.display().to_string().replace('\'', "''");
            let dest_q = dest_dir.display().to_string().replace('\'', "''");
            c.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!(
                    "Expand-Archive -LiteralPath '{archive_q}' -DestinationPath '{dest_q}' -Force"
                ),
            ]);
            c
        } else {
            return Err("zip extract failed: neither tar nor powershell is installed".into());
        }
    } else if let Some(unzip) = process::find_external_tool("unzip") {
        let mut c = Command::new(unzip);
        c.args([
            "-q",
            "-o",
            &archive.display().to_string(),
            "-d",
            &dest_dir.display().to_string(),
        ]);
        c
    } else if let Some(tar) = process::find_external_tool("tar") {
        let mut c = Command::new(tar);
        c.args([
            "-xf",
            &archive.display().to_string(),
            "-C",
            &dest_dir.display().to_string(),
        ]);
        c
    } else {
        return Err("zip extract failed: neither unzip nor tar is installed".into());
    };

    let run = process::run_bounded_capped(
        cmd,
        "zip extract",
        Duration::from_secs(120),
        None,
        64 * 1024,
    )?;
    if !run.success {
        let _ = fs::remove_dir_all(dest_dir);
        return Err(format!(
            "zip extract failed: {}",
            String::from_utf8_lossy(&run.stderr)
        )
        .into());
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

/// Download the verified prebuilt asset (from [`DIST_MANIFEST_JSON`] or an
/// Ed25519-signed sidecar manifest verified against `verifying_keys`), check
/// its SHA-256 digest (refuse on mismatch), refuse a downgrade, and install
/// into the app bin dir.
pub fn install_prebuilt_with_keys(
    tool: ExternalTool,
    verifying_keys: &[SidecarVerifyingKey],
) -> Result<PathBuf, CommandError> {
    let dest = app_bin_dir()?.join(binary_name(tool));
    let installed = if dest.is_file() {
        super::probe_version(&dest.display().to_string(), tool)
    } else {
        None
    };

    let resolved = resolve_prebuilt_with_keys(
        embedded_dist_manifest(),
        tool,
        platform_target(),
        installed.as_deref(),
        verifying_keys,
    )
    .map_err(CommandError::from)?;

    match http_head_ok(&resolved.asset_url) {
        Ok(true) => {}
        Ok(false) => {
            return Err(format!(
                "verified release asset {} ({}) is not published at its URL",
                resolved.asset_name, resolved.version
            )
            .into());
        }
        Err(e) => {
            return Err(format!(
                "could not check releases for {}: {}",
                tool.as_str(),
                e.message()
            )
            .into());
        }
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

/// Download the verified prebuilt asset, check its SHA-256 digest (refuse on
/// mismatch), refuse a downgrade, and install into the app bin dir.
pub fn install_prebuilt(tool: ExternalTool) -> Result<PathBuf, CommandError> {
    install_prebuilt_with_keys(tool, PRODUCTION_SIDECAR_VERIFYING_KEYS)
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

    fn sample_manifest(sidecars: BTreeMap<String, SidecarReleasePin>) -> DistManifest {
        DistManifest {
            schema_version: 1,
            expected_schemas: Some(ExpectedSchemas {
                devmap_store_schema: devmap_store::schema::CURRENT_SCHEMA_VERSION,
                dc_store_schema: dc_store::SCHEMA_VERSION,
                workbench_schema: dc_store::workbench::WORKBENCH_SCHEMA,
            }),
            sidecars,
        }
    }

    #[test]
    fn an_empty_pin_table_makes_the_release_rung_unavailable_not_latest() {
        let empty = sample_manifest(BTreeMap::new());
        let ReleaseAvailability::Unavailable { reason } =
            release_urls_in(&empty, ExternalTool::Devmap)
        else {
            panic!("no pin must mean unavailable");
        };
        assert!(!platform_target().is_empty());
        assert!(
            reason.contains("pinned") || reason.contains("platform"),
            "{reason}"
        );
        assert!(
            reason.contains("local checkout") && reason.contains("WAYLODE_DEVMAP_BIN"),
            "unavailable reason should direct user to local checkout or env override: {reason}"
        );
    }

    #[test]
    fn a_pinned_release_downloads_a_tag_and_carries_its_own_digest() {
        let digest = "AB".repeat(32);
        let mut sidecars = BTreeMap::new();
        sidecars.insert(
            "devmap".to_string(),
            SidecarReleasePin {
                version: "v0.3.0".to_string(),
                devmap_store_schema: Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
                dc_store_schema: Some(dc_store::SCHEMA_VERSION),
                workbench_schema: Some(dc_store::workbench::WORKBENCH_SCHEMA),
                assets: vec![SidecarAssetPin {
                    target: platform_target().to_string(),
                    asset_name: "devmap-cli-x.tar.xz".to_string(),
                    asset_url:
                        "https://github.com/bharathvbcr/DevCouncil/releases/download/v0.3.0/devmap-cli-x.tar.xz"
                            .to_string(),
                    format: AssetFormat::TarXz,
                    sha256: digest,
                }],
            },
        );
        let manifest = sample_manifest(sidecars);
        if platform_supported(ExternalTool::Devmap).is_err() {
            return;
        }
        validate_dist_manifest(&manifest).expect("valid manifest");
        let ReleaseAvailability::Available {
            asset_url,
            version,
            sha256,
            ..
        } = release_urls_in(&manifest, ExternalTool::Devmap)
        else {
            panic!("a pinned target is available");
        };
        assert!(
            asset_url.contains("/releases/download/v0.3.0/"),
            "{asset_url}"
        );
        assert!(!asset_url.contains("latest"), "{asset_url}");
        assert_eq!(version, "v0.3.0");
        assert_eq!(sha256, "ab".repeat(32));
        // Another tool on the same target has no pin.
        assert!(matches!(
            release_urls_in(&manifest, ExternalTool::Manvi),
            ReleaseAvailability::Unavailable { .. }
        ));
    }

    #[test]
    fn embedded_dist_manifest_validates_against_vendored_schemas() {
        let manifest = parse_dist_manifest(DIST_MANIFEST_JSON)
            .expect("embedded waylode-dist-manifest.json must parse");
        validate_dist_manifest(&manifest)
            .expect("embedded waylode-dist-manifest.json must satisfy vendored schema bounds");
        let expected = manifest
            .expected_schemas
            .as_ref()
            .expect("expected_schemas must be recorded");
        assert_eq!(
            expected.devmap_store_schema,
            devmap_store::schema::CURRENT_SCHEMA_VERSION
        );
        assert_eq!(expected.dc_store_schema, dc_store::SCHEMA_VERSION);
        assert_eq!(
            expected.workbench_schema,
            dc_store::workbench::WORKBENCH_SCHEMA
        );
        assert_eq!(embedded_dist_manifest().schema_version, 1);
    }

    #[test]
    fn dist_manifest_validation_rejects_bad_digests_urls_and_out_of_bounds_schemas() {
        let good_sha = "0123456789abcdef".repeat(4);
        let base_devmap = || {
            SidecarReleasePin {
            version: "v0.3.0".to_string(),
            devmap_store_schema: Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
            dc_store_schema: Some(dc_store::SCHEMA_VERSION),
            workbench_schema: Some(dc_store::workbench::WORKBENCH_SCHEMA),
            assets: vec![SidecarAssetPin {
                target: "x86_64-unknown-linux-gnu".to_string(),
                asset_name: "devmap-cli-x86_64-unknown-linux-gnu.tar.xz".to_string(),
                asset_url: "https://github.com/bharathvbcr/DevCouncil/releases/download/v0.3.0/devmap-cli-x86_64-unknown-linux-gnu.tar.xz".to_string(),
                format: AssetFormat::TarXz,
                sha256: good_sha.clone(),
            }],
        }
        };

        // Out-of-bounds devmap_store_schema (e.g., v0.2.3 schema 22 < MIN_READER_SCHEMA_VERSION).
        let mut stale_devmap = base_devmap();
        stale_devmap.devmap_store_schema =
            Some(devmap_store::schema::MIN_READER_SCHEMA_VERSION - 1);
        let err = validate_dist_manifest(&sample_manifest(BTreeMap::from([(
            "devmap".to_string(),
            stale_devmap,
        )])))
        .unwrap_err();
        assert!(err.contains("devmap_store_schema"), "{err}");

        // Future devmap_store_schema above CURRENT_SCHEMA_VERSION.
        let mut future_devmap = base_devmap();
        future_devmap.devmap_store_schema = Some(devmap_store::schema::CURRENT_SCHEMA_VERSION + 1);
        let err = validate_dist_manifest(&sample_manifest(BTreeMap::from([(
            "devmap".to_string(),
            future_devmap,
        )])))
        .unwrap_err();
        assert!(err.contains("devmap_store_schema"), "{err}");

        // Stale manvi dc_store_schema (e.g., v0.0.5 schema 9 != 11) and workbench_schema mismatch.
        let bad_manvi = SidecarReleasePin {
            version: "v0.0.5".to_string(),
            devmap_store_schema: Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
            dc_store_schema: Some(dc_store::SCHEMA_VERSION - 1),
            workbench_schema: Some(dc_store::workbench::WORKBENCH_SCHEMA),
            assets: vec![SidecarAssetPin {
                target: "x86_64-unknown-linux-musl".to_string(),
                asset_name: "manvi-v0.0.5-linux-amd64".to_string(),
                asset_url: "https://github.com/bharathvbcr/Manvi/releases/download/v0.0.5/manvi-v0.0.5-linux-amd64".to_string(),
                format: AssetFormat::Raw,
                sha256: good_sha.clone(),
            }],
        };
        let err = validate_dist_manifest(&sample_manifest(BTreeMap::from([(
            "manvi".to_string(),
            bad_manvi,
        )])))
        .unwrap_err();
        assert!(err.contains("dc_store_schema"), "{err}");

        let bad_wb = SidecarReleasePin {
            version: "v0.1.0".to_string(),
            devmap_store_schema: Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
            dc_store_schema: Some(dc_store::SCHEMA_VERSION),
            workbench_schema: Some(dc_store::workbench::WORKBENCH_SCHEMA - 1),
            assets: vec![SidecarAssetPin {
                target: "aarch64-apple-darwin".to_string(),
                asset_name: "manvi-v0.1.0-darwin-arm64".to_string(),
                asset_url: "https://github.com/bharathvbcr/Manvi/releases/download/v0.1.0/manvi-v0.1.0-darwin-arm64".to_string(),
                format: AssetFormat::Raw,
                sha256: good_sha.clone(),
            }],
        };
        let err = validate_dist_manifest(&sample_manifest(BTreeMap::from([(
            "manvi".to_string(),
            bad_wb,
        )])))
        .unwrap_err();
        assert!(err.contains("workbench_schema"), "{err}");

        // Non-HTTPS URL.
        let mut http_url = base_devmap();
        http_url.assets[0].asset_url = http_url.assets[0]
            .asset_url
            .replacen("https://", "http://", 1);
        let err = validate_dist_manifest(&sample_manifest(BTreeMap::from([(
            "devmap".to_string(),
            http_url,
        )])))
        .unwrap_err();
        assert!(err.contains("asset_url"), "{err}");

        // releases/latest URL.
        let mut latest_url = base_devmap();
        latest_url.assets[0].asset_url =
            "https://github.com/bharathvbcr/DevCouncil/releases/latest/download/devmap-cli-x86_64-unknown-linux-gnu.tar.xz".to_string();
        let err = validate_dist_manifest(&sample_manifest(BTreeMap::from([(
            "devmap".to_string(),
            latest_url,
        )])))
        .unwrap_err();
        assert!(err.contains("asset_url"), "{err}");

        // Malformed SHA-256 digest.
        let mut bad_sha = base_devmap();
        bad_sha.assets[0].sha256 = "not-a-hex-digest".to_string();
        let err = validate_dist_manifest(&sample_manifest(BTreeMap::from([(
            "devmap".to_string(),
            bad_sha,
        )])))
        .unwrap_err();
        assert!(err.contains("sha256"), "{err}");

        // Windows manvi target is excluded.
        let win_manvi = SidecarReleasePin {
            version: "v0.1.0".to_string(),
            devmap_store_schema: Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
            dc_store_schema: Some(dc_store::SCHEMA_VERSION),
            workbench_schema: Some(dc_store::workbench::WORKBENCH_SCHEMA),
            assets: vec![SidecarAssetPin {
                target: "x86_64-pc-windows-msvc".to_string(),
                asset_name: "manvi-v0.1.0-windows-amd64.exe".to_string(),
                asset_url: "https://github.com/bharathvbcr/Manvi/releases/download/v0.1.0/manvi-v0.1.0-windows-amd64.exe".to_string(),
                format: AssetFormat::Raw,
                sha256: good_sha,
            }],
        };
        let err = validate_dist_manifest(&sample_manifest(BTreeMap::from([(
            "manvi".to_string(),
            win_manvi,
        )])))
        .unwrap_err();
        assert!(err.contains("Windows"), "{err}");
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
    fn manvi_windows_target_is_excluded_and_linux_musl_fallback_resolves() {
        let win_err = platform_supported_for_target(ExternalTool::Manvi, "x86_64-pc-windows-msvc")
            .unwrap_err();
        assert!(win_err.contains("Windows"), "{win_err}");
        assert!(win_err.contains("WAYLODE_MANVI_BIN"), "{win_err}");
        assert!(
            platform_supported_for_target(ExternalTool::Devmap, "x86_64-pc-windows-msvc").is_ok()
        );
        assert!(platform_supported_for_target(ExternalTool::Manvi, "unsupported").is_err());

        assert_eq!(
            target_triple_candidates_for("x86_64-unknown-linux-gnu"),
            vec!["x86_64-unknown-linux-gnu", "x86_64-unknown-linux-musl"]
        );
        assert_eq!(
            target_triple_candidates_for("aarch64-unknown-linux-gnu"),
            vec!["aarch64-unknown-linux-gnu", "aarch64-unknown-linux-musl"]
        );
        assert_eq!(
            target_triple_candidates_for("x86_64-unknown-linux-musl"),
            vec!["x86_64-unknown-linux-musl", "x86_64-unknown-linux-gnu"]
        );
        assert_eq!(
            target_triple_candidates_for("aarch64-apple-darwin"),
            vec!["aarch64-apple-darwin"]
        );

        let digest = "cd".repeat(32);
        let mut sidecars = BTreeMap::new();
        sidecars.insert(
            "manvi".to_string(),
            SidecarReleasePin {
                version: "v0.1.0".to_string(),
                devmap_store_schema: Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
                dc_store_schema: Some(dc_store::SCHEMA_VERSION),
                workbench_schema: Some(dc_store::workbench::WORKBENCH_SCHEMA),
                assets: vec![SidecarAssetPin {
                    target: "x86_64-unknown-linux-musl".to_string(),
                    asset_name: "manvi-v0.1.0-linux-amd64".to_string(),
                    asset_url: "https://github.com/bharathvbcr/Manvi/releases/download/v0.1.0/manvi-v0.1.0-linux-amd64".to_string(),
                    format: AssetFormat::Raw,
                    sha256: digest.clone(),
                }],
            },
        );
        let manifest = sample_manifest(sidecars);
        validate_dist_manifest(&manifest).expect("valid manvi manifest");

        // A glibc Linux host resolves the static linux-musl manvi binary via fallback.
        let ReleaseAvailability::Available {
            asset_url,
            version,
            sha256,
            asset_name,
        } = release_urls_in_for_target(&manifest, ExternalTool::Manvi, "x86_64-unknown-linux-gnu")
        else {
            panic!("linux-gnu host must fall back to linux-musl manvi asset");
        };
        assert!(asset_url.ends_with("/releases/download/v0.1.0/manvi-v0.1.0-linux-amd64"));
        assert_eq!(version, "v0.1.0");
        assert_eq!(sha256, digest);
        assert_eq!(asset_name, "manvi-v0.1.0-linux-amd64");

        // Windows Manvi returns Unavailable with an actionable message.
        let ReleaseAvailability::Unavailable { reason } =
            release_urls_in_for_target(&manifest, ExternalTool::Manvi, "x86_64-pc-windows-msvc")
        else {
            panic!("Windows manvi must remain unavailable");
        };
        assert!(reason.contains("Windows"), "{reason}");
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

    /// Build a minimal uncompressed (STORE, method 0) single-file ZIP archive
    /// in pure Rust so zip extraction tests do not depend on an external `zip`
    /// creator binary.
    fn write_minimal_zip(path: &Path, entry_name: &str, data: &[u8]) {
        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc: u32 = 0xffff_ffff;
            for &b in bytes {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xedb8_8320 & mask);
                }
            }
            !crc
        }

        let name_bytes = entry_name.as_bytes();
        let crc = crc32(data);
        let size = data.len() as u32;
        let name_len = name_bytes.len() as u16;

        let mut out = Vec::new();
        // Local file header
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // compression: store
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        let cd_offset = out.len() as u32;
        // Central directory file header
        out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version made by
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // compression: store
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out.extend_from_slice(&0u16.to_le_bytes()); // disk number
        out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        out.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        out.extend_from_slice(&0u32.to_le_bytes()); // local header offset
        out.extend_from_slice(name_bytes);

        let cd_size = (out.len() as u32) - cd_offset;
        // End of central directory record
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // disk number
        out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
        out.extend_from_slice(&1u16.to_le_bytes()); // entries on disk
        out.extend_from_slice(&1u16.to_le_bytes()); // total entries
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len

        fs::write(path, out).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_zip_archive_is_unpacked_and_junk_or_missing_binary_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let archive = dir.path().join("devmap-cli.zip");
        write_minimal_zip(&archive, "nested/devmap", b"#!/bin/sh\necho fixture\n");
        let dest = dir.path().join("out").join("devmap");
        unpack_asset(&archive, AssetFormat::Zip, ExternalTool::Devmap, &dest).unwrap();
        assert_installed_executable(&dest);

        // Non-zip bytes are refused cleanly.
        let junk = dir.path().join("junk.zip");
        fs::write(&junk, b"not a zip").unwrap();
        let junk_dest = dir.path().join("out2").join("devmap");
        let err =
            unpack_asset(&junk, AssetFormat::Zip, ExternalTool::Devmap, &junk_dest).unwrap_err();
        assert!(err.contains("zip extract failed"), "{}", err.message());
        assert!(!junk_dest.exists());

        // Zip without the expected binary is refused cleanly.
        let wrong = dir.path().join("wrong.zip");
        write_minimal_zip(&wrong, "nested/something-else", b"hello");
        let wrong_dest = dir.path().join("out3").join("devmap");
        let err =
            unpack_asset(&wrong, AssetFormat::Zip, ExternalTool::Devmap, &wrong_dest).unwrap_err();
        assert!(err.contains("did not contain devmap"), "{}", err.message());
        assert!(!wrong_dest.exists());
    }

    #[test]
    fn shipped_manifest_has_unique_targets_and_compatible_schemas() {
        let manifest = embedded_dist_manifest();
        validate_dist_manifest(manifest).expect("shipped dist manifest must validate");
        for (tool, release) in &manifest.sidecars {
            let mut seen = std::collections::HashSet::new();
            for asset in &release.assets {
                assert!(
                    seen.insert((tool.as_str(), asset.target.as_str())),
                    "duplicate {tool}/{}",
                    asset.target
                );
                assert!(
                    asset.asset_url.contains(&release.version),
                    "{tool}: {}",
                    asset.asset_url
                );
            }
        }
    }
    /// Devmap v0.2.3 writes store schema 22; this reader needs 30. Until a
    /// release that writes the current schema is pinned, the lockfile must not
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
            !embedded_dist_manifest().sidecars.contains_key("devmap"),
            "a devmap pin ships a binary this build rejects"
        );
    }

    /// Test-only Ed25519 public verifying key corresponding to the deterministic
    /// test seed (`0x42` * 32) used by `DevCouncil/scripts/generate-sidecar-manifest.mjs`
    /// and `Manvi/scripts/generate-sidecar-manifest.mjs` to produce the golden
    /// fixtures under `fixtures/`. Never used in production.
    const GOLDEN_TEST_VERIFYING_KEY: [u8; 32] = [
        0x21, 0x52, 0xf8, 0xd1, 0x9b, 0x79, 0x1d, 0x24, 0x45, 0x32, 0x42, 0xe1, 0x5f, 0x2e, 0xab,
        0x6c, 0xb7, 0xcf, 0xfa, 0x7b, 0x6a, 0x5e, 0xd3, 0x00, 0x97, 0x96, 0x0e, 0x06, 0x98, 0x81,
        0xdb, 0x12,
    ];

    fn signed_sidecar_manifest(
        signing: &ed25519_dalek::SigningKey,
        tool: &str,
        version: &str,
        devmap_store_schema: Option<i32>,
        dc_store_schema: Option<u32>,
        workbench_schema: Option<u32>,
    ) -> SignedReleaseManifest {
        use base64::Engine;
        use ed25519_dalek::Signer;

        let assets = SUPPORTED_TARGET_TRIPLES
            .iter()
            .filter(|triple| !(tool == "manvi" && triple.contains("windows")))
            .map(|triple| {
                let (ext, format) = if triple.contains("windows") {
                    ("zip", "zip")
                } else if tool == "manvi" {
                    ("bin", "raw")
                } else {
                    ("tar.xz", "tar.xz")
                };
                let asset_name = format!("{tool}-{version}-{triple}.{ext}");
                ManifestAssetEntry {
                    target: (*triple).to_string(),
                    asset_url: format!(
                        "https://github.com/bharathvbcr/DevCouncil/releases/download/{version}/{asset_name}"
                    ),
                    asset_name,
                    sha256: "ab".repeat(32),
                    format: format.to_string(),
                }
            })
            .collect();

        let mut manifest = SignedReleaseManifest {
            schema_version: 1,
            tool: tool.to_string(),
            version: version.to_string(),
            devmap_store_schema,
            dc_store_schema,
            workbench_schema,
            signature: String::new(),
            assets,
        };
        let payload = canonical_sidecar_manifest_payload(&manifest);
        let sig = signing.sign(&payload);
        manifest.signature = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
        manifest
    }

    #[test]
    fn golden_nodejs_signed_manifests_verify_in_rust_and_pass_schema_parity() {
        let devmap_json = include_str!("fixtures/devmap-golden-manifest-v1.json");
        let devmap_manifest: SignedReleaseManifest =
            serde_json::from_str(devmap_json).expect("valid devmap golden manifest JSON");
        assert_eq!(devmap_manifest.workbench_schema, Some(19));
        verify_sidecar_manifest_signature(&devmap_manifest, &GOLDEN_TEST_VERIFYING_KEY)
            .expect("Node.js-signed devmap manifest must verify in Rust");
        verify_schema_parity(ExternalTool::Devmap, &devmap_manifest)
            .expect("devmap golden manifest must pass schema parity");

        // All 5 devmap targets (including linux-musl -> linux-gnu fallback and Windows .zip) resolve.
        for triple in SUPPORTED_TARGET_TRIPLES {
            let res = resolve_manifest_release(
                &devmap_manifest,
                ExternalTool::Devmap,
                triple,
                Some("0.2.3"),
                &GOLDEN_TEST_VERIFYING_KEY,
            );
            assert!(
                matches!(res, ReleaseAvailability::Available { .. }),
                "expected devmap golden manifest to resolve for {triple}, got {res:?}"
            );
        }

        let manvi_json = include_str!("fixtures/manvi-golden-manifest-v1.json");
        let manvi_manifest: SignedReleaseManifest =
            serde_json::from_str(manvi_json).expect("valid manvi golden manifest JSON");
        assert_eq!(manvi_manifest.workbench_schema, Some(19));
        verify_sidecar_manifest_signature(&manvi_manifest, &GOLDEN_TEST_VERIFYING_KEY)
            .expect("Node.js-signed manvi manifest must verify in Rust");
        verify_schema_parity(ExternalTool::Manvi, &manvi_manifest)
            .expect("manvi golden manifest must pass schema parity");

        // Unix targets (including linux-gnu host falling back to linux-musl raw binary) resolve.
        for triple in [
            "aarch64-apple-darwin",
            "x86_64-apple-darwin",
            "x86_64-unknown-linux-gnu",
            "x86_64-unknown-linux-musl",
            "aarch64-unknown-linux-gnu",
            "aarch64-unknown-linux-musl",
        ] {
            let res = resolve_manifest_release(
                &manvi_manifest,
                ExternalTool::Manvi,
                triple,
                Some("0.0.5"),
                &GOLDEN_TEST_VERIFYING_KEY,
            );
            assert!(
                matches!(res, ReleaseAvailability::Available { .. }),
                "expected manvi golden manifest to resolve for {triple}, got {res:?}"
            );
        }
        // Windows manvi remains intentionally excluded.
        let win = resolve_manifest_release(
            &manvi_manifest,
            ExternalTool::Manvi,
            "x86_64-pc-windows-msvc",
            None,
            &GOLDEN_TEST_VERIFYING_KEY,
        );
        assert!(matches!(
            win,
            ReleaseAvailability::Unavailable { ref reason } if reason.contains("O_NOFOLLOW")
        ));
    }

    #[test]
    fn signed_manifest_rejects_tampered_workbench_schema_and_key_rotation_works() {
        let active = ed25519_dalek::SigningKey::from_bytes(&[19u8; 32]);
        let rotation = ed25519_dalek::SigningKey::from_bytes(&[23u8; 32]);
        let keys = [
            SidecarVerifyingKey {
                id: "active-2026",
                bytes: active.verifying_key().to_bytes(),
            },
            SidecarVerifyingKey {
                id: "rotation-2027",
                bytes: rotation.verifying_key().to_bytes(),
            },
        ];

        let manvi = signed_sidecar_manifest(
            &rotation,
            "manvi",
            "v0.1.0",
            Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
            Some(dc_store::SCHEMA_VERSION),
            Some(dc_store::workbench::WORKBENCH_SCHEMA as u32),
        );
        assert_eq!(
            verify_sidecar_manifest_signature_with_keys(&manvi, &keys).unwrap(),
            "rotation-2027"
        );
        assert!(
            verify_sidecar_manifest_signature_with_keys(&manvi, &[]).is_err(),
            "empty verifying key table must fail closed"
        );

        // Tampering workbench_schema invalidates signature.
        let mut tampered = manvi.clone();
        tampered.workbench_schema = Some(99);
        assert!(verify_sidecar_manifest_signature_with_keys(&tampered, &keys).is_err());

        // Re-signing with wrong workbench_schema fails verify_schema_parity.
        let wrong_wb = signed_sidecar_manifest(
            &active,
            "manvi",
            "v0.1.0",
            Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
            Some(dc_store::SCHEMA_VERSION),
            Some(17),
        );
        let rejected = resolve_manifest_release_with_keys(
            &wrong_wb,
            ExternalTool::Manvi,
            "aarch64-apple-darwin",
            None,
            &keys,
        );
        assert!(matches!(
            rejected,
            ReleaseAvailability::Unavailable { ref reason } if reason.contains("workbench_schema")
        ));

        // Omitting workbench_schema on manvi fails verify_schema_parity.
        let missing_wb = signed_sidecar_manifest(
            &active,
            "manvi",
            "v0.1.0",
            Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
            Some(dc_store::SCHEMA_VERSION),
            None,
        );
        let rejected_missing = resolve_manifest_release_with_keys(
            &missing_wb,
            ExternalTool::Manvi,
            "aarch64-apple-darwin",
            None,
            &keys,
        );
        assert!(matches!(
            rejected_missing,
            ReleaseAvailability::Unavailable { ref reason } if reason.contains("omitted workbench_schema")
        ));
    }

    #[test]
    fn resolve_with_fallback_and_manifest_curl_args_enforce_https_and_fallback_order() {
        let signing = ed25519_dalek::SigningKey::from_bytes(&[29u8; 32]);
        let verifying = signing.verifying_key().to_bytes();
        let manvi_manifest = signed_sidecar_manifest(
            &signing,
            "manvi",
            "v0.1.0",
            Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
            Some(dc_store::SCHEMA_VERSION),
            Some(dc_store::workbench::WORKBENCH_SCHEMA as u32),
        );

        let from_manifest = resolve_with_fallback(
            embedded_dist_manifest(),
            Some((&manvi_manifest, &verifying)),
            ExternalTool::Manvi,
            "x86_64-unknown-linux-gnu",
            None,
        );
        assert_eq!(from_manifest.source, "signed_manifest");
        assert!(!from_manifest.requires_toolchain_fallback);
        assert!(matches!(
            from_manifest.availability,
            ReleaseAvailability::Available { .. }
        ));

        let args = curl_fetch_manifest_args(
            &sidecar_manifest_url(ExternalTool::Devmap),
            DEFAULT_HEAD_TIMEOUT,
        );
        assert_eq!(args.first().map(String::as_str), Some("-q"));
        assert!(args.windows(2).any(|w| w == ["--proto", "=https"]));
        assert!(args.windows(2).any(|w| w == ["--proto-redir", "=https"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--max-filesize", &MANIFEST_FETCH_CAP.to_string()]));
    }
}
