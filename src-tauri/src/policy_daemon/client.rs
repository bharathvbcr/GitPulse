//! Local IPC client used by hooks and `harness` to query `wayloded --policy-daemon`.

use super::ipc::{PolicyDaemonRequest, PolicyDaemonResponse, PolicyDaemonStatus};
use super::mdm::effective_policy_socket_path;
use super::server::fail_closed_verdict;
use crate::harness::policy::{HostScope, PolicyVerdict};
use std::path::Path;
use std::time::Duration;

/// Queries the local policy daemon for a file write verdict.
/// Fails closed if the daemon is unreachable, times out, or returns an error.
pub fn check_file(
    root: &str,
    path: &str,
    op: &str,
    scope: Option<&HostScope>,
    timeout: Duration,
) -> PolicyVerdict {
    let sock = effective_policy_socket_path();
    check_file_at(&sock, root, path, op, scope, timeout)
}

pub fn check_file_at(
    socket_path: &Path,
    root: &str,
    path: &str,
    op: &str,
    scope: Option<&HostScope>,
    timeout: Duration,
) -> PolicyVerdict {
    let req = PolicyDaemonRequest::CheckFile {
        root: root.to_string(),
        path: path.to_string(),
        op: op.to_string(),
        scope: scope.cloned(),
    };
    match round_trip(socket_path, &req, timeout) {
        Ok(PolicyDaemonResponse::Verdict { verdict }) => verdict,
        Ok(PolicyDaemonResponse::Error { message }) => {
            fail_closed_verdict(path, "mdm.daemon_error", message)
        }
        Ok(_) => fail_closed_verdict(
            path,
            "mdm.daemon_protocol_error",
            "unexpected response from local policy daemon",
        ),
        Err(err) => fail_closed_verdict(path, "mdm.daemon_unreachable", err),
    }
}

/// Queries the local policy daemon for a command verdict.
/// Fails closed if the daemon is unreachable, times out, or returns an error.
pub fn check_command(
    root: &str,
    command: &str,
    scope: Option<&HostScope>,
    allowed: &[String],
    timeout: Duration,
) -> PolicyVerdict {
    let sock = effective_policy_socket_path();
    check_command_at(&sock, root, command, scope, allowed, timeout)
}

pub fn check_command_at(
    socket_path: &Path,
    root: &str,
    command: &str,
    scope: Option<&HostScope>,
    allowed: &[String],
    timeout: Duration,
) -> PolicyVerdict {
    let req = PolicyDaemonRequest::CheckCommand {
        root: root.to_string(),
        command: command.to_string(),
        scope: scope.cloned(),
        allowed_commands: allowed.to_vec(),
    };
    match round_trip(socket_path, &req, timeout) {
        Ok(PolicyDaemonResponse::Verdict { verdict }) => verdict,
        Ok(PolicyDaemonResponse::Error { message }) => {
            fail_closed_verdict(command, "mdm.daemon_error", message)
        }
        Ok(_) => fail_closed_verdict(
            command,
            "mdm.daemon_protocol_error",
            "unexpected response from local policy daemon",
        ),
        Err(err) => fail_closed_verdict(command, "mdm.daemon_unreachable", err),
    }
}

/// Queries the local policy daemon for its current MDM bundle status.
pub fn status(timeout: Duration) -> Result<PolicyDaemonStatus, String> {
    let sock = effective_policy_socket_path();
    status_at(&sock, timeout)
}

pub fn status_at(socket_path: &Path, timeout: Duration) -> Result<PolicyDaemonStatus, String> {
    match round_trip(socket_path, &PolicyDaemonRequest::Status, timeout)? {
        PolicyDaemonResponse::Status { status } => Ok(status),
        PolicyDaemonResponse::Error { message } => Err(message),
        _ => Err("unexpected status response from local policy daemon".into()),
    }
}

#[cfg(unix)]
fn round_trip(
    socket_path: &Path,
    req: &PolicyDaemonRequest,
    timeout: Duration,
) -> Result<PolicyDaemonResponse, String> {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;

    let mut stream = UnixStream::connect(socket_path).map_err(|e| {
        format!(
            "local MDM policy daemon is unreachable at {}: {e}",
            socket_path.display()
        )
    })?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("set_read_timeout: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("set_write_timeout: {e}"))?;

    let encoded = serde_json::to_string(req).map_err(|e| format!("encode request: {e}"))?;
    stream
        .write_all(format!("{encoded}\n").as_bytes())
        .map_err(|e| format!("write to policy daemon: {e}"))?;
    stream
        .flush()
        .map_err(|e| format!("flush to policy daemon: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| format!("read from policy daemon: {e}"))?;
    if n == 0 {
        return Err("local MDM policy daemon closed connection without answering".into());
    }
    serde_json::from_str::<PolicyDaemonResponse>(line.trim())
        .map_err(|e| format!("invalid policy daemon response: {e}"))
}

#[cfg(not(unix))]
fn round_trip(
    socket_path: &Path,
    _req: &PolicyDaemonRequest,
    _timeout: Duration,
) -> Result<PolicyDaemonResponse, String> {
    Err(format!(
        "local MDM policy daemon IPC at {} is not supported on this platform",
        socket_path.display()
    ))
}
