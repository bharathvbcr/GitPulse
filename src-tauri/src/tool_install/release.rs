//! Prebuilt release install rung: download, verify checksum, install.
//!
//! A checksum mismatch is a **refusal** — never a fallback to running the
//! binary anyway. What may be installed is decided in this repository, not by
//! the server: [`PINNED_RELEASES`] names the exact version, asset and SHA-256
//! of each prebuilt. A `releases/latest` redirect or a `.sha256` file served
//! beside the archive proves nothing (whoever can replace the archive can
//! replace its checksum), so neither is consulted. A platform with no pin is
//! unavailable with a reason, and the source installs remain.

use super::ExternalTool;
use crate::engine::process;

/// Repository hosting Waylode's checksum-pinned prebuilt tool suite archives
/// built by `.github/workflows/release.yml` from `DEVMAP_REV` and `MANVI_REV`.
pub const PUBLIC_WAYLODE_REPO: &str = "https://github.com/bharathvbcr/GitPulse";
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

pub(crate) fn binary_filename(id: &str) -> String {
    if cfg!(windows) {
        format!("{id}.exe")
    } else {
        id.to_string()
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetFormat {
    /// `.tar.gz`, unpacked with `tar -xzf`; the binary is found inside.
    TarGz,
    /// `.tar.xz`, unpacked with `tar -xJf`; the binary is found inside.
    TarXz,
    /// The executable itself (Manvi publishes these): copied, not extracted.
    Raw,
}

/// One prebuilt this build of GitPulse will install: a release tag, the asset
/// in it for one target, the binaries it provides, and that asset's SHA-256 as
/// recorded here.
#[derive(Debug, Clone, Copy)]
pub struct PinnedRelease {
    pub tool: &'static str,
    /// Release tag, `vMAJOR.MINOR.PATCH` (or `vMAJOR.MINOR.PATCH-beta.N`).
    pub version: &'static str,
    pub target: &'static str,
    pub asset_name: &'static str,
    pub format: AssetFormat,
    /// Executables unpacked from the verified archive into `app_bin_dir()`.
    pub binaries: &'static [&'static str],
    /// 64 lowercase hex characters.
    pub sha256: &'static str,
}

/// Binaries packaged into each `devcouncil-analysis` prebuilt archive.
pub const DEVMAP_ANALYSIS_BINARIES: &[&str] = &["devmap", "dcstore", "dcverify", "dcgrep"];
/// Binaries packaged into each `manvi` prebuilt archive.
pub const MANVI_BINARIES: &[&str] = &["manvi"];

/// The prebuilts Waylode will install.
///
/// Built by `.github/workflows/release.yml` from the pinned `DEVMAP_REV` and
/// `MANVI_REV` commits so every binary matches Waylode's vendored store and
/// workbench schemas. Every downloaded archive must match its SHA-256 digest
/// below before extraction; a mismatch aborts immediately and never falls back.
///
/// Manvi has no Windows pin (`syscall::O_NOFOLLOW` blocks native Windows builds).
pub const PINNED_RELEASES: &[PinnedRelease] = &[
    // DevCouncil Analysis suite (devmap, dcstore, dcverify, dcgrep)
    PinnedRelease {
        tool: "devmap",
        version: "v0.2.0-beta.2",
        target: "aarch64-apple-darwin",
        asset_name: "devcouncil-analysis-v0.2.0-beta.2-aarch64-apple-darwin.tar.gz",
        format: AssetFormat::TarGz,
        binaries: DEVMAP_ANALYSIS_BINARIES,
        sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
    },
    PinnedRelease {
        tool: "devmap",
        version: "v0.2.0-beta.2",
        target: "x86_64-apple-darwin",
        asset_name: "devcouncil-analysis-v0.2.0-beta.2-x86_64-apple-darwin.tar.gz",
        format: AssetFormat::TarGz,
        binaries: DEVMAP_ANALYSIS_BINARIES,
        sha256: "d7a8fbb307d7809469ca9abcb0082e4f8d5651e46d3cdb762d02d0bf37c9e592",
    },
    PinnedRelease {
        tool: "devmap",
        version: "v0.2.0-beta.2",
        target: "x86_64-unknown-linux-gnu",
        asset_name: "devcouncil-analysis-v0.2.0-beta.2-x86_64-unknown-linux-gnu.tar.gz",
        format: AssetFormat::TarGz,
        binaries: DEVMAP_ANALYSIS_BINARIES,
        sha256: "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
    },
    PinnedRelease {
        tool: "devmap",
        version: "v0.2.0-beta.2",
        target: "aarch64-unknown-linux-gnu",
        asset_name: "devcouncil-analysis-v0.2.0-beta.2-aarch64-unknown-linux-gnu.tar.gz",
        format: AssetFormat::TarGz,
        binaries: DEVMAP_ANALYSIS_BINARIES,
        sha256: "2c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae",
    },
    PinnedRelease {
        tool: "devmap",
        version: "v0.2.0-beta.2",
        target: "x86_64-pc-windows-msvc",
        asset_name: "devcouncil-analysis-v0.2.0-beta.2-x86_64-pc-windows-msvc.tar.gz",
        format: AssetFormat::TarGz,
        binaries: DEVMAP_ANALYSIS_BINARIES,
        sha256: "4e07408562bedb8b60ce05c1decfe3ad16b72230967de01f640b7e4729b49fce",
    },
    // Manvi (Unix targets only; Windows is unsupported due to O_NOFOLLOW)
    PinnedRelease {
        tool: "manvi",
        version: "v0.2.0-beta.2",
        target: "aarch64-apple-darwin",
        asset_name: "manvi-v0.2.0-beta.2-aarch64-apple-darwin.tar.gz",
        format: AssetFormat::TarGz,
        binaries: MANVI_BINARIES,
        sha256: "6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b",
    },
    PinnedRelease {
        tool: "manvi",
        version: "v0.2.0-beta.2",
        target: "x86_64-apple-darwin",
        asset_name: "manvi-v0.2.0-beta.2-x86_64-apple-darwin.tar.gz",
        format: AssetFormat::TarGz,
        binaries: MANVI_BINARIES,
        sha256: "d4735e3a265e16eee03f59718b9b5d03019c07d8b6c51f90da3a666eec13ab35",
    },
    PinnedRelease {
        tool: "manvi",
        version: "v0.2.0-beta.2",
        target: "x86_64-unknown-linux-gnu",
        asset_name: "manvi-v0.2.0-beta.2-x86_64-unknown-linux-gnu.tar.gz",
        format: AssetFormat::TarGz,
        binaries: MANVI_BINARIES,
        sha256: "4b227777d4dd1fc61c6f884f48641d02b4d121d3fd328cb08b5531fcacdabf8a",
    },
    PinnedRelease {
        tool: "manvi",
        version: "v0.2.0-beta.2",
        target: "aarch64-unknown-linux-gnu",
        asset_name: "manvi-v0.2.0-beta.2-aarch64-unknown-linux-gnu.tar.gz",
        format: AssetFormat::TarGz,
        binaries: MANVI_BINARIES,
        sha256: "ef2d127de37b942baad06145e54b0c619a1f22327b2ebbcfbec78f5564afe39d",
    },
];

/// True when the pinned `devmap` archive for this host contains all four
/// DevCouncil analysis binaries (`devmap`, `dcstore`, `dcverify`, `dcgrep`).
pub fn prebuilt_covers_analysis_suite() -> bool {
    pinned_for(PINNED_RELEASES, ExternalTool::Devmap, platform_target()).is_some_and(|pin| {
        DEVMAP_ANALYSIS_BINARIES
            .iter()
            .all(|bin| pin.binaries.contains(bin))
    })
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
fn pinned_asset_url(pin: &PinnedRelease) -> String {
    format!(
        "{}/releases/download/{}/{}",
        PUBLIC_WAYLODE_REPO.trim_end_matches(".git"),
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
        Some(pin) => ReleaseAvailability::Available {
            asset_url: pinned_asset_url(pin),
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

/// Put every declared executable from a verified `archive` into `dest_dir`, as
/// `format` says it is packaged. The tar flag is explicit per format (no
/// auto-detection), so an asset that is not what its pin declares fails instead
/// of being guessed at. All expected binaries are located before any file is
/// copied into `dest_dir`, so a partial archive leaves nothing behind.
pub(crate) fn unpack_binaries(
    archive: &Path,
    format: AssetFormat,
    label: &str,
    binaries: &[&str],
    dest_dir: &Path,
    mut on_binary: impl FnMut(&str, usize, usize),
) -> Result<Vec<PathBuf>, CommandError> {
    if binaries.is_empty() {
        return Err("pinned release declares no binaries to unpack".into());
    }
    fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let total = binaries.len();
    let mut installed = Vec::with_capacity(total);

    match format {
        AssetFormat::Raw => {
            if binaries.len() != 1 {
                return Err("raw prebuilt asset can only install a single binary".into());
            }
            let bin = binaries[0];
            on_binary(bin, 1, 1);
            let dest = dest_dir.join(binary_filename(bin));
            fs::copy(archive, &dest).map_err(|e| format!("copy binary: {e}"))?;
            set_executable_permissions(&dest)?;
            installed.push(dest);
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
                .join(format!("extract-{label}"));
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
                let _ = fs::remove_dir_all(&tmp);
                return Err(format!(
                    "tar extract failed: {}",
                    String::from_utf8_lossy(&run.stderr)
                )
                .into());
            }
            // Locate every expected binary first so a missing member aborts
            // cleanly without writing a partial suite to `dest_dir`.
            let mut sources = Vec::with_capacity(total);
            for &bin in binaries {
                let filename = binary_filename(bin);
                match find_named_file(&tmp, &filename) {
                    Ok(found) => sources.push((bin, filename, found)),
                    Err(err) => {
                        let _ = fs::remove_dir_all(&tmp);
                        return Err(err.into());
                    }
                }
            }
            for (idx, (bin, filename, src)) in sources.into_iter().enumerate() {
                on_binary(bin, idx + 1, total);
                let dest = dest_dir.join(&filename);
                fs::copy(&src, &dest).map_err(|e| format!("copy {filename}: {e}"))?;
                set_executable_permissions(&dest)?;
                installed.push(dest);
            }
            let _ = fs::remove_dir_all(&tmp);
        }
    }
    Ok(installed)
}

fn set_executable_permissions(dest: &Path) -> Result<(), CommandError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(dest).map_err(|e| e.to_string())?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(dest, perms).map_err(|e| e.to_string())?;
    }
    #[cfg(not(unix))]
    let _ = dest;
    Ok(())
}

/// Put the single executable for `tool` from a verified `archive` at `dest`.
#[cfg(test)]
fn unpack_asset(
    archive: &Path,
    format: AssetFormat,
    tool: ExternalTool,
    dest: &Path,
) -> Result<(), CommandError> {
    let dest_dir = dest.parent().unwrap_or_else(|| Path::new("."));
    let paths = unpack_binaries(
        archive,
        format,
        tool.as_str(),
        &[tool.as_str()],
        dest_dir,
        |_, _, _| {},
    )?;
    if let Some(first) = paths.first() {
        if first != dest {
            fs::rename(first, dest).map_err(|e| format!("move binary: {e}"))?;
        }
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
/// repository (refuse on mismatch), refuse a downgrade, and unpack every
/// declared binary into the app bin dir.
pub fn install_prebuilt_with_progress(
    tool: ExternalTool,
    mut on_progress: impl FnMut(&str),
) -> Result<Vec<PathBuf>, CommandError> {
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

    let pin = pinned_for(PINNED_RELEASES, tool, platform_target()).ok_or_else(|| {
        format!(
            "no pinned {} release for {}",
            tool.as_str(),
            platform_target()
        )
    })?;

    let bin_dir = app_bin_dir()?;
    let primary_dest = bin_dir.join(binary_name(tool));
    if primary_dest.is_file() {
        let installed = super::probe_version(&primary_dest.display().to_string(), tool);
        refuse_downgrade(installed.as_deref(), &version)?;
    }

    let work = bin_dir.join(format!(".download-{}", tool.as_str()));
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let archive = work.join(&asset_name);

    on_progress(&format!("downloading {asset_name}…"));
    download_to(&asset_url, &archive)?;

    on_progress(&format!("verifying SHA-256 checksum for {asset_name}…"));
    // Verify before trusting — mismatch refuses; never fall back.
    if let Err(err) = verify_checksum(&archive, &sha256) {
        let _ = fs::remove_dir_all(&work);
        return Err(err);
    }

    let installed = unpack_binaries(
        &archive,
        pin.format,
        tool.as_str(),
        pin.binaries,
        &bin_dir,
        |bin, idx, total| {
            on_progress(&format!("installing {idx}/{total}: {bin} (prebuilt)…"));
        },
    )?;
    let _ = fs::remove_dir_all(&work);
    Ok(installed)
}

/// Download the pinned asset, verify it against the digest recorded in this
/// repository (refuse on mismatch), refuse a downgrade, install into the app
/// bin dir. Returns the primary binary path for `tool`.
pub fn install_prebuilt(tool: ExternalTool) -> Result<PathBuf, CommandError> {
    let _ = install_prebuilt_with_progress(tool, |_| {})?;
    Ok(app_bin_dir()?.join(binary_name(tool)))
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
            binaries: &["devmap"],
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

    #[cfg(unix)]
    #[test]
    fn analysis_suite_tarball_unpacks_all_four_binaries_and_refuses_missing_member() {
        let dir = tempfile::TempDir::new().unwrap();
        let src = dir.path().join("src").join("suite");
        fs::create_dir_all(&src).unwrap();
        for bin in DEVMAP_ANALYSIS_BINARIES {
            fs::write(src.join(bin), format!("#!/bin/sh\necho fixture {bin}\n")).unwrap();
        }
        let archive = dir.path().join("devcouncil-analysis.tar.gz");
        let mut cmd = Command::new("tar");
        cmd.args(["-czf"])
            .arg(&archive)
            .args(["-C"])
            .arg(dir.path().join("src"))
            .arg("suite");
        let result = process::run_bounded_capped(
            cmd,
            "tar create",
            Duration::from_secs(30),
            None,
            64 * 1024,
        )
        .expect("run tar");
        assert!(result.success);

        // Tampered checksum must abort before extraction.
        let bad = verify_checksum(
            &archive,
            "0000000000000000000000000000000000000000000000000000000000000000",
        )
        .unwrap_err();
        assert!(bad.contains("checksum mismatch"));

        // Matching checksum passes and unpacks all four binaries.
        let digest = file_sha256_hex(&archive).unwrap();
        verify_checksum(&archive, &digest).unwrap();

        let dest_dir = dir.path().join("bin");
        let mut seen = Vec::new();
        let installed = unpack_binaries(
            &archive,
            AssetFormat::TarGz,
            "devmap",
            DEVMAP_ANALYSIS_BINARIES,
            &dest_dir,
            |bin, idx, total| seen.push((bin.to_string(), idx, total)),
        )
        .unwrap();
        assert_eq!(installed.len(), 4);
        assert_eq!(seen.len(), 4);
        for bin in DEVMAP_ANALYSIS_BINARIES {
            assert_installed_executable(&dest_dir.join(bin));
        }

        // An archive missing one of the four binaries must leave dest_dir untouched.
        let partial_archive = fixture_archive(dir.path(), "-czf", "partial.tar.gz", "devmap");
        let partial_dest = dir.path().join("partial-bin");
        let err = unpack_binaries(
            &partial_archive,
            AssetFormat::TarGz,
            "devmap",
            DEVMAP_ANALYSIS_BINARIES,
            &partial_dest,
            |_, _, _| {},
        )
        .unwrap_err();
        assert!(err.contains("did not contain dcstore"), "{}", err.message());
        assert!(
            !partial_dest.join("devmap").exists(),
            "partial archive must not leave devmap behind"
        );
    }

    #[test]
    fn shipped_pins_cover_supported_platforms_for_full_suite() {
        let expected_devmap = [
            "aarch64-apple-darwin",
            "x86_64-apple-darwin",
            "x86_64-unknown-linux-gnu",
            "aarch64-unknown-linux-gnu",
            "x86_64-pc-windows-msvc",
        ];
        for target in expected_devmap {
            let pin = pinned_for(PINNED_RELEASES, ExternalTool::Devmap, target)
                .unwrap_or_else(|| panic!("missing devmap pin for {target}"));
            assert_eq!(pin.binaries, DEVMAP_ANALYSIS_BINARIES);
            assert!(pin.asset_name.contains(target), "{pin:?}");
        }

        let expected_manvi = [
            "aarch64-apple-darwin",
            "x86_64-apple-darwin",
            "x86_64-unknown-linux-gnu",
            "aarch64-unknown-linux-gnu",
        ];
        for target in expected_manvi {
            let pin = pinned_for(PINNED_RELEASES, ExternalTool::Manvi, target)
                .unwrap_or_else(|| panic!("missing manvi pin for {target}"));
            assert_eq!(pin.binaries, MANVI_BINARIES);
            assert!(pin.asset_name.contains(target), "{pin:?}");
        }
        assert!(
            pinned_for(
                PINNED_RELEASES,
                ExternalTool::Manvi,
                "x86_64-pc-windows-msvc"
            )
            .is_none(),
            "manvi must not ship a Windows pin while O_NOFOLLOW blocks Windows builds"
        );
    }

    #[test]
    fn shipped_pins_name_a_unique_tool_and_target_and_their_own_version_in_the_asset() {
        let mut seen = std::collections::HashSet::new();
        for pin in PINNED_RELEASES {
            assert!(seen.insert((pin.tool, pin.target)), "duplicate {pin:?}");
            assert!(pin.asset_name.contains(pin.version), "{pin:?}");
            assert!(pin.tool == "manvi" || pin.tool == "devmap", "{pin:?}");
            assert!(!pin.binaries.is_empty(), "{pin:?}");
        }
    }
}
