//! Local NDJSON IPC protocol and peer credential inspection for the policy daemon.

use crate::harness::policy::{HostScope, PolicyVerdict};
use serde::{Deserialize, Serialize};

/// Maximum IPC request/response line length (256 KiB).
pub const MAX_IPC_LINE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PolicyDaemonRequest {
    CheckFile {
        root: String,
        path: String,
        op: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<HostScope>,
    },
    CheckCommand {
        root: String,
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<HostScope>,
        #[serde(default)]
        allowed_commands: Vec<String>,
    },
    Status,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyDaemonStatus {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    pub sidecar_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PolicyDaemonResponse {
    Verdict { verdict: PolicyVerdict },
    Status { status: PolicyDaemonStatus },
    Error { message: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerIdentity {
    pub uid: u32,
    pub pid: Option<u32>,
}

#[cfg(unix)]
pub fn read_peer_identity(stream: &std::os::unix::net::UnixStream) -> Result<PeerIdentity, String> {
    use std::os::unix::io::AsRawFd;
    let fd = stream.as_raw_fd();

    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast::<libc::c_void>(),
                &mut len,
            )
        };
        if rc != 0 {
            return Err(format!(
                "SO_PEERCRED failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        return Ok(PeerIdentity {
            uid: cred.uid,
            pid: u32::try_from(cred.pid).ok(),
        });
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        let rc = unsafe { libc::getpeereid(fd, &mut uid, &mut gid) };
        if rc != 0 {
            return Err(format!(
                "getpeereid failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        return Ok(PeerIdentity { uid, pid: None });
    }

    #[allow(unreachable_code)]
    Err("peer credential inspection is unsupported on this platform".into())
}
