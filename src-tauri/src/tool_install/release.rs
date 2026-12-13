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
use crate::procguard::LockedSpawn;
use serde::{Deserialize, Serialize};
use std::fs;
#[cfg(test)]
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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
const PROGRESS_POLL_INTERVAL: Duration = Duration::from_millis(120);

/// Structured progress emitted during prebuilt download, verification, and extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadProgress {
    pub phase: &'static str,
    pub line: String,
    pub bytes_downloaded: Option<u64>,
    pub bytes_total: Option<u64>,
    pub percent: Option<u8>,
    pub retry_attempt: Option<u32>,
}

/// Bounded retry configuration for transient network failures during downloads.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RetryPolicy {
    pub max_retries: u32,
    pub initial_backoff: Duration,
}

impl RetryPolicy {
    pub const DEFAULT: Self = Self {
        max_retries: 3,
        initial_backoff: Duration::from_millis(500),
    };

    pub(crate) fn backoff_for(&self, retry_attempt: u32) -> Duration {
        let factor = 1u32
            .checked_shl(retry_attempt.saturating_sub(1))
            .unwrap_or(8)
            .min(8);
        self.initial_backoff.saturating_mul(factor)
    }
}

/// Curl exit codes that indicate a transient transport/network failure where
/// resuming from the `.part` file may succeed.
pub(crate) fn is_retryable_curl_exit(code: i32) -> bool {
    matches!(code, 6 | 7 | 18 | 28 | 35 | 52 | 55 | 56 | 92)
}

/// Curl exit 33 indicates an HTTP range failure (e.g. HTTP 416 when a stale
/// `.part` file is larger than the remote asset). Clearing `.part` and retrying
/// from byte 0 recovers cleanly.
pub(crate) fn is_range_error_curl_exit(code: i32) -> bool {
    code == 33
}

/// Staging path used while downloading an archive so interrupted transfers can
/// resume with `curl -C -` without leaving a partial final file.
pub(crate) fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("download"));
    name.push(".part");
    dest.with_file_name(name)
}

fn compute_percent(downloaded: u64, total: Option<u64>) -> Option<u8> {
    let total = total.filter(|&t| t > 0)?;
    let pct = downloaded.saturating_mul(100) / total;
    Some(pct.min(100) as u8)
}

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

pub(crate) fn binary_name_for(id: &str) -> String {
    if cfg!(windows) {
        format!("{id}.exe")
    } else {
        id.to_string()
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

/// Default timeout for a single HTTP HEAD probe.
const DEFAULT_HEAD_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum number of HTTPS redirects followed on a HEAD probe.
const MAX_HEAD_REDIRECTS: usize = 5;

/// Maximum seconds a HEAD probe may spend establishing a connection before failing.
const MAX_HEAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum number of HTTPS redirects curl will follow on a download.
const MAX_CURL_REDIRS: &str = "5";

/// Maximum seconds curl may spend establishing a connection before failing.
const MAX_CURL_CONNECT_SECS: u64 = 10;

/// Enforces HTTPS-only hops and the redirect cap on release HEAD probes.
fn validate_head_redirect(next_url: &url::Url, previous_hops: usize) -> Result<(), &'static str> {
    if next_url.scheme() != "https" {
        return Err("refusing non-HTTPS redirect during release probe");
    }
    if previous_hops >= MAX_HEAD_REDIRECTS {
        return Err("release probe exceeded maximum redirects");
    }
    Ok(())
}

/// Redirect policy for anonymous release HEAD probes: at most
/// [`MAX_HEAD_REDIRECTS`] hops, every hop confined to HTTPS.
fn head_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        match validate_head_redirect(attempt.url(), attempt.previous().len()) {
            Ok(()) => attempt.follow(),
            Err(reason) => attempt.error(reason),
        }
    })
}

/// In-process HTTP client for anonymous release HEAD probes: uses the relay's
/// rustls config (ring provider, OS trust store), enforces HTTPS-only requests
/// and redirects (at most [`MAX_HEAD_REDIRECTS`]), bounds connect and total
/// timeouts, and sends no credential headers.
fn head_http_client(timeout: Duration) -> Result<reqwest::Client, CommandError> {
    let tls = crate::remote::tunnel::relay_tls_client_config()
        .map_err(|e| CommandError::from(format!("Cannot set up TLS for release probe: {e}")))?;
    let connect_timeout = timeout.min(MAX_HEAD_CONNECT_TIMEOUT);
    reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .https_only(true)
        .redirect(head_redirect_policy())
        .timeout(timeout)
        .connect_timeout(connect_timeout)
        .build()
        .map_err(|_| CommandError::from("Failed to build release probe HTTP client"))
}

/// What a HEAD answered: `Ok(true)` for a 2xx, `Ok(false)` only when the
/// server said the thing is not there (404, 410), and `Err` for everything
/// else. A DNS failure, a timeout, a 403 or a 5xx is a question that went
/// unanswered, never evidence of absence.
fn head_status_verdict(status: u16) -> Result<bool, String> {
    match status {
        200..=299 => Ok(true),
        404 | 410 => Ok(false),
        _ => Err(format!("HTTP {status}")),
    }
}

fn curl_download_args(url: &str, dest: &Path) -> Vec<String> {
    let mut args: Vec<String> = ["-q", "-fsSL", "-L", "-C", "-"].map(String::from).into();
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

/// `curl -sI -L` arguments for the best-effort `Content-Length` probe that sizes
/// a download's progress bar. The download itself runs through curl, so this
/// probe shares its HTTPS-only, redirect-capped and time-bounded confinement.
/// Release availability probes do not use curl: see
/// [`http_head_ok_with_timeout`].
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
        url.to_string(),
    ]);
    args
}

/// Parse the final `Content-Length` header from `curl -sI -L` output, if present.
fn head_content_length(stdout: &[u8]) -> Option<u64> {
    let text = String::from_utf8_lossy(stdout);
    let mut length = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some((name, val)) = trimmed.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                if let Ok(parsed) = val.trim().parse::<u64>() {
                    if parsed > 0 {
                        length = Some(parsed);
                    }
                }
            }
        }
    }
    length
}

fn http_head_content_length(url: &str) -> Option<u64> {
    let curl = process::find_external_tool("curl")?;
    let mut cmd = Command::new(&curl);
    cmd.args(curl_head_args_with_timeout(url, DEFAULT_HEAD_TIMEOUT));
    let run = process::run_bounded_capped(cmd, "curl head", DEFAULT_HEAD_TIMEOUT, None, 64 * 1024)
        .ok()?;
    if !run.success {
        return None;
    }
    head_content_length(&run.stdout)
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
    let parsed = url::Url::parse(url)
        .map_err(|e| CommandError::from(format!("Invalid release probe URL: {e}")))?;
    if parsed.scheme() != "https" {
        return Err("Release probe requires an HTTPS URL".into());
    }
    #[cfg(test)]
    NETWORK_PROBES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

    let client = head_http_client(timeout)?;
    let run = async move {
        let resp = client.head(parsed).send().await.map_err(|e| {
            if e.is_timeout() {
                CommandError::from("HTTP HEAD probe timed out")
            } else if e.is_redirect() {
                CommandError::from("HTTP HEAD probe redirect rejected")
            } else {
                CommandError::from(format!("HTTP HEAD probe failed: {e}"))
            }
        })?;
        head_status_verdict(resp.status().as_u16()).map_err(CommandError::from)
    };

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
            tokio::task::block_in_place(|| handle.block_on(run))
        } else {
            std::thread::scope(|s| {
                s.spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|e| {
                            CommandError::from(format!("Cannot create async runtime: {e}"))
                        })?;
                    rt.block_on(run)
                })
                .join()
                .map_err(|_| CommandError::from("HTTP HEAD probe worker panicked"))?
            })
        }
    } else {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| CommandError::from(format!("Cannot create async runtime: {e}")))?;
        rt.block_on(run)
    }
}

#[derive(Debug)]
pub(crate) struct DownloadAttemptResult {
    pub success: bool,
    pub exit_code: i32,
    pub stderr: String,
    pub cancelled: bool,
}

fn run_curl_attempt<F, C>(
    curl: &str,
    url: &str,
    part: &Path,
    expected_total: Option<u64>,
    retry_attempt: u32,
    is_cancelled: &C,
    on_progress: &mut F,
) -> Result<DownloadAttemptResult, CommandError>
where
    F: FnMut(DownloadProgress),
    C: Fn() -> bool,
{
    let mut child = Command::new(curl)
        .args(curl_download_args(url, part))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn_locked()
        .map_err(|e| format!("spawn curl: {e}"))?;

    let started = Instant::now();
    let mut last_reported: Option<u64> = None;

    loop {
        if is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(DownloadAttemptResult {
                success: false,
                exit_code: -1,
                stderr: "download cancelled".into(),
                cancelled: true,
            });
        }
        if started.elapsed() > DOWNLOAD_DEADLINE {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(DownloadAttemptResult {
                success: false,
                exit_code: 28,
                stderr: "download timed out".into(),
                cancelled: false,
            });
        }

        let current_bytes = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
        if last_reported != Some(current_bytes) {
            last_reported = Some(current_bytes);
            let percent = compute_percent(current_bytes, expected_total);
            on_progress(DownloadProgress {
                phase: "downloading",
                line: format!("downloading ({current_bytes} bytes)…"),
                bytes_downloaded: Some(current_bytes),
                bytes_total: expected_total,
                percent,
                retry_attempt: if retry_attempt > 0 {
                    Some(retry_attempt)
                } else {
                    None
                },
            });
        }

        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stderr_buf = Vec::new();
                if let Some(mut err) = child.stderr.take() {
                    use std::io::Read;
                    let _ = err
                        .by_ref()
                        .take(DOWNLOAD_OUTPUT_CAP as u64)
                        .read_to_end(&mut stderr_buf);
                }
                let final_bytes = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
                if status.success() {
                    on_progress(DownloadProgress {
                        phase: "downloading",
                        line: format!("downloaded ({final_bytes} bytes)"),
                        bytes_downloaded: Some(final_bytes),
                        bytes_total: expected_total.or(Some(final_bytes)),
                        percent: Some(100),
                        retry_attempt: if retry_attempt > 0 {
                            Some(retry_attempt)
                        } else {
                            None
                        },
                    });
                }
                return Ok(DownloadAttemptResult {
                    success: status.success(),
                    exit_code: status.code().unwrap_or(-1),
                    stderr: String::from_utf8_lossy(&stderr_buf).into_owned(),
                    cancelled: false,
                });
            }
            Ok(None) => std::thread::sleep(PROGRESS_POLL_INTERVAL),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("wait curl: {e}").into());
            }
        }
    }
}

pub(crate) fn download_to_with_runner<R, F, C>(
    dest: &Path,
    expected_total: Option<u64>,
    policy: RetryPolicy,
    is_cancelled: &C,
    on_progress: &mut F,
    mut run_attempt: R,
) -> Result<(), CommandError>
where
    R: FnMut(&Path, u64, u32, &mut F) -> Result<DownloadAttemptResult, CommandError>,
    F: FnMut(DownloadProgress),
    C: Fn() -> bool,
{
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let part = part_path(dest);

    // Never try to resume an oversized staging file.
    if let Ok(meta) = fs::metadata(&part) {
        if meta.len() > DOWNLOAD_CAP as u64 {
            let _ = fs::remove_file(&part);
        }
    }

    let mut attempt: u32 = 0;
    loop {
        if is_cancelled() {
            return Err("download cancelled".into());
        }
        let existing_bytes = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        let outcome = run_attempt(&part, existing_bytes, attempt, on_progress)?;
        if outcome.cancelled || is_cancelled() {
            return Err("download cancelled".into());
        }
        if outcome.success {
            break;
        }

        let range_error = is_range_error_curl_exit(outcome.exit_code);
        let retryable = range_error || is_retryable_curl_exit(outcome.exit_code);
        if retryable && attempt < policy.max_retries {
            if range_error {
                let _ = fs::remove_file(&part);
            }
            attempt += 1;
            let bytes_so_far = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            on_progress(DownloadProgress {
                phase: "downloading",
                line: format!(
                    "connection interrupted; retrying download (attempt {}/{})…",
                    attempt, policy.max_retries
                ),
                bytes_downloaded: Some(bytes_so_far),
                bytes_total: expected_total,
                percent: compute_percent(bytes_so_far, expected_total),
                retry_attempt: Some(attempt),
            });
            let backoff = policy.backoff_for(attempt);
            let deadline = Instant::now() + backoff;
            while Instant::now() < deadline {
                if is_cancelled() {
                    return Err("download cancelled".into());
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(remaining.min(Duration::from_millis(50)));
            }
            continue;
        }

        return Err(format!(
            "download failed (exit {}): {}",
            outcome.exit_code,
            outcome.stderr.chars().take(240).collect::<String>()
        )
        .into());
    }

    if !part.is_file() {
        return Err(format!("download produced no file at {}", part.display()).into());
    }
    // `--max-filesize` only acts on a declared Content-Length, so the file that
    // actually landed is measured too.
    let size = fs::metadata(&part).map_err(|e| e.to_string())?.len();
    if size > DOWNLOAD_CAP as u64 {
        let _ = fs::remove_file(&part);
        return Err(format!("download is {size} bytes, over the {DOWNLOAD_CAP} byte cap").into());
    }
    fs::rename(&part, dest)
        .map_err(|e| format!("finalize {} -> {}: {e}", part.display(), dest.display()))?;
    Ok(())
}

pub(crate) fn download_to_resumable<F, C>(
    url: &str,
    dest: &Path,
    expected_total: Option<u64>,
    is_cancelled: &C,
    on_progress: &mut F,
) -> Result<(), CommandError>
where
    F: FnMut(DownloadProgress),
    C: Fn() -> bool,
{
    let curl =
        process::find_external_tool("curl").ok_or_else(|| "curl is not installed".to_string())?;
    download_to_with_runner(
        dest,
        expected_total,
        RetryPolicy::DEFAULT,
        is_cancelled,
        on_progress,
        |part, _existing, attempt, cb| {
            run_curl_attempt(&curl, url, part, expected_total, attempt, is_cancelled, cb)
        },
    )
}

#[cfg(test)]
#[allow(dead_code)]
fn download_to(url: &str, dest: &Path) -> Result<(), CommandError> {
    download_to_resumable(url, dest, None, &|| false, &mut |_| {})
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
#[cfg(test)]
#[cfg_attr(not(unix), allow(dead_code))] // called by Unix-only tests
fn unpack_asset(
    archive: &Path,
    format: AssetFormat,
    tool: ExternalTool,
    dest: &Path,
) -> Result<(), CommandError> {
    let dest_dir = dest
        .parent()
        .ok_or_else(|| format!("invalid destination path {}", dest.display()))?;
    let installed =
        unpack_named_binaries(archive, format, tool.as_str(), &[tool.as_str()], dest_dir)?;
    if let Some(first) = installed.first() {
        if first != dest {
            fs::rename(first, dest).map_err(|e| format!("move binary: {e}"))?;
        }
    }
    Ok(())
}

/// Extract one or more named executables from a verified `archive` into
/// `dest_dir`. Every requested binary is located via symlink-safe
/// [`find_named_file`] before any file is copied into `dest_dir`, so a missing
/// binary never leaves a half-installed suite behind.
pub(crate) fn unpack_named_binaries(
    archive: &Path,
    format: AssetFormat,
    tag: &str,
    binary_ids: &[&str],
    dest_dir: &Path,
) -> Result<Vec<PathBuf>, CommandError> {
    if binary_ids.is_empty() {
        return Err("no binaries requested for extraction".into());
    }
    fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let mut installed = Vec::with_capacity(binary_ids.len());

    match format {
        AssetFormat::Raw => {
            if binary_ids.len() != 1 {
                return Err(format!(
                    "raw prebuilt asset cannot provide multiple binaries ({})",
                    binary_ids.join(", ")
                )
                .into());
            }
            let dest = dest_dir.join(binary_name_for(binary_ids[0]));
            fs::copy(archive, &dest).map_err(|e| format!("copy binary: {e}"))?;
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
                .join(format!("extract-{tag}"));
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

            // Locate every requested binary before copying any so a missing
            // binary never leaves a partial suite in dest_dir.
            let mut located = Vec::with_capacity(binary_ids.len());
            for id in binary_ids {
                let file_name = binary_name_for(id);
                match find_named_file(&tmp, &file_name) {
                    Ok(found) => located.push((file_name, found)),
                    Err(e) => {
                        let _ = fs::remove_dir_all(&tmp);
                        return Err(e.into());
                    }
                }
            }
            for (file_name, found) in located {
                let dest = dest_dir.join(file_name);
                fs::copy(&found, &dest).map_err(|e| format!("copy binary: {e}"))?;
                installed.push(dest);
            }
            let _ = fs::remove_dir_all(&tmp);
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for dest in &installed {
            let mut perms = fs::metadata(dest).map_err(|e| e.to_string())?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(dest, perms).map_err(|e| e.to_string())?;
        }
    }
    Ok(installed)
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
#[allow(dead_code)]
pub fn install_prebuilt(tool: ExternalTool) -> Result<PathBuf, CommandError> {
    let paths = install_prebuilt_binaries(tool, &[tool.as_str()], &|| false, &mut |_| {})?;
    paths
        .into_iter()
        .next()
        .ok_or_else(|| CommandError::from("prebuilt install produced no binary"))
}

/// Download the pinned asset for `tool`, verify its SHA-256 checksum (removing
/// any corrupt archive or `.part` staging file on mismatch), refuse a downgrade,
/// and install all requested `binary_ids` into `app_bin_dir()`.
pub fn install_prebuilt_binaries<F, C>(
    tool: ExternalTool,
    binary_ids: &[&str],
    is_cancelled: &C,
    on_progress: &mut F,
) -> Result<Vec<PathBuf>, CommandError>
where
    F: FnMut(DownloadProgress),
    C: Fn() -> bool,
{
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

    let format = pinned_for(PINNED_RELEASES, tool, platform_target())
        .map(|pin| pin.format)
        .ok_or_else(|| {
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

    let expected_total = http_head_content_length(&asset_url);
    let work = bin_dir.join(format!(".download-{}", tool.as_str()));
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let archive = work.join(&asset_name);

    on_progress(DownloadProgress {
        phase: "downloading",
        line: format!(
            "Downloading {} {version} (prebuilt release)…",
            tool.as_str()
        ),
        bytes_downloaded: Some(
            fs::metadata(part_path(&archive))
                .map(|m| m.len())
                .unwrap_or(0),
        ),
        bytes_total: expected_total,
        percent: compute_percent(
            fs::metadata(part_path(&archive))
                .map(|m| m.len())
                .unwrap_or(0),
            expected_total,
        ),
        retry_attempt: None,
    });

    download_to_resumable(
        &asset_url,
        &archive,
        expected_total,
        is_cancelled,
        on_progress,
    )?;

    verify_and_unpack_prebuilt(
        &archive,
        &sha256,
        format,
        tool.as_str(),
        &version,
        binary_ids,
        &bin_dir,
        on_progress,
    )?;

    let _ = fs::remove_dir_all(&work);
    Ok(binary_ids
        .iter()
        .map(|id| bin_dir.join(binary_name_for(id)))
        .collect())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_and_unpack_prebuilt<F>(
    archive: &Path,
    expected_sha256: &str,
    format: AssetFormat,
    tag: &str,
    version: &str,
    binary_ids: &[&str],
    dest_dir: &Path,
    on_progress: &mut F,
) -> Result<Vec<PathBuf>, CommandError>
where
    F: FnMut(DownloadProgress),
{
    let size = fs::metadata(archive).map(|m| m.len()).ok();
    on_progress(DownloadProgress {
        phase: "verifying",
        line: format!("Verifying SHA-256 checksum for {tag} {version}…"),
        bytes_downloaded: size,
        bytes_total: size,
        percent: Some(100),
        retry_attempt: None,
    });

    // Verify before trusting — mismatch refuses, removes any corrupt archive
    // and `.part` staging file, and never falls back.
    if let Err(err) = verify_checksum(archive, expected_sha256) {
        let _ = fs::remove_file(archive);
        let _ = fs::remove_file(part_path(archive));
        return Err(err);
    }

    on_progress(DownloadProgress {
        phase: "extracting",
        line: format!("Extracting {} ({})…", binary_ids.join(", "), version),
        bytes_downloaded: size,
        bytes_total: size,
        percent: Some(100),
        retry_attempt: None,
    });

    unpack_named_binaries(archive, format, tag, binary_ids, dest_dir)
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
    fn curl_download_is_confined_to_https_for_the_request_and_every_redirect() {
        let args = curl_download_args("https://example.com/a", Path::new("/tmp/a"));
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

    #[test]
    fn head_probe_client_builds_on_relay_tls_and_enforces_https_and_redirect_cap() {
        head_http_client(DEFAULT_HEAD_TIMEOUT)
            .unwrap_or_else(|e| panic!("head client must build: {e:?}"));

        let https = url::Url::parse("https://release-assets.example/a").unwrap();
        for hops in 0..MAX_HEAD_REDIRECTS {
            assert!(
                validate_head_redirect(&https, hops).is_ok(),
                "hop {hops} must be allowed"
            );
        }
        assert!(
            validate_head_redirect(&https, MAX_HEAD_REDIRECTS).is_err(),
            "exceeding MAX_HEAD_REDIRECTS must be rejected"
        );
        for downgraded in [
            "http://release-assets.example/a",
            "ftp://release-assets.example/a",
            "file:///etc/passwd",
        ] {
            let parsed = url::Url::parse(downgraded).unwrap();
            assert!(
                validate_head_redirect(&parsed, 0).is_err(),
                "non-HTTPS redirect {downgraded} must be rejected"
            );
        }
    }

    #[test]
    fn head_probe_refuses_zero_budget_plain_http_and_stalling_servers() {
        let before = network_probes();
        let err = http_head_ok_with_timeout("https://example.com/a", Duration::ZERO)
            .expect_err("zero budget must fail without probing");
        assert!(err.message().contains("deadline"), "{}", err.message());
        assert_eq!(network_probes(), before);

        // Plain HTTP is refused before any TCP connection is attempted.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let plain_url = format!("http://{}/SHA256SUMS.txt", listener.local_addr().unwrap());
        let err = http_head_ok_with_timeout(&plain_url, Duration::from_secs(2))
            .expect_err("plain HTTP URL must be rejected");
        assert!(err.message().contains("HTTPS"), "{}", err.message());
        assert!(
            matches!(listener.accept(), Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "nothing may connect to a plain-http probe URL"
        );

        // A stalling TCP server triggers the bounded probe timeout without invoking curl.
        let stall = std::net::TcpListener::bind("127.0.0.1:0").expect("bind stall listener");
        let stall_addr = stall.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            if let Ok((_stream, _)) = stall.accept() {
                std::thread::sleep(Duration::from_millis(600));
            }
        });
        let stall_url = format!("https://{stall_addr}/SHA256SUMS.txt");
        let err = http_head_ok_with_timeout(&stall_url, Duration::from_millis(150))
            .expect_err("stalling server must time out");
        assert!(
            err.message().to_ascii_lowercase().contains("timed out"),
            "{}",
            err.message()
        );
        let _ = handle.join();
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

    #[test]
    fn a_head_is_published_only_on_a_2xx_and_absent_only_on_a_404() {
        assert_eq!(head_status_verdict(200), Ok(true));
        assert_eq!(head_status_verdict(204), Ok(true));
        assert_eq!(head_status_verdict(404), Ok(false));
        assert_eq!(head_status_verdict(410), Ok(false));
    }

    #[test]
    fn a_head_that_could_not_be_answered_is_an_error_not_an_absent_asset() {
        // These must never read as Ok(false), "not published", which would
        // let the update check report "up to date" on a failed probe.
        for status in [301, 302, 403, 500, 503] {
            let verdict = head_status_verdict(status);
            assert!(verdict.is_err(), "{verdict:?} for HTTP {status}");
        }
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

    #[test]
    fn curl_download_args_includes_http_resume_flag() {
        let args = curl_download_args(
            "https://example.com/archive.tar.xz",
            Path::new("/tmp/a.part"),
        );
        let pos = args.iter().position(|a| a == "-C").expect("-C flag");
        assert_eq!(args.get(pos + 1).map(String::as_str), Some("-"));
    }

    #[test]
    fn head_content_length_parses_final_redirect_header() {
        let headers = b"HTTP/2 302 \r\ncontent-length: 0\r\nlocation: https://cdn.example/a\r\n\r\nHTTP/2 200 \r\nContent-Length: 22858956\r\n\r\n";
        assert_eq!(head_content_length(headers), Some(22_858_956));
        assert_eq!(head_content_length(b"HTTP/2 200 \r\n\r\n"), None);
    }

    #[test]
    fn download_resumes_from_part_file_after_mid_transfer_disconnect() {
        let dir = tempfile::TempDir::new().unwrap();
        let dest = dir.path().join("devmap.tar.xz");
        let part = part_path(&dest);
        let policy = RetryPolicy {
            max_retries: 3,
            initial_backoff: Duration::from_millis(1),
        };
        let mut progress_events = Vec::new();
        let mut attempts = 0u32;
        let mut observed_offsets = Vec::new();

        download_to_with_runner(
            &dest,
            Some(12),
            policy,
            &|| false,
            &mut |p| progress_events.push(p),
            |p, existing, _attempt, _cb| {
                attempts += 1;
                observed_offsets.push(existing);
                if attempts == 1 {
                    // Simulate writing half the bytes before a mid-transfer drop (curl exit 18).
                    fs::write(p, b"first-").unwrap();
                    Ok(DownloadAttemptResult {
                        success: false,
                        exit_code: 18,
                        stderr: "transfer closed with 6 bytes remaining".into(),
                        cancelled: false,
                    })
                } else {
                    // Resume by appending from existing offset without restarting from 0.
                    let mut f = fs::OpenOptions::new().append(true).open(p).unwrap();
                    f.write_all(b"second").unwrap();
                    Ok(DownloadAttemptResult {
                        success: true,
                        exit_code: 0,
                        stderr: String::new(),
                        cancelled: false,
                    })
                }
            },
        )
        .unwrap();

        assert_eq!(attempts, 2);
        assert_eq!(observed_offsets, vec![0, 6]);
        assert_eq!(fs::read(&dest).unwrap(), b"first-second");
        assert!(
            !part.exists(),
            ".part staging file should be renamed to dest"
        );
        assert!(
            progress_events
                .iter()
                .any(|p| p.retry_attempt == Some(1) && p.bytes_downloaded == Some(6)),
            "expected retry progress event with saved byte offset: {progress_events:?}"
        );
    }

    #[test]
    fn download_recovers_from_range_error_by_clearing_stale_part_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let dest = dir.path().join("manvi");
        let part = part_path(&dest);
        fs::write(&part, b"stale-oversized-partial-bytes").unwrap();
        let policy = RetryPolicy {
            max_retries: 2,
            initial_backoff: Duration::from_millis(1),
        };
        let mut attempts = 0u32;
        let mut offsets = Vec::new();

        download_to_with_runner(
            &dest,
            Some(4),
            policy,
            &|| false,
            &mut |_| {},
            |p, existing, _attempt, _cb| {
                attempts += 1;
                offsets.push(existing);
                if attempts == 1 {
                    Ok(DownloadAttemptResult {
                        success: false,
                        exit_code: 33,
                        stderr: "HTTP 416 Range Not Satisfiable".into(),
                        cancelled: false,
                    })
                } else {
                    fs::write(p, b"good").unwrap();
                    Ok(DownloadAttemptResult {
                        success: true,
                        exit_code: 0,
                        stderr: String::new(),
                        cancelled: false,
                    })
                }
            },
        )
        .unwrap();

        assert_eq!(attempts, 2);
        assert_eq!(offsets, vec![29, 0]);
        assert_eq!(fs::read(&dest).unwrap(), b"good");
    }

    #[cfg(unix)]
    #[test]
    fn checksum_mismatch_removes_corrupt_archive_and_part_without_extracting() {
        let dir = tempfile::TempDir::new().unwrap();
        let archive = fixture_archive(dir.path(), "-czf", "suite.tar.gz", "devmap");
        let part = part_path(&archive);
        fs::write(&part, b"corrupt-part").unwrap();
        let dest_dir = dir.path().join("bin");

        let err = verify_and_unpack_prebuilt(
            &archive,
            &"0".repeat(64),
            AssetFormat::TarGz,
            "devmap",
            "v0.3.0",
            &["devmap"],
            &dest_dir,
            &mut |_| {},
        )
        .unwrap_err();

        assert!(
            err.message().contains("checksum mismatch"),
            "{}",
            err.message()
        );
        assert!(!archive.exists(), "corrupt archive must be removed");
        assert!(!part.exists(), "corrupt .part file must be removed");
        assert!(
            !dest_dir.join("devmap").exists(),
            "unverified binary must not be installed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn prebuilt_analysis_suite_extracts_all_four_binaries_without_cargo() {
        let dir = tempfile::TempDir::new().unwrap();
        let src = dir.path().join("src").join("devcouncil-suite");
        fs::create_dir_all(&src).unwrap();
        let suite_bins = ["devmap", "dcstore", "dcverify", "dcgrep"];
        for bin in suite_bins {
            fs::write(src.join(bin), format!("#!/bin/sh\necho {bin}\n")).unwrap();
        }
        let archive = dir.path().join("devcouncil-analysis.tar.gz");
        let mut cmd = Command::new("tar");
        cmd.arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(dir.path().join("src"))
            .arg("devcouncil-suite");
        let run = process::run_bounded_capped(
            cmd,
            "tar create",
            Duration::from_secs(30),
            None,
            64 * 1024,
        )
        .unwrap();
        assert!(run.success);

        let digest = file_sha256_hex(&archive).unwrap();
        let dest_dir = dir.path().join("app-bin");
        let mut phases = Vec::new();
        let installed = verify_and_unpack_prebuilt(
            &archive,
            &digest,
            AssetFormat::TarGz,
            "devmap",
            "v0.3.0",
            &suite_bins,
            &dest_dir,
            &mut |p| phases.push(p.phase),
        )
        .unwrap();

        assert_eq!(installed.len(), 4);
        assert_eq!(phases, vec!["verifying", "extracting"]);
        for bin in suite_bins {
            let path = dest_dir.join(bin);
            assert!(path.is_file(), "{bin} must be installed into app bin dir");
            let text = fs::read_to_string(&path).unwrap();
            assert!(text.contains(&format!("echo {bin}")));
        }
    }
}
