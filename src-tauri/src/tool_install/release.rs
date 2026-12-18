//! Prebuilt release install rung: download, verify checksum, install.
//!
//! A checksum mismatch is a **refusal** — never a fallback to running the
//! binary anyway. What may be installed is decided in this repository, not by
//! the server: [`PINNED_RELEASES`] names the exact version, asset and SHA-256
//! of each prebuilt. A `releases/latest` redirect or a `.sha256` file served
//! beside the archive proves nothing (whoever can replace the archive can
//! replace its checksum), so neither is consulted. A platform with no pin is
//! unavailable with a reason, and the source installs remain.

use super::{ExternalTool, PUBLIC_DEVMAP_REPO, PUBLIC_MANVI_REPO};
use crate::engine::process;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::fs;
#[cfg(test)]
use std::fs::File;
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
        "x86_64-unknown-linux-musl"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "aarch64-unknown-linux-musl"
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

/// Ordered target-triple candidates for `target`, allowing static Linux `musl`
/// builds to fall back to `gnu` (and vice versa) when resolving release assets.
pub fn target_triple_candidates(target: &str) -> Vec<&str> {
    match target {
        "x86_64-unknown-linux-musl" => {
            vec!["x86_64-unknown-linux-musl", "x86_64-unknown-linux-gnu"]
        }
        "x86_64-unknown-linux-gnu" => {
            vec!["x86_64-unknown-linux-gnu", "x86_64-unknown-linux-musl"]
        }
        "aarch64-unknown-linux-musl" => {
            vec!["aarch64-unknown-linux-musl", "aarch64-unknown-linux-gnu"]
        }
        "aarch64-unknown-linux-gnu" => {
            vec!["aarch64-unknown-linux-gnu", "aarch64-unknown-linux-musl"]
        }
        other => vec![other],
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

/// Manvi has no Windows release target (CGO / `O_NOFOLLOW`).
fn platform_supported(tool: ExternalTool) -> Result<(), String> {
    let target = platform_target();
    if target == "unsupported" {
        return Err(format!(
            "no prebuilt {} release for this platform",
            tool.as_str()
        ));
    }
    if matches!(tool, ExternalTool::Manvi) && cfg!(windows) {
        return Err(
            "manvi has no Windows prebuilt (syscall::O_NOFOLLOW); use go install or a checkout"
                .into(),
        );
    }
    Ok(())
}

/// How a pinned release asset is packaged. Declared by the pin or signed
/// manifest, never guessed from the file name or the bytes: the digest vouches
/// for the asset, and the pin/manifest vouches for what it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetFormat {
    /// `.tar.gz`, unpacked with `tar -xzf`; the binary is found inside.
    TarGz,
    /// `.tar.xz`, unpacked with `tar -xJf`; the binary is found inside.
    TarXz,
    /// `.zip` (Windows prebuilts), unpacked via `tar -xf` (bsdtar/Windows tar).
    Zip,
    /// The executable itself (Manvi publishes these): copied, not extracted.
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

/// Filename of the signed sidecar release manifest uploaded to GitHub Releases.
pub const MANIFEST_ASSET_NAME: &str = "waylode-sidecar-manifest.json";

/// Maximum accepted manifest JSON size (256 KiB).
const MANIFEST_FETCH_CAP: usize = 256 * 1024;

/// Embedded Ed25519 verifying keys trusted to sign sidecar release manifests.
///
/// Up to two keys may be embedded simultaneously to support smooth key
/// rollover. Private signing keys live exclusively in protected CI release
/// secrets (`WAYLODE_RELEASE_MANIFEST_SIGNING_KEY`) and must never enter any
/// repository or client binary.
pub const TRUSTED_SIDECAR_MANIFEST_KEYS: &[[u8; 32]] = &[];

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
    pub workbench_schema: Option<i64>,
    pub signature: String,
    pub assets: Vec<ManifestAssetEntry>,
}

/// Result of resolving a prebuilt binary across a verified signed release
/// manifest and static pinned releases, with explicit fallback metadata when
/// compilers/source install rungs must be used instead.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseResolution {
    pub availability: ReleaseAvailability,
    pub source: String,
    pub requires_toolchain_fallback: bool,
}

/// Deterministic canonical payload signed by the release signing key for a
/// [`SignedReleaseManifest`].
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

/// Verifies the Ed25519 signature over [`canonical_sidecar_manifest_payload`].
pub fn verify_sidecar_manifest_signature(
    manifest: &SignedReleaseManifest,
    verifying_key_bytes: &[u8; 32],
) -> Result<(), String> {
    use base64::Engine;
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};

    if manifest.schema_version != 1 {
        return Err(format!(
            "unsupported sidecar manifest schema_version {} (expected 1)",
            manifest.schema_version
        ));
    }
    let key = VerifyingKey::from_bytes(verifying_key_bytes)
        .map_err(|e| format!("invalid sidecar verifying key: {e}"))?;
    let sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(manifest.signature.trim())
        .map_err(|e| format!("invalid base64 sidecar manifest signature: {e}"))?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "sidecar manifest Ed25519 signature must decode to 64 bytes".to_string())?;
    let sig = Signature::from_bytes(&sig_arr);
    let payload = canonical_sidecar_manifest_payload(manifest);
    key.verify(&payload, &sig)
        .map_err(|_| "sidecar release manifest Ed25519 signature mismatch".to_string())
}

/// Verifies the Ed25519 signature against any trusted key in `verifying_keys`
/// (supports primary + rollover key). Fails closed when `verifying_keys` is empty.
pub fn verify_sidecar_manifest_signature_any(
    manifest: &SignedReleaseManifest,
    verifying_keys: &[[u8; 32]],
) -> Result<(), String> {
    if verifying_keys.is_empty() {
        return Err("no trusted sidecar release verifying keys configured".to_string());
    }
    let mut last_err = String::new();
    for key in verifying_keys {
        match verify_sidecar_manifest_signature(manifest, key) {
            Ok(()) => return Ok(()),
            Err(err) => last_err = err,
        }
    }
    Err(last_err)
}

/// Verifies that a sidecar release's declared schema versions match the
/// vendored `devmap-store`, `dc-store`, and `WORKBENCH_SCHEMA` constants
/// compiled into this build.
pub fn verify_schema_parity(
    tool: ExternalTool,
    manifest: &SignedReleaseManifest,
) -> Result<(), String> {
    let check_devmap_store = |schema: i32| -> Result<(), String> {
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
    };
    let check_dc_store = |schema: u32| -> Result<(), String> {
        if schema != dc_store::SCHEMA_VERSION {
            return Err(format!(
                "release dc_store schema {schema} does not match this build's schema {}",
                dc_store::SCHEMA_VERSION
            ));
        }
        Ok(())
    };
    let check_workbench = |schema: i64| -> Result<(), String> {
        if schema != dc_store::workbench::WORKBENCH_SCHEMA {
            return Err(format!(
                "release workbench_schema {schema} does not match this build's WORKBENCH_SCHEMA {}",
                dc_store::workbench::WORKBENCH_SCHEMA
            ));
        }
        Ok(())
    };

    match tool {
        ExternalTool::Devmap => {
            let Some(schema) = manifest.devmap_store_schema else {
                return Err(
                    "devmap release manifest omitted devmap_store_schema; refusing unverified binary"
                        .to_string(),
                );
            };
            check_devmap_store(schema)?;
            if let Some(dc_schema) = manifest.dc_store_schema {
                check_dc_store(dc_schema)?;
            }
            if let Some(wb_schema) = manifest.workbench_schema {
                check_workbench(wb_schema)?;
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
            check_dc_store(schema)?;
            let Some(wb_schema) = manifest.workbench_schema else {
                return Err(
                    "manvi release manifest omitted workbench_schema; refusing unverified binary"
                        .to_string(),
                );
            };
            check_workbench(wb_schema)?;
            if let Some(devmap_schema) = manifest.devmap_store_schema {
                check_devmap_store(devmap_schema)?;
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

fn resolve_manifest_release_inner(
    manifest: &SignedReleaseManifest,
    tool: ExternalTool,
    target: &str,
    installed_version: Option<&str>,
    verifying_keys: &[[u8; 32]],
) -> (ReleaseAvailability, Option<AssetFormat>) {
    if target == "unsupported" || target.trim().is_empty() {
        return (
            ReleaseAvailability::Unavailable {
                reason: format!("no prebuilt {} release for this platform", tool.as_str()),
            },
            None,
        );
    }
    if matches!(tool, ExternalTool::Manvi) && target.contains("windows") {
        return (
            ReleaseAvailability::Unavailable {
                reason:
                    "manvi has no Windows prebuilt (syscall::O_NOFOLLOW); use go install or a checkout"
                        .to_string(),
            },
            None,
        );
    }
    if manifest.tool.trim() != tool.as_str() {
        return (
            ReleaseAvailability::Unavailable {
                reason: format!(
                    "manifest is for '{}', not '{}'",
                    manifest.tool,
                    tool.as_str()
                ),
            },
            None,
        );
    }
    if let Err(reason) = verify_sidecar_manifest_signature_any(manifest, verifying_keys) {
        return (ReleaseAvailability::Unavailable { reason }, None);
    }
    if let Err(reason) = verify_schema_parity(tool, manifest) {
        return (ReleaseAvailability::Unavailable { reason }, None);
    }
    if let Err(reason) = refuse_downgrade(installed_version, &manifest.version) {
        return (ReleaseAvailability::Unavailable { reason }, None);
    }

    let candidates = target_triple_candidates(target);
    let found = candidates.iter().find_map(|candidate| {
        manifest
            .assets
            .iter()
            .find(|asset| asset.target == *candidate)
    });
    let Some(entry) = found else {
        return (
            ReleaseAvailability::Unavailable {
                reason: format!(
                    "signed manifest for {} {} has no prebuilt asset for {target}",
                    tool.as_str(),
                    manifest.version
                ),
            },
            None,
        );
    };

    match validate_manifest_asset(entry) {
        Ok((asset_url, sha256, format)) => (
            ReleaseAvailability::Available {
                asset_url,
                version: manifest.version.clone(),
                sha256,
                asset_name: entry.asset_name.clone(),
            },
            Some(format),
        ),
        Err(reason) => (ReleaseAvailability::Unavailable { reason }, None),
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
    resolve_manifest_release_inner(
        manifest,
        tool,
        target,
        installed_version,
        std::slice::from_ref(verifying_key_bytes),
    )
    .0
}

fn resolve_with_fallback_keys(
    pinned: &[PinnedRelease],
    signed_manifest: Option<(&SignedReleaseManifest, &[[u8; 32]])>,
    tool: ExternalTool,
    target: &str,
    installed_version: Option<&str>,
) -> (ReleaseResolution, Option<AssetFormat>) {
    if matches!(tool, ExternalTool::Manvi) && target.contains("windows") {
        return (
            ReleaseResolution {
                availability: ReleaseAvailability::Unavailable {
                    reason:
                        "manvi has no Windows prebuilt (syscall::O_NOFOLLOW); use go install or a checkout"
                            .to_string(),
                },
                source: "platform_unsupported".to_string(),
                requires_toolchain_fallback: true,
            },
            None,
        );
    }

    let mut manifest_rejection: Option<String> = None;
    if let Some((manifest, keys)) = signed_manifest {
        let (availability, format) =
            resolve_manifest_release_inner(manifest, tool, target, installed_version, keys);
        match availability {
            ReleaseAvailability::Available { .. } => {
                return (
                    ReleaseResolution {
                        availability,
                        source: "signed_manifest".to_string(),
                        requires_toolchain_fallback: false,
                    },
                    format,
                );
            }
            ReleaseAvailability::Unavailable { reason } => {
                manifest_rejection = Some(reason);
            }
        }
    }

    let candidates = target_triple_candidates(target);
    if let Some(pin) = candidates
        .iter()
        .find_map(|cand| pinned_for(pinned, tool, cand))
    {
        if let Err(reason) = refuse_downgrade(installed_version, pin.version) {
            return (
                ReleaseResolution {
                    availability: ReleaseAvailability::Unavailable { reason },
                    source: "pinned_table".to_string(),
                    requires_toolchain_fallback: false,
                },
                None,
            );
        }
        return (
            ReleaseResolution {
                availability: ReleaseAvailability::Available {
                    asset_url: pinned_asset_url(tool, pin),
                    version: pin.version.to_string(),
                    sha256: pin.sha256.to_ascii_lowercase(),
                    asset_name: pin.asset_name.to_string(),
                },
                source: "pinned_table".to_string(),
                requires_toolchain_fallback: false,
            },
            Some(pin.format),
        );
    }

    if let Some(reason) = manifest_rejection {
        return (
            ReleaseResolution {
                availability: ReleaseAvailability::Unavailable { reason },
                source: "signed_manifest".to_string(),
                requires_toolchain_fallback: true,
            },
            None,
        );
    }

    (
        ReleaseResolution {
            availability: ReleaseAvailability::Unavailable {
                reason: format!(
                    "no verified prebuilt {} release for {target}; falling back to toolchain or local checkout install",
                    tool.as_str()
                ),
            },
            source: "fallback_toolchain".to_string(),
            requires_toolchain_fallback: true,
        },
        None,
    )
}

/// Resolves a prebuilt release by consulting an optional verified
/// `signed_manifest` first (so compatible upstream releases activate without a
/// new Waylode binary), falling back to static `pinned` entries when the
/// manifest is absent, offline, tampered, or schema-incompatible, and returning
/// a structured fallback verdict when neither yields a verified compatible
/// prebuilt.
pub fn resolve_with_fallback(
    pinned: &[PinnedRelease],
    signed_manifest: Option<(&SignedReleaseManifest, &[u8; 32])>,
    tool: ExternalTool,
    target: &str,
    installed_version: Option<&str>,
) -> ReleaseResolution {
    let manifest_with_keys = signed_manifest.map(|(m, k)| (m, std::slice::from_ref(k)));
    resolve_with_fallback_keys(pinned, manifest_with_keys, tool, target, installed_version).0
}

/// Public GitHub Release URL for `tool`'s signed sidecar manifest.
pub fn manifest_url(tool: ExternalTool) -> String {
    format!(
        "{}/releases/latest/download/{MANIFEST_ASSET_NAME}",
        repo_for(tool).trim_end_matches(".git")
    )
}

/// Path where verified manifests are cached on disk beside `tools.json`.
pub(crate) fn manifest_cache_path(tool: ExternalTool) -> Result<PathBuf, String> {
    let cfg = crate::tool_config::config_path()?;
    let base = cfg
        .parent()
        .ok_or_else(|| format!("tools.json path {} has no parent directory", cfg.display()))?;
    Ok(base
        .join("release-manifests")
        .join(format!("{}.json", tool.as_str())))
}

/// Reads a cached manifest from disk (zero network) and re-verifies its
/// Ed25519 signature and schema parity before returning it.
pub(crate) fn load_cached_manifest_with_keys(
    tool: ExternalTool,
    verifying_keys: &[[u8; 32]],
) -> Option<SignedReleaseManifest> {
    if verifying_keys.is_empty() {
        return None;
    }
    let path = manifest_cache_path(tool).ok()?;
    let bytes = fs::read(&path).ok()?;
    if bytes.len() > MANIFEST_FETCH_CAP {
        return None;
    }
    let manifest: SignedReleaseManifest = serde_json::from_slice(&bytes).ok()?;
    if manifest.tool.trim() != tool.as_str() {
        return None;
    }
    verify_sidecar_manifest_signature_any(&manifest, verifying_keys).ok()?;
    verify_schema_parity(tool, &manifest).ok()?;
    Some(manifest)
}

/// Persists `manifest` to the local cache only after verifying its Ed25519
/// signature and schema parity.
pub(crate) fn save_cached_manifest_with_keys(
    tool: ExternalTool,
    manifest: &SignedReleaseManifest,
    verifying_keys: &[[u8; 32]],
) -> Result<(), String> {
    if manifest.tool.trim() != tool.as_str() {
        return Err(format!(
            "refusing to cache manifest for '{}' under '{}'",
            manifest.tool,
            tool.as_str()
        ));
    }
    verify_sidecar_manifest_signature_any(manifest, verifying_keys)?;
    verify_schema_parity(tool, manifest)?;
    let path = manifest_cache_path(tool)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let json = serde_json::to_vec_pretty(manifest).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|e| format!("rename {}: {e}", path.display()))?;
    Ok(())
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
    table
        .iter()
        .find(|pin| pin.tool == tool.as_str() && pin.target == target)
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
    if let Err(reason) = platform_supported(tool) {
        return ReleaseAvailability::Unavailable { reason };
    }
    let target = platform_target();
    let cached = load_cached_manifest_with_keys(tool, TRUSTED_SIDECAR_MANIFEST_KEYS);
    let manifest_arg = cached.as_ref().map(|m| (m, TRUSTED_SIDECAR_MANIFEST_KEYS));
    resolve_with_fallback_keys(table, manifest_arg, tool, target, None)
        .0
        .availability
}

pub fn release_urls(tool: ExternalTool) -> ReleaseAvailability {
    release_urls_in(PINNED_RELEASES, tool)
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

/// Fetch a signed manifest over HTTPS (with redirect and size caps) and cache
/// it locally if verified, falling back to any verified cached manifest when
/// offline.
fn resolve_live_or_cached(
    tool: ExternalTool,
    installed_version: Option<&str>,
) -> (ReleaseResolution, Option<AssetFormat>) {
    if let Err(reason) = platform_supported(tool) {
        return (
            ReleaseResolution {
                availability: ReleaseAvailability::Unavailable { reason },
                source: "platform_unsupported".to_string(),
                requires_toolchain_fallback: true,
            },
            None,
        );
    }
    let target = platform_target();
    let manifest = if !TRUSTED_SIDECAR_MANIFEST_KEYS.is_empty() {
        match fetch_signed_manifest_from(&manifest_url(tool), DEFAULT_HEAD_TIMEOUT) {
            Ok(fetched) => {
                let _ =
                    save_cached_manifest_with_keys(tool, &fetched, TRUSTED_SIDECAR_MANIFEST_KEYS);
                Some(fetched)
            }
            Err(_) => load_cached_manifest_with_keys(tool, TRUSTED_SIDECAR_MANIFEST_KEYS),
        }
    } else {
        None
    };
    let manifest_arg = manifest
        .as_ref()
        .map(|m| (m, TRUSTED_SIDECAR_MANIFEST_KEYS));
    resolve_with_fallback_keys(
        PINNED_RELEASES,
        manifest_arg,
        tool,
        target,
        installed_version,
    )
}

/// Probe whether a verified release asset exists (manifest fetch + HEAD probe).
/// Soft: a network failure is "unavailable", not an install error yet.
pub fn probe_release(tool: ExternalTool) -> ReleaseAvailability {
    let (resolution, _format) = resolve_live_or_cached(tool, None);
    let ReleaseAvailability::Available {
        asset_url,
        version,
        sha256,
        asset_name,
    } = resolution.availability
    else {
        return resolution.availability;
    };
    match http_head_ok(&asset_url) {
        Ok(true) => ReleaseAvailability::Available {
            asset_url,
            version,
            sha256,
            asset_name,
        },
        Ok(false) => ReleaseAvailability::Unavailable {
            reason: format!(
                "verified release asset {asset_name} ({version}) is not published at its URL"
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

fn curl_manifest_args(url: &str, timeout: Duration) -> Vec<String> {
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

/// Fetches a [`SignedReleaseManifest`] over HTTPS with redirect and size bounds.
pub fn fetch_signed_manifest_from(
    url: &str,
    timeout: Duration,
) -> Result<SignedReleaseManifest, CommandError> {
    if !url.starts_with("https://") || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!("manifest URL '{url}' must be a clean https:// URL").into());
    }
    if timeout.is_zero() {
        return Err("manifest fetch deadline exhausted before request could start".into());
    }
    #[cfg(test)]
    NETWORK_PROBES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let curl =
        process::find_external_tool("curl").ok_or_else(|| "curl is not installed".to_string())?;
    let mut cmd = Command::new(&curl);
    cmd.args(curl_manifest_args(url, timeout));
    let run = process::run_bounded_capped(cmd, "curl manifest", timeout, None, MANIFEST_FETCH_CAP)?;
    let run = run.require_complete("curl manifest")?;
    if !run.success {
        let err = String::from_utf8_lossy(&run.stderr);
        return Err(format!(
            "manifest fetch failed (exit {}): {}",
            run.status_code,
            err.chars().take(240).collect::<String>()
        )
        .into());
    }
    if run.stdout.len() > MANIFEST_FETCH_CAP {
        return Err(format!(
            "manifest payload is {} bytes, over the {MANIFEST_FETCH_CAP} byte cap",
            run.stdout.len()
        )
        .into());
    }
    serde_json::from_slice::<SignedReleaseManifest>(&run.stdout)
        .map_err(|e| format!("invalid signed release manifest JSON: {e}").into())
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

/// Compute SHA-256 of a file via `shasum` / `sha256sum` (no new crate).
pub fn file_sha256_hex(path: &Path) -> Result<String, CommandError> {
    sha256_with(Some(path), None)
}

/// Compute SHA-256 of `bytes`, fed on stdin to the same tools as
/// [`file_sha256_hex`].
pub fn bytes_sha256_hex(bytes: &[u8]) -> Result<String, CommandError> {
    sha256_with(None, Some(bytes))
}

fn sha256_with(path: Option<&Path>, stdin: Option<&[u8]>) -> Result<String, CommandError> {
    let try_cmd = |program: &str, args: &[&str]| -> Result<String, CommandError> {
        let bin =
            process::find_external_tool(program).ok_or_else(|| format!("{program} not found"))?;
        let mut cmd = Command::new(&bin);
        cmd.args(args);
        if let Some(path) = path {
            cmd.arg(path);
        }
        let run =
            process::run_bounded_capped(cmd, program, Duration::from_secs(60), stdin, 64 * 1024)?;
        digest_from_run(run, program)
    };
    try_cmd("shasum", &["-a", "256"]).or_else(|_| try_cmd("sha256sum", &[]))
}

fn digest_from_run(run: process::BoundedRun, program: &str) -> Result<String, CommandError> {
    let run = run.require_complete(program)?;
    if !run.success {
        return Err(format!("{program} failed").into());
    }
    let out = String::from_utf8_lossy(&run.stdout);
    parse_checksum_file(&out)
        .map_err(|error| format!("{program}: {error}"))
        .map_err(CommandError::from)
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
        AssetFormat::TarGz | AssetFormat::TarXz | AssetFormat::Zip => {
            let flag = match format {
                AssetFormat::TarGz => "-xzf",
                AssetFormat::TarXz => "-xJf",
                AssetFormat::Zip => "-xf",
                AssetFormat::Raw => unreachable!(),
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

/// Download the verified prebuilt asset (from a signed manifest or static
/// fallback pin), verify its SHA-256 digest (refuse on mismatch), refuse a
/// downgrade, and install into the app bin dir.
pub fn install_prebuilt(tool: ExternalTool) -> Result<PathBuf, CommandError> {
    let dest = app_bin_dir()?.join(binary_name(tool));
    let installed = if dest.is_file() {
        super::probe_version(&dest.display().to_string(), tool)
    } else {
        None
    };

    let (resolution, format) = resolve_live_or_cached(tool, installed.as_deref());
    let ReleaseAvailability::Available {
        asset_url,
        version,
        sha256,
        asset_name,
    } = resolution.availability
    else {
        let ReleaseAvailability::Unavailable { reason } = resolution.availability else {
            unreachable!()
        };
        return Err(reason.into());
    };
    let format = format.ok_or_else(|| {
        format!(
            "resolved prebuilt {} release for {} is missing archive format",
            tool.as_str(),
            platform_target()
        )
    })?;

    refuse_downgrade(installed.as_deref(), &version)?;

    let work = app_bin_dir()?.join(format!(".download-{}", tool.as_str()));
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let archive = work.join(&asset_name);
    download_to(&asset_url, &archive)?;

    // Verify before trusting — mismatch refuses; never fall back.
    verify_checksum(&archive, &sha256)?;

    unpack_asset(&archive, format, tool, &dest)?;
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
        for (digest, incomplete) in [
            ("z".repeat(64), None),
            (
                "a".repeat(64),
                Some(crate::engine::process::Incomplete::OverCap(64)),
            ),
        ] {
            let run = crate::engine::process::BoundedRun {
                stdout: digest.into_bytes(),
                stderr: Vec::new(),
                success: true,
                status_code: 0,
                signal: None,
                incomplete,
                stderr_incomplete: None,
                cancelled: false,
            };
            assert!(super::digest_from_run(run, "fixture").is_err());
        }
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
    fn manvi_windows_is_explicitly_unavailable() {
        let urls = release_urls(ExternalTool::Manvi);
        if cfg!(windows) {
            match urls {
                ReleaseAvailability::Unavailable { reason } => {
                    assert!(reason.to_ascii_lowercase().contains("windows"), "{reason}");
                }
                ReleaseAvailability::Available { .. } => {
                    panic!("manvi must not advertise a Windows prebuilt")
                }
            }
        }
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

    fn signed_sidecar_manifest(
        signing: &ed25519_dalek::SigningKey,
        tool: &str,
        version: &str,
        devmap_store_schema: Option<i32>,
        dc_store_schema: Option<u32>,
        workbench_schema: Option<i64>,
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
                let repo = if tool == "manvi" {
                    PUBLIC_MANVI_REPO
                } else {
                    PUBLIC_DEVMAP_REPO
                };
                ManifestAssetEntry {
                    target: (*triple).to_string(),
                    asset_url: format!("{repo}/releases/download/{version}/{asset_name}"),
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
    fn signed_manifest_resolves_all_five_target_triples_with_schema_parity() {
        let signing = ed25519_dalek::SigningKey::from_bytes(&[19u8; 32]);
        let verifying = signing.verifying_key().to_bytes();

        let devmap_manifest = signed_sidecar_manifest(
            &signing,
            "devmap",
            "v0.3.0",
            Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
            Some(dc_store::SCHEMA_VERSION),
            Some(dc_store::workbench::WORKBENCH_SCHEMA),
        );
        for triple in SUPPORTED_TARGET_TRIPLES {
            let res = resolve_manifest_release(
                &devmap_manifest,
                ExternalTool::Devmap,
                triple,
                Some("0.2.5"),
                &verifying,
            );
            match res {
                ReleaseAvailability::Available {
                    asset_url,
                    version,
                    sha256,
                    asset_name,
                } => {
                    assert!(asset_url.starts_with("https://"), "{asset_url}");
                    assert_eq!(version, "v0.3.0");
                    assert_eq!(sha256, "ab".repeat(32));
                    assert!(asset_name.contains(triple), "{asset_name}");
                }
                ReleaseAvailability::Unavailable { reason } => {
                    panic!("expected {triple} to resolve, got: {reason}");
                }
            }
        }

        // Linux gnu host falls back cleanly to musl static asset.
        assert!(matches!(
            resolve_manifest_release(
                &devmap_manifest,
                ExternalTool::Devmap,
                "x86_64-unknown-linux-gnu",
                None,
                &verifying
            ),
            ReleaseAvailability::Available { .. }
        ));
    }

    #[test]
    fn signed_manifest_rejects_tampered_signature_schemas_non_https_and_downgrades() {
        let signing = ed25519_dalek::SigningKey::from_bytes(&[23u8; 32]);
        let verifying = signing.verifying_key().to_bytes();

        // Tampered asset digest invalidates Ed25519 signature.
        let mut devmap = signed_sidecar_manifest(
            &signing,
            "devmap",
            "v0.3.0",
            Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
            Some(dc_store::SCHEMA_VERSION),
            Some(dc_store::workbench::WORKBENCH_SCHEMA),
        );
        devmap.assets[0].sha256 = "cd".repeat(32);
        let tampered = resolve_manifest_release(
            &devmap,
            ExternalTool::Devmap,
            "aarch64-apple-darwin",
            None,
            &verifying,
        );
        assert!(matches!(
            tampered,
            ReleaseAvailability::Unavailable { ref reason } if reason.contains("signature")
        ));

        // Stale devmap store schema rejected.
        let stale_devmap = signed_sidecar_manifest(
            &signing,
            "devmap",
            "v0.2.3",
            Some(22),
            Some(dc_store::SCHEMA_VERSION),
            Some(dc_store::workbench::WORKBENCH_SCHEMA),
        );
        let rejected = resolve_manifest_release(
            &stale_devmap,
            ExternalTool::Devmap,
            "aarch64-apple-darwin",
            None,
            &verifying,
        );
        assert!(matches!(
            rejected,
            ReleaseAvailability::Unavailable { ref reason } if reason.contains("reader minimum")
        ));

        // Stale manvi dc_store_schema rejected.
        let stale_manvi = signed_sidecar_manifest(
            &signing,
            "manvi",
            "v0.0.5",
            None,
            Some(9),
            Some(dc_store::workbench::WORKBENCH_SCHEMA),
        );
        let rejected_manvi = resolve_manifest_release(
            &stale_manvi,
            ExternalTool::Manvi,
            "aarch64-apple-darwin",
            None,
            &verifying,
        );
        assert!(matches!(
            rejected_manvi,
            ReleaseAvailability::Unavailable { ref reason } if reason.contains("dc_store schema")
        ));

        // Mismatched or missing workbench_schema rejected.
        let wrong_wb = signed_sidecar_manifest(
            &signing,
            "manvi",
            "v0.1.0",
            None,
            Some(dc_store::SCHEMA_VERSION),
            Some(dc_store::workbench::WORKBENCH_SCHEMA + 1),
        );
        assert!(matches!(
            resolve_manifest_release(
                &wrong_wb,
                ExternalTool::Manvi,
                "aarch64-apple-darwin",
                None,
                &verifying,
            ),
            ReleaseAvailability::Unavailable { ref reason } if reason.contains("workbench_schema")
        ));
        let missing_wb = signed_sidecar_manifest(
            &signing,
            "manvi",
            "v0.1.0",
            None,
            Some(dc_store::SCHEMA_VERSION),
            None,
        );
        assert!(matches!(
            resolve_manifest_release(
                &missing_wb,
                ExternalTool::Manvi,
                "aarch64-apple-darwin",
                None,
                &verifying,
            ),
            ReleaseAvailability::Unavailable { ref reason } if reason.contains("workbench_schema")
        ));

        // Non-HTTPS URL rejected even when properly signed.
        let mut http_manifest = signed_sidecar_manifest(
            &signing,
            "devmap",
            "v0.3.0",
            Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
            None,
            None,
        );
        http_manifest.assets[0].asset_url =
            "http://example.com/devmap-v0.3.0-aarch64-apple-darwin.tar.xz".to_string();
        {
            use base64::Engine;
            use ed25519_dalek::Signer;
            let payload = canonical_sidecar_manifest_payload(&http_manifest);
            http_manifest.signature =
                base64::engine::general_purpose::STANDARD.encode(signing.sign(&payload).to_bytes());
        }
        assert!(matches!(
            resolve_manifest_release(
                &http_manifest,
                ExternalTool::Devmap,
                "aarch64-apple-darwin",
                None,
                &verifying,
            ),
            ReleaseAvailability::Unavailable { ref reason } if reason.contains("https://")
        ));

        // Downgrade relative to installed version rejected.
        let valid_devmap = signed_sidecar_manifest(
            &signing,
            "devmap",
            "v0.3.0",
            Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
            None,
            None,
        );
        assert!(matches!(
            resolve_manifest_release(
                &valid_devmap,
                ExternalTool::Devmap,
                "aarch64-apple-darwin",
                Some("devmap 0.4.0"),
                &verifying,
            ),
            ReleaseAvailability::Unavailable { ref reason } if reason.contains("downgrade")
        ));
    }

    #[test]
    fn resolve_with_fallback_prefers_valid_manifest_and_falls_back_to_pins_on_tamper() {
        let signing = ed25519_dalek::SigningKey::from_bytes(&[29u8; 32]);
        let verifying = signing.verifying_key().to_bytes();
        let manvi_manifest = signed_sidecar_manifest(
            &signing,
            "manvi",
            "v0.2.0",
            None,
            Some(dc_store::SCHEMA_VERSION),
            Some(dc_store::workbench::WORKBENCH_SCHEMA),
        );
        let static_pin = [PinnedRelease {
            tool: "manvi",
            version: "v0.1.0",
            target: "aarch64-apple-darwin",
            asset_name: "manvi-v0.1.0-darwin-arm64",
            format: AssetFormat::Raw,
            sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        }];

        // Valid signed manifest activates newer compatible release over static pin.
        let from_manifest = resolve_with_fallback(
            &static_pin,
            Some((&manvi_manifest, &verifying)),
            ExternalTool::Manvi,
            "aarch64-apple-darwin",
            None,
        );
        assert_eq!(from_manifest.source, "signed_manifest");
        assert!(!from_manifest.requires_toolchain_fallback);
        assert!(matches!(
            from_manifest.availability,
            ReleaseAvailability::Available { ref version, .. } if version == "v0.2.0"
        ));

        // Tampered manifest falls back cleanly to static PINNED_RELEASES.
        let mut tampered = manvi_manifest.clone();
        tampered.version = "v9.9.9".to_string();
        let recovered = resolve_with_fallback(
            &static_pin,
            Some((&tampered, &verifying)),
            ExternalTool::Manvi,
            "aarch64-apple-darwin",
            None,
        );
        assert_eq!(recovered.source, "pinned_table");
        assert!(!recovered.requires_toolchain_fallback);
        assert!(matches!(
            recovered.availability,
            ReleaseAvailability::Available { ref version, .. } if version == "v0.1.0"
        ));

        // Manvi remains unsupported on Windows.
        let manvi_windows = resolve_with_fallback(
            &static_pin,
            Some((&manvi_manifest, &verifying)),
            ExternalTool::Manvi,
            "x86_64-pc-windows-msvc",
            None,
        );
        assert!(manvi_windows.requires_toolchain_fallback);
        assert!(matches!(
            manvi_windows.availability,
            ReleaseAvailability::Unavailable { .. }
        ));

        // Without manifest or pin, falls back to toolchain.
        let fallback = resolve_with_fallback(
            &[],
            None,
            ExternalTool::Devmap,
            "aarch64-apple-darwin",
            None,
        );
        assert_eq!(fallback.source, "fallback_toolchain");
        assert!(fallback.requires_toolchain_fallback);
    }

    #[test]
    fn manifest_fetch_curl_enforces_https_redirect_cap_and_size_cap() {
        let args = curl_manifest_args(
            "https://github.com/bharathvbcr/DevCouncil/releases/latest/download/waylode-sidecar-manifest.json",
            Duration::from_secs(10),
        );
        assert_eq!(args.first().map(String::as_str), Some("-q"));
        let proto = args.iter().position(|a| a == "--proto").expect("--proto");
        assert_eq!(args[proto + 1], "=https");
        let redir = args
            .iter()
            .position(|a| a == "--proto-redir")
            .expect("--proto-redir");
        assert_eq!(args[redir + 1], "=https");
        let max_redirs = args
            .iter()
            .position(|a| a == "--max-redirs")
            .expect("--max-redirs");
        assert_eq!(args[max_redirs + 1], MAX_CURL_REDIRS);
        let max_size = args
            .iter()
            .position(|a| a == "--max-filesize")
            .expect("--max-filesize");
        assert_eq!(args[max_size + 1], MANIFEST_FETCH_CAP.to_string());

        let err = fetch_signed_manifest_from("http://example.com/m.json", Duration::from_secs(5))
            .unwrap_err();
        assert!(err.message().contains("https://"), "{}", err.message());
    }

    #[test]
    fn rollover_verifying_keys_accept_either_primary_or_secondary_and_reject_empty() {
        let primary = ed25519_dalek::SigningKey::from_bytes(&[31u8; 32]);
        let secondary = ed25519_dalek::SigningKey::from_bytes(&[37u8; 32]);
        let keys = [
            primary.verifying_key().to_bytes(),
            secondary.verifying_key().to_bytes(),
        ];
        let manifest = signed_sidecar_manifest(
            &secondary,
            "devmap",
            "v0.3.0",
            Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
            None,
            None,
        );
        assert!(verify_sidecar_manifest_signature_any(&manifest, &[]).is_err());
        assert!(verify_sidecar_manifest_signature_any(&manifest, &keys).is_ok());
    }
}
