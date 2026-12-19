// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Platform-gated native window handle adapter between GPUI (`gpui::Window`)
//! and `wry::WebViewBuilder`.
//!
//! `gpui::Window` implements `raw_window_handle::HasWindowHandle`, which is the
//! trait `wry::WebViewBuilder::build_as_child` accepts to attach a child
//! webview (WKWebView on macOS, WebView2 on Windows, WebKit2GTK on Linux) to
//! the GPUI host window.
//!
//! In headless CI and Linux sandboxes without a display server, [`HostHandle`]
//! represents a headless handle so the full bridge, init script, and lifecycle
//! tests can run deterministically without X11/Wayland/AppKit.

use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, WindowHandle};

/// Identifies which native windowing surface backs a GPUI window handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeHandleKind {
    /// macOS `NSView` (`AppKitWindowHandle`) for `WKWebView` child attachment.
    AppKit,
    /// Windows `HWND` (`Win32WindowHandle`) for `WebView2` child attachment.
    Win32,
    /// Linux X11 window (`XlibWindowHandle` / `XcbWindowHandle`) for GTK/WebKit2GTK embedding.
    X11,
    /// Linux Wayland surface (`WaylandWindowHandle`). Note: `wry` child embedding on pure
    /// Wayland requires an XWayland/GTK container or subsurface bridge.
    Wayland,
    /// Display-less headless handle used by CI and sandbox verification.
    Headless,
    /// Any other raw window handle variant.
    Unsupported,
}

/// Platform-normalized descriptor extracted from a GPUI `Window` (or created
/// headlessly for CI/sandbox tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostHandle {
    kind: NativeHandleKind,
    raw: Option<RawWindowHandle>,
}

impl HostHandle {
    /// Extracts a `wry`-compatible window handle adapter from any `HasWindowHandle`
    /// source — in production, a `&gpui::Window`.
    pub fn from_gpui_window<W: HasWindowHandle>(window: &W) -> Result<Self, HandleError> {
        let handle = window.window_handle()?;
        let raw = handle.as_raw();
        let kind = classify_raw_handle(&raw);
        Ok(Self {
            kind,
            raw: Some(raw),
        })
    }

    /// Constructs a headless handle for display-less CI and benchmark runs.
    #[must_use]
    pub const fn headless() -> Self {
        Self {
            kind: NativeHandleKind::Headless,
            raw: None,
        }
    }

    /// Returns the classified native handle kind.
    #[must_use]
    pub const fn kind(&self) -> NativeHandleKind {
        self.kind
    }

    /// Whether this handle can host a live `wry` child webview on the current target
    /// with the currently enabled Cargo features.
    #[must_use]
    pub const fn supports_live_wry_child(&self) -> bool {
        match self.kind {
            NativeHandleKind::AppKit => cfg!(target_os = "macos"),
            NativeHandleKind::Win32 => cfg!(target_os = "windows"),
            NativeHandleKind::X11 => cfg!(all(target_os = "linux", feature = "native-webview")),
            NativeHandleKind::Wayland
            | NativeHandleKind::Headless
            | NativeHandleKind::Unsupported => false,
        }
    }

    /// Human-readable explanation of how `wry` attaches (or why it runs headless)
    /// for this handle.
    #[must_use]
    pub const fn attachment_note(&self) -> &'static str {
        match self.kind {
            NativeHandleKind::AppKit => {
                "macOS NSView child attachment via wry::WebViewBuilder::build_as_child"
            }
            NativeHandleKind::Win32 => {
                "Windows HWND child attachment via wry::WebViewBuilder::build_as_child"
            }
            NativeHandleKind::X11 => {
                "Linux X11 child attachment (requires native-webview feature + GTK3/WebKit2GTK)"
            }
            NativeHandleKind::Wayland => {
                "Linux Wayland raw surface: wry requires GTK/XWayland container bridge"
            }
            NativeHandleKind::Headless => {
                "Headless bridge mode: no display server; bridge and event channels active in-process"
            }
            NativeHandleKind::Unsupported => {
                "Unsupported raw window handle for wry child webview attachment"
            }
        }
    }
}

impl HasWindowHandle for HostHandle {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let raw = self.raw.ok_or(HandleError::Unavailable)?;
        // SAFETY: `raw` was borrowed from a live `HasWindowHandle` whose lifetime
        // outlives any `wry::WebViewBuilder::build_as_child` call using `HostHandle`.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

fn classify_raw_handle(raw: &RawWindowHandle) -> NativeHandleKind {
    match raw {
        RawWindowHandle::AppKit(_) => NativeHandleKind::AppKit,
        RawWindowHandle::Win32(_) => NativeHandleKind::Win32,
        RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_) => NativeHandleKind::X11,
        RawWindowHandle::Wayland(_) => NativeHandleKind::Wayland,
        _ => NativeHandleKind::Unsupported,
    }
}

/// Compile-time proof that `gpui::Window` satisfies `HasWindowHandle` and can be
/// passed directly to [`HostHandle::from_gpui_window`].
pub fn extract_from_gpui_window(window: &gpui::Window) -> Result<HostHandle, HandleError> {
    HostHandle::from_gpui_window(window)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_handle_reports_unavailable_raw_handle() {
        let handle = HostHandle::headless();
        assert_eq!(handle.kind(), NativeHandleKind::Headless);
        assert!(!handle.supports_live_wry_child());
        assert!(handle.window_handle().is_err());
        assert!(handle.attachment_note().contains("Headless"));
    }

    #[test]
    fn classifies_appkit_and_win32_handles() {
        use std::ptr::NonNull;

        let ptr = NonNull::<std::ffi::c_void>::dangling();
        let appkit = RawWindowHandle::AppKit(raw_window_handle::AppKitWindowHandle::new(ptr));
        assert_eq!(classify_raw_handle(&appkit), NativeHandleKind::AppKit);

        let hwnd = std::num::NonZeroIsize::new(1).expect("non-zero");
        let win32 = RawWindowHandle::Win32(raw_window_handle::Win32WindowHandle::new(hwnd));
        assert_eq!(classify_raw_handle(&win32), NativeHandleKind::Win32);
    }
}
