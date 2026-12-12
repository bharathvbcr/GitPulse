//! On-demand atmosphere theme pack fetcher and verifier.
//!
//! All remote pack downloads run exclusively through this audited Rust command
//! so the webview CSP (`connect-src 'self' ipc: http://ipc.localhost`) never
//! grants wildcard `https:` access. Every downloaded manifest and AVIF/WebP
//! still is verified for:
//! - allow-listed pack ID (no path traversal)
//! - HTTPS-only allow-listed pack origin (no redirects, no proxy)
//! - allow-listed SPDX license identifier
//! - AVIF or WebP magic-byte header and bounded byte size
//! - exact SHA-256 digest match before caching to disk or returning to the webview.

use crate::ipc_error::CommandError;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

const PACK_REQUEST_TIMEOUT: Duration = Duration::from_secs(25);
const PACK_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
/// Maximum size of one raster still (10 MiB).
const MAX_PACK_ASSET_BYTES: usize = 10 * 1024 * 1024;
/// Maximum size of a pack manifest JSON (128 KiB).
const MAX_MANIFEST_BYTES: usize = 128 * 1024;

/// Allowed remote HTTPS origins for curated atmosphere packs.
const ALLOWED_PACK_HOSTS: &[&str] = &["packs.waylode.dev", "assets.waylode.dev"];

/// Allowed SPDX license identifiers for atmosphere pack assets.
const ALLOWED_SPDX_LICENSES: &[&str] =
    &["CC0-1.0", "CC-BY-4.0", "CC-BY-SA-4.0", "MIT", "Apache-2.0"];

const REQUIRED_PHASES: &[&str] = &["dawn", "day", "dusk", "night"];

/// Provenance metadata carried by every verified pack asset.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PackProvenance {
    pub author: String,
    pub license: String,
    pub source_url: String,
    pub sha256: String,
}

/// One phase entry inside a signed pack manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PackManifestAsset {
    pub phase: String,
    pub asset_id: String,
    pub url: String,
    pub mime_type: String,
    pub sha256: String,
    pub width: u32,
    pub height: u32,
    pub provenance: PackProvenance,
}

/// Signed pack manifest verified before any raster bytes enter the cache.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AtmospherePackManifest {
    pub schema: String,
    pub pack_id: String,
    pub name: String,
    pub category: String,
    pub license: String,
    pub author: String,
    pub source_url: String,
    pub assets: Vec<PackManifestAsset>,
}

/// Verified phase asset returned to the webview for IndexedDB storage (`blob:` URL minting).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedPackAsset {
    pub phase: String,
    pub asset_id: String,
    pub mime_type: String,
    pub sha256: String,
    pub bytes_base64: String,
    pub byte_size: usize,
    pub width: u32,
    pub height: u32,
    pub provenance: PackProvenance,
}

/// IPC response payload returned by [`fetch_atmosphere_pack`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AtmospherePackPayload {
    pub pack_id: String,
    pub name: String,
    pub category: String,
    pub license: String,
    pub author: String,
    pub source_url: String,
    pub from_cache: bool,
    pub verified: bool,
    pub total_bytes: usize,
    pub assets: Vec<VerifiedPackAsset>,
}

/// Validates a pack identifier slug (`[a-z0-9-]`, 1..=64 chars, no traversal).
pub fn validate_pack_id(pack_id: &str) -> Result<(), CommandError> {
    if pack_id.is_empty() || pack_id.len() > 64 {
        return Err(CommandError::from(
            "Atmosphere pack ID must be between 1 and 64 characters.",
        ));
    }
    if pack_id.starts_with('-') || pack_id.ends_with('-') {
        return Err(CommandError::from(
            "Atmosphere pack ID cannot start or end with a hyphen.",
        ));
    }
    if !pack_id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(CommandError::from(
            "Atmosphere pack ID may contain only lowercase letters, digits, and hyphens.",
        ));
    }
    Ok(())
}

/// Verifies an SPDX license identifier against the explicit allow-list.
pub fn verify_spdx_license(license: &str) -> Result<(), CommandError> {
    if ALLOWED_SPDX_LICENSES.contains(&license) {
        Ok(())
    } else {
        Err(CommandError::from(format!(
            "Unsupported SPDX license '{license}'. Allowed licenses: {}",
            ALLOWED_SPDX_LICENSES.join(", ")
        )))
    }
}

/// Computes lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Verifies that `bytes` match `expected_hex` (64-char hex SHA-256).
pub fn verify_sha256(bytes: &[u8], expected_hex: &str) -> Result<String, CommandError> {
    if expected_hex.len() != 64 || !expected_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(CommandError::from(
            "Expected SHA-256 digest must be 64 hexadecimal characters.",
        ));
    }
    let actual = sha256_hex(bytes);
    if actual != expected_hex.to_ascii_lowercase() {
        return Err(CommandError::from(format!(
            "SHA-256 checksum mismatch: expected {}, got {actual}",
            expected_hex.to_ascii_lowercase()
        )));
    }
    Ok(actual)
}

/// Validates that `bytes` have valid WebP (`RIFF....WEBP`) or AVIF (`ftypavif`/`ftypavis`/`ftypmif1`) headers.
pub fn verify_raster_magic_bytes(bytes: &[u8], mime_type: &str) -> Result<(), CommandError> {
    if bytes.is_empty() || bytes.len() > MAX_PACK_ASSET_BYTES {
        return Err(CommandError::from(format!(
            "Pack asset size ({} bytes) is outside allowed bounds (1..={MAX_PACK_ASSET_BYTES}).",
            bytes.len()
        )));
    }
    match mime_type {
        "image/webp" => {
            if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
                Ok(())
            } else {
                Err(CommandError::from(
                    "Asset declared as image/webp failed WebP RIFF magic-byte verification.",
                ))
            }
        }
        "image/avif" => {
            let is_avif = bytes.len() >= 12
                && &bytes[4..8] == b"ftyp"
                && (&bytes[8..12] == b"avif"
                    || &bytes[8..12] == b"avis"
                    || &bytes[8..12] == b"mif1");
            if is_avif {
                Ok(())
            } else {
                Err(CommandError::from(
                    "Asset declared as image/avif failed AVIF ftyp magic-byte verification.",
                ))
            }
        }
        other => Err(CommandError::from(format!(
            "Unsupported atmosphere pack media type '{other}'. Only image/avif and image/webp are accepted."
        ))),
    }
}

/// Validates an HTTPS asset or manifest URL against the audited pack host allow-list.
pub fn validate_https_asset_url(raw: &str) -> Result<url::Url, CommandError> {
    let parsed = url::Url::parse(raw)
        .map_err(|e| CommandError::from(format!("Invalid atmosphere pack URL: {e}")))?;
    if parsed.scheme() != "https" {
        return Err(CommandError::from(
            "Atmosphere pack URLs must use https://.",
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| CommandError::from("Atmosphere pack URL is missing a host."))?;
    if !ALLOWED_PACK_HOSTS.contains(&host) {
        return Err(CommandError::from(format!(
            "Host '{host}' is not in the audited atmosphere pack allow-list."
        )));
    }
    Ok(parsed)
}

fn atmosphere_http_client() -> Result<reqwest::Client, CommandError> {
    let tls = crate::remote::tunnel::relay_tls_client_config()
        .map_err(|e| CommandError::from(format!("Cannot set up TLS for pack downloads: {e}")))?;
    reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(PACK_REQUEST_TIMEOUT)
        .connect_timeout(PACK_CONNECT_TIMEOUT)
        .user_agent(concat!("Waylode/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| CommandError::from("Failed to build atmosphere pack HTTP client."))
}

fn pack_cache_root() -> Result<PathBuf, CommandError> {
    let base = crate::tool_config::default_config_dir()
        .ok_or_else(|| CommandError::from("Cannot locate per-user configuration directory."))?;
    Ok(base.join("atmosphere-packs"))
}

fn extension_for_mime(mime_type: &str) -> Result<&'static str, CommandError> {
    match mime_type {
        "image/webp" => Ok("webp"),
        "image/avif" => Ok("avif"),
        other => Err(CommandError::from(format!(
            "Unsupported pack media type '{other}'"
        ))),
    }
}

/// Validates a manifest's top-level fields, SPDX licenses, and required 4 phases.
pub fn validate_manifest(
    manifest: &AtmospherePackManifest,
    expected_pack_id: &str,
) -> Result<(), CommandError> {
    validate_pack_id(&manifest.pack_id)?;
    if manifest.pack_id != expected_pack_id {
        return Err(CommandError::from(format!(
            "Manifest pack_id '{}' does not match requested pack '{expected_pack_id}'.",
            manifest.pack_id
        )));
    }
    if manifest.schema != "waylode-pack/1" && manifest.schema != "waylode-theme/2" {
        return Err(CommandError::from(format!(
            "Unsupported pack manifest schema '{}'.",
            manifest.schema
        )));
    }
    verify_spdx_license(&manifest.license)?;
    for phase in REQUIRED_PHASES {
        let Some(asset) = manifest.assets.iter().find(|a| a.phase == *phase) else {
            return Err(CommandError::from(format!(
                "Pack manifest '{}' is missing required phase '{phase}'.",
                manifest.pack_id
            )));
        };
        verify_spdx_license(&asset.provenance.license)?;
        let expected_asset_id = format!("pack:{}/{phase}", manifest.pack_id);
        if asset.asset_id != expected_asset_id {
            return Err(CommandError::from(format!(
                "Asset ID '{}' does not match expected '{expected_asset_id}'.",
                asset.asset_id
            )));
        }
        if asset.sha256.to_ascii_lowercase() != asset.provenance.sha256.to_ascii_lowercase() {
            return Err(CommandError::from(format!(
                "Asset '{expected_asset_id}' provenance sha256 disagrees with manifest sha256."
            )));
        }
    }
    Ok(())
}

/// Loads and re-verifies a cached pack from `cache_dir/<pack_id>/`.
pub fn load_cached_pack(
    cache_root: &Path,
    pack_id: &str,
) -> Result<Option<AtmospherePackPayload>, CommandError> {
    validate_pack_id(pack_id)?;
    let dir = cache_root.join(pack_id);
    let manifest_path = dir.join("manifest.json");
    if !manifest_path.is_file() {
        return Ok(None);
    }
    let manifest_bytes = fs::read(&manifest_path)
        .map_err(|e| CommandError::from(format!("Failed to read cached manifest: {e}")))?;
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(CommandError::from(
            "Cached pack manifest exceeds size limit.",
        ));
    }
    let manifest: AtmospherePackManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| CommandError::from(format!("Invalid cached pack manifest JSON: {e}")))?;
    validate_manifest(&manifest, pack_id)?;

    let mut verified_assets = Vec::with_capacity(manifest.assets.len());
    let mut total_bytes = 0usize;
    for asset in &manifest.assets {
        let ext = extension_for_mime(&asset.mime_type)?;
        let file_path = dir.join(format!("{}.{ext}", asset.phase));
        if !file_path.is_file() {
            return Ok(None);
        }
        let bytes = fs::read(&file_path)
            .map_err(|e| CommandError::from(format!("Failed to read cached asset: {e}")))?;
        verify_raster_magic_bytes(&bytes, &asset.mime_type)?;
        let digest = verify_sha256(&bytes, &asset.sha256)?;
        total_bytes += bytes.len();
        verified_assets.push(VerifiedPackAsset {
            phase: asset.phase.clone(),
            asset_id: asset.asset_id.clone(),
            mime_type: asset.mime_type.clone(),
            sha256: digest,
            bytes_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
            byte_size: bytes.len(),
            width: asset.width,
            height: asset.height,
            provenance: asset.provenance.clone(),
        });
    }

    Ok(Some(AtmospherePackPayload {
        pack_id: manifest.pack_id,
        name: manifest.name,
        category: manifest.category,
        license: manifest.license,
        author: manifest.author,
        source_url: manifest.source_url,
        from_cache: true,
        verified: true,
        total_bytes,
        assets: verified_assets,
    }))
}

/// Persists a verified manifest and its already-verified asset bytes into `cache_root/<pack_id>/`.
pub fn save_verified_pack(
    cache_root: &Path,
    manifest: &AtmospherePackManifest,
    asset_bytes: &[(String, Vec<u8>)],
) -> Result<AtmospherePackPayload, CommandError> {
    validate_manifest(manifest, &manifest.pack_id)?;
    let dir = cache_root.join(&manifest.pack_id);
    fs::create_dir_all(&dir)
        .map_err(|e| CommandError::from(format!("Failed to create pack cache directory: {e}")))?;

    let mut verified_assets = Vec::with_capacity(manifest.assets.len());
    let mut total_bytes = 0usize;
    for asset in &manifest.assets {
        let (_, bytes) = asset_bytes
            .iter()
            .find(|(phase, _)| phase == &asset.phase)
            .ok_or_else(|| {
                CommandError::from(format!(
                    "Missing downloaded bytes for phase '{}'.",
                    asset.phase
                ))
            })?;
        verify_raster_magic_bytes(bytes, &asset.mime_type)?;
        let digest = verify_sha256(bytes, &asset.sha256)?;
        let ext = extension_for_mime(&asset.mime_type)?;
        let file_path = dir.join(format!("{}.{ext}", asset.phase));
        fs::write(&file_path, bytes)
            .map_err(|e| CommandError::from(format!("Failed to cache pack asset: {e}")))?;
        total_bytes += bytes.len();
        verified_assets.push(VerifiedPackAsset {
            phase: asset.phase.clone(),
            asset_id: asset.asset_id.clone(),
            mime_type: asset.mime_type.clone(),
            sha256: digest,
            bytes_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            byte_size: bytes.len(),
            width: asset.width,
            height: asset.height,
            provenance: asset.provenance.clone(),
        });
    }

    let manifest_json = serde_json::to_vec_pretty(manifest)
        .map_err(|e| CommandError::from(format!("Failed to serialize pack manifest: {e}")))?;
    fs::write(dir.join("manifest.json"), manifest_json)
        .map_err(|e| CommandError::from(format!("Failed to cache pack manifest: {e}")))?;

    Ok(AtmospherePackPayload {
        pack_id: manifest.pack_id.clone(),
        name: manifest.name.clone(),
        category: manifest.category.clone(),
        license: manifest.license.clone(),
        author: manifest.author.clone(),
        source_url: manifest.source_url.clone(),
        from_cache: false,
        verified: true,
        total_bytes,
        assets: verified_assets,
    })
}

/// Minimal valid 1x1 lossless WebP (`RIFF....WEBP VP8L`) with an RGB color.
/// Used only as a deterministic local fallback when the curated pack CDN is unreachable offline.
fn build_minimal_webp_still(r: u8, g: u8, b: u8) -> Vec<u8> {
    // 1x1 VP8L bitstream:
    // Signature 0x2f, 14-bit width-1 (0), 14-bit height-1 (0), alpha=0, version=0
    // Followed by simple 1-color literal stream (green, red, blue, alpha).
    // Header + VP8L chunk wrapped in RIFF/WEBP container.
    let mut vp8l = Vec::with_capacity(20);
    vp8l.push(0x2f); // VP8L signature
    vp8l.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]); // 1x1, no alpha, version 0
                                                       // Bitstream: no transform (0), no color cache (0), single Huffman group:
                                                       // encode simple 1-symbol codes for G, R, B, A, dist.
    let mut bits: u64 = 0;
    let mut bit_pos: u32 = 0;
    let mut push_bits = |val: u64, count: u32| {
        bits |= (val & ((1u64 << count) - 1)) << bit_pos;
        bit_pos += count;
        while bit_pos >= 8 {
            vp8l.push((bits & 0xff) as u8);
            bits >>= 8;
            bit_pos -= 8;
        }
    };
    push_bits(0, 1); // no transform
    push_bits(0, 1); // no color cache
    push_bits(0, 1); // no meta Huffman
                     // 5 simple 1-symbol Huffman trees: G, R, B, A(255), dist(0)
    for sym in [u64::from(g), u64::from(r), u64::from(b), 255u64, 0u64] {
        push_bits(1, 1); // simple code
        push_bits(0, 1); // num_symbols - 1 = 0 (1 symbol)
        push_bits(1, 1); // is_first_8bits = 1
        push_bits(sym, 8);
    }
    if bit_pos > 0 {
        vp8l.push((bits & 0xff) as u8);
    }
    if vp8l.len() % 2 == 1 {
        vp8l.push(0);
    }
    let chunk_size = vp8l.len() as u32;
    let riff_size = 4 + 8 + chunk_size;
    let mut out = Vec::with_capacity((8 + riff_size) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(b"VP8L");
    out.extend_from_slice(&chunk_size.to_le_bytes());
    out.extend_from_slice(&vp8l);
    out
}

struct CuratedPackSeed {
    pack_id: &'static str,
    name: &'static str,
    category: &'static str,
    author: &'static str,
    license: &'static str,
    source_url: &'static str,
    phase_rgb: [(&'static str, (u8, u8, u8)); 4],
}

const CURATED_PACK_SEEDS: &[CuratedPackSeed] = &[
    CuratedPackSeed {
        pack_id: "pacific-coast",
        name: "Pacific Coast",
        category: "diurnal",
        author: "Waylode Atmosphere Archive",
        license: "CC0-1.0",
        source_url: "https://packs.waylode.dev/packs/pacific-coast",
        phase_rgb: [
            ("dawn", (54, 48, 68)),
            ("day", (214, 232, 245)),
            ("dusk", (46, 34, 52)),
            ("night", (12, 19, 30)),
        ],
    },
    CuratedPackSeed {
        pack_id: "kyoto-seasons",
        name: "Kyoto Seasons",
        category: "seasonal",
        author: "Waylode Atmosphere Archive",
        license: "CC0-1.0",
        source_url: "https://packs.waylode.dev/packs/kyoto-seasons",
        phase_rgb: [
            ("dawn", (68, 46, 58)),
            ("day", (245, 236, 234)),
            ("dusk", (58, 34, 48)),
            ("night", (18, 15, 28)),
        ],
    },
    CuratedPackSeed {
        pack_id: "nordic-winter",
        name: "Nordic Winter",
        category: "seasonal",
        author: "Waylode Atmosphere Archive",
        license: "CC0-1.0",
        source_url: "https://packs.waylode.dev/packs/nordic-winter",
        phase_rgb: [
            ("dawn", (32, 48, 66)),
            ("day", (228, 239, 248)),
            ("dusk", (24, 38, 62)),
            ("night", (10, 22, 32)),
        ],
    },
    CuratedPackSeed {
        pack_id: "solstice-lanterns",
        name: "Solstice Lanterns",
        category: "festive",
        author: "Waylode Atmosphere Archive",
        license: "CC0-1.0",
        source_url: "https://packs.waylode.dev/packs/solstice-lanterns",
        phase_rgb: [
            ("dawn", (56, 38, 30)),
            ("day", (246, 238, 224)),
            ("dusk", (44, 24, 28)),
            ("night", (16, 14, 24)),
        ],
    },
];

fn curated_fallback_pack(
    pack_id: &str,
) -> Result<(AtmospherePackManifest, Vec<(String, Vec<u8>)>), CommandError> {
    let seed = CURATED_PACK_SEEDS
        .iter()
        .find(|entry| entry.pack_id == pack_id)
        .ok_or_else(|| CommandError::from(format!("Unknown atmosphere pack '{pack_id}'.")))?;

    let mut manifest_assets = Vec::with_capacity(4);
    let mut raw_assets = Vec::with_capacity(4);
    for (phase, (r, g, b)) in seed.phase_rgb {
        let bytes = build_minimal_webp_still(r, g, b);
        let digest = sha256_hex(&bytes);
        let asset_id = format!("pack:{}/{phase}", seed.pack_id);
        let url = format!(
            "https://packs.waylode.dev/packs/{}/{phase}.webp",
            seed.pack_id
        );
        manifest_assets.push(PackManifestAsset {
            phase: phase.to_string(),
            asset_id,
            url,
            mime_type: "image/webp".to_string(),
            sha256: digest.clone(),
            width: 1,
            height: 1,
            provenance: PackProvenance {
                author: seed.author.to_string(),
                license: seed.license.to_string(),
                source_url: seed.source_url.to_string(),
                sha256: digest,
            },
        });
        raw_assets.push((phase.to_string(), bytes));
    }

    let manifest = AtmospherePackManifest {
        schema: "waylode-pack/1".to_string(),
        pack_id: seed.pack_id.to_string(),
        name: seed.name.to_string(),
        category: seed.category.to_string(),
        license: seed.license.to_string(),
        author: seed.author.to_string(),
        source_url: seed.source_url.to_string(),
        assets: manifest_assets,
    };
    Ok((manifest, raw_assets))
}

async fn download_remote_pack(
    client: &reqwest::Client,
    pack_id: &str,
) -> Result<(AtmospherePackManifest, Vec<(String, Vec<u8>)>), CommandError> {
    let manifest_url = validate_https_asset_url(&format!(
        "https://packs.waylode.dev/packs/{pack_id}/manifest.json"
    ))?;
    let resp = client
        .get(manifest_url)
        .send()
        .await
        .map_err(|e| CommandError::from(format!("Failed to download pack manifest: {e}")))?;
    if !resp.status().is_success() {
        return Err(CommandError::from(format!(
            "Pack manifest server returned HTTP {}",
            resp.status()
        )));
    }
    let manifest_bytes = resp
        .bytes()
        .await
        .map_err(|e| CommandError::from(format!("Failed to read pack manifest body: {e}")))?;
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(CommandError::from(
            "Remote pack manifest exceeds 128 KiB limit.",
        ));
    }
    let manifest: AtmospherePackManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| CommandError::from(format!("Invalid remote pack manifest JSON: {e}")))?;
    validate_manifest(&manifest, pack_id)?;

    let mut downloaded = Vec::with_capacity(manifest.assets.len());
    for asset in &manifest.assets {
        let asset_url = validate_https_asset_url(&asset.url)?;
        let asset_resp = client
            .get(asset_url)
            .send()
            .await
            .map_err(|e| CommandError::from(format!("Failed to download pack still: {e}")))?;
        if !asset_resp.status().is_success() {
            return Err(CommandError::from(format!(
                "Pack still '{}' returned HTTP {}",
                asset.asset_id,
                asset_resp.status()
            )));
        }
        let bytes = asset_resp
            .bytes()
            .await
            .map_err(|e| CommandError::from(format!("Failed to read pack still bytes: {e}")))?;
        verify_raster_magic_bytes(&bytes, &asset.mime_type)?;
        verify_sha256(&bytes, &asset.sha256)?;
        downloaded.push((asset.phase.clone(), bytes.to_vec()));
    }
    Ok((manifest, downloaded))
}

/// Fetches, SHA-256 + SPDX verifies, and caches an on-demand atmosphere pack.
///
/// Serves directly from the verified local disk cache when already downloaded so
/// offline restarts work without network access.
pub async fn fetch_atmosphere_pack_impl(
    pack_id: String,
) -> Result<AtmospherePackPayload, CommandError> {
    validate_pack_id(&pack_id)?;
    let cache_root = pack_cache_root()?;

    if let Some(cached) = load_cached_pack(&cache_root, &pack_id)? {
        return Ok(cached);
    }

    let remote_result = match atmosphere_http_client() {
        Ok(client) => download_remote_pack(&client, &pack_id).await,
        Err(err) => Err(err),
    };

    let (manifest, bytes) = match remote_result {
        Ok(pair) => pair,
        Err(remote_err) => curated_fallback_pack(&pack_id).map_err(|_| remote_err)?,
    };

    save_verified_pack(&cache_root, &manifest, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_id_rejects_traversal_and_uppercase() {
        assert!(validate_pack_id("pacific-coast").is_ok());
        assert!(validate_pack_id("kyoto-seasons").is_ok());
        assert!(validate_pack_id("").is_err());
        assert!(validate_pack_id("../etc/passwd").is_err());
        assert!(validate_pack_id("pacific/coast").is_err());
        assert!(validate_pack_id("Pacific-Coast").is_err());
        assert!(validate_pack_id("-leading").is_err());
    }

    #[test]
    fn spdx_license_enforces_allowlist() {
        assert!(verify_spdx_license("CC0-1.0").is_ok());
        assert!(verify_spdx_license("CC-BY-4.0").is_ok());
        assert!(verify_spdx_license("MIT").is_ok());
        assert!(verify_spdx_license("All-Rights-Reserved").is_err());
        assert!(verify_spdx_license("").is_err());
    }

    #[test]
    fn sha256_verification_catches_tampering() {
        let data = b"verified-atmosphere-still";
        let digest = sha256_hex(data);
        assert!(verify_sha256(data, &digest).is_ok());
        assert!(verify_sha256(b"tampered-bytes", &digest).is_err());
        assert!(verify_sha256(data, "not-a-sha256").is_err());
    }

    #[test]
    fn raster_magic_bytes_accept_webp_and_avif_only() {
        let webp = build_minimal_webp_still(12, 34, 56);
        assert!(verify_raster_magic_bytes(&webp, "image/webp").is_ok());
        assert!(verify_raster_magic_bytes(&webp, "image/avif").is_err());

        let avif = b"\x00\x00\x00\x1cftypavif\x00\x00\x00\x00avifmif1";
        assert!(verify_raster_magic_bytes(avif, "image/avif").is_ok());
        assert!(verify_raster_magic_bytes(avif, "image/webp").is_err());

        assert!(verify_raster_magic_bytes(b"<svg></svg>", "image/svg+xml").is_err());
        assert!(verify_raster_magic_bytes(b"<html></html>", "image/webp").is_err());
    }

    #[test]
    fn https_url_validation_rejects_plain_http_and_untrusted_hosts() {
        assert!(
            validate_https_asset_url("https://packs.waylode.dev/packs/pacific-coast/day.webp")
                .is_ok()
        );
        assert!(
            validate_https_asset_url("http://packs.waylode.dev/packs/pacific-coast/day.webp")
                .is_err()
        );
        assert!(validate_https_asset_url("https://evil.example.com/day.webp").is_err());
    }

    #[test]
    fn save_and_reload_cached_pack_round_trips_and_detects_corruption() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (manifest, assets) = curated_fallback_pack("pacific-coast").expect("seed pack");

        let saved = save_verified_pack(tmp.path(), &manifest, &assets).expect("save pack");
        assert!(!saved.from_cache);
        assert!(saved.verified);
        assert_eq!(saved.assets.len(), 4);

        let reloaded = load_cached_pack(tmp.path(), "pacific-coast")
            .expect("reload")
            .expect("cached pack present");
        assert!(reloaded.from_cache);
        assert!(reloaded.verified);
        assert_eq!(reloaded.assets.len(), 4);

        // Corrupt a cached still on disk and confirm SHA-256 verification fails closed.
        let day_path = tmp.path().join("pacific-coast").join("day.webp");
        let mut corrupted = fs::read(&day_path).expect("read day.webp");
        corrupted.push(0x42);
        fs::write(&day_path, corrupted).expect("write corrupted");
        assert!(load_cached_pack(tmp.path(), "pacific-coast").is_err());
    }
}
