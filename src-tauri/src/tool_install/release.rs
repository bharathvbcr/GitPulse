//! Prebuilt release install rung: download, verify checksum, install.
//!
//! A checksum mismatch is a **refusal** — never a fallback to running the
//! binary anyway. What may be installed is decided in this repository, not by
//! the server: [`pinned_releases`] names the exact version, asset and SHA-256
//! of each prebuilt. A `releases/latest` redirect or a `.sha256` file served
//! beside the archive proves nothing (whoever can replace the archive can
//! replace its checksum), so neither is consulted. A platform with no pin is
//! unavailable with a reason, and the source installs remain.

use super::{ExternalTool, PUBLIC_DEVMAP_REPO, PUBLIC_MANVI_REPO};
use crate::engine::process;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
#[cfg(test)]
use std::fs::File;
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
        /// Expected SHA-256 of the archive, from [`pinned_releases`].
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

/// How a pinned release asset is packaged. Declared by the pin, never guessed
/// from the file name or the bytes: the digest vouches for the asset, and the
/// pin vouches for what it is.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AssetFormat {
    /// `.tar.gz`, unpacked with `tar -xzf`; the binary is found inside.
    TarGz,
    /// `.tar.xz`, unpacked with `tar -xJf`; the binary is found inside.
    TarXz,
    /// The executable itself (Manvi publishes these): copied, not extracted.
    Raw,
}

/// Store schema compatibility metadata recorded for a pinned prebuilt release.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct PinSchemaMetadata {
    /// `devmap-store` schema version written by a pinned `devmap` release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devmap_store_schema: Option<i32>,
    /// `dc-store` schema version linked by a pinned `manvi` release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dc_store_schema: Option<u32>,
}

/// One prebuilt this build of GitPulse will install: a release tag, the asset
/// in it for one target, that asset's SHA-256, and its store schema metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PinnedRelease {
    pub tool: String,
    /// Release tag, `vMAJOR.MINOR.PATCH`.
    pub version: String,
    pub target: String,
    pub asset_name: String,
    pub format: AssetFormat,
    /// 64 lowercase hex characters.
    pub sha256: String,
    #[serde(default)]
    pub schema: PinSchemaMetadata,
}

/// Vendored store schema floors recorded in `release_pins.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RequiredSchemas {
    pub devmap_min_reader_schema: i32,
    pub dc_store_schema: u32,
}

/// Checked-in schema-gated release pin manifest (`release_pins.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleasePinManifest {
    pub schema_version: u32,
    pub required_schemas: RequiredSchemas,
    pub pins: Vec<PinnedRelease>,
}

const RELEASE_PINS_MANIFEST_JSON: &str = include_str!("release_pins.json");

static PINNED_RELEASES_CACHE: OnceLock<Vec<PinnedRelease>> = OnceLock::new();

/// Parse a release pin manifest JSON document.
pub fn parse_pin_manifest(json: &str) -> Result<ReleasePinManifest, String> {
    let manifest: ReleasePinManifest =
        serde_json::from_str(json).map_err(|e| format!("invalid release pin manifest: {e}"))?;
    if manifest.schema_version != 1 {
        return Err(format!(
            "unsupported release pin manifest schema_version {}",
            manifest.schema_version
        ));
    }
    Ok(manifest)
}

/// The checked-in prebuilt pins loaded from `release_pins.json`.
///
/// Entries are populated by `scripts/verify-release-pins.mjs --write` once a
/// published `devmap` or `manvi` release satisfies the vendored store schemas.
/// Every entry is still gated at runtime by [`validate_pin_schema`] and
/// [`validate_pin_digest`] before [`release_urls`] advertises it.
pub fn pinned_releases() -> &'static [PinnedRelease] {
    PINNED_RELEASES_CACHE
        .get_or_init(|| match parse_pin_manifest(RELEASE_PINS_MANIFEST_JSON) {
            Ok(manifest) => manifest.pins,
            Err(_) => Vec::new(),
        })
        .as_slice()
}

/// Validate that a pin's SHA-256 digest is 64 ASCII hex characters and return
/// its normalized lowercase form.
pub fn validate_pin_digest(sha256: &str) -> Result<String, String> {
    let normalized = sha256.trim().to_ascii_lowercase();
    if normalized.len() != 64 || !normalized.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "pinned release sha256 is not a 64-char hex digest: {sha256:?}"
        ));
    }
    Ok(normalized)
}

/// Validate that a pinned release meets this build's vendored store schema
/// requirements (`devmap_store::schema::MIN_READER_SCHEMA_VERSION` for
/// `devmap` and `dc_store::SCHEMA_VERSION` for `manvi`).
pub fn validate_pin_schema(pin: &PinnedRelease) -> Result<(), String> {
    match pin.tool.as_str() {
        "devmap" => {
            let min_required = devmap_store::schema::MIN_READER_SCHEMA_VERSION;
            match pin.schema.devmap_store_schema {
                Some(schema) if schema >= min_required => Ok(()),
                Some(schema) => Err(format!(
                    "pinned devmap {} writes store schema {schema}, below this build's reader minimum {min_required}",
                    pin.version
                )),
                None => Err(format!(
                    "pinned devmap {} is missing devmap_store_schema metadata (requires >= {min_required})",
                    pin.version
                )),
            }
        }
        "manvi" => {
            let required = dc_store::SCHEMA_VERSION;
            match pin.schema.dc_store_schema {
                Some(schema) if schema >= required => Ok(()),
                Some(schema) => Err(format!(
                    "pinned manvi {} links dc-store schema {schema}, behind this build's dc-store schema {required}",
                    pin.version
                )),
                None => Err(format!(
                    "pinned manvi {} is missing dc_store_schema metadata (requires >= {required})",
                    pin.version
                )),
            }
        }
        other => Err(format!("unknown pinned tool {other:?}")),
    }
}

/// Validate every entry in a pin table for schema compatibility, well-formed
/// versions and digests, unique `(tool, target)` pairs, and platform rules.
pub fn validate_pin_table(table: &[PinnedRelease]) -> Result<(), String> {
    let mut seen = HashSet::new();
    for pin in table {
        if pin.tool != "devmap" && pin.tool != "manvi" {
            return Err(format!("unknown pinned tool {:?}", pin.tool));
        }
        if !seen.insert((pin.tool.as_str(), pin.target.as_str())) {
            return Err(format!(
                "duplicate pin for tool={} target={}",
                pin.tool, pin.target
            ));
        }
        if !pin.version.starts_with('v') || version_triple(&pin.version).is_none() {
            return Err(format!(
                "pinned version {:?} for {} is not vMAJOR.MINOR.PATCH",
                pin.version, pin.tool
            ));
        }
        if pin.asset_name.trim().is_empty() {
            return Err(format!(
                "pinned {} {} for {} has an empty asset_name",
                pin.tool, pin.version, pin.target
            ));
        }
        if pin.tool == "manvi" && pin.target.contains("windows") {
            return Err(format!(
                "manvi has no Windows prebuilt; refusing pin for target {}",
                pin.target
            ));
        }
        validate_pin_digest(&pin.sha256)?;
        validate_pin_schema(pin)?;
    }
    Ok(())
}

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
    match pinned_for(table, tool, target) {
        Some(pin) => {
            if let Err(reason) = validate_pin_schema(pin) {
                return ReleaseAvailability::Unavailable { reason };
            }
            let sha256 = match validate_pin_digest(&pin.sha256) {
                Ok(digest) => digest,
                Err(reason) => return ReleaseAvailability::Unavailable { reason },
            };
            ReleaseAvailability::Available {
                asset_url: pinned_asset_url(tool, pin),
                version: pin.version.clone(),
                sha256,
                asset_name: pin.asset_name.clone(),
            }
        }
        None => ReleaseAvailability::Unavailable {
            reason: format!(
                "no compatible prebuilt {} release pinned for {target}; Waylode installs only \
                 checksum-verified releases matching its store schema",
                tool.as_str()
            ),
        },
    }
}

pub fn release_urls(tool: ExternalTool) -> ReleaseAvailability {
    release_urls_in(pinned_releases(), tool)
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

/// Probe whether a release asset exists (HEAD / lightweight GET). Soft: a
/// network failure is "unavailable", not an install error yet.
pub fn probe_release(tool: ExternalTool) -> ReleaseAvailability {
    let urls = release_urls(tool);
    let ReleaseAvailability::Available {
        asset_url,
        version,
        sha256,
        asset_name,
    } = urls
    else {
        return urls;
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
                "pinned release asset {asset_name} ({version}) is not published at its URL"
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

/// Download the pinned asset, verify it against the digest recorded in this
/// repository (refuse on mismatch), refuse a downgrade, install into the app
/// bin dir.
pub fn install_prebuilt(tool: ExternalTool) -> Result<PathBuf, CommandError> {
    let availability = probe_release(tool);
    let ReleaseAvailability::Available {
        asset_url,
        version,
        sha256,
        asset_name,
    } = availability
    else {
        let ReleaseAvailability::Unavailable { reason } = availability else {
            unreachable!()
        };
        return Err(reason.into());
    };

    let dest = app_bin_dir()?.join(binary_name(tool));
    if dest.is_file() {
        let installed = super::probe_version(&dest.display().to_string(), tool);
        refuse_downgrade(installed.as_deref(), &version)?;
    }

    let work = app_bin_dir()?.join(format!(".download-{}", tool.as_str()));
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let archive = work.join(&asset_name);
    download_to(&asset_url, &archive)?;

    // Verify before trusting — mismatch refuses; never fall back.
    verify_checksum(&archive, &sha256)?;

    let format = pinned_for(pinned_releases(), tool, platform_target())
        .map(|pin| pin.format)
        .ok_or_else(|| {
            format!(
                "no pinned {} release for {}",
                tool.as_str(),
                platform_target()
            )
        })?;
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

    fn sample_devmap_pin(target: &str, schema: i32, sha256: &str) -> PinnedRelease {
        PinnedRelease {
            tool: "devmap".to_string(),
            version: "v0.2.5".to_string(),
            target: target.to_string(),
            asset_name: format!("devmap-cli-{target}.tar.xz"),
            format: AssetFormat::TarXz,
            sha256: sha256.to_string(),
            schema: PinSchemaMetadata {
                devmap_store_schema: Some(schema),
                dc_store_schema: None,
            },
        }
    }

    fn sample_manvi_pin(target: &str, dc_schema: u32, sha256: &str) -> PinnedRelease {
        PinnedRelease {
            tool: "manvi".to_string(),
            version: "v0.0.6".to_string(),
            target: target.to_string(),
            asset_name: format!("manvi-v0.0.6-{target}"),
            format: AssetFormat::Raw,
            sha256: sha256.to_string(),
            schema: PinSchemaMetadata {
                devmap_store_schema: None,
                dc_store_schema: Some(dc_schema),
            },
        }
    }

    #[test]
    fn a_pinned_release_downloads_a_tag_and_carries_its_own_digest() {
        let digest = "AB".repeat(32);
        let table = [sample_devmap_pin(
            platform_target(),
            devmap_store::schema::MIN_READER_SCHEMA_VERSION,
            &digest,
        )];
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
            asset_url.contains("/releases/download/v0.2.5/"),
            "{asset_url}"
        );
        assert!(!asset_url.contains("latest"), "{asset_url}");
        assert_eq!(version, "v0.2.5");
        assert_eq!(sha256, "ab".repeat(32));
        // Another tool on the same target has no pin.
        assert!(matches!(
            release_urls_in(&table, ExternalTool::Manvi),
            ReleaseAvailability::Unavailable { .. }
        ));
    }

    #[test]
    fn every_shipped_pin_is_well_formed() {
        validate_pin_table(pinned_releases()).expect("shipped release pins must be valid");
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

    #[test]
    fn checked_in_pin_manifest_parses_and_matches_vendored_schemas() {
        let manifest =
            parse_pin_manifest(RELEASE_PINS_MANIFEST_JSON).expect("manifest JSON must parse");
        assert_eq!(manifest.schema_version, 1);
        assert_eq!(
            manifest.required_schemas.devmap_min_reader_schema,
            devmap_store::schema::MIN_READER_SCHEMA_VERSION,
            "release_pins.json required devmap_min_reader_schema drifted from vendored devmap-store"
        );
        assert_eq!(
            manifest.required_schemas.dc_store_schema,
            dc_store::SCHEMA_VERSION,
            "release_pins.json required dc_store_schema drifted from vendored dc-store"
        );
        validate_pin_table(&manifest.pins).expect("checked-in pins must satisfy contract");
    }

    #[test]
    fn validate_pin_table_accepts_schema_compatible_non_empty_pins() {
        let digest = "0123456789abcdef".repeat(4);
        let table = vec![
            sample_devmap_pin(
                "aarch64-apple-darwin",
                devmap_store::schema::MIN_READER_SCHEMA_VERSION,
                &digest,
            ),
            sample_devmap_pin(
                "x86_64-unknown-linux-gnu",
                devmap_store::schema::CURRENT_SCHEMA_VERSION,
                &digest,
            ),
            sample_manvi_pin("aarch64-apple-darwin", dc_store::SCHEMA_VERSION, &digest),
            sample_manvi_pin(
                "x86_64-unknown-linux-gnu",
                dc_store::SCHEMA_VERSION,
                &digest,
            ),
        ];
        validate_pin_table(&table).expect("compatible pins with unique (tool, target) must pass");
    }

    #[test]
    fn validate_pin_table_rejects_schema_drift_bad_digests_duplicates_and_windows_manvi() {
        let good_digest = "a".repeat(64);
        let devmap_min = devmap_store::schema::MIN_READER_SCHEMA_VERSION;
        let dc_min = dc_store::SCHEMA_VERSION;

        // Lagging devmap store schema (e.g. v0.2.3 schema 22 < MIN_READER_SCHEMA_VERSION).
        let stale_devmap = vec![sample_devmap_pin(
            "x86_64-unknown-linux-gnu",
            devmap_min - 1,
            &good_digest,
        )];
        let err = validate_pin_table(&stale_devmap).unwrap_err();
        assert!(err.contains("reader minimum"), "{err}");

        // Lagging manvi dc-store schema (e.g. v0.0.5 schema 9 < dc_store::SCHEMA_VERSION).
        let stale_manvi = vec![sample_manvi_pin(
            "x86_64-unknown-linux-gnu",
            dc_min - 1,
            &good_digest,
        )];
        let err = validate_pin_table(&stale_manvi).unwrap_err();
        assert!(err.contains("dc-store schema"), "{err}");

        // Bad SHA-256 digest (not 64 hex chars).
        let bad_digest = vec![sample_devmap_pin(
            "x86_64-unknown-linux-gnu",
            devmap_min,
            "not-a-digest",
        )];
        let err = validate_pin_table(&bad_digest).unwrap_err();
        assert!(err.contains("64-char hex"), "{err}");

        // Duplicate (tool, target) pair.
        let dup = vec![
            sample_devmap_pin("x86_64-unknown-linux-gnu", devmap_min, &good_digest),
            sample_devmap_pin("x86_64-unknown-linux-gnu", devmap_min, &good_digest),
        ];
        let err = validate_pin_table(&dup).unwrap_err();
        assert!(err.contains("duplicate"), "{err}");

        // Manvi Windows target is never allowed.
        let win_manvi = vec![sample_manvi_pin(
            "x86_64-pc-windows-msvc",
            dc_min,
            &good_digest,
        )];
        let err = validate_pin_table(&win_manvi).unwrap_err();
        assert!(err.contains("Windows"), "{err}");
    }

    #[test]
    fn release_urls_in_refuses_schema_incompatible_pins() {
        if platform_supported(ExternalTool::Devmap).is_err() {
            return;
        }
        let digest = "f".repeat(64);
        let stale = [sample_devmap_pin(
            platform_target(),
            devmap_store::schema::MIN_READER_SCHEMA_VERSION - 1,
            &digest,
        )];
        match release_urls_in(&stale, ExternalTool::Devmap) {
            ReleaseAvailability::Unavailable { reason } => {
                assert!(reason.contains("reader minimum"), "{reason}");
            }
            ReleaseAvailability::Available { .. } => {
                panic!("schema-incompatible devmap pin must not be advertised as available");
            }
        }

        if platform_supported(ExternalTool::Manvi).is_ok() {
            let stale_manvi = [sample_manvi_pin(
                platform_target(),
                dc_store::SCHEMA_VERSION - 1,
                &digest,
            )];
            match release_urls_in(&stale_manvi, ExternalTool::Manvi) {
                ReleaseAvailability::Unavailable { reason } => {
                    assert!(reason.contains("dc-store schema"), "{reason}");
                }
                ReleaseAvailability::Available { .. } => {
                    panic!("schema-incompatible manvi pin must not be advertised as available");
                }
            }
        }
    }
}
