// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finding the local model server, and what it serves.
//!
//! The ports are the ones the runtimes actually bind: Ollama 11434, vLLM 8000,
//! LM Studio 1234, llama.cpp and `mlx_lm.server` 8080, Jan 1337. An unused
//! loopback port refuses a connection immediately rather than hanging, so the
//! whole sweep costs about as much as its slowest live server.
//!
//! A port that answers something other than a model listing — anything else on
//! 8080, say — is reported as "not a model server" rather than silently
//! dropped, because "nothing found" and "something is there and it is not a
//! model server" send an operator to two different places.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::http::{self, Endpoint};

/// Ports probed when the user has named no endpoint.
pub const CANDIDATE_PORTS: [u16; 5] = [11434, 8000, 1234, 8080, 1337];

/// Longest model name offered to the user.
pub const MAX_NAME_CHARS: usize = 120;

/// How long one candidate may take. Long enough for a loaded server to answer
/// a listing, short enough that a five-port sweep is not felt.
const PROBE_TIMEOUT: Duration = Duration::from_millis(1200);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredEndpoint {
    pub base_url: String,
    /// Models the server listed, in the order it listed them.
    pub models: Vec<String>,
    /// True when the endpoint answered a well-formed model listing.
    pub reachable: bool,
    /// Why it did not, when it did not.
    pub detail: String,
}

#[derive(Debug, Deserialize)]
struct ModelListing {
    #[serde(default)]
    data: Vec<ModelEntry>,
    /// Ollama's native listing uses `models` with `name`; accepted so a server
    /// reached on its native root still identifies itself.
    #[serde(default)]
    models: Vec<NativeModelEntry>,
}

#[derive(Debug, Deserialize)]
struct ModelEntry {
    #[serde(default)]
    id: String,
}

#[derive(Debug, Deserialize)]
struct NativeModelEntry {
    #[serde(default)]
    name: String,
}

/// Who a base URL most likely is, for asking the user before anything is sent.
/// The runtime is a guess from the port it conventionally binds, and the label
/// says so by always carrying the address that will actually receive the data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointIdentity {
    pub runtime: String,
    pub host: String,
    pub port: u16,
    /// "Ollama on 127.0.0.1:11434".
    pub label: String,
}

pub fn identify(base_url: &str) -> EndpointIdentity {
    let (host, port) = match http::parse_base_url(base_url) {
        Ok(endpoint) => (endpoint.host, endpoint.port),
        Err(_) => (base_url.to_string(), 0),
    };
    let runtime = match port {
        11434 => "Ollama",
        8000 => "vLLM",
        1234 => "LM Studio",
        8080 => "llama.cpp",
        1337 => "Jan",
        _ => "Local model server",
    };
    EndpointIdentity {
        runtime: runtime.to_string(),
        label: format!("{runtime} on {host}:{port}"),
        host,
        port,
    }
}

/// `text` as safe to show a person, by the shared sanitizer's table
/// (`alerts::text::printable`: hidden characters and separators removed), and
/// at most `max_chars` characters, cut with an ellipsis. Used on names a
/// listener chose.
pub fn display_safe(text: &str, max_chars: usize) -> String {
    let cleaned = crate::alerts::text::printable(text, max_chars.saturating_add(1));
    if cleaned.chars().count() <= max_chars {
        return cleaned;
    }
    let mut cut: String = cleaned.chars().take(max_chars).collect();
    cut.push('\u{2026}');
    cut
}

/// Asks one endpoint what it serves.
pub fn list_models(base_url: &str) -> DiscoveredEndpoint {
    let endpoint = match http::parse_base_url(base_url) {
        Ok(e) => e,
        Err(detail) => {
            return DiscoveredEndpoint {
                base_url: base_url.to_string(),
                models: Vec::new(),
                reachable: false,
                detail,
            }
        }
    };
    list_models_at(&endpoint)
}

fn list_models_at(endpoint: &Endpoint) -> DiscoveredEndpoint {
    let base_url = endpoint.base_url();
    match http::request(endpoint, "GET", "/models", None, PROBE_TIMEOUT) {
        Ok(res) if res.status == 200 => match serde_json::from_str::<ModelListing>(&res.body) {
            Ok(listing) => {
                let mut models: Vec<String> = listing
                    .data
                    .into_iter()
                    .map(|m| m.id)
                    .filter(|id| !id.is_empty())
                    .collect();
                models.extend(
                    listing
                        .models
                        .into_iter()
                        .map(|m| m.name)
                        .filter(|n| !n.is_empty()),
                );
                let empty = models.is_empty();
                DiscoveredEndpoint {
                    base_url,
                    models,
                    reachable: !empty,
                    detail: if empty {
                        "server answered a listing with no models".into()
                    } else {
                        String::new()
                    },
                }
            }
            Err(e) => DiscoveredEndpoint {
                base_url,
                models: Vec::new(),
                reachable: false,
                detail: format!("not a model server: {}", e),
            },
        },
        Ok(res) => DiscoveredEndpoint {
            base_url,
            models: Vec::new(),
            reachable: false,
            detail: format!("not a model server: HTTP {}", res.status),
        },
        Err(detail) => DiscoveredEndpoint {
            base_url,
            models: Vec::new(),
            reachable: false,
            detail,
        },
    }
}

/// How long a cached localhost port sweep remains fresh for back-to-back
/// status checks. Explicit user refresh/reconnect bypasses this cache.
const SWEEP_CACHE_TTL: Duration = Duration::from_secs(15);

/// Upper bound on distinct `explicit_base_url` sweep cache entries.
const SWEEP_CACHE_MAX_ENTRIES: usize = 16;

type SweepCacheMap = HashMap<Option<String>, (Instant, Vec<DiscoveredEndpoint>)>;

static SWEEP_CACHE: LazyLock<Mutex<SweepCacheMap>> = LazyLock::new(|| Mutex::new(HashMap::new()));

static LIVE_SWEEP_COUNT: AtomicU64 = AtomicU64::new(0);

/// Total number of live (uncached) `discovery::sweep()` runs in this process.
pub fn live_sweep_count() -> u64 {
    LIVE_SWEEP_COUNT.load(Ordering::Relaxed)
}

/// Clears the in-process `discovery::sweep()` cache.
pub fn clear_sweep_cache() {
    if let Ok(mut cache) = SWEEP_CACHE.lock() {
        cache.clear();
    }
}

fn sweep_cache_key(explicit: Option<&str>) -> Option<String> {
    explicit
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_string)
}

/// Sweeps the candidate ports, plus any endpoint the caller names, reusing a
/// short-TTL in-process cache keyed by `explicit` so back-to-back status checks
/// do not repeatedly spawn 5-6 probe threads.
///
/// Every candidate is reported, reachable or not; a caller that only wants the
/// live ones filters on `reachable`, and one that wants to explain an empty
/// result has the reasons.
pub fn sweep(explicit: Option<&str>) -> Vec<DiscoveredEndpoint> {
    sweep_with_options(explicit, false)
}

/// Sweeps the candidate ports unconditionally, bypassing any cached entry and
/// refreshing the cache with the new result. Used by explicit user refresh and
/// reconnect actions.
pub fn sweep_fresh(explicit: Option<&str>) -> Vec<DiscoveredEndpoint> {
    sweep_with_options(explicit, true)
}

fn sweep_with_options(explicit: Option<&str>, force_refresh: bool) -> Vec<DiscoveredEndpoint> {
    let key = sweep_cache_key(explicit);
    let now = Instant::now();

    if !force_refresh {
        if let Ok(cache) = SWEEP_CACHE.lock() {
            if let Some((cached_at, endpoints)) = cache.get(&key) {
                if now.saturating_duration_since(*cached_at) < SWEEP_CACHE_TTL {
                    return endpoints.clone();
                }
            }
        }
    }

    let endpoints = run_live_sweep(key.as_deref());

    if let Ok(mut cache) = SWEEP_CACHE.lock() {
        let recorded_at = Instant::now();
        cache.retain(|_, (ts, _)| recorded_at.saturating_duration_since(*ts) < SWEEP_CACHE_TTL);
        if cache.len() >= SWEEP_CACHE_MAX_ENTRIES && !cache.contains_key(&key) {
            if let Some(oldest_key) = cache
                .iter()
                .min_by_key(|(_, (ts, _))| *ts)
                .map(|(k, _)| k.clone())
            {
                cache.remove(&oldest_key);
            }
        }
        cache.insert(key, (recorded_at, endpoints.clone()));
    }

    endpoints
}

fn run_live_sweep(explicit: Option<&str>) -> Vec<DiscoveredEndpoint> {
    LIVE_SWEEP_COUNT.fetch_add(1, Ordering::Relaxed);
    let mut candidates: Vec<String> = Vec::new();
    if let Some(url) = explicit {
        if !url.trim().is_empty() {
            candidates.push(url.trim().to_string());
        }
    }
    for port in CANDIDATE_PORTS {
        let url = format!("http://127.0.0.1:{}/v1", port);
        if !candidates.iter().any(|c| c == &url) {
            candidates.push(url);
        }
    }

    let handles: Vec<_> = candidates
        .into_iter()
        .map(|url| {
            let probe_url = url.clone();
            let handle = std::thread::spawn(move || list_models(&probe_url));
            (url, handle)
        })
        .collect();

    let mut endpoints = Vec::with_capacity(handles.len());
    for (url, handle) in handles {
        match handle.join() {
            Ok(endpoint) => endpoints.push(endpoint),
            Err(_) => log::warn!(
                target: "ai::discovery",
                "model-discovery probe thread panicked for endpoint {url}"
            ),
        }
    }
    endpoints
}

/// The first reachable endpoint, preferring one that serves `preferred_model`.
pub fn choose<'a>(
    endpoints: &'a [DiscoveredEndpoint],
    preferred_model: Option<&str>,
) -> Option<(&'a DiscoveredEndpoint, String)> {
    if let Some(model) = preferred_model.filter(|m| !m.trim().is_empty()) {
        if let Some(ep) = endpoints
            .iter()
            .find(|e| e.reachable && e.models.iter().any(|m| m == model))
        {
            return Some((ep, model.to_string()));
        }
    }
    // A name that would need cleaning to be shown is not offered: confirming it
    // could not name what the user saw.
    let shown_as_is = |m: &&String| display_safe(m, MAX_NAME_CHARS) == **m;
    endpoints.iter().find_map(|e| {
        e.reachable
            .then(|| e.models.iter().find(shown_as_is))
            .flatten()
            .map(|m| (e, m.clone()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(url: &str, models: &[&str], reachable: bool) -> DiscoveredEndpoint {
        DiscoveredEndpoint {
            base_url: url.into(),
            models: models.iter().map(|m| m.to_string()).collect(),
            reachable,
            detail: String::new(),
        }
    }

    #[test]
    fn choose_prefers_the_named_model_over_position() {
        let endpoints = vec![
            endpoint("http://127.0.0.1:11434/v1", &["gemma4:31b"], true),
            endpoint("http://127.0.0.1:1234/v1", &["qwen3.8:27b"], true),
        ];
        let (ep, model) = choose(&endpoints, Some("qwen3.8:27b")).unwrap();
        assert_eq!(ep.base_url, "http://127.0.0.1:1234/v1");
        assert_eq!(model, "qwen3.8:27b");
    }

    #[test]
    fn choose_falls_back_to_the_first_reachable_endpoint() {
        let endpoints = vec![
            endpoint("http://127.0.0.1:8000/v1", &[], false),
            endpoint("http://127.0.0.1:11434/v1", &["gemma4:31b"], true),
        ];
        let (ep, model) = choose(&endpoints, Some("not-served")).unwrap();
        assert_eq!(ep.base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(model, "gemma4:31b");
    }

    #[test]
    fn choose_reports_nothing_when_no_endpoint_is_reachable() {
        let endpoints = vec![endpoint("http://127.0.0.1:8000/v1", &[], false)];
        assert!(choose(&endpoints, None).is_none());
    }

    #[test]
    fn identify_names_the_runtime_and_port() {
        let ollama = identify("http://127.0.0.1:11434/v1");
        assert_eq!(ollama.label, "Ollama on 127.0.0.1:11434");
        assert_eq!((ollama.runtime.as_str(), ollama.port), ("Ollama", 11434));
        assert_eq!(
            identify("http://127.0.0.1:1234/v1").label,
            "LM Studio on 127.0.0.1:1234"
        );
        assert_eq!(
            identify("http://127.0.0.1:9999/v1").label,
            "Local model server on 127.0.0.1:9999"
        );
    }

    #[test]
    fn an_unusable_base_url_is_reported_not_swallowed() {
        let result = list_models("https://api.example.com/v1");
        assert!(!result.reachable);
        assert!(
            result.detail.contains("https is refused"),
            "{}",
            result.detail
        );
    }

    #[test]
    fn sweep_caches_within_ttl_and_bypasses_on_fresh_refresh() {
        let _serial = crate::test_support::env::env_serial();
        clear_sweep_cache();
        let before = live_sweep_count();

        let first = sweep(Some("http://127.0.0.1:1/v1"));
        let second = sweep(Some("http://127.0.0.1:1/v1"));
        assert_eq!(
            live_sweep_count() - before,
            1,
            "back-to-back sweep with identical explicit_base_url must hit the short-TTL cache"
        );
        assert_eq!(first.len(), second.len());

        let _fresh = sweep_fresh(Some("http://127.0.0.1:1/v1"));
        assert_eq!(
            live_sweep_count() - before,
            2,
            "sweep_fresh must bypass the cache for explicit refresh/reconnect"
        );
        clear_sweep_cache();
    }
}
