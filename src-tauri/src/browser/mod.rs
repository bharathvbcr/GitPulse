//! Browser sessions: web pages shown inside GitPulse's main window, as a
//! session type of the terminal dock, for a developer and their agents to look
//! at the UI they are building (board tasks `gp-browser-m0-hosting-spike` and
//! `gp-browser-m1-pane-picker`).
//!
//! # Why this is a raw wry webview and not a Tauri one
//!
//! Every webview Tauri manages is given the invoke bridge: the
//! `__TAURI_INTERNALS__` script, the `ipc` script-message handler and the
//! `ipc://` scheme (`framework/tauri/src/manager/webview.rs`). Which commands
//! a page may call is then decided by the capability ACL, which matches the
//! webview label *or the window label* (`framework/tauri/src/ipc/authority.rs`),
//! and GitPulse's capabilities are granted by window. A Tauri child webview of
//! `main` would therefore inherit every `allow-cmd-*` grant. In a dev build the
//! app's own origin (`devUrl`, `http://localhost:5173`) is treated as local
//! (`Webview::is_local_url`), so a page on that port would be admitted too.
//!
//! A webview built directly with wry has none of that: wry installs
//! `window.ipc` only when an IPC handler is given
//! (`framework/wry/src/wkwebview/mod.rs`), and this module never gives one, nor
//! registers a custom scheme or an initialization script. The page has no path
//! to a GitPulse command. `tests/browser_pane_isolation.rs` checks this against
//! a positive control (Tauri's own webview in the same window, which does
//! reach Rust).
//!
//! # Where the view goes
//!
//! wry's main webview replaces the window's content view with its own parent
//! view. A pane is still parented correctly through the Tauri window's handle
//! because tao reads the *current* content view on every call
//! (`framework/tao/src/platform_impl/macos/window.rs`, `ns_view`), not the
//! view it created; the isolation test asserts the pane's superview is that
//! content view. The frontend owns the layout: it sends each pane the bounds of
//! the tab it belongs to and hides it whenever that tab is off screen or
//! something of GitPulse's own is drawn over it (`browserPlacement.ts`).
//!
//! # Policy
//!
//! - Loopback only: `http`/`https` to `localhost`, `127.0.0.0/8` or `::1`, and
//!   `about:blank`. wry asks the navigation handler for every frame's
//!   navigations, so a remote iframe is refused too, and the refusal is
//!   reported to the session. Subresources (`fetch`, `XMLHttpRequest`,
//!   `WebSocket`, scripts, stylesheets, images) are filtered natively by a
//!   compiled `WKContentRuleList` attached to each pane's
//!   `WKUserContentController` before the initial URL loads, blocking all
//!   external hosts and allowing only loopback `http`/`https`/`ws`/`wss`
//!   origins (`policy::content_rule_list_json`). On macOS 14+, every pane also
//!   routes subresources and outbound network requests (including
//!   `sendBeacon`) through an in-process loopback-only egress proxy
//!   (`browser::proxy`) attached via `WKWebsiteDataStore.proxyConfigurations`,
//!   blocking non-loopback hosts and DNS rebinding before any outbound socket
//!   opens (defence in depth over the rule list).
//! - No new windows, no downloads.
//! - A non-persistent data store per pane, so a page on the app's own dev
//!   origin does not share GitPulse's localStorage or cookies.
//! - Everything a page reports (its URL, its title) is capped here before it
//!   is sent on.
//! - At most [`MAX_PANES`] at once, and all of them are closed when the main
//!   page reloads (`desktop::handle_page_load`), since the page that laid them
//!   out is gone.
//!
//! macOS only for now: elsewhere the commands answer [`UNSUPPORTED`] and the
//! session type is not offered.

#[cfg(feature = "gui")]
pub mod commands;
pub mod daemon;
pub mod edits;
pub mod local_servers;
pub mod patch;
pub mod policy;
pub mod proxy;
pub mod redact;

#[cfg(all(target_os = "macos", feature = "gui"))]
mod pane;

#[cfg(all(target_os = "macos", feature = "gui"))]
pub use pane::{
    apply_edit_batch, close, close_all, close_for_repository, close_for_worktree, inspect_point,
    is_open, list_panes_for_repo, open, open_count, open_for_repo,
    open_with_malformed_content_rules, pane_owned_by, pane_scope, read_dom_revision, reset_edits,
    set_bounds, set_visible, snapshot_png, update_url, with_scoped_webview, with_webview,
};

pub use edits::{
    apply_edit_batch_script, is_allowed_edit_attribute, is_allowed_style_property,
    parse_edit_batch_eval_result, reset_edits_script, validate_edit_batch,
    write_browser_snapshot_png, write_worktree_edit_manifest, BrowserDomEdit, BrowserDomEditKind,
    BrowserEditBatchResult, BrowserEditManifest, BrowserEditManifestTarget, BrowserEditRejection,
    ALLOWED_EDIT_ATTRIBUTES, ALLOWED_STYLE_PROPERTIES, MAX_EDIT_BATCH,
};

/// Where a pane reports what its page did.
pub type EventSink = std::sync::Arc<dyn Fn(PaneEvent) + Send + Sync>;

/// Stops all active per-pane loopback egress proxy listeners cleanly.
pub fn shutdown_proxies() {
    proxy::shutdown_all();
}

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// Whether browser sessions are built for this target; reported to the
/// frontend as `HostPlatform::browser_sessions`.
pub const SUPPORTED: bool = cfg!(target_os = "macos");

/// The most panes open at once, across every repository's dock.
pub const MAX_PANES: usize = 8;

/// The most panes open at once within a single worktree.
pub const MAX_PANES_PER_WORKTREE: usize = 4;

/// Verified worktree identity bound to a live browser pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneScope {
    pub worktree_root: PathBuf,
    pub git_dir: PathBuf,
    pub(crate) worktree_key: crate::repository_trust::DirectoryKey,
    pub(crate) common_dir_key: crate::repository_trust::DirectoryKey,
}

impl From<&crate::repository_trust::AuthorizedWorktree> for PaneScope {
    fn from(auth: &crate::repository_trust::AuthorizedWorktree) -> Self {
        Self {
            worktree_root: auth.worktree_root.clone(),
            git_dir: auth.git_dir.clone(),
            worktree_key: auth.worktree_key.clone(),
            common_dir_key: auth.common_dir_key.clone(),
        }
    }
}

/// Validates `repo_path` via `repository_trust::authorize_registered_worktree`
/// and returns its [`PaneScope`].
pub fn resolve_pane_scope(repo_path: &str) -> Result<PaneScope, String> {
    let auth = crate::repository_trust::authorize_registered_worktree(repo_path)
        .map_err(|e| e.into_message())?;
    Ok(PaneScope::from(&auth))
}

/// A registered browser pane entry pairing a native view handle with its
/// verified worktree scope.
#[derive(Debug)]
pub struct PaneEntry<T> {
    pub handle: T,
    pub scope: PaneScope,
}

/// Worktree-scoped registry of open browser panes enforcing unique IDs,
/// per-worktree [`MAX_PANES_PER_WORKTREE`], and global [`MAX_PANES`] limits.
#[derive(Debug)]
pub struct PaneRegistry<T> {
    panes: HashMap<String, PaneEntry<T>>,
}

impl<T> Default for PaneRegistry<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl<T> PaneRegistry<T> {
    pub fn new() -> Self {
        Self {
            panes: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.panes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.panes.is_empty()
    }

    pub fn contains_key(&self, id: &str) -> bool {
        self.panes.contains_key(id)
    }

    pub(crate) fn count_for_worktree(
        &self,
        worktree_key: &crate::repository_trust::DirectoryKey,
    ) -> usize {
        self.panes
            .values()
            .filter(|entry| entry.scope.worktree_key == *worktree_key)
            .count()
    }

    pub fn can_open(&self, id: &str, scope: &PaneScope) -> Result<(), BrowserError> {
        if self.panes.contains_key(id) {
            return Err(BrowserError::AlreadyOpen);
        }
        if self.panes.len() >= MAX_PANES {
            return Err(BrowserError::TooMany);
        }
        if self.count_for_worktree(&scope.worktree_key) >= MAX_PANES_PER_WORKTREE {
            return Err(BrowserError::TooManyForWorktree);
        }
        Ok(())
    }

    pub fn insert(&mut self, id: String, handle: T, scope: PaneScope) {
        self.panes.insert(id, PaneEntry { handle, scope });
    }

    pub fn get(&self, id: &str) -> Option<&PaneEntry<T>> {
        self.panes.get(id)
    }

    /// Every registered pane with its id, in no particular order.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &PaneEntry<T>)> {
        self.panes.iter()
    }

    pub(crate) fn get_scoped(
        &self,
        id: &str,
        worktree_key: &crate::repository_trust::DirectoryKey,
    ) -> Result<&PaneEntry<T>, BrowserError> {
        let entry = self.panes.get(id).ok_or(BrowserError::NotOpen)?;
        if entry.scope.worktree_key != *worktree_key {
            return Err(BrowserError::ScopeMismatch);
        }
        Ok(entry)
    }

    pub fn remove(&mut self, id: &str) -> Option<PaneEntry<T>> {
        self.panes.remove(id)
    }

    pub fn remove_all(&mut self) -> Vec<PaneEntry<T>> {
        self.panes.drain().map(|(_, entry)| entry).collect()
    }

    pub(crate) fn remove_for_repository(
        &mut self,
        common_dir_key: &crate::repository_trust::DirectoryKey,
    ) -> Vec<(String, PaneEntry<T>)> {
        let ids: Vec<String> = self
            .panes
            .iter()
            .filter(|(_, entry)| entry.scope.common_dir_key == *common_dir_key)
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter()
            .filter_map(|id| self.panes.remove(&id).map(|entry| (id, entry)))
            .collect()
    }

    pub(crate) fn remove_for_worktree(
        &mut self,
        worktree_key: &crate::repository_trust::DirectoryKey,
    ) -> Vec<(String, PaneEntry<T>)> {
        let ids: Vec<String> = self
            .panes
            .iter()
            .filter(|(_, entry)| entry.scope.worktree_key == *worktree_key)
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter()
            .filter_map(|id| self.panes.remove(&id).map(|entry| (id, entry)))
            .collect()
    }
}

#[cfg(feature = "gui")]
static APP_HANDLE: std::sync::OnceLock<tauri::AppHandle> = std::sync::OnceLock::new();

/// Registers the Tauri `AppHandle` so trust revocation from background threads
/// can dispatch native browser-pane teardown to the AppKit main thread.
#[cfg(feature = "gui")]
pub fn set_app_handle(handle: tauri::AppHandle) {
    let _ = APP_HANDLE.set(handle);
}

/// Closes every open browser pane bound to the repository identified by
/// `common_dir_key`. On macOS GUI builds this runs immediately if already on
/// the main thread, or dispatches to the AppKit main thread via `APP_HANDLE`.
pub(crate) fn close_for_repository_async(common_dir_key: crate::repository_trust::DirectoryKey) {
    #[cfg(all(target_os = "macos", feature = "gui"))]
    {
        if let Ok(closed) = close_for_repository(&common_dir_key) {
            if !closed.is_empty() {
                log::info!(
                    target: "browser",
                    "closed {} browser pane(s) after repository trust revocation",
                    closed.len()
                );
            }
            return;
        }
        if let Some(app) = APP_HANDLE.get() {
            let key = common_dir_key.clone();
            if let Err(err) = app.run_on_main_thread(move || {
                if let Ok(closed) = close_for_repository(&key) {
                    if !closed.is_empty() {
                        log::info!(
                            target: "browser",
                            "closed {} browser pane(s) after repository trust revocation",
                            closed.len()
                        );
                    }
                }
            }) {
                log::warn!(
                    target: "browser",
                    "could not schedule browser pane teardown on main thread: {err}"
                );
            }
        }
    }
    #[cfg(not(all(target_os = "macos", feature = "gui")))]
    {
        let _ = common_dir_key;
    }
}

/// The event every pane's page activity is emitted as.
pub const EVENT: &str = "browser-pane";

/// The event an agent's request for a browser session reaches the window as
/// (`gitpulse_browser_open` → `desktop::instance::Request::Browse`).
pub const BROWSE_EVENT: &str = "gitpulse-browse";

/// A browser session an agent asked for: repository `repo`'s dock, on `url`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BrowseRequest {
    pub repo: String,
    pub url: String,
}

/// Summary of an open browser pane belonging to a repository worktree, returned
/// by `waylode_browser_list`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct BrowserPaneInfo {
    pub pane_id: String,
    pub url: String,
    pub title: String,
    pub repo_path: String,
}

/// Optional parameters for `waylode_browser_inspect` forwarded over
/// `Request::BrowserRead`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BrowserInspectParams {
    pub selector: Option<String>,
    pub query: Option<String>,
    pub x: Option<u32>,
    pub y: Option<u32>,
    pub viewport_width: Option<u32>,
    pub viewport_height: Option<u32>,
    pub stack_index: Option<u32>,
    pub ancestor_depth: Option<u32>,
    pub frame_url: Option<String>,
    pub shadow_host: Option<String>,
}

/// Resolves the canonical git worktree root for `path` so pane ownership checks
/// match identically across symlink aliases (e.g. `/var` vs `/private/var`).
pub fn canonical_repo_root(path: &std::path::Path) -> Option<String> {
    let root = crate::engine::git_cli::find_git_root(path)?;
    let canonical = std::fs::canonicalize(&root).unwrap_or(root);
    Some(canonical.to_string_lossy().into_owned())
}

#[cfg(test)]
thread_local! {
    /// A test's own profile to ask instead of the hermetic HOME's, whose
    /// mailbox path is too long for a unix socket.
    pub(crate) static TEST_PROFILE: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// The profile directory whose running GitPulse `gitpulse_browser_open` asks.
pub(crate) fn profile_dir() -> Option<std::path::PathBuf> {
    #[cfg(test)]
    if let Some(dir) = TEST_PROFILE.with(|slot| slot.borrow().clone()) {
        return Some(dir);
    }
    crate::tool_config::default_config_dir()
}

/// How long `ask_app_to_browse` waits for the running app's greeting.
#[cfg(target_os = "macos")]
const BROWSE_HELLO: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(target_os = "macos")]
const BROWSER_LIST_DEADLINE: std::time::Duration = std::time::Duration::from_secs(4);
#[cfg(target_os = "macos")]
const BROWSER_INSPECT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(8);
#[cfg(target_os = "macos")]
const BROWSER_SNAPSHOT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(12);

#[cfg(target_os = "macos")]
fn next_browser_read_id(action: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("br-{action}-{}-{n}", std::process::id())
}

/// Asks the GitPulse that owns profile directory `dir` to open a browser
/// session on `url` in repository `repo`'s dock, through its single-instance
/// mailbox (`desktop::instance`, this user only). `Ok` means the app took the
/// request; the window then opens the repository and the tab. The URL is
/// checked here and again by the app.
pub fn ask_app_to_browse(dir: &std::path::Path, repo: &str, url: &str) -> Result<(), String> {
    policy::check_loopback(url)?;
    #[cfg(target_os = "macos")]
    {
        use crate::desktop::instance::{reach_owner, Request};
        let owner = reach_owner(dir, BROWSE_HELLO)
            .ok_or("Waylode is not running, so there is no window to open a browser session in")?;
        owner
            .forward(&Request::Browse {
                repo: repo.to_owned(),
                url: url.to_owned(),
            })
            .map_err(|why| {
                format!(
                    "Waylode did not take the request ({why}). A Waylode built before browser \
                     sessions refuses it: rebuild and reinstall the app."
                )
            })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (dir, repo);
        Err(UNSUPPORTED.to_owned())
    }
}

/// Asks the running desktop owner for all open browser panes owned by canonical
/// worktree `repo`.
pub fn ask_app_to_browser_list(
    dir: &std::path::Path,
    repo: &str,
) -> Result<Vec<BrowserPaneInfo>, String> {
    #[cfg(target_os = "macos")]
    {
        use crate::desktop::instance::{reach_owner, Request};
        let owner = reach_owner(dir, BROWSE_HELLO)
            .ok_or("Waylode is not running, so there are no open browser sessions to list")?;
        let request = Request::BrowserRead {
            id: next_browser_read_id("list"),
            repo: repo.to_owned(),
            action: "list".to_owned(),
            pane_id: None,
            selector: None,
            query: None,
            x: None,
            y: None,
            viewport_width: None,
            viewport_height: None,
            stack_index: None,
            ancestor_depth: None,
            frame_url: None,
            shadow_host: None,
        };
        let value = owner.browser_read(&request, BROWSER_LIST_DEADLINE)?;
        serde_json::from_value(value).map_err(|error| {
            format!("Waylode returned an unexpected browser list payload: {error}")
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (dir, repo);
        Err(UNSUPPORTED.to_owned())
    }
}

/// Asks the running desktop owner to inspect a DOM element in `pane_id` owned
/// by canonical worktree `repo`.
pub fn ask_app_to_browser_inspect(
    dir: &std::path::Path,
    repo: &str,
    pane_id: &str,
    params: &BrowserInspectParams,
) -> Result<BrowserElementPick, String> {
    validate_id(pane_id)?;
    #[cfg(target_os = "macos")]
    {
        use crate::desktop::instance::{reach_owner, Request};
        let owner = reach_owner(dir, BROWSE_HELLO)
            .ok_or("Waylode is not running, so there is no open browser session to inspect")?;
        let request = Request::BrowserRead {
            id: next_browser_read_id("inspect"),
            repo: repo.to_owned(),
            action: "inspect".to_owned(),
            pane_id: Some(pane_id.to_owned()),
            selector: params.selector.clone(),
            query: params.query.clone(),
            x: params.x,
            y: params.y,
            viewport_width: params.viewport_width,
            viewport_height: params.viewport_height,
            stack_index: params.stack_index,
            ancestor_depth: params.ancestor_depth,
            frame_url: params.frame_url.clone(),
            shadow_host: params.shadow_host.clone(),
        };
        let value = owner.browser_read(&request, BROWSER_INSPECT_DEADLINE)?;
        serde_json::from_value(value).map_err(|error| {
            format!("Waylode returned an unexpected browser inspect payload: {error}")
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (dir, repo, params);
        Err(UNSUPPORTED.to_owned())
    }
}

/// Asks the running desktop owner to capture a viewport PNG snapshot of
/// `pane_id` owned by canonical worktree `repo`, returning the `0600` scratch
/// file path.
pub fn ask_app_to_browser_snapshot(
    dir: &std::path::Path,
    repo: &str,
    pane_id: &str,
) -> Result<String, String> {
    validate_id(pane_id)?;
    #[cfg(target_os = "macos")]
    {
        use crate::desktop::instance::{reach_owner, Request};
        let owner = reach_owner(dir, BROWSE_HELLO)
            .ok_or("Waylode is not running, so there is no open browser session to snapshot")?;
        let request = Request::BrowserRead {
            id: next_browser_read_id("snapshot"),
            repo: repo.to_owned(),
            action: "snapshot".to_owned(),
            pane_id: Some(pane_id.to_owned()),
            selector: None,
            query: None,
            x: None,
            y: None,
            viewport_width: None,
            viewport_height: None,
            stack_index: None,
            ancestor_depth: None,
            frame_url: None,
            shadow_host: None,
        };
        let value = owner.browser_read(&request, BROWSER_SNAPSHOT_DEADLINE)?;
        value
            .get("path")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| "Waylode returned an unexpected browser snapshot payload".to_owned())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (dir, repo);
        Err(UNSUPPORTED.to_owned())
    }
}

/// What the commands answer where browser sessions are not built.
pub const UNSUPPORTED: &str = "Browser sessions are available on macOS only for now";

/// The longest URL and title passed on from a page, in characters.
pub const MAX_URL_CHARS: usize = 2048;
pub const MAX_TITLE_CHARS: usize = 256;

/// Where a pane sits, in logical points from the top-left of the window's
/// content area.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// No real window is this large; anything past it is a bad measurement.
const MAX_EXTENT: f64 = 100_000.0;

impl Bounds {
    /// Finite, inside a plausible window, and not negative in size.
    pub fn validate(&self) -> Result<(), String> {
        let finite = [self.x, self.y, self.width, self.height]
            .iter()
            .all(|v| v.is_finite());
        if !finite {
            return Err("browser bounds must be finite numbers".into());
        }
        if self.x.abs() > MAX_EXTENT || self.y.abs() > MAX_EXTENT {
            return Err("browser bounds are outside any window".into());
        }
        if !(0.0..=MAX_EXTENT).contains(&self.width) || !(0.0..=MAX_EXTENT).contains(&self.height) {
            return Err("browser bounds have a negative or impossible size".into());
        }
        Ok(())
    }
}

/// A pane's id: the frontend's tab id, 1 to 64 of `[A-Za-z0-9_-]`.
pub fn validate_id(id: &str) -> Result<(), String> {
    let ok = (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if ok {
        Ok(())
    } else {
        Err("a browser session id is 1 to 64 letters, digits, '-' or '_'".into())
    }
}

/// `text` cut to at most `max` characters, on a character boundary.
pub fn cap(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => text[..end].to_owned(),
        None => text.to_owned(),
    }
}

/// A viewport screenshot saved to scratch disk together with a `data:image/png;base64,...`
/// preview URL so the frontend can display an interactive inspection overlay while hiding
/// the native `WKWebView`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BrowserSnapshotPreview {
    pub path: String,
    pub data_url: String,
    pub dom_revision: u64,
}

/// Bounding box of an inspected DOM element in the child webview's CSS viewport coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct BrowserElementRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Top, right, bottom, and left box-model distances in CSS pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct BrowserBoxSides {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

/// Computed CSS box model (`margin`, `border`, `padding`) for an inspected element.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct BrowserBoxModel {
    pub margin: BrowserBoxSides,
    pub border: BrowserBoxSides,
    pub padding: BrowserBoxSides,
}

/// Sanitized allowlisted HTML attribute on an inspected element.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct BrowserElementAttr {
    pub name: String,
    pub value: String,
}

/// Curated computed CSS properties for an inspected DOM element.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct BrowserComputedStyles {
    pub display: String,
    pub position: String,
    pub color: String,
    pub background_color: String,
    pub font_family: String,
    pub font_size: String,
    pub font_weight: String,
    pub line_height: String,
    pub border_radius: String,
    pub border: String,
    pub gap: String,
    pub flex_direction: String,
    pub justify_content: String,
    pub align_items: String,
    pub grid_template_columns: String,
    pub overflow: String,
    pub z_index: String,
    pub opacity: String,
}

/// A bounded CSS property/value pair (used for CSS custom properties and matched rule declarations).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct BrowserCssProperty {
    pub name: String,
    pub value: String,
}

/// A bounded CSS style rule matched against an inspected DOM element.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct BrowserMatchedCssRule {
    pub selector: String,
    pub source: String,
    pub declarations: Vec<BrowserCssProperty>,
}

/// Summary node used for ancestor breadcrumbs, overlapping hit-test layers,
/// children, siblings, interactive ancestor, and query search matches.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct BrowserElementNode {
    pub selector: String,
    pub short_selector: String,
    pub tag: String,
    pub id: String,
    pub classes: Vec<String>,
    pub test_id: String,
    pub role: String,
    pub text: String,
    pub rect: BrowserElementRect,
    pub in_shadow_dom: bool,
    pub shadow_host: String,
    pub in_iframe: bool,
    pub frame_url: String,
    pub pointer_events_none: bool,
}

/// Metadata for a DOM element picked at `(x, y)` or queried inside a browser session.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct BrowserElementPick {
    pub selector: String,
    pub short_selector: String,
    pub tag: String,
    pub id: String,
    pub classes: Vec<String>,
    pub test_id: String,
    pub role: String,
    pub accessible_name: String,
    pub text: String,
    pub url: String,
    pub rect: BrowserElementRect,
    pub viewport_width: f64,
    pub viewport_height: f64,
    pub attributes: Vec<BrowserElementAttr>,
    pub box_model: BrowserBoxModel,
    pub styles: BrowserComputedStyles,
    pub html_snippet: String,
    pub ancestors: Vec<BrowserElementNode>,
    pub stack: Vec<BrowserElementNode>,
    pub stack_index: u32,
    pub ancestor_depth: u32,
    pub in_shadow_dom: bool,
    pub shadow_host: String,
    pub in_iframe: bool,
    pub frame_url: String,
    pub scroll_x: f64,
    pub scroll_y: f64,
    pub device_pixel_ratio: f64,
    pub pointer_events_none: bool,
    pub children: Vec<BrowserElementNode>,
    pub prev_sibling: Option<BrowserElementNode>,
    pub next_sibling: Option<BrowserElementNode>,
    pub interactive_ancestor: Option<BrowserElementNode>,
    pub matches: Vec<BrowserElementNode>,
    pub dom_revision: u64,
    pub inline_style: String,
    pub custom_properties: Vec<BrowserCssProperty>,
    pub matched_rules: Vec<BrowserMatchedCssRule>,
}

/// Bounded options passed to [`inspect_point`] and [`inspect_point_script`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InspectPointOptions {
    pub stack_index: u32,
    pub ancestor_depth: u32,
    pub selector: Option<String>,
    pub query: Option<String>,
    pub frame_url: Option<String>,
    pub shadow_host: Option<String>,
}

/// Trims an optional inspection string parameter and caps it to `max_chars`,
/// returning `None` if empty.
pub fn sanitize_inspect_option(raw: Option<String>, max_chars: usize) -> Option<String> {
    let trimmed = raw?.trim().to_owned();
    if trimmed.is_empty() {
        None
    } else {
        Some(cap(&trimmed, max_chars))
    }
}

/// Validates click coordinates `(x, y)` inside `viewport_width` x `viewport_height` and
/// returns normalized `(norm_x, norm_y)` ratios in `[0.0, 1.0]`.
pub fn validate_inspect_point(
    x: f64,
    y: f64,
    viewport_width: f64,
    viewport_height: f64,
) -> Result<(f64, f64), String> {
    if ![x, y, viewport_width, viewport_height]
        .iter()
        .all(|v| v.is_finite())
    {
        return Err("inspect coordinates must be finite numbers".into());
    }
    if !(1.0..=MAX_EXTENT).contains(&viewport_width)
        || !(1.0..=MAX_EXTENT).contains(&viewport_height)
    {
        return Err("inspect viewport dimensions are out of range".into());
    }
    if x < 0.0 || y < 0.0 || x > viewport_width || y > viewport_height {
        return Err("inspect coordinates fall outside the browser viewport".into());
    }
    Ok((x / viewport_width, y / viewport_height))
}

/// Idempotent JS snippet that installs a lightweight DOM revision counter on `window`
/// (inside `WKContentWorld.defaultClientWorld`) incremented on DOM mutations, scroll,
/// and resize events.
const DOM_REVISION_TRACKER_JS: &str = r##"(() => {
  try {
    if (!window.__gpDomRevInstalled) {
      window.__gpDomRevInstalled = true;
      window.__gpDomRev = Number(window.__gpDomRev) || 1;
      const bump = () => {
        window.__gpDomRev = (Number(window.__gpDomRev) || 1) + 1;
      };
      if (typeof MutationObserver === "function") {
        const target = document.documentElement || document;
        if (target) {
          const obs = new MutationObserver(bump);
          obs.observe(target, { subtree: true, childList: true, attributes: true, characterData: true });
          window.__gpDomRevObserver = obs;
        }
      }
      window.addEventListener("scroll", bump, { passive: true, capture: true });
      window.addEventListener("resize", bump, { passive: true });
    }
    return Number(window.__gpDomRev) || 1;
  } catch (_) {
    return 0;
  }
})()"##;

/// Builds a lightweight one-shot script that ensures the DOM revision tracker is installed
/// and returns the current revision as a string.
pub fn dom_revision_script() -> String {
    format!("(() => String({DOM_REVISION_TRACKER_JS}))()")
}

/// Parses the revision returned by [`dom_revision_script`], accepting either a plain
/// integer string (`WKContentWorld`) or a JSON-quoted string (`wry`), defaulting to `0`.
pub fn parse_dom_revision(raw: &str) -> u64 {
    let trimmed = raw.trim();
    if let Ok(n) = trimmed.parse::<u64>() {
        return n;
    }
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Some(n) = val.as_u64() {
            return n;
        }
        if let Some(s) = val.as_str() {
            if let Ok(n) = s.trim().parse::<u64>() {
                return n;
            }
        }
    }
    0
}

/// Builds a self-contained one-shot JavaScript IIFE that inspects the element at
/// `(norm_x * innerWidth, norm_y * innerHeight)` (or resolves `options.query` /
/// `options.selector`) and tracks DOM revision changes in the isolated client world.
pub fn inspect_point_script(norm_x: f64, norm_y: f64, options: &InspectPointOptions) -> String {
    let nx = if norm_x.is_finite() {
        norm_x.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let ny = if norm_y.is_finite() {
        norm_y.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let s_idx = options.stack_index.min(32);
    let a_depth = options.ancestor_depth.min(32);
    let sel_opt = sanitize_inspect_option(options.selector.clone(), 512);
    let query_opt = sanitize_inspect_option(options.query.clone(), 256);
    let frame_url_opt = sanitize_inspect_option(options.frame_url.clone(), MAX_URL_CHARS);
    let shadow_host_opt = sanitize_inspect_option(options.shadow_host.clone(), 256);
    let sel_json = serde_json::to_string(&sel_opt).unwrap_or_else(|_| "null".into());
    let query_json = serde_json::to_string(&query_opt).unwrap_or_else(|_| "null".into());
    let frame_url_json = serde_json::to_string(&frame_url_opt).unwrap_or_else(|_| "null".into());
    let shadow_host_json =
        serde_json::to_string(&shadow_host_opt).unwrap_or_else(|_| "null".into());
    let dom_rev_js = DOM_REVISION_TRACKER_JS;
    format!(
        r##"(() => {{
  const domRev = {dom_rev_js};
  const vw = Math.max(1, Number(window.innerWidth || document.documentElement?.clientWidth || 1));
  const vh = Math.max(1, Number(window.innerHeight || document.documentElement?.clientHeight || 1));
  const px = Math.min(vw - 0.5, Math.max(0, {nx:.6} * vw));
  const py = Math.min(vh - 0.5, Math.max(0, {ny:.6} * vh));
  const reqStackIdx = {s_idx};
  const reqAncestorDepth = {a_depth};
  const reqSelector = {sel_json};
  const reqQuery = {query_json};
  const reqFrameUrl = {frame_url_json};
  const reqShadowHost = {shadow_host_json};
  const topUrl = String(location.href || "").slice(0, 2048);
  const scrollX = Number(window.scrollX ?? window.pageXOffset ?? 0) || 0;
  const scrollY = Number(window.scrollY ?? window.pageYOffset ?? 0) || 0;
  const dpr = Number(window.devicePixelRatio || 1) || 1;

  const cleanStr = (s, max) => String(s || "").replace(/\s+/g, " ").trim().slice(0, max);
  const safeTag = (node) => cleanStr(node && node.tagName ? String(node.tagName).toLowerCase() : "element", 48) || "element";
  const safeAttr = (node, name) => (node && typeof node.getAttribute === "function") ? (node.getAttribute(name) ?? "") : "";
  const cssEsc = (s) => {{
    const v = String(s || "");
    if (typeof CSS !== "undefined" && typeof CSS.escape === "function") {{
      try {{ return CSS.escape(v); }} catch (_) {{}}
    }}
    return v.replace(/[^A-Za-z0-9_-]/g, "\\$&");
  }};
  const attrEsc = (s) => String(s || "").replace(/\\/g, "\\\\").replace(/"/g, '\\"');
  const sanitizeUrl = (raw) => {{
    const val = cleanStr(raw, 2048);
    if (!val) return "";
    if (/^(data|blob):/i.test(val)) return "[redacted]";
    if (/^eyJ[A-Za-z0-9_-]{{10,}}\.[A-Za-z0-9_-]{{10,}}/.test(val)) return "[redacted]";
    if (/[?&](?:token|secret|key|auth|password|sig|signature|access_token|api_key)=/i.test(val)) {{
      return val.replace(/([?&](?:token|secret|key|auth|password|sig|signature|access_token|api_key)=)[^&#]*/gi, "$1[redacted]").slice(0, 2048);
    }}
    return val;
  }};
  const sanitizeFreeText = (val) => {{
    if (!val) return "";
    if (/^(data|blob):/i.test(val)) return "[redacted]";
    if (/^eyJ[A-Za-z0-9_-]{{10,}}\.[A-Za-z0-9_-]{{10,}}/.test(val)) return "[redacted]";
    return val;
  }};
  const isSensitiveInput = (node) => {{
    if (!node || node.nodeType !== 1) return false;
    const t = safeTag(node);
    if (t !== "input" && t !== "textarea") return false;
    const itype = cleanStr(safeAttr(node, "type"), 24).toLowerCase();
    if (itype === "password") return true;
    const nm = cleanStr(safeAttr(node, "name"), 64);
    const ac = cleanStr(safeAttr(node, "autocomplete"), 64);
    return /password|secret|token|cc-/i.test(nm) || /password|secret|token|cc-/i.test(ac);
  }};
  const isAutoId = (id) => {{
    if (!id) return false;
    return /^:r[0-9a-z]+:?$/i.test(id)
      || /^r[0-9a-z]*\d[0-9a-z]*$/i.test(id)
      || /^radix-/i.test(id)
      || /^headlessui-/i.test(id)
      || /^[0-9a-f]{{8}}-[0-9a-f]{{4}}-[0-9a-f]{{4}}-[0-9a-f]{{4}}-[0-9a-f]{{12}}$/i.test(id)
      || /^\d+$/.test(id);
  }};
  const isSemanticClass = (c) => {{
    if (!c) return false;
    if (c.includes(":") || c.includes("[") || c.includes("]")) return false;
    if (/^(?:css|sc|emotion|svelte|astro|jsx|tw)-[A-Za-z0-9_-]{{4,}}$/.test(c)) return false;
    if (/^_[a-z0-9]{{5,}}$/i.test(c) || /--[a-z0-9]{{5,}}$/.test(c)) return false;
    return true;
  }};
  const getClasses = (node) => {{
    const out = [];
    const list = node && node.classList;
    if (!list) return out;
    for (let i = 0; i < list.length && out.length < 8; i++) {{
      const c = cleanStr(list[i], 64);
      if (c) out.push(c);
    }}
    return out;
  }};
  const orderedClasses = (node) => {{
    const all = getClasses(node);
    const sem = all.filter(isSemanticClass);
    const nonSem = all.filter((c) => !isSemanticClass(c));
    return sem.concat(nonSem);
  }};
  const getTestId = (node) => {{
    for (const k of ["data-testid", "data-test-id", "data-cy", "data-test"]) {{
      const v = cleanStr(safeAttr(node, k), 128);
      if (v) return v;
    }}
    return "";
  }};
  const getTestIdPair = (node) => {{
    for (const k of ["data-testid", "data-test-id", "data-cy", "data-test"]) {{
      const v = cleanStr(safeAttr(node, k), 128);
      if (v) return [k, v];
    }}
    return null;
  }};
  const shortSel = (node) => {{
    const tag = safeTag(node);
    const id = cleanStr(safeAttr(node, "id"), 64);
    const classes = orderedClasses(node);
    let s = tag;
    if (id && !isAutoId(id)) s += "#" + id.replace(/\s+/g, "");
    for (const c of classes.slice(0, 2)) {{
      const tok = c.replace(/\s+/g, "");
      if (tok) s += "." + tok;
    }}
    if (s === tag && id) s += "#" + id.replace(/\s+/g, "");
    return s.slice(0, 128);
  }};
  const isUnique = (sel, scope) => {{
    try {{
      return !!scope && typeof scope.querySelectorAll === "function" && scope.querySelectorAll(sel).length === 1;
    }} catch (_) {{
      return false;
    }}
  }};
  const uniqueSel = (node, fallbackDoc) => {{
    if (!node || node.nodeType !== 1) return "element";
    const scope = (node.getRootNode && node.getRootNode()) || fallbackDoc;
    const tag = safeTag(node);
    const escTag = cssEsc(tag);

    // 1. Prefer explicit test IDs BEFORE IDs (especially auto-generated IDs).
    const tidPair = getTestIdPair(node);
    if (tidPair) {{
      const tidSel = "[" + tidPair[0] + '="' + attrEsc(tidPair[1]) + '"]';
      if (isUnique(tidSel, scope)) return tidSel.slice(0, 512);
    }}

    // 2. Non-auto ID.
    const id = cleanStr(safeAttr(node, "id"), 64);
    if (id && !isAutoId(id)) {{
      const idSel = "#" + cssEsc(id);
      if (isUnique(idSel, scope)) return idSel.slice(0, 512);
    }}

    // 3. Unique tag[aria-label="..."].
    const ariaLabel = cleanStr(safeAttr(node, "aria-label"), 80);
    if (ariaLabel) {{
      const alSel = escTag + '[aria-label="' + attrEsc(ariaLabel) + '"]';
      if (isUnique(alSel, scope)) return alSel.slice(0, 512);
    }}

    // 4. Short safe a[href="..."].
    if (tag === "a") {{
      const rawHref = cleanStr(safeAttr(node, "href"), 128);
      if (
        rawHref && rawHref.length <= 120
        && !/^(data|blob|javascript):/i.test(rawHref)
        && !/[?&](?:token|secret|key|auth|password|sig|signature|access_token|api_key)=/i.test(rawHref)
      ) {{
        const hrefSel = 'a[href="' + attrEsc(rawHref) + '"]';
        if (isUnique(hrefSel, scope)) return hrefSel.slice(0, 512);
      }}
    }}

    // 5. Semantic classes first, falling back to remaining classes.
    const allCls = getClasses(node);
    const semCls = allCls.filter(isSemanticClass);
    const clsPool = semCls.length > 0 ? semCls : allCls;
    if (clsPool.length > 0) {{
      const clsSel = escTag + clsPool.slice(0, 3).map((c) => "." + cssEsc(c)).join("");
      if (isUnique(clsSel, scope)) return clsSel.slice(0, 512);
    }}

    // 6. tag[name="..."].
    const attrName = cleanStr(safeAttr(node, "name"), 64);
    if (attrName) {{
      const nameSel = escTag + '[name="' + attrEsc(attrName) + '"]';
      if (isUnique(nameSel, scope)) return nameSel.slice(0, 512);
    }}

    // 7. Auto ID if it happens to be unique and nothing better matched.
    if (id) {{
      const autoIdSel = "#" + cssEsc(id);
      if (isUnique(autoIdSel, scope)) return autoIdSel.slice(0, 512);
    }}

    // 8. Path walk up to depth 16 with :nth-of-type and :nth-child fallback.
    const parts = [];
    const nthChildParts = [];
    let cur = node;
    for (let depth = 0; cur && cur.nodeType === 1 && depth < 16; depth++) {{
      if (cur !== node) {{
        const cTid = getTestIdPair(cur);
        if (cTid) {{
          const cTidSel = "[" + cTid[0] + '="' + attrEsc(cTid[1]) + '"]';
          if (isUnique(cTidSel, scope)) {{
            const joined = [cTidSel].concat(parts).join(" > ");
            if (isUnique(joined, scope)) return joined.slice(0, 512);
          }}
        }}
        const cid = cleanStr(safeAttr(cur, "id"), 64);
        if (cid && !isAutoId(cid)) {{
          const cIdSel = "#" + cssEsc(cid);
          if (isUnique(cIdSel, scope)) {{
            const joined = [cIdSel].concat(parts).join(" > ");
            if (isUnique(joined, scope)) return joined.slice(0, 512);
          }}
        }}
      }}
      const cTag = cssEsc(safeTag(cur));
      let seg = cTag;
      const curTid = getTestIdPair(cur);
      const curId = cleanStr(safeAttr(cur, "id"), 64);
      const curClasses = orderedClasses(cur);
      if (curTid) seg += "[" + curTid[0] + '="' + attrEsc(curTid[1]) + '"]';
      else if (curId && !isAutoId(curId)) seg += "#" + cssEsc(curId);
      else if (curClasses.length > 0) seg += curClasses.slice(0, 2).map((c) => "." + cssEsc(c)).join("");

      const parent = cur.parentElement;
      const sibContainer = parent || (cur.parentNode && cur.parentNode.nodeType === 11 ? cur.parentNode : null);
      let childSeg = cTag;
      if (sibContainer && sibContainer.children) {{
        let sameTag = 0;
        let typeIdx = 0;
        let childIdx = 0;
        for (let i = 0; i < sibContainer.children.length; i++) {{
          const sib = sibContainer.children[i];
          if (sib === cur) childIdx = i + 1;
          if (sib.tagName === cur.tagName) {{
            sameTag++;
            if (sib === cur) typeIdx = sameTag;
          }}
        }}
        if (sameTag > 1 && typeIdx > 0) seg += ":nth-of-type(" + typeIdx + ")";
        if (sibContainer.children.length > 1 && childIdx > 0) childSeg += ":nth-child(" + childIdx + ")";
      }}
      parts.unshift(seg);
      nthChildParts.unshift(childSeg);
      const candidate = parts.join(" > ");
      if (isUnique(candidate, scope)) return candidate.slice(0, 512);
      const childCandidate = nthChildParts.join(" > ");
      if (isUnique(childCandidate, scope)) return childCandidate.slice(0, 512);
      if (!parent || cur.parentNode === scope) break;
      cur = parent;
    }}
    const finalCand = parts.join(" > ");
    if (isUnique(finalCand, scope)) return finalCand.slice(0, 512);
    const finalChildCand = nthChildParts.join(" > ");
    if (isUnique(finalChildCand, scope)) return finalChildCand.slice(0, 512);
    return (finalCand || shortSel(node)).slice(0, 512);
  }};

  const getRole = (node) => {{
    const explicit = cleanStr(safeAttr(node, "role"), 48).toLowerCase();
    if (explicit) return explicit;
    const tag = safeTag(node);
    if (tag === "a" && node.hasAttribute && node.hasAttribute("href")) return "link";
    if (tag === "button") return "button";
    if (tag === "textarea") return "textbox";
    if (tag === "select") return (node.hasAttribute("multiple") || Number(safeAttr(node, "size")) > 1) ? "listbox" : "combobox";
    if (tag === "input") {{
      const t = cleanStr(safeAttr(node, "type"), 24).toLowerCase() || "text";
      if (t === "checkbox") return "checkbox";
      if (t === "radio") return "radio";
      if (t === "range") return "slider";
      if (t === "number") return "spinbutton";
      if (t === "search") return "searchbox";
      if (t === "button" || t === "submit" || t === "reset" || t === "image") return "button";
      if (t === "hidden") return "";
      return "textbox";
    }}
    if (tag === "img") return "img";
    if (/^h[1-6]$/.test(tag)) return "heading";
    if (tag === "nav") return "navigation";
    if (tag === "main") return "main";
    if (tag === "header") return "banner";
    if (tag === "footer") return "contentinfo";
    if (tag === "aside") return "complementary";
    if (tag === "form") return "form";
    if (tag === "ul" || tag === "ol") return "list";
    if (tag === "li") return "listitem";
    if (tag === "table") return "table";
    if (tag === "tr") return "row";
    if (tag === "td") return "cell";
    if (tag === "th") return "columnheader";
    if (tag === "dialog") return "dialog";
    if (tag === "progress") return "progressbar";
    if (tag === "section" && (safeAttr(node, "aria-label") || safeAttr(node, "aria-labelledby"))) return "region";
    return "";
  }};

  const getText = (node) => {{
    if (!node) return "";
    if (isSensitiveInput(node)) return "";
    const tag = safeTag(node);
    if (tag === "input") {{
      const v = cleanStr(node.value || safeAttr(node, "value") || safeAttr(node, "placeholder") || safeAttr(node, "aria-label") || "", 160);
      return sanitizeFreeText(v);
    }}
    if (tag === "textarea") {{
      const v = cleanStr(node.value || safeAttr(node, "placeholder") || safeAttr(node, "aria-label") || "", 160);
      return sanitizeFreeText(v);
    }}
    if (tag === "select") {{
      const opt = (node.selectedOptions && node.selectedOptions[0])
        || (typeof node.selectedIndex === "number" && node.options ? node.options[node.selectedIndex] : null);
      return sanitizeFreeText(cleanStr((opt && (opt.text || opt.textContent)) || safeAttr(node, "aria-label") || "", 160));
    }}
    if (tag === "img") {{
      return cleanStr(safeAttr(node, "alt") || safeAttr(node, "title") || safeAttr(node, "aria-label") || "", 160);
    }}
    if (tag === "svg") {{
      let titleText = "";
      try {{
        const titleEl = typeof node.querySelector === "function" ? node.querySelector("title") : null;
        if (titleEl) titleText = titleEl.textContent || "";
      }} catch (_) {{}}
      return cleanStr(titleText || safeAttr(node, "aria-label") || "", 160);
    }}
    const inner = typeof node.innerText === "string" ? node.innerText : (node.textContent || "");
    const aria = safeAttr(node, "aria-label");
    return sanitizeFreeText(cleanStr(inner || aria || "", 160));
  }};

  const getAccessibleName = (node, doc) => {{
    const ariaLabel = cleanStr(safeAttr(node, "aria-label"), 160);
    if (ariaLabel) return ariaLabel;
    const labelledBy = cleanStr(safeAttr(node, "aria-labelledby"), 160);
    if (labelledBy) {{
      const root = (node.getRootNode && node.getRootNode()) || doc;
      const parts = [];
      for (const lid of labelledBy.split(/\s+/)) {{
        if (!lid) continue;
        let ref = null;
        try {{
          ref = typeof root.getElementById === "function" ? root.getElementById(lid) : doc.getElementById(lid);
        }} catch (_) {{}}
        if (ref) {{
          const t = cleanStr(ref.innerText ?? ref.textContent ?? "", 80);
          if (t) parts.push(t);
        }}
      }}
      if (parts.length > 0) return cleanStr(parts.join(" "), 160);
    }}
    const tag = safeTag(node);
    const id = cleanStr(safeAttr(node, "id"), 64);
    if (id && (tag === "input" || tag === "select" || tag === "textarea" || tag === "button")) {{
      const root = (node.getRootNode && node.getRootNode()) || doc;
      try {{
        const lbl = root.querySelector('label[for="' + attrEsc(id) + '"]');
        if (lbl) {{
          const lt = cleanStr(lbl.innerText ?? lbl.textContent ?? "", 160);
          if (lt) return lt;
        }}
      }} catch (_) {{}}
    }}
    if ((tag === "input" || tag === "select" || tag === "textarea") && typeof node.closest === "function") {{
      const parentLbl = node.closest("label");
      if (parentLbl) {{
        const lt = cleanStr(parentLbl.innerText ?? parentLbl.textContent ?? "", 160);
        if (lt) return lt;
      }}
    }}
    const alt = cleanStr(safeAttr(node, "alt"), 160);
    if (alt) return alt;
    const title = cleanStr(safeAttr(node, "title"), 160);
    if (title) return title;
    return getText(node);
  }};

  const sanitizeAttrVal = (name, raw, maxLen = 160) => {{
    let val = cleanStr(raw, Math.max(256, maxLen));
    if (!val) return "";
    if (/^(data|blob):/i.test(val)) return "[redacted]";
    if (/^eyJ[A-Za-z0-9_-]{{10,}}\.[A-Za-z0-9_-]{{10,}}/.test(val)) return "[redacted]";
    val = val.replace(/url\(\s*(['"]?)(?:data|blob):[^)]*\1\s*\)/gi, "url([redacted])");
    val = val.replace(/eyJ[A-Za-z0-9_-]{{10,}}\.[A-Za-z0-9_-]{{10,}}(?:\.[A-Za-z0-9_-]+)?/g, "[redacted]");
    val = val.replace(/\bBearer\s+[A-Za-z0-9._~+/=-]{{8,}}/gi, "Bearer [redacted]");
    if ((name === "href" || name === "src" || name === "style" || /^https?:\/\//i.test(val) || val.includes("?"))
      && /[?&](?:token|secret|key|auth|password|sig|signature|access_token|api_key)=/i.test(val)) {{
      val = val.replace(/([?&](?:token|secret|key|auth|password|sig|signature|access_token|api_key)=)[^&#"'\s)]*/gi, "$1[redacted]");
    }}
    if (name !== "style" && val.length > 96 && !/\s/.test(val) && !/^https?:\/\//i.test(val) && !val.startsWith("/")) {{
      return val.slice(0, 32) + "...[truncated]";
    }}
    return val.slice(0, maxLen);
  }};

  const ALLOWED_ATTRS = [
    "type", "name", "href", "src", "alt", "title", "placeholder",
    "aria-label", "aria-labelledby", "aria-expanded", "aria-selected",
    "aria-checked", "aria-disabled", "aria-current", "aria-controls",
    "role", "data-testid", "data-test-id", "data-cy", "data-test",
    "data-slot", "data-state", "data-component",
    "data-astro-source-file", "data-astro-source-loc", "data-source",
    "for", "disabled", "checked", "selected", "readonly", "value"
  ];
  const BOOL_ATTRS = new Set(["disabled", "checked", "selected", "readonly"]);

  const getAttributes = (node) => {{
    if (!node || typeof node.hasAttribute !== "function") return [];
    const sensitive = isSensitiveInput(node);
    const out = [];
    const seen = new Set();
    for (const name of ALLOWED_ATTRS) {{
      if (out.length >= 32) break;
      if (name === "value" && sensitive) continue;
      if (!node.hasAttribute(name)) continue;
      const raw = safeAttr(node, name);
      if (BOOL_ATTRS.has(name)) {{
        out.push({{ name, value: cleanStr(raw, 32) || "true" }});
        seen.add(name);
      }} else {{
        const val = sanitizeAttrVal(name, raw);
        if (val) {{
          out.push({{ name, value: val }});
          seen.add(name);
        }}
      }}
    }}
    if (out.length < 32 && node.attributes) {{
      for (let i = 0; i < node.attributes.length && out.length < 32; i++) {{
        const attr = node.attributes[i];
        if (!attr || typeof attr.name !== "string") continue;
        const name = attr.name.trim().toLowerCase();
        if (!name.startsWith("data-") || name.length <= 5 || seen.has(name)) continue;
        if (!/^data-[a-z0-9_-]+$/.test(name)) continue;
        const val = sanitizeAttrVal(name, attr.value ?? "");
        if (val) {{
          out.push({{ name, value: val }});
          seen.add(name);
        }}
      }}
    }}
    return out;
  }};

  // Frame chain & coordinate transforms across scaled/nested same-origin iframes.
  const topFrame = {{
    doc: document,
    win: window,
    iframeEl: null,
    parentFrame: null,
    offX: 0,
    offY: 0,
    scaleX: 1,
    scaleY: 1,
    frameUrl: ""
  }};
  const frameChain = [topFrame];
  const docToFrame = new Map();
  docToFrame.set(document, topFrame);

  const childFrameFromIframe = (iframeEl, parentFrame) => {{
    let childDoc = null;
    let childWin = null;
    try {{
      childDoc = iframeEl.contentDocument;
      childWin = iframeEl.contentWindow;
      if (!childDoc || !childWin || typeof childWin.location?.href !== "string") return null;
    }} catch (_) {{
      return null;
    }}
    const existing = docToFrame.get(childDoc);
    if (existing) return existing;
    const fRect = iframeEl.getBoundingClientRect();
    const fcs = parentFrame.win.getComputedStyle ? parentFrame.win.getComputedStyle(iframeEl) : null;
    const layoutW = Number(iframeEl.offsetWidth) || fRect.width || 1;
    const layoutH = Number(iframeEl.offsetHeight) || fRect.height || 1;
    const effX = layoutW > 0 ? (fRect.width / layoutW) : 1;
    const effY = layoutH > 0 ? (fRect.height / layoutH) : 1;
    const bL = fcs ? (parseFloat(fcs.borderLeftWidth) || 0) : 0;
    const bR = fcs ? (parseFloat(fcs.borderRightWidth) || 0) : 0;
    const pL = fcs ? (parseFloat(fcs.paddingLeft) || 0) : 0;
    const pR = fcs ? (parseFloat(fcs.paddingRight) || 0) : 0;
    const bT = fcs ? (parseFloat(fcs.borderTopWidth) || 0) : 0;
    const bB = fcs ? (parseFloat(fcs.borderBottomWidth) || 0) : 0;
    const pT = fcs ? (parseFloat(fcs.paddingTop) || 0) : 0;
    const pB = fcs ? (parseFloat(fcs.paddingBottom) || 0) : 0;
    const contentLeft = fRect.left + (bL + pL) * effX;
    const contentTop = fRect.top + (bT + pT) * effY;
    const contentW = Math.max(0, fRect.width - (bL + bR + pL + pR) * effX);
    const contentH = Math.max(0, fRect.height - (bT + bB + pT + pB) * effY);
    const cw = Number(childWin.innerWidth || contentW || 0);
    const ch = Number(childWin.innerHeight || contentH || 0);
    const localScaleX = (cw > 0 && contentW > 0) ? (contentW / cw) : (effX > 0 ? effX : 1);
    const localScaleY = (ch > 0 && contentH > 0) ? (contentH / ch) : (effY > 0 ? effY : 1);
    const safeScaleX = (Number.isFinite(localScaleX) && localScaleX > 0) ? localScaleX : 1;
    const safeScaleY = (Number.isFinite(localScaleY) && localScaleY > 0) ? localScaleY : 1;
    let fUrl = "";
    try {{ fUrl = sanitizeUrl(String(childWin.location.href || "")); }} catch (_) {{}}
    const childFrame = {{
      doc: childDoc,
      win: childWin,
      iframeEl,
      parentFrame,
      offX: parentFrame.offX + contentLeft * parentFrame.scaleX,
      offY: parentFrame.offY + contentTop * parentFrame.scaleY,
      scaleX: parentFrame.scaleX * safeScaleX,
      scaleY: parentFrame.scaleY * safeScaleY,
      contentLeft,
      contentTop,
      contentW,
      contentH,
      localScaleX: safeScaleX,
      localScaleY: safeScaleY,
      frameUrl: fUrl
    }};
    docToFrame.set(childDoc, childFrame);
    return childFrame;
  }};

  let curFrame = topFrame;
  const frameForNode = (node) => {{
    const od = node && (node.nodeType === 9 ? node : node.ownerDocument);
    if (od && docToFrame.has(od)) return docToFrame.get(od);
    return curFrame;
  }};

  const makeRect = (node, frame) => {{
    const f = frame || frameForNode(node);
    const box = node.getBoundingClientRect();
    return {{
      x: (Number(box.left) || 0) * f.scaleX + f.offX,
      y: (Number(box.top) || 0) * f.scaleY + f.offY,
      width: Math.max(0, (Number(box.width) || 0) * f.scaleX),
      height: Math.max(0, (Number(box.height) || 0) * f.scaleY)
    }};
  }};

  const getShadowInfo = (node) => {{
    const hosts = [];
    let cur = node;
    while (cur) {{
      const root = cur.getRootNode ? cur.getRootNode() : null;
      if (root && root.nodeType === 11 && root.host) {{
        hosts.unshift(shortSel(root.host));
        cur = root.host;
      }} else {{
        break;
      }}
    }}
    return {{
      inShadowDom: hosts.length > 0,
      shadowHost: cleanStr(hosts.join(" >> "), 256)
    }};
  }};

  const isCrossOriginIframeEl = (node) => {{
    if (!node || safeTag(node) !== "iframe") return false;
    try {{
      const cd = node.contentDocument;
      const cw = node.contentWindow;
      return !(cd && cw && typeof cw.location?.href === "string");
    }} catch (_) {{
      return true;
    }}
  }};

  const makeNodeSummary = (node, frame) => {{
    const f = frame || frameForNode(node);
    const sh = getShadowInfo(node);
    const ncs = f.win.getComputedStyle ? f.win.getComputedStyle(node) : null;
    const t = safeTag(node);
    let isInIframe = f !== topFrame;
    let nFrameUrl = isInIframe ? f.frameUrl : "";
    if (!isInIframe && t === "iframe" && isCrossOriginIframeEl(node)) {{
      isInIframe = true;
      nFrameUrl = sanitizeUrl(safeAttr(node, "src"));
    }}
    return {{
      selector: uniqueSel(node, f.doc),
      short_selector: shortSel(node),
      tag: t,
      id: cleanStr(safeAttr(node, "id"), 64),
      classes: getClasses(node),
      test_id: getTestId(node),
      role: getRole(node),
      text: getText(node).slice(0, 120),
      rect: makeRect(node, f),
      in_shadow_dom: sh.inShadowDom,
      shadow_host: sh.shadowHost,
      in_iframe: isInIframe,
      frame_url: nFrameUrl,
      pointer_events_none: !!(ncs && ncs.pointerEvents === "none")
    }};
  }};

  const getParentEl = (node) => {{
    if (!node) return null;
    if (node.parentElement) return node.parentElement;
    const root = node.getRootNode ? node.getRootNode() : null;
    if (root && root.nodeType === 11 && root.host) return root.host;
    const od = node.ownerDocument;
    if (od && node === od.documentElement && docToFrame.has(od)) {{
      const f = docToFrame.get(od);
      if (f && f.iframeEl) return f.iframeEl;
    }}
    return null;
  }};

  const deepContains = (container, target) => {{
    if (!container || !target) return false;
    if (container === target) return true;
    let cur = target;
    while (cur) {{
      if (cur === container) return true;
      cur = getParentEl(cur);
    }}
    return false;
  }};

  const collectFromRoot = (root, x, y, depth, seen, out) => {{
    if (!root || depth > 8) return;
    let items = [];
    try {{
      if (typeof root.elementsFromPoint === "function") items = Array.from(root.elementsFromPoint(x, y) || []);
      else if (typeof root.elementFromPoint === "function") {{
        const one = root.elementFromPoint(x, y);
        if (one) items = [one];
      }}
    }} catch (_) {{}}
    for (const item of items) {{
      if (!item || item.nodeType !== 1 || seen.has(item)) continue;
      if (item.shadowRoot && depth < 8) collectFromRoot(item.shadowRoot, x, y, depth + 1, seen, out);
      if (!seen.has(item)) {{
        seen.add(item);
        out.push(item);
      }}
    }}
  }};

  // Collect all reachable same-origin frames + shadow roots for query / selector modes.
  const collectAllFrames = () => {{
    const frames = [topFrame];
    const queue = [{{ frame: topFrame, depth: 0 }}];
    const visitedRoots = new Set();
    while (queue.length > 0 && frames.length < 32) {{
      const item = queue.shift();
      if (item.depth >= 4) continue;
      const walkForIframes = (rootNode) => {{
        if (!rootNode || visitedRoots.has(rootNode)) return;
        visitedRoots.add(rootNode);
        let iframes = [];
        try {{ iframes = Array.from(rootNode.querySelectorAll ? rootNode.querySelectorAll("iframe") : []); }} catch (_) {{}}
        for (const ifr of iframes) {{
          if (frames.length >= 32) break;
          const cf = childFrameFromIframe(ifr, item.frame);
          if (cf) {{
            frames.push(cf);
            queue.push({{ frame: cf, depth: item.depth + 1 }});
          }}
        }}
        let walker = null;
        try {{
          const start = rootNode.body || rootNode.documentElement || rootNode;
          walker = item.frame.doc.createTreeWalker(start, 1);
          let cur = start.nodeType === 1 ? start : walker.nextNode();
          let count = 0;
          while (cur && count < 1000) {{
            count++;
            if (cur.shadowRoot) walkForIframes(cur.shadowRoot);
            cur = walker.nextNode();
          }}
        }} catch (_) {{}}
      }};
      walkForIframes(item.frame.doc);
    }}
    return frames;
  }};

  const collectRootContextsInFrame = (frame, maxContexts) => {{
    const ctxs = [];
    const seenRoots = new Set();
    const visitRoot = (rootNode, shadowHostStr) => {{
      if (!rootNode || seenRoots.has(rootNode) || ctxs.length >= maxContexts) return;
      seenRoots.add(rootNode);
      ctxs.push({{ root: rootNode, doc: frame.doc, frame, shadowHost: shadowHostStr }});
      try {{
        const start = (rootNode.nodeType === 9 ? (rootNode.body || rootNode.documentElement) : rootNode);
        if (!start) return;
        const walker = frame.doc.createTreeWalker(start, 1);
        let cur = start.nodeType === 1 ? start : walker.nextNode();
        let visited = 0;
        while (cur && visited < 1500 && ctxs.length < maxContexts) {{
          visited++;
          if (cur.shadowRoot) {{
            const nextHost = shadowHostStr ? (shadowHostStr + " >> " + shortSel(cur)) : shortSel(cur);
            visitRoot(cur.shadowRoot, cleanStr(nextHost, 256));
          }}
          cur = walker.nextNode();
        }}
      }} catch (_) {{}}
    }};
    visitRoot(frame.doc, "");
    return ctxs;
  }};

  const frameMatchesFilter = (frame) => {{
    if (!reqFrameUrl) return true;
    if (frame === topFrame) return reqFrameUrl === topUrl || reqFrameUrl === "";
    return frame.frameUrl === reqFrameUrl;
  }};

  let el = null;
  let stackEls = [];
  let clampedStackIdx = 0;
  let matchNodes = [];
  let actualAncestorDepth = 0;

  if (reqQuery) {{
    // Query mode: search top document, open shadow roots, and same-origin iframes (<= 3000 elements).
    const frames = collectAllFrames();
    const isRoleQuery = reqQuery.startsWith("@");
    const roleTarget = isRoleQuery ? reqQuery.slice(1).trim().toLowerCase() : "";
    const qLower = reqQuery.toLowerCase();
    const matchedMap = new Map();
    let visitedTotal = 0;
    let orderIdx = 0;

    for (const frame of frames) {{
      if (visitedTotal >= 3000) break;
      if (!frameMatchesFilter(frame)) continue;
      const ctxs = collectRootContextsInFrame(frame, 128);
      for (const ctx of ctxs) {{
        if (visitedTotal >= 3000) break;
        if (reqShadowHost && ctx.shadowHost !== reqShadowHost) continue;
        const cssHits = new Set();
        if (!isRoleQuery) {{
          try {{
            for (const m of ctx.root.querySelectorAll(reqQuery)) {{
              if (m && m.nodeType === 1) cssHits.add(m);
            }}
          }} catch (_) {{}}
        }}
        try {{
          const start = (ctx.root.nodeType === 9 ? (ctx.root.body || ctx.root.documentElement) : ctx.root);
          if (!start) continue;
          const walker = frame.doc.createTreeWalker(start, 1);
          let node = start.nodeType === 1 ? start : walker.nextNode();
          while (node && visitedTotal < 3000) {{
            visitedTotal++;
            const t = safeTag(node);
            if (t !== "html" && t !== "head" && t !== "script" && t !== "style" && t !== "meta" && t !== "link" && t !== "noscript") {{
              let isCss = cssHits.has(node);
              let isHit = isCss;
              let isExactRole = false;
              if (!isHit && isRoleQuery) {{
                if (roleTarget && getRole(node) === roleTarget) {{
                  isHit = true;
                  isExactRole = true;
                }}
              }} else if (!isHit) {{
                const idVal = cleanStr(safeAttr(node, "id"), 64).toLowerCase();
                const tidVal = getTestId(node).toLowerCase();
                const roleVal = getRole(node).toLowerCase();
                const clsHit = getClasses(node).some((c) => c.toLowerCase().includes(qLower));
                const txtVal = getText(node).toLowerCase();
                const accVal = getAccessibleName(node, frame.doc).toLowerCase();
                if (
                  t.includes(qLower)
                  || idVal.includes(qLower)
                  || tidVal.includes(qLower)
                  || roleVal.includes(qLower)
                  || clsHit
                  || txtVal.includes(qLower)
                  || accVal.includes(qLower)
                ) {{
                  isHit = true;
                }}
              }}
              if (isHit && !matchedMap.has(node)) {{
                const ncs = frame.win.getComputedStyle ? frame.win.getComputedStyle(node) : null;
                const r = makeRect(node, frame);
                const vis = (!ncs || (ncs.display !== "none" && ncs.visibility !== "hidden" && ncs.opacity !== "0"))
                  && r.width > 0 && r.height > 0;
                const inVp = vis && r.x + r.width > 0 && r.y + r.height > 0 && r.x < vw && r.y < vh;
                matchedMap.set(node, {{
                  node,
                  frame,
                  inVp,
                  vis,
                  exact: isCss || isExactRole,
                  order: orderIdx++
                }});
              }}
            }}
            node = walker.nextNode();
          }}
        }} catch (_) {{}}
      }}
    }}

    const sortedMatches = Array.from(matchedMap.values()).sort((a, b) => {{
      if (a.inVp !== b.inVp) return a.inVp ? -1 : 1;
      if (a.vis !== b.vis) return a.vis ? -1 : 1;
      if (a.exact !== b.exact) return a.exact ? -1 : 1;
      return a.order - b.order;
    }}).slice(0, 20);

    if (sortedMatches.length === 0) return JSON.stringify(null);
    matchNodes = sortedMatches;
    clampedStackIdx = Math.min(Math.max(0, reqStackIdx), sortedMatches.length - 1);
    const chosen = sortedMatches[clampedStackIdx];
    el = chosen.node;
    curFrame = chosen.frame;
    for (let d = 0; d < reqAncestorDepth; d++) {{
      const p = getParentEl(el);
      if (!p || p.nodeType !== 1) break;
      el = p;
      actualAncestorDepth++;
    }}
    curFrame = frameForNode(el);
    stackEls = [el];
  }} else if (reqSelector) {{
    // Direct selector mode: locate element (scoped to frame_url / shadow_host when provided).
    const frames = collectAllFrames();
    let foundNode = null;
    let foundFrame = null;
    for (const frame of frames) {{
      if (!frameMatchesFilter(frame)) continue;
      const ctxs = collectRootContextsInFrame(frame, 128);
      for (const ctx of ctxs) {{
        if (reqShadowHost && ctx.shadowHost !== reqShadowHost) continue;
        try {{
          const hit = ctx.root.querySelector(reqSelector);
          if (hit && hit.nodeType === 1) {{
            foundNode = hit;
            foundFrame = frame;
            break;
          }}
        }} catch (_) {{}}
      }}
      if (foundNode) break;
    }}
    if (!foundNode) return JSON.stringify(null);
    el = foundNode;
    curFrame = foundFrame;
    for (let d = 0; d < reqAncestorDepth; d++) {{
      const p = getParentEl(el);
      if (!p || p.nodeType !== 1) break;
      el = p;
      actualAncestorDepth++;
    }}
    curFrame = frameForNode(el);
    clampedStackIdx = 0;
    stackEls = [el];
  }} else {{
    // Point hit-test mode:
    // 1. Pierce up to 4 nested same-origin iframes using elementsFromPoint so pointer-events:none overlays don't block piercing.
    let lx = px;
    let ly = py;
    for (let f = 0; f < 4; f++) {{
      const pSeen = new Set();
      const pList = [];
      collectFromRoot(curFrame.doc, lx, ly, 0, pSeen, pList);
      const hit = pList.find((n) => safeTag(n) !== "html") || pList[0] || null;
      if (!hit || safeTag(hit) !== "iframe") break;
      const childFrame = childFrameFromIframe(hit, curFrame);
      if (!childFrame) break;
      const nlx = (lx - childFrame.contentLeft) / childFrame.localScaleX;
      const nly = (ly - childFrame.contentTop) / childFrame.localScaleY;
      const fw = Number(childFrame.win.innerWidth || childFrame.contentW || 0);
      const fh = Number(childFrame.win.innerHeight || childFrame.contentH || 0);
      if (nlx < 0 || nly < 0 || nlx >= fw || nly >= fh) break;
      lx = nlx;
      ly = nly;
      frameChain.push(childFrame);
      curFrame = childFrame;
    }}

    // 2. Collect elementsFromPoint stack in curFrame (piercing shadowRoots <= 8).
    const seen = new Set();
    const rawList = [];
    collectFromRoot(curFrame.doc, lx, ly, 0, seen, rawList);

    const meaningful = rawList.filter((node) => {{
      const t = safeTag(node);
      if (t === "html") return false;
      const r = makeRect(node, curFrame);
      if (r.width <= 0 || r.height <= 0) return false;
      if (r.x + r.width < 0 || r.y + r.height < 0 || r.x > vw || r.y > vh) return false;
      return true;
    }});
    const baseHits = meaningful.length > 0 ? meaningful : rawList;

    // 3. Bounded geometric hit-test pass for pointer-events:none & disabled elements (max 2500 visited).
    const geomHits = [];
    let geomVisited = 0;
    const walkGeom = (rootNode) => {{
      if (!rootNode || geomVisited >= 2500) return;
      try {{
        const walker = curFrame.doc.createTreeWalker(rootNode, 1);
        let cur = rootNode.nodeType === 1 ? rootNode : walker.nextNode();
        while (cur && geomVisited < 2500) {{
          geomVisited++;
          if (cur.nodeType === 1) {{
            const t = safeTag(cur);
            if (t !== "html" && t !== "head" && t !== "script" && t !== "style" && t !== "meta" && t !== "link" && t !== "noscript") {{
              const c = curFrame.win.getComputedStyle ? curFrame.win.getComputedStyle(cur) : null;
              const hidden = c && (c.display === "none" || c.visibility === "hidden");
              if (!hidden) {{
                const isPeNone = !!(c && c.pointerEvents === "none");
                const isDisabled = cur.hasAttribute && cur.hasAttribute("disabled");
                if (isPeNone || isDisabled) {{
                  const br = cur.getBoundingClientRect();
                  if (br.width > 0 && br.height > 0 && lx >= br.left && lx <= br.right && ly >= br.top && ly <= br.bottom) {{
                    geomHits.push({{ node: cur, area: br.width * br.height }});
                  }}
                }}
              }}
            }}
            if (cur.shadowRoot && geomVisited < 2500) walkGeom(cur.shadowRoot);
          }}
          cur = walker.nextNode();
        }}
      }} catch (_) {{}}
    }};
    walkGeom(curFrame.doc.body || curFrame.doc.documentElement);
    geomHits.sort((a, b) => a.area - b.area);

    const el0 = baseHits[0] || (geomHits[0] ? geomHits[0].node : null);
    if (!el0) return JSON.stringify(null);

    // 4. Prioritize stack (cap 12): (a) el0, (b) geom pointer-events:none/disabled hits,
    //    (c) cross-branch overlapping elements, (d) remaining container layers.
    const stackSeen = new Set();
    const pushStack = (node) => {{
      if (!node || stackSeen.has(node) || stackEls.length >= 12) return;
      stackSeen.add(node);
      stackEls.push(node);
    }};
    pushStack(el0);
    for (const g of geomHits) {{
      if (stackEls.length >= 12) break;
      pushStack(g.node);
    }}
    for (const node of baseHits) {{
      if (stackEls.length >= 12) break;
      if (stackSeen.has(node)) continue;
      if (!deepContains(node, el0) && !deepContains(el0, node)) pushStack(node);
    }}
    for (const node of baseHits) {{
      if (stackEls.length >= 12) break;
      pushStack(node);
    }}

    clampedStackIdx = Math.min(Math.max(0, reqStackIdx), Math.max(0, stackEls.length - 1));
    el = stackEls[clampedStackIdx];
    if (!el) return JSON.stringify(null);

    // 5. Walk up ancestor_depth parents (crossing shadow hosts and iframe boundaries).
    for (let d = 0; d < reqAncestorDepth; d++) {{
      const parent = getParentEl(el);
      if (!parent || parent.nodeType !== 1) break;
      el = parent;
      actualAncestorDepth++;
    }}
    curFrame = frameForNode(el);
  }}

  // Shadow DOM & iframe status of final target `el`.
  const shInfo = getShadowInfo(el);
  const inShadowDom = shInfo.inShadowDom;
  const shadowHost = shInfo.shadowHost;
  let inIframe = curFrame !== topFrame;
  let frameUrl = inIframe ? curFrame.frameUrl : "";
  if (!inIframe && safeTag(el) === "iframe" && isCrossOriginIframeEl(el)) {{
    inIframe = true;
    frameUrl = sanitizeUrl(safeAttr(el, "src"));
  }}

  // Collect up to 10 closest-first ancestors (crossing shadow & iframe boundaries).
  const ancestors = [];
  let anc = getParentEl(el);
  while (anc && anc.nodeType === 1 && ancestors.length < 10) {{
    ancestors.push(makeNodeSummary(anc, frameForNode(anc)));
    anc = getParentEl(anc);
  }}

  // Direct visible children (<= 12, including open shadowRoot children).
  const isVisibleNode = (node) => {{
    if (!node || node.nodeType !== 1) return false;
    const t = safeTag(node);
    if (t === "script" || t === "style" || t === "meta" || t === "link" || t === "noscript") return false;
    const nf = frameForNode(node);
    const ncs = nf.win.getComputedStyle ? nf.win.getComputedStyle(node) : null;
    if (ncs && (ncs.display === "none" || ncs.visibility === "hidden")) return false;
    const nr = node.getBoundingClientRect();
    return nr.width > 0 && nr.height > 0;
  }};
  const children = [];
  const seenKids = new Set();
  const pushKids = (col) => {{
    if (!col) return;
    for (let i = 0; i < col.length && children.length < 12; i++) {{
      const kid = col[i];
      if (!seenKids.has(kid) && isVisibleNode(kid)) {{
        seenKids.add(kid);
        children.push(makeNodeSummary(kid, frameForNode(kid)));
      }}
    }}
  }};
  if (el.shadowRoot) pushKids(el.shadowRoot.children);
  pushKids(el.children);

  // Nearest visible previous/next siblings.
  let prevSibling = null;
  let ps = el.previousElementSibling;
  while (ps) {{
    if (isVisibleNode(ps)) {{ prevSibling = makeNodeSummary(ps, frameForNode(ps)); break; }}
    ps = ps.previousElementSibling;
  }}
  let nextSibling = null;
  let ns = el.nextElementSibling;
  while (ns) {{
    if (isVisibleNode(ns)) {{ nextSibling = makeNodeSummary(ns, frameForNode(ns)); break; }}
    ns = ns.nextElementSibling;
  }}

  // Nearest interactive ancestor within 5 levels when target itself is non-interactive.
  const INTERACTIVE_ROLES = new Set(["button", "link", "tab", "menuitem", "option", "switch", "checkbox", "radio"]);
  const isInteractive = (node) => {{
    if (!node || node.nodeType !== 1) return false;
    const t = safeTag(node);
    if (t === "button" || t === "label" || t === "summary" || t === "input" || t === "select" || t === "textarea") return true;
    if (t === "a" && node.hasAttribute && node.hasAttribute("href")) return true;
    const r = cleanStr(safeAttr(node, "role"), 48).toLowerCase();
    return INTERACTIVE_ROLES.has(r);
  }};
  let interactiveAncestor = null;
  if (!isInteractive(el)) {{
    let ia = getParentEl(el);
    for (let lvl = 0; ia && ia.nodeType === 1 && lvl < 5; lvl++) {{
      if (isInteractive(ia)) {{
        interactiveAncestor = makeNodeSummary(ia, frameForNode(ia));
        break;
      }}
      ia = getParentEl(ia);
    }}
  }}

  // Box model & computed styles.
  const cs = curFrame.win.getComputedStyle ? curFrame.win.getComputedStyle(el) : null;
  const pointerEventsNone = !!(cs && cs.pointerEvents === "none");
  const num = (v) => {{
    const n = parseFloat(v);
    return Number.isFinite(n) ? n : 0;
  }};
  const boxModel = {{
    margin: {{
      top: cs ? num(cs.marginTop) : 0,
      right: cs ? num(cs.marginRight) : 0,
      bottom: cs ? num(cs.marginBottom) : 0,
      left: cs ? num(cs.marginLeft) : 0
    }},
    border: {{
      top: cs ? Math.max(0, num(cs.borderTopWidth)) : 0,
      right: cs ? Math.max(0, num(cs.borderRightWidth)) : 0,
      bottom: cs ? Math.max(0, num(cs.borderBottomWidth)) : 0,
      left: cs ? Math.max(0, num(cs.borderLeftWidth)) : 0
    }},
    padding: {{
      top: cs ? Math.max(0, num(cs.paddingTop)) : 0,
      right: cs ? Math.max(0, num(cs.paddingRight)) : 0,
      bottom: cs ? Math.max(0, num(cs.paddingBottom)) : 0,
      left: cs ? Math.max(0, num(cs.paddingLeft)) : 0
    }}
  }};
  let borderStr = cs ? cleanStr(cs.border, 96) : "";
  if (!borderStr && cs && cs.borderTopStyle && cs.borderTopStyle !== "none") {{
    borderStr = cleanStr(cs.borderTopWidth + " " + cs.borderTopStyle + " " + cs.borderTopColor, 96);
  }}
  const styles = {{
    display: cs ? cleanStr(cs.display, 64) : "",
    position: cs ? cleanStr(cs.position, 64) : "",
    color: cs ? cleanStr(cs.color, 96) : "",
    background_color: cs ? cleanStr(cs.backgroundColor, 96) : "",
    font_family: cs ? cleanStr(cs.fontFamily, 128) : "",
    font_size: cs ? cleanStr(cs.fontSize, 64) : "",
    font_weight: cs ? cleanStr(cs.fontWeight, 64) : "",
    line_height: cs ? cleanStr(cs.lineHeight, 64) : "",
    border_radius: cs ? cleanStr(cs.borderRadius, 64) : "",
    border: borderStr,
    gap: cs ? cleanStr(cs.gap, 64) : "",
    flex_direction: cs ? cleanStr(cs.flexDirection, 64) : "",
    justify_content: cs ? cleanStr(cs.justifyContent, 64) : "",
    align_items: cs ? cleanStr(cs.alignItems, 64) : "",
    grid_template_columns: cs ? cleanStr(cs.gridTemplateColumns, 96) : "",
    overflow: cs ? cleanStr(cs.overflow, 64) : "",
    z_index: cs ? cleanStr(cs.zIndex, 64) : "",
    opacity: cs ? cleanStr(cs.opacity, 64) : ""
  }};

  // Inline style, CSS custom properties, and matched stylesheet rules.
  const inlineStyle = sanitizeAttrVal("style", safeAttr(el, "style"), 512);
  const customPropMap = new Map();
  const addCustomProp = (propName, rawVal) => {{
    if (customPropMap.size >= 24) return;
    const name = cleanStr(propName, 64);
    if (!name.startsWith("--") || customPropMap.has(name)) return;
    const computed = cs ? cleanStr(cs.getPropertyValue(name), 256) : "";
    const val = sanitizeAttrVal("style", computed || rawVal, 160);
    if (val) customPropMap.set(name, val);
  }};
  if (el.style) {{
    for (let i = 0; i < el.style.length && customPropMap.size < 24; i++) {{
      const prop = el.style[i];
      if (typeof prop === "string" && prop.startsWith("--")) {{
        addCustomProp(prop, el.style.getPropertyValue(prop));
      }}
    }}
  }}
  const matchedRules = [];
  let scannedRules = 0;
  const formatSheetSource = (sheet) => {{
    const href = sheet && typeof sheet.href === "string" ? sheet.href : "";
    if (!href) return "<style>";
    const safeHref = sanitizeUrl(href);
    try {{
      const u = new URL(safeHref);
      const parts = u.pathname.split("/").filter(Boolean);
      const tail = parts.length > 0 ? parts.slice(-2).join("/") : u.hostname;
      return cleanStr(tail, 160) || "<style>";
    }} catch (_) {{
      return cleanStr(safeHref, 160) || "<style>";
    }}
  }};
  const visitCssRules = (ruleList, source, depth) => {{
    if (!ruleList || depth > 4 || matchedRules.length >= 16 || scannedRules >= 2000) return;
    for (let i = 0; i < ruleList.length; i++) {{
      if (matchedRules.length >= 16 || scannedRules >= 2000) break;
      scannedRules++;
      const rule = ruleList[i];
      if (!rule) continue;
      if (rule.selectorText && rule.style) {{
        let matched = false;
        try {{
          matched = typeof el.matches === "function" && el.matches(rule.selectorText);
        }} catch (_) {{
          matched = false;
        }}
        if (!matched) continue;
        const decls = [];
        for (let j = 0; j < rule.style.length; j++) {{
          const prop = rule.style[j];
          if (typeof prop !== "string" || !prop) continue;
          const rawVal = rule.style.getPropertyValue(prop);
          const priority = rule.style.getPropertyPriority(prop);
          const fullVal = priority ? (rawVal + " !" + priority) : rawVal;
          if (prop.startsWith("--")) addCustomProp(prop, rawVal);
          if (decls.length < 16) {{
            const cleanProp = cleanStr(prop, 64);
            const cleanVal = sanitizeAttrVal("style", fullVal, 160);
            if (cleanProp && cleanVal) decls.push({{ name: cleanProp, value: cleanVal }});
          }}
        }}
        if (decls.length > 0) {{
          matchedRules.push({{
            selector: cleanStr(rule.selectorText, 160),
            source,
            declarations: decls
          }});
        }}
      }} else if (rule.cssRules) {{
        if (typeof rule.conditionText === "string" && rule.media && curFrame.win.matchMedia) {{
          let mediaOk = true;
          try {{
            mediaOk = curFrame.win.matchMedia(rule.conditionText).matches;
          }} catch (_) {{
            mediaOk = false;
          }}
          if (!mediaOk) continue;
        }}
        try {{
          visitCssRules(rule.cssRules, source, depth + 1);
        }} catch (_) {{}}
      }}
    }}
  }};
  const collectStyleSheets = (sheetList) => {{
    if (!sheetList) return;
    for (let i = 0; i < sheetList.length && matchedRules.length < 16 && scannedRules < 2000; i++) {{
      const sheet = sheetList[i];
      if (!sheet || sheet.disabled) continue;
      let rules = null;
      try {{
        rules = sheet.cssRules;
      }} catch (_) {{
        continue;
      }}
      visitCssRules(rules, formatSheetSource(sheet), 0);
    }}
  }};
  try {{
    const elRoot = el.getRootNode && el.getRootNode();
    if (elRoot && elRoot.nodeType === 11) {{
      collectStyleSheets(elRoot.styleSheets);
      collectStyleSheets(elRoot.adoptedStyleSheets);
    }}
    collectStyleSheets(curFrame.doc && curFrame.doc.styleSheets);
    collectStyleSheets(curFrame.doc && curFrame.doc.adoptedStyleSheets);
  }} catch (_) {{}}
  if (cs && customPropMap.size < 24) {{
    try {{
      for (let i = 0; i < cs.length && customPropMap.size < 24; i++) {{
        const prop = cs[i];
        if (typeof prop === "string" && prop.startsWith("--")) {{
          addCustomProp(prop, cs.getPropertyValue(prop));
        }}
      }}
    }} catch (_) {{}}
  }}
  const customProperties = Array.from(customPropMap.entries()).map(([name, value]) => ({{ name, value }}));

  // Sanitized HTML snippet (<= 240 chars).
  const tag = safeTag(el);
  const id = cleanStr(safeAttr(el, "id"), 64);
  const classes = getClasses(el);
  const attrs = getAttributes(el);
  const text = getText(el);
  const openParts = ["<" + tag];
  if (id) openParts.push('id="' + id.replace(/"/g, "&quot;") + '"');
  if (classes.length > 0) openParts.push('class="' + classes.join(" ").replace(/"/g, "&quot;") + '"');
  for (const a of attrs) {{
    if (a.name === "id" || a.name === "class") continue;
    openParts.push(a.name + '="' + a.value.replace(/"/g, "&quot;") + '"');
  }}
  const VOID_TAGS = new Set(["area","base","br","col","embed","hr","img","input","link","meta","param","source","track","wbr"]);
  let htmlSnippet = openParts.join(" ") + ">";
  if (!VOID_TAGS.has(tag)) {{
    const hasKids = el.children && el.children.length > 0;
    const innerSnippet = hasKids ? (text ? text.slice(0, 60) + " ..." : "...") : text.slice(0, 80);
    htmlSnippet += innerSnippet + "</" + tag + ">";
  }}
  if (htmlSnippet.length > 240) htmlSnippet = htmlSnippet.slice(0, 237) + "...";

  return JSON.stringify({{
    selector: uniqueSel(el, curFrame.doc),
    short_selector: shortSel(el),
    tag,
    id,
    classes,
    test_id: getTestId(el),
    role: getRole(el),
    accessible_name: getAccessibleName(el, curFrame.doc),
    text,
    url: topUrl,
    rect: makeRect(el, curFrame),
    viewport_width: vw,
    viewport_height: vh,
    attributes: attrs,
    box_model: boxModel,
    styles,
    html_snippet: htmlSnippet,
    ancestors,
    stack: stackEls.map((node) => makeNodeSummary(node, frameForNode(node))),
    stack_index: clampedStackIdx,
    ancestor_depth: actualAncestorDepth,
    in_shadow_dom: inShadowDom,
    shadow_host: shadowHost,
    in_iframe: inIframe,
    frame_url: frameUrl,
    scroll_x: scrollX,
    scroll_y: scrollY,
    device_pixel_ratio: dpr,
    pointer_events_none: pointerEventsNone,
    children,
    prev_sibling: prevSibling,
    next_sibling: nextSibling,
    interactive_ancestor: interactiveAncestor,
    matches: matchNodes.map((m) => makeNodeSummary(m.node, m.frame)),
    dom_revision: domRev,
    inline_style: inlineStyle,
    custom_properties: customProperties,
    matched_rules: matchedRules
  }});
}})()"##
    )
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawElementRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawBoxSides {
    top: f64,
    right: f64,
    bottom: f64,
    left: f64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawBoxModel {
    margin: RawBoxSides,
    border: RawBoxSides,
    padding: RawBoxSides,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawElementAttr {
    name: String,
    value: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawComputedStyles {
    display: String,
    position: String,
    color: String,
    background_color: String,
    font_family: String,
    font_size: String,
    font_weight: String,
    line_height: String,
    border_radius: String,
    border: String,
    gap: String,
    flex_direction: String,
    justify_content: String,
    align_items: String,
    grid_template_columns: String,
    overflow: String,
    z_index: String,
    opacity: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawCssProperty {
    name: String,
    value: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawMatchedCssRule {
    selector: String,
    source: String,
    declarations: Vec<RawCssProperty>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawElementNode {
    selector: String,
    short_selector: String,
    tag: String,
    id: String,
    classes: Vec<String>,
    test_id: String,
    role: String,
    text: String,
    rect: RawElementRect,
    in_shadow_dom: bool,
    shadow_host: String,
    in_iframe: bool,
    frame_url: String,
    pointer_events_none: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawElementPick {
    selector: String,
    short_selector: String,
    tag: String,
    id: String,
    classes: Vec<String>,
    test_id: String,
    role: String,
    accessible_name: String,
    text: String,
    url: String,
    rect: RawElementRect,
    viewport_width: f64,
    viewport_height: f64,
    attributes: Vec<RawElementAttr>,
    box_model: RawBoxModel,
    styles: RawComputedStyles,
    html_snippet: String,
    ancestors: Vec<RawElementNode>,
    stack: Vec<RawElementNode>,
    stack_index: u32,
    ancestor_depth: u32,
    in_shadow_dom: bool,
    shadow_host: String,
    in_iframe: bool,
    frame_url: String,
    scroll_x: f64,
    scroll_y: f64,
    device_pixel_ratio: f64,
    pointer_events_none: bool,
    children: Vec<RawElementNode>,
    prev_sibling: Option<RawElementNode>,
    next_sibling: Option<RawElementNode>,
    interactive_ancestor: Option<RawElementNode>,
    matches: Vec<RawElementNode>,
    dom_revision: u64,
    inline_style: String,
    custom_properties: Vec<RawCssProperty>,
    matched_rules: Vec<RawMatchedCssRule>,
}

fn finite_or_zero(val: f64) -> f64 {
    if val.is_finite() {
        val.clamp(-MAX_EXTENT, MAX_EXTENT)
    } else {
        0.0
    }
}

fn sanitize_rect(raw: RawElementRect) -> BrowserElementRect {
    BrowserElementRect {
        x: finite_or_zero(raw.x),
        y: finite_or_zero(raw.y),
        width: finite_or_zero(raw.width).max(0.0),
        height: finite_or_zero(raw.height).max(0.0),
    }
}

fn sanitize_box_sides(raw: RawBoxSides, non_negative: bool) -> BrowserBoxSides {
    let clamp = |v: f64| {
        let f = finite_or_zero(v);
        if non_negative {
            f.max(0.0)
        } else {
            f
        }
    };
    BrowserBoxSides {
        top: clamp(raw.top),
        right: clamp(raw.right),
        bottom: clamp(raw.bottom),
        left: clamp(raw.left),
    }
}

fn sanitize_classes(raw: Vec<String>) -> Vec<String> {
    raw.into_iter()
        .take(8)
        .map(|c| cap(c.trim(), 64))
        .filter(|c| !c.is_empty())
        .collect()
}

fn sanitize_element_node(raw: RawElementNode) -> BrowserElementNode {
    let tag = cap(&raw.tag.trim().to_ascii_lowercase(), 48);
    let tag = if tag.is_empty() {
        "element".into()
    } else {
        tag
    };
    let selector = cap(raw.selector.trim(), 512);
    BrowserElementNode {
        selector: if selector.is_empty() {
            tag.clone()
        } else {
            selector
        },
        short_selector: cap(raw.short_selector.trim(), 128),
        tag,
        id: cap(raw.id.trim(), 64),
        classes: sanitize_classes(raw.classes),
        test_id: cap(raw.test_id.trim(), 128),
        role: cap(raw.role.trim(), 48),
        text: cap(raw.text.trim(), 120),
        rect: sanitize_rect(raw.rect),
        in_shadow_dom: raw.in_shadow_dom,
        shadow_host: cap(raw.shadow_host.trim(), 256),
        in_iframe: raw.in_iframe,
        frame_url: sanitize_url_string(raw.frame_url.trim(), MAX_URL_CHARS),
        pointer_events_none: raw.pointer_events_none,
    }
}

const ALLOWED_PICK_ATTRS: &[&str] = &[
    "type",
    "name",
    "href",
    "src",
    "alt",
    "title",
    "placeholder",
    "aria-label",
    "aria-labelledby",
    "aria-expanded",
    "aria-selected",
    "aria-checked",
    "aria-disabled",
    "aria-current",
    "aria-controls",
    "role",
    "data-testid",
    "data-test-id",
    "data-cy",
    "data-test",
    "data-slot",
    "data-state",
    "data-component",
    "data-astro-source-file",
    "data-astro-source-loc",
    "data-source",
    "for",
    "disabled",
    "checked",
    "selected",
    "readonly",
    "value",
];

fn contains_sensitive_token(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    lower.contains("password")
        || lower.contains("secret")
        || lower.contains("token")
        || lower.contains("cc-")
}

fn looks_like_jwt(val: &str) -> bool {
    if !val.starts_with("eyJ") {
        return false;
    }
    let Some(dot) = val.find('.') else {
        return false;
    };
    dot >= 13 && val.len() > dot + 10
}

fn redact_sensitive_query_params(val: &str) -> String {
    const SENSITIVE_KEYS: &[&str] = &[
        "token=",
        "secret=",
        "key=",
        "auth=",
        "password=",
        "sig=",
        "signature=",
        "access_token=",
        "api_key=",
    ];
    let lower = val.to_ascii_lowercase();
    if !SENSITIVE_KEYS
        .iter()
        .any(|k| lower.contains(&format!("?{k}")) || lower.contains(&format!("&{k}")))
    {
        return val.to_owned();
    }
    let mut out = String::with_capacity(val.len());
    let mut rest = val;
    while let Some(sep_idx) = rest.find(['?', '&']) {
        out.push_str(&rest[..=sep_idx]);
        rest = &rest[sep_idx + 1..];
        let next_amp = rest.find(['&', '#']).unwrap_or(rest.len());
        let param = &rest[..next_amp];
        let param_lower = param.to_ascii_lowercase();
        if let Some(eq_idx) = param.find('=') {
            let key_eq = &param_lower[..=eq_idx];
            if SENSITIVE_KEYS.contains(&key_eq) {
                out.push_str(&param[..=eq_idx]);
                out.push_str("[redacted]");
            } else {
                out.push_str(param);
            }
        } else {
            out.push_str(param);
        }
        rest = &rest[next_amp..];
    }
    out.push_str(rest);
    out
}

fn sanitize_url_string(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("data:") || lower.starts_with("blob:") || looks_like_jwt(trimmed) {
        return "[redacted]".into();
    }
    let redacted = redact_sensitive_query_params(trimmed);
    cap(&redacted, max_chars)
}

fn is_allowed_data_attr(name: &str) -> bool {
    name.starts_with("data-")
        && name.len() > 5
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Redacts embedded `url(data:...)` / `url(blob:...)`, JWTs, Bearer tokens, and
/// sensitive query parameters inside CSS/inline-style strings, then caps to `max_chars`.
fn sanitize_css_value(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("data:") || lower.starts_with("blob:") || looks_like_jwt(trimmed) {
        return "[redacted]".into();
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut rest = trimmed;
    while !rest.is_empty() {
        let lower_rest = rest.to_ascii_lowercase();
        let next_url = lower_rest.find("url(");
        let next_bearer = lower_rest.find("bearer ");
        let next_jwt = rest.find("eyJ");
        let next_pos = [next_url, next_bearer, next_jwt]
            .into_iter()
            .flatten()
            .min();
        let Some(pos) = next_pos else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..pos]);
        rest = &rest[pos..];
        let lower_at = rest.to_ascii_lowercase();
        if lower_at.starts_with("url(") {
            if let Some(close) = rest.find(')') {
                let inner = rest[4..close]
                    .trim()
                    .trim_matches(|c| c == '\'' || c == '"');
                let inner_lower = inner.to_ascii_lowercase();
                if inner_lower.starts_with("data:") || inner_lower.starts_with("blob:") {
                    out.push_str("url([redacted])");
                } else {
                    out.push_str("url(");
                    out.push_str(&redact_sensitive_query_params(&rest[4..close]));
                    out.push(')');
                }
                rest = &rest[close + 1..];
                continue;
            }
        } else if lower_at.starts_with("bearer ") {
            let after_prefix = &rest[7..];
            let tok_len = after_prefix
                .find(|c: char| c.is_whitespace() || c == ';' || c == '"' || c == '\'' || c == ')')
                .unwrap_or(after_prefix.len());
            if tok_len >= 8 {
                out.push_str("Bearer [redacted]");
                rest = &after_prefix[tok_len..];
                continue;
            }
        } else if rest.starts_with("eyJ") {
            let tok_len = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'))
                .unwrap_or(rest.len());
            let candidate = &rest[..tok_len];
            if looks_like_jwt(candidate) {
                out.push_str("[redacted]");
                rest = &rest[tok_len..];
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    let redacted = redact_sensitive_query_params(&out);
    cap(redacted.trim(), max_chars)
}

fn sanitize_custom_properties(raw: Vec<RawCssProperty>) -> Vec<BrowserCssProperty> {
    let mut out = Vec::with_capacity(raw.len().min(24));
    let mut seen = std::collections::HashSet::new();
    for prop in raw {
        let name = cap(prop.name.trim(), 64);
        if !name.starts_with("--") || name.len() <= 2 || !seen.insert(name.clone()) {
            continue;
        }
        let value = sanitize_css_value(&prop.value, 160);
        if value.is_empty() {
            continue;
        }
        out.push(BrowserCssProperty { name, value });
        if out.len() >= 24 {
            break;
        }
    }
    out
}

fn sanitize_matched_rules(raw: Vec<RawMatchedCssRule>) -> Vec<BrowserMatchedCssRule> {
    let mut out = Vec::with_capacity(raw.len().min(16));
    for rule in raw {
        let selector = cap(rule.selector.trim(), 160);
        if selector.is_empty() {
            continue;
        }
        let source = {
            let cleaned = sanitize_url_string(rule.source.trim(), 160);
            if cleaned.is_empty() {
                "<style>".to_owned()
            } else {
                cleaned
            }
        };
        let mut declarations = Vec::with_capacity(rule.declarations.len().min(16));
        for decl in rule.declarations {
            let name = cap(decl.name.trim(), 64);
            if name.is_empty() {
                continue;
            }
            let value = sanitize_css_value(&decl.value, 160);
            if value.is_empty() {
                continue;
            }
            declarations.push(BrowserCssProperty { name, value });
            if declarations.len() >= 16 {
                break;
            }
        }
        if declarations.is_empty() {
            continue;
        }
        out.push(BrowserMatchedCssRule {
            selector,
            source,
            declarations,
        });
        if out.len() >= 16 {
            break;
        }
    }
    out
}

fn sanitize_attributes(tag: &str, raw: Vec<RawElementAttr>) -> (Vec<BrowserElementAttr>, bool) {
    let is_sensitive_input = (tag == "input" || tag == "textarea")
        && raw.iter().take(64).any(|attr| {
            let name = attr.name.trim();
            let val = attr.value.trim();
            (name.eq_ignore_ascii_case("type") && val.eq_ignore_ascii_case("password"))
                || ((name.eq_ignore_ascii_case("name")
                    || name.eq_ignore_ascii_case("autocomplete"))
                    && contains_sensitive_token(val))
        });
    let mut normalized: Vec<BrowserElementAttr> = Vec::with_capacity(raw.len().min(32));
    for attr in raw {
        let name = cap(&attr.name.trim().to_ascii_lowercase(), 48);
        if name.is_empty()
            || (!ALLOWED_PICK_ATTRS.contains(&name.as_str()) && !is_allowed_data_attr(&name))
        {
            continue;
        }
        if is_sensitive_input && name == "value" {
            continue;
        }
        let mut value = cap(attr.value.trim(), 160);
        let lower_val = value.to_ascii_lowercase();
        if lower_val.starts_with("data:")
            || lower_val.starts_with("blob:")
            || looks_like_jwt(&value)
        {
            value = "[redacted]".into();
        } else if name == "href" || name == "src" || value.contains('?') {
            value = cap(&redact_sensitive_query_params(&value), 160);
        } else {
            value = sanitize_css_value(&value, 160);
        }
        if value.is_empty() {
            continue;
        }
        normalized.push(BrowserElementAttr { name, value });
        if normalized.len() >= 32 {
            break;
        }
    }
    (normalized, is_sensitive_input)
}

fn sanitize_styles(raw: RawComputedStyles) -> BrowserComputedStyles {
    BrowserComputedStyles {
        display: cap(raw.display.trim(), 64),
        position: cap(raw.position.trim(), 64),
        color: cap(raw.color.trim(), 96),
        background_color: cap(raw.background_color.trim(), 96),
        font_family: cap(raw.font_family.trim(), 128),
        font_size: cap(raw.font_size.trim(), 64),
        font_weight: cap(raw.font_weight.trim(), 64),
        line_height: cap(raw.line_height.trim(), 64),
        border_radius: cap(raw.border_radius.trim(), 64),
        border: cap(raw.border.trim(), 96),
        gap: cap(raw.gap.trim(), 64),
        flex_direction: cap(raw.flex_direction.trim(), 64),
        justify_content: cap(raw.justify_content.trim(), 64),
        align_items: cap(raw.align_items.trim(), 64),
        grid_template_columns: cap(raw.grid_template_columns.trim(), 96),
        overflow: cap(raw.overflow.trim(), 64),
        z_index: cap(raw.z_index.trim(), 64),
        opacity: cap(raw.opacity.trim(), 64),
    }
}

/// Parses and bounds-caps the untrusted JSON returned by [`inspect_point_script`],
/// accepting both direct JSON objects (`WKContentWorld`) and JSON-quoted strings (`wry`).
pub fn parse_evaluated_element_pick(raw: &str) -> Result<BrowserElementPick, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Err("no DOM element found at the selected point".into());
    }
    let val: serde_json::Value = serde_json::from_str(trimmed)
        .map_err(|e| format!("invalid element inspection payload: {e}"))?;
    let obj_val = match val {
        serde_json::Value::Null => {
            return Err("no DOM element found at the selected point".into());
        }
        serde_json::Value::String(inner) => {
            let inner_trimmed = inner.trim();
            if inner_trimmed.is_empty() || inner_trimmed == "null" {
                return Err("no DOM element found at the selected point".into());
            }
            serde_json::from_str::<serde_json::Value>(inner_trimmed)
                .map_err(|e| format!("invalid inner element inspection payload: {e}"))?
        }
        other => other,
    };
    if obj_val.is_null() {
        return Err("no DOM element found at the selected point".into());
    }
    let parsed: RawElementPick = serde_json::from_value(obj_val)
        .map_err(|e| format!("malformed element inspection payload: {e}"))?;
    let tag = cap(&parsed.tag.trim().to_ascii_lowercase(), 48);
    let tag = if tag.is_empty() {
        "element".into()
    } else {
        tag
    };
    let selector = cap(parsed.selector.trim(), 512);
    let classes = sanitize_classes(parsed.classes);
    let (attributes, is_sensitive_input) = sanitize_attributes(&tag, parsed.attributes);
    Ok(BrowserElementPick {
        selector: if selector.is_empty() {
            tag.clone()
        } else {
            selector
        },
        short_selector: cap(parsed.short_selector.trim(), 128),
        tag,
        id: cap(parsed.id.trim(), 64),
        classes,
        test_id: cap(parsed.test_id.trim(), 128),
        role: cap(parsed.role.trim(), 48),
        accessible_name: if is_sensitive_input {
            String::new()
        } else {
            cap(parsed.accessible_name.trim(), 160)
        },
        text: if is_sensitive_input {
            String::new()
        } else {
            cap(parsed.text.trim(), 160)
        },
        url: sanitize_url_string(parsed.url.trim(), MAX_URL_CHARS),
        rect: sanitize_rect(parsed.rect),
        viewport_width: finite_or_zero(parsed.viewport_width).max(1.0),
        viewport_height: finite_or_zero(parsed.viewport_height).max(1.0),
        attributes,
        box_model: BrowserBoxModel {
            margin: sanitize_box_sides(parsed.box_model.margin, false),
            border: sanitize_box_sides(parsed.box_model.border, true),
            padding: sanitize_box_sides(parsed.box_model.padding, true),
        },
        styles: sanitize_styles(parsed.styles),
        html_snippet: cap(parsed.html_snippet.trim(), 240),
        ancestors: parsed
            .ancestors
            .into_iter()
            .take(10)
            .map(sanitize_element_node)
            .collect(),
        stack: parsed
            .stack
            .into_iter()
            .take(12)
            .map(sanitize_element_node)
            .collect(),
        stack_index: parsed.stack_index.min(32),
        ancestor_depth: parsed.ancestor_depth.min(32),
        in_shadow_dom: parsed.in_shadow_dom,
        shadow_host: cap(parsed.shadow_host.trim(), 256),
        in_iframe: parsed.in_iframe,
        frame_url: sanitize_url_string(parsed.frame_url.trim(), MAX_URL_CHARS),
        scroll_x: finite_or_zero(parsed.scroll_x),
        scroll_y: finite_or_zero(parsed.scroll_y),
        device_pixel_ratio: finite_or_zero(parsed.device_pixel_ratio).clamp(0.0, 16.0),
        pointer_events_none: parsed.pointer_events_none,
        children: parsed
            .children
            .into_iter()
            .take(12)
            .map(sanitize_element_node)
            .collect(),
        prev_sibling: parsed.prev_sibling.map(sanitize_element_node),
        next_sibling: parsed.next_sibling.map(sanitize_element_node),
        interactive_ancestor: parsed.interactive_ancestor.map(sanitize_element_node),
        matches: parsed
            .matches
            .into_iter()
            .take(20)
            .map(sanitize_element_node)
            .collect(),
        dom_revision: parsed.dom_revision,
        inline_style: sanitize_css_value(&parsed.inline_style, 512),
        custom_properties: sanitize_custom_properties(parsed.custom_properties),
        matched_rules: sanitize_matched_rules(parsed.matched_rules),
    })
}

/// What a pane's page did, for the session's address bar and tab title.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PageEvent {
    /// A navigation started.
    Loading { url: String },
    /// A navigation finished.
    Loaded { url: String },
    /// The document's title changed.
    Title { title: String },
    /// A navigation (of the page or one of its frames) was refused by policy.
    Refused { url: String },
    /// A subresource or outbound network request to a non-loopback host was
    /// blocked by the pane's local egress proxy.
    SubresourceBlocked { host: String },
    /// The OS web content process crashed or was terminated.
    Terminated,
    /// Nothing accepted a connection at the address a load was asked for.
    /// Checked before the load (`local_servers::loopback_answers`): wry
    /// reports no failed navigation, so a refused one is otherwise silent.
    Unreachable { url: String },
}

/// The event telling pane `id` that nothing answers at `url`, or `None` when
/// something does or the URL is not one a pane loads. Sent before the load,
/// since wry reports no failed navigation (`PageEvent::Unreachable`). Blocks
/// for up to two loopback connect timeouts: call it off the async runtime.
pub fn unreachable_event(id: &str, url: &str) -> Option<PaneEvent> {
    let parsed = policy::check_loopback(url).ok()?;
    if local_servers::loopback_answers(&parsed) {
        return None;
    }
    Some(PaneEvent {
        id: id.to_owned(),
        event: PageEvent::Unreachable {
            url: cap(url, MAX_URL_CHARS),
        },
    })
}

/// A [`PageEvent`] and the pane it came from.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PaneEvent {
    pub id: String,
    #[serde(flatten)]
    pub event: PageEvent,
}

/// Why a pane could not be opened or changed.
#[derive(Debug)]
pub enum BrowserError {
    /// The URL is not one a pane may load (see [`policy`]).
    Refused(String),
    /// A pane with this id is already open.
    AlreadyOpen,
    /// [`MAX_PANES`] are open globally.
    TooMany,
    /// [`MAX_PANES_PER_WORKTREE`] are open in this worktree.
    TooManyForWorktree,
    /// Pane is bound to a different worktree than the caller's `repo_path`.
    ScopeMismatch,
    /// No pane with this id is open.
    NotOpen,
    /// Called off the main thread; AppKit views may only be touched there.
    NotMainThread,
    /// The native window or webview could not be reached or built.
    Native(String),
}

impl std::fmt::Display for BrowserError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(why) => write!(f, "{why}"),
            Self::AlreadyOpen => f.write_str("this browser session is already open"),
            Self::TooMany => write!(
                f,
                "{MAX_PANES} browser sessions are open, the most there can be; close one to open another"
            ),
            Self::TooManyForWorktree => write!(
                f,
                "{MAX_PANES_PER_WORKTREE} browser sessions are already open in this worktree; close one to open another"
            ),
            Self::ScopeMismatch => {
                f.write_str("this browser session belongs to a different worktree")
            }
            Self::NotOpen => f.write_str("this browser session is not open"),
            Self::NotMainThread => {
                f.write_str("a browser session can only be changed on the main thread")
            }
            Self::Native(why) => write!(f, "browser session: {why}"),
        }
    }
}

impl std::error::Error for BrowserError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_short_plain_tokens() {
        for ok in ["t1", "tab-12", "a_b", &"x".repeat(64)] {
            assert!(validate_id(ok).is_ok(), "{ok}");
        }
        for bad in ["", &"x".repeat(65), "a b", "a/b", "é", "t1\n", "../x"] {
            assert!(validate_id(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn bounds_must_be_a_plausible_rectangle() {
        let ok = Bounds {
            x: 10.0,
            y: -5.0,
            width: 300.0,
            height: 0.0,
        };
        assert!(ok.validate().is_ok());
        for bad in [
            Bounds { x: f64::NAN, ..ok },
            Bounds {
                y: f64::INFINITY,
                ..ok
            },
            Bounds { width: -1.0, ..ok },
            Bounds { height: 1e9, ..ok },
            Bounds { x: -1e9, ..ok },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn page_text_is_capped_on_a_character_boundary() {
        assert_eq!(cap("hello", 3), "hel");
        assert_eq!(cap("hé", 2), "hé");
        assert_eq!(cap("ééé", 2), "éé");
        assert_eq!(cap("", 4), "");
    }

    #[test]
    fn page_events_serialize_flat_for_the_frontend() {
        let event = PaneEvent {
            id: "t1".into(),
            event: PageEvent::Title {
                title: "Home".into(),
            },
        };
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            serde_json::json!({ "id": "t1", "kind": "title", "title": "Home" })
        );
    }

    #[test]
    fn a_load_where_nothing_listens_is_reported_and_one_that_answers_is_not() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://localhost:{port}/app");
        assert_eq!(unreachable_event("t1", &url), None);
        drop(listener);
        assert_eq!(
            unreachable_event("t1", &url),
            Some(PaneEvent {
                id: "t1".into(),
                event: PageEvent::Unreachable { url: url.clone() },
            })
        );
        // Not a page a pane loads: the policy answers it, not this check.
        assert_eq!(unreachable_event("t1", "https://example.com/"), None);
        assert_eq!(unreachable_event("t1", "about:blank"), None);
    }

    #[test]
    fn an_unreachable_page_serializes_with_its_url() {
        let event = PaneEvent {
            id: "t1".into(),
            event: PageEvent::Unreachable {
                url: "http://localhost:5173/".into(),
            },
        };
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            serde_json::json!({ "id": "t1", "kind": "unreachable", "url": "http://localhost:5173/" })
        );
    }

    #[test]
    fn inspect_point_validates_coordinates_and_caps_untrusted_dom_payloads() {
        assert!(validate_inspect_point(120.0, 80.0, 640.0, 480.0).is_ok());
        assert!(validate_inspect_point(-1.0, 80.0, 640.0, 480.0).is_err());
        assert!(validate_inspect_point(f64::NAN, 80.0, 640.0, 480.0).is_err());
        assert!(validate_inspect_point(10.0, 20.0, 0.0, 480.0).is_err());
        assert!(validate_inspect_point(700.0, 20.0, 640.0, 480.0).is_err());

        let raw_json = serde_json::json!({
            "selector": "button#deploy.cta.primary",
            "tag": "BUTTON",
            "id": "deploy",
            "classes": ["cta", "primary", "x".repeat(300)],
            "text": format!("Deploy now {}", "z".repeat(400)),
            "url": "http://localhost:5173/dashboard",
            "rect": { "x": 12.5, "y": 24.0, "width": 140.0, "height": 38.0 },
            "viewport_width": 800.0,
            "viewport_height": 600.0
        })
        .to_string();

        let direct = parse_evaluated_element_pick(&raw_json).unwrap();
        assert_eq!(direct.tag, "button");
        assert_eq!(direct.selector, "button#deploy.cta.primary");
        assert!(direct.text.chars().count() <= 160);
        assert!(direct.classes[2].chars().count() <= 64);
        assert_eq!(direct.rect.width, 140.0);

        // wry's `evaluate_script_with_callback` wraps JS string results as JSON strings.
        let wry_wrapped = serde_json::to_string(&raw_json).unwrap();
        let unwrapped = parse_evaluated_element_pick(&wry_wrapped).unwrap();
        assert_eq!(unwrapped, direct);

        assert!(parse_evaluated_element_pick("null").is_err());
        assert!(parse_evaluated_element_pick("\"null\"").is_err());
    }

    #[test]
    fn parse_evaluated_element_pick_supports_minimal_and_rich_payloads_with_clamping() {
        // 1. Minimal backward-compatible payload (omitting all new fields and even rect).
        let minimal = serde_json::json!({
            "selector": "button#save",
            "tag": "button",
            "id": "save",
            "classes": ["primary"],
            "text": "Save",
            "url": "http://localhost:5173/",
            "viewport_width": 1280.0,
            "viewport_height": 720.0
        })
        .to_string();
        let min_pick = parse_evaluated_element_pick(&minimal).unwrap();
        assert_eq!(min_pick.selector, "button#save");
        assert_eq!(min_pick.short_selector, "");
        assert_eq!(min_pick.test_id, "");
        assert_eq!(min_pick.role, "");
        assert_eq!(min_pick.accessible_name, "");
        assert!(min_pick.attributes.is_empty());
        assert!(min_pick.ancestors.is_empty());
        assert!(min_pick.stack.is_empty());
        assert_eq!(min_pick.stack_index, 0);
        assert_eq!(min_pick.ancestor_depth, 0);
        assert!(!min_pick.in_shadow_dom);
        assert!(!min_pick.in_iframe);
        assert_eq!(min_pick.rect.width, 0.0);

        // 2. Full rich payload with oversized arrays/strings, out-of-range indices, and unsafe attrs.
        let many_classes: Vec<String> = (0..15)
            .map(|i| format!("cls-{i}-{}", "a".repeat(100)))
            .collect();
        let many_attrs: Vec<serde_json::Value> = vec![
            serde_json::json!({ "name": "onclick", "value": "evil()" }),
            serde_json::json!({ "name": "data-testid", "value": "deploy-btn" }),
            serde_json::json!({ "name": "src", "value": "data:image/png;base64,AAA" }),
            serde_json::json!({ "name": "href", "value": "blob:http://localhost:5173/123" }),
            serde_json::json!({ "name": "aria-label", "value": "d".repeat(300) }),
            serde_json::json!({ "name": "data-slot", "value": "trigger" }),
            serde_json::json!({ "name": "data-state", "value": "open" }),
            serde_json::json!({ "name": "data-component", "value": "Button" }),
            serde_json::json!({ "name": "data-astro-source-file", "value": "src/Btn.astro" }),
            serde_json::json!({ "name": "data-astro-source-loc", "value": "12:4" }),
            serde_json::json!({ "name": "data-source", "value": "Button.svelte:42" }),
            serde_json::json!({ "name": "aria-expanded", "value": "true" }),
            serde_json::json!({ "name": "aria-selected", "value": "false" }),
            serde_json::json!({ "name": "aria-checked", "value": "mixed" }),
            serde_json::json!({ "name": "aria-disabled", "value": "false" }),
            serde_json::json!({ "name": "aria-current", "value": "page" }),
            serde_json::json!({ "name": "aria-controls", "value": "menu-1" }),
            serde_json::json!({ "name": "readonly", "value": "true" }),
            serde_json::json!({ "name": "title", "value": "extra-dropped" }),
        ];
        let many_nodes: Vec<serde_json::Value> = (0..25)
            .map(|i| {
                serde_json::json!({
                    "selector": format!("div.level-{i}"),
                    "short_selector": format!("div.level-{i}"),
                    "tag": "DIV",
                    "id": "",
                    "classes": ["level", "x".repeat(80)],
                    "test_id": "",
                    "role": "region",
                    "text": "t".repeat(200),
                    "rect": { "x": 10.0, "y": 20.0, "width": -5.0, "height": 1e9 },
                    "in_shadow_dom": i % 2 == 1,
                    "shadow_host": "host-a >> host-b",
                    "in_iframe": i == 0,
                    "frame_url": "http://localhost:5173/iframe?token=secret123",
                    "pointer_events_none": i == 1
                })
            })
            .collect();

        let rich = serde_json::json!({
            "selector": "[data-testid=\"deploy-btn\"]",
            "short_selector": "button#deploy.cta",
            "tag": "BUTTON",
            "id": "deploy",
            "classes": many_classes,
            "test_id": "deploy-btn",
            "role": "button",
            "accessible_name": "Deploy now",
            "text": "Deploy now",
            "url": "http://localhost:5173/app",
            "rect": { "x": 100.0, "y": 200.0, "width": 120.0, "height": 40.0 },
            "viewport_width": 1280.0,
            "viewport_height": 800.0,
            "attributes": many_attrs,
            "box_model": {
                "margin": { "top": -8.0, "right": 1e9, "bottom": 0.0, "left": 4.0 },
                "border": { "top": -2.0, "right": 1.0, "bottom": 1.0, "left": 1.0 },
                "padding": { "top": 8.0, "right": 16.0, "bottom": -4.0, "left": 16.0 }
            },
            "styles": {
                "display": "inline-flex",
                "position": "relative",
                "color": "rgb(255, 255, 255)",
                "background_color": "rgb(37, 99, 235)",
                "font_family": "Inter, sans-serif",
                "font_size": "14px",
                "font_weight": "600",
                "line_height": "20px",
                "border_radius": "6px",
                "border": "1px solid rgb(37, 99, 235)",
                "gap": "8px",
                "flex_direction": "row",
                "justify_content": "center",
                "align_items": "center",
                "grid_template_columns": "none",
                "overflow": "hidden",
                "z_index": "1",
                "opacity": "1"
            },
            "html_snippet": format!("<button>{}</button>", "q".repeat(300)),
            "ancestors": many_nodes,
            "stack": many_nodes,
            "stack_index": 99,
            "ancestor_depth": 99,
            "in_shadow_dom": true,
            "shadow_host": "app-shell >> my-card#root",
            "in_iframe": true,
            "frame_url": "http://localhost:5173/frame",
            "scroll_x": 0.0,
            "scroll_y": 120.5,
            "device_pixel_ratio": 42.0,
            "pointer_events_none": true,
            "children": many_nodes,
            "prev_sibling": {
                "selector": "span.prev",
                "short_selector": "span.prev",
                "tag": "SPAN",
                "pointer_events_none": false
            },
            "next_sibling": {
                "selector": "span.next",
                "short_selector": "span.next",
                "tag": "SPAN",
                "pointer_events_none": true
            },
            "interactive_ancestor": {
                "selector": "a.card-link",
                "short_selector": "a.card-link",
                "tag": "A",
                "role": "link"
            },
            "matches": many_nodes
        })
        .to_string();

        let pick = parse_evaluated_element_pick(&rich).unwrap();
        assert_eq!(pick.classes.len(), 8);
        assert!(pick.classes.iter().all(|c| c.chars().count() <= 64));
        assert_eq!(pick.ancestors.len(), 10);
        assert_eq!(pick.stack.len(), 12);
        assert_eq!(pick.children.len(), 12);
        assert_eq!(pick.matches.len(), 20);
        assert_eq!(pick.attributes.len(), 18);
        assert_eq!(pick.stack[0].tag, "div");
        assert_eq!(pick.stack[0].rect.width, 0.0);
        assert_eq!(pick.stack[0].rect.height, MAX_EXTENT);
        assert!(pick.stack[0].in_iframe);
        assert_eq!(
            pick.stack[0].frame_url,
            "http://localhost:5173/iframe?token=[redacted]"
        );
        assert!(pick.stack[1].in_shadow_dom);
        assert_eq!(pick.stack[1].shadow_host, "host-a >> host-b");
        assert!(pick.stack[1].pointer_events_none);
        assert!(pick.pointer_events_none);
        assert_eq!(
            pick.prev_sibling.as_ref().map(|n| n.tag.as_str()),
            Some("span")
        );
        assert_eq!(
            pick.next_sibling.as_ref().map(|n| n.pointer_events_none),
            Some(true)
        );
        assert_eq!(
            pick.interactive_ancestor.as_ref().map(|n| n.role.as_str()),
            Some("link")
        );
        assert_eq!(pick.stack_index, 32);
        assert_eq!(pick.ancestor_depth, 32);
        assert_eq!(pick.box_model.margin.top, -8.0);
        assert_eq!(pick.box_model.margin.right, MAX_EXTENT);
        assert_eq!(pick.box_model.border.top, 0.0);
        assert_eq!(pick.box_model.padding.bottom, 0.0);
        assert_eq!(pick.styles.display, "inline-flex");
        assert!(pick.html_snippet.chars().count() <= 240);
        assert!(pick.in_shadow_dom);
        assert_eq!(pick.shadow_host, "app-shell >> my-card#root");
        assert!(pick.in_iframe);
        assert_eq!(pick.frame_url, "http://localhost:5173/frame");
        assert_eq!(pick.device_pixel_ratio, 16.0);
        // Security checks on attributes: onclick dropped, data:/blob: redacted, aria-label capped.
        assert!(!pick.attributes.iter().any(|a| a.name == "onclick"));
        assert_eq!(
            pick.attributes
                .iter()
                .find(|a| a.name == "src")
                .map(|a| a.value.as_str()),
            Some("[redacted]")
        );
        assert_eq!(
            pick.attributes
                .iter()
                .find(|a| a.name == "href")
                .map(|a| a.value.as_str()),
            Some("[redacted]")
        );
        assert!(
            pick.attributes
                .iter()
                .find(|a| a.name == "aria-label")
                .unwrap()
                .value
                .chars()
                .count()
                <= 160
        );

        // 3. Password & secret/token/cc- input values must never survive parsing even if sent.
        for (attr_name, attr_val) in [
            ("type", "password"),
            ("name", "api_token"),
            ("autocomplete", "cc-number"),
            ("name", "client_secret"),
        ] {
            let pwd = serde_json::json!({
                "tag": "input",
                "text": "super-secret",
                "accessible_name": "super-secret",
                "attributes": [
                    { "name": "value", "value": "hunter2" },
                    { "name": attr_name, "value": attr_val }
                ],
                "viewport_width": 800.0,
                "viewport_height": 600.0
            })
            .to_string();
            let pwd_pick = parse_evaluated_element_pick(&pwd).unwrap();
            assert!(!pwd_pick.attributes.iter().any(|a| a.name == "value"));
            assert_eq!(pwd_pick.text, "");
            assert_eq!(pwd_pick.accessible_name, "");
        }
    }

    #[test]
    fn inspect_point_script_embeds_clamped_and_json_escaped_params() {
        let opts = InspectPointOptions {
            stack_index: 3,
            ancestor_depth: 5,
            selector: Some("div[data-x=\"a\\b\"]</script>".into()),
            query: Some("  @button  ".into()),
            frame_url: Some("http://localhost:5173/frame".into()),
            shadow_host: Some("app-shell >> card".into()),
        };
        let script = inspect_point_script(0.25, 0.75, &opts);
        assert!(script.contains("const reqStackIdx = 3;"));
        assert!(script.contains("const reqAncestorDepth = 5;"));
        assert!(script.contains("0.250000 * vw"));
        assert!(script.contains("0.750000 * vh"));
        assert!(script.contains(r#"const reqSelector = "div[data-x=\"a\\b\"]</script>";"#));
        assert!(script.contains(r#"const reqQuery = "@button";"#));
        assert!(script.contains(r#"const reqFrameUrl = "http://localhost:5173/frame";"#));
        assert!(script.contains(r#"const reqShadowHost = "app-shell >> card";"#));

        let clamped_opts = InspectPointOptions {
            stack_index: 99,
            ancestor_depth: 99,
            selector: Some("   ".into()),
            query: Some("q".repeat(400)),
            frame_url: None,
            shadow_host: Some("h".repeat(400)),
        };
        let clamped = inspect_point_script(f64::NAN, 2.0, &clamped_opts);
        assert!(clamped.contains("const reqStackIdx = 32;"));
        assert!(clamped.contains("const reqAncestorDepth = 32;"));
        assert!(clamped.contains("0.500000 * vw"));
        assert!(clamped.contains("1.000000 * vh"));
        assert!(clamped.contains("const reqSelector = null;"));
        assert!(clamped.contains(&format!("const reqQuery = \"{}\";", "q".repeat(256))));
        assert!(clamped.contains("const reqFrameUrl = null;"));
        assert!(clamped.contains(&format!("const reqShadowHost = \"{}\";", "h".repeat(256))));
        assert!(clamped.contains("MutationObserver"));
        assert!(
            clamped.contains("document.styleSheets")
                || clamped.contains("curFrame.doc.styleSheets")
        );
        assert!(clamped.contains("dom_revision: domRev"));
        assert!(clamped.contains("inline_style: inlineStyle"));
        assert!(clamped.contains("custom_properties: customProperties"));
        assert!(clamped.contains("matched_rules: matchedRules"));
    }

    #[test]
    fn dom_revision_script_and_parser_handle_direct_and_wry_wrapped_values() {
        let script = dom_revision_script();
        assert!(script.contains("__gpDomRev"));
        assert!(script.contains("MutationObserver"));
        assert!(script.contains("scroll"));
        assert!(script.contains("resize"));

        assert_eq!(parse_dom_revision("42"), 42);
        assert_eq!(parse_dom_revision("\"17\""), 17);
        assert_eq!(parse_dom_revision(" 99 \n"), 99);
        assert_eq!(parse_dom_revision("null"), 0);
        assert_eq!(parse_dom_revision("not-a-number"), 0);
    }

    #[test]
    fn parse_evaluated_element_pick_sanitizes_custom_data_attrs_inline_style_vars_and_rules() {
        let mut attrs: Vec<serde_json::Value> = vec![
            serde_json::json!({ "name": "onclick", "value": "alert(1)" }),
            serde_json::json!({ "name": "data-custom-id", "value": "card-42" }),
            serde_json::json!({ "name": "data-bad name", "value": "drop-me" }),
            serde_json::json!({ "name": "data-secret-url", "value": "https://example.com/a?token=supersecret&ok=1" }),
            serde_json::json!({ "name": "data-jwt", "value": "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig" }),
        ];
        for i in 0..40 {
            attrs.push(serde_json::json!({
                "name": format!("data-item-{i}"),
                "value": format!("val-{i}")
            }));
        }
        let mut custom_props: Vec<serde_json::Value> = vec![
            serde_json::json!({ "name": "not-a-var", "value": "ignored" }),
            serde_json::json!({ "name": "--accent", "value": "#3b82f6" }),
            serde_json::json!({ "name": "--accent", "value": "duplicate-ignored" }),
            serde_json::json!({ "name": "--bg-img", "value": "url(data:image/png;base64,AAA)" }),
        ];
        for i in 0..30 {
            custom_props.push(serde_json::json!({
                "name": format!("--token-{i}"),
                "value": format!("{i}px")
            }));
        }
        let many_decls: Vec<serde_json::Value> = (0..25)
            .map(|i| {
                serde_json::json!({
                    "name": format!("prop-{i}"),
                    "value": if i == 0 {
                        "url(data:image/svg+xml;base64,AAAA)".to_owned()
                    } else {
                        format!("val-{i}")
                    }
                })
            })
            .collect();
        let many_rules: Vec<serde_json::Value> = (0..22)
            .map(|i| {
                serde_json::json!({
                    "selector": format!(".rule-{i}"),
                    "source": format!("http://localhost:5173/app.css?api_key=secret{i}"),
                    "declarations": many_decls
                })
            })
            .collect();

        let payload = serde_json::json!({
            "selector": "div.card",
            "tag": "div",
            "url": "http://localhost:5173/",
            "viewport_width": 1200.0,
            "viewport_height": 800.0,
            "dom_revision": 12,
            "attributes": attrs,
            "inline_style": "background: url(data:image/png;base64,SECRET); color: red; --auth: Bearer supersecrettoken123; background-image: url(https://cdn.local/img.png?token=abc123&v=1)",
            "custom_properties": custom_props,
            "matched_rules": many_rules
        })
        .to_string();

        let pick = parse_evaluated_element_pick(&payload).unwrap();
        assert_eq!(pick.dom_revision, 12);
        assert_eq!(pick.attributes.len(), 32);
        assert!(!pick.attributes.iter().any(|a| a.name == "onclick"));
        assert!(!pick.attributes.iter().any(|a| a.name == "data-bad name"));
        assert_eq!(
            pick.attributes
                .iter()
                .find(|a| a.name == "data-custom-id")
                .map(|a| a.value.as_str()),
            Some("card-42")
        );
        assert_eq!(
            pick.attributes
                .iter()
                .find(|a| a.name == "data-secret-url")
                .map(|a| a.value.as_str()),
            Some("https://example.com/a?token=[redacted]&ok=1")
        );
        assert_eq!(
            pick.attributes
                .iter()
                .find(|a| a.name == "data-jwt")
                .map(|a| a.value.as_str()),
            Some("[redacted]")
        );
        assert!(pick.inline_style.contains("url([redacted])"));
        assert!(pick.inline_style.contains("Bearer [redacted]"));
        assert!(pick.inline_style.contains("token=[redacted]"));
        assert!(!pick.inline_style.contains("SECRET"));
        assert!(!pick.inline_style.contains("supersecrettoken123"));
        assert!(!pick.inline_style.contains("abc123"));

        assert_eq!(pick.custom_properties.len(), 24);
        assert!(pick
            .custom_properties
            .iter()
            .all(|p| p.name.starts_with("--")));
        assert_eq!(pick.custom_properties[0].name, "--accent");
        assert_eq!(pick.custom_properties[0].value, "#3b82f6");
        assert_eq!(pick.custom_properties[1].name, "--bg-img");
        assert_eq!(pick.custom_properties[1].value, "url([redacted])");

        assert_eq!(pick.matched_rules.len(), 16);
        assert_eq!(pick.matched_rules[0].declarations.len(), 16);
        assert_eq!(
            pick.matched_rules[0].source,
            "http://localhost:5173/app.css?api_key=[redacted]"
        );
        assert_eq!(
            pick.matched_rules[0].declarations[0].value,
            "url([redacted])"
        );
    }

    #[test]
    fn pane_registry_enforces_per_worktree_and_global_limits_and_cleanup() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo_a = tmp.path().join("repo-a");
        let wt_a = tmp.path().join("repo-a-wt");
        let repo_b = tmp.path().join("repo-b");
        for dir in [&repo_a, &wt_a, &repo_b] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let git_a = repo_a.join(".git");
        let git_a_wt = git_a.join("worktrees").join("wt");
        let git_b = repo_b.join(".git");
        for dir in [&git_a, &git_a_wt, &git_b] {
            std::fs::create_dir_all(dir).unwrap();
        }

        let scope_a_main = PaneScope {
            worktree_root: repo_a.clone(),
            git_dir: git_a.clone(),
            worktree_key: crate::repository_trust::directory_key(&repo_a).unwrap(),
            common_dir_key: crate::repository_trust::directory_key(&git_a).unwrap(),
        };
        let scope_a_wt = PaneScope {
            worktree_root: wt_a.clone(),
            git_dir: git_a_wt.clone(),
            worktree_key: crate::repository_trust::directory_key(&wt_a).unwrap(),
            common_dir_key: crate::repository_trust::directory_key(&git_a).unwrap(),
        };
        let scope_b_main = PaneScope {
            worktree_root: repo_b.clone(),
            git_dir: git_b.clone(),
            worktree_key: crate::repository_trust::directory_key(&repo_b).unwrap(),
            common_dir_key: crate::repository_trust::directory_key(&git_b).unwrap(),
        };

        let mut reg: PaneRegistry<&'static str> = PaneRegistry::new();

        // Fill per-worktree quota on repo A main.
        for i in 0..MAX_PANES_PER_WORKTREE {
            let id = format!("a-main-{i}");
            reg.can_open(&id, &scope_a_main).unwrap();
            reg.insert(id, "wv", scope_a_main.clone());
        }
        assert!(matches!(
            reg.can_open("a-main-0", &scope_a_main),
            Err(BrowserError::AlreadyOpen)
        ));
        assert!(matches!(
            reg.can_open("a-main-overflow", &scope_a_main),
            Err(BrowserError::TooManyForWorktree)
        ));

        // Scope check rejects mismatched worktree key.
        assert!(reg
            .get_scoped("a-main-0", &scope_a_main.worktree_key)
            .is_ok());
        assert!(matches!(
            reg.get_scoped("a-main-0", &scope_a_wt.worktree_key),
            Err(BrowserError::ScopeMismatch)
        ));

        // Fill remaining global quota on repo A linked worktree.
        let remaining = MAX_PANES - reg.len();
        for i in 0..remaining {
            let id = format!("a-wt-{i}");
            reg.can_open(&id, &scope_a_wt).unwrap();
            reg.insert(id, "wv", scope_a_wt.clone());
        }
        assert_eq!(reg.len(), MAX_PANES);
        assert!(matches!(
            reg.can_open("b-overflow", &scope_b_main),
            Err(BrowserError::TooMany)
        ));

        // Remove linked worktree panes only.
        let removed_wt = reg.remove_for_worktree(&scope_a_wt.worktree_key);
        assert_eq!(removed_wt.len(), remaining);
        assert_eq!(reg.len(), MAX_PANES_PER_WORKTREE);

        // Open a pane in repo B, then revoke repo A and verify only repo A panes close.
        reg.can_open("b-main-0", &scope_b_main).unwrap();
        reg.insert("b-main-0".into(), "wv", scope_b_main.clone());
        let removed_repo_a = reg.remove_for_repository(&scope_a_main.common_dir_key);
        assert_eq!(removed_repo_a.len(), MAX_PANES_PER_WORKTREE);
        assert_eq!(reg.len(), 1);
        assert!(reg.contains_key("b-main-0"));
    }
}
