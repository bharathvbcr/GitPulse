//! Git LFS endpoint discovery, `git credential fill`, and SSH `git-lfs-authenticate`.
//!
//! Credentials and bearer tokens are held in memory only for the duration of a
//! request, zeroized on drop, and never logged or persisted to disk.

use crate::engine::git_cli::git_text;
use crate::engine::process::{find_external_tool, pin_git_environment};
use crate::ipc_error::CommandError;
use crate::procguard::{self, Ownership};
use base64::Engine as _;
use serde::Deserialize;
use std::collections::HashMap;
use std::fmt;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;
use url::Url;
use zeroize::Zeroize;

const AUTH_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const AUTH_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_AUTH_STDOUT_BYTES: usize = 64 * 1024;

/// Resolved Git LFS HTTP endpoint and ephemeral authentication headers.
pub struct LfsEndpointAuth {
    /// Base LFS endpoint URL (no trailing slash), e.g. `https://github.com/org/repo.git/info/lfs`.
    pub endpoint: String,
    /// Ephemeral HTTP headers (e.g. `Authorization: Basic ...` or `Bearer ...`).
    /// Zeroized on drop and redacted in `Debug`.
    headers: HashMap<String, String>,
}

impl LfsEndpointAuth {
    pub fn new(endpoint: String, headers: HashMap<String, String>) -> Self {
        Self {
            endpoint: endpoint.trim_end_matches('/').to_string(),
            headers,
        }
    }

    pub fn headers(&self) -> &HashMap<String, String> {
        &self.headers
    }

    /// Builds a child endpoint URL by appending path segments to the parsed URL path,
    /// preserving any query parameters on explicit endpoints.
    pub fn endpoint_url(&self, segments: &[&str]) -> Result<String, CommandError> {
        let mut parsed = Url::parse(&self.endpoint)
            .map_err(|_| CommandError::from("Invalid Git LFS endpoint URL"))?;
        {
            let mut path_segments = parsed
                .path_segments_mut()
                .map_err(|()| CommandError::from("Git LFS endpoint URL cannot be a base"))?;
            path_segments.pop_if_empty();
            for seg in segments {
                path_segments.push(seg);
            }
        }
        Ok(parsed.into())
    }

    /// True when the endpoint is an explicit loopback HTTP endpoint (used by tests and local servers).
    pub fn is_loopback_http(&self) -> bool {
        is_loopback_http_url(&self.endpoint)
    }
}

impl Drop for LfsEndpointAuth {
    fn drop(&mut self) {
        for (_, mut value) in self.headers.drain() {
            value.zeroize();
        }
    }
}

impl fmt::Debug for LfsEndpointAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LfsEndpointAuth")
            .field("endpoint", &self.endpoint)
            .field("header_count", &self.headers.len())
            .finish()
    }
}

/// Checks whether a URL is a loopback HTTP URL (`http://127.0.0.1`, `http://localhost`, `http://[::1]`).
pub fn is_loopback_http_url(raw: &str) -> bool {
    let Ok(parsed) = Url::parse(raw) else {
        return false;
    };
    if parsed.scheme() != "http" {
        return false;
    }
    matches!(
        parsed.host_str(),
        Some("127.0.0.1") | Some("localhost") | Some("[::1]") | Some("::1")
    )
}

/// Builds a `reqwest::Client` using Waylode's audited `rustls` (`ring` + OS roots) configuration.
///
/// Refuses cross-origin redirects so scoped credential headers from `auth.headers()` or
/// Batch action headers can never be forwarded to a different host, scheme, or port.
pub fn lfs_http_client(allow_loopback_http: bool) -> Result<reqwest::Client, CommandError> {
    let tls = crate::remote::tunnel::relay_tls_client_config()
        .map_err(|e| CommandError::from(format!("Cannot configure TLS for Git LFS: {e}")))?;
    let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("Too many redirects on Git LFS request");
        }
        if let Some(origin) = attempt.previous().first() {
            let same_origin = origin.scheme() == attempt.url().scheme()
                && origin.host_str() == attempt.url().host_str()
                && origin.port_or_known_default() == attempt.url().port_or_known_default();
            if !same_origin {
                return attempt.error("Refusing cross-origin redirect on Git LFS request");
            }
        }
        attempt.follow()
    });
    reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .https_only(!allow_loopback_http)
        .redirect(redirect_policy)
        .timeout(AUTH_REQUEST_TIMEOUT)
        .connect_timeout(AUTH_CONNECT_TIMEOUT)
        .user_agent(concat!("Waylode/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| CommandError::from("Failed to initialize Git LFS HTTP client"))
}

/// Parsed SSH remote destination for `git-lfs-authenticate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshRemote {
    pub host: String,
    pub port: Option<u16>,
    pub remote_path: String,
}

/// Parses SCP-style (`git@host:owner/repo.git`) or `ssh://` remote URLs.
pub fn parse_ssh_remote(raw_url: &str) -> Option<SshRemote> {
    let trimmed = raw_url.trim();
    if let Some(rest) = trimmed.strip_prefix("ssh://") {
        let parsed = Url::parse(&format!("ssh://{rest}")).ok()?;
        let host = parsed.host_str()?;
        let full_host = if !parsed.username().is_empty() {
            format!("{}@{host}", parsed.username())
        } else {
            host.to_string()
        };
        let remote_path = parsed.path().trim_start_matches('/').to_string();
        if remote_path.is_empty() {
            return None;
        }
        return Some(SshRemote {
            host: full_host,
            port: parsed.port(),
            remote_path,
        });
    }

    // SCP-like syntax: [user@]host:path (must not have "://" before ':')
    if trimmed.contains("://") {
        return None;
    }
    let (host, path) = trimmed.split_once(':')?;
    if host.is_empty() || path.is_empty() || host.contains('/') || host.contains('\\') {
        return None;
    }
    Some(SshRemote {
        host: host.to_string(),
        port: None,
        remote_path: path.trim_start_matches('/').to_string(),
    })
}

/// Quotes a single POSIX shell argument verbatim so apostrophes and special
/// characters in an SSH repository path survive remote shell evaluation intact.
pub(crate) fn shell_quote_posix_arg(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Validates SSH host / remote path tokens to prevent argument injection.
fn validate_ssh_token(value: &str) -> Result<(), CommandError> {
    if value.is_empty()
        || value.len() > 512
        || value.starts_with('-')
        || value
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\0')
    {
        return Err("Invalid SSH remote specification for Git LFS authentication".into());
    }
    Ok(())
}

/// Derives an HTTPS/HTTP Git LFS endpoint URL from a standard Git remote URL.
pub fn derive_lfs_endpoint_from_remote(remote_url: &str) -> Option<String> {
    let trimmed = remote_url.trim().trim_end_matches('/');
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        if trimmed.ends_with(".git") {
            return Some(format!("{trimmed}/info/lfs"));
        }
        return Some(format!("{trimmed}.git/info/lfs"));
    }
    None
}

/// Reads an explicit LFS URL from git config (`lfs.url`, `remote.<remote>.lfsurl`, or `.lfsconfig`).
fn read_configured_lfs_url(repo: &Path, remote: &str) -> Option<String> {
    if let Ok(val) = git_text(repo, &["config", "--get", "lfs.url"]) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.trim_end_matches('/').to_string());
        }
    }
    let remote_key = format!("remote.{remote}.lfsurl");
    if let Ok(val) = git_text(repo, &["config", "--get", &remote_key]) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.trim_end_matches('/').to_string());
        }
    }
    let lfsconfig = repo.join(".lfsconfig");
    if lfsconfig.is_file() {
        if let Ok(val) = git_text(
            repo,
            &[
                "config",
                "--file",
                &lfsconfig.to_string_lossy(),
                "--get",
                "lfs.url",
            ],
        ) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.trim_end_matches('/').to_string());
            }
        }
    }
    None
}

/// Resolves the remote URL for `remote` (defaulting to `origin`, or the first configured remote).
pub fn resolve_remote_url(repo: &Path, remote: Option<&str>) -> Option<(String, String)> {
    let remote_name = remote.unwrap_or("origin");
    let key = format!("remote.{remote_name}.url");
    if let Ok(url) = git_text(repo, &["config", "--get", &key]) {
        let trimmed = url.trim();
        if !trimmed.is_empty() {
            return Some((remote_name.to_string(), trimmed.to_string()));
        }
    }
    if remote.is_none() {
        if let Ok(list) = git_text(repo, &["remote"]) {
            if let Some(first) = list.lines().map(str::trim).find(|l| !l.is_empty()) {
                let first_key = format!("remote.{first}.url");
                if let Ok(url) = git_text(repo, &["config", "--get", &first_key]) {
                    let trimmed = url.trim();
                    if !trimmed.is_empty() {
                        return Some((first.to_string(), trimmed.to_string()));
                    }
                }
            }
        }
    }
    None
}

/// Discovers the display LFS endpoint URL without invoking credential helpers or SSH.
pub fn discover_endpoint_readonly(repo: &Path, remote: Option<&str>) -> Option<String> {
    let remote_name = remote.unwrap_or("origin");
    if let Some(explicit) = read_configured_lfs_url(repo, remote_name) {
        return Some(explicit);
    }
    let (_, remote_url) = resolve_remote_url(repo, remote)?;
    if let Some(http_endpoint) = derive_lfs_endpoint_from_remote(&remote_url) {
        return Some(http_endpoint);
    }
    if parse_ssh_remote(&remote_url).is_some() {
        return Some(remote_url);
    }
    None
}

/// Resolves the LFS endpoint AND authenticates via `git credential fill` (HTTPS) or
/// `ssh ... git-lfs-authenticate` (SSH).
///
/// `operation` must be `"download"` or `"upload"`.
pub fn resolve_endpoint_and_auth(
    repo: &Path,
    remote: Option<&str>,
    operation: &str,
) -> Result<LfsEndpointAuth, CommandError> {
    let remote_name = remote.unwrap_or("origin");

    // 1. Explicit LFS URL (`lfs.url`, `remote.<name>.lfsurl`, `.lfsconfig`)
    if let Some(explicit) = read_configured_lfs_url(repo, remote_name) {
        if explicit.starts_with("https://") || is_loopback_http_url(&explicit) {
            let headers = if explicit.starts_with("https://") {
                git_credential_fill_headers(repo, &explicit).unwrap_or_default()
            } else {
                HashMap::new()
            };
            return Ok(LfsEndpointAuth::new(explicit, headers));
        }
        return Err(
            "Unsupported Git LFS endpoint scheme: only https:// (or loopback http://) is allowed"
                .into(),
        );
    }

    // 2. Derive from Git remote URL
    let (_, remote_url) = resolve_remote_url(repo, remote)
        .ok_or_else(|| CommandError::from("No Git remote configured for LFS operations"))?;

    if let Some(endpoint) = derive_lfs_endpoint_from_remote(&remote_url) {
        if endpoint.starts_with("https://") {
            let headers = git_credential_fill_headers(repo, &endpoint).unwrap_or_default();
            return Ok(LfsEndpointAuth::new(endpoint, headers));
        }
        if is_loopback_http_url(&endpoint) {
            return Ok(LfsEndpointAuth::new(endpoint, HashMap::new()));
        }
        return Err("Refusing unencrypted non-loopback HTTP Git LFS endpoint".into());
    }

    if let Some(ssh_remote) = parse_ssh_remote(&remote_url) {
        return ssh_lfs_authenticate(&ssh_remote, operation);
    }

    Err("Could not derive a Git LFS endpoint from the repository remote URL".into())
}

/// Invokes `git credential fill` via `procguard::spawn` and returns an `Authorization: Basic ...`
/// header if credentials were returned. Secrets are zeroized before returning.
fn git_credential_fill_headers(
    repo: &Path,
    endpoint_url: &str,
) -> Result<HashMap<String, String>, CommandError> {
    let parsed =
        Url::parse(endpoint_url).map_err(|_| CommandError::from("Invalid Git LFS endpoint URL"))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| CommandError::from("Git LFS endpoint URL has no host"))?;
    let host_with_port = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    let path = parsed.path().trim_start_matches('/');

    let git_bin = find_external_tool("git").unwrap_or_else(|| "git".to_string());
    let mut cmd = Command::new(&git_bin);
    cmd.current_dir(repo);
    cmd.args(["credential", "fill"]);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    pin_git_environment(&mut cmd);

    let (mut child, _reg) = procguard::spawn(&mut cmd, "git credential fill", Ownership::Owned)
        .map_err(|e| CommandError::from(format!("Failed to start git credential helper: {e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        let mut request = format!("protocol={}\nhost={host_with_port}\n", parsed.scheme());
        if !path.is_empty() {
            request.push_str(&format!("path={path}\n"));
        }
        request.push('\n');
        let _ = stdin.write_all(request.as_bytes());
        drop(stdin);
    }

    let mut raw_out = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        let mut limited = stdout.by_ref().take(MAX_AUTH_STDOUT_BYTES as u64);
        let _ = limited.read_to_end(&mut raw_out);
    }
    let status = child
        .wait()
        .map_err(|e| CommandError::from(format!("git credential helper failed: {e}")))?;

    let mut headers = HashMap::new();
    if status.success() {
        let mut username = String::new();
        let mut password = String::new();
        if let Ok(text) = std::str::from_utf8(&raw_out) {
            for line in text.lines() {
                if let Some(u) = line.strip_prefix("username=") {
                    username = u.to_string();
                } else if let Some(p) = line.strip_prefix("password=") {
                    password = p.to_string();
                }
            }
        }
        if !username.is_empty() || !password.is_empty() {
            let mut combined = format!("{username}:{password}");
            let encoded = base64::engine::general_purpose::STANDARD.encode(combined.as_bytes());
            combined.zeroize();
            headers.insert("Authorization".to_string(), format!("Basic {encoded}"));
        }
        username.zeroize();
        password.zeroize();
    }
    raw_out.zeroize();
    Ok(headers)
}

#[derive(Deserialize)]
struct SshAuthResponse {
    href: String,
    #[serde(default)]
    header: HashMap<String, String>,
}

/// Runs `ssh -o BatchMode=yes ... <host> git-lfs-authenticate <path> <operation>` via `procguard::spawn`.
fn ssh_lfs_authenticate(ssh: &SshRemote, operation: &str) -> Result<LfsEndpointAuth, CommandError> {
    if operation != "download" && operation != "upload" {
        return Err("Invalid Git LFS SSH authenticate operation".into());
    }
    validate_ssh_token(&ssh.host)?;
    validate_ssh_token(&ssh.remote_path)?;

    let ssh_bin = find_external_tool("ssh")
        .ok_or_else(|| CommandError::from("ssh is not installed on this computer"))?;
    let mut cmd = Command::new(&ssh_bin);
    cmd.args([
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=15",
        "-o",
        "StrictHostKeyChecking=accept-new",
    ]);
    if let Some(port) = ssh.port {
        cmd.args(["-p", &port.to_string()]);
    }
    cmd.arg("--");
    cmd.arg(&ssh.host);
    // SSH concatenates remote arguments with spaces and evaluates them via the remote
    // shell, so serialize `remote_path` as one POSIX-quoted literal argument to preserve
    // paths containing apostrophes verbatim while keeping `operation` strictly allowlisted.
    let remote_cmd = format!(
        "git-lfs-authenticate {} {operation}",
        shell_quote_posix_arg(&ssh.remote_path)
    );
    cmd.arg(remote_cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let (mut child, _reg) =
        procguard::spawn(&mut cmd, "ssh git-lfs-authenticate", Ownership::Owned).map_err(|e| {
            CommandError::from(format!("Failed to start ssh git-lfs-authenticate: {e}"))
        })?;

    let mut raw_out = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        let mut limited = stdout.by_ref().take(MAX_AUTH_STDOUT_BYTES as u64);
        let _ = limited.read_to_end(&mut raw_out);
    }
    let status = child
        .wait()
        .map_err(|e| CommandError::from(format!("ssh git-lfs-authenticate failed: {e}")))?;

    if !status.success() {
        raw_out.zeroize();
        return Err("SSH git-lfs-authenticate handshake failed".into());
    }

    let parsed: Result<SshAuthResponse, _> = serde_json::from_slice(&raw_out);
    raw_out.zeroize();
    let response =
        parsed.map_err(|_| CommandError::from("Invalid JSON from ssh git-lfs-authenticate"))?;

    if !response.href.starts_with("https://") && !is_loopback_http_url(&response.href) {
        return Err("Refusing non-HTTPS endpoint returned by git-lfs-authenticate".into());
    }
    Ok(LfsEndpointAuth::new(response.href, response.header))
}
