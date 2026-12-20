// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Exercise the production status item and popover constructor on AppKit's real
//! main thread. This checks the actual native objects — the effect view, and the
//! `NSStatusItem` invariants that only a real status item can show (no menu
//! attached at rest, and a count beside the glyph that can be cleared again) —
//! not only the builder's options.

// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

#[path = "common/nextest_list.rs"]
mod nextest_list;

#[cfg(target_os = "macos")]
#[path = "common/quiet_app.rs"]
mod quiet_app;

#[cfg(not(target_os = "macos"))]
fn main() {
    if nextest_list::answer_list("native_status_material", false) {
        return;
    }
    println!("SKIP native_status_material: requires macOS/AppKit");
}

#[cfg(target_os = "macos")]
fn main() {
    if nextest_list::answer_list("native_status_material", true) {
        return;
    }
    use std::sync::mpsc;
    use std::time::Duration;
    use tauri::{Manager, RunEvent};
    use waylode_lib::desktop::{install_menu, popover, set_menu_state, DesktopState, MenuState};

    // A lost main-thread callback must fail the check rather than hang CI.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(20));
        eprintln!("FAIL native status material: main-thread deadline expired");
        std::process::exit(1);
    });
    let mut context = waylode_lib::context();
    context.config_mut().identifier = "com.gitpulse.tests.status-material".into();
    // The main window comes from the merged platform config, not from Rust, so
    // its backdrop is checked by building it from that config, hidden.
    let mut main_window = context
        .config()
        .app
        .windows
        .first()
        .cloned()
        .expect("the config declares the main window");
    main_window.visible = false;
    context.config_mut().app.windows.clear();
    let mut app = quiet_app::background_launch(tauri::Builder::default())
        .manage(DesktopState::default())
        .setup(move |app| {
            // Phase 0: the main window's webview backdrop is clear.
            let main =
                tauri::WebviewWindowBuilder::from_config(app.handle(), &main_window)?.build()?;
            assert_clear_backdrop(&main);
            // Kept, hidden: destroying the last window would end the run with
            // exit code 0 before a single status check below had executed.
            install_menu(app.handle())?;
            set_menu_state(
                app.handle(),
                MenuState {
                    show_status_icon: true,
                    ..Default::default()
                },
            )?;
            // Phase 1: the status item must not keep a menu attached at rest.
            if let Some(tray) = app.handle().tray_by_id("gitpulse-status") {
                tray.with_inner_tray_icon(|inner| {
                    #[cfg(target_os = "macos")]
                    {
                        use objc2::msg_send;
                        use objc2::runtime::AnyObject;
                        let item = inner.ns_status_item().expect("status item");
                        unsafe {
                            let item_ptr = objc2::rc::Retained::as_ptr(&item).cast::<AnyObject>();
                            let menu: *mut AnyObject = msg_send![item_ptr, menu];
                            assert!(
                                menu.is_null(),
                                "status item must not keep an NSMenu attached at rest"
                            );
                        }
                    }
                })?;
            }
            // Phase 2: the optional count beside the glyph has to be able to go
            // away again. tray-icon's macOS `set_title` only calls `setTitle:`
            // inside an `if let Some`, so `None` clears nothing: before the fix
            // the last count stayed on the button for the rest of the session,
            // and turning the preference off — or closing the last repository —
            // looked like it had done nothing at all. Only a real NSStatusItem
            // can show that, which is why this check lives here.
            for (tray_title, expected) in [(Some("12 · ⚠3".to_string()), "12 · ⚠3"), (None, "")]
            {
                set_menu_state(
                    app.handle(),
                    MenuState {
                        show_status_icon: true,
                        tray_title,
                        ..Default::default()
                    },
                )?;
                assert_eq!(
                    status_item_title(app.handle()),
                    expected,
                    "the status item's count must follow the presentation it was given"
                );
            }
            Ok(())
        })
        .build(context)
        .expect("native test application builds");
    quiet_app::out_of_the_way(&mut app);
    app.run(|app, event| {
        if !matches!(event, RunEvent::Ready) {
            return;
        }
        let handle = app.clone();
        std::thread::spawn(move || {
            // AppKit lays out a newly installed status item after Ready, and
            // until it has, the item reports a frame off every display (CI saw
            // (0, 768) on a 1024x768 screen after a fixed 300 ms, 8112e2aac),
            // which the popover rightly refuses. Wait for it to land on a
            // display, bounded well inside the 20 s deadline. If it never
            // does, step 0 still runs and fails with the rect it read; with no
            // display at all, step 0 takes its own path below.
            let placed_by = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                std::thread::sleep(Duration::from_millis(100));
                let app = handle.clone();
                let (sent, received) = mpsc::channel::<bool>();
                handle
                    .run_on_main_thread(move || {
                        let monitors = app.available_monitors().unwrap_or_default();
                        let rect = app
                            .tray_by_id("gitpulse-status")
                            .and_then(|tray| tray.rect().ok().flatten());
                        let placed = monitors.is_empty()
                            || rect.is_some_and(|rect| {
                                let point = rect.position.to_physical::<f64>(1.0);
                                let size = rect.size.to_physical::<f64>(1.0);
                                let (x, y) =
                                    (point.x + size.width / 2.0, point.y + size.height / 2.0);
                                monitors.iter().any(|monitor| {
                                    let origin = monitor.position();
                                    let extent = monitor.size();
                                    x >= f64::from(origin.x)
                                        && y >= f64::from(origin.y)
                                        && x < f64::from(origin.x) + f64::from(extent.width)
                                        && y < f64::from(origin.y) + f64::from(extent.height)
                                })
                            });
                        let _ = sent.send(placed);
                    })
                    .expect("schedule status item placement read");
                let placed = received
                    .recv_timeout(Duration::from_secs(3))
                    .expect("status item placement read completed");
                if placed || std::time::Instant::now() >= placed_by {
                    break;
                }
            }
            for step in 0..4 {
                let app = handle.clone();
                // Carries "keep going": a skip has to stop the remaining steps
                // rather than let them run against a popover that never opened.
                let (sent, received) = mpsc::channel::<bool>();
                handle
                    .run_on_main_thread(move || {
                        if step == 0 {
                            let monitors = app.available_monitors().unwrap_or_default();
                            println!("native test displays: {monitors:?}");
                            println!("native test status rect: {:?}", app.tray_by_id("gitpulse-status").map(|tray| tray.rect()));
                            // The popover positions itself against the monitor
                            // holding the status item, so with no display there
                            // is nothing to open or to measure. A sleeping or
                            // locked screen empties this list on a developer
                            // machine at night, and the old code turned that
                            // into `production popover opens: "Status icon
                            // display is unavailable"` — an environment
                            // condition wearing a product failure's words.
                            //
                            // In CI a missing display means the job is
                            // misconfigured, and skipping would hide every
                            // check below it, so there it stays fatal.
                            if monitors.is_empty() {
                                assert!(
                                    std::env::var_os("CI").is_none(),
                                    "no display is available in CI: the status-material checks cannot run, and must not be reported as passing"
                                );
                                println!(
                                    "SKIPPED native status material: no display is available to this process \
                                     (screen asleep or locked); the material, bounds, resize and reopen checks did NOT run"
                                );
                                sent.send(false).unwrap();
                                app.exit(0);
                                return;
                            }
                            popover::toggle(&app).expect("production popover opens");
                        } else {
                            let window = app
                                .get_webview_window(popover::LABEL)
                                .expect("status window exists");
                            inspect_material(&window);
                            let size = window
                                .inner_size()
                                .unwrap()
                                .to_logical::<f64>(window.scale_factor().unwrap());
                            assert_eq!(size.width, 360.0, "material fits the panel width");
                            if step == 1 {
                                window
                                    .set_size(tauri::LogicalSize::new(360.0, 180.0))
                                    .expect("resize to a short connecting/error state");
                            } else if step == 2 {
                                popover::hide(&app).unwrap();
                                popover::toggle(&app).unwrap();
                            } else {
                                assert_eq!(size.height, 180.0, "reopen preserves measured height");
                                println!("PASS native status material: real blur, rounded bounds, resize and reopen");
                                app.exit(0);
                            }
                        }
                        sent.send(true).unwrap();
                    })
                    .expect("schedule main-thread check");
                let keep_going = received
                    .recv_timeout(Duration::from_secs(3))
                    .expect("main-thread check completed");
                if !keep_going {
                    return;
                }
                // Let AppKit process native size/show events before the next read.
                std::thread::sleep(Duration::from_millis(150));
            }
        });
    });
}

/// The text the real `NSStatusItem` button is showing beside the glyph.
#[cfg(target_os = "macos")]
fn status_item_title(app: &tauri::AppHandle) -> String {
    let tray = app
        .tray_by_id("gitpulse-status")
        .expect("the status item exists while the icon preference is on");
    tray.with_inner_tray_icon(|inner| {
        use objc2::msg_send;
        use objc2::runtime::AnyObject;

        let item = inner.ns_status_item().expect("status item");
        // SAFETY: tray-icon owns this status item for the icon's lifetime, and
        // this closure runs on AppKit's main thread. Only the title is read.
        unsafe {
            let item_ptr = objc2::rc::Retained::as_ptr(&item).cast::<AnyObject>();
            let button: *mut AnyObject = msg_send![item_ptr, button];
            assert!(!button.is_null(), "the status item has a button");
            let text: *mut AnyObject = msg_send![button, title];
            if text.is_null() {
                return String::new();
            }
            let utf8: *const std::ffi::c_char = msg_send![text, UTF8String];
            if utf8.is_null() {
                return String::new();
            }
            std::ffi::CStr::from_ptr(utf8)
                .to_string_lossy()
                .into_owned()
        }
    })
    .expect("read the native status item on the main thread")
}

#[cfg(target_os = "macos")]
fn inspect_material(window: &tauri::WebviewWindow) {
    use objc2::{msg_send, runtime::AnyClass, runtime::AnyObject, sel};

    let pointer = window.ns_window().expect("AppKit window handle");
    assert!(!pointer.is_null());
    // SAFETY: Tauri provides this live NSWindow, and the caller runs on the
    // AppKit main thread. All borrowed native views stay owned by that window.
    unsafe {
        let native = &*pointer.cast::<AnyObject>();
        let content: *mut AnyObject = msg_send![native, contentView];
        assert!(!content.is_null(), "native content view exists");
        // Tag from the pinned window-vibrancy implementation used by Tauri.
        let effect: *mut AnyObject = msg_send![content, viewWithTag: 91376254_isize];
        assert!(!effect.is_null(), "native blur view was actually attached");
        let class = AnyClass::get(c"NSVisualEffectView").expect("AppKit effect class");
        let is_effect: bool = msg_send![effect, isKindOfClass: class];
        assert!(is_effect);
        let material: isize = msg_send![effect, material];
        let blending: isize = msg_send![effect, blendingMode];
        let state: isize = msg_send![effect, state];
        let autoresizing: usize = msg_send![effect, autoresizingMask];
        // Values from the installed AppKit SDK's NSVisualEffectView/NSView headers.
        assert_eq!(material, 21, "UnderWindowBackground matches the main app");
        assert_eq!(blending, 0, "blur samples behind the native window");
        assert_eq!(state, 0, "effect follows window activation");
        assert_eq!(autoresizing & 18, 18, "effect follows width and height");
        let has_radius: bool = msg_send![effect, respondsToSelector: sel!(cornerRadius)];
        assert!(has_radius, "the pinned material exposes its rounded bounds");
        let radius: f64 = msg_send![effect, cornerRadius];
        assert_eq!(radius, 18.0, "native and CSS corners align");
    }
    assert_clear_backdrop(window);
}

/// The webview's own backdrop sits between the page and the effect view. Left
/// at WebKit's default it is an opaque appearance colour, and every region the
/// page has not painted shows it as a dark patch instead of the material.
#[cfg(target_os = "macos")]
fn assert_clear_backdrop(window: &tauri::WebviewWindow) {
    use objc2::{msg_send, runtime::AnyClass, runtime::AnyObject};

    let pointer = window.ns_window().expect("AppKit window handle");
    assert!(!pointer.is_null());
    // SAFETY: Tauri provides this live NSWindow, and the caller runs on the
    // AppKit main thread. All borrowed native views stay owned by that window.
    unsafe {
        let native = &*pointer.cast::<AnyObject>();
        let content: *mut AnyObject = msg_send![native, contentView];
        assert!(!content.is_null(), "native content view exists");
        let class = AnyClass::get(c"WKWebView").expect("WebKit view class");
        let webview = find_subview(content, class);
        assert!(!webview.is_null(), "{} hosts a WKWebView", window.label());
        let backdrop: *mut AnyObject = msg_send![webview, underPageBackgroundColor];
        assert!(
            !backdrop.is_null(),
            "WKWebView reports an under-page colour"
        );
        let alpha: f64 = msg_send![backdrop, alphaComponent];
        assert_eq!(
            alpha,
            0.0,
            "{}: the webview's under-page backdrop is clear",
            window.label()
        );
    }
}

/// Depth-first search of `view`'s subtree for the first view of `class`.
///
/// # Safety
/// `view` must be a live `NSView` and the caller must be on the main thread.
#[cfg(target_os = "macos")]
unsafe fn find_subview(
    view: *mut objc2::runtime::AnyObject,
    class: &objc2::runtime::AnyClass,
) -> *mut objc2::runtime::AnyObject {
    use objc2::{msg_send, runtime::AnyObject};

    let matches: bool = msg_send![view, isKindOfClass: class];
    if matches {
        return view;
    }
    let children: *mut AnyObject = msg_send![view, subviews];
    let count: usize = msg_send![children, count];
    for index in 0..count {
        let child: *mut AnyObject = msg_send![children, objectAtIndex: index];
        let found = find_subview(child, class);
        if !found.is_null() {
            return found;
        }
    }
    std::ptr::null_mut()
}
