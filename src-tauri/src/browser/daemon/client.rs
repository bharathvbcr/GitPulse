//! Client for talking to `waylode-browserd` over its user-only Unix socket.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::proto::DaemonRequest;

#[cfg(unix)]
mod imp {
    use std::io::{BufReader, ErrorKind};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use serde_json::Value;

    use super::super::proto::{read_frame, write_frame, DaemonRequest, DaemonResponse, Hello};
    use super::super::{socket_name, BINARY, BINARY_ENV, PROTOCOL};

    const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
    const IO_TIMEOUT: Duration = Duration::from_secs(30);

    fn find_daemon_binary() -> Result<PathBuf, String> {
        if let Some(env_bin) = std::env::var_os(BINARY_ENV) {
            let p = PathBuf::from(env_bin);
            if p.is_file() {
                return Ok(p);
            }
            return Err(format!(
                "{BINARY_ENV} points to a missing executable: {}",
                p.display()
            ));
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let sibling = dir.join(BINARY);
                if sibling.is_file() {
                    return Ok(sibling);
                }
                // Cargo test binaries live under target/debug/deps/, whereas
                // compiled bins live one level up in target/debug/.
                if let Some(parent) = dir.parent() {
                    let up = parent.join(BINARY);
                    if up.is_file() {
                        return Ok(up);
                    }
                }
            }
        }
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join(BINARY);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
        Err(format!(
            "could not find {BINARY} executable (build it with `cargo build --bin {BINARY}` or set {BINARY_ENV})"
        ))
    }

    fn spawn_daemon(profile_dir: &Path) -> Result<(), String> {
        let bin = find_daemon_binary()?;
        let args = [
            std::ffi::OsString::from("--dir"),
            profile_dir.as_os_str().to_os_string(),
        ];
        crate::procguard::spawn_detached(&bin, &args)
            .map_err(|e| format!("failed to spawn {}: {e}", bin.display()))?;
        Ok(())
    }

    fn send_on_stream(mut stream: UnixStream, req: &DaemonRequest) -> Result<Value, String> {
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        let read_clone = stream
            .try_clone()
            .map_err(|e| format!("clone unix stream: {e}"))?;
        let mut reader = BufReader::new(read_clone);

        let hello: Hello = read_frame(&mut reader)?;
        if hello.protocol != PROTOCOL {
            return Err(format!(
                "incompatible waylode-browserd protocol {} (expected {PROTOCOL})",
                hello.protocol
            ));
        }

        write_frame(&mut stream, req)?;
        let resp: DaemonResponse = read_frame(&mut reader)?;
        match resp {
            DaemonResponse::Ok { payload } => Ok(payload),
            DaemonResponse::Err { message } => Err(message),
        }
    }

    pub fn request_existing(profile_dir: &Path, req: &DaemonRequest) -> Result<Value, String> {
        let sock = profile_dir.join(socket_name(PROTOCOL));
        let stream = UnixStream::connect(&sock)
            .map_err(|e| format!("connect to waylode-browserd at {}: {e}", sock.display()))?;
        send_on_stream(stream, req)
    }

    pub fn request(profile_dir: &Path, req: &DaemonRequest) -> Result<Value, String> {
        let sock = profile_dir.join(socket_name(PROTOCOL));
        match UnixStream::connect(&sock) {
            Ok(stream) => return send_on_stream(stream, req),
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset
                ) => {}
            Err(e) => {
                return Err(format!(
                    "connect to waylode-browserd at {}: {e}",
                    sock.display()
                ));
            }
        }

        spawn_daemon(profile_dir)?;

        let deadline = Instant::now() + CONNECT_TIMEOUT;
        loop {
            match UnixStream::connect(&sock) {
                Ok(stream) => return send_on_stream(stream, req),
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(40));
                }
                Err(e) => {
                    return Err(format!(
                        "waylode-browserd did not become ready at {}: {e}",
                        sock.display()
                    ));
                }
            }
        }
    }
}

/// Sends a request to an already-running `waylode-browserd` without spawning one.
pub fn request_existing(profile_dir: &Path, req: &DaemonRequest) -> Result<Value, String> {
    #[cfg(unix)]
    {
        imp::request_existing(profile_dir, req)
    }
    #[cfg(not(unix))]
    {
        let _ = (profile_dir, req);
        Err("waylode-browserd Unix socket transport is not available on this platform".to_string())
    }
}

/// Sends a request to `waylode-browserd` in `profile_dir`, spawning the daemon
/// on demand if it is not yet listening.
pub fn request(profile_dir: &Path, req: &DaemonRequest) -> Result<Value, String> {
    #[cfg(unix)]
    {
        imp::request(profile_dir, req)
    }
    #[cfg(not(unix))]
    {
        let _ = (profile_dir, req);
        Err("waylode-browserd Unix socket transport is not available on this platform".to_string())
    }
}

/// Resolves the profile directory to contact for `waylode-browserd`.
pub fn profile_dir() -> Result<PathBuf, String> {
    super::default_dir()
        .ok_or_else(|| "Waylode's profile directory is unknown (no HOME)".to_string())
}
