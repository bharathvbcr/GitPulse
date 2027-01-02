// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Native-engine WebView regression runner using GitPulse's vendored
//! `framework/tao` and `framework/wry`.
//!
//! Opens an ephemeral 1400x1000 native WebView window (WebKitGTK 4.1 on Linux
//! under X11/Xvfb or headless Wayland/Weston; WebView2 on Windows; WKWebView
//! on macOS) and loads one allowlisted local GitPulse harness URL. The Node
//! runner (`scripts/browser-regressions.mjs`) owns the assertion verdict and
//! kills this process as soon as the page POSTs its result.

use std::path::PathBuf;
use std::process;
use std::sync::mpsc;
use std::time::Duration;

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::WindowBuilder;
use wry::{WebContext, WebViewBuilder};

/// Every supported GitPulse browser harness path. Must stay aligned with
/// `BROWSER_HARNESSES` in `scripts/browser-regressions.mjs` (enforced by
/// `scripts/browser-regressions.test.ts`).
const ALLOWED_HARNESS_PATHS: &[&str] = &[
    "/harness/diagnostics.html",
    "/harness/devmap.html",
    "/harness/pull-requests.html",
    "/harness/search.html",
    "/harness/conflicts.html",
    "/harness/uncommitted.html",
    "/harness/diff-history.html",
    "/harness/sidebar-graph.html",
    "/harness/graph-drag-drop.html",
    "/harness/reflog.html",
    "/harness/coverage.html",
    "/harness/health.html",
    "/harness/blame.html",
    "/harness/branches.html",
    "/harness/hygiene.html",
    "/harness/palette.html",
    "/harness/status.html",
    "/harness/tasks.html",
    "/harness/task-materials.html",
    "/harness/task-runs.html",
    "/harness/onboarding.html",
    "/harness/firebase.html",
    "/harness/delivery.html",
    "/harness/terminal.html",
    "/harness/terminal-shift.html",
    "/harness/rust-terminal.html",
    "/harness/impact.html",
    "/harness/secrets.html",
    "/harness/markdown.html",
    "/harness/html-preview.html",
    "/harness/svg-preview.html",
    "/harness/asset-viewer.html",
    "/harness/repo-tabs.html",
    "/harness/agent-composer.html",
    "/harness/scroll-cue.html",
    "/harness/agents.html",
    "/harness/agent-capacity.html",
    "/harness/repo-churn.html",
    "/harness/diff.html",
    "/harness/file-tree.html",
    "/harness/file-viewer.html",
    "/harness/editor-groups.html",
    "/harness/editor-margin.html",
    "/harness/github-panel.html",
    "/harness/fleet.html",
    "/harness/tab-switch.html",
    "/harness/send-to-agent.html",
    "/harness/frame-rate.html",
    "/harness/mutation-routing.html",
    "/harness/browser-session.html",
    "/harness/primitives.html",
    "/harness/settings.html",
    "/harness/appearance.html",
    "/harness/hidden-pane.html",
    "/harness/mavi.html",
    "/harness/overview.html",
];

fn validate_harness_url(raw: &str) -> Result<(), String> {
    let rest = raw
        .strip_prefix("http://127.0.0.1:")
        .ok_or_else(|| "Expected an http://127.0.0.1:<port>/harness/<name>.html URL".to_string())?;
    let (port_str, after_port) = rest
        .split_once('/')
        .ok_or_else(|| "URL is missing a path".to_string())?;
    let port: u16 = port_str
        .parse()
        .map_err(|_| format!("Invalid loopback port: {port_str:?}"))?;
    if port == 0 {
        return Err("Loopback port must be non-zero".to_string());
    }
    let full_path = format!("/{after_port}");
    let path_only = full_path
        .split(['?', '#'])
        .next()
        .unwrap_or(full_path.as_str());
    if !ALLOWED_HARNESS_PATHS.contains(&path_only) {
        return Err(format!("Unsupported GitPulse harness path: {path_only:?}"));
    }
    Ok(())
}

fn validate_deadline(raw: Option<&str>) -> Result<f64, String> {
    let secs = match raw {
        Some(value) => value
            .parse::<f64>()
            .map_err(|_| format!("Invalid deadline: {value:?}"))?,
        None => 65.0,
    };
    if !secs.is_finite() || !(1.0..=600.0).contains(&secs) {
        return Err("Expected a deadline between 1 and 600 seconds".to_string());
    }
    Ok(secs)
}

/// The window the checks are written for, in CSS pixels.
const VIEWPORT: (f64, f64) = (1400.0, 1000.0);

/// Reports, from inside the page, what the checks depend on but cannot set:
/// whether the engine asks for reduced motion, the viewport it got, and the
/// locale it formats and sorts text in.
const HOST_PROBE: &str = r#"(() => {
  const report = () => window.ipc.postMessage(JSON.stringify({
    kind: "gp-host-probe",
    reduce: matchMedia("(prefers-reduced-motion: reduce)").matches,
    width: innerWidth,
    height: innerHeight,
    locale: new Intl.NumberFormat().resolvedOptions().locale,
    grouped: new Intl.NumberFormat().format(1234567.5),
  }));
  if (document.readyState === "complete") requestAnimationFrame(report);
  else addEventListener("load", () => requestAnimationFrame(report), { once: true });
})();"#;

/// Why this host cannot run the checks, or `None` when it can.
///
/// A host with reduced motion on makes the engine match
/// `prefers-reduced-motion: reduce`. The app then draws no transitions, so
/// every check that measures one fails with "0 animate calls". A screen
/// smaller than the window makes the OS shrink the window, so every check
/// written for a 1400px or 1000px viewport measures the wrong layout. In both
/// cases the run says nothing about the product. So the runner refuses the
/// host and says why, instead of reporting those as failures. The windows-latest
/// image has both problems: client-area animation off and a 1024x768 screen.
/// e2e-desktop.yml fixes both before the WebView2 step.
///
/// A host in the C or POSIX locale makes the engine format and sort text in
/// `en-US-u-va-posix`: 4740 reads "4740" where a check expects "4,740", and
/// names sort by code point, so `README.md` comes before `docs`. The
/// ubuntu-22.04 image is such a host (`LANG=C.UTF-8`), and the impact,
/// secrets, file-tree and fleet pages failed on it in every run.
/// scripts/browser-regressions.mjs starts this runner under en_US.UTF-8 on
/// Linux; a host where that did not take is refused here.
fn host_refusal(probe: &str, engine: &str) -> Option<String> {
    let value: serde_json::Value = match serde_json::from_str(probe) {
        Ok(value) => value,
        Err(_) => return None,
    };
    if value.get("kind").and_then(serde_json::Value::as_str) != Some("gp-host-probe") {
        return None;
    }
    if value.get("reduce").and_then(serde_json::Value::as_bool) == Some(true) {
        return Some(format!(
            "This host asks for reduced motion, so {engine} reports prefers-reduced-motion: reduce and the pages animate nothing to measure. \
             Turn animation back on (Windows: Settings > Accessibility > Visual effects > Animation effects, which is SPI_SETCLIENTAREAANIMATION; \
             GNOME: org.gnome.desktop.interface enable-animations) to run the native regressions."
        ));
    }
    let width = value.get("width").and_then(serde_json::Value::as_f64);
    let height = value.get("height").and_then(serde_json::Value::as_f64);
    match (width, height) {
        (Some(w), Some(h)) if w + 0.5 < VIEWPORT.0 || h + 0.5 < VIEWPORT.1 => {
            return Some(format!(
                "The {engine} viewport is {w}x{h}, smaller than the {}x{} window the checks are written for. The screen is too small to hold it \
                 (the windows-latest image starts at 1024x768). Give the display at least 1920x1080 to run the native regressions.",
                VIEWPORT.0, VIEWPORT.1
            ));
        }
        (Some(_), Some(_)) => {}
        _ => {
            return Some(format!(
                "{engine} reported its host without a viewport size: {probe}"
            ))
        }
    }
    match value.get("locale").and_then(serde_json::Value::as_str) {
        Some(locale) if writes_english(locale) => grouping_refusal(&value, locale, engine, probe),
        Some(locale) => Some(format!(
            "{engine} formats and sorts text in {locale}, and the checks are written for English: a count they expect as \"4,740\" reads \"4740\" \
             in the C or POSIX locale, and names sort by code point. Run the pages through scripts/browser-regressions.mjs, which starts this runner \
             under en_US.UTF-8 on Linux, and generate that locale if the host does not have it (locale-gen en_US.UTF-8)."
        )),
        None => Some(format!("{engine} reported its host without a locale: {probe}")),
    }
}

/// Whether the engine's default locale (a BCP 47 tag) writes numbers and
/// orders names the way the checks expect: English, and not the POSIX variant
/// ICU gives a `C` locale, which groups no digits and sorts by code point.
fn writes_english(locale: &str) -> bool {
    let tag = locale.to_ascii_lowercase();
    let mut parts = tag.split('-');
    parts.next() == Some("en") && !parts.any(|part| part == "posix")
}

/// How the checks expect 1234567.5 to be written. An English tag is not
/// enough on its own: en-IN groups in lakhs (12,34,567.5) and a numbering
/// extension changes the digits. So the page writes the number and the runner
/// reads what came out.
const ENGLISH_GROUPING: &str = "1,234,567.5";

/// Why the engine's number formatting rules out the checks, or `None` when it
/// writes numbers as they expect. A probe without the sample is refused.
fn grouping_refusal(
    value: &serde_json::Value,
    locale: &str,
    engine: &str,
    probe: &str,
) -> Option<String> {
    match value.get("grouped").and_then(serde_json::Value::as_str) {
        Some(ENGLISH_GROUPING) => None,
        Some(other) => Some(format!(
            "{engine} writes 1234567.5 as \"{other}\" in {locale}, and the checks are written for \"{ENGLISH_GROUPING}\". \
             Run the pages through scripts/browser-regressions.mjs, which starts this runner under en_US.UTF-8 on Linux."
        )),
        None => Some(format!(
            "{engine} reported its host without a number sample: {probe}"
        )),
    }
}

fn engine_label() -> &'static str {
    #[cfg(target_os = "linux")]
    {
        "WebKitGTK"
    }
    #[cfg(target_os = "windows")]
    {
        "WebView2"
    }
    #[cfg(target_os = "macos")]
    {
        "WKWebView"
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        "WebView"
    }
}

fn print_version() -> ! {
    match wry::webview_version() {
        Ok(version) => {
            println!("{} {} (tao/wry)", engine_label(), version);
            process::exit(0);
        }
        Err(error) => {
            eprintln!("Native {} runtime is unavailable: {error}", engine_label());
            process::exit(2);
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|a| a == "--version" || a == "-V") {
        print_version();
    }
    if !(2..=3).contains(&args.len()) {
        eprintln!("Usage: webview_regressions <http://127.0.0.1:<port>/harness/<name>.html> [deadline_seconds]");
        eprintln!("       webview_regressions --version");
        process::exit(2);
    }

    let url = &args[1];
    if let Err(error) = validate_harness_url(url) {
        eprintln!("Expected a supported local GitPulse harness URL: {error}");
        process::exit(2);
    }
    let deadline_secs = match validate_deadline(args.get(2).map(String::as_str)) {
        Ok(secs) => secs,
        Err(error) => {
            eprintln!("{error}");
            process::exit(2);
        }
    };

    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            eprintln!(
                "WebKitGTK runner requires an X11 (DISPLAY via xvfb-run) or Wayland (WAYLAND_DISPLAY via headless weston/cage) display"
            );
            process::exit(3);
        }
    }

    let owned_profile: Option<tempfile::TempDir>;
    let profile_dir: PathBuf = match std::env::var_os("GITPULSE_WEBVIEW_PROFILE") {
        Some(dir) if !dir.is_empty() => {
            owned_profile = None;
            let path = PathBuf::from(dir);
            if let Err(error) = std::fs::create_dir_all(&path) {
                eprintln!(
                    "Failed to create webview profile directory {}: {error}",
                    path.display()
                );
                process::exit(2);
            }
            path
        }
        _ => {
            let dir = tempfile::Builder::new()
                .prefix("gitpulse-webview-")
                .tempdir()
                .unwrap_or_else(|error| {
                    eprintln!("Failed to create temporary webview profile: {error}");
                    process::exit(2);
                });
            let path = dir.path().to_path_buf();
            owned_profile = Some(dir);
            path
        }
    };

    let take_focus = match std::env::var("GITPULSE_NATIVE_TAKE_FOCUS")
        .or_else(|_| std::env::var("GITPULSE_WEBKIT_TAKE_FOCUS"))
        .as_deref()
    {
        Ok("1") => true,
        Ok("0") => false,
        _ => !cfg!(target_os = "macos"),
    };
    // The page is told focus was asked for, so a check that needs a focused
    // window fails when it did not get one instead of taking its no-focus path
    // (the WebKit runner, scripts/webkit-regressions.swift, does the same).
    let page_url = if take_focus {
        let (base, fragment) = url
            .split_once('#')
            .map_or((url.as_str(), None), |(b, f)| (b, Some(f)));
        let joined = format!(
            "{base}{}focusRequested=1",
            if base.contains('?') { '&' } else { '?' }
        );
        match fragment {
            Some(fragment) => format!("{joined}#{fragment}"),
            None => joined,
        }
    } else {
        url.clone()
    };

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("GitPulse native webview regression test")
        .with_inner_size(LogicalSize::new(VIEWPORT.0, VIEWPORT.1))
        .with_focused(take_focus)
        .build(&event_loop)
        .unwrap_or_else(|error| {
            eprintln!("Failed to create native window: {error}");
            process::exit(3);
        });

    let mut web_context = WebContext::new(Some(profile_dir));
    #[allow(unused_mut)]
    let mut builder = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url(&page_url)
        .with_focused(take_focus)
        .with_incognito(true)
        .with_initialization_script_for_main_only(HOST_PROBE, true)
        .with_ipc_handler(|request| {
            // On stderr, so a run that passed shows the probe ran rather than never arrived.
            eprintln!("host probe: {}", request.body());
            if let Some(reason) = host_refusal(request.body(), engine_label()) {
                eprintln!("{reason}");
                process::exit(3);
            }
        });

    #[cfg(target_os = "windows")]
    {
        use wry::WebViewBuilderExtWindows;
        builder = builder.with_additional_browser_args(
            "--enable-unsafe-swiftshader \
             --disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
             --disable-background-timer-throttling \
             --disable-renderer-backgrounding \
             --disable-backgrounding-occluded-windows \
             --autoplay-policy=no-user-gesture-required",
        );
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let webview = builder.build(&window);

    #[cfg(target_os = "linux")]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window.default_vbox().unwrap_or_else(|| {
            eprintln!("GTK window has no default vbox");
            process::exit(3);
        });
        builder.build_gtk(vbox)
    };

    let _webview = webview.unwrap_or_else(|error| {
        eprintln!("Failed to initialize {} webview: {error}", engine_label());
        process::exit(3);
    });

    let (done_tx, done_rx) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        if done_rx
            .recv_timeout(Duration::from_secs_f64(deadline_secs))
            .is_err()
        {
            eprintln!("Native webview regression deadline expired");
            process::exit(1);
        }
    });

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let _keep_context = &web_context;
        let _keep_webview = &_webview;
        let _keep_profile = &owned_profile;
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            let _ = done_tx.send(());
            *control_flow = ControlFlow::Exit;
        }
    });
}

/// The test home, set up before `main`: this target links the library without
/// its test-only stores, so without it a test writes to the real profile.
#[cfg(test)]
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

#[cfg(test)]
mod tests {
    use super::host_refusal;

    #[test]
    fn a_host_that_reduces_motion_is_refused_with_the_reason() {
        let why = host_refusal(
            r#"{"kind":"gp-host-probe","reduce":true,"width":1400,"height":1000}"#,
            "WebView2",
        )
        .unwrap();
        assert!(why.contains("prefers-reduced-motion: reduce"), "{why}");
    }

    #[test]
    fn a_viewport_the_screen_shrank_is_refused_with_its_size() {
        let why = host_refusal(
            r#"{"kind":"gp-host-probe","reduce":false,"width":1028,"height":737}"#,
            "WebView2",
        )
        .unwrap();
        assert!(why.contains("1028x737"), "{why}");
    }

    #[test]
    fn a_full_viewport_with_motion_on_runs() {
        assert_eq!(
            host_refusal(
                r#"{"kind":"gp-host-probe","reduce":false,"width":1400,"height":1000,"locale":"en-US","grouped":"1,234,567.5"}"#,
                "WebView2"
            ),
            None
        );
        assert_eq!(
            host_refusal(
                r#"{"kind":"gp-host-probe","reduce":false,"width":1400.4,"height":999.6,"locale":"en-US","grouped":"1,234,567.5"}"#,
                "WebView2"
            ),
            None
        );
    }

    /// What the ubuntu-22.04 image gave WebKitGTK under `LANG=C.UTF-8`.
    #[test]
    fn a_host_in_the_posix_locale_is_refused_with_the_locale_and_the_remedy() {
        let why = host_refusal(
            r#"{"kind":"gp-host-probe","reduce":false,"width":1400,"height":1000,"locale":"en-US-u-va-posix"}"#,
            "WebKitGTK",
        )
        .unwrap();
        assert!(why.contains("en-US-u-va-posix"), "{why}");
        assert!(why.contains("en_US.UTF-8"), "{why}");
    }

    #[test]
    fn a_host_that_does_not_write_english_is_refused() {
        let why = host_refusal(
            r#"{"kind":"gp-host-probe","reduce":false,"width":1400,"height":1000,"locale":"de-DE"}"#,
            "WebView2",
        )
        .unwrap();
        assert!(why.contains("de-DE"), "{why}");
    }

    #[test]
    fn any_english_locale_runs() {
        for locale in ["en", "en-US", "en-GB", "en-IN"] {
            let probe = format!(
                r#"{{"kind":"gp-host-probe","reduce":false,"width":1400,"height":1000,"locale":"{locale}","grouped":"1,234,567.5"}}"#
            );
            assert_eq!(host_refusal(&probe, "WebKitGTK"), None, "{locale}");
        }
    }

    #[test]
    fn an_english_locale_that_writes_numbers_differently_is_refused() {
        let why = host_refusal(
            r#"{"kind":"gp-host-probe","reduce":false,"width":1400,"height":1000,"locale":"en-IN","grouped":"12,34,567.5"}"#,
            "WebKitGTK",
        )
        .unwrap();
        assert!(
            why.contains("12,34,567.5") && why.contains("en-IN"),
            "{why}"
        );
    }

    #[test]
    fn a_probe_with_no_number_sample_is_refused_rather_than_trusted() {
        let why = host_refusal(
            r#"{"kind":"gp-host-probe","reduce":false,"width":1400,"height":1000,"locale":"en-US"}"#,
            "WebKitGTK",
        )
        .unwrap();
        assert!(why.contains("without a number sample"), "{why}");
    }

    #[test]
    fn a_probe_with_no_locale_is_refused_rather_than_trusted() {
        let why = host_refusal(
            r#"{"kind":"gp-host-probe","reduce":false,"width":1400,"height":1000}"#,
            "WebKitGTK",
        )
        .unwrap();
        assert!(why.contains("without a locale"), "{why}");
    }

    #[test]
    fn a_probe_with_no_size_is_refused_rather_than_trusted() {
        assert!(host_refusal(r#"{"kind":"gp-host-probe","reduce":false}"#, "WebView2").is_some());
    }

    #[test]
    fn messages_that_are_not_the_probe_are_ignored() {
        assert_eq!(host_refusal("not json", "WebView2"), None);
        assert_eq!(
            host_refusal(r#"{"kind":"other","reduce":true}"#, "WebView2"),
            None
        );
    }
}
