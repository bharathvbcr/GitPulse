//! Cross-platform local IPC for forwarding agent touched-file hook reports
//! from `waylode-hook` to the running Waylode desktop app on macOS, Linux, and
//! Windows.
//!
//! Binds a loopback-only TCP listener (`127.0.0.1:0`) authenticated by a
//! per-launch 128-bit random token written to `<profile_dir>/touched-file-ipc.json`
//! (mode `0600` on Unix). Every connection is bounded in bytes and wall-clock
//! time so hook execution stays well within its 250 ms budget.

use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Endpoint descriptor file written inside the profile directory.
pub const ENDPOINT_FILE: &str = "touched-file-ipc.json";

/// Maximum serialized endpoint file size (bytes).
const MAX_ENDPOINT_BYTES: u64 = 4 * 1024;
/// Maximum serialized touched-file frame size (bytes).
const MAX_FRAME_BYTES: u64 = 16 * 1024;
/// Maximum path length accepted in a touched-file report.
const MAX_PATH_BYTES: usize = 4 * 1024;

/// On-disk endpoint metadata advertising the running app's loopback listener.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct EndpointDescriptor {
    port: u16,
    token: String,
    pid: u32,
}

/// Wire frame sent from `waylode-hook` to the running app when a tool modifies a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TouchedFileFrame {
    pub token: String,
    pub terminal_id: String,
    pub repo: String,
    pub path: String,
    pub artifact: bool,
}

impl TouchedFileFrame {
    fn validate(&self) -> Result<(), &'static str> {
        if self.token.is_empty() || self.token.len() > 128 {
            return Err("invalid token");
        }
        if !crate::alerts::bridge::valid_key(&self.terminal_id) {
            return Err("invalid terminal_id");
        }
        if self.repo.is_empty() || self.repo.len() > MAX_PATH_BYTES {
            return Err("invalid repo");
        }
        if self.path.is_empty() || self.path.len() > MAX_PATH_BYTES {
            return Err("invalid path");
        }
        Ok(())
    }
}

fn generate_token() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| format!("getrandom failed: {e}"))?;
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn write_endpoint_file(path: &Path, desc: &EndpointDescriptor) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create profile dir: {e}"))?;
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let body = serde_json::to_vec(desc).map_err(|e| format!("encode endpoint: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("open endpoint tmp: {e}"))?;
        f.write_all(&body)
            .map_err(|e| format!("write endpoint tmp: {e}"))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&tmp, &body).map_err(|e| format!("write endpoint tmp: {e}"))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("rename endpoint: {e}")
    })
}

fn read_endpoint_file(profile_dir: &Path) -> Option<EndpointDescriptor> {
    let path = profile_dir.join(ENDPOINT_FILE);
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_ENDPOINT_BYTES + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.is_empty() || buf.len() as u64 > MAX_ENDPOINT_BYTES {
        return None;
    }
    serde_json::from_slice(&buf).ok()
}

/// Running loopback listener handle; cleans up its descriptor file on drop.
pub struct TouchedIpcServer {
    endpoint_path: PathBuf,
    port: u16,
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl TouchedIpcServer {
    /// Starts the cross-platform loopback touched-file listener in `profile_dir`.
    pub fn start(
        profile_dir: &Path,
        on_report: impl Fn(TouchedFileFrame) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let listener = TcpListener::bind(addr).map_err(|e| format!("bind loopback: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("local_addr: {e}"))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking: {e}"))?;
        let token = generate_token()?;
        let endpoint_path = profile_dir.join(ENDPOINT_FILE);
        write_endpoint_file(
            &endpoint_path,
            &EndpointDescriptor {
                port,
                token: token.clone(),
                pid: std::process::id(),
            },
        )?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let callback = Arc::new(on_report);
        let join = std::thread::Builder::new()
            .name("touched-file-ipc".into())
            .spawn(move || {
                while !stop_flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _peer)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                            let mut line = String::new();
                            let mut reader = BufReader::new(stream.take(MAX_FRAME_BYTES));
                            if reader.read_line(&mut line).is_ok() && !line.is_empty() {
                                if let Ok(frame) =
                                    serde_json::from_str::<TouchedFileFrame>(line.trim())
                                {
                                    if frame.token == token && frame.validate().is_ok() {
                                        callback(frame);
                                    }
                                }
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(15));
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| format!("spawn touched-file-ipc thread: {e}"))?;

        Ok(Self {
            endpoint_path,
            port,
            stop,
            join: Some(join),
        })
    }
}

impl Drop for TouchedIpcServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.port);
        let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(50));
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
        if let Ok(raw) = std::fs::read(&self.endpoint_path) {
            if let Ok(desc) = serde_json::from_slice::<EndpointDescriptor>(&raw) {
                if desc.pid == std::process::id() && desc.port == self.port {
                    let _ = std::fs::remove_file(&self.endpoint_path);
                }
            }
        }
    }
}

/// Forwards one touched-file report to the running app's loopback IPC listener.
pub fn send_touched_file(
    profile_dir: &Path,
    terminal_id: &str,
    repo: &str,
    path: &str,
    artifact: bool,
    timeout: Duration,
) -> Result<(), String> {
    let desc =
        read_endpoint_file(profile_dir).ok_or_else(|| String::from("no touched-file endpoint"))?;
    let frame = TouchedFileFrame {
        token: desc.token,
        terminal_id: terminal_id.to_string(),
        repo: repo.to_string(),
        path: path.to_string(),
        artifact,
    };
    frame.validate().map_err(str::to_string)?;
    let mut payload = serde_json::to_vec(&frame).map_err(|e| format!("encode frame: {e}"))?;
    payload.push(b'\n');
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), desc.port);
    let mut stream =
        TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("connect loopback: {e}"))?;
    let _ = stream.set_write_timeout(Some(timeout));
    stream
        .write_all(&payload)
        .map_err(|e| format!("write frame: {e}"))?;
    let _ = stream.flush();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn round_trips_touched_file_report_over_cross_platform_ipc() {
        let profile = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let _server = TouchedIpcServer::start(profile.path(), move |frame| {
            let _ = tx.send(frame);
        })
        .expect("start listener");

        send_touched_file(
            profile.path(),
            "term-42-abcd",
            "/tmp/repo",
            "src/lib/mavi/reduce.ts",
            false,
            Duration::from_millis(200),
        )
        .expect("send frame");

        let got = rx
            .recv_timeout(Duration::from_secs(1))
            .expect("receive frame");
        assert_eq!(got.terminal_id, "term-42-abcd");
        assert_eq!(got.repo, "/tmp/repo");
        assert_eq!(got.path, "src/lib/mavi/reduce.ts");
        assert!(!got.artifact);
    }
}
