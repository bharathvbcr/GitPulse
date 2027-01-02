// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless Unix supervisor helper for `waylode-cred-broker`.
//!
//! Creates one `AF_UNIX` `socketpair` per authorized daemon (`wayloded`,
//! `waylode-mcp`, `manvi`, or dedicated `admin` rotation handle), spawns
//! `waylode-cred-broker` with `--client-fd <FD>:<SCOPES>` bindings (and zero
//! filesystem socket path), passes only the single bound client descriptor to
//! each authorized child via `WAYLODE_CRED_BROKER_FD` or
//! `MANVI_CRED_BROKER_FD` with `FD_CLOEXEC` discipline, enables strict
//! descriptor-only mode (`WAYLODE_CRED_BROKER_FD_ONLY=1` /
//! `MANVI_CRED_BROKER_FD_ONLY=1`), and strips all broker variables from
//! agent-lane children (`waylode-hook`, `waylode-ptyd`).

use crate::peer::DENIED_BINARIES;
use crate::protocol::Scope;
use crate::server::BoundScopes;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// All environment variables associated with credential broker handoff across
/// Waylode and Manvi. Stripped from every supervised child before setting only
/// the role-specific descriptor variables, and stripped unconditionally from
/// agent-lane processes.
pub const ALL_BROKER_ENV_VARS: &[&str] = &[
    "WAYLODE_CRED_BROKER_SOCKET",
    "WAYLODE_CRED_BROKER_FD",
    "WAYLODE_CRED_BROKER_TOKEN",
    "WAYLODE_CRED_BROKER_TOKEN_TRUST_ANCHOR",
    "WAYLODE_CRED_BROKER_TOKEN_CLAUDE_KEY",
    "WAYLODE_CRED_BROKER_TOKEN_FORGE_TOKEN",
    "WAYLODE_CRED_BROKER_FD_ONLY",
    "MANVI_CRED_BROKER_SOCKET",
    "MANVI_CRED_BROKER_FD",
    "MANVI_CRED_BROKER_TOKEN",
    "MANVI_CRED_BROKER_FD_ONLY",
];

/// Predefined supervised daemon roles and their least-privilege scope bindings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DaemonRole {
    /// `wayloded`: full daemon scopes (`trust_anchor,claude_key,forge_token,manvi_provider`).
    Wayloded,
    /// `waylode-mcp`: MCP scopes only (`claude_key,forge_token`).
    WaylodeMcp,
    /// `manvi`: Manvi provider scope only (`manvi_provider`).
    Manvi,
    /// Dedicated in-memory credential rotation descriptor (`admin`).
    Admin,
}

impl DaemonRole {
    /// Immutable scopes bound to this role's `socketpair` descriptor.
    pub fn bound_scopes(self) -> BoundScopes {
        match self {
            DaemonRole::Wayloded => BoundScopes::new(Scope::ALL, false),
            DaemonRole::WaylodeMcp => {
                BoundScopes::new([Scope::ClaudeKey, Scope::ForgeToken], false)
            }
            DaemonRole::Manvi => BoundScopes::new([Scope::ManviProvider], false),
            DaemonRole::Admin => BoundScopes::new([], true),
        }
    }

    /// Environment variable carrying the inherited client FD for this role.
    pub fn fd_env_var(self) -> &'static str {
        match self {
            DaemonRole::Manvi => "MANVI_CRED_BROKER_FD",
            DaemonRole::Wayloded | DaemonRole::WaylodeMcp | DaemonRole::Admin => {
                "WAYLODE_CRED_BROKER_FD"
            }
        }
    }

    /// Environment variable enabling strict descriptor-only mode for this role.
    pub fn fd_only_env_var(self) -> &'static str {
        match self {
            DaemonRole::Manvi => "MANVI_CRED_BROKER_FD_ONLY",
            DaemonRole::Wayloded | DaemonRole::WaylodeMcp | DaemonRole::Admin => {
                "WAYLODE_CRED_BROKER_FD_ONLY"
            }
        }
    }
}

/// Strips all Waylode and Manvi credential broker environment variables from `cmd`.
///
/// Must be called for every agent-lane child (`waylode-hook`, `waylode-ptyd`)
/// and before applying role-specific descriptor variables to authorized daemons.
pub fn strip_broker_env(cmd: &mut Command) {
    for var in ALL_BROKER_ENV_VARS {
        cmd.env_remove(var);
    }
}

/// Spawns an agent-lane child (`waylode-hook`, `waylode-ptyd`, etc.) with all
/// broker environment variables stripped and zero inherited broker descriptors.
pub fn spawn_agent_lane(cmd: &mut Command) -> Result<Child, String> {
    strip_broker_env(cmd);
    cmd.spawn()
        .map_err(|e| format!("failed spawning agent-lane child: {e}"))
}

/// Sets `FD_CLOEXEC` on `fd` so unrelated child processes never inherit it.
fn set_cloexec(fd: RawFd) -> Result<(), String> {
    // SAFETY: `fcntl(F_GETFD)` / `fcntl(F_SETFD)` on an owned open descriptor.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(format!(
            "fcntl(F_GETFD) failed for fd {fd}: {}",
            std::io::Error::last_os_error()
        ));
    }
    if (flags & libc::FD_CLOEXEC) == 0 {
        let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) };
        if rc < 0 {
            return Err(format!(
                "fcntl(F_SETFD, FD_CLOEXEC) failed for fd {fd}: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}

/// Clears `FD_CLOEXEC` on `fd`. Async-signal-safe for use inside `pre_exec`.
fn clear_cloexec_raw(fd: RawFd) -> std::io::Result<()> {
    // SAFETY: `fcntl` is async-signal-safe per POSIX.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) };
    if rc < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Running headless supervisor owning a spawned `waylode-cred-broker` process
/// and one unclaimed `socketpair` client end per configured [`DaemonRole`].
pub struct BrokerSupervisor {
    broker: Child,
    client_ends: BTreeMap<DaemonRole, UnixStream>,
}

impl BrokerSupervisor {
    /// Launches `waylode-cred-broker` in zero-filesystem-socket mode with one
    /// pre-connected `socketpair` per role in `roles`, injects `bundle_json`
    /// once over stdin, and waits for the broker's `"ready"` line on stdout.
    pub fn launch(
        broker_bin: &Path,
        bundle_json: &[u8],
        roles: &[DaemonRole],
    ) -> Result<Self, String> {
        if roles.is_empty() {
            return Err("at least one DaemonRole is required".into());
        }

        let mut server_ends: Vec<(DaemonRole, UnixStream, BoundScopes)> =
            Vec::with_capacity(roles.len());
        let mut client_ends: BTreeMap<DaemonRole, UnixStream> = BTreeMap::new();

        for &role in roles {
            if client_ends.contains_key(&role) {
                return Err(format!("duplicate DaemonRole {role:?}"));
            }
            let (server_end, client_end) =
                UnixStream::pair().map_err(|e| format!("socketpair failed: {e}"))?;
            set_cloexec(server_end.as_raw_fd())?;
            set_cloexec(client_end.as_raw_fd())?;
            server_ends.push((role, server_end, role.bound_scopes()));
            client_ends.insert(role, client_end);
        }

        let mut cmd = Command::new(broker_bin);
        strip_broker_env(&mut cmd);
        cmd.arg("--stdin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());

        let mut inherited_broker_fds: Vec<RawFd> = Vec::with_capacity(server_ends.len());
        for (_role, server_end, scopes) in &server_ends {
            let fd = server_end.as_raw_fd();
            inherited_broker_fds.push(fd);
            cmd.arg("--client-fd")
                .arg(format!("{fd}:{}", scopes.to_csv()));
        }

        // SAFETY: `pre_exec` only calls async-signal-safe `libc::fcntl` on the
        // exact server-end FDs being handed to `waylode-cred-broker`.
        unsafe {
            cmd.pre_exec(move || {
                for &fd in &inherited_broker_fds {
                    clear_cloexec_raw(fd)?;
                }
                Ok(())
            });
        }

        let mut broker = cmd
            .spawn()
            .map_err(|e| format!("failed spawning {}: {e}", broker_bin.display()))?;

        // Close all server ends in the supervisor immediately after spawning the broker.
        drop(server_ends);

        // Write the sealed bundle once to broker stdin and close EOF.
        if let Some(mut stdin) = broker.stdin.take() {
            stdin
                .write_all(bundle_json)
                .map_err(|e| format!("failed writing credential bundle to broker stdin: {e}"))?;
            stdin
                .flush()
                .map_err(|e| format!("failed flushing credential bundle to broker stdin: {e}"))?;
        }

        // Wait for the broker's non-secret readiness JSON line.
        let stdout = broker
            .stdout
            .take()
            .ok_or_else(|| "broker stdout pipe unavailable".to_string())?;
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|e| format!("failed reading broker readiness line: {e}"))?;
        if !line.contains("\"status\":\"ready\"") {
            let _ = broker.kill();
            let _ = broker.wait();
            return Err(format!(
                "waylode-cred-broker did not report ready (got: {})",
                line.trim()
            ));
        }

        Ok(Self {
            broker,
            client_ends,
        })
    }

    /// Takes the in-process client `UnixStream` for `role` (e.g. `DaemonRole::Admin`
    /// for in-memory rotation from the supervisor itself).
    pub fn take_client_stream(&mut self, role: DaemonRole) -> Option<UnixStream> {
        self.client_ends.remove(&role)
    }

    /// Spawns an authorized daemon child for `role`, handing it ONLY its single
    /// bound `socketpair` descriptor via `WAYLODE_CRED_BROKER_FD` (or
    /// `MANVI_CRED_BROKER_FD`) and enabling strict descriptor-only mode
    /// (`*_FD_ONLY=1`).
    ///
    /// Fails closed if `cmd`'s program basename is in [`DENIED_BINARIES`] or if
    /// `role`'s descriptor has already been claimed.
    pub fn spawn_daemon(&mut self, role: DaemonRole, cmd: &mut Command) -> Result<Child, String> {
        let prog_path = PathBuf::from(cmd.get_program());
        if let Some(name) = prog_path.file_name().and_then(|n| n.to_str()) {
            if DENIED_BINARIES.contains(&name) {
                return Err(format!(
                    "refusing to grant credential broker descriptor to denied binary '{name}'"
                ));
            }
        }

        let client_end = self
            .client_ends
            .remove(&role)
            .ok_or_else(|| format!("no unclaimed client descriptor for role {role:?}"))?;
        let client_fd = client_end.as_raw_fd();

        strip_broker_env(cmd);
        cmd.env(role.fd_env_var(), client_fd.to_string());
        cmd.env(role.fd_only_env_var(), "1");

        // SAFETY: `pre_exec` only calls async-signal-safe `libc::fcntl` on
        // `client_fd` so ONLY this child inherits ONLY its own socketpair end.
        unsafe {
            cmd.pre_exec(move || clear_cloexec_raw(client_fd));
        }

        let child = cmd
            .spawn()
            .map_err(|e| format!("failed spawning supervised daemon for {role:?}: {e}"))?;

        // Close the supervisor's copy of the client end immediately.
        drop(client_end);
        Ok(child)
    }

    /// Sends `SIGTERM` to the broker process and waits for clean exit with
    /// zeroized memory.
    pub fn shutdown(mut self) -> Result<std::process::ExitStatus, String> {
        self.client_ends.clear();
        let pid = self.broker.id() as libc::pid_t;
        // SAFETY: `pid` is our live child process ID.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
        self.broker
            .wait()
            .map_err(|e| format!("failed waiting for broker shutdown: {e}"))
    }
}

impl Drop for BrokerSupervisor {
    fn drop(&mut self) {
        self.client_ends.clear();
        if let Ok(None) = self.broker.try_wait() {
            let pid = self.broker.id() as libc::pid_t;
            // SAFETY: `pid` is our child process ID.
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
            let _ = self.broker.wait();
        }
    }
}
