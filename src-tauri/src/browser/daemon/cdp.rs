//! Headless Chrome/Chromium manager and pure-Rust CDP WebSocket backend.
//!
//! Security guarantees:
//! - Chrome binds DevTools strictly to `127.0.0.1:0` (ephemeral loopback port)
//!   with an unguessable browser UUID path and an ephemeral `0700` profile dir.
//! - Each browser session gets an isolated, non-persistent `BrowserContext`
//!   (`Target.createBrowserContext({ disposeOnDetach: true })`).
//! - Every `Document` navigation (main frame, iframes, redirects) is
//!   intercepted via CDP `Fetch.enable` and validated against
//!   [`crate::browser::policy::check_loopback`]; non-loopback navigations are
//!   failed with `BlockedByClient`.
//! - Downloads are denied (`Browser.setDownloadBehavior("deny")`) and popups
//!   created in managed contexts are immediately closed (`Target.closeTarget`).
//! - All inspection and patching uses structured CDP `DOM`, `CSS`,
//!   `Accessibility`, and `Page` commands — never arbitrary `Runtime.evaluate`.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

use crate::browser::patch::{
    escape_html_text, merge_class_list, merge_inline_style, BrowserPatchOps,
};
use crate::browser::policy;
use crate::browser::redact::{
    clean_str, is_sensitive_input, sanitize_attributes, sanitize_free_text, sanitize_html_snippet,
    sanitize_url, MAX_TEXT_CHARS,
};
use crate::browser::{
    cap, BrowserBoxModel, BrowserBoxSides, BrowserComputedStyles, BrowserElementNode,
    BrowserElementPick, BrowserElementRect, MAX_TITLE_CHARS, MAX_URL_CHARS,
};

use super::proto::{InspectParams, PatchResult, SnapshotResult};
use super::CHROME_ENV;
#[cfg(test)]
use super::{DEFAULT_VIEWPORT_HEIGHT, DEFAULT_VIEWPORT_WIDTH};

/// Metadata returned by a backend when a new isolated browser session opens.
#[derive(Clone, Debug)]
pub struct OpenedContext {
    pub backend_handle: String,
    pub url: String,
    pub title: String,
    pub viewport_width: u32,
    pub viewport_height: u32,
}

/// Pluggable browser engine backend (production: [`CdpBackend`], tests: mock).
pub trait BrowserBackend: Send + Sync {
    fn open_context(
        &self,
        session_id: &str,
        url: &str,
        viewport_width: u32,
        viewport_height: u32,
    ) -> Result<OpenedContext, String>;

    fn inspect(
        &self,
        backend_handle: &str,
        params: &InspectParams,
    ) -> Result<BrowserElementPick, String>;

    fn snapshot(
        &self,
        session_id: &str,
        repo_path: &str,
        backend_handle: &str,
    ) -> Result<SnapshotResult, String>;

    fn patch(
        &self,
        session_id: &str,
        repo_path: &str,
        backend_handle: &str,
        selector: &str,
        ops: &BrowserPatchOps,
    ) -> Result<PatchResult, String>;

    fn close_context(&self, backend_handle: &str) -> Result<(), String>;

    /// Returns `false` if the underlying browser process or handle is gone so
    /// the daemon can evict stale session records and reclaim capacity.
    fn is_handle_alive(&self, _backend_handle: &str) -> bool {
        true
    }
}

/// Discovers a local Chrome or Chromium executable.
pub fn find_chrome_binary(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!(
            "specified Chrome binary does not exist: {}",
            p.display()
        ));
    }
    if let Some(env_path) = std::env::var_os(CHROME_ENV) {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Ok(p);
        }
        return Err(format!(
            "{CHROME_ENV} points to a missing file: {}",
            p.display()
        ));
    }

    let candidates: &[&str] = &[
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/snap/bin/chromium",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    ];
    for candidate in candidates {
        let p = Path::new(candidate);
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
    }

    // Fallback: search PATH for common Chrome/Chromium names.
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in [
                "google-chrome",
                "google-chrome-stable",
                "chromium",
                "chromium-browser",
            ] {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }

    Err(format!(
        "no local Chrome or Chromium binary found; install Chrome/Chromium or set {CHROME_ENV}"
    ))
}

struct PendingCmd {
    tx: oneshot::Sender<Result<Value, String>>,
}

struct OutgoingCmd {
    id: u64,
    session_id: Option<String>,
    method: String,
    params: Value,
    reply: Option<oneshot::Sender<Result<Value, String>>>,
}

#[derive(Default)]
struct SharedCdpState {
    managed_contexts: HashSet<String>,
    context_primary_target: HashMap<String, String>,
    load_waiters: HashMap<String, Vec<oneshot::Sender<()>>>,
    blocked_navigations: HashMap<String, Vec<String>>,
}

struct CdpSessionHandle {
    browser_context_id: String,
    target_id: String,
    cdp_session_id: String,
    viewport_width: u32,
    viewport_height: u32,
    current_url: String,
}

struct LiveChrome {
    child: Child,
    user_data_dir: PathBuf,
    cmd_tx: mpsc::UnboundedSender<OutgoingCmd>,
    next_id: AtomicU64,
    shared: Arc<Mutex<SharedCdpState>>,
}

impl Drop for LiveChrome {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.user_data_dir);
    }
}

/// Production CDP backend backed by a lazily started headless Chrome/Chromium process.
pub struct CdpBackend {
    chrome_override: Option<PathBuf>,
    runtime: tokio::runtime::Runtime,
    live: Mutex<Option<Arc<LiveChrome>>>,
    sessions: Mutex<HashMap<String, CdpSessionHandle>>,
    next_handle: AtomicU64,
}

impl CdpBackend {
    pub fn new(chrome_override: Option<PathBuf>) -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("waylode-browserd-cdp")
            .build()
            .map_err(|e| format!("failed to build CDP tokio runtime: {e}"))?;
        Ok(Self {
            chrome_override,
            runtime,
            live: Mutex::new(None),
            sessions: Mutex::new(HashMap::new()),
            next_handle: AtomicU64::new(1),
        })
    }

    fn ensure_chrome(&self) -> Result<Arc<LiveChrome>, String> {
        let mut guard = self.live.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.as_ref() {
            if !existing.cmd_tx.is_closed() {
                return Ok(Arc::clone(existing));
            }
            // The previous Chrome process or CDP connection died; drop all
            // stale session handles tied to that dead instance before launching
            // a replacement so callers never hit stale CDP session IDs.
            self.sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
        }
        let chrome_bin = find_chrome_binary(self.chrome_override.as_deref())?;
        let started = self.launch_chrome(&chrome_bin)?;
        let arc = Arc::new(started);
        *guard = Some(Arc::clone(&arc));
        Ok(arc)
    }

    fn is_linux_sandbox_launch_error(err: &str) -> bool {
        let lower = err.to_ascii_lowercase();
        lower.contains("no usable sandbox")
            || lower.contains("failed to move to new namespace")
            || lower.contains("setuid_sandbox_host")
            || lower.contains("zygote_host_impl_linux")
            || lower.contains("running as root without --no-sandbox")
    }

    fn launch_chrome(&self, chrome_bin: &Path) -> Result<LiveChrome, String> {
        let needs_no_sandbox = cfg!(target_os = "linux")
            && (Path::new("/.dockerenv").exists()
                || Path::new("/run/.containerenv").exists()
                || std::env::var_os("WAYLODE_CHROME_NO_SANDBOX").is_some());

        match self.try_launch_chrome(chrome_bin, needs_no_sandbox) {
            Ok(live) => Ok(live),
            Err(first_err)
                if cfg!(target_os = "linux")
                    && !needs_no_sandbox
                    && Self::is_linux_sandbox_launch_error(&first_err) =>
            {
                // Retry once with --no-sandbox only when Chrome explicitly
                // reports that Linux user-namespace / setuid sandboxing is
                // unavailable in this environment.
                self.try_launch_chrome(chrome_bin, true)
                    .map_err(|second_err| {
                        format!("{first_err}; retry with --no-sandbox: {second_err}")
                    })
            }
            Err(e) => Err(e),
        }
    }

    fn try_launch_chrome(&self, chrome_bin: &Path, no_sandbox: bool) -> Result<LiveChrome, String> {
        let user_data_dir = create_ephemeral_profile_dir()?;
        let mut cmd = Command::new(chrome_bin);
        cmd.arg("--headless=new")
            .arg("--disable-gpu")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-extensions")
            .arg("--disable-background-networking")
            .arg("--disable-sync")
            .arg("--disable-dev-shm-usage")
            .arg("--mute-audio")
            .arg("--remote-debugging-address=127.0.0.1")
            .arg("--remote-debugging-port=0")
            .arg(format!("--user-data-dir={}", user_data_dir.display()))
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if no_sandbox {
            cmd.arg("--no-sandbox");
        }

        let mut child = crate::procguard::LockedSpawn::spawn_locked(&mut cmd).map_err(|e| {
            let _ = std::fs::remove_dir_all(&user_data_dir);
            format!("failed to spawn {}: {e}", chrome_bin.display())
        })?;

        let stderr = child.stderr.take().ok_or_else(|| {
            let _ = child.kill();
            let _ = std::fs::remove_dir_all(&user_data_dir);
            "Chrome stderr pipe unavailable".to_string()
        })?;

        let (ws_tx, ws_rx) = std::sync::mpsc::channel::<Result<String, String>>();
        std::thread::Builder::new()
            .name("waylode-browserd-chrome-stderr".into())
            .spawn(move || {
                let reader = BufReader::new(stderr);
                let mut sent = false;
                let mut tail = String::new();
                for line in reader.lines().map_while(Result::ok) {
                    if !sent {
                        if let Some(pos) = line.find("DevTools listening on ") {
                            let url = line[pos + "DevTools listening on ".len()..]
                                .trim()
                                .to_string();
                            let _ = ws_tx.send(Ok(url));
                            sent = true;
                        } else if tail.len() < 2048 {
                            if !tail.is_empty() {
                                tail.push_str(" | ");
                            }
                            tail.push_str(line.trim());
                        }
                    }
                }
                if !sent {
                    let msg = if tail.is_empty() {
                        "Chrome exited before publishing a DevTools WebSocket endpoint".to_string()
                    } else {
                        format!(
                            "Chrome exited before publishing a DevTools WebSocket endpoint: {tail}"
                        )
                    };
                    let _ = ws_tx.send(Err(msg));
                }
            })
            .map_err(|e| {
                let _ = child.kill();
                let _ = std::fs::remove_dir_all(&user_data_dir);
                format!("spawn stderr reader: {e}")
            })?;

        let ws_url = match ws_rx.recv_timeout(Duration::from_secs(12)) {
            Ok(Ok(url)) => url,
            Ok(Err(e)) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_dir_all(&user_data_dir);
                return Err(e);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_dir_all(&user_data_dir);
                return Err("timed out waiting for Chrome DevTools endpoint".to_string());
            }
        };

        // Defense-in-depth: confirm Chrome bound strictly to 127.0.0.1.
        let parsed = url::Url::parse(&ws_url)
            .map_err(|e| format!("invalid DevTools URL {ws_url:?}: {e}"))?;
        if parsed.scheme() != "ws" || parsed.host_str() != Some("127.0.0.1") {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(&user_data_dir);
            return Err(format!(
                "refusing non-loopback DevTools endpoint {ws_url:?}"
            ));
        }

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<OutgoingCmd>();
        let shared = Arc::new(Mutex::new(SharedCdpState::default()));
        let shared_bg = Arc::clone(&shared);
        let cmd_tx_bg = cmd_tx.clone();

        let connect_result: Result<(), String> = self.runtime.block_on(async move {
            let (ws_stream, _) = tokio_tungstenite::connect_async(&ws_url)
                .await
                .map_err(|e| format!("connect CDP WebSocket {ws_url}: {e}"))?;
            let (mut ws_sink, mut ws_read) = ws_stream.split();

            tokio::spawn(async move {
                let mut pending: HashMap<u64, PendingCmd> = HashMap::new();
                let mut bg_id: u64 = 1_000_000_000;

                loop {
                    tokio::select! {
                        Some(cmd) = cmd_rx.recv() => {
                            let mut msg = json!({
                                "id": cmd.id,
                                "method": cmd.method,
                                "params": cmd.params,
                            });
                            if let Some(sid) = cmd.session_id {
                                msg["sessionId"] = json!(sid);
                            }
                            if let Some(reply) = cmd.reply {
                                pending.insert(cmd.id, PendingCmd { tx: reply });
                            }
                            if ws_sink.send(Message::Text(msg.to_string().into())).await.is_err() {
                                break;
                            }
                        }
                        frame = ws_read.next() => {
                            let Some(Ok(msg)) = frame else {
                                break;
                            };
                            let text = match msg {
                                Message::Text(t) => t.to_string(),
                                Message::Close(_) => break,
                                _ => continue,
                            };
                            let Ok(val) = serde_json::from_str::<Value>(&text) else {
                                continue;
                            };
                            if let Some(id) = val.get("id").and_then(Value::as_u64) {
                                if let Some(p) = pending.remove(&id) {
                                    if let Some(err) = val.get("error") {
                                        let msg = err
                                            .get("message")
                                            .and_then(Value::as_str)
                                            .unwrap_or("CDP command error")
                                            .to_string();
                                        let _ = p.tx.send(Err(msg));
                                    } else {
                                        let res = val.get("result").cloned().unwrap_or(Value::Null);
                                        let _ = p.tx.send(Ok(res));
                                    }
                                }
                                continue;
                            }

                            // Event handling
                            let method = val.get("method").and_then(Value::as_str).unwrap_or("");
                            let session_id = val.get("sessionId").and_then(Value::as_str).map(ToOwned::to_owned);
                            let params = val.get("params").cloned().unwrap_or(Value::Null);

                            match method {
                                "Fetch.requestPaused" => {
                                    let req_id = params.get("requestId").and_then(Value::as_str).unwrap_or("").to_string();
                                    let req_url = params
                                        .pointer("/request/url")
                                        .and_then(Value::as_str)
                                        .unwrap_or("");
                                    let allowed = policy::check_loopback(req_url).is_ok();
                                    bg_id += 1;
                                    if allowed {
                                        let _ = cmd_tx_bg.send(OutgoingCmd {
                                            id: bg_id,
                                            session_id,
                                            method: "Fetch.continueRequest".to_string(),
                                            params: json!({ "requestId": req_id }),
                                            reply: None,
                                        });
                                    } else {
                                        if let Some(ref sid) = session_id {
                                            if let Ok(mut st) = shared_bg.lock() {
                                                st.blocked_navigations
                                                    .entry(sid.clone())
                                                    .or_default()
                                                    .push(cap(req_url, MAX_URL_CHARS));
                                            }
                                        }
                                        let _ = cmd_tx_bg.send(OutgoingCmd {
                                            id: bg_id,
                                            session_id,
                                            method: "Fetch.failRequest".to_string(),
                                            params: json!({
                                                "requestId": req_id,
                                                "errorReason": "BlockedByClient",
                                            }),
                                            reply: None,
                                        });
                                    }
                                }
                                "Target.targetCreated" => {
                                    let target_id = params
                                        .pointer("/targetInfo/targetId")
                                        .and_then(Value::as_str)
                                        .unwrap_or("");
                                    let ctx_id = params
                                        .pointer("/targetInfo/browserContextId")
                                        .and_then(Value::as_str)
                                        .unwrap_or("");
                                    let opener_id = params
                                        .pointer("/targetInfo/openerId")
                                        .and_then(Value::as_str);
                                    let should_close = if let Ok(st) = shared_bg.lock() {
                                        st.managed_contexts.contains(ctx_id)
                                            && !target_id.is_empty()
                                            && (opener_id.is_some()
                                                || st
                                                    .context_primary_target
                                                    .get(ctx_id)
                                                    .is_some_and(|primary| primary != target_id))
                                    } else {
                                        false
                                    };
                                    if should_close && !target_id.is_empty() {
                                        bg_id += 1;
                                        let _ = cmd_tx_bg.send(OutgoingCmd {
                                            id: bg_id,
                                            session_id: None,
                                            method: "Target.closeTarget".to_string(),
                                            params: json!({ "targetId": target_id }),
                                            reply: None,
                                        });
                                    }
                                }
                                "Page.loadEventFired" | "Page.frameStoppedLoading" => {
                                    if let Some(sid) = session_id {
                                        if let Ok(mut st) = shared_bg.lock() {
                                            if let Some(waiters) = st.load_waiters.remove(&sid) {
                                                for w in waiters {
                                                    let _ = w.send(());
                                                }
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            });
            Ok(())
        });

        if let Err(e) = connect_result {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(&user_data_dir);
            return Err(e);
        }

        let live = LiveChrome {
            child,
            user_data_dir,
            cmd_tx,
            next_id: AtomicU64::new(1),
            shared,
        };

        // Enable target discovery so popup targets in managed contexts are caught and closed.
        self.cdp_call(
            &live,
            None,
            "Target.setDiscoverTargets",
            json!({ "discover": true }),
        )?;

        Ok(live)
    }

    fn cdp_call(
        &self,
        live: &LiveChrome,
        session_id: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        let id = live.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        live.cmd_tx
            .send(OutgoingCmd {
                id,
                session_id: session_id.map(ToOwned::to_owned),
                method: method.to_string(),
                params,
                reply: Some(tx),
            })
            .map_err(|_| "CDP connection is closed".to_string())?;
        self.runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(15), rx)
                .await
                .map_err(|_| format!("CDP call {method} timed out"))?
                .map_err(|_| format!("CDP call {method} dropped"))?
        })
    }

    fn get_session_handle(
        &self,
        backend_handle: &str,
    ) -> Result<(String, u32, u32, String), String> {
        let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let h = guard
            .get(backend_handle)
            .ok_or_else(|| "browser session is not open".to_string())?;
        Ok((
            h.cdp_session_id.clone(),
            h.viewport_width,
            h.viewport_height,
            h.current_url.clone(),
        ))
    }

    fn extract_page_title(&self, live: &LiveChrome, cdp_sid: &str) -> String {
        let Ok(doc) = self.cdp_call(
            live,
            Some(cdp_sid),
            "DOM.getDocument",
            json!({ "depth": 2 }),
        ) else {
            return String::new();
        };
        let root_id = doc
            .pointer("/root/nodeId")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if root_id == 0 {
            return String::new();
        }
        let Ok(q) = self.cdp_call(
            live,
            Some(cdp_sid),
            "DOM.querySelector",
            json!({ "nodeId": root_id, "selector": "title" }),
        ) else {
            return String::new();
        };
        let title_id = q.get("nodeId").and_then(Value::as_i64).unwrap_or(0);
        if title_id == 0 {
            return String::new();
        }
        let Ok(desc) = self.cdp_call(
            live,
            Some(cdp_sid),
            "DOM.describeNode",
            json!({ "nodeId": title_id, "depth": 1 }),
        ) else {
            return String::new();
        };
        let raw_title = extract_text_from_node(&desc["node"]);
        sanitize_free_text(&raw_title, MAX_TITLE_CHARS)
    }

    fn current_frame_url(&self, live: &LiveChrome, cdp_sid: &str, fallback: &str) -> String {
        self.cdp_call(live, Some(cdp_sid), "Page.getFrameTree", json!({}))
            .ok()
            .and_then(|v| {
                v.pointer("/frameTree/frame/url")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| fallback.to_string())
    }
}

impl BrowserBackend for CdpBackend {
    fn open_context(
        &self,
        _session_id: &str,
        url: &str,
        viewport_width: u32,
        viewport_height: u32,
    ) -> Result<OpenedContext, String> {
        let checked = policy::check_loopback(url)?.to_string();
        let vw = viewport_width.clamp(320, 3840);
        let vh = viewport_height.clamp(240, 2160);
        let live = self.ensure_chrome()?;

        // 1. Isolated, non-persistent browser context.
        let ctx_res = self.cdp_call(
            &live,
            None,
            "Target.createBrowserContext",
            json!({ "disposeOnDetach": true }),
        )?;
        let browser_context_id = ctx_res
            .get("browserContextId")
            .and_then(Value::as_str)
            .ok_or("CDP createBrowserContext returned no browserContextId")?
            .to_string();

        if let Ok(mut st) = live.shared.lock() {
            st.managed_contexts.insert(browser_context_id.clone());
        }

        // Guard ensures any error after context creation disposes the context
        // and cleans up tracking maps until ownership moves into `self.sessions`.
        let mut guard = OpenContextGuard {
            backend: self,
            live: &live,
            browser_context_id: browser_context_id.clone(),
            target_id: None,
            cdp_sid: None,
            armed: true,
        };

        // 2. Deny all downloads in this context.
        self.cdp_call(
            &live,
            None,
            "Browser.setDownloadBehavior",
            json!({
                "behavior": "deny",
                "browserContextId": browser_context_id,
            }),
        )?;

        // 3. Create target on about:blank first so Fetch interception is active before navigating.
        let target_res = self.cdp_call(
            &live,
            None,
            "Target.createTarget",
            json!({
                "url": "about:blank",
                "browserContextId": browser_context_id,
                "width": vw,
                "height": vh,
            }),
        )?;
        let target_id = target_res
            .get("targetId")
            .and_then(Value::as_str)
            .ok_or("CDP createTarget returned no targetId")?
            .to_string();
        guard.target_id = Some(target_id.clone());

        if let Ok(mut st) = live.shared.lock() {
            st.context_primary_target
                .insert(browser_context_id.clone(), target_id.clone());
        }

        let attach_res = self.cdp_call(
            &live,
            None,
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
        )?;
        let cdp_sid = attach_res
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or("CDP attachToTarget returned no sessionId")?
            .to_string();
        guard.cdp_sid = Some(cdp_sid.clone());

        // 4. Enable domains + Fetch interception for every Document navigation.
        self.cdp_call(&live, Some(&cdp_sid), "Page.enable", json!({}))?;
        self.cdp_call(&live, Some(&cdp_sid), "DOM.enable", json!({}))?;
        self.cdp_call(&live, Some(&cdp_sid), "CSS.enable", json!({}))?;
        let _ = self.cdp_call(&live, Some(&cdp_sid), "Accessibility.enable", json!({}));
        self.cdp_call(
            &live,
            Some(&cdp_sid),
            "Fetch.enable",
            json!({
                "patterns": [
                    { "resourceType": "Document", "requestStage": "Request" }
                ]
            }),
        )?;
        let _ = self.cdp_call(
            &live,
            Some(&cdp_sid),
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": vw,
                "height": vh,
                "deviceScaleFactor": 1,
                "mobile": false,
            }),
        );

        // 5. Navigate and wait for load.
        let (load_tx, load_rx) = oneshot::channel();
        if let Ok(mut st) = live.shared.lock() {
            st.blocked_navigations.remove(&cdp_sid);
            st.load_waiters
                .entry(cdp_sid.clone())
                .or_default()
                .push(load_tx);
        }

        let nav_res = self.cdp_call(
            &live,
            Some(&cdp_sid),
            "Page.navigate",
            json!({ "url": checked }),
        )?;
        if let Some(err_text) = nav_res.get("errorText").and_then(Value::as_str) {
            return Err(format!("navigation failed: {err_text}"));
        }

        if checked != "about:blank" {
            let _ = self
                .runtime
                .block_on(async { tokio::time::timeout(Duration::from_secs(8), load_rx).await });
        }

        // Check whether Fetch intercepted and blocked a redirect to a non-loopback host.
        let blocked = live
            .shared
            .lock()
            .ok()
            .and_then(|mut st| st.blocked_navigations.remove(&cdp_sid))
            .unwrap_or_default();
        if let Some(first_blocked) = blocked.first() {
            // Check if the main frame itself failed to load due to a blocked redirect.
            let actual = self.current_frame_url(&live, &cdp_sid, &checked);
            if actual == "about:blank"
                || actual.starts_with("chrome-error://")
                || policy::check_loopback(&actual).is_err()
            {
                return Err(format!(
                    "navigation blocked by loopback policy: {first_blocked:?} is not a loopback address"
                ));
            }
        }

        let final_url = self.current_frame_url(&live, &cdp_sid, &checked);
        if policy::check_loopback(&final_url).is_err() {
            return Err(format!(
                "navigation landed on non-loopback URL {final_url:?}; refused"
            ));
        }

        let title = self.extract_page_title(&live, &cdp_sid);
        let handle_id = format!("cdp-{}", self.next_handle.fetch_add(1, Ordering::Relaxed));
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                handle_id.clone(),
                CdpSessionHandle {
                    browser_context_id,
                    target_id,
                    cdp_session_id: cdp_sid,
                    viewport_width: vw,
                    viewport_height: vh,
                    current_url: final_url.clone(),
                },
            );
        guard.armed = false;

        Ok(OpenedContext {
            backend_handle: handle_id,
            url: sanitize_url(&final_url),
            title,
            viewport_width: vw,
            viewport_height: vh,
        })
    }

    fn inspect(
        &self,
        backend_handle: &str,
        params: &InspectParams,
    ) -> Result<BrowserElementPick, String> {
        let live = self.ensure_chrome()?;
        let (cdp_sid, vw, vh, fallback_url) = self.get_session_handle(backend_handle)?;

        let doc = self.cdp_call(
            &live,
            Some(&cdp_sid),
            "DOM.getDocument",
            json!({ "depth": 2, "pierce": true }),
        )?;
        let root_id = doc
            .pointer("/root/nodeId")
            .and_then(Value::as_i64)
            .ok_or("CDP DOM.getDocument returned no root nodeId")?;

        let mut target_node_id: i64 = 0;
        let mut search_matches: Vec<BrowserElementNode> = Vec::new();

        if let Some(sel) = params
            .selector
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let q = self.cdp_call(
                &live,
                Some(&cdp_sid),
                "DOM.querySelector",
                json!({ "nodeId": root_id, "selector": sel }),
            )?;
            target_node_id = q.get("nodeId").and_then(Value::as_i64).unwrap_or(0);
            if target_node_id == 0 {
                return Err(format!("no element matched selector {sel:?}"));
            }
        } else if let (Some(x), Some(y)) = (params.x, params.y) {
            if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 {
                return Err("inspect coordinates must be non-negative finite numbers".to_string());
            }
            let loc = self.cdp_call(
                &live,
                Some(&cdp_sid),
                "DOM.getNodeForLocation",
                json!({
                    "x": x.round() as i64,
                    "y": y.round() as i64,
                    "includeUserAgentShadowDOM": false,
                }),
            )?;
            if let Some(nid) = loc.get("nodeId").and_then(Value::as_i64).filter(|&n| n > 0) {
                target_node_id = nid;
            } else if let Some(backend_id) = loc.get("backendNodeId").and_then(Value::as_i64) {
                let pushed = self.cdp_call(
                    &live,
                    Some(&cdp_sid),
                    "DOM.pushNodesByBackendIdsToFrontend",
                    json!({ "backendNodeIds": [backend_id] }),
                )?;
                target_node_id = pushed
                    .pointer("/nodeIds/0")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
            }
            if target_node_id == 0 {
                return Err(format!("no element found at coordinates ({x}, {y})"));
            }
        } else if let Some(query) = params
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let search = self.cdp_call(
                &live,
                Some(&cdp_sid),
                "DOM.performSearch",
                json!({ "query": query, "includeUserAgentShadowDOM": false }),
            )?;
            let search_id = search
                .get("searchId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let count = search
                .get("resultCount")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if !search_id.is_empty() && count > 0 {
                let to_index = count.min(8);
                if let Ok(results) = self.cdp_call(
                    &live,
                    Some(&cdp_sid),
                    "DOM.getSearchResults",
                    json!({
                        "searchId": search_id,
                        "fromIndex": 0,
                        "toIndex": to_index,
                    }),
                ) {
                    if let Some(ids) = results.get("nodeIds").and_then(Value::as_array) {
                        for id_val in ids {
                            if let Some(nid) = id_val.as_i64().filter(|&n| n > 0) {
                                if target_node_id == 0 {
                                    target_node_id = nid;
                                }
                                if let Ok(node_summary) =
                                    self.describe_summary(&live, &cdp_sid, nid)
                                {
                                    search_matches.push(node_summary);
                                }
                            }
                        }
                    }
                }
                let _ = self.cdp_call(
                    &live,
                    Some(&cdp_sid),
                    "DOM.discardSearchResults",
                    json!({ "searchId": search_id }),
                );
            }
            if target_node_id == 0 {
                return Err(format!("no element matched query {query:?}"));
            }
        } else {
            let q = self.cdp_call(
                &live,
                Some(&cdp_sid),
                "DOM.querySelector",
                json!({ "nodeId": root_id, "selector": "body" }),
            )?;
            target_node_id = q.get("nodeId").and_then(Value::as_i64).unwrap_or(root_id);
        }

        // Describe node (depth 2 so we see text children and direct element children).
        let desc = self.cdp_call(
            &live,
            Some(&cdp_sid),
            "DOM.describeNode",
            json!({ "nodeId": target_node_id, "depth": 2 }),
        )?;
        let node = &desc["node"];
        let tag = clean_str(
            node.get("localName")
                .or_else(|| node.get("nodeName"))
                .and_then(Value::as_str)
                .unwrap_or("element"),
            48,
        )
        .to_ascii_lowercase();
        let raw_attrs = parse_cdp_attributes(node.get("attributes"));
        let id = raw_attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("id"))
            .map(|(_, v)| clean_str(v, 64))
            .unwrap_or_default();
        let classes: Vec<String> = raw_attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("class"))
            .map(|(_, v)| {
                v.split_whitespace()
                    .take(8)
                    .map(|c| clean_str(c, 64))
                    .filter(|c| !c.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let test_id = find_test_id(&raw_attrs);
        let sensitive = is_sensitive_input(
            &tag,
            find_attr(&raw_attrs, "type"),
            find_attr(&raw_attrs, "name"),
            find_attr(&raw_attrs, "autocomplete"),
        );

        let attributes = sanitize_attributes(&tag, &raw_attrs);
        let raw_text = if sensitive {
            "[redacted]".to_string()
        } else {
            extract_text_from_node(node)
        };
        let text = sanitize_free_text(&raw_text, MAX_TEXT_CHARS);

        // Box model & rect
        let (rect, box_model) = self
            .cdp_call(
                &live,
                Some(&cdp_sid),
                "DOM.getBoxModel",
                json!({ "nodeId": target_node_id }),
            )
            .ok()
            .map(|v| parse_box_model(&v["model"]))
            .unwrap_or_default();

        // Computed styles
        let styles = self
            .cdp_call(
                &live,
                Some(&cdp_sid),
                "CSS.getComputedStyleForNode",
                json!({ "nodeId": target_node_id }),
            )
            .ok()
            .map(|v| parse_computed_styles(&v["computedStyle"]))
            .unwrap_or_default();

        // Accessibility role & accessible name
        let (ax_role, ax_name) = self
            .cdp_call(
                &live,
                Some(&cdp_sid),
                "Accessibility.getPartialAXTree",
                json!({ "nodeId": target_node_id, "fetchRelatives": false }),
            )
            .ok()
            .map(|v| parse_ax_info(&v["nodes"], sensitive))
            .unwrap_or_default();
        let role = if !ax_role.is_empty() {
            ax_role
        } else {
            find_attr(&raw_attrs, "role")
                .map(|r| clean_str(r, 48))
                .unwrap_or_default()
        };
        let accessible_name = if !ax_name.is_empty() {
            ax_name
        } else if !sensitive {
            find_attr(&raw_attrs, "aria-label")
                .map(|v| sanitize_free_text(v, 160))
                .unwrap_or_else(|| text.clone())
        } else {
            "[redacted]".to_string()
        };

        // Outer HTML snippet (sanitized & bounded)
        let html_snippet = self
            .cdp_call(
                &live,
                Some(&cdp_sid),
                "DOM.getOuterHTML",
                json!({ "nodeId": target_node_id }),
            )
            .ok()
            .and_then(|v| {
                v.get("outerHTML")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
            .map(|raw| sanitize_html_snippet(&raw, sensitive))
            .unwrap_or_default();

        // Viewport layout metrics
        let (viewport_width, viewport_height, scroll_x, scroll_y) = self
            .cdp_call(&live, Some(&cdp_sid), "Page.getLayoutMetrics", json!({}))
            .ok()
            .map(|v| {
                let vw_m = v
                    .pointer("/cssLayoutViewport/clientWidth")
                    .or_else(|| v.pointer("/layoutViewport/clientWidth"))
                    .and_then(Value::as_f64)
                    .unwrap_or(vw as f64);
                let vh_m = v
                    .pointer("/cssLayoutViewport/clientHeight")
                    .or_else(|| v.pointer("/layoutViewport/clientHeight"))
                    .and_then(Value::as_f64)
                    .unwrap_or(vh as f64);
                let sx = v
                    .pointer("/cssVisualViewport/pageX")
                    .or_else(|| v.pointer("/visualViewport/pageX"))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let sy = v
                    .pointer("/cssVisualViewport/pageY")
                    .or_else(|| v.pointer("/visualViewport/pageY"))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                (vw_m, vh_m, sx, sy)
            })
            .unwrap_or((vw as f64, vh as f64, 0.0, 0.0));

        // Direct element children summaries (bounded to 12)
        let children: Vec<BrowserElementNode> = node
            .get("children")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter(|c| c.get("nodeType").and_then(Value::as_i64) == Some(1))
                    .take(12)
                    .map(summary_from_described_node)
                    .collect()
            })
            .unwrap_or_default();

        let short_selector = build_short_selector(&tag, &id, &classes);
        let selector = build_canonical_selector(&tag, &id, &test_id, &classes);
        let page_url = sanitize_url(&self.current_frame_url(&live, &cdp_sid, &fallback_url));

        Ok(BrowserElementPick {
            selector,
            short_selector,
            tag,
            id,
            classes,
            test_id,
            role,
            accessible_name,
            text,
            url: page_url,
            rect,
            viewport_width,
            viewport_height,
            attributes,
            box_model,
            styles,
            html_snippet,
            ancestors: Vec::new(),
            stack: Vec::new(),
            stack_index: params.stack_index.min(32),
            ancestor_depth: params.ancestor_depth.min(32),
            in_shadow_dom: false,
            shadow_host: String::new(),
            in_iframe: false,
            frame_url: String::new(),
            scroll_x,
            scroll_y,
            device_pixel_ratio: 1.0,
            pointer_events_none: false,
            children,
            prev_sibling: None,
            next_sibling: None,
            interactive_ancestor: None,
            matches: search_matches,
        })
    }

    fn snapshot(
        &self,
        session_id: &str,
        repo_path: &str,
        backend_handle: &str,
    ) -> Result<SnapshotResult, String> {
        let live = self.ensure_chrome()?;
        let (cdp_sid, vw, vh, fallback_url) = self.get_session_handle(backend_handle)?;

        let res = self.cdp_call(
            &live,
            Some(&cdp_sid),
            "Page.captureScreenshot",
            json!({ "format": "png" }),
        )?;
        let b64 = res
            .get("data")
            .and_then(Value::as_str)
            .ok_or("CDP Page.captureScreenshot returned no image data")?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| format!("decode screenshot PNG: {e}"))?;
        let path =
            crate::terminal::scratch_media::write_scratch_png("browser", session_id, &bytes)?;
        let url = sanitize_url(&self.current_frame_url(&live, &cdp_sid, &fallback_url));

        Ok(SnapshotResult {
            session_id: session_id.to_string(),
            repo_path: repo_path.to_string(),
            url,
            path: path.to_string_lossy().into_owned(),
            bytes: bytes.len(),
            viewport_width: vw,
            viewport_height: vh,
        })
    }

    fn patch(
        &self,
        session_id: &str,
        repo_path: &str,
        backend_handle: &str,
        selector: &str,
        ops: &BrowserPatchOps,
    ) -> Result<PatchResult, String> {
        let live = self.ensure_chrome()?;
        let (cdp_sid, _, _, _) = self.get_session_handle(backend_handle)?;

        let doc = self.cdp_call(
            &live,
            Some(&cdp_sid),
            "DOM.getDocument",
            json!({ "depth": 1, "pierce": true }),
        )?;
        let root_id = doc
            .pointer("/root/nodeId")
            .and_then(Value::as_i64)
            .ok_or("CDP DOM.getDocument returned no root nodeId")?;
        let q = self.cdp_call(
            &live,
            Some(&cdp_sid),
            "DOM.querySelector",
            json!({ "nodeId": root_id, "selector": selector }),
        )?;
        let node_id = q.get("nodeId").and_then(Value::as_i64).unwrap_or(0);
        if node_id == 0 {
            return Err(format!("no element matched selector {selector:?}"));
        }

        let desc = self.cdp_call(
            &live,
            Some(&cdp_sid),
            "DOM.describeNode",
            json!({ "nodeId": node_id, "depth": 1 }),
        )?;
        let raw_attrs = parse_cdp_attributes(desc["node"].get("attributes"));

        let mut applied_count = 0usize;
        let mut styles_updated = 0usize;
        let mut classes_updated = false;
        let mut text_updated = false;
        let mut attributes_updated = 0usize;

        // 1. Declarative inline CSS styles
        if !ops.styles.is_empty() {
            let existing_style = find_attr(&raw_attrs, "style").unwrap_or("");
            let merged = merge_inline_style(existing_style, &ops.styles);
            if merged.is_empty() {
                let _ = self.cdp_call(
                    &live,
                    Some(&cdp_sid),
                    "DOM.removeAttribute",
                    json!({ "nodeId": node_id, "name": "style" }),
                );
            } else {
                self.cdp_call(
                    &live,
                    Some(&cdp_sid),
                    "DOM.setAttributeValue",
                    json!({ "nodeId": node_id, "name": "style", "value": merged }),
                )?;
            }
            styles_updated = ops.styles.len();
            applied_count += styles_updated;
        }

        // 2. Class additions / removals
        if !ops.add_classes.is_empty() || !ops.remove_classes.is_empty() {
            let existing_class = find_attr(&raw_attrs, "class").unwrap_or("");
            let merged = merge_class_list(existing_class, &ops.add_classes, &ops.remove_classes);
            if merged.is_empty() {
                let _ = self.cdp_call(
                    &live,
                    Some(&cdp_sid),
                    "DOM.removeAttribute",
                    json!({ "nodeId": node_id, "name": "class" }),
                );
            } else {
                self.cdp_call(
                    &live,
                    Some(&cdp_sid),
                    "DOM.setAttributeValue",
                    json!({ "nodeId": node_id, "name": "class", "value": merged }),
                )?;
            }
            classes_updated = true;
            applied_count += ops.add_classes.len() + ops.remove_classes.len();
        }

        // 3. Safe attributes set / remove
        for (name, value) in &ops.set_attributes {
            self.cdp_call(
                &live,
                Some(&cdp_sid),
                "DOM.setAttributeValue",
                json!({ "nodeId": node_id, "name": name, "value": value }),
            )?;
            attributes_updated += 1;
            applied_count += 1;
        }
        for name in &ops.remove_attributes {
            let _ = self.cdp_call(
                &live,
                Some(&cdp_sid),
                "DOM.removeAttribute",
                json!({ "nodeId": node_id, "name": name }),
            );
            attributes_updated += 1;
            applied_count += 1;
        }

        // 4. Plain-text content update (zero Runtime.evaluate, zero HTML injection)
        if let Some(new_text) = &ops.text {
            let text_child_id = desc
                .pointer("/node/children")
                .and_then(Value::as_array)
                .and_then(|children| {
                    children.iter().find_map(|c| {
                        (c.get("nodeType").and_then(Value::as_i64) == Some(3))
                            .then(|| c.get("nodeId").and_then(Value::as_i64))
                            .flatten()
                    })
                });
            if let Some(tid) = text_child_id.filter(|&id| id > 0) {
                self.cdp_call(
                    &live,
                    Some(&cdp_sid),
                    "DOM.setNodeValue",
                    json!({ "nodeId": tid, "value": new_text }),
                )?;
            } else {
                let outer = self
                    .cdp_call(
                        &live,
                        Some(&cdp_sid),
                        "DOM.getOuterHTML",
                        json!({ "nodeId": node_id }),
                    )?
                    .get("outerHTML")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if let (Some(open_end), Some(close_start)) = (outer.find('>'), outer.rfind("</")) {
                    if open_end < close_start {
                        let escaped = escape_html_text(new_text);
                        let updated = format!(
                            "{}{}{}",
                            &outer[..=open_end],
                            escaped,
                            &outer[close_start..]
                        );
                        self.cdp_call(
                            &live,
                            Some(&cdp_sid),
                            "DOM.setOuterHTML",
                            json!({ "nodeId": node_id, "outerHTML": updated }),
                        )?;
                    }
                }
            }
            text_updated = true;
            applied_count += 1;
        }

        Ok(PatchResult {
            session_id: session_id.to_string(),
            repo_path: repo_path.to_string(),
            selector: selector.to_string(),
            applied_count,
            styles_updated,
            classes_updated,
            text_updated,
            attributes_updated,
        })
    }

    fn close_context(&self, backend_handle: &str) -> Result<(), String> {
        let handle_info = {
            let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            guard.get(backend_handle).map(|h| {
                (
                    h.browser_context_id.clone(),
                    h.target_id.clone(),
                    h.cdp_session_id.clone(),
                )
            })
        };
        let Some((browser_context_id, target_id, cdp_sid)) = handle_info else {
            return Ok(());
        };

        let existing_live = {
            let guard = self.live.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().filter(|l| !l.cmd_tx.is_closed()).cloned()
        };

        if let Some(live) = existing_live {
            self.cleanup_target_strict(
                &live,
                &browser_context_id,
                Some(&target_id),
                Some(&cdp_sid),
            )?;
        }

        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(backend_handle);
        Ok(())
    }

    fn is_handle_alive(&self, backend_handle: &str) -> bool {
        let chrome_alive = {
            let guard = self.live.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().is_some_and(|l| !l.cmd_tx.is_closed())
        };
        if !chrome_alive {
            return false;
        }
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(backend_handle)
    }
}

struct OpenContextGuard<'a> {
    backend: &'a CdpBackend,
    live: &'a LiveChrome,
    browser_context_id: String,
    target_id: Option<String>,
    cdp_sid: Option<String>,
    armed: bool,
}

impl Drop for OpenContextGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.backend.cleanup_target_strict(
                self.live,
                &self.browser_context_id,
                self.target_id.as_deref(),
                self.cdp_sid.as_deref(),
            );
        }
    }
}

impl CdpBackend {
    fn cleanup_target_strict(
        &self,
        live: &LiveChrome,
        browser_context_id: &str,
        target_id: Option<&str>,
        cdp_sid: Option<&str>,
    ) -> Result<(), String> {
        if let Ok(mut st) = live.shared.lock() {
            st.context_primary_target.remove(browser_context_id);
            st.managed_contexts.remove(browser_context_id);
            if let Some(sid) = cdp_sid {
                st.load_waiters.remove(sid);
                st.blocked_navigations.remove(sid);
            }
        }
        if let Some(tid) = target_id {
            let _ = self.cdp_call(live, None, "Target.closeTarget", json!({ "targetId": tid }));
        }
        self.cdp_call(
            live,
            None,
            "Target.disposeBrowserContext",
            json!({ "browserContextId": browser_context_id }),
        )
        .map(|_| ())
    }

    fn describe_summary(
        &self,
        live: &LiveChrome,
        cdp_sid: &str,
        node_id: i64,
    ) -> Result<BrowserElementNode, String> {
        let desc = self.cdp_call(
            live,
            Some(cdp_sid),
            "DOM.describeNode",
            json!({ "nodeId": node_id, "depth": 1 }),
        )?;
        Ok(summary_from_described_node(&desc["node"]))
    }
}

fn create_ephemeral_profile_dir() -> Result<PathBuf, String> {
    let mut rand_bytes = [0u8; 8];
    getrandom::fill(&mut rand_bytes).map_err(|e| format!("random bytes: {e}"))?;
    let suffix: String = rand_bytes.iter().map(|b| format!("{b:02x}")).collect();
    let dir =
        std::env::temp_dir().join(format!("waylode-browserd-{}-{suffix}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("create ephemeral Chrome dir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod ephemeral Chrome dir: {e}"))?;
    }
    Ok(dir)
}

fn parse_cdp_attributes(val: Option<&Value>) -> Vec<(String, String)> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len() / 2);
    let mut iter = arr.iter();
    while let (Some(k), Some(v)) = (iter.next(), iter.next()) {
        if let (Some(ks), Some(vs)) = (k.as_str(), v.as_str()) {
            out.push((ks.to_string(), vs.to_string()));
        }
    }
    out
}

fn find_attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn find_test_id(attrs: &[(String, String)]) -> String {
    for key in ["data-testid", "data-test-id", "data-cy", "data-test"] {
        if let Some(v) = find_attr(attrs, key) {
            let cleaned = clean_str(v, 128);
            if !cleaned.is_empty() {
                return cleaned;
            }
        }
    }
    String::new()
}

fn extract_text_from_node(node: &Value) -> String {
    let mut parts = Vec::new();
    collect_text(node, &mut parts, 0);
    parts.join(" ")
}

fn collect_text(node: &Value, parts: &mut Vec<String>, depth: usize) {
    if depth > 4 {
        return;
    }
    let node_type = node.get("nodeType").and_then(Value::as_i64);
    if node_type == Some(3) {
        if let Some(v) = node.get("nodeValue").and_then(Value::as_str) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_string());
            }
        }
        return;
    }
    if node_type == Some(1) {
        let tag = node
            .get("localName")
            .or_else(|| node.get("nodeName"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let attrs = parse_cdp_attributes(node.get("attributes"));
        if is_sensitive_input(
            tag,
            find_attr(&attrs, "type"),
            find_attr(&attrs, "name"),
            find_attr(&attrs, "autocomplete"),
        ) {
            parts.push("[redacted]".to_string());
            return;
        }
    }
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for child in children {
            collect_text(child, parts, depth + 1);
        }
    }
}

fn quad_bounds(quad: Option<&Value>) -> (f64, f64, f64, f64) {
    let Some(arr) = quad.and_then(Value::as_array) else {
        return (0.0, 0.0, 0.0, 0.0);
    };
    if arr.len() < 8 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let xs = [
        arr[0].as_f64().unwrap_or(0.0),
        arr[2].as_f64().unwrap_or(0.0),
        arr[4].as_f64().unwrap_or(0.0),
        arr[6].as_f64().unwrap_or(0.0),
    ];
    let ys = [
        arr[1].as_f64().unwrap_or(0.0),
        arr[3].as_f64().unwrap_or(0.0),
        arr[5].as_f64().unwrap_or(0.0),
        arr[7].as_f64().unwrap_or(0.0),
    ];
    let min_x = xs.into_iter().fold(f64::INFINITY, f64::min);
    let max_x = xs.into_iter().fold(f64::NEG_INFINITY, f64::max);
    let min_y = ys.into_iter().fold(f64::INFINITY, f64::min);
    let max_y = ys.into_iter().fold(f64::NEG_INFINITY, f64::max);
    (min_x, min_y, max_x, max_y)
}

fn parse_box_model(model: &Value) -> (BrowserElementRect, BrowserBoxModel) {
    let (cx1, cy1, cx2, cy2) = quad_bounds(model.get("content"));
    let (px1, py1, px2, py2) = quad_bounds(model.get("padding"));
    let (bx1, by1, bx2, by2) = quad_bounds(model.get("border"));
    let (mx1, my1, mx2, my2) = quad_bounds(model.get("margin"));

    let rect = BrowserElementRect {
        x: bx1,
        y: by1,
        width: (bx2 - bx1).max(0.0),
        height: (by2 - by1).max(0.0),
    };
    let box_model = BrowserBoxModel {
        margin: BrowserBoxSides {
            top: (by1 - my1).max(0.0),
            right: (mx2 - bx2).max(0.0),
            bottom: (my2 - by2).max(0.0),
            left: (bx1 - mx1).max(0.0),
        },
        border: BrowserBoxSides {
            top: (py1 - by1).max(0.0),
            right: (bx2 - px2).max(0.0),
            bottom: (by2 - py2).max(0.0),
            left: (px1 - bx1).max(0.0),
        },
        padding: BrowserBoxSides {
            top: (cy1 - py1).max(0.0),
            right: (px2 - cx2).max(0.0),
            bottom: (py2 - cy2).max(0.0),
            left: (cx1 - px1).max(0.0),
        },
    };
    (rect, box_model)
}

fn parse_computed_styles(list: &Value) -> BrowserComputedStyles {
    let mut map: HashMap<&str, &str> = HashMap::new();
    if let Some(arr) = list.as_array() {
        for item in arr {
            if let (Some(name), Some(val)) = (
                item.get("name").and_then(Value::as_str),
                item.get("value").and_then(Value::as_str),
            ) {
                map.insert(name, val);
            }
        }
    }
    let get = |k: &str| clean_str(map.get(k).copied().unwrap_or(""), 128);
    BrowserComputedStyles {
        display: get("display"),
        position: get("position"),
        color: get("color"),
        background_color: get("background-color"),
        font_family: get("font-family"),
        font_size: get("font-size"),
        font_weight: get("font-weight"),
        line_height: get("line-height"),
        border_radius: get("border-radius"),
        border: get("border"),
        gap: get("gap"),
        flex_direction: get("flex-direction"),
        justify_content: get("justify-content"),
        align_items: get("align-items"),
        grid_template_columns: get("grid-template-columns"),
        overflow: get("overflow"),
        z_index: get("z-index"),
        opacity: get("opacity"),
    }
}

fn parse_ax_info(nodes: &Value, sensitive: bool) -> (String, String) {
    let Some(first) = nodes.as_array().and_then(|arr| arr.first()) else {
        return (String::new(), String::new());
    };
    let role = first
        .pointer("/role/value")
        .and_then(Value::as_str)
        .map(|s| clean_str(s, 48))
        .unwrap_or_default();
    let name = if sensitive {
        "[redacted]".to_string()
    } else {
        first
            .pointer("/name/value")
            .and_then(Value::as_str)
            .map(|s| sanitize_free_text(s, 160))
            .unwrap_or_default()
    };
    (role, name)
}

fn build_short_selector(tag: &str, id: &str, classes: &[String]) -> String {
    let mut s = tag.to_string();
    if !id.is_empty() {
        s.push('#');
        s.push_str(id);
    }
    for cls in classes.iter().take(2) {
        s.push('.');
        s.push_str(cls);
    }
    cap(&s, 128)
}

fn build_canonical_selector(tag: &str, id: &str, test_id: &str, classes: &[String]) -> String {
    if !test_id.is_empty() {
        return format!("[data-testid=\"{}\"]", test_id.replace('"', "\\\""));
    }
    if !id.is_empty() {
        return format!("#{id}");
    }
    build_short_selector(tag, id, classes)
}

fn summary_from_described_node(node: &Value) -> BrowserElementNode {
    let tag = clean_str(
        node.get("localName")
            .or_else(|| node.get("nodeName"))
            .and_then(Value::as_str)
            .unwrap_or("element"),
        48,
    )
    .to_ascii_lowercase();
    let raw_attrs = parse_cdp_attributes(node.get("attributes"));
    let id = find_attr(&raw_attrs, "id")
        .map(|v| clean_str(v, 64))
        .unwrap_or_default();
    let classes: Vec<String> = find_attr(&raw_attrs, "class")
        .map(|v| {
            v.split_whitespace()
                .take(8)
                .map(|c| clean_str(c, 64))
                .filter(|c| !c.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let test_id = find_test_id(&raw_attrs);
    let sensitive = is_sensitive_input(
        &tag,
        find_attr(&raw_attrs, "type"),
        find_attr(&raw_attrs, "name"),
        find_attr(&raw_attrs, "autocomplete"),
    );
    let text = if sensitive {
        "[redacted]".to_string()
    } else {
        sanitize_free_text(&extract_text_from_node(node), 120)
    };
    let role = find_attr(&raw_attrs, "role")
        .map(|r| clean_str(r, 48))
        .unwrap_or_default();
    BrowserElementNode {
        selector: build_canonical_selector(&tag, &id, &test_id, &classes),
        short_selector: build_short_selector(&tag, &id, &classes),
        tag,
        id,
        classes,
        test_id,
        role,
        text,
        rect: BrowserElementRect::default(),
        in_shadow_dom: false,
        shadow_host: String::new(),
        in_iframe: false,
        frame_url: String::new(),
        pointer_events_none: false,
    }
}

/// Lightweight deterministic in-memory backend for unit tests that do not need
/// to launch a real Chrome binary.
#[cfg(test)]
pub struct MockBackend {
    pages: Mutex<HashMap<String, MockPage>>,
    next_id: AtomicU64,
}

#[cfg(test)]
struct MockPage {
    url: String,
    viewport_width: u32,
    viewport_height: u32,
    text: String,
    classes: Vec<String>,
    styles: HashMap<String, String>,
    attrs: HashMap<String, String>,
}

#[cfg(test)]
impl Default for MockBackend {
    fn default() -> Self {
        Self {
            pages: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }
    }
}

#[cfg(test)]
impl BrowserBackend for MockBackend {
    fn open_context(
        &self,
        _session_id: &str,
        url: &str,
        viewport_width: u32,
        viewport_height: u32,
    ) -> Result<OpenedContext, String> {
        let checked = policy::check_loopback(url)?.to_string();
        let handle = format!("mock-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        let vw = if viewport_width == 0 {
            DEFAULT_VIEWPORT_WIDTH
        } else {
            viewport_width
        };
        let vh = if viewport_height == 0 {
            DEFAULT_VIEWPORT_HEIGHT
        } else {
            viewport_height
        };
        self.pages.lock().unwrap().insert(
            handle.clone(),
            MockPage {
                url: checked.clone(),
                viewport_width: vw,
                viewport_height: vh,
                text: "Hello Loopback".to_string(),
                classes: vec!["hero".to_string()],
                styles: HashMap::from([("color".to_string(), "rgb(17, 24, 39)".to_string())]),
                attrs: HashMap::from([("data-testid".to_string(), "hero-title".to_string())]),
            },
        );
        Ok(OpenedContext {
            backend_handle: handle,
            url: sanitize_url(&checked),
            title: "Mock Page".to_string(),
            viewport_width: vw,
            viewport_height: vh,
        })
    }

    fn inspect(
        &self,
        backend_handle: &str,
        params: &InspectParams,
    ) -> Result<BrowserElementPick, String> {
        let pages = self.pages.lock().unwrap();
        let page = pages
            .get(backend_handle)
            .ok_or_else(|| "browser session is not open".to_string())?;
        let raw_attrs: Vec<(String, String)> = page
            .attrs
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut styles = BrowserComputedStyles::default();
        if let Some(c) = page.styles.get("color") {
            styles.color = c.clone();
        }
        Ok(BrowserElementPick {
            selector: params
                .selector
                .clone()
                .unwrap_or_else(|| "[data-testid=\"hero-title\"]".to_string()),
            short_selector: "h1.hero".to_string(),
            tag: "h1".to_string(),
            id: String::new(),
            classes: page.classes.clone(),
            test_id: "hero-title".to_string(),
            role: "heading".to_string(),
            accessible_name: sanitize_free_text(&page.text, 160),
            text: sanitize_free_text(&page.text, MAX_TEXT_CHARS),
            url: sanitize_url(&page.url),
            rect: BrowserElementRect {
                x: 24.0,
                y: 32.0,
                width: 320.0,
                height: 48.0,
            },
            viewport_width: page.viewport_width as f64,
            viewport_height: page.viewport_height as f64,
            attributes: sanitize_attributes("h1", &raw_attrs),
            box_model: BrowserBoxModel::default(),
            styles,
            html_snippet: format!(
                "<h1 class=\"{}\">{}</h1>",
                page.classes.join(" "),
                escape_html_text(&page.text)
            ),
            ancestors: Vec::new(),
            stack: Vec::new(),
            stack_index: params.stack_index,
            ancestor_depth: params.ancestor_depth,
            in_shadow_dom: false,
            shadow_host: String::new(),
            in_iframe: false,
            frame_url: String::new(),
            scroll_x: 0.0,
            scroll_y: 0.0,
            device_pixel_ratio: 1.0,
            pointer_events_none: false,
            children: Vec::new(),
            prev_sibling: None,
            next_sibling: None,
            interactive_ancestor: None,
            matches: Vec::new(),
        })
    }

    fn snapshot(
        &self,
        session_id: &str,
        repo_path: &str,
        backend_handle: &str,
    ) -> Result<SnapshotResult, String> {
        let pages = self.pages.lock().unwrap();
        let page = pages
            .get(backend_handle)
            .ok_or_else(|| "browser session is not open".to_string())?;
        // Minimal valid 1x1 PNG
        const PNG_1X1: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, b'I', b'D', b'A', b'T', 0x78,
            0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
            0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82,
        ];
        let path =
            crate::terminal::scratch_media::write_scratch_png("browser", session_id, PNG_1X1)?;
        Ok(SnapshotResult {
            session_id: session_id.to_string(),
            repo_path: repo_path.to_string(),
            url: sanitize_url(&page.url),
            path: path.to_string_lossy().into_owned(),
            bytes: PNG_1X1.len(),
            viewport_width: page.viewport_width,
            viewport_height: page.viewport_height,
        })
    }

    fn patch(
        &self,
        session_id: &str,
        repo_path: &str,
        backend_handle: &str,
        selector: &str,
        ops: &BrowserPatchOps,
    ) -> Result<PatchResult, String> {
        let mut pages = self.pages.lock().unwrap();
        let page = pages
            .get_mut(backend_handle)
            .ok_or_else(|| "browser session is not open".to_string())?;
        let mut applied_count = 0;
        for (k, v) in &ops.styles {
            if v.is_empty() {
                page.styles.remove(k);
            } else {
                page.styles.insert(k.clone(), v.clone());
            }
            applied_count += 1;
        }
        let classes_updated = !ops.add_classes.is_empty() || !ops.remove_classes.is_empty();
        if classes_updated {
            let merged = merge_class_list(
                &page.classes.join(" "),
                &ops.add_classes,
                &ops.remove_classes,
            );
            page.classes = merged.split_whitespace().map(ToOwned::to_owned).collect();
            applied_count += ops.add_classes.len() + ops.remove_classes.len();
        }
        let mut attributes_updated = 0;
        for (k, v) in &ops.set_attributes {
            page.attrs.insert(k.clone(), v.clone());
            attributes_updated += 1;
            applied_count += 1;
        }
        for k in &ops.remove_attributes {
            page.attrs.remove(k);
            attributes_updated += 1;
            applied_count += 1;
        }
        let text_updated = if let Some(t) = &ops.text {
            page.text = t.clone();
            applied_count += 1;
            true
        } else {
            false
        };
        Ok(PatchResult {
            session_id: session_id.to_string(),
            repo_path: repo_path.to_string(),
            selector: selector.to_string(),
            applied_count,
            styles_updated: ops.styles.len(),
            classes_updated,
            text_updated,
            attributes_updated,
        })
    }

    fn close_context(&self, backend_handle: &str) -> Result<(), String> {
        self.pages.lock().unwrap().remove(backend_handle);
        Ok(())
    }
}
