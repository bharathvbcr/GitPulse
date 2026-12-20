// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Idle Docker Desktop freeze rule for Keep Awake.
//!
//! Only allows freezing Docker Desktop when:
//! 1. `~/.docker/run/docker.sock` exists and is a genuine Unix socket (`S_IFSOCK`,
//!    not a symlink or regular file);
//! 2. `docker --host unix://<socket> ps -q` (with a 5-second timeout) reports zero
//!    running containers;
//! 3. Both checks pass a second time immediately before `SIGSTOP` (TOCTOU guard)
//!    and no cancellation signal (lid open or session end) has fired.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// Timeout for `docker --host unix://<socket> ps -q`.
pub const DOCKER_PS_TIMEOUT: Duration = Duration::from_secs(5);

/// Docker Desktop macOS bundle identifier.
pub const DOCKER_BUNDLE_ID: &str = "com.docker.docker";

/// Outcome of evaluating the Docker idle rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockerDecision {
    FreezeAllowed,
    SkipSocketInvalid(String),
    SkipActiveContainers(usize),
    SkipProbeFailed(String),
    Cancelled,
}

impl DockerDecision {
    pub fn should_freeze(&self) -> bool {
        matches!(self, Self::FreezeAllowed)
    }
}

/// Abstraction over inspecting the Docker socket and running containers.
pub trait DockerProbing: Send + Sync {
    /// Verifies that `socket_path` exists and is a real Unix socket (`S_IFSOCK`, non-symlink).
    fn verify_socket(&self, socket_path: &Path) -> Result<(), String>;

    /// Lists running container IDs via `docker --host unix://<socket_path> ps -q`.
    fn running_container_ids(&self, socket_path: &Path) -> Result<Vec<String>, String>;
}

/// Default Docker socket path (`~/.docker/run/docker.sock`).
pub fn default_docker_socket_path() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|home| PathBuf::from(home).join(".docker/run/docker.sock"))
}

/// Parses `docker ps -q` stdout into non-empty container IDs.
pub fn parse_ps_q_output(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Live Docker probe using `symlink_metadata` (`S_IFSOCK`) and bounded `docker ps -q`.
#[derive(Debug, Default, Clone, Copy)]
pub struct LiveDockerProbe;

impl DockerProbing for LiveDockerProbe {
    fn verify_socket(&self, socket_path: &Path) -> Result<(), String> {
        let meta = std::fs::symlink_metadata(socket_path)
            .map_err(|e| format!("Docker socket {} unavailable: {e}", socket_path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "Refusing symlinked Docker socket {}",
                socket_path.display()
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileTypeExt;
            if !meta.file_type().is_socket() {
                return Err(format!(
                    "Docker socket {} is not a Unix domain socket (S_IFSOCK)",
                    socket_path.display()
                ));
            }
            Ok(())
        }
        #[cfg(not(unix))]
        {
            Err("Docker Unix socket checks are unsupported on this platform".into())
        }
    }

    fn running_container_ids(&self, socket_path: &Path) -> Result<Vec<String>, String> {
        let host = format!("unix://{}", socket_path.display());
        let program = resolve_docker_cli();
        let output = crate::engine::process::capture_command(
            program,
            &["--host", &host, "ps", "-q"],
            None,
            DOCKER_PS_TIMEOUT,
            &[],
        )
        .map_err(|e| format!("docker ps -q failed: {}", e.message()))?;

        if !output.success {
            return Err(format!(
                "docker ps -q exited {}: {}",
                output.status_code,
                output.stderr_text()
            ));
        }
        Ok(parse_ps_q_output(&output.stdout_text()))
    }
}

fn resolve_docker_cli() -> &'static str {
    for candidate in [
        "/Applications/Docker.app/Contents/Resources/bin/docker",
        "/opt/homebrew/bin/docker",
        "/usr/local/bin/docker",
    ] {
        if Path::new(candidate).is_file() {
            return candidate;
        }
    }
    "docker"
}

/// Evaluates the Docker idle rule with a pre-freeze double-check and cancellation support.
pub struct DockerRule<'a> {
    probe: &'a dyn DockerProbing,
    socket_path: PathBuf,
}

impl<'a> DockerRule<'a> {
    pub fn new(probe: &'a dyn DockerProbing, socket_path: PathBuf) -> Self {
        Self { probe, socket_path }
    }

    fn single_check(&self, is_cancelled: &dyn Fn() -> bool) -> DockerDecision {
        if is_cancelled() {
            return DockerDecision::Cancelled;
        }
        if let Err(reason) = self.probe.verify_socket(&self.socket_path) {
            return DockerDecision::SkipSocketInvalid(reason);
        }
        if is_cancelled() {
            return DockerDecision::Cancelled;
        }
        match self.probe.running_container_ids(&self.socket_path) {
            Ok(ids) if ids.is_empty() => {
                if is_cancelled() {
                    DockerDecision::Cancelled
                } else {
                    DockerDecision::FreezeAllowed
                }
            }
            Ok(ids) => DockerDecision::SkipActiveContainers(ids.len()),
            Err(reason) => DockerDecision::SkipProbeFailed(reason),
        }
    }

    /// Runs the initial check and, if idle, immediately performs the pre-SIGSTOP
    /// double-check. Any cancellation (lid open or session end) aborts before freeze.
    pub fn evaluate_with_double_check(&self, is_cancelled: &dyn Fn() -> bool) -> DockerDecision {
        let first = self.single_check(is_cancelled);
        if first != DockerDecision::FreezeAllowed {
            return first;
        }
        // Double-check immediately before SIGSTOP to close TOCTOU window where
        // a container starts between candidate selection and signalling.
        self.single_check(is_cancelled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct FakeDockerProbe {
        socket_ok: Result<(), String>,
        ps_results: Mutex<VecDeque<Result<Vec<String>, String>>>,
        calls: AtomicUsize,
    }

    impl FakeDockerProbe {
        fn new(
            socket_ok: Result<(), String>,
            ps_results: Vec<Result<Vec<String>, String>>,
        ) -> Self {
            Self {
                socket_ok,
                ps_results: Mutex::new(ps_results.into()),
                calls: AtomicUsize::new(0),
            }
        }
    }

    impl DockerProbing for FakeDockerProbe {
        fn verify_socket(&self, _socket_path: &Path) -> Result<(), String> {
            self.socket_ok.clone()
        }

        fn running_container_ids(&self, _socket_path: &Path) -> Result<Vec<String>, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.ps_results
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Ok(Vec::new()))
        }
    }

    #[test]
    fn live_probe_rejects_regular_file_and_symlink_not_socket() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("docker.sock");
        std::fs::write(&file, b"not a socket").unwrap();

        let probe = LiveDockerProbe;
        let err = probe.verify_socket(&file).unwrap_err();
        // A Unix domain socket check exists only on Unix; elsewhere the probe
        // refuses every path as unsupported rather than trusting it.
        #[cfg(unix)]
        assert!(err.contains("not a Unix domain socket"), "{err}");
        #[cfg(not(unix))]
        assert!(err.contains("unsupported on this platform"), "{err}");

        #[cfg(unix)]
        {
            let link = dir.path().join("link.sock");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            let err = probe.verify_socket(&link).unwrap_err();
            assert!(err.contains("symlink"));
        }

        #[cfg(unix)]
        {
            use std::os::unix::net::UnixListener;
            let real_sock = dir.path().join("real.sock");
            let _listener = UnixListener::bind(&real_sock).unwrap();
            assert!(probe.verify_socket(&real_sock).is_ok());
        }
    }

    #[test]
    fn double_check_blocks_container_started_between_checks() {
        let probe = FakeDockerProbe::new(Ok(()), vec![Ok(vec![]), Ok(vec!["abc123".into()])]);
        let rule = DockerRule::new(&probe, PathBuf::from("/tmp/fake.sock"));
        let decision = rule.evaluate_with_double_check(&|| false);
        assert_eq!(decision, DockerDecision::SkipActiveContainers(1));
        assert_eq!(probe.calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn probe_error_fails_closed_and_cancellation_aborts() {
        let err_probe = FakeDockerProbe::new(Ok(()), vec![Err("timeout".into())]);
        let rule = DockerRule::new(&err_probe, PathBuf::from("/tmp/fake.sock"));
        assert!(matches!(
            rule.evaluate_with_double_check(&|| false),
            DockerDecision::SkipProbeFailed(_)
        ));

        let cancelled = AtomicBool::new(false);
        let ok_probe = FakeDockerProbe::new(Ok(()), vec![Ok(vec![]), Ok(vec![])]);
        let rule2 = DockerRule::new(&ok_probe, PathBuf::from("/tmp/fake.sock"));
        let decision = rule2.evaluate_with_double_check(&|| {
            if ok_probe.calls.load(Ordering::SeqCst) >= 1 {
                cancelled.store(true, Ordering::SeqCst);
            }
            cancelled.load(Ordering::SeqCst)
        });
        assert_eq!(decision, DockerDecision::Cancelled);
    }

    #[test]
    fn both_checks_idle_allows_freeze() {
        let probe = FakeDockerProbe::new(Ok(()), vec![Ok(vec![]), Ok(vec![])]);
        let rule = DockerRule::new(&probe, PathBuf::from("/tmp/fake.sock"));
        assert_eq!(
            rule.evaluate_with_double_check(&|| false),
            DockerDecision::FreezeAllowed
        );
        assert_eq!(probe.calls.load(Ordering::SeqCst), 2);
    }
}
