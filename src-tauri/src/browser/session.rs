//! Cross-platform Chromium CDP session manager.
//!
//! Manages up to [`super::MAX_PANES`] headless Chromium sidecar sessions across
//! macOS, Windows, and Linux:
//!
//! - Launches each session via [`super::chromium::ChromiumProcess`] (managed by
//!   `procguard`, strictly bound to `127.0.0.1:0` with an isolated temp profile).
//! - Enforces loopback-only navigation across all frames via CDP `Fetch`
//!   interception (`Fetch.requestPaused` -> `Fetch.failRequest` + `PageEvent::Refused`).
//! - Streams live viewport frames via `Page.startScreencast` and forwards
//!   pointer, wheel, and keyboard events via CDP `Input`.
//! - Supports live `DOM`, `CSS`, and `Overlay` inspection and reversible
//!   mutations recorded in the worktree-scoped [`super::journal`].

use super::cdp::{discover_page_ws_url, CdpClient, CdpEvent};
use super::chromium::ChromiumProcess;
use super::journal::{
    remove_journal, validate_mutation, with_journal, DomMutation, JournalEntry, MutationActor,
    MutationJournalState,
};
use super::sourcemap::{
    extract_source_mapping_url, load_source_map, resolve_worktree_path, SourceLocation,
};
use super::{
    cap, inspect_point_script, parse_evaluated_element_pick, policy, Bounds, BrowserElementPick,
    BrowserError, InspectPointOptions, PageEvent, PaneEvent, MAX_PANES, MAX_TITLE_CHARS,
    MAX_URL_CHARS,
};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use tokio::sync::Mutex;

/// Callback invoked for `PageEvent` notifications (loading, loaded, title, refused, terminated).
pub type PageEventSink = Arc<dyn Fn(PaneEvent) + Send + Sync>;

/// Live screencast frame emitted to the Svelte canvas.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BrowserFrameEvent {
    pub id: String,
    pub data_url: String,
    pub width: u32,
    pub height: u32,
    pub device_scale_factor: f64,
}

/// Callback invoked for streamed `Page.screencastFrame` updates.
pub type FrameEventSink = Arc<dyn Fn(BrowserFrameEvent) + Send + Sync>;

/// Pointer, wheel, or keyboard input forwarded from the Svelte canvas to CDP `Input`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrowserInputEvent {
    MouseMove {
        x: f64,
        y: f64,
        #[serde(default)]
        buttons: i64,
        #[serde(default)]
        modifiers: i64,
    },
    MouseDown {
        x: f64,
        y: f64,
        button: String,
        #[serde(default = "default_click_count")]
        click_count: i64,
        #[serde(default)]
        modifiers: i64,
    },
    MouseUp {
        x: f64,
        y: f64,
        button: String,
        #[serde(default = "default_click_count")]
        click_count: i64,
        #[serde(default)]
        modifiers: i64,
    },
    Wheel {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
        #[serde(default)]
        modifiers: i64,
    },
    KeyDown {
        key: String,
        code: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        key_code: i64,
        #[serde(default)]
        modifiers: i64,
    },
    KeyUp {
        key: String,
        code: String,
        #[serde(default)]
        key_code: i64,
        #[serde(default)]
        modifiers: i64,
    },
}

fn default_click_count() -> i64 {
    1
}

/// A single CSS declaration inside an inline style or matched rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CssPropertyEntry {
    pub name: String,
    pub value: String,
    pub important: bool,
    pub disabled: bool,
}

/// Source range inside a CDP stylesheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CssSourceRange {
    pub start_line: u32,
    pub start_column: u32,
    pub end_line: u32,
    pub end_column: u32,
}

/// A matched CSS rule returned by `CSS.getMatchedStylesForNode`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchedCssRule {
    pub style_sheet_id: String,
    pub selector_text: String,
    pub origin: String,
    pub properties: Vec<CssPropertyEntry>,
    pub range: Option<CssSourceRange>,
    pub source_url: String,
    pub source_location: Option<SourceLocation>,
}

/// Full live inspection payload for the Design Studio bottom split drawer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ElementStyleInspection {
    pub node_id: i64,
    pub selector: String,
    pub tag: String,
    pub text: String,
    pub outer_html: String,
    pub attributes: Vec<super::BrowserElementAttr>,
    pub inline_styles: Vec<CssPropertyEntry>,
    pub matched_rules: Vec<MatchedCssRule>,
    pub component_source: Option<SourceLocation>,
    pub is_sensitive_input: bool,
}

/// Metadata cached from `CSS.styleSheetAdded`.
#[derive(Clone, Debug, Default)]
struct StylesheetMeta {
    source_url: String,
    source_map_url: String,
}

/// One active Chromium CDP sidecar session.
pub struct CdpSession {
    id: String,
    process: Mutex<ChromiumProcess>,
    client: Arc<CdpClient>,
    stylesheets: Arc<Mutex<HashMap<String, StylesheetMeta>>>,
    event_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    viewport: Mutex<(u32, u32)>,
    screencast_active: Mutex<bool>,
}

impl CdpSession {
    /// Launches Chromium, connects over loopback CDP, enables required domains
    /// (`Page`, `DOM`, `CSS`, `Overlay`, `Fetch`), enforces loopback-only
    /// navigation, starts screencast streaming, and navigates to `url`.
    pub async fn launch(
        id: String,
        url: String,
        bounds: Bounds,
        page_sink: Option<PageEventSink>,
        frame_sink: Option<FrameEventSink>,
    ) -> Result<Arc<Self>, BrowserError> {
        policy::check_loopback(&url).map_err(BrowserError::Refused)?;

        let launch_id = id.clone();
        let process = tokio::task::spawn_blocking(move || ChromiumProcess::launch(&launch_id))
            .await
            .map_err(|e| BrowserError::Native(format!("Chromium launch task failed: {e}")))?
            .map_err(BrowserError::Native)?;

        let port = process.port();
        let page_ws = match discover_page_ws_url(port).await {
            Ok(ws) => ws,
            Err(err) => {
                let mut p = process;
                p.shutdown();
                return Err(BrowserError::Native(err));
            }
        };

        let client = match CdpClient::connect(&page_ws).await {
            Ok(c) => c,
            Err(err) => {
                let mut p = process;
                p.shutdown();
                return Err(BrowserError::Native(err));
            }
        };

        let width = (bounds.width.round() as u32).clamp(320, 3840);
        let height = (bounds.height.round() as u32).clamp(200, 2160);

        let stylesheets = Arc::new(Mutex::new(HashMap::new()));
        let mut rx = client.subscribe();

        // Enable core domains.
        let _ = client.send("Page.enable", json!({})).await;
        let _ = client.send("DOM.enable", json!({})).await;
        let _ = client.send("CSS.enable", json!({})).await;
        let _ = client.send("Overlay.enable", json!({})).await;
        let _ = client
            .send(
                "Fetch.enable",
                json!({
                    "patterns": [{
                        "urlPattern": "*",
                        "requestStage": "Request"
                    }]
                }),
            )
            .await;

        let _ = client
            .send(
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": width,
                    "height": height,
                    "deviceScaleFactor": 1,
                    "mobile": false
                }),
            )
            .await;

        // Spawn CDP event pump: loopback Fetch gate + screencast frames + page lifecycle.
        let event_client = Arc::clone(&client);
        let event_sheets = Arc::clone(&stylesheets);
        let event_id = id.clone();
        let event_page_sink = page_sink.clone();
        let event_frame_sink = frame_sink.clone();
        let event_task = tokio::spawn(async move {
            loop {
                let ev = match rx.recv().await {
                    Ok(ev) => ev,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                handle_cdp_event(
                    &event_id,
                    &event_client,
                    &event_sheets,
                    event_page_sink.as_ref(),
                    event_frame_sink.as_ref(),
                    ev,
                )
                .await;
            }
        });

        let session = Arc::new(Self {
            id,
            process: Mutex::new(process),
            client,
            stylesheets,
            event_task: Mutex::new(Some(event_task)),
            viewport: Mutex::new((width, height)),
            screencast_active: Mutex::new(false),
        });

        session.start_screencast(width, height).await;

        if url != "about:blank" {
            session.navigate(&url).await?;
        }

        Ok(session)
    }

    /// The OS PID of the underlying Chromium process (useful for tests/diagnostics).
    pub async fn pid(&self) -> u32 {
        self.process.lock().await.pid()
    }

    async fn start_screencast(&self, width: u32, height: u32) {
        let mut active = self.screencast_active.lock().await;
        let _ = self
            .client
            .send(
                "Page.startScreencast",
                json!({
                    "format": "jpeg",
                    "quality": 80,
                    "maxWidth": width.clamp(320, 2560),
                    "maxHeight": height.clamp(200, 1600),
                    "everyNthFrame": 1
                }),
            )
            .await;
        *active = true;
    }

    async fn stop_screencast(&self) {
        let mut active = self.screencast_active.lock().await;
        if *active {
            let _ = self.client.send("Page.stopScreencast", json!({})).await;
            *active = false;
        }
    }

    pub async fn set_bounds(&self, bounds: Bounds) -> Result<(), BrowserError> {
        let width = (bounds.width.round() as u32).clamp(320, 3840);
        let height = (bounds.height.round() as u32).clamp(200, 2160);
        let mut vp = self.viewport.lock().await;
        if *vp == (width, height) {
            return Ok(());
        }
        *vp = (width, height);
        drop(vp);

        self.client
            .send(
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": width,
                    "height": height,
                    "deviceScaleFactor": 1,
                    "mobile": false
                }),
            )
            .await
            .map_err(BrowserError::Native)?;

        if *self.screencast_active.lock().await {
            self.start_screencast(width, height).await;
        }
        Ok(())
    }

    pub async fn set_visible(&self, visible: bool) -> Result<(), BrowserError> {
        if visible {
            let (w, h) = *self.viewport.lock().await;
            self.start_screencast(w, h).await;
        } else {
            self.stop_screencast().await;
        }
        Ok(())
    }

    pub async fn navigate(&self, url: &str) -> Result<(), BrowserError> {
        policy::check_loopback(url).map_err(BrowserError::Refused)?;
        self.client
            .send("Page.navigate", json!({ "url": url }))
            .await
            .map_err(BrowserError::Native)?;
        Ok(())
    }

    pub async fn go_back(&self) -> Result<(), BrowserError> {
        let hist = self
            .client
            .send("Page.getNavigationHistory", json!({}))
            .await
            .map_err(BrowserError::Native)?;
        let current = hist
            .get("currentIndex")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if current > 0 {
            if let Some(entry_id) = hist
                .get("entries")
                .and_then(Value::as_array)
                .and_then(|arr| arr.get((current - 1) as usize))
                .and_then(|e| e.get("id"))
                .and_then(Value::as_i64)
            {
                self.client
                    .send("Page.navigateToHistoryEntry", json!({ "entryId": entry_id }))
                    .await
                    .map_err(BrowserError::Native)?;
            }
        }
        Ok(())
    }

    pub async fn go_forward(&self) -> Result<(), BrowserError> {
        let hist = self
            .client
            .send("Page.getNavigationHistory", json!({}))
            .await
            .map_err(BrowserError::Native)?;
        let current = hist
            .get("currentIndex")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if let Some(entry_id) = hist
            .get("entries")
            .and_then(Value::as_array)
            .and_then(|arr| arr.get((current + 1) as usize))
            .and_then(|e| e.get("id"))
            .and_then(Value::as_i64)
        {
            self.client
                .send("Page.navigateToHistoryEntry", json!({ "entryId": entry_id }))
                .await
                .map_err(BrowserError::Native)?;
        }
        Ok(())
    }

    pub async fn reload(&self) -> Result<(), BrowserError> {
        self.client
            .send("Page.reload", json!({}))
            .await
            .map_err(BrowserError::Native)?;
        Ok(())
    }

    pub async fn snapshot_png(&self) -> Result<Vec<u8>, BrowserError> {
        let res = self
            .client
            .send("Page.captureScreenshot", json!({ "format": "png" }))
            .await
            .map_err(BrowserError::Native)?;
        let b64 = res
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| BrowserError::Native("screenshot payload missing base64 data".into()))?;
        base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| BrowserError::Native(format!("invalid screenshot base64: {e}")))
    }

    pub async fn dispatch_input(&self, input: BrowserInputEvent) -> Result<(), BrowserError> {
        match input {
            BrowserInputEvent::MouseMove {
                x,
                y,
                buttons,
                modifiers,
            } => {
                self.client
                    .send(
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseMoved",
                            "x": x,
                            "y": y,
                            "buttons": buttons,
                            "modifiers": modifiers
                        }),
                    )
                    .await
                    .map_err(BrowserError::Native)?;
            }
            BrowserInputEvent::MouseDown {
                x,
                y,
                button,
                click_count,
                modifiers,
            } => {
                self.client
                    .send(
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mousePressed",
                            "x": x,
                            "y": y,
                            "button": sanitize_mouse_button(&button),
                            "clickCount": click_count.clamp(1, 3),
                            "modifiers": modifiers
                        }),
                    )
                    .await
                    .map_err(BrowserError::Native)?;
            }
            BrowserInputEvent::MouseUp {
                x,
                y,
                button,
                click_count,
                modifiers,
            } => {
                self.client
                    .send(
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseReleased",
                            "x": x,
                            "y": y,
                            "button": sanitize_mouse_button(&button),
                            "clickCount": click_count.clamp(1, 3),
                            "modifiers": modifiers
                        }),
                    )
                    .await
                    .map_err(BrowserError::Native)?;
            }
            BrowserInputEvent::Wheel {
                x,
                y,
                delta_x,
                delta_y,
                modifiers,
            } => {
                self.client
                    .send(
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseWheel",
                            "x": x,
                            "y": y,
                            "deltaX": delta_x,
                            "deltaY": delta_y,
                            "modifiers": modifiers
                        }),
                    )
                    .await
                    .map_err(BrowserError::Native)?;
            }
            BrowserInputEvent::KeyDown {
                key,
                code,
                text,
                key_code,
                modifiers,
            } => {
                let kind = if text.as_deref().is_some_and(|t| !t.is_empty()) {
                    "keyDown"
                } else {
                    "rawKeyDown"
                };
                self.client
                    .send(
                        "Input.dispatchKeyEvent",
                        json!({
                            "type": kind,
                            "key": key,
                            "code": code,
                            "text": text.unwrap_or_default(),
                            "windowsVirtualKeyCode": key_code,
                            "nativeVirtualKeyCode": key_code,
                            "modifiers": modifiers
                        }),
                    )
                    .await
                    .map_err(BrowserError::Native)?;
            }
            BrowserInputEvent::KeyUp {
                key,
                code,
                key_code,
                modifiers,
            } => {
                self.client
                    .send(
                        "Input.dispatchKeyEvent",
                        json!({
                            "type": "keyUp",
                            "key": key,
                            "code": code,
                            "windowsVirtualKeyCode": key_code,
                            "nativeVirtualKeyCode": key_code,
                            "modifiers": modifiers
                        }),
                    )
                    .await
                    .map_err(BrowserError::Native)?;
            }
        }
        Ok(())
    }

    /// Highlights the live DOM node at `(norm_x, norm_y)` via CDP `Overlay.highlightNode`,
    /// or clears the overlay if `clear == true`.
    pub async fn highlight_point(
        &self,
        norm_x: f64,
        norm_y: f64,
        clear: bool,
    ) -> Result<(), BrowserError> {
        if clear {
            let _ = self.client.send("Overlay.hideHighlight", json!({})).await;
            return Ok(());
        }
        let (vw, vh) = *self.viewport.lock().await;
        let px = (norm_x.clamp(0.0, 1.0) * f64::from(vw)).round() as i64;
        let py = (norm_y.clamp(0.0, 1.0) * f64::from(vh)).round() as i64;

        let loc = self
            .client
            .send(
                "DOM.getNodeForLocation",
                json!({
                    "x": px,
                    "y": py,
                    "includeUserAgentShadowDOM": false,
                    "ignorePointerEventsNone": false
                }),
            )
            .await;

        let Ok(loc) = loc else {
            let _ = self.client.send("Overlay.hideHighlight", json!({})).await;
            return Ok(());
        };
        let Some(backend_id) = loc.get("backendNodeId").and_then(Value::as_i64) else {
            let _ = self.client.send("Overlay.hideHighlight", json!({})).await;
            return Ok(());
        };

        let _ = self
            .client
            .send(
                "Overlay.highlightNode",
                json!({
                    "backendNodeId": backend_id,
                    "highlightConfig": {
                        "showInfo": true,
                        "showStyles": false,
                        "contentColor": { "r": 59, "g": 130, "b": 246, "a": 0.25 },
                        "paddingColor": { "r": 34, "g": 197, "b": 94, "a": 0.22 },
                        "borderColor": { "r": 234, "g": 179, "b": 8, "a": 0.35 },
                        "marginColor": { "r": 249, "g": 115, "b": 22, "a": 0.22 }
                    }
                }),
            )
            .await;
        Ok(())
    }

    /// Evaluates the bounded element inspection script at `(norm_x, norm_y)`.
    pub async fn inspect_point(
        &self,
        norm_x: f64,
        norm_y: f64,
        options: &InspectPointOptions,
    ) -> Result<BrowserElementPick, BrowserError> {
        let script = inspect_point_script(norm_x, norm_y, options);
        let res = self
            .client
            .send(
                "Runtime.evaluate",
                json!({
                    "expression": script,
                    "returnByValue": true
                }),
            )
            .await
            .map_err(BrowserError::Native)?;
        let raw = res
            .pointer("/result/value")
            .and_then(Value::as_str)
            .ok_or_else(|| BrowserError::Native("no DOM element found at the selected point".into()))?;
        parse_evaluated_element_pick(raw).map_err(BrowserError::Native)
    }

    async fn resolve_node_id(&self, selector: &str) -> Result<i64, BrowserError> {
        let doc = self
            .client
            .send("DOM.getDocument", json!({ "depth": 0 }))
            .await
            .map_err(BrowserError::Native)?;
        let root_id = doc
            .pointer("/root/nodeId")
            .and_then(Value::as_i64)
            .ok_or_else(|| BrowserError::Native("document root node unavailable".into()))?;
        let queried = self
            .client
            .send(
                "DOM.querySelector",
                json!({ "nodeId": root_id, "selector": selector }),
            )
            .await
            .map_err(BrowserError::Native)?;
        let node_id = queried
            .get("nodeId")
            .and_then(Value::as_i64)
            .filter(|&id| id > 0)
            .ok_or_else(|| {
                BrowserError::Native(format!("no DOM element matched selector {selector:?}"))
            })?;
        Ok(node_id)
    }

    async fn describe_node_tag_and_attrs(
        &self,
        node_id: i64,
    ) -> Result<(String, Vec<(String, String)>), BrowserError> {
        let desc = self
            .client
            .send("DOM.describeNode", json!({ "nodeId": node_id, "depth": 1 }))
            .await
            .map_err(BrowserError::Native)?;
        let tag = desc
            .pointer("/node/localName")
            .and_then(Value::as_str)
            .or_else(|| desc.pointer("/node/nodeName").and_then(Value::as_str))
            .unwrap_or("element")
            .to_ascii_lowercase();
        let attrs_res = self
            .client
            .send("DOM.getAttributes", json!({ "nodeId": node_id }))
            .await
            .unwrap_or(Value::Null);
        let mut attrs = Vec::new();
        if let Some(arr) = attrs_res.get("attributes").and_then(Value::as_array) {
            for pair in arr.chunks(2) {
                if let (Some(k), Some(v)) = (
                    pair.first().and_then(Value::as_str),
                    pair.get(1).and_then(Value::as_str),
                ) {
                    attrs.push((k.to_owned(), v.to_owned()));
                }
            }
        }
        Ok((tag, attrs))
    }

    /// Deep CDP `DOM` + `CSS` inspection with worktree-scoped Source Map v3 resolution.
    pub async fn inspect_styles(
        &self,
        selector: &str,
        worktree_root: Option<&Path>,
    ) -> Result<ElementStyleInspection, BrowserError> {
        let node_id = self.resolve_node_id(selector).await?;
        let (tag, raw_attrs) = self.describe_node_tag_and_attrs(node_id).await?;
        let is_sensitive = (tag == "input" || tag == "textarea")
            && raw_attrs.iter().any(|(k, v)| {
                let kl = k.to_ascii_lowercase();
                let vl = v.to_ascii_lowercase();
                (kl == "type" && vl == "password")
                    || ((kl == "name" || kl == "autocomplete")
                        && (vl.contains("password")
                            || vl.contains("secret")
                            || vl.contains("token")
                            || vl.contains("cc-")))
            });

        let outer_html = self
            .client
            .send("DOM.getOuterHTML", json!({ "nodeId": node_id }))
            .await
            .ok()
            .and_then(|v| v.get("outerHTML").and_then(Value::as_str).map(str::to_owned))
            .map(|h| cap(&h, 4096))
            .unwrap_or_default();

        // Read direct text content via DOM.describeNode children or Runtime.callFunctionOn.
        let text = if is_sensitive {
            String::new()
        } else {
            self.read_element_text(node_id).await.unwrap_or_default()
        };

        let inline_res = self
            .client
            .send("CSS.getInlineStylesForNode", json!({ "nodeId": node_id }))
            .await
            .unwrap_or(Value::Null);
        let inline_styles = parse_css_properties(inline_res.pointer("/inlineStyle/cssProperties"));

        let matched_res = self
            .client
            .send("CSS.getMatchedStylesForNode", json!({ "nodeId": node_id }))
            .await
            .unwrap_or(Value::Null);

        let sheets_snapshot = self.stylesheets.lock().await.clone();
        let mut matched_rules = Vec::new();
        if let Some(rules) = matched_res
            .get("matchedCSSRules")
            .and_then(Value::as_array)
        {
            for item in rules.iter().take(48) {
                let Some(rule) = item.get("rule") else {
                    continue;
                };
                let origin = rule
                    .get("origin")
                    .and_then(Value::as_str)
                    .unwrap_or("regular")
                    .to_owned();
                if origin == "user-agent" {
                    continue;
                }
                let style_sheet_id = rule
                    .get("styleSheetId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let selector_text = rule
                    .pointer("/selectorList/text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let properties = parse_css_properties(rule.pointer("/style/cssProperties"));
                let range = rule
                    .pointer("/style/range")
                    .and_then(|r| serde_json::from_value::<CssSourceRange>(r.clone()).ok());

                let meta = sheets_snapshot.get(&style_sheet_id);
                let source_url = meta
                    .map(|m| m.source_url.clone())
                    .unwrap_or_default();

                let source_location = if let Some(root) = worktree_root {
                    self.resolve_rule_source_location(
                        root,
                        &style_sheet_id,
                        meta,
                        range,
                    )
                    .await
                } else {
                    None
                };

                matched_rules.push(MatchedCssRule {
                    style_sheet_id,
                    selector_text,
                    origin,
                    properties,
                    range,
                    source_url,
                    source_location,
                });
            }
        }

        // Check component source attributes (`data-source`, `data-astro-source-file`, etc.).
        let component_source = worktree_root.and_then(|root| {
            resolve_component_source_from_attrs(root, &raw_attrs).or_else(|| {
                matched_rules
                    .iter()
                    .find_map(|r| r.source_location.clone())
            })
        });

        let attributes = raw_attrs
            .into_iter()
            .filter(|(k, _)| !(is_sensitive && k.eq_ignore_ascii_case("value")))
            .take(32)
            .map(|(name, value)| super::BrowserElementAttr {
                name: cap(&name, 64),
                value: cap(&value, 512),
            })
            .collect();

        Ok(ElementStyleInspection {
            node_id,
            selector: cap(selector, 512),
            tag,
            text,
            outer_html,
            attributes,
            inline_styles,
            matched_rules,
            component_source,
            is_sensitive_input: is_sensitive,
        })
    }

    async fn resolve_rule_source_location(
        &self,
        worktree_root: &Path,
        style_sheet_id: &str,
        meta: Option<&StylesheetMeta>,
        range: Option<CssSourceRange>,
    ) -> Option<SourceLocation> {
        let gen_line = range.map(|r| r.start_line).unwrap_or(0);
        let gen_col = range.map(|r| r.start_column).unwrap_or(0);
        let source_url = meta.map(|m| m.source_url.as_str()).unwrap_or("");
        let mut sm_url = meta
            .map(|m| m.source_map_url.clone())
            .unwrap_or_default();

        if sm_url.is_empty() && !style_sheet_id.is_empty() {
            if let Ok(text_res) = self
                .client
                .send(
                    "CSS.getStyleSheetText",
                    json!({ "styleSheetId": style_sheet_id }),
                )
                .await
            {
                if let Some(css_text) = text_res.get("text").and_then(Value::as_str) {
                    if let Some(extracted) = extract_source_mapping_url(css_text) {
                        sm_url = extracted;
                    }
                }
            }
        }

        if !sm_url.is_empty() {
            let base = if source_url.is_empty() {
                None
            } else {
                Some(source_url)
            };
            if let Ok(sm) = load_source_map(base, &sm_url).await {
                if let Some((orig_source, line, column)) = sm.resolve(gen_line, gen_col) {
                    if let Some(rel) = resolve_worktree_path(worktree_root, &orig_source) {
                        return Some(SourceLocation {
                            file: rel,
                            line,
                            column,
                            source_url: source_url.to_owned(),
                        });
                    }
                }
            }
        }

        if !source_url.is_empty() {
            if let Some(rel) = resolve_worktree_path(worktree_root, source_url) {
                return Some(SourceLocation {
                    file: rel,
                    line: gen_line + 1,
                    column: gen_col + 1,
                    source_url: source_url.to_owned(),
                });
            }
        }

        None
    }

    async fn read_element_text(&self, node_id: i64) -> Result<String, BrowserError> {
        let resolved = self
            .client
            .send("DOM.resolveNode", json!({ "nodeId": node_id }))
            .await
            .map_err(BrowserError::Native)?;
        let Some(object_id) = resolved.pointer("/object/objectId").and_then(Value::as_str) else {
            return Ok(String::new());
        };
        let res = self
            .client
            .send(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": "function() { return String(this.textContent || '').slice(0, 4096); }",
                    "returnByValue": true
                }),
            )
            .await
            .map_err(BrowserError::Native)?;
        Ok(res
            .pointer("/result/value")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned())
    }

    /// Applies a policy-validated DOM/CSS mutation over CDP and records it in the
    /// worktree-scoped mutation journal.
    pub async fn apply_mutation(
        &self,
        actor: MutationActor,
        worktree_root: Option<PathBuf>,
        mutation: DomMutation,
    ) -> Result<MutationJournalState, BrowserError> {
        let (before, after, source_file, source_line) = self
            .execute_mutation_on_cdp(&mutation, worktree_root.as_deref())
            .await?;

        let state = with_journal(&self.id, worktree_root.clone(), |journal| {
            journal.record(
                &self.id,
                actor,
                mutation,
                before,
                after,
                source_file,
                source_line,
            );
            journal.state(worktree_root.as_deref())
        });
        Ok(state)
    }

    async fn execute_mutation_on_cdp(
        &self,
        mutation: &DomMutation,
        worktree_root: Option<&Path>,
    ) -> Result<(Option<String>, Option<String>, Option<String>, Option<u32>), BrowserError> {
        match mutation {
            DomMutation::SetText { selector, text } => {
                let node_id = self.resolve_node_id(selector).await?;
                let (tag, attrs) = self.describe_node_tag_and_attrs(node_id).await?;
                validate_mutation(Some(&tag), &attrs, mutation).map_err(BrowserError::Refused)?;

                let before = self.read_element_text(node_id).await.ok();
                let source = worktree_root
                    .and_then(|r| resolve_component_source_from_attrs(r, &attrs));

                // Prefer CDP DOM.setNodeValue on the first text child when present;
                // otherwise update textContent via Runtime.callFunctionOn.
                let desc = self
                    .client
                    .send("DOM.describeNode", json!({ "nodeId": node_id, "depth": 1 }))
                    .await
                    .unwrap_or(Value::Null);
                let text_child_id = desc
                    .pointer("/node/children")
                    .and_then(Value::as_array)
                    .and_then(|children| {
                        if children.len() == 1
                            && children[0].get("nodeType").and_then(Value::as_i64) == Some(3)
                        {
                            children[0].get("nodeId").and_then(Value::as_i64)
                        } else {
                            None
                        }
                    });

                if let Some(tid) = text_child_id.filter(|&id| id > 0) {
                    self.client
                        .send("DOM.setNodeValue", json!({ "nodeId": tid, "value": text }))
                        .await
                        .map_err(BrowserError::Native)?;
                } else {
                    let resolved = self
                        .client
                        .send("DOM.resolveNode", json!({ "nodeId": node_id }))
                        .await
                        .map_err(BrowserError::Native)?;
                    let object_id = resolved
                        .pointer("/object/objectId")
                        .and_then(Value::as_str)
                        .ok_or_else(|| BrowserError::Native("could not resolve DOM node".into()))?;
                    self.client
                        .send(
                            "Runtime.callFunctionOn",
                            json!({
                                "objectId": object_id,
                                "functionDeclaration": "function(v) { this.textContent = v; }",
                                "arguments": [{ "value": text }]
                            }),
                        )
                        .await
                        .map_err(BrowserError::Native)?;
                }

                Ok((
                    before,
                    Some(text.clone()),
                    source.as_ref().map(|s| s.file.clone()),
                    source.map(|s| s.line),
                ))
            }
            DomMutation::SetAttribute {
                selector,
                name,
                value,
            } => {
                let node_id = self.resolve_node_id(selector).await?;
                let (tag, attrs) = self.describe_node_tag_and_attrs(node_id).await?;
                validate_mutation(Some(&tag), &attrs, mutation).map_err(BrowserError::Refused)?;

                let before = attrs
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.clone());
                let source = worktree_root
                    .and_then(|r| resolve_component_source_from_attrs(r, &attrs));

                match value {
                    Some(val) => {
                        self.client
                            .send(
                                "DOM.setAttributeValue",
                                json!({ "nodeId": node_id, "name": name, "value": val }),
                            )
                            .await
                            .map_err(BrowserError::Native)?;
                    }
                    None => {
                        self.client
                            .send(
                                "DOM.removeAttribute",
                                json!({ "nodeId": node_id, "name": name }),
                            )
                            .await
                            .map_err(BrowserError::Native)?;
                    }
                }

                Ok((
                    before,
                    value.clone(),
                    source.as_ref().map(|s| s.file.clone()),
                    source.map(|s| s.line),
                ))
            }
            DomMutation::SetInlineStyle {
                selector,
                property,
                value,
            } => {
                let node_id = self.resolve_node_id(selector).await?;
                let (tag, attrs) = self.describe_node_tag_and_attrs(node_id).await?;
                validate_mutation(Some(&tag), &attrs, mutation).map_err(BrowserError::Refused)?;

                let inline_res = self
                    .client
                    .send("CSS.getInlineStylesForNode", json!({ "nodeId": node_id }))
                    .await
                    .map_err(BrowserError::Native)?;
                let existing_props =
                    parse_css_properties(inline_res.pointer("/inlineStyle/cssProperties"));
                let before = existing_props
                    .iter()
                    .find(|p| p.name.eq_ignore_ascii_case(property))
                    .map(|p| p.value.clone());

                let style_sheet_id = inline_res
                    .pointer("/inlineStyle/styleSheetId")
                    .and_then(Value::as_str);
                let range = inline_res.pointer("/inlineStyle/range").cloned();
                let current_css_text = inline_res
                    .pointer("/inlineStyle/cssText")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let updated_css_text = upsert_css_declaration(current_css_text, property, value);

                if let (Some(ssid), Some(rng)) = (style_sheet_id, range) {
                    self.client
                        .send(
                            "CSS.setStyleTexts",
                            json!({
                                "edits": [{
                                    "styleSheetId": ssid,
                                    "range": rng,
                                    "text": updated_css_text
                                }]
                            }),
                        )
                        .await
                        .map_err(BrowserError::Native)?;
                } else {
                    self.client
                        .send(
                            "DOM.setAttributeValue",
                            json!({
                                "nodeId": node_id,
                                "name": "style",
                                "value": updated_css_text
                            }),
                        )
                        .await
                        .map_err(BrowserError::Native)?;
                }

                let source = worktree_root
                    .and_then(|r| resolve_component_source_from_attrs(r, &attrs));
                Ok((
                    before,
                    Some(value.clone()),
                    source.as_ref().map(|s| s.file.clone()),
                    source.map(|s| s.line),
                ))
            }
            DomMutation::SetCssRuleProperty {
                style_sheet_id,
                selector_text,
                property,
                value,
                source_file,
                source_line,
            } => {
                validate_mutation(None, &[], mutation).map_err(BrowserError::Refused)?;

                // Locate the live rule's current range and text by querying the stylesheet.
                let sheet_text_res = self
                    .client
                    .send(
                        "CSS.getStyleSheetText",
                        json!({ "styleSheetId": style_sheet_id }),
                    )
                    .await
                    .map_err(BrowserError::Native)?;
                let sheet_text = sheet_text_res
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BrowserError::Native("stylesheet text unavailable".into()))?;

                let (before, updated_sheet) =
                    update_stylesheet_rule_text(sheet_text, selector_text, property, value)
                        .ok_or_else(|| {
                            BrowserError::Native(format!(
                                "could not locate CSS rule {selector_text:?} in stylesheet"
                            ))
                        })?;

                self.client
                    .send(
                        "CSS.setStyleSheetText",
                        json!({
                            "styleSheetId": style_sheet_id,
                            "text": updated_sheet
                        }),
                    )
                    .await
                    .map_err(BrowserError::Native)?;

                let resolved_file = worktree_root.and_then(|root| {
                    source_file
                        .as_deref()
                        .and_then(|f| resolve_worktree_path(root, f))
                });

                Ok((before, Some(value.clone()), resolved_file, *source_line))
            }
        }
    }

    pub async fn undo(
        &self,
        worktree_root: Option<PathBuf>,
    ) -> Result<MutationJournalState, BrowserError> {
        let undone: Option<JournalEntry> = with_journal(&self.id, worktree_root.clone(), |j| {
            j.mark_undo()
        });
        if let Some(entry) = undone {
            let inverse = inverse_mutation(&entry);
            let _ = self
                .execute_mutation_on_cdp(&inverse, worktree_root.as_deref())
                .await?;
        }
        Ok(with_journal(&self.id, worktree_root.clone(), |j| {
            j.state(worktree_root.as_deref())
        }))
    }

    pub async fn redo(
        &self,
        worktree_root: Option<PathBuf>,
    ) -> Result<MutationJournalState, BrowserError> {
        let redone: Option<JournalEntry> = with_journal(&self.id, worktree_root.clone(), |j| {
            j.mark_redo()
        });
        if let Some(entry) = redone {
            let _ = self
                .execute_mutation_on_cdp(&entry.mutation, worktree_root.as_deref())
                .await?;
        }
        Ok(with_journal(&self.id, worktree_root.clone(), |j| {
            j.state(worktree_root.as_deref())
        }))
    }

    pub async fn shutdown(&self) {
        self.stop_screencast().await;
        if let Some(task) = self.event_task.lock().await.take() {
            task.abort();
        }
        self.client.close().await;
        let mut proc = self.process.lock().await;
        proc.shutdown();
    }
}

fn inverse_mutation(entry: &JournalEntry) -> DomMutation {
    match &entry.mutation {
        DomMutation::SetText { selector, .. } => DomMutation::SetText {
            selector: selector.clone(),
            text: entry.before_value.clone().unwrap_or_default(),
        },
        DomMutation::SetAttribute { selector, name, .. } => DomMutation::SetAttribute {
            selector: selector.clone(),
            name: name.clone(),
            value: entry.before_value.clone(),
        },
        DomMutation::SetInlineStyle {
            selector, property, ..
        } => DomMutation::SetInlineStyle {
            selector: selector.clone(),
            property: property.clone(),
            value: entry.before_value.clone().unwrap_or_default(),
        },
        DomMutation::SetCssRuleProperty {
            style_sheet_id,
            selector_text,
            property,
            source_file,
            source_line,
            ..
        } => DomMutation::SetCssRuleProperty {
            style_sheet_id: style_sheet_id.clone(),
            selector_text: selector_text.clone(),
            property: property.clone(),
            value: entry.before_value.clone().unwrap_or_default(),
            source_file: source_file.clone(),
            source_line: *source_line,
        },
    }
}

fn sanitize_mouse_button(raw: &str) -> &'static str {
    match raw {
        "left" => "left",
        "middle" => "middle",
        "right" => "right",
        "back" => "back",
        "forward" => "forward",
        _ => "none",
    }
}

fn parse_css_properties(val: Option<&Value>) -> Vec<CssPropertyEntry> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let name = item.get("name")?.as_str()?.trim();
            if name.is_empty() {
                return None;
            }
            let value = item
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            Some(CssPropertyEntry {
                name: cap(name, 128),
                value: cap(value, 512),
                important: item
                    .get("important")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                disabled: item
                    .get("disabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })
        })
        .take(64)
        .collect()
}

fn resolve_component_source_from_attrs(
    worktree_root: &Path,
    attrs: &[(String, String)],
) -> Option<SourceLocation> {
    for key in ["data-source", "data-astro-source-file", "data-waylode-source"] {
        if let Some((_, raw)) = attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)) {
            let (file_part, line_num) = split_file_and_line(raw);
            if let Some(rel) = resolve_worktree_path(worktree_root, file_part) {
                let explicit_line = attrs
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("data-astro-source-loc"))
                    .and_then(|(_, v)| v.split(':').next()?.parse::<u32>().ok());
                return Some(SourceLocation {
                    file: rel,
                    line: explicit_line.or(line_num).unwrap_or(1),
                    column: 1,
                    source_url: raw.clone(),
                });
            }
        }
    }
    None
}

fn split_file_and_line(raw: &str) -> (&str, Option<u32>) {
    if let Some((lhs, rhs)) = raw.rsplit_once(':') {
        if let Ok(line) = rhs.parse::<u32>() {
            return (lhs, Some(line));
        }
    }
    (raw, None)
}

fn upsert_css_declaration(css_text: &str, property: &str, value: &str) -> String {
    let prop_lower = property.trim().to_ascii_lowercase();
    let mut decls: Vec<(String, String)> = Vec::new();
    let mut found = false;
    for part in css_text.split(';') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let kt = k.trim();
            if kt.to_ascii_lowercase() == prop_lower {
                found = true;
                if !value.trim().is_empty() {
                    decls.push((property.trim().to_owned(), value.trim().to_owned()));
                }
            } else {
                decls.push((kt.to_owned(), v.trim().to_owned()));
            }
        }
    }
    if !found && !value.trim().is_empty() {
        decls.push((property.trim().to_owned(), value.trim().to_owned()));
    }
    decls
        .into_iter()
        .map(|(k, v)| format!("{k}: {v};"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn update_stylesheet_rule_text(
    sheet_text: &str,
    selector_text: &str,
    property: &str,
    value: &str,
) -> Option<(Option<String>, String)> {
    let sel_trimmed = selector_text.trim();
    if sel_trimmed.is_empty() {
        return None;
    }
    let idx = sheet_text.find(sel_trimmed)?;
    let brace_open_rel = sheet_text[idx..].find('{')?;
    let brace_open = idx + brace_open_rel;
    let brace_close_rel = sheet_text[brace_open + 1..].find('}')?;
    let brace_close = brace_open + 1 + brace_close_rel;

    let body = &sheet_text[brace_open + 1..brace_close];
    let prop_lower = property.trim().to_ascii_lowercase();
    let before = body.split(';').find_map(|part| {
        let (k, v) = part.split_once(':')?;
        if k.trim().to_ascii_lowercase() == prop_lower {
            Some(v.trim().to_owned())
        } else {
            None
        }
    });
    let new_body = upsert_css_declaration(body, property, value);
    let mut updated = String::with_capacity(sheet_text.len() + 64);
    updated.push_str(&sheet_text[..brace_open + 1]);
    updated.push(' ');
    updated.push_str(&new_body);
    updated.push(' ');
    updated.push_str(&sheet_text[brace_close..]);
    Some((before, updated))
}

async fn handle_cdp_event(
    session_id: &str,
    client: &Arc<CdpClient>,
    stylesheets: &Arc<Mutex<HashMap<String, StylesheetMeta>>>,
    page_sink: Option<&PageEventSink>,
    frame_sink: Option<&FrameEventSink>,
    ev: CdpEvent,
) {
    match ev.method.as_str() {
        "Fetch.requestPaused" => {
            let Some(request_id) = ev.params.get("requestId").and_then(Value::as_str) else {
                return;
            };
            let req_url = ev
                .params
                .pointer("/request/url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let resource_type = ev
                .params
                .get("resourceType")
                .and_then(Value::as_str)
                .unwrap_or("");

            // Enforce loopback-only target navigation across ALL frames (fail closed).
            if resource_type == "Document" && !policy::allows_navigation(req_url) {
                client.send_fire_and_forget(
                    "Fetch.failRequest",
                    json!({
                        "requestId": request_id,
                        "errorReason": "BlockedByClient"
                    }),
                );
                if let Some(sink) = page_sink {
                    sink(PaneEvent {
                        id: session_id.to_owned(),
                        event: PageEvent::Refused {
                            url: cap(req_url, MAX_URL_CHARS),
                        },
                    });
                }
            } else {
                client.send_fire_and_forget(
                    "Fetch.continueRequest",
                    json!({ "requestId": request_id }),
                );
            }
        }
        "Page.screencastFrame" => {
            if let Some(ack_id) = ev.params.get("sessionId").and_then(Value::as_i64) {
                client.send_fire_and_forget(
                    "Page.screencastFrameAck",
                    json!({ "sessionId": ack_id }),
                );
            }
            if let (Some(sink), Some(b64)) =
                (frame_sink, ev.params.get("data").and_then(Value::as_str))
            {
                let width = ev
                    .params
                    .pointer("/metadata/deviceWidth")
                    .and_then(Value::as_u64)
                    .unwrap_or(1280) as u32;
                let height = ev
                    .params
                    .pointer("/metadata/deviceHeight")
                    .and_then(Value::as_u64)
                    .unwrap_or(800) as u32;
                let scale = ev
                    .params
                    .pointer("/metadata/pageScaleFactor")
                    .and_then(Value::as_f64)
                    .unwrap_or(1.0);
                sink(BrowserFrameEvent {
                    id: session_id.to_owned(),
                    data_url: format!("data:image/jpeg;base64,{b64}"),
                    width,
                    height,
                    device_scale_factor: scale,
                });
            }
        }
        "Page.frameStartedLoading" => {
            if let Some(sink) = page_sink {
                let url = ev
                    .params
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if !url.is_empty() {
                    sink(PaneEvent {
                        id: session_id.to_owned(),
                        event: PageEvent::Loading {
                            url: cap(&url, MAX_URL_CHARS),
                        },
                    });
                }
            }
        }
        "Page.frameNavigated" => {
            // Only report top-level frame navigations (parentId absent).
            if ev.params.pointer("/frame/parentId").is_some() {
                return;
            }
            let url = ev
                .params
                .pointer("/frame/url")
                .and_then(Value::as_str)
                .unwrap_or("");
            if let Some(sink) = page_sink {
                if !url.is_empty() {
                    sink(PaneEvent {
                        id: session_id.to_owned(),
                        event: PageEvent::Loaded {
                            url: cap(url, MAX_URL_CHARS),
                        },
                    });
                }
            }
            // Fetch document title asynchronously.
            if let Some(sink) = page_sink.cloned() {
                let c = Arc::clone(client);
                let sid = session_id.to_owned();
                tokio::spawn(async move {
                    if let Ok(res) = c
                        .send(
                            "Runtime.evaluate",
                            json!({ "expression": "document.title", "returnByValue": true }),
                        )
                        .await
                    {
                        if let Some(title) = res.pointer("/result/value").and_then(Value::as_str) {
                            let trimmed = title.trim();
                            if !trimmed.is_empty() {
                                sink(PaneEvent {
                                    id: sid,
                                    event: PageEvent::Title {
                                        title: cap(trimmed, MAX_TITLE_CHARS),
                                    },
                                });
                            }
                        }
                    }
                });
            }
        }
        "CSS.styleSheetAdded" => {
            if let Some(header) = ev.params.get("header") {
                if let Some(ssid) = header.get("styleSheetId").and_then(Value::as_str) {
                    let source_url = header
                        .get("sourceURL")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let source_map_url = header
                        .get("sourceMapURL")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    stylesheets.lock().await.insert(
                        ssid.to_owned(),
                        StylesheetMeta {
                            source_url,
                            source_map_url,
                        },
                    );
                }
            }
        }
        "__waylode_cdp_closed" => {
            if let Some(sink) = page_sink {
                sink(PaneEvent {
                    id: session_id.to_owned(),
                    event: PageEvent::Terminated,
                });
            }
        }
        _ => {}
    }
}

/// Process-wide registry of active CDP sessions.
static SESSIONS: OnceLock<Mutex<HashMap<String, Arc<CdpSession>>>> = OnceLock::new();

fn sessions() -> &'static Mutex<HashMap<String, Arc<CdpSession>>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub async fn open_session(
    id: String,
    url: String,
    bounds: Bounds,
    page_sink: Option<PageEventSink>,
    frame_sink: Option<FrameEventSink>,
) -> Result<(), BrowserError> {
    {
        let map = sessions().lock().await;
        if map.contains_key(&id) {
            return Err(BrowserError::AlreadyOpen);
        }
        if map.len() >= MAX_PANES {
            return Err(BrowserError::TooMany);
        }
    }

    let session = CdpSession::launch(id.clone(), url, bounds, page_sink, frame_sink).await?;
    let mut map = sessions().lock().await;
    if map.contains_key(&id) {
        drop(map);
        session.shutdown().await;
        return Err(BrowserError::AlreadyOpen);
    }
    if map.len() >= MAX_PANES {
        drop(map);
        session.shutdown().await;
        return Err(BrowserError::TooMany);
    }
    map.insert(id, session);
    Ok(())
}

pub async fn get_session(id: &str) -> Result<Arc<CdpSession>, BrowserError> {
    sessions()
        .lock()
        .await
        .get(id)
        .cloned()
        .ok_or(BrowserError::NotOpen)
}

/// Returns the requested session by ID, or the first active session if `id` is `None`.
pub async fn resolve_session(id: Option<&str>) -> Result<(String, Arc<CdpSession>), BrowserError> {
    let map = sessions().lock().await;
    if let Some(requested) = id.map(str::trim).filter(|s| !s.is_empty()) {
        let sess = map.get(requested).cloned().ok_or(BrowserError::NotOpen)?;
        return Ok((requested.to_owned(), sess));
    }
    let (k, v) = map.iter().next().ok_or(BrowserError::NotOpen)?;
    Ok((k.clone(), Arc::clone(v)))
}

pub async fn close_session(id: &str) -> Result<(), BrowserError> {
    let removed = sessions().lock().await.remove(id);
    remove_journal(id);
    if let Some(session) = removed {
        session.shutdown().await;
    }
    Ok(())
}

/// Closes and reaps every open CDP sidecar session. Safe to call from sync
/// shutdown / reload / hibernate hooks.
pub fn close_all_sessions() -> usize {
    let drained: Vec<(String, Arc<CdpSession>)> = {
        let mut map = sessions().blocking_lock();
        map.drain().collect()
    };
    let count = drained.len();
    for (id, session) in drained {
        remove_journal(&id);
        let mut proc = session.process.blocking_lock();
        proc.shutdown();
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn upserts_and_removes_css_declarations() {
        assert_eq!(
            upsert_css_declaration("color: red; padding: 4px;", "color", "blue"),
            "color: blue; padding: 4px;"
        );
        assert_eq!(
            upsert_css_declaration("color: red;", "margin", "8px"),
            "color: red; margin: 8px;"
        );
        assert_eq!(
            upsert_css_declaration("color: red; margin: 8px;", "color", ""),
            "margin: 8px;"
        );
    }

    #[test]
    fn updates_stylesheet_rule_and_returns_previous_value() {
        let css = ".btn { color: red; padding: 4px; }\n.card { display: flex; }";
        let (before, updated) =
            update_stylesheet_rule_text(css, ".btn", "color", "rgb(0, 128, 0)").unwrap();
        assert_eq!(before.as_deref(), Some("red"));
        assert!(updated.contains("color: rgb(0, 128, 0);"), "{updated}");
        assert!(updated.contains(".card { display: flex; }"), "{updated}");
    }

    /// End-to-end integration test against the locally installed Chromium/Chrome
    /// binary (skipped only if no Chromium binary exists on the host):
    /// 1. Launches Chromium sidecar on 127.0.0.1 ephemeral port via `procguard`
    /// 2. Loads a loopback HTML+CSS page and receives a live screencast frame
    /// 3. Blocks a non-loopback navigation and emits `PageEvent::Refused`
    /// 4. Inspects matched CSS rules & mutates DOM text + CSS property + undoes
    /// 5. Shuts down cleanly with zero orphaned processes
    #[tokio::test]
    async fn live_chromium_cdp_sidecar_end_to_end() {
        if super::super::chromium::detect_chromium_binary().is_none() {
            return;
        }

        // Start a minimal loopback HTTP test server.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server_thread = std::thread::spawn(move || {
            for stream in listener.incoming().take(8) {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let (ct, body) = if req.starts_with("GET /app.css") {
                    ("text/css", ".hero { color: rgb(255, 0, 0); font-size: 24px; }\n")
                } else {
                    (
                        "text/html",
                        "<!doctype html><html><head><title>Studio Test</title>\
                         <link rel=\"stylesheet\" href=\"/app.css\"></head>\
                         <body><h1 class=\"hero\" id=\"title\">Hello Studio</h1>\
                         <input id=\"pw\" type=\"password\" value=\"secret\"></body></html>",
                    )
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let events = Arc::new(std::sync::Mutex::new(Vec::<PaneEvent>::new()));
        let frames = Arc::new(std::sync::Mutex::new(Vec::<BrowserFrameEvent>::new()));
        let ev_clone = Arc::clone(&events);
        let fr_clone = Arc::clone(&frames);

        let session = CdpSession::launch(
            "e2e-test".into(),
            format!("http://127.0.0.1:{port}/"),
            Bounds {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
            Some(Arc::new(move |e| ev_clone.lock().unwrap().push(e))),
            Some(Arc::new(move |f| fr_clone.lock().unwrap().push(f))),
        )
        .await
        .expect("Chromium CDP sidecar should launch");

        let pid = session.pid().await;

        // Wait briefly for load + screencast frame.
        for _ in 0..40 {
            if !frames.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(
            !frames.lock().unwrap().is_empty(),
            "expected at least one Page.startScreencast frame"
        );

        // Inspect matched CSS rules and DOM text.
        let inspection = session.inspect_styles("#title", None).await.unwrap();
        assert_eq!(inspection.tag, "h1");
        assert_eq!(inspection.text, "Hello Studio");
        assert!(
            inspection
                .matched_rules
                .iter()
                .any(|r| r.selector_text.contains(".hero")),
            "expected .hero matched rule, got: {:?}",
            inspection.matched_rules
        );

        // Mutate text live and verify undo restores original text.
        let state = session
            .apply_mutation(
                MutationActor::User,
                None,
                DomMutation::SetText {
                    selector: "#title".into(),
                    text: "Edited Live".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(state.active_count, 1);
        assert!(state.can_undo);
        assert_eq!(
            session.inspect_styles("#title", None).await.unwrap().text,
            "Edited Live"
        );

        let undone = session.undo(None).await.unwrap();
        assert_eq!(undone.active_count, 0);
        assert!(undone.can_redo);
        assert_eq!(
            session.inspect_styles("#title", None).await.unwrap().text,
            "Hello Studio"
        );

        // Verify password input mutation is blocked.
        let pw_err = session
            .apply_mutation(
                MutationActor::User,
                None,
                DomMutation::SetAttribute {
                    selector: "#pw".into(),
                    name: "value".into(),
                    value: Some("hacked".into()),
                },
            )
            .await;
        assert!(pw_err.is_err(), "password input mutation must be refused");

        // Trigger a non-loopback iframe navigation and verify Fetch blocks it with Refused.
        let _ = session
            .client
            .send(
                "Runtime.evaluate",
                json!({
                    "expression": "(() => { const f = document.createElement('iframe'); f.src = 'https://example.com/'; document.body.appendChild(f); })()"
                }),
            )
            .await;
        for _ in 0..30 {
            let saw_refused = events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(&e.event, PageEvent::Refused { url } if url.contains("example.com")));
            if saw_refused {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(
            events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(&e.event, PageEvent::Refused { url } if url.contains("example.com"))),
            "expected non-loopback iframe navigation to be refused, got: {:?}",
            events.lock().unwrap()
        );

        // Shut down cleanly and verify Chromium PID is gone.
        session.shutdown().await;
        #[cfg(unix)]
        {
            // SAFETY: kill(pid, 0) checks process existence without sending a signal.
            let alive = unsafe { libc::kill(pid as i32, 0) } == 0;
            assert!(!alive, "Chromium process {pid} should be reaped after shutdown");
        }
        drop(server_thread);
    }
}
