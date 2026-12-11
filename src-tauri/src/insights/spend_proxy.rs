//! Embedded localhost (`127.0.0.1`) spend-enforcing HTTP reverse proxy.
//!
//! Routes HTTP LLM API traffic from Claude, Codex, Gemini, Mavi, and Manvi
//! through a loopback reverse proxy authenticated with a per-launch bearer
//! token. Streams SSE and JSON responses without buffering full bodies,
//! extracts real-time token usage for Anthropic, OpenAI (Chat Completions &
//! Responses), and Gemini wire formats, prices each response in nano-USD, and
//! enforces daily & per-session `SpendBreakerConfig` caps immediately with
//! HTTP 429 (`spend_breaker_tripped`).
//!
//! Security & privacy invariants:
//! - Binds strictly to `127.0.0.1` (loopback only).
//! - Never logs raw API keys, auth headers, query keys, or prompt/response bodies.
//! - Fails closed on launch if breakers are armed and the proxy cannot bind or
//!   the spend store cannot be opened.

use crate::insights::spend::{
    compute_cost_nano_usd, effective_config_dir, load_breaker_config_in_dir, load_pricing_catalog,
    nano_to_usd, resolve_model_pricing, TokenUsage,
};
use crate::insights::spend_store::SpendStore;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const ENV_SPEND_SESSION_ID: &str = "WAYLODE_SPEND_SESSION_ID";
pub const ENV_SPEND_PROXY_TOKEN: &str = "WAYLODE_SPEND_PROXY_TOKEN";
pub const ENV_SPEND_PROVIDER: &str = "WAYLODE_SPEND_PROVIDER";

pub const DEFAULT_ANTHROPIC_UPSTREAM: &str = "https://api.anthropic.com";
pub const DEFAULT_OPENAI_UPSTREAM: &str = "https://api.openai.com";
pub const DEFAULT_GEMINI_UPSTREAM: &str = "https://generativelanguage.googleapis.com";

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_REQUEST_BODY_BYTES: usize = 64 * 1024 * 1024;
const MAX_JSON_USAGE_BUFFER_BYTES: usize = 4 * 1024 * 1024;
const MAX_SSE_LINE_BYTES: usize = 1024 * 1024;
const ZERO_TRAFFIC_GRACE_PERIOD: Duration = Duration::from_secs(30);
const MAX_WARNINGS_KEPT: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderWire {
    Anthropic,
    OpenAi,
    Gemini,
}

impl ProviderWire {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
            Self::Gemini => "gemini",
        }
    }

    pub fn from_segment(seg: &str) -> Option<Self> {
        match seg.trim().to_ascii_lowercase().as_str() {
            "anthropic" | "claude" => Some(Self::Anthropic),
            "openai" | "codex" => Some(Self::OpenAi),
            "gemini" | "google" => Some(Self::Gemini),
            _ => None,
        }
    }

    pub fn default_upstream(self) -> &'static str {
        match self {
            Self::Anthropic => DEFAULT_ANTHROPIC_UPSTREAM,
            Self::OpenAi => DEFAULT_OPENAI_UPSTREAM,
            Self::Gemini => DEFAULT_GEMINI_UPSTREAM,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UngatedLaunchWarning {
    pub session_id: String,
    pub provider: String,
    /// `"pinned_endpoint"` | `"remote_target"` | `"zero_traffic"`
    pub kind: String,
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub struct LaunchSpec {
    pub session_id: String,
    pub provider: String,
    pub repo_path: String,
    /// True for remote SSH launches where `127.0.0.1` is unreachable from the remote host.
    pub is_remote: bool,
    /// Optional explicit upstream overrides (used by tests or user-configured gateways).
    pub upstream_overrides: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default)]
pub struct LaunchProxyBinding {
    pub token: Option<String>,
    pub env: BTreeMap<String, String>,
    pub ungated_warning: Option<UngatedLaunchWarning>,
}

pub type WarningEmitter = Arc<dyn Fn(UngatedLaunchWarning) + Send + Sync + 'static>;

struct LaunchEntry {
    session_id: String,
    provider: String,
    repo_path: String,
    upstreams: HashMap<ProviderWire, String>,
    launched_at: Instant,
    request_count: AtomicU64,
    active: AtomicBool,
    ungated_warned: AtomicBool,
}

struct ProxyInner {
    config_dir: PathBuf,
    store: SpendStore,
    client: reqwest::Client,
    launches: Mutex<HashMap<String, Arc<LaunchEntry>>>,
    warnings: Mutex<Vec<UngatedLaunchWarning>>,
    emitter: Mutex<Option<WarningEmitter>>,
}

/// A running localhost HTTP reverse proxy bound strictly to `127.0.0.1`.
pub struct SpendProxyServer {
    addr: SocketAddr,
    inner: Arc<ProxyInner>,
    shutdown: Arc<AtomicBool>,
}

fn utc_today() -> String {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
    let iso = crate::ledger::ids::iso8601_utc(now_ms);
    iso.get(0..10).unwrap_or("1970-01-01").to_string()
}

fn mint_bearer_token() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| format!("Could not generate spend proxy launch token: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn build_upstream_client() -> Result<reqwest::Client, String> {
    let tls = crate::remote::tunnel::relay_tls_client_config()
        .map_err(|e| format!("Could not configure TLS for spend proxy: {e}"))?;
    reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(30))
        .user_agent(concat!("Waylode-SpendProxy/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("Could not build spend proxy HTTP client: {e}"))
}

fn known_ungated_warning(spec: &LaunchSpec) -> Option<UngatedLaunchWarning> {
    if spec.is_remote {
        return Some(UngatedLaunchWarning {
            session_id: spec.session_id.clone(),
            provider: spec.provider.clone(),
            kind: "remote_target".to_string(),
            message: format!(
                "Live spend enforcement is inactive for remote SSH {} launch (loopback proxy is unreachable from remote hosts).",
                spec.provider
            ),
        });
    }
    let lower = spec.provider.trim().to_ascii_lowercase();
    if lower == "agy" || lower == "antigravity" {
        return Some(UngatedLaunchWarning {
            session_id: spec.session_id.clone(),
            provider: spec.provider.clone(),
            kind: "pinned_endpoint".to_string(),
            message: format!(
                "Live spend enforcement may be inactive for '{}' because it uses pinned OAuth endpoints that ignore base-URL overrides.",
                spec.provider
            ),
        });
    }
    None
}

fn resolve_ambient_upstream(var_names: &[&str], own_port: u16, default_url: &str) -> String {
    let own_prefix = format!("http://127.0.0.1:{own_port}/");
    for name in var_names {
        if let Ok(val) = std::env::var(name) {
            let trimmed = val.trim().trim_end_matches('/');
            if !trimmed.is_empty()
                && !trimmed.starts_with(&own_prefix)
                && (trimmed.starts_with("https://")
                    || trimmed.starts_with("http://127.0.0.1")
                    || trimmed.starts_with("http://localhost"))
            {
                return trimmed.to_string();
            }
        }
    }
    default_url.to_string()
}

static PROXY_RUNTIME: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();

fn proxy_runtime() -> Result<&'static tokio::runtime::Runtime, String> {
    match PROXY_RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("spend-proxy")
            .enable_all()
            .build()
            .map_err(|e| format!("Could not initialize spend proxy async runtime: {e}"))
    }) {
        Ok(rt) => Ok(rt),
        Err(e) => Err(e.clone()),
    }
}

impl SpendProxyServer {
    /// Starts a new spend-enforcing proxy server bound strictly to `127.0.0.1:0`.
    pub fn start(config_dir: PathBuf) -> Result<Arc<Self>, String> {
        let store = SpendStore::open_and_verify(&config_dir)?;
        let client = build_upstream_client()?;

        let rt = proxy_runtime()?;
        let listener = rt
            .block_on(TcpListener::bind(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                0,
            )))
            .map_err(|e| format!("Could not bind local spend proxy on 127.0.0.1: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("Could not inspect local spend proxy address: {e}"))?;

        let inner = Arc::new(ProxyInner {
            config_dir,
            store,
            client,
            launches: Mutex::new(HashMap::new()),
            warnings: Mutex::new(Vec::new()),
            emitter: Mutex::new(None),
        });
        let shutdown = Arc::new(AtomicBool::new(false));

        let accept_inner = Arc::clone(&inner);
        let accept_shutdown = Arc::clone(&shutdown);
        rt.spawn(async move {
            loop {
                if accept_shutdown.load(Ordering::Relaxed) {
                    break;
                }
                match listener.accept().await {
                    Ok((stream, _peer)) => {
                        let handler_inner = Arc::clone(&accept_inner);
                        tokio::spawn(async move {
                            if let Err(err) = handle_connection(stream, handler_inner).await {
                                log::debug!(target: "spend_proxy", "proxy connection ended: {err}");
                            }
                        });
                    }
                    Err(e) => {
                        if accept_shutdown.load(Ordering::Relaxed) {
                            break;
                        }
                        log::warn!(target: "spend_proxy", "accept error on 127.0.0.1: {e}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        });

        Ok(Arc::new(Self {
            addr,
            inner,
            shutdown,
        }))
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn store(&self) -> &SpendStore {
        &self.inner.store
    }

    pub fn config_dir(&self) -> &Path {
        &self.inner.config_dir
    }

    pub fn set_warning_emitter(&self, emitter: WarningEmitter) {
        let mut guard = self
            .inner
            .emitter
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        *guard = Some(emitter);
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }

    /// Registers a new launch, mints a per-launch bearer token, and builds the
    /// provider base-URL + session-tag environment variables to inject.
    pub fn register_launch(&self, spec: LaunchSpec) -> Result<LaunchProxyBinding, String> {
        let breakers = load_breaker_config_in_dir(Some(&self.inner.config_dir));
        // Fail closed when breakers are armed if the spend store cannot be verified.
        if breakers.enabled {
            SpendStore::open_and_verify(&self.inner.config_dir)?;
        }

        let known_warning = known_ungated_warning(&spec);
        if spec.is_remote {
            if let Some(w) = &known_warning {
                self.inner.record_and_emit_warning(w.clone());
            }
            return Ok(LaunchProxyBinding {
                token: None,
                env: BTreeMap::new(),
                ungated_warning: known_warning,
            });
        }

        let token = mint_bearer_token()?;
        let port = self.addr.port();

        let mut upstreams = HashMap::new();
        let anthropic_up = spec
            .upstream_overrides
            .get("anthropic")
            .cloned()
            .unwrap_or_else(|| {
                resolve_ambient_upstream(&["ANTHROPIC_BASE_URL"], port, DEFAULT_ANTHROPIC_UPSTREAM)
            });
        let openai_up_raw = spec
            .upstream_overrides
            .get("openai")
            .cloned()
            .unwrap_or_else(|| {
                resolve_ambient_upstream(
                    &["OPENAI_BASE_URL", "OPENAI_API_BASE"],
                    port,
                    DEFAULT_OPENAI_UPSTREAM,
                )
            });
        let gemini_up = spec
            .upstream_overrides
            .get("gemini")
            .cloned()
            .unwrap_or_else(|| {
                resolve_ambient_upstream(
                    &["GOOGLE_GEMINI_BASE_URL", "GEMINI_API_BASE_URL"],
                    port,
                    DEFAULT_GEMINI_UPSTREAM,
                )
            });

        // OpenAI SDKs expect `OPENAI_BASE_URL` to include `/v1` when using the
        // default endpoint, while custom gateways may already include a path.
        let (openai_up_base, openai_proxy_suffix) = if openai_up_raw == DEFAULT_OPENAI_UPSTREAM {
            (openai_up_raw, "/v1")
        } else if let Some(stripped) = openai_up_raw.strip_suffix("/v1") {
            (stripped.to_string(), "/v1")
        } else {
            (openai_up_raw, "")
        };

        upstreams.insert(
            ProviderWire::Anthropic,
            anthropic_up.trim_end_matches('/').to_string(),
        );
        upstreams.insert(
            ProviderWire::OpenAi,
            openai_up_base.trim_end_matches('/').to_string(),
        );
        upstreams.insert(
            ProviderWire::Gemini,
            gemini_up.trim_end_matches('/').to_string(),
        );

        let entry = Arc::new(LaunchEntry {
            session_id: spec.session_id.clone(),
            provider: spec.provider.clone(),
            repo_path: spec.repo_path.clone(),
            upstreams,
            launched_at: Instant::now(),
            request_count: AtomicU64::new(0),
            active: AtomicBool::new(true),
            ungated_warned: AtomicBool::new(known_warning.is_some()),
        });

        {
            let mut map = self
                .inner
                .launches
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            map.insert(token.clone(), entry);
        }

        if let Some(w) = &known_warning {
            self.inner.record_and_emit_warning(w.clone());
        }

        let anthropic_proxy = format!("http://127.0.0.1:{port}/p/{token}/anthropic");
        let openai_proxy = format!("http://127.0.0.1:{port}/p/{token}/openai{openai_proxy_suffix}");
        let gemini_proxy = format!("http://127.0.0.1:{port}/p/{token}/gemini");

        let mut env = BTreeMap::new();
        env.insert("ANTHROPIC_BASE_URL".to_string(), anthropic_proxy);
        env.insert("OPENAI_BASE_URL".to_string(), openai_proxy.clone());
        env.insert("OPENAI_API_BASE".to_string(), openai_proxy);
        env.insert("GOOGLE_GEMINI_BASE_URL".to_string(), gemini_proxy.clone());
        env.insert("GEMINI_API_BASE_URL".to_string(), gemini_proxy);
        env.insert(ENV_SPEND_SESSION_ID.to_string(), spec.session_id);
        env.insert(ENV_SPEND_PROXY_TOKEN.to_string(), token.clone());
        env.insert(ENV_SPEND_PROVIDER.to_string(), spec.provider);

        Ok(LaunchProxyBinding {
            token: Some(token),
            env,
            ungated_warning: known_warning,
        })
    }

    /// Marks a launch as ended (for example when the child process exits).
    pub fn mark_launch_ended(&self, token: &str) {
        let map = self
            .inner
            .launches
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = map.get(token) {
            entry.active.store(false, Ordering::Relaxed);
        }
    }

    /// Returns the number of proxied requests observed for `token`.
    pub fn request_count(&self, token: &str) -> u64 {
        let map = self
            .inner
            .launches
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        map.get(token)
            .map_or(0, |e| e.request_count.load(Ordering::Relaxed))
    }

    /// Detects active launches that have sent zero traffic through the proxy
    /// after `grace_period` while breakers are armed, emits ungated warnings,
    /// and returns newly generated warnings.
    pub fn check_zero_traffic_launches(&self, grace_period: Duration) -> Vec<UngatedLaunchWarning> {
        let breakers = load_breaker_config_in_dir(Some(&self.inner.config_dir));
        if !breakers.enabled {
            return Vec::new();
        }
        let candidates: Vec<UngatedLaunchWarning> = {
            let map = self
                .inner
                .launches
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let mut found = Vec::new();
            for entry in map.values() {
                if !entry.active.load(Ordering::Relaxed) {
                    continue;
                }
                if entry.request_count.load(Ordering::Relaxed) > 0 {
                    continue;
                }
                if entry.launched_at.elapsed() < grace_period {
                    continue;
                }
                if entry.ungated_warned.swap(true, Ordering::AcqRel) {
                    continue;
                }
                found.push(UngatedLaunchWarning {
                    session_id: entry.session_id.clone(),
                    provider: entry.provider.clone(),
                    kind: "zero_traffic".to_string(),
                    message: format!(
                        "No API traffic detected through the local spend proxy for {} session '{}'. The provider may be ignoring base-URL overrides; live spend enforcement is inactive.",
                        entry.provider, entry.session_id
                    ),
                });
            }
            found
        };
        for w in &candidates {
            self.inner.record_and_emit_warning(w.clone());
        }
        candidates
    }

    /// Returns recent ungated launch warnings (both launch-time and zero-traffic).
    pub fn active_warnings(&self) -> Vec<UngatedLaunchWarning> {
        self.inner
            .warnings
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

impl ProxyInner {
    fn record_and_emit_warning(&self, warning: UngatedLaunchWarning) {
        log::warn!(
            target: "spend_proxy",
            "ungated launch warning [{}] ({}): {}",
            warning.kind,
            warning.provider,
            warning.message
        );
        {
            let mut list = self.warnings.lock().unwrap_or_else(|p| p.into_inner());
            list.retain(|w| !(w.session_id == warning.session_id && w.kind == warning.kind));
            list.push(warning.clone());
            if list.len() > MAX_WARNINGS_KEPT {
                let excess = list.len() - MAX_WARNINGS_KEPT;
                list.drain(0..excess);
            }
        }
        let emitter = self
            .emitter
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(cb) = emitter {
            cb(warning);
        }
    }
}

// ---------------------------------------------------------------------------
// Global singleton proxy lifecycle
// ---------------------------------------------------------------------------

struct GlobalProxyState {
    server: Option<(PathBuf, Arc<SpendProxyServer>)>,
    emitter: Option<WarningEmitter>,
}

static GLOBAL_PROXY: OnceLock<Mutex<GlobalProxyState>> = OnceLock::new();

fn global_state() -> &'static Mutex<GlobalProxyState> {
    GLOBAL_PROXY.get_or_init(|| {
        Mutex::new(GlobalProxyState {
            server: None,
            emitter: None,
        })
    })
}

/// Registers a warning emitter (e.g. Tauri event emitter) and starts the
/// zero-traffic watchdog for the global spend proxy.
pub fn install_warning_emitter(emitter: WarningEmitter) {
    let mut guard = global_state().lock().unwrap_or_else(|p| p.into_inner());
    guard.emitter = Some(Arc::clone(&emitter));
    if let Some((_, ref srv)) = guard.server {
        srv.set_warning_emitter(emitter);
    }
}

/// Starts a background watchdog thread that periodically checks for active
/// launches with zero proxy traffic.
pub fn start_zero_traffic_watchdog() {
    let Ok(rt) = proxy_runtime() else {
        return;
    };
    rt.spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        loop {
            interval.tick().await;
            let server = {
                let guard = global_state().lock().unwrap_or_else(|p| p.into_inner());
                guard.server.as_ref().map(|(_, s)| Arc::clone(s))
            };
            if let Some(srv) = server {
                let _ = srv.check_zero_traffic_launches(ZERO_TRAFFIC_GRACE_PERIOD);
            }
        }
    });
}

fn ensure_global_server_in_dir(config_dir: &Path) -> Result<Arc<SpendProxyServer>, String> {
    let mut guard = global_state().lock().unwrap_or_else(|p| p.into_inner());
    if let Some((ref existing_dir, ref srv)) = guard.server {
        if existing_dir == config_dir {
            return Ok(Arc::clone(srv));
        }
    }
    let srv = SpendProxyServer::start(config_dir.to_path_buf())?;
    if let Some(ref emitter) = guard.emitter {
        srv.set_warning_emitter(Arc::clone(emitter));
    }
    guard.server = Some((config_dir.to_path_buf(), Arc::clone(&srv)));
    Ok(srv)
}

/// Prepares a spend-proxy launch binding for the effective user config dir.
///
/// Fails closed (returns `Err`) when `breakers.enabled` is `true` and the
/// config directory cannot be resolved, the spend store cannot be opened, or
/// the local proxy cannot bind to `127.0.0.1`.
pub fn prepare_launch(spec: LaunchSpec) -> Result<LaunchProxyBinding, String> {
    prepare_launch_in_dir(spec, effective_config_dir().as_deref())
}

pub fn prepare_launch_in_dir(
    spec: LaunchSpec,
    config_dir: Option<&Path>,
) -> Result<LaunchProxyBinding, String> {
    let breakers = load_breaker_config_in_dir(config_dir);
    let Some(dir) = config_dir else {
        if breakers.enabled {
            return Err(
                "Spend breaker is armed but no per-user configuration directory is available; refusing launch."
                    .to_string(),
            );
        }
        return Ok(LaunchProxyBinding::default());
    };
    match ensure_global_server_in_dir(dir) {
        Ok(server) => match server.register_launch(spec) {
            Ok(binding) => Ok(binding),
            Err(err) if breakers.enabled => Err(format!(
                "Spend breaker is armed and spend proxy failed to prepare launch: {err}"
            )),
            Err(err) => {
                log::warn!(target: "spend_proxy", "proxy launch registration skipped while disarmed: {err}");
                Ok(LaunchProxyBinding::default())
            }
        },
        Err(err) if breakers.enabled => Err(format!(
            "Spend breaker is armed but the local spend proxy could not start: {err}"
        )),
        Err(err) => {
            log::warn!(target: "spend_proxy", "proxy start skipped while disarmed: {err}");
            Ok(LaunchProxyBinding::default())
        }
    }
}

/// Marks a previously prepared launch token as ended on the global proxy.
pub fn mark_launch_ended(token: &str) {
    let server = {
        let guard = global_state().lock().unwrap_or_else(|p| p.into_inner());
        guard.server.as_ref().map(|(_, s)| Arc::clone(s))
    };
    if let Some(srv) = server {
        srv.mark_launch_ended(token);
    }
}

/// Returns active ungated launch warnings from the global proxy (if running).
pub fn active_ungated_warnings() -> Vec<UngatedLaunchWarning> {
    let server = {
        let guard = global_state().lock().unwrap_or_else(|p| p.into_inner());
        guard.server.as_ref().map(|(_, s)| Arc::clone(s))
    };
    server.map_or_else(Vec::new, |s| s.active_warnings())
}

// ---------------------------------------------------------------------------
// HTTP/1.1 connection handling & streaming pass-through
// ---------------------------------------------------------------------------

struct ParsedRequest {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

async fn read_http_request(stream: &mut TcpStream) -> Result<Option<ParsedRequest>, String> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err("HTTP request headers exceeded 64 KiB".to_string());
        }
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| format!("read request headers: {e}"))?;
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            return Err("unexpected EOF while reading request headers".to_string());
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let head_bytes = &buf[..header_end];
    let head_str = std::str::from_utf8(head_bytes)
        .map_err(|_| "HTTP request headers are not valid UTF-8".to_string())?;
    let mut lines = head_str.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| "missing HTTP request line".to_string())?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| "missing HTTP method".to_string())?
        .to_string();
    let target = parts
        .next()
        .ok_or_else(|| "missing HTTP request target".to_string())?
        .to_string();

    let mut headers = Vec::new();
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    let mut expect_continue = false;

    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let name = k.trim().to_string();
            let value = v.trim().to_string();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.parse::<usize>().ok();
            } else if name.eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            } else if name.eq_ignore_ascii_case("expect")
                && value.eq_ignore_ascii_case("100-continue")
            {
                expect_continue = true;
            }
            headers.push((name, value));
        }
    }

    if expect_continue {
        stream
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .await
            .map_err(|e| format!("write 100 Continue: {e}"))?;
        stream
            .flush()
            .await
            .map_err(|e| format!("flush 100 Continue: {e}"))?;
    }

    let mut leftover = buf[header_end + 4..].to_vec();
    let body = if is_chunked {
        read_chunked_body(stream, &mut leftover).await?
    } else if let Some(len) = content_length {
        if len > MAX_REQUEST_BODY_BYTES {
            return Err("HTTP request body exceeded 64 MiB limit".to_string());
        }
        while leftover.len() < len {
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| format!("read request body: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF while reading request body".to_string());
            }
            leftover.extend_from_slice(&tmp[..n]);
        }
        leftover.truncate(len);
        leftover
    } else {
        Vec::new()
    };

    Ok(Some(ParsedRequest {
        method,
        target,
        headers,
        body,
    }))
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn read_chunked_body(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut cursor = 0usize;

    loop {
        // Ensure we have the chunk-size line ending in \r\n.
        let line_end = loop {
            if let Some(pos) = buf[cursor..].windows(2).position(|w| w == b"\r\n") {
                break cursor + pos;
            }
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| format!("read chunked size: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF in chunked request body".to_string());
            }
            buf.extend_from_slice(&tmp[..n]);
        };

        let size_line = std::str::from_utf8(&buf[cursor..line_end])
            .map_err(|_| "invalid chunk size line".to_string())?;
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("invalid hex chunk size: {size_hex}"))?;
        cursor = line_end + 2;

        if chunk_len == 0 {
            break;
        }
        if out.len().saturating_add(chunk_len) > MAX_REQUEST_BODY_BYTES {
            return Err("chunked request body exceeded 64 MiB limit".to_string());
        }

        let needed = cursor + chunk_len + 2;
        while buf.len() < needed {
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| format!("read chunked payload: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF in chunk payload".to_string());
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        out.extend_from_slice(&buf[cursor..cursor + chunk_len]);
        cursor += chunk_len + 2;
    }

    Ok(out)
}

async fn write_json_error(
    stream: &mut TcpStream,
    status_code: u16,
    reason: &str,
    body: serde_json::Value,
) -> Result<(), String> {
    let bytes = serde_json::to_vec(&body).unwrap_or_else(|_| b"{}".to_vec());
    let head = format!(
        "HTTP/1.1 {status_code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(|e| format!("write error head: {e}"))?;
    stream
        .write_all(&bytes)
        .await
        .map_err(|e| format!("write error body: {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("flush error body: {e}"))?;
    Ok(())
}

/// Parses `/p/<token>/<provider>/<upstream_path>[?query]`.
fn parse_proxy_route(target: &str) -> Option<(String, ProviderWire, String)> {
    let (path_part, query_part) = match target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (target, None),
    };
    let rest = path_part.strip_prefix("/p/")?;
    let mut parts = rest.splitn(3, '/');
    let token = parts.next()?.trim();
    let provider_seg = parts.next()?.trim();
    if token.is_empty() {
        return None;
    }
    let provider = ProviderWire::from_segment(provider_seg)?;
    let suffix = parts.next().unwrap_or("");
    let mut upstream_path = format!("/{suffix}");
    if let Some(q) = query_part {
        if !q.is_empty() {
            upstream_path.push('?');
            upstream_path.push_str(q);
        }
    }
    Some((token.to_string(), provider, upstream_path))
}

fn is_hop_by_hop_request_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host"
            | "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
            | "expect"
            | "accept-encoding"
            | "x-waylode-proxy-token"
    )
}

fn is_hop_by_hop_response_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
    )
}

async fn handle_connection(mut stream: TcpStream, inner: Arc<ProxyInner>) -> Result<(), String> {
    let Some(req) = read_http_request(&mut stream).await? else {
        return Ok(());
    };

    let Some((path_token, provider_wire, upstream_path)) = parse_proxy_route(&req.target) else {
        return write_json_error(
            &mut stream,
            401,
            "Unauthorized",
            serde_json::json!({
                "error": {
                    "code": "unauthorized",
                    "type": "unauthorized",
                    "message": "Missing or malformed spend proxy route/token."
                }
            }),
        )
        .await;
    };

    // Also accept explicit header token when provided; if present it must match.
    if let Some((_, hdr_tok)) = req
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("x-waylode-proxy-token"))
    {
        if hdr_tok.trim() != path_token {
            return write_json_error(
                &mut stream,
                401,
                "Unauthorized",
                serde_json::json!({
                    "error": {
                        "code": "unauthorized",
                        "type": "unauthorized",
                        "message": "Mismatched spend proxy bearer token."
                    }
                }),
            )
            .await;
        }
    }

    let launch = {
        let map = inner.launches.lock().unwrap_or_else(|p| p.into_inner());
        map.get(&path_token).cloned()
    };
    let Some(launch) = launch else {
        return write_json_error(
            &mut stream,
            401,
            "Unauthorized",
            serde_json::json!({
                "error": {
                    "code": "unauthorized",
                    "type": "unauthorized",
                    "message": "Unknown spend proxy launch bearer token."
                }
            }),
        )
        .await;
    };

    launch.request_count.fetch_add(1, Ordering::Relaxed);

    // Reload breaker config live on every request so disabling the breaker or
    // raising caps in Settings unblocks immediately without restarting the proxy.
    let breakers = load_breaker_config_in_dir(Some(&inner.config_dir));
    let today = utc_today();

    if breakers.enabled {
        let totals = match inner.store.read_totals(&today, &launch.session_id) {
            Ok(t) => t,
            Err(err) => {
                log::error!(
                    target: "spend_proxy",
                    "spend store read failed while breakers are armed (failing closed): {err}"
                );
                return write_json_error(
                    &mut stream,
                    503,
                    "Service Unavailable",
                    serde_json::json!({
                        "error": {
                            "code": "spend_store_unavailable",
                            "type": "spend_store_unavailable",
                            "message": "Spend store is unavailable while spend breakers are armed; request blocked fail-closed."
                        }
                    }),
                )
                .await;
            }
        };

        let daily_usd = nano_to_usd(totals.daily_cost_nano_usd);
        if let Some(daily_cap) = breakers.daily_cap_usd {
            if daily_cap > 0.0 && daily_usd >= daily_cap {
                let message = format!(
                    "spend_breaker_tripped: Daily AI spend cap reached (${daily_usd:.2} / ${daily_cap:.2}). Raise or disable the solo spend circuit breaker in Settings to resume."
                );
                return write_json_error(
                    &mut stream,
                    429,
                    "Too Many Requests",
                    serde_json::json!({
                        "error": {
                            "code": "spend_breaker_tripped",
                            "type": "spend_breaker_tripped",
                            "scope": "daily",
                            "daily_spend_usd": daily_usd,
                            "daily_cap_usd": daily_cap,
                            "message": message,
                        }
                    }),
                )
                .await;
            }
        }

        let session_usd = nano_to_usd(totals.session_cost_nano_usd);
        if let Some(session_cap) = breakers.session_cap_usd {
            if session_cap > 0.0 && session_usd >= session_cap {
                let message = format!(
                    "spend_breaker_tripped: Session {} reached the ${session_cap:.2} per-session AI spend circuit breaker cap (${session_usd:.2} / ${session_cap:.2}). Raise or disable the solo spend circuit breaker in Settings to resume.",
                    launch.session_id
                );
                return write_json_error(
                    &mut stream,
                    429,
                    "Too Many Requests",
                    serde_json::json!({
                        "error": {
                            "code": "spend_breaker_tripped",
                            "type": "spend_breaker_tripped",
                            "scope": "session",
                            "session_id": launch.session_id,
                            "session_spend_usd": session_usd,
                            "session_cap_usd": session_cap,
                            "message": message,
                        }
                    }),
                )
                .await;
            }
        }
    }

    let upstream_base = launch
        .upstreams
        .get(&provider_wire)
        .map(String::as_str)
        .unwrap_or_else(|| provider_wire.default_upstream());
    let upstream_url = format!("{upstream_base}{upstream_path}");

    let method = reqwest::Method::from_bytes(req.method.as_bytes())
        .map_err(|e| format!("invalid HTTP method: {e}"))?;
    let mut builder = inner.client.request(method, &upstream_url);
    for (k, v) in &req.headers {
        if is_hop_by_hop_request_header(k) {
            continue;
        }
        builder = builder.header(k.as_str(), v.as_str());
    }
    // Request uncompressed response bodies so SSE/JSON usage parsing works
    // without buffering or decompressing in-flight streams.
    builder = builder.header("accept-encoding", "identity");
    if !req.body.is_empty() {
        builder = builder.body(req.body);
    }

    let mut upstream_resp = match builder.send().await {
        Ok(r) => r,
        Err(err) => {
            log::warn!(
                target: "spend_proxy",
                "upstream request failed for provider={} session={}: {err}",
                provider_wire.as_str(),
                launch.session_id
            );
            return write_json_error(
                &mut stream,
                502,
                "Bad Gateway",
                serde_json::json!({
                    "error": {
                        "code": "upstream_error",
                        "type": "upstream_error",
                        "message": "Could not reach upstream AI provider through local spend proxy."
                    }
                }),
            )
            .await;
        }
    };

    let status = upstream_resp.status();
    let is_sse = upstream_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

    // Write status line and response headers immediately; stream chunks using
    // HTTP/1.1 chunked transfer encoding so SSE latency stays minimal.
    let mut resp_head = format!(
        "HTTP/1.1 {} {}\r\n",
        status.as_u16(),
        status.canonical_reason().unwrap_or("OK")
    );
    for (k, v) in upstream_resp.headers() {
        let name = k.as_str();
        if is_hop_by_hop_response_header(name) {
            continue;
        }
        if let Ok(val) = v.to_str() {
            resp_head.push_str(name);
            resp_head.push_str(": ");
            resp_head.push_str(val);
            resp_head.push_str("\r\n");
        }
    }
    resp_head.push_str("Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n");

    stream
        .write_all(resp_head.as_bytes())
        .await
        .map_err(|e| format!("write response head: {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("flush response head: {e}"))?;

    let mut sse_parser = is_sse.then(|| SseUsageParser::new(provider_wire, &upstream_path));
    let mut json_buf: Vec<u8> = Vec::new();
    let mut json_overflow = false;

    loop {
        match upstream_resp.chunk().await {
            Ok(Some(chunk)) => {
                if chunk.is_empty() {
                    continue;
                }
                // Stream immediately to client without buffering the full body.
                let size_prefix = format!("{:x}\r\n", chunk.len());
                stream
                    .write_all(size_prefix.as_bytes())
                    .await
                    .map_err(|e| format!("write chunk size: {e}"))?;
                stream
                    .write_all(&chunk)
                    .await
                    .map_err(|e| format!("write chunk data: {e}"))?;
                stream
                    .write_all(b"\r\n")
                    .await
                    .map_err(|e| format!("write chunk crlf: {e}"))?;
                stream
                    .flush()
                    .await
                    .map_err(|e| format!("flush chunk: {e}"))?;

                if let Some(parser) = sse_parser.as_mut() {
                    parser.feed(&chunk);
                } else if !json_overflow {
                    if json_buf.len().saturating_add(chunk.len()) <= MAX_JSON_USAGE_BUFFER_BYTES {
                        json_buf.extend_from_slice(&chunk);
                    } else {
                        json_overflow = true;
                        json_buf.clear();
                    }
                }
            }
            Ok(None) => break,
            Err(err) => {
                log::warn!(
                    target: "spend_proxy",
                    "upstream stream interrupted for provider={} session={}: {err}",
                    provider_wire.as_str(),
                    launch.session_id
                );
                break;
            }
        }
    }

    let parsed = if let Some(mut parser) = sse_parser {
        parser.finish()
    } else if !json_overflow && !json_buf.is_empty() {
        parse_usage_json(provider_wire, &json_buf, &upstream_path)
    } else {
        None
    };

    // Persist atomic daily & per-session totals BEFORE sending the final
    // HTTP/1.1 terminating chunk (`0\r\n\r\n`) so that by the time the client
    // receives EOF and issues its next turn, the updated spend is guaranteed
    // to be committed and enforced immediately with zero race window.
    if let Some((usage, model_opt)) = parsed {
        let (catalog, _) = load_pricing_catalog(Some(&inner.config_dir));
        let pricing =
            resolve_model_pricing(&catalog, model_opt.as_deref(), provider_wire.as_str());
        let cost_nano = compute_cost_nano_usd(usage, pricing);
        let model_label = model_opt.unwrap_or_else(|| pricing.model_id.clone());
        if let Err(err) = inner.store.record_usage(
            &today,
            &launch.session_id,
            provider_wire.as_str(),
            &model_label,
            &launch.repo_path,
            usage,
            cost_nano,
        ) {
            log::error!(
                target: "spend_proxy",
                "failed to persist live spend for session={}: {err}",
                launch.session_id
            );
        }
    }

    let _ = stream.write_all(b"0\r\n\r\n").await;
    let _ = stream.flush().await;

    Ok(())
}

// ---------------------------------------------------------------------------
// Wire-format token usage parsers (Anthropic, OpenAI, Gemini — JSON & SSE)
// ---------------------------------------------------------------------------

fn json_u64(v: &serde_json::Value) -> u64 {
    if let Some(u) = v.as_u64() {
        return u;
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f > 0.0 {
            return f.ceil().clamp(0.0, u64::MAX as f64) as u64;
        }
    }
    0
}

fn non_empty_str(v: Option<&serde_json::Value>) -> Option<String> {
    v.and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn has_any_tokens(u: TokenUsage) -> bool {
    u.input > 0 || u.output > 0 || u.cache_read > 0 || u.cache_creation > 0
}

/// Extracts a Gemini model id from paths like `/v1beta/models/gemini-2.5-pro:streamGenerateContent`.
fn extract_gemini_model_from_path(path: &str) -> Option<String> {
    let path_only = path.split('?').next().unwrap_or(path);
    let after = path_only.split("/models/").nth(1)?;
    let model = after.split(':').next()?.trim();
    if model.is_empty() {
        None
    } else {
        Some(model.to_string())
    }
}

#[derive(Default)]
struct UsageAccumulator {
    usage: TokenUsage,
    model: Option<String>,
}

impl UsageAccumulator {
    fn absorb_anthropic(&mut self, val: &serde_json::Value) {
        if let Some(m) = non_empty_str(val.get("model")) {
            self.model = Some(m);
        }
        if let Some(msg) = val.get("message") {
            if let Some(m) = non_empty_str(msg.get("model")) {
                self.model = Some(m);
            }
            if let Some(u) = msg.get("usage") {
                self.absorb_anthropic_usage_obj(u);
            }
        }
        if let Some(u) = val.get("usage") {
            self.absorb_anthropic_usage_obj(u);
        }
    }

    fn absorb_anthropic_usage_obj(&mut self, u: &serde_json::Value) {
        if let Some(v) = u.get("input_tokens") {
            self.usage.input = self.usage.input.max(json_u64(v));
        }
        if let Some(v) = u.get("output_tokens") {
            self.usage.output = self.usage.output.max(json_u64(v));
        }
        if let Some(v) = u.get("cache_read_input_tokens") {
            self.usage.cache_read = self.usage.cache_read.max(json_u64(v));
        }
        if let Some(v) = u.get("cache_creation_input_tokens") {
            self.usage.cache_creation = self.usage.cache_creation.max(json_u64(v));
        }
    }

    fn absorb_openai(&mut self, val: &serde_json::Value) {
        if let Some(m) = non_empty_str(val.get("model")) {
            self.model = Some(m);
        }
        if let Some(resp) = val.get("response") {
            if let Some(m) = non_empty_str(resp.get("model")) {
                self.model = Some(m);
            }
            if let Some(u) = resp.get("usage") {
                self.absorb_openai_usage_obj(u);
            }
        }
        if let Some(u) = val.get("usage") {
            self.absorb_openai_usage_obj(u);
        }
    }

    fn absorb_openai_usage_obj(&mut self, u: &serde_json::Value) {
        // Chat Completions API: prompt_tokens / completion_tokens / prompt_tokens_details.cached_tokens
        // Responses API:        input_tokens  / output_tokens     / input_tokens_details.cached_tokens
        let cached = u
            .get("prompt_tokens_details")
            .and_then(|d| d.get("cached_tokens"))
            .or_else(|| {
                u.get("input_tokens_details")
                    .and_then(|d| d.get("cached_tokens"))
            })
            .map(json_u64)
            .unwrap_or(0);

        let raw_input = u
            .get("prompt_tokens")
            .or_else(|| u.get("input_tokens"))
            .map(json_u64)
            .unwrap_or(0);
        let uncached_input = raw_input.saturating_sub(cached);

        let output = u
            .get("completion_tokens")
            .or_else(|| u.get("output_tokens"))
            .map(json_u64)
            .unwrap_or(0);

        self.usage.input = self.usage.input.max(uncached_input);
        self.usage.output = self.usage.output.max(output);
        self.usage.cache_read = self.usage.cache_read.max(cached);
    }

    fn absorb_gemini(&mut self, val: &serde_json::Value) {
        if let Some(arr) = val.as_array() {
            for item in arr {
                self.absorb_gemini(item);
            }
            return;
        }
        if let Some(m) = non_empty_str(val.get("modelVersion")) {
            self.model = Some(m);
        }
        if let Some(u) = val.get("usageMetadata") {
            let prompt = u.get("promptTokenCount").map(json_u64).unwrap_or(0);
            let cached = u.get("cachedContentTokenCount").map(json_u64).unwrap_or(0);
            let candidates = u.get("candidatesTokenCount").map(json_u64).unwrap_or(0);
            let thoughts = u.get("thoughtsTokenCount").map(json_u64).unwrap_or(0);

            let uncached_input = prompt.saturating_sub(cached);
            let output = candidates.saturating_add(thoughts);

            self.usage.input = self.usage.input.max(uncached_input);
            self.usage.output = self.usage.output.max(output);
            self.usage.cache_read = self.usage.cache_read.max(cached);
        }
    }

    fn absorb(&mut self, provider: ProviderWire, val: &serde_json::Value) {
        match provider {
            ProviderWire::Anthropic => self.absorb_anthropic(val),
            ProviderWire::OpenAi => self.absorb_openai(val),
            ProviderWire::Gemini => self.absorb_gemini(val),
        }
    }

    fn into_result(self) -> Option<(TokenUsage, Option<String>)> {
        if has_any_tokens(self.usage) {
            Some((self.usage, self.model))
        } else {
            None
        }
    }
}

/// Parses token usage and model name from a complete JSON provider response.
pub fn parse_usage_json(
    provider: ProviderWire,
    body: &[u8],
    request_path: &str,
) -> Option<(TokenUsage, Option<String>)> {
    let val: serde_json::Value = serde_json::from_slice(body).ok()?;
    let mut acc = UsageAccumulator::default();
    if provider == ProviderWire::Gemini {
        acc.model = extract_gemini_model_from_path(request_path);
    }
    acc.absorb(provider, &val);
    acc.into_result()
}

/// Incremental SSE parser that processes chunks on the fly without buffering
/// the entire response stream.
pub struct SseUsageParser {
    provider: ProviderWire,
    acc: UsageAccumulator,
    line_buf: Vec<u8>,
    drop_line: bool,
}

impl SseUsageParser {
    pub fn new(provider: ProviderWire, request_path: &str) -> Self {
        let mut acc = UsageAccumulator::default();
        if provider == ProviderWire::Gemini {
            acc.model = extract_gemini_model_from_path(request_path);
        }
        Self {
            provider,
            acc,
            line_buf: Vec::new(),
            drop_line: false,
        }
    }

    pub fn feed(&mut self, chunk: &[u8]) {
        for &b in chunk {
            if b == b'\n' {
                if !self.drop_line {
                    self.process_line();
                }
                self.line_buf.clear();
                self.drop_line = false;
            } else if !self.drop_line {
                if self.line_buf.len() < MAX_SSE_LINE_BYTES {
                    self.line_buf.push(b);
                } else {
                    self.line_buf.clear();
                    self.drop_line = true;
                }
            }
        }
    }

    pub fn finish(&mut self) -> Option<(TokenUsage, Option<String>)> {
        if !self.drop_line && !self.line_buf.is_empty() {
            self.process_line();
            self.line_buf.clear();
        }
        std::mem::take(&mut self.acc).into_result()
    }

    fn process_line(&mut self) {
        let Ok(line) = std::str::from_utf8(&self.line_buf) else {
            return;
        };
        let trimmed = line.trim();
        let Some(payload) = trimmed.strip_prefix("data:") else {
            return;
        };
        let data = payload.trim();
        if data.is_empty() || data == "[DONE]" {
            return;
        }
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(data) {
            self.acc.absorb(self.provider, &val);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::insights::spend::{save_breaker_config_in_dir, SpendBreakerConfig};

    #[test]
    fn parses_anthropic_json_and_sse_usage() {
        let json = serde_json::json!({
            "id": "msg_1",
            "model": "claude-sonnet-4-6",
            "usage": {
                "input_tokens": 1000,
                "output_tokens": 500,
                "cache_read_input_tokens": 2000,
                "cache_creation_input_tokens": 300
            }
        });
        let (u, m) =
            parse_usage_json(ProviderWire::Anthropic, json.to_string().as_bytes(), "/v1/messages")
                .unwrap();
        assert_eq!(m.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(
            u,
            TokenUsage {
                input: 1000,
                output: 500,
                cache_read: 2000,
                cache_creation: 300,
            }
        );

        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-opus-4-6\",\"usage\":{\"input_tokens\":1200,\"output_tokens\":1,\"cache_read_input_tokens\":500,\"cache_creation_input_tokens\":100}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"hello\"}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":450}}\n\n",
        );
        let mut parser = SseUsageParser::new(ProviderWire::Anthropic, "/v1/messages");
        for chunk in sse.as_bytes().chunks(17) {
            parser.feed(chunk);
        }
        let (su, sm) = parser.finish().unwrap();
        assert_eq!(sm.as_deref(), Some("claude-opus-4-6"));
        assert_eq!(
            su,
            TokenUsage {
                input: 1200,
                output: 450,
                cache_read: 500,
                cache_creation: 100,
            }
        );
    }

    #[test]
    fn parses_openai_chat_and_responses_json_and_sse() {
        let chat_json = serde_json::json!({
            "model": "gpt-4o-mini-2024-07-18",
            "usage": {
                "prompt_tokens": 1000,
                "completion_tokens": 250,
                "prompt_tokens_details": { "cached_tokens": 400 }
            }
        });
        let (u, m) = parse_usage_json(
            ProviderWire::OpenAi,
            chat_json.to_string().as_bytes(),
            "/v1/chat/completions",
        )
        .unwrap();
        assert_eq!(m.as_deref(), Some("gpt-4o-mini-2024-07-18"));
        assert_eq!(
            u,
            TokenUsage {
                input: 600,
                output: 250,
                cache_read: 400,
                cache_creation: 0,
            }
        );

        let responses_sse = concat!(
            "event: response.created\n",
            "data: {\"type\":\"response.created\",\"response\":{\"model\":\"gpt-5\"}}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":2000,\"output_tokens\":800,\"input_tokens_details\":{\"cached_tokens\":500}}}}\n\n",
            "data: [DONE]\n\n",
        );
        let mut parser = SseUsageParser::new(ProviderWire::OpenAi, "/v1/responses");
        parser.feed(responses_sse.as_bytes());
        let (su, sm) = parser.finish().unwrap();
        assert_eq!(sm.as_deref(), Some("gpt-5"));
        assert_eq!(
            su,
            TokenUsage {
                input: 1500,
                output: 800,
                cache_read: 500,
                cache_creation: 0,
            }
        );
    }

    #[test]
    fn parses_gemini_json_and_sse_usage() {
        let gemini_sse = concat!(
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hi\"}]}}],\"usageMetadata\":{\"promptTokenCount\":1000,\"candidatesTokenCount\":50,\"cachedContentTokenCount\":200},\"modelVersion\":\"gemini-2.5-pro\"}\n\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\" there\"}]}}],\"usageMetadata\":{\"promptTokenCount\":1000,\"candidatesTokenCount\":300,\"thoughtsTokenCount\":100,\"cachedContentTokenCount\":200},\"modelVersion\":\"gemini-2.5-pro\"}\n\n",
        );
        let mut parser = SseUsageParser::new(
            ProviderWire::Gemini,
            "/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse",
        );
        parser.feed(gemini_sse.as_bytes());
        let (u, m) = parser.finish().unwrap();
        assert_eq!(m.as_deref(), Some("gemini-2.5-pro"));
        assert_eq!(
            u,
            TokenUsage {
                input: 800,
                output: 400,
                cache_read: 200,
                cache_creation: 0,
            }
        );
    }

    /// Spawns a local mock upstream HTTP server that replies with a fixed
    /// status, content-type, and body chunks.
    async fn start_mock_upstream(
        content_type: &'static str,
        chunks: Vec<Vec<u8>>,
    ) -> (SocketAddr, Arc<AtomicU64>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicU64::new(0));
        let hits_bg = Arc::clone(&hits);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                hits_bg.fetch_add(1, Ordering::Relaxed);
                let chunks_clone = chunks.clone();
                tokio::spawn(async move {
                    let _ = read_http_request(&mut sock).await;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    for c in chunks_clone {
                        let prefix = format!("{:x}\r\n", c.len());
                        let _ = sock.write_all(prefix.as_bytes()).await;
                        let _ = sock.write_all(&c).await;
                        let _ = sock.write_all(b"\r\n").await;
                        let _ = sock.flush().await;
                    }
                    let _ = sock.write_all(b"0\r\n\r\n").await;
                    let _ = sock.flush().await;
                });
            }
        });
        (addr, hits)
    }

    #[test]
    fn proxy_enforces_session_isolation_daily_cap_and_live_reload() {
        let dir = tempfile::tempdir().unwrap();
        // Set tight caps: $5 session cap, $8 daily cap.
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(8.0),
                session_cap_usd: Some(5.0),
            },
        )
        .unwrap();

        let rt = proxy_runtime().unwrap();
        // Each response uses claude-sonnet-4-6: 1M input ($3) + 200k output ($3) = $6.00.
        let anthropic_sse_chunks = vec![
            b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-4-6\",\"usage\":{\"input_tokens\":1000000,\"output_tokens\":1}}}\n\n".to_vec(),
            b"event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":200000}}\n\n".to_vec(),
        ];
        let (mock_addr, mock_hits) =
            rt.block_on(start_mock_upstream("text/event-stream", anthropic_sse_chunks));

        let proxy = SpendProxyServer::start(dir.path().to_path_buf()).unwrap();
        assert_eq!(proxy.addr().ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));

        let mut overrides = BTreeMap::new();
        overrides.insert("anthropic".to_string(), format!("http://{mock_addr}"));

        let binding_a = proxy
            .register_launch(LaunchSpec {
                session_id: "session-a".to_string(),
                provider: "claude".to_string(),
                repo_path: "/repo-one".to_string(),
                is_remote: false,
                upstream_overrides: overrides.clone(),
            })
            .unwrap();
        let binding_b = proxy
            .register_launch(LaunchSpec {
                session_id: "session-b".to_string(),
                provider: "claude".to_string(),
                repo_path: "/repo-two".to_string(),
                is_remote: false,
                upstream_overrides: overrides,
            })
            .unwrap();

        let base_a = binding_a.env.get("ANTHROPIC_BASE_URL").unwrap().clone();
        let base_b = binding_b.env.get("ANTHROPIC_BASE_URL").unwrap().clone();
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. Unauthorized token is rejected with 401.
        let unauth = rt
            .block_on(
                client
                    .post(format!("http://{}/p/bogus-token/anthropic/v1/messages", proxy.addr()))
                    .body("{}")
                    .send(),
            )
            .unwrap();
        assert_eq!(unauth.status().as_u16(), 401);

        // 2. Session A first request succeeds ($6.00 recorded immediately).
        let r1 = rt
            .block_on(
                client
                    .post(format!("{base_a}/v1/messages"))
                    .header("x-api-key", "sk-ant-test-secret")
                    .body("{\"messages\":[]}")
                    .send(),
            )
            .unwrap();
        assert_eq!(r1.status().as_u16(), 200);
        let body1 = rt.block_on(r1.text()).unwrap();
        assert!(body1.contains("message_delta"), "{body1}");
        assert_eq!(mock_hits.load(Ordering::Relaxed), 1);

        // 3. Session A second request is rejected with 429 (session cap $5 reached).
        let r2 = rt
            .block_on(
                client
                    .post(format!("{base_a}/v1/messages"))
                    .body("{}")
                    .send(),
            )
            .unwrap();
        assert_eq!(r2.status().as_u16(), 429);
        let err2 = rt.block_on(r2.text()).unwrap();
        assert!(err2.contains("spend_breaker_tripped"), "{err2}");
        assert!(err2.contains("\"scope\":\"session\""), "{err2}");

        // 4. Session B (different repo!) still succeeds because daily spend is $6 < $8 and Session B is $0 < $5!
        let r3 = rt
            .block_on(
                client
                    .post(format!("{base_b}/v1/messages"))
                    .body("{}")
                    .send(),
            )
            .unwrap();
        assert_eq!(r3.status().as_u16(), 200);
        let _ = rt.block_on(r3.text()).unwrap();
        assert_eq!(mock_hits.load(Ordering::Relaxed), 2);

        // Now global daily spend across /repo-one + /repo-two is $12 >= $8!
        // 5. Session B (and any new session C) is now blocked by the global daily cap with 429.
        let r4 = rt
            .block_on(
                client
                    .post(format!("{base_b}/v1/messages"))
                    .body("{}")
                    .send(),
            )
            .unwrap();
        assert_eq!(r4.status().as_u16(), 429);
        let err4 = rt.block_on(r4.text()).unwrap();
        assert!(err4.contains("spend_breaker_tripped"), "{err4}");
        assert!(err4.contains("\"scope\":\"daily\""), "{err4}");

        // 6. Raising the cap in Settings unblocks immediately WITHOUT restarting the proxy!
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(50.0),
                session_cap_usd: Some(20.0),
            },
        )
        .unwrap();
        let r5 = rt
            .block_on(
                client
                    .post(format!("{base_a}/v1/messages"))
                    .body("{}")
                    .send(),
            )
            .unwrap();
        assert_eq!(r5.status().as_u16(), 200);
        let _ = rt.block_on(r5.text()).unwrap();

        // 7. Disabling the breaker also unblocks immediately even with tiny caps.
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: false,
                daily_cap_usd: Some(1.0),
                session_cap_usd: Some(1.0),
            },
        )
        .unwrap();
        let r6 = rt
            .block_on(
                client
                    .post(format!("{base_a}/v1/messages"))
                    .body("{}")
                    .send(),
            )
            .unwrap();
        assert_eq!(r6.status().as_u16(), 200);
        let _ = rt.block_on(r6.text()).unwrap();

        proxy.shutdown();
    }

    #[test]
    fn detects_zero_traffic_and_known_ungated_providers() {
        let dir = tempfile::tempdir().unwrap();
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(25.0),
                session_cap_usd: Some(5.0),
            },
        )
        .unwrap();

        let proxy = SpendProxyServer::start(dir.path().to_path_buf()).unwrap();
        let emitted: Arc<Mutex<Vec<UngatedLaunchWarning>>> = Arc::new(Mutex::new(Vec::new()));
        let emitted_cb = Arc::clone(&emitted);
        proxy.set_warning_emitter(Arc::new(move |w| {
            emitted_cb.lock().unwrap().push(w);
        }));

        // Known pinned OAuth provider warns immediately at launch.
        let agy = proxy
            .register_launch(LaunchSpec {
                session_id: "sess-agy".to_string(),
                provider: "agy".to_string(),
                repo_path: "/repo".to_string(),
                is_remote: false,
                upstream_overrides: BTreeMap::new(),
            })
            .unwrap();
        assert!(agy.ungated_warning.is_some());
        assert_eq!(agy.ungated_warning.unwrap().kind, "pinned_endpoint");

        // Normal provider that never sends traffic through the proxy triggers zero_traffic warning.
        let _codex = proxy
            .register_launch(LaunchSpec {
                session_id: "sess-codex-silent".to_string(),
                provider: "codex".to_string(),
                repo_path: "/repo".to_string(),
                is_remote: false,
                upstream_overrides: BTreeMap::new(),
            })
            .unwrap();
        let warnings = proxy.check_zero_traffic_launches(Duration::ZERO);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].kind, "zero_traffic");
        assert_eq!(warnings[0].session_id, "sess-codex-silent");
        assert!(emitted.lock().unwrap().len() >= 2);

        proxy.shutdown();
    }

    #[test]
    fn fails_closed_when_spend_store_cannot_be_opened_while_armed() {
        let dir = tempfile::tempdir().unwrap();
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(25.0),
                session_cap_usd: Some(5.0),
            },
        )
        .unwrap();
        // Plant a directory where spend-live.sqlite belongs so opening fails.
        std::fs::create_dir_all(dir.path().join(crate::insights::spend_store::SPEND_LIVE_DB_FILE))
            .unwrap();

        let err = prepare_launch_in_dir(
            LaunchSpec {
                session_id: "sess-fail".to_string(),
                provider: "claude".to_string(),
                repo_path: "/repo".to_string(),
                is_remote: false,
                upstream_overrides: BTreeMap::new(),
            },
            Some(dir.path()),
        )
        .unwrap_err();
        assert!(err.contains("Spend breaker is armed"), "{err}");
    }
}
