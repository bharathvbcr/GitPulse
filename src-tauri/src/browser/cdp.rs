//! Lightweight async Chrome DevTools Protocol (CDP) WebSocket client built on
//! `tokio-tungstenite` (zero additional third-party dependencies).
//!
//! Strictly refuses any non-loopback WebSocket endpoint (`127.0.0.1` only).

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot, Mutex};
use tokio_tungstenite::tungstenite::Message;

/// Default timeout for a single CDP command round-trip.
const DEFAULT_CDP_TIMEOUT: Duration = Duration::from_secs(10);

/// An asynchronous CDP event received from the browser target.
#[derive(Clone, Debug)]
pub struct CdpEvent {
    pub method: String,
    pub params: Value,
    pub session_id: Option<String>,
}

/// Target descriptor returned by Chromium's `http://127.0.0.1:<port>/json/list`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CdpTargetInfo {
    pub id: String,
    #[serde(rename = "type")]
    pub target_type: String,
    pub url: String,
    pub web_socket_debugger_url: Option<String>,
}

/// Validates that a DevTools WebSocket or HTTP endpoint is strictly on `127.0.0.1`.
pub fn ensure_loopback_devtools_url(raw: &str) -> Result<url::Url, String> {
    let parsed = url::Url::parse(raw).map_err(|e| format!("invalid CDP URL {raw:?}: {e}"))?;
    if !matches!(parsed.scheme(), "ws" | "http") {
        return Err(format!("refused non-local CDP scheme: {}", parsed.scheme()));
    }
    if parsed.host_str() != Some("127.0.0.1") {
        return Err(format!(
            "refused non-loopback CDP host: {:?}",
            parsed.host_str()
        ));
    }
    Ok(parsed)
}

/// Discovers the first `page` target's WebSocket URL from `http://127.0.0.1:<port>/json/list`.
pub async fn discover_page_ws_url(port: u16) -> Result<String, String> {
    let list_url = format!("http://127.0.0.1:{port}/json/list");
    ensure_loopback_devtools_url(&list_url)?;
    let tls = crate::remote::tunnel::relay_tls_client_config()
        .map_err(|e| format!("could not configure loopback TLS client: {e}"))?;
    let client = reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .timeout(Duration::from_secs(5))
        .no_proxy()
        .build()
        .map_err(|e| format!("could not build loopback HTTP client: {e}"))?;

    for _ in 0..20 {
        if let Ok(resp) = client.get(&list_url).send().await {
            if let Ok(text) = resp.text().await {
                if let Ok(targets) = serde_json::from_str::<Vec<CdpTargetInfo>>(&text) {
                    if let Some(ws) = targets
                        .into_iter()
                        .find(|t| t.target_type == "page")
                        .and_then(|t| t.web_socket_debugger_url)
                    {
                        ensure_loopback_devtools_url(&ws)?;
                        return Ok(ws);
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    Err(format!(
        "no Chromium page target became available on 127.0.0.1:{port}"
    ))
}

/// Async multiplexed Chrome DevTools Protocol client.
pub struct CdpClient {
    next_id: AtomicU64,
    outbound: mpsc::UnboundedSender<String>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>,
    events: broadcast::Sender<CdpEvent>,
    reader_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    writer_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl CdpClient {
    /// Connects to a strictly loopback (`127.0.0.1`) CDP WebSocket endpoint.
    pub async fn connect(ws_url: &str) -> Result<Arc<Self>, String> {
        ensure_loopback_devtools_url(ws_url)?;
        let (ws_stream, _) = tokio_tungstenite::connect_async(ws_url)
            .await
            .map_err(|e| format!("CDP WebSocket connection failed ({ws_url}): {e}"))?;
        let (mut ws_sink, mut ws_source) = ws_stream.split();

        let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<String>();
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (events_tx, _) = broadcast::channel::<CdpEvent>(256);

        let writer_task = tokio::spawn(async move {
            while let Some(payload) = outbound_rx.recv().await {
                if ws_sink.send(Message::Text(payload.into())).await.is_err() {
                    break;
                }
            }
            let _ = ws_sink.close().await;
        });

        let pending_reader = Arc::clone(&pending);
        let events_reader = events_tx.clone();
        let reader_task = tokio::spawn(async move {
            while let Some(frame) = ws_source.next().await {
                let text = match frame {
                    Ok(Message::Text(t)) => t.to_string(),
                    Ok(Message::Close(_)) => break,
                    Ok(_) => continue,
                    Err(_) => break,
                };
                let Ok(val) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if let Some(id) = val.get("id").and_then(Value::as_u64) {
                    let tx = pending_reader.lock().await.remove(&id);
                    if let Some(tx) = tx {
                        if let Some(err) = val.get("error") {
                            let msg = err
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown CDP error")
                                .to_owned();
                            let _ = tx.send(Err(msg));
                        } else {
                            let result = val.get("result").cloned().unwrap_or(Value::Null);
                            let _ = tx.send(Ok(result));
                        }
                    }
                } else if let Some(method) = val.get("method").and_then(Value::as_str) {
                    let event = CdpEvent {
                        method: method.to_owned(),
                        params: val.get("params").cloned().unwrap_or(Value::Null),
                        session_id: val
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    };
                    let _ = events_reader.send(event);
                }
            }
            // Fail all in-flight callers if the socket drops.
            let mut map = pending_reader.lock().await;
            for (_, tx) in map.drain() {
                let _ = tx.send(Err("CDP connection closed".into()));
            }
            let _ = events_reader.send(CdpEvent {
                method: "__waylode_cdp_closed".into(),
                params: Value::Null,
                session_id: None,
            });
        });

        Ok(Arc::new(Self {
            next_id: AtomicU64::new(1),
            outbound: outbound_tx,
            pending,
            events: events_tx,
            reader_task: Mutex::new(Some(reader_task)),
            writer_task: Mutex::new(Some(writer_task)),
        }))
    }

    /// Subscribes to the broadcast stream of CDP events.
    pub fn subscribe(&self) -> broadcast::Receiver<CdpEvent> {
        self.events.subscribe()
    }

    /// Sends a CDP command and awaits its JSON result with [`DEFAULT_CDP_TIMEOUT`].
    pub async fn send(&self, method: &str, params: Value) -> Result<Value, String> {
        self.send_timeout(method, params, DEFAULT_CDP_TIMEOUT).await
    }

    /// Sends a CDP command with an explicit timeout.
    pub async fn send_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let payload = json!({
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string();

        if self.outbound.send(payload).is_err() {
            self.pending.lock().await.remove(&id);
            return Err(format!("CDP channel closed before sending {method}"));
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(format!("CDP response dropped for {method}")),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(format!("CDP command {method} timed out"))
            }
        }
    }

    /// Sends a fire-and-forget CDP command (such as `Page.screencastFrameAck`).
    pub fn send_fire_and_forget(&self, method: &str, params: Value) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string();
        let _ = self.outbound.send(payload);
    }

    /// Closes the WebSocket tasks cleanly.
    pub async fn close(&self) {
        if let Some(handle) = self.writer_task.lock().await.take() {
            handle.abort();
        }
        if let Some(handle) = self.reader_task.lock().await.take() {
            handle.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_loopback_devtools_urls() {
        assert!(ensure_loopback_devtools_url("ws://127.0.0.1:9222/devtools/page/1").is_ok());
        assert!(ensure_loopback_devtools_url("http://127.0.0.1:9222/json/list").is_ok());
        assert!(ensure_loopback_devtools_url("ws://example.com:9222/devtools/page/1").is_err());
        assert!(ensure_loopback_devtools_url("ws://0.0.0.0:9222/devtools/page/1").is_err());
        assert!(ensure_loopback_devtools_url("wss://127.0.0.1:9222/devtools/page/1").is_err());
    }
}
