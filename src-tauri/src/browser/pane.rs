//! macOS hosting of browser panes: raw wry child webviews over the main
//! window's content, keyed by session id and owned by the main thread. See the
//! module docs in `browser/mod.rs` for why they are raw wry.

use super::proxy::LoopbackProxy;
use super::{
    cap, policy, Bounds, BrowserError, BrowserPaneInfo, EventSink, PageEvent, PaneEvent,
    PaneRegistry, PaneScope, MAX_PANES, MAX_TITLE_CHARS, MAX_URL_CHARS,
};
use crate::repository_trust::DirectoryKey;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::MainThreadMarker;
use objc2_foundation::NSString;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};
use wry::dpi::{LogicalPosition, LogicalSize};
use wry::{
    NewWindowResponse, PageLoadEvent, ProxyConfig, ProxyEndpoint, Rect, WebView, WebViewBuilder,
    WebViewBuilderExtDarwin,
};

#[link(name = "Foundation", kind = "framework")]
extern "C" {
    static NSDefaultRunLoopMode: &'static NSString;
}

/// Bounded wait for `WKContentRuleListStore` compilation on the main run loop.
/// Kept well below `desktop::MAIN_THREAD_WAIT` (10 s) so a slow cold compile
/// leaves ample headroom for webview creation, rule attachment, and initial
/// navigation without outliving the IPC caller's timeout.
const CONTENT_RULE_COMPILE_TIMEOUT: Duration = Duration::from_secs(5);

/// Mutable page metadata updated by native delegate callbacks without
/// re-borrowing the thread-local `PANES` `RefCell`.
struct PaneMeta {
    url: String,
    title: String,
}

/// The native handle stored in the worktree-scoped [`PaneRegistry`]: the
/// webview plus the page metadata MCP read tools list.
struct PaneHandle {
    webview: WebView,
    /// Canonical worktree root (`find_git_root` + canonicalize) that owns this
    /// pane, when known. Panes without an owner are never exposed to MCP reads.
    repo_path: Option<String>,
    meta: Arc<Mutex<PaneMeta>>,
    /// This pane's loopback-only egress proxy (macOS 14+); dropping the handle
    /// on close stops it.
    _proxy: Option<LoopbackProxy>,
}

thread_local! {
    // AppKit views are main-thread only and `WebView` is neither `Send` nor
    // `Sync`, so the panes live in the main thread's own worktree-scoped
    // registry and every entry point checks it is running there.
    static PANES: RefCell<PaneRegistry<PaneHandle>> = RefCell::new(PaneRegistry::new());
    // Compiled loopback-only `WKContentRuleList`, cached on the main thread
    // after the first successful compilation so subsequent panes attach with
    // zero compilation overhead. Failures are never cached.
    static LOOPBACK_CONTENT_RULE_LIST: RefCell<Option<Retained<AnyObject>>> =
        const { RefCell::new(None) };
    // Monotonic counter incremented by `close_all()` so any in-flight `open()`
    // that was pumping the main run loop during compilation aborts instead of
    // inserting a pane after session teardown.
    static CLOSE_ALL_GENERATION: Cell<u64> = const { Cell::new(0) };
    static NEXT_OPEN_TOKEN: Cell<u64> = const { Cell::new(1) };
    // In-flight pane opens currently compiling content rules on the main run
    // loop, keyed by pane id -> open token.
    static PENDING_OPENS: RefCell<HashMap<String, u64>> = RefCell::new(HashMap::new());
}

/// `WKWebsiteDataStore.proxyConfigurations` requires macOS 14.0 or newer
/// (`framework/wry/src/wkwebview/mod.rs`). Checking at runtime prevents an
/// Objective-C KVC exception on macOS 13.
fn macos_supports_proxy_config() -> bool {
    let version = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
    version.majorVersion >= 14
}

fn main_thread() -> Result<MainThreadMarker, BrowserError> {
    MainThreadMarker::new().ok_or(BrowserError::NotMainThread)
}

fn rect(bounds: Bounds) -> Rect {
    Rect {
        position: LogicalPosition::new(bounds.x, bounds.y).into(),
        size: LogicalSize::new(bounds.width.max(0.0), bounds.height.max(0.0)).into(),
    }
}

/// Compiles `encoded_rules` into a `WKContentRuleList` via
/// `WKContentRuleListStore.defaultStore` on the macOS main thread.
///
/// Pumps the main `NSRunLoop` in `NSDefaultRunLoopMode` until WebKit delivers
/// the completion handler or [`CONTENT_RULE_COMPILE_TIMEOUT`] elapses. Fails
/// closed with [`BrowserError::Native`] on any compilation, runtime, or
/// timeout error.
fn compile_content_rule_list(
    identifier: &str,
    encoded_rules: &str,
) -> Result<Retained<AnyObject>, BrowserError> {
    use block2::RcBlock;
    use objc2::exception::catch;
    use objc2::runtime::AnyClass;
    use objc2::{class, msg_send};
    use objc2_foundation::NSError;
    use std::panic::AssertUnwindSafe;

    let store_cls = AnyClass::get(c"WKContentRuleListStore")
        .ok_or_else(|| BrowserError::Native("WKContentRuleListStore is unavailable".into()))?;

    let outcome: Rc<RefCell<Option<Result<Retained<AnyObject>, String>>>> =
        Rc::new(RefCell::new(None));
    let outcome_cb = Rc::clone(&outcome);
    let block = RcBlock::new(move |rule_list: *mut AnyObject, error: *mut NSError| {
        let parsed = catch(AssertUnwindSafe(
            || -> Result<Retained<AnyObject>, String> {
                if !error.is_null() {
                    let desc = unsafe { (&*error).localizedDescription() }.to_string();
                    return Err(format!("content rule list compilation failed: {desc}"));
                }
                // SAFETY: `rule_list` is a borrowed `WKContentRuleList*` delivered by WebKit on
                // the main thread; `Retained::retain` increments its retain count so we own a
                // reference past the completion handler's lifetime.
                unsafe { Retained::retain(rule_list) }
                    .ok_or_else(|| "content rule list compilation returned null".to_owned())
            },
        ));
        let result = match parsed {
            Ok(res) => res,
            Err(Some(exc)) => Err(format!(
                "Objective-C exception handling compiled content rule list: {exc:?}"
            )),
            Err(None) => {
                Err("Unknown Objective-C exception handling compiled content rule list".to_owned())
            }
        };
        *outcome_cb.borrow_mut() = Some(result);
    });

    let id_ns = NSString::from_str(identifier);
    let rules_ns = NSString::from_str(encoded_rules);
    let dispatched = catch(AssertUnwindSafe(|| unsafe {
        let store: *mut AnyObject = msg_send![store_cls, defaultStore];
        if store.is_null() {
            return Err("WKContentRuleListStore.defaultStore returned null".to_owned());
        }
        let _: () = msg_send![
            &*store,
            compileContentRuleListForIdentifier: &*id_ns,
            encodedContentRuleList: &*rules_ns,
            completionHandler: &*block
        ];
        Ok(())
    }));
    match dispatched {
        Ok(Ok(())) => {}
        Ok(Err(why)) => return Err(BrowserError::Native(why)),
        Err(Some(exc)) => {
            return Err(BrowserError::Native(format!(
                "Objective-C exception compiling content rule list: {exc:?}"
            )));
        }
        Err(None) => {
            return Err(BrowserError::Native(
                "Unknown Objective-C exception compiling content rule list".into(),
            ));
        }
    }

    let deadline = Instant::now() + CONTENT_RULE_COMPILE_TIMEOUT;
    loop {
        if let Some(result) = outcome.borrow_mut().take() {
            return result.map_err(BrowserError::Native);
        }
        if Instant::now() >= deadline {
            return Err(BrowserError::Native(
                "timed out compiling WebKit content rule list".into(),
            ));
        }
        let ran = catch(AssertUnwindSafe(|| unsafe {
            let run_loop: *mut AnyObject = msg_send![class!(NSRunLoop), mainRunLoop];
            if run_loop.is_null() {
                return false;
            }
            let limit_date: Option<Retained<AnyObject>> =
                msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: 0.01_f64];
            let Some(limit_date) = limit_date else {
                return false;
            };
            let progressed: bool = msg_send![
                &*run_loop,
                runMode: NSDefaultRunLoopMode,
                beforeDate: &*limit_date
            ];
            progressed
        }));
        match ran {
            Ok(true) => {}
            Ok(false) => std::thread::sleep(Duration::from_millis(1)),
            Err(Some(exc)) => {
                return Err(BrowserError::Native(format!(
                    "Objective-C exception waiting for content rule list: {exc:?}"
                )));
            }
            Err(None) => {
                return Err(BrowserError::Native(
                    "Unknown Objective-C exception waiting for content rule list".into(),
                ));
            }
        }
    }
}

/// Returns the cached loopback-only `WKContentRuleList`, compiling it on first
/// use. Must be called on the macOS main thread without holding `PANES`
/// borrowed (since compilation pumps the main run loop).
fn loopback_content_rule_list() -> Result<Retained<AnyObject>, BrowserError> {
    if let Some(cached) = LOOPBACK_CONTENT_RULE_LIST.with(|slot| slot.borrow().clone()) {
        return Ok(cached);
    }
    let rules_json = policy::content_rule_list_json();
    let compiled = compile_content_rule_list(policy::CONTENT_RULE_LIST_ID, &rules_json)?;
    LOOPBACK_CONTENT_RULE_LIST.with(|slot| {
        *slot.borrow_mut() = Some(compiled.clone());
    });
    Ok(compiled)
}

/// Attaches a compiled `WKContentRuleList` to `webview`'s own
/// `WKUserContentController` (never the main Waylode Tauri webview).
fn attach_content_rule_list(webview: &WebView, rule_list: &AnyObject) -> Result<(), BrowserError> {
    use objc2::exception::catch;
    use objc2::msg_send;
    use std::panic::AssertUnwindSafe;
    use wry::WebViewExtMacOS as _;

    let manager = webview.manager();
    let raw_manager = Retained::as_ptr(&manager) as *mut AnyObject;
    if raw_manager.is_null() {
        return Err(BrowserError::Native(
            "webview userContentController handle is null".into(),
        ));
    }
    let attached = catch(AssertUnwindSafe(|| unsafe {
        let _: () = msg_send![&*raw_manager, addContentRuleList: rule_list];
    }));
    match attached {
        Ok(()) => Ok(()),
        Err(Some(exc)) => Err(BrowserError::Native(format!(
            "Objective-C exception attaching content rule list: {exc:?}"
        ))),
        Err(None) => Err(BrowserError::Native(
            "Unknown Objective-C exception attaching content rule list".into(),
        )),
    }
}

/// A pane's webview configuration. Deliberately absent: an IPC handler, any
/// custom scheme, and any initialization script (see the module docs). The
/// page-load and title handlers are native delegate callbacks; they put
/// nothing into the page. Also deliberately absent: `.with_url(...)`, so the
/// caller attaches the compiled `WKContentRuleList` to the pane's
/// `WKUserContentController` before loading the initial URL.
fn builder(
    id: &str,
    bounds: Bounds,
    meta: Arc<Mutex<PaneMeta>>,
    sink: Option<EventSink>,
    proxy_port: Option<u16>,
) -> WebViewBuilder<'static> {
    let report = move |event: PageEvent, id: &str| {
        if let Some(sink) = &sink {
            sink(PaneEvent {
                id: id.to_owned(),
                event,
            });
        }
    };
    let report = Arc::new(report);
    let (on_nav, nav_id) = (report.clone(), id.to_owned());
    let (on_load, load_id) = (report.clone(), id.to_owned());
    let (on_title, title_id) = (report.clone(), id.to_owned());
    let (on_terminate, terminate_id) = (report, id.to_owned());
    let load_meta = meta.clone();
    let title_meta = meta;
    let mut wb = WebViewBuilder::new()
        .with_bounds(rect(bounds))
        // A non-persistent WKWebsiteDataStore: nothing shared with GitPulse's
        // own webview or with another pane, nothing written to disk.
        .with_incognito(true)
        .with_devtools(cfg!(debug_assertions))
        // Asked for every frame's navigations, so a remote iframe is refused;
        // the refusal is reported, since it is otherwise silent.
        .with_navigation_handler(move |url| {
            let allowed = policy::allows_navigation(&url);
            if !allowed {
                on_nav(
                    PageEvent::Refused {
                        url: cap(&url, MAX_URL_CHARS),
                    },
                    &nav_id,
                );
            }
            allowed
        })
        .with_on_page_load_handler(move |event, url| {
            let url = cap(&url, MAX_URL_CHARS);
            load_meta
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .url
                .clone_from(&url);
            let event = match event {
                PageLoadEvent::Started => PageEvent::Loading { url },
                PageLoadEvent::Finished => PageEvent::Loaded { url },
            };
            on_load(event, &load_id);
        })
        .with_document_title_changed_handler(move |title| {
            let title = cap(&title, MAX_TITLE_CHARS);
            title_meta
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .title
                .clone_from(&title);
            on_title(PageEvent::Title { title }, &title_id);
        })
        .with_on_web_content_process_terminate_handler(move || {
            on_terminate(PageEvent::Terminated, &terminate_id);
        })
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny);
    if let Some(port) = proxy_port {
        wb = wb.with_proxy_config(ProxyConfig::Http(ProxyEndpoint {
            host: "127.0.0.1".to_owned(),
            port: port.to_string(),
        }));
    }
    // No download handler: wry cancels a navigation that asks to download
    // when none is installed (`wkwebview/navigation.rs`).
    wb
}

struct PendingOpenGuard {
    id: String,
    token: u64,
}

impl Drop for PendingOpenGuard {
    fn drop(&mut self) {
        PENDING_OPENS.with(|pending| {
            let mut pending = pending.borrow_mut();
            if pending.get(&self.id).copied() == Some(self.token) {
                pending.remove(&self.id);
            }
        });
    }
}

fn reserve_pending_open(
    id: &str,
    scope: &PaneScope,
) -> Result<(PendingOpenGuard, u64), BrowserError> {
    let start_gen = CLOSE_ALL_GENERATION.with(Cell::get);
    let token = NEXT_OPEN_TOKEN.with(|next| {
        let current = next.get();
        next.set(current.wrapping_add(1).max(1));
        current
    });
    PANES.with(|panes| {
        let panes = panes.borrow();
        PENDING_OPENS.with(|pending| {
            let mut pending = pending.borrow_mut();
            if pending.contains_key(id) {
                return Err(BrowserError::AlreadyOpen);
            }
            panes.can_open(id, scope)?;
            if panes.len() + pending.len() >= MAX_PANES {
                return Err(BrowserError::TooMany);
            }
            pending.insert(id.to_owned(), token);
            Ok(())
        })
    })?;
    Ok((
        PendingOpenGuard {
            id: id.to_owned(),
            token,
        },
        start_gen,
    ))
}

fn check_open_capacity(id: &str, scope: &PaneScope) -> Result<(), BrowserError> {
    PANES.with(|panes| panes.borrow().can_open(id, scope))
}

#[allow(clippy::too_many_arguments)]
fn open_with_compiled_rules(
    window: &tauri::WebviewWindow,
    id: &str,
    url: &str,
    bounds: Bounds,
    scope: PaneScope,
    repo_path: Option<String>,
    sink: Option<EventSink>,
    compile_rules: impl FnOnce() -> Result<Retained<AnyObject>, BrowserError>,
) -> Result<(), BrowserError> {
    main_thread()?;
    let url = policy::check_loopback(url).map_err(BrowserError::Refused)?;
    let initial_url = cap(url.as_str(), MAX_URL_CHARS);
    let (pending_guard, start_gen) = reserve_pending_open(id, &scope)?;

    // Compile the `WKContentRuleList` before building the webview (without
    // holding `PANES` borrowed while pumping the main run loop). Fails closed
    // with `BrowserError::Native` if compilation fails.
    let rule_list = compile_rules()?;

    // Abort if `close_all()` or `close(id)` ran while the main run loop was
    // pumping during compilation so a pane never survives session teardown.
    let still_pending = CLOSE_ALL_GENERATION.with(Cell::get) == start_gen
        && PENDING_OPENS.with(|pending| {
            pending.borrow().get(&pending_guard.id).copied() == Some(pending_guard.token)
        });
    if !still_pending {
        return Err(BrowserError::Native(
            "pane open cancelled because the session was closed during content rule compilation"
                .into(),
        ));
    }

    // Re-check capacity after run-loop pumping in case another main-thread
    // open raced while compiling.
    check_open_capacity(id, &scope)?;

    let meta = Arc::new(Mutex::new(PaneMeta {
        url: initial_url,
        title: String::new(),
    }));

    // tao's window handle is the window's *current* content view, read on
    // every call (`tao/src/platform_impl/macos/window.rs`, `ns_view`), so
    // the pane lands beside Tauri's webview even after wry has replaced the
    // content view with its own parent view.
    let proxy = if macos_supports_proxy_config() {
        Some(
            LoopbackProxy::start(id.to_owned(), sink.clone()).map_err(|e| {
                BrowserError::Native(format!("could not start loopback egress proxy: {e}"))
            })?,
        )
    } else {
        static WARN_ONCE: Once = Once::new();
        WARN_ONCE.call_once(|| {
            log::warn!(
                target: "browser",
                "macOS 14.0+ is required for WKWebsiteDataStore.proxyConfigurations; \
                 subresource egress proxy is disabled on this OS version"
            );
        });
        None
    };
    let proxy_port = proxy.as_ref().map(LoopbackProxy::port);

    let webview = builder(id, bounds, meta.clone(), sink, proxy_port)
        .build_as_child(window)
        .map_err(|e| BrowserError::Native(format!("could not build the webview: {e}")))?;

    // Attach the loopback content rule list before the initial URL loads.
    attach_content_rule_list(&webview, &rule_list)?;

    webview
        .load_url(url.as_str())
        .map_err(|e| BrowserError::Native(format!("could not load initial url: {e}")))?;

    {
        use wry::WebViewExtMacOS as _;
        let raw = Retained::as_ptr(&webview.webview()) as *mut std::ffi::c_void;
        // SAFETY: `webview.webview()` is a live `WKWebView` on the AppKit main thread.
        let _ = unsafe { crate::desktop::webview_perf::unlock_wkwebview_120hz(raw) };
    }
    PANES.with(|panes| {
        panes.borrow_mut().insert(
            id.to_owned(),
            PaneHandle {
                webview,
                repo_path,
                meta,
                _proxy: proxy,
            },
            scope,
        );
    });
    drop(pending_guard);
    Ok(())
}

/// Opens pane `id` on `window` at `bounds`, showing `url`, bound to verified
/// worktree `scope` and reporting its page to `sink`. Main thread only.
pub fn open(
    window: &tauri::WebviewWindow,
    id: &str,
    url: &str,
    bounds: Bounds,
    scope: PaneScope,
    sink: Option<EventSink>,
) -> Result<(), BrowserError> {
    open_for_repo(window, id, url, bounds, scope, None, sink)
}

/// Opens pane `id` on `window` at `bounds`, showing `url`, bound to verified
/// worktree `scope` and recording its canonical owning worktree `repo_path` so
/// MCP read tools can filter panes by worktree ownership. Main thread only.
pub fn open_for_repo(
    window: &tauri::WebviewWindow,
    id: &str,
    url: &str,
    bounds: Bounds,
    scope: PaneScope,
    repo_path: Option<String>,
    sink: Option<EventSink>,
) -> Result<(), BrowserError> {
    open_with_compiled_rules(
        window,
        id,
        url,
        bounds,
        scope,
        repo_path,
        sink,
        loopback_content_rule_list,
    )
}

/// Integration-test helper that attempts to compile a hardcoded malformed
/// `WKContentRuleList` payload, verifying fail-closed `BrowserError::Native`
/// behavior without allowing callers to supply arbitrary permissive rules.
/// Main thread only.
#[doc(hidden)]
pub fn open_with_malformed_content_rules(
    window: &tauri::WebviewWindow,
    id: &str,
    url: &str,
    bounds: Bounds,
    scope: PaneScope,
) -> Result<(), BrowserError> {
    open_with_compiled_rules(window, id, url, bounds, scope, None, None, || {
        let _ = compile_content_rule_list(
            "com.waylode.browser.malformed-rules-probe",
            "not-valid-content-rule-json",
        )?;
        Err(BrowserError::Native(
            "malformed content rule list unexpectedly compiled".into(),
        ))
    })
}

/// Runs `f` with pane `id`'s webview. Main thread only.
pub fn with_webview<T>(id: &str, f: impl FnOnce(&WebView) -> T) -> Result<T, BrowserError> {
    main_thread()?;
    PANES.with(|panes| {
        panes
            .borrow()
            .get(id)
            .map(|entry| f(&entry.handle.webview))
            .ok_or(BrowserError::NotOpen)
    })
}

/// Runs `f` with pane `id`'s webview only if the pane is bound to `worktree_key`.
/// Main thread only.
pub(crate) fn with_scoped_webview<T>(
    id: &str,
    worktree_key: &DirectoryKey,
    f: impl FnOnce(&WebView) -> T,
) -> Result<T, BrowserError> {
    main_thread()?;
    PANES.with(|panes| {
        panes
            .borrow()
            .get_scoped(id, worktree_key)
            .map(|entry| f(&entry.handle.webview))
    })
}

/// Returns the verified worktree scope bound to pane `id`. Main thread only.
pub fn pane_scope(id: &str) -> Result<PaneScope, BrowserError> {
    main_thread()?;
    PANES.with(|panes| {
        panes
            .borrow()
            .get(id)
            .map(|entry| entry.scope.clone())
            .ok_or(BrowserError::NotOpen)
    })
}

/// Lists all open browser panes owned by canonical worktree `repo_path`, sorted
/// by `pane_id`. Main thread only.
pub fn list_panes_for_repo(repo_path: &str) -> Result<Vec<BrowserPaneInfo>, BrowserError> {
    main_thread()?;
    let mut out = PANES.with(|panes| {
        panes
            .borrow()
            .iter()
            .filter(|(_, entry)| entry.handle.repo_path.as_deref() == Some(repo_path))
            .map(|(pane_id, entry)| {
                let meta = entry
                    .handle
                    .meta
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                BrowserPaneInfo {
                    pane_id: pane_id.clone(),
                    url: meta.url.clone(),
                    title: meta.title.clone(),
                    repo_path: repo_path.to_owned(),
                }
            })
            .collect::<Vec<_>>()
    });
    out.sort_by(|a, b| a.pane_id.cmp(&b.pane_id));
    Ok(out)
}

/// Verifies that pane `id` is open and owned by canonical worktree `repo_path`.
/// Returns a uniform [`BrowserError::NotOpen`] whether the pane is absent or
/// belongs to a different worktree, preventing cross-worktree existence leaks.
/// Main thread only.
pub fn pane_owned_by(id: &str, repo_path: &str) -> Result<(), BrowserError> {
    main_thread()?;
    PANES.with(|panes| match panes.borrow().get(id) {
        Some(entry) if entry.handle.repo_path.as_deref() == Some(repo_path) => Ok(()),
        _ => Err(BrowserError::NotOpen),
    })
}

/// Updates the cached URL for pane `id` after a programmatic navigation.
/// Main thread only.
pub fn update_url(id: &str, url: &str) {
    if main_thread().is_err() {
        return;
    }
    let capped = cap(url, MAX_URL_CHARS);
    PANES.with(|panes| {
        if let Some(entry) = panes.borrow().get(id) {
            entry
                .handle
                .meta
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .url = capped;
        }
    });
}

pub fn is_open(id: &str) -> bool {
    main_thread().is_ok() && PANES.with(|panes| panes.borrow().contains_key(id))
}

/// How many panes are open; 0 off the main thread, which cannot see them.
pub fn open_count() -> usize {
    if main_thread().is_err() {
        return 0;
    }
    PANES.with(|panes| panes.borrow().len())
}

/// Moves or resizes pane `id`. Main thread only.
pub fn set_bounds(id: &str, bounds: Bounds) -> Result<(), BrowserError> {
    with_webview(id, |webview| webview.set_bounds(rect(bounds)))?
        .map_err(|e| BrowserError::Native(format!("could not move the webview: {e}")))
}

/// Shows or hides pane `id` without unloading its page. Main thread only.
pub fn set_visible(id: &str, visible: bool) -> Result<(), BrowserError> {
    with_webview(id, |webview| webview.set_visible(visible))?
        .map_err(|e| BrowserError::Native(format!("could not show or hide the webview: {e}")))
}

/// Removes pane `id` from the window. Main thread only.
pub fn close(id: &str) -> Result<(), BrowserError> {
    main_thread()?;
    PENDING_OPENS.with(|pending| {
        pending.borrow_mut().remove(id);
    });
    // Taken out of the map before it is dropped, so nothing the drop runs can
    // find the map borrowed.
    let entry = PANES.with(|panes| panes.borrow_mut().remove(id));
    match entry {
        Some(entry) => {
            drop(entry);
            Ok(())
        }
        None => Err(BrowserError::NotOpen),
    }
}

/// Removes every pane; returns how many there were. Main thread only.
pub fn close_all() -> Result<usize, BrowserError> {
    main_thread()?;
    CLOSE_ALL_GENERATION.with(|generation| generation.set(generation.get().wrapping_add(1)));
    PENDING_OPENS.with(|pending| pending.borrow_mut().clear());
    let entries = PANES.with(|panes| panes.borrow_mut().remove_all());
    let count = entries.len();
    drop(entries);
    Ok(count)
}

/// Closes every pane bound to the repository identified by `common_dir_key`,
/// returning the closed `(id, scope)` pairs. Main thread only.
pub(crate) fn close_for_repository(
    common_dir_key: &DirectoryKey,
) -> Result<Vec<(String, PaneScope)>, BrowserError> {
    main_thread()?;
    let removed = PANES.with(|panes| panes.borrow_mut().remove_for_repository(common_dir_key));
    let summary: Vec<(String, PaneScope)> = removed
        .iter()
        .map(|(id, entry)| (id.clone(), entry.scope.clone()))
        .collect();
    drop(removed);
    Ok(summary)
}

/// Closes every pane bound to the worktree identified by `worktree_key`,
/// returning the closed `(id, scope)` pairs. Main thread only.
pub(crate) fn close_for_worktree(
    worktree_key: &DirectoryKey,
) -> Result<Vec<(String, PaneScope)>, BrowserError> {
    main_thread()?;
    let removed = PANES.with(|panes| panes.borrow_mut().remove_for_worktree(worktree_key));
    let summary: Vec<(String, PaneScope)> = removed
        .iter()
        .map(|(id, entry)| (id.clone(), entry.scope.clone()))
        .collect();
    drop(removed);
    Ok(summary)
}

/// Captures a PNG screenshot of pane `id`'s current rendered viewport via
/// `-[WKWebView takeSnapshotWithConfiguration:completionHandler:]`, without
/// injecting any script or touching the page's execution context.
///
/// Main thread only; `done` is invoked asynchronously on the AppKit run loop
/// once WebKit finishes compositing the snapshot.
pub(crate) fn snapshot_png(
    id: &str,
    worktree_key: &DirectoryKey,
    done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>,
) -> Result<(), BrowserError> {
    use block2::RcBlock;
    use objc2::exception::catch;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSError;
    use std::panic::AssertUnwindSafe;
    use std::sync::Mutex;
    use wry::WebViewExtMacOS as _;

    /// `NSBitmapImageFileTypePNG` (`AppKit/NSBitmapImageRep.h`).
    const NS_BITMAP_IMAGE_FILE_TYPE_PNG: usize = 4;

    let raw_webview = with_scoped_webview(id, worktree_key, |webview| {
        objc2::rc::Retained::as_ptr(&webview.webview()) as *mut AnyObject
    })?;
    if raw_webview.is_null() {
        return Err(BrowserError::Native("webview handle is null".into()));
    }

    let slot = Mutex::new(Some(done));
    let block = RcBlock::new(move |image: *mut AnyObject, error: *mut NSError| {
        let Some(deliver) = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        else {
            return;
        };
        let encoded = catch(AssertUnwindSafe(|| -> Result<Vec<u8>, String> {
            if !error.is_null() {
                let desc = unsafe { (&*error).localizedDescription() }.to_string();
                return Err(format!("snapshot failed: {desc}"));
            }
            if image.is_null() {
                return Err("snapshot returned no image".into());
            }
            unsafe {
                let tiff: *mut AnyObject = msg_send![&*image, TIFFRepresentation];
                if tiff.is_null() {
                    return Err("could not encode snapshot TIFF".into());
                }
                let rep: *mut AnyObject =
                    msg_send![class!(NSBitmapImageRep), imageRepWithData: &*tiff];
                if rep.is_null() {
                    return Err("could not decode snapshot bitmap".into());
                }
                let empty_props: Retained<AnyObject> = msg_send![class!(NSDictionary), new];
                let png_data: *mut AnyObject = msg_send![
                    &*rep,
                    representationUsingType: NS_BITMAP_IMAGE_FILE_TYPE_PNG,
                    properties: &*empty_props
                ];
                if png_data.is_null() {
                    return Err("could not encode snapshot PNG".into());
                }
                let len: usize = msg_send![&*png_data, length];
                let ptr: *const u8 = msg_send![&*png_data, bytes];
                if len == 0 || ptr.is_null() {
                    return Err("snapshot PNG is empty".into());
                }
                Ok(std::slice::from_raw_parts(ptr, len).to_vec())
            }
        }));
        let outcome = match encoded {
            Ok(res) => res,
            Err(Some(exc)) => Err(format!("Objective-C exception encoding snapshot: {exc:?}")),
            Err(None) => Err("Unknown Objective-C exception encoding snapshot".into()),
        };
        deliver(outcome);
    });

    let dispatched = catch(AssertUnwindSafe(|| unsafe {
        let null_cfg: *const AnyObject = std::ptr::null();
        let _: () = msg_send![
            &*raw_webview,
            takeSnapshotWithConfiguration: null_cfg,
            completionHandler: &*block
        ];
    }));
    match dispatched {
        Ok(()) => Ok(()),
        Err(Some(exc)) => Err(BrowserError::Native(format!(
            "Objective-C exception taking snapshot: {exc:?}"
        ))),
        Err(None) => Err(BrowserError::Native(
            "Unknown Objective-C exception taking snapshot".into(),
        )),
    }
}

/// Evaluates a bounded one-shot JavaScript IIFE inside
/// `WKContentWorld.defaultClientWorld` (an isolated client JS world that neither
/// installs a `WKUserScript` nor exposes `window.ipc` / page globals), falling
/// back to `wry::WebView::evaluate_script_with_callback` if `WKContentWorld` is
/// unavailable.
///
/// Main thread only.
fn eval_client_world(
    id: &str,
    worktree_key: &DirectoryKey,
    script: String,
    action: &'static str,
    empty_err: &'static str,
    done: Box<dyn FnOnce(Result<String, String>) + Send>,
) -> Result<(), BrowserError> {
    use block2::RcBlock;
    use objc2::exception::catch;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{class, msg_send};
    use objc2_foundation::{NSError, NSString};
    use std::ffi::CStr;
    use std::panic::AssertUnwindSafe;
    use std::sync::Mutex;
    use wry::WebViewExtMacOS as _;

    if let Some(world_cls) = AnyClass::get(c"WKContentWorld") {
        let raw_webview = with_scoped_webview(id, worktree_key, |webview| {
            objc2::rc::Retained::as_ptr(&webview.webview()) as *mut AnyObject
        })?;
        if raw_webview.is_null() {
            return Err(BrowserError::Native("webview handle is null".into()));
        }

        let slot = Mutex::new(Some(done));
        let block = RcBlock::new(move |result: *mut AnyObject, error: *mut NSError| {
            let Some(deliver) = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            else {
                return;
            };
            let parsed = catch(AssertUnwindSafe(|| -> Result<String, String> {
                if !error.is_null() {
                    let desc = unsafe { (&*error).localizedDescription() }.to_string();
                    return Err(format!("{action} failed: {desc}"));
                }
                if result.is_null() {
                    return Err(empty_err.into());
                }
                unsafe {
                    let is_str: bool = msg_send![&*result, isKindOfClass: class!(NSString)];
                    if !is_str {
                        return Err(empty_err.into());
                    }
                    let utf8: *const std::ffi::c_char = msg_send![&*result, UTF8String];
                    if utf8.is_null() {
                        return Err(format!("{action} returned invalid UTF-8"));
                    }
                    Ok(CStr::from_ptr(utf8).to_string_lossy().into_owned())
                }
            }));
            let outcome = match parsed {
                Ok(res) => res,
                Err(Some(exc)) => Err(format!(
                    "Objective-C exception reading {action} result: {exc:?}"
                )),
                Err(None) => Err(format!(
                    "Unknown Objective-C exception reading {action} result"
                )),
            };
            deliver(outcome);
        });

        let js_ns = NSString::from_str(&script);
        let dispatched = catch(AssertUnwindSafe(|| unsafe {
            let client_world: *mut AnyObject = msg_send![world_cls, defaultClientWorld];
            if client_world.is_null() {
                return Err("WKContentWorld.defaultClientWorld returned null".to_owned());
            }
            let null_frame: *const AnyObject = std::ptr::null();
            let _: () = msg_send![
                &*raw_webview,
                evaluateJavaScript: &*js_ns,
                inFrame: null_frame,
                inContentWorld: &*client_world,
                completionHandler: &*block
            ];
            Ok(())
        }));
        return match dispatched {
            Ok(Ok(())) => Ok(()),
            Ok(Err(why)) => Err(BrowserError::Native(why)),
            Err(Some(exc)) => Err(BrowserError::Native(format!(
                "Objective-C exception during {action}: {exc:?}"
            ))),
            Err(None) => Err(BrowserError::Native(format!(
                "Unknown Objective-C exception during {action}"
            ))),
        };
    }

    let slot = Mutex::new(Some(done));
    with_scoped_webview(id, worktree_key, |webview| {
        webview.evaluate_script_with_callback(&script, move |raw| {
            if let Some(deliver) = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                deliver(Ok(raw));
            }
        })
    })?
    .map_err(|e| BrowserError::Native(format!("could not run {action}: {e}")))
}

/// Evaluates [`super::inspect_point_script`] at normalized coordinates `(norm_x, norm_y)`
/// inside `WKContentWorld.defaultClientWorld`.
///
/// Main thread only.
pub(crate) fn inspect_point(
    id: &str,
    worktree_key: &DirectoryKey,
    norm_x: f64,
    norm_y: f64,
    options: &super::InspectPointOptions,
    done: Box<dyn FnOnce(Result<String, String>) + Send>,
) -> Result<(), BrowserError> {
    let script = super::inspect_point_script(norm_x, norm_y, options);
    eval_client_world(
        id,
        worktree_key,
        script,
        "element inspection",
        "no DOM element found at the selected point",
        done,
    )
}

/// Evaluates [`super::apply_edit_batch_script`] inside
/// `WKContentWorld.defaultClientWorld` to apply staged DOM edits cleanly.
///
/// Main thread only.
pub(crate) fn apply_edit_batch(
    id: &str,
    worktree_key: &DirectoryKey,
    edits: &[super::BrowserDomEdit],
    done: Box<dyn FnOnce(Result<String, String>) + Send>,
) -> Result<(), BrowserError> {
    let script = super::apply_edit_batch_script(edits);
    eval_client_world(
        id,
        worktree_key,
        script,
        "staged DOM edit",
        "staged DOM edit returned no result",
        done,
    )
}

/// Evaluates [`super::reset_edits_script`] inside
/// `WKContentWorld.defaultClientWorld` to restore all previously staged DOM
/// edits back to their original baselines.
///
/// Main thread only.
pub(crate) fn reset_edits(
    id: &str,
    worktree_key: &DirectoryKey,
    done: Box<dyn FnOnce(Result<String, String>) + Send>,
) -> Result<(), BrowserError> {
    let script = super::reset_edits_script();
    eval_client_world(
        id,
        worktree_key,
        script,
        "staged DOM reset",
        "staged DOM reset returned no result",
        done,
    )
}

/// Ensures the isolated DOM revision counter is installed and reads its current value.
///
/// Main thread only.
pub(crate) fn read_dom_revision(
    id: &str,
    worktree_key: &DirectoryKey,
    done: Box<dyn FnOnce(Result<String, String>) + Send>,
) -> Result<(), BrowserError> {
    eval_client_world(
        id,
        worktree_key,
        super::dom_revision_script(),
        "DOM revision read",
        "DOM revision read returned no result",
        done,
    )
}
