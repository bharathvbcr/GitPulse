//! Structured classification of remote Git and OpenSSH failures.
//!
//! Turns raw `git fetch`, `git pull`, `git push`, and `auto_fetch` stderr into
//! typed [`CommandError`] values carrying one of the five remote
//! [`IpcErrorKind`] variants plus secret-free structured `detail` fields
//! (`operation`, `remote`, `branch`, `host`, `transport`,
//! `can_force_with_lease`).

use crate::engine::git_cli::git_captured;
use crate::engine::process::with_spawn_source;
use crate::ipc_error::{CommandError, IpcErrorKind};
use serde_json::json;
use std::path::Path;

/// Parsed remote endpoint metadata safe to send across IPC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemoteEndpoint {
    pub host: Option<String>,
    pub transport: &'static str,
}

/// Parses transport and host from a Git remote URL without retaining any
/// embedded username, password, or token.
pub(crate) fn parse_remote_endpoint(url: Option<&str>) -> RemoteEndpoint {
    let Some(raw) = url.map(str::trim).filter(|s| !s.is_empty()) else {
        return RemoteEndpoint {
            host: None,
            transport: "unknown",
        };
    };

    if let Some((scheme, rest)) = raw.split_once("://") {
        let transport = match scheme.to_ascii_lowercase().as_str() {
            "ssh" | "git+ssh" => "ssh",
            "https" => "https",
            "http" => "http",
            "git" => "git",
            "file" => "file",
            _ => "unknown",
        };
        if transport == "file" {
            return RemoteEndpoint {
                host: None,
                transport,
            };
        }
        let authority = rest.split('/').next().unwrap_or("");
        // Strip any `user:token@` prefix so credentials never leak into `host`.
        let host_port = authority.rsplit('@').next().unwrap_or(authority);
        let host = strip_port(host_port);
        return RemoteEndpoint {
            host: sanitize_host(host),
            transport,
        };
    }

    // SCP-like SSH syntax: `[user@]host:path` (exclude Windows drive paths like `C:\...` or `C:/...`).
    if let Some((lhs, _rhs)) = raw.split_once(':') {
        let is_windows_drive = lhs.len() == 1 && lhs.as_bytes()[0].is_ascii_alphabetic();
        if !is_windows_drive && !lhs.contains('/') && !lhs.contains('\\') {
            let host = lhs.rsplit('@').next().unwrap_or(lhs);
            return RemoteEndpoint {
                host: sanitize_host(host),
                transport: "ssh",
            };
        }
    }

    if raw.starts_with('/') || raw.starts_with('.') || raw.contains('\\') {
        return RemoteEndpoint {
            host: None,
            transport: "file",
        };
    }

    RemoteEndpoint {
        host: None,
        transport: "unknown",
    }
}

fn strip_port(host_port: &str) -> &str {
    // IPv6 literal `[::1]:2222`
    if let Some(bracketed) = host_port.strip_prefix('[') {
        if let Some((addr, _)) = bracketed.split_once(']') {
            return addr;
        }
    }
    match host_port.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => host,
        _ => host_port,
    }
}

/// Retains only hostname-safe characters so a crafted remote URL cannot inject
/// shell metacharacters into copied verification commands.
fn sanitize_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'))
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

/// Redacts embedded credentials in `scheme://user:pass@host` URLs so tokens
/// never appear in `IpcError.message` or the recovery drawer.
pub(crate) fn redact_url_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(scheme_pos) = rest.find("://") {
        let after_scheme = scheme_pos + 3;
        out.push_str(&rest[..after_scheme]);
        let tail = &rest[after_scheme..];
        let token_end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | ')' | ']' | '>'))
            .unwrap_or(tail.len());
        let url_body = &tail[..token_end];
        let authority_end = url_body.find('/').unwrap_or(url_body.len());
        let authority = &url_body[..authority_end];
        if let Some(at_pos) = authority.rfind('@') {
            out.push_str("***@");
            out.push_str(&url_body[at_pos + 1..]);
        } else {
            out.push_str(url_body);
        }
        rest = &tail[token_end..];
    }
    out.push_str(rest);
    out
}

/// Classifies raw remote Git/OpenSSH stderr text into a remote [`IpcErrorKind`].
pub(crate) fn classify_remote_stderr(stderr: &str) -> Option<IpcErrorKind> {
    let lower = stderr.to_ascii_lowercase();

    // 1. Host-key verification failures (checked before generic auth failures).
    if lower.contains("host key verification failed")
        || lower.contains("authenticity of host")
        || lower.contains("remote host identification has changed")
        || lower.contains("offending") && lower.contains("known_hosts")
        || lower.contains("are you sure you want to continue connecting")
    {
        return Some(IpcErrorKind::RemoteHostKeyUntrusted);
    }

    // 2. Non-fast-forward / push rejection.
    if lower.contains("non-fast-forward")
        || lower.contains("[rejected]")
        || lower.contains("(fetch first)")
        || lower.contains("(stale info)")
        || lower.contains("updates were rejected")
        || lower.contains("failed to push some refs")
        || lower.contains("tip of your current branch is behind")
    {
        return Some(IpcErrorKind::RemoteNonFastForward);
    }

    // 3. Authentication / authorization failures (SSH & HTTPS).
    if lower.contains("permission denied (publickey")
        || lower.contains("permission denied (keyboard-interactive")
        || lower.contains("permission denied (password")
        || lower.contains("authentication failed")
        || lower.contains("could not read username")
        || lower.contains("could not read password")
        || lower.contains("terminal prompts disabled")
        || lower.contains("invalid username or token")
        || lower.contains("invalid username or password")
        || lower.contains("bad credentials")
        || lower.contains("http basic: access denied")
        || lower.contains("the requested url returned error: 401")
        || lower.contains("the requested url returned error: 403")
        || lower.contains("returned error: 401")
        || lower.contains("returned error: 403")
        || (lower.contains("permission to ") && lower.contains("denied to"))
        || lower.contains("no such identity")
        || lower.contains("publickey") && lower.contains("could not read from remote repository")
    {
        return Some(IpcErrorKind::RemoteAuthFailed);
    }

    // 4. Network / host unreachable / connection timeout.
    if lower.contains("could not resolve host")
        || lower.contains("could not resolve hostname")
        || lower.contains("name or service not known")
        || lower.contains("nodename nor servname provided")
        || lower.contains("connection refused")
        || lower.contains("connection timed out")
        || lower.contains("operation timed out")
        || lower.contains("network is unreachable")
        || lower.contains("no route to host")
        || lower.contains("could not connect to server")
        || lower.contains("connection reset by peer")
        || lower.contains("connection closed by remote host")
        || lower.contains("timed out after")
        || lower.contains("unable to access")
    {
        return Some(IpcErrorKind::RemoteUnreachable);
    }

    None
}

/// Extracts a host name mentioned in OpenSSH stderr when no remote URL was
/// resolved (for example, `ssh: Could not resolve hostname git.corp.internal`).
fn host_from_stderr(stderr: &str) -> Option<String> {
    let patterns = [
        "Could not resolve hostname ",
        "Could not resolve host: ",
        "authenticity of host '",
    ];
    for pat in patterns {
        if let Some(idx) = stderr.find(pat) {
            let after = &stderr[idx + pat.len()..];
            let token = after
                .split(|c: char| c.is_whitespace() || matches!(c, ':' | '\'' | '"' | '(' | ')'))
                .next()
                .unwrap_or("");
            if let Some(host) = sanitize_host(token) {
                return Some(host);
            }
        }
    }
    None
}

/// Reads the configured remote URL for `remote_name` (falling back to the
/// current branch's upstream remote or `origin`).
pub(crate) fn lookup_remote_url(
    repo: &Path,
    remote_name: Option<&str>,
) -> (Option<String>, Option<String>) {
    let resolved_remote = match remote_name {
        Some(name) if !name.trim().is_empty() => Some(name.trim().to_string()),
        _ => with_spawn_source("git_writer.remote_error.upstream_remote", || {
            git_captured(repo, &["symbolic-ref", "--short", "HEAD"])
        })
        .ok()
        .filter(|run| run.success)
        .and_then(|run| {
            let branch = String::from_utf8_lossy(&run.stdout).trim().to_string();
            if branch.is_empty() {
                return None;
            }
            let key = format!("branch.{branch}.remote");
            with_spawn_source("git_writer.remote_error.branch_remote", || {
                git_captured(repo, &["config", "--get", &key])
            })
            .ok()
            .filter(|r| r.success)
            .map(|r| String::from_utf8_lossy(&r.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
        })
        .or_else(|| Some("origin".to_string())),
    };

    let url = resolved_remote.as_deref().and_then(|name| {
        let key = format!("remote.{name}.url");
        with_spawn_source("git_writer.remote_error.remote_url", || {
            git_captured(repo, &["config", "--get", &key])
        })
        .ok()
        .filter(|run| run.success)
        .map(|run| String::from_utf8_lossy(&run.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
    });

    (resolved_remote, url)
}

/// Classifies a failed remote Git operation into a typed [`CommandError`]
/// with structured, secret-free detail fields.
pub(crate) fn classify_remote_failure(
    operation: &str,
    remote: Option<&str>,
    branch: Option<&str>,
    remote_url: Option<&str>,
    error: CommandError,
) -> CommandError {
    let existing_kind = error.kind();
    // Preserve already-typed non-remote errors (e.g. RepositoryTrustRequired,
    // SecretScanBlocked, DeferredUnderLoad).
    if !matches!(
        existing_kind,
        IpcErrorKind::Unclassified | IpcErrorKind::RemoteCancelled
    ) {
        return error;
    }

    let redacted_message = redact_url_credentials(error.message());
    let kind = if existing_kind == IpcErrorKind::RemoteCancelled {
        Some(IpcErrorKind::RemoteCancelled)
    } else {
        classify_remote_stderr(&redacted_message)
    };

    let Some(kind) = kind else {
        return error.map_message(|_| redacted_message);
    };

    let endpoint = parse_remote_endpoint(remote_url);
    let host = endpoint
        .host
        .or_else(|| host_from_stderr(&redacted_message));
    let transport = if endpoint.transport != "unknown" {
        endpoint.transport
    } else if matches!(kind, IpcErrorKind::RemoteHostKeyUntrusted)
        || redacted_message.to_ascii_lowercase().contains("publickey")
    {
        "ssh"
    } else {
        "unknown"
    };
    let can_force_with_lease = operation == "push" && kind == IpcErrorKind::RemoteNonFastForward;

    let detail = json!({
        "operation": operation,
        "remote": remote,
        "branch": branch,
        "host": host,
        "transport": transport,
        "can_force_with_lease": can_force_with_lease,
    });

    CommandError::typed_with_detail(kind, redacted_message, detail)
}

/// Convenience wrapper that resolves the remote URL from `repo` and classifies
/// `error`.
pub(crate) fn classify_repo_remote_failure(
    repo: &Path,
    operation: &str,
    remote: Option<&str>,
    branch: Option<&str>,
    error: CommandError,
) -> CommandError {
    let (resolved_remote, url) = lookup_remote_url(repo, remote);
    classify_remote_failure(
        operation,
        resolved_remote.as_deref(),
        branch,
        url.as_deref(),
        error,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_all_five_remote_failure_kinds_with_structured_detail() {
        // 1. RemoteAuthFailed (SSH)
        let auth = classify_remote_failure(
            "fetch",
            Some("origin"),
            None,
            Some("git@github.com:org/repo.git"),
            CommandError::plain("git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository."),
        );
        assert_eq!(auth.kind(), IpcErrorKind::RemoteAuthFailed);

        // 2. RemoteHostKeyUntrusted
        let host_key = classify_remote_failure(
            "pull",
            Some("origin"),
            Some("main"),
            Some("git@git.corp.internal:team/app.git"),
            CommandError::plain(
                "Host key verification failed.\nfatal: Could not read from remote repository.",
            ),
        );
        assert_eq!(host_key.kind(), IpcErrorKind::RemoteHostKeyUntrusted);

        // 3. RemoteNonFastForward
        let nff = classify_remote_failure(
            "push",
            Some("origin"),
            Some("feat/rebased"),
            Some("https://github.com/org/repo.git"),
            CommandError::plain(" ! [rejected]        feat/rebased -> feat/rebased (non-fast-forward)\nerror: failed to push some refs to 'https://github.com/org/repo.git'"),
        );
        assert_eq!(nff.kind(), IpcErrorKind::RemoteNonFastForward);

        // 4. RemoteUnreachable
        let unreachable = classify_remote_failure(
            "fetch",
            Some("origin"),
            None,
            Some("https://git.internal.example/org/repo.git"),
            CommandError::plain("fatal: unable to access 'https://git.internal.example/org/repo.git/': Could not resolve host: git.internal.example"),
        );
        assert_eq!(unreachable.kind(), IpcErrorKind::RemoteUnreachable);

        // 5. RemoteCancelled
        let cancelled = classify_remote_failure(
            "push",
            Some("origin"),
            Some("main"),
            Some("git@github.com:org/repo.git"),
            CommandError::typed(IpcErrorKind::RemoteCancelled, "git push was cancelled."),
        );
        assert_eq!(cancelled.kind(), IpcErrorKind::RemoteCancelled);
    }

    #[test]
    fn redacts_embedded_url_credentials_from_message_and_host() {
        let err = classify_remote_failure(
            "fetch",
            Some("origin"),
            None,
            Some("https://alice:ghp_superSecretToken123@github.com/org/repo.git"),
            CommandError::plain("fatal: Authentication failed for 'https://alice:ghp_superSecretToken123@github.com/org/repo.git/'"),
        );
        assert_eq!(err.kind(), IpcErrorKind::RemoteAuthFailed);
        assert!(!err.message().contains("ghp_superSecretToken123"));
        assert!(err
            .message()
            .contains("https://***@github.com/org/repo.git/"));

        let endpoint = parse_remote_endpoint(Some(
            "https://alice:ghp_superSecretToken123@github.com:443/org/repo.git",
        ));
        assert_eq!(endpoint.host.as_deref(), Some("github.com"));
        assert_eq!(endpoint.transport, "https");
    }

    #[test]
    fn rejects_shell_metacharacters_in_parsed_host() {
        let ep = parse_remote_endpoint(Some("git@evil.host;whoami:org/repo.git"));
        assert_eq!(ep.host, None);
        assert_eq!(ep.transport, "ssh");

        let slash_ep = parse_remote_endpoint(Some("git@evil.host;rm -rf /:org/repo.git"));
        assert_eq!(slash_ep.host, None);
    }

    #[cfg(unix)]
    fn init_trusted_repo_with_ssh_remote(ssh_command: &str) -> tempfile::TempDir {
        use std::process::Command;
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .current_dir(dir.path())
                .args(args)
                .status()
                .expect("git should run");
            assert!(status.success(), "git {args:?} failed");
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.name", "Test User"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["remote", "add", "origin", "git@127.0.0.1:org/repo.git"]);
        run(&["config", "core.sshCommand", ssh_command]);
        let canonical = dir.path().canonicalize().unwrap();
        let canonical_str = canonical.to_str().unwrap();
        let preview = crate::repository_trust::inspect(canonical_str).unwrap();
        crate::repository_trust::grant(canonical_str, &preview.identity, false).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn ssh_prompt_fails_fast_with_batch_mode_and_custom_core_ssh_command() {
        use std::os::unix::fs::PermissionsExt;
        let script_dir = tempfile::tempdir().unwrap();
        let fake_ssh = script_dir.path().join("fake-ssh.sh");
        let args_log = script_dir.path().join("args.log");
        let env_log = script_dir.path().join("env.log");
        std::fs::write(
            &fake_ssh,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" > '{}'\nprintf 'SSH_ASKPASS_REQUIRE=%s\\nSSH_ASKPASS=%s\\n' \"${{SSH_ASKPASS_REQUIRE:-}}\" \"${{SSH_ASKPASS:-}}\" > '{}'\necho 'Host key verification failed.' >&2\nexit 255\n",
                args_log.display(),
                env_log.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let custom_ssh = format!("{} --custom-key /tmp/corp_id_ed25519", fake_ssh.display());
        let repo = init_trusted_repo_with_ssh_remote(&custom_ssh);
        let repo_path = repo.path().to_string_lossy().into_owned();

        let started = std::time::Instant::now();
        let err = crate::engine::git_writer::GitWriter::fetch(&repo_path, Some("origin"))
            .expect_err("host key failure should fail fast");
        let elapsed = started.elapsed();

        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "SSH prompt rejection took {:?}, expected < 2s",
            elapsed
        );
        assert_eq!(err.kind(), IpcErrorKind::RemoteHostKeyUntrusted);

        let recorded_args = std::fs::read_to_string(&args_log).unwrap();
        assert!(
            recorded_args.contains("--custom-key /tmp/corp_id_ed25519"),
            "custom core.sshCommand flags must be preserved: {recorded_args}"
        );
        assert!(
            recorded_args.contains("-o BatchMode=yes"),
            "BatchMode=yes must be injected: {recorded_args}"
        );
        assert!(
            !recorded_args.contains("StrictHostKeyChecking=no"),
            "StrictHostKeyChecking=no is strictly forbidden: {recorded_args}"
        );
        assert!(
            !recorded_args.contains("UserKnownHostsFile=/dev/null"),
            "UserKnownHostsFile=/dev/null is strictly forbidden: {recorded_args}"
        );

        let recorded_env = std::fs::read_to_string(&env_log).unwrap();
        assert!(recorded_env.contains("SSH_ASKPASS_REQUIRE=never"));
        assert!(recorded_env.contains("SSH_ASKPASS=\n"));
    }

    #[cfg(unix)]
    #[test]
    fn stalled_remote_fetch_cancels_and_releases_mutation_lock() {
        use std::os::unix::fs::PermissionsExt;
        let script_dir = tempfile::tempdir().unwrap();
        let fake_ssh = script_dir.path().join("stalled-ssh.sh");
        let marker = script_dir.path().join("started");
        std::fs::write(
            &fake_ssh,
            format!("#!/bin/sh\ntouch '{}'\nsleep 30\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let repo = init_trusted_repo_with_ssh_remote(&fake_ssh.to_string_lossy());
        let canonical = repo.path().canonicalize().unwrap();
        let repo_path = canonical.to_string_lossy().into_owned();

        let cancel_target = canonical.clone();
        let marker_wait = marker.clone();
        let canceller = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !marker_wait.exists() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "stalled remote process never started"
                );
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            let cancel_at = std::time::Instant::now();
            let count = crate::engine::git_cli::cancel_remote_op(&cancel_target);
            (count, cancel_at)
        });

        let err = crate::engine::git_writer::GitWriter::fetch(&repo_path, Some("origin"))
            .expect_err("cancelled fetch must return RemoteCancelled");
        let (cancelled_count, cancel_at) = canceller.join().unwrap();
        let release_elapsed = cancel_at.elapsed();

        assert_eq!(cancelled_count, 1, "one remote run should be signalled");
        assert_eq!(err.kind(), IpcErrorKind::RemoteCancelled);
        assert!(
            release_elapsed < std::time::Duration::from_secs(3),
            "lock release after cancel took {:?}, expected < 3s",
            release_elapsed
        );

        // Verify repo_mutation_lock is released immediately by running another
        // operation or checking lock acquisition.
        let follow_up = crate::engine::git_cli::git_text(&canonical, &["status", "--short"]);
        assert!(
            follow_up.is_ok(),
            "repo should be usable immediately after cancel"
        );
    }
}
