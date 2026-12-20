// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Cross-platform desktop notification fallback paths for Linux and Windows.
//!
//! macOS uses `UNUserNotificationCenter` via `workbench::notifications::macos`.
//! On Linux and Windows, [`deliver_desktop_fallback`] provides bounded,
//! injection-safe notification dispatch (`notify-send` on Linux when a desktop
//! session bus is present, WinRT Toast XML via `powershell` on Windows) and
//! explicit diagnostic outcomes when running headless.

use super::text::sanitize;
use super::Host;
use std::sync::{Arc, Mutex};

/// Sanitized payload passed to platform fallback dispatchers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopAlertPayload {
    pub native_id: String,
    pub heading: String,
    pub body: String,
    pub sound: bool,
}

impl DesktopAlertPayload {
    pub fn sanitized(native_id: &str, heading: &str, body: &str, sound: bool) -> Self {
        Self {
            native_id: native_id.to_owned(),
            heading: sanitize(heading),
            body: sanitize(body),
            sound,
        }
    }
}

/// Which OS fallback mechanism applies for the current build target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopAlertPlatform {
    LinuxNotifySend,
    WindowsToast,
    NativeOrHeadless,
}

pub const fn active_fallback_platform() -> DesktopAlertPlatform {
    if cfg!(target_os = "linux") {
        DesktopAlertPlatform::LinuxNotifySend
    } else if cfg!(windows) {
        DesktopAlertPlatform::WindowsToast
    } else {
        DesktopAlertPlatform::NativeOrHeadless
    }
}

/// Outcome of attempting a desktop notification fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackDeliveryOutcome {
    pub channel: &'static str,
    pub delivered: bool,
    pub reason: Option<String>,
}

/// True when a Linux environment appears to have an active GUI/D-Bus session.
pub fn has_linux_desktop_session(
    display: Option<&str>,
    wayland_display: Option<&str>,
    dbus_addr: Option<&str>,
) -> bool {
    let non_empty = |v: Option<&str>| v.is_some_and(|s| !s.trim().is_empty());
    non_empty(dbus_addr) || non_empty(display) || non_empty(wayland_display)
}

/// Builds bounded `notify-send` CLI arguments for Linux desktop notifications.
pub fn build_linux_notify_send_args(payload: &DesktopAlertPayload) -> Vec<String> {
    let clean_heading = sanitize(&payload.heading);
    let clean_body = sanitize(&payload.body);
    let heading = if clean_heading.trim().is_empty() {
        "Waylode".to_owned()
    } else {
        clean_heading
    };
    vec![
        "--app-name=Waylode".to_owned(),
        "--urgency=normal".to_owned(),
        "--transient".to_owned(),
        heading,
        clean_body,
    ]
}

/// Escapes untrusted text for inclusion in Windows Toast XML templates.
pub fn escape_xml_text(input: &str) -> String {
    let clean = sanitize(input);
    let mut out = String::with_capacity(clean.len());
    for ch in clean.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Builds an injection-safe Windows Toast XML notification payload.
pub fn build_windows_toast_xml(payload: &DesktopAlertPayload) -> String {
    let heading = escape_xml_text(&payload.heading);
    let body = escape_xml_text(&payload.body);
    let audio = if payload.sound {
        "<audio src=\"ms-winsoundevent:Notification.Default\"/>"
    } else {
        "<audio silent=\"true\"/>"
    };
    format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{heading}</text><text>{body}</text></binding></visual>{audio}</toast>"
    )
}

/// PowerShell script reading `WAYLODE_TOAST_XML` from the environment (no string
/// interpolation of untrusted notification text into script source).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const WINDOWS_TOAST_POWERSHELL_SCRIPT: &str = "\
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null; \
[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null; \
$xml = New-Object Windows.Data.Xml.Dom.XmlDocument; \
$xml.LoadXml($env:WAYLODE_TOAST_XML); \
$toast = [Windows.UI.Notifications.ToastNotification]::new($xml); \
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('Waylode').Show($toast)";

#[cfg(target_os = "linux")]
pub fn deliver_desktop_fallback(payload: &DesktopAlertPayload) -> FallbackDeliveryOutcome {
    let display = std::env::var("DISPLAY").ok();
    let wayland = std::env::var("WAYLAND_DISPLAY").ok();
    let dbus = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
    if !has_linux_desktop_session(display.as_deref(), wayland.as_deref(), dbus.as_deref()) {
        return FallbackDeliveryOutcome {
            channel: "linux_notify_send",
            delivered: false,
            reason: Some(
                "No desktop notification bus (DISPLAY, WAYLAND_DISPLAY, and DBUS_SESSION_BUS_ADDRESS are unset)"
                    .into(),
            ),
        };
    }
    let args = build_linux_notify_send_args(payload);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let cmd = crate::engine::process::build_capture_command(
        "notify-send",
        &arg_refs,
        None,
        &[],
        None,
        None,
    );
    match crate::engine::process::run_bounded_capped(
        cmd,
        "notify-send",
        std::time::Duration::from_secs(5),
        None,
        16 * 1024,
    ) {
        Ok(res) if res.success => FallbackDeliveryOutcome {
            channel: "linux_notify_send",
            delivered: true,
            reason: None,
        },
        Ok(res) => FallbackDeliveryOutcome {
            channel: "linux_notify_send",
            delivered: false,
            reason: Some(format!(
                "notify-send exited with status {}: {}",
                res.status_code,
                String::from_utf8_lossy(&res.stderr).trim()
            )),
        },
        Err(err) => FallbackDeliveryOutcome {
            channel: "linux_notify_send",
            delivered: false,
            reason: Some(err.into_message()),
        },
    }
}

#[cfg(windows)]
pub fn deliver_desktop_fallback(payload: &DesktopAlertPayload) -> FallbackDeliveryOutcome {
    let xml = build_windows_toast_xml(payload);
    let cmd = crate::engine::process::build_capture_command(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            WINDOWS_TOAST_POWERSHELL_SCRIPT,
        ],
        None,
        &[("WAYLODE_TOAST_XML", &xml)],
        None,
        None,
    );
    match crate::engine::process::run_bounded_capped(
        cmd,
        "powershell.exe",
        std::time::Duration::from_secs(5),
        None,
        16 * 1024,
    ) {
        Ok(res) if res.success => FallbackDeliveryOutcome {
            channel: "windows_toast",
            delivered: true,
            reason: None,
        },
        Ok(res) => FallbackDeliveryOutcome {
            channel: "windows_toast",
            delivered: false,
            reason: Some(format!(
                "Windows toast dispatch exited with status {}: {}",
                res.status_code,
                String::from_utf8_lossy(&res.stderr).trim()
            )),
        },
        Err(err) => FallbackDeliveryOutcome {
            channel: "windows_toast",
            delivered: false,
            reason: Some(err.into_message()),
        },
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn deliver_desktop_fallback(payload: &DesktopAlertPayload) -> FallbackDeliveryOutcome {
    let _ = payload;
    FallbackDeliveryOutcome {
        channel: "fallback_noop",
        delivered: false,
        reason: Some("Native notification center handles delivery on this OS".into()),
    }
}

/// Cross-platform [`Host`] implementation for headless or fallback notification
/// dispatch, recording recent outcomes cleanly for diagnostics.
#[derive(Default)]
pub struct FallbackAlertHost {
    recorded: Arc<Mutex<Vec<(DesktopAlertPayload, FallbackDeliveryOutcome)>>>,
    dispatch_os: bool,
}

impl FallbackAlertHost {
    pub fn new(dispatch_os: bool) -> Self {
        Self {
            recorded: Arc::new(Mutex::new(Vec::new())),
            dispatch_os,
        }
    }

    pub fn recorded(&self) -> Vec<(DesktopAlertPayload, FallbackDeliveryOutcome)> {
        self.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl Host for FallbackAlertHost {
    fn submit(&self, native: &str, heading: &str, body: &str, sound: bool) -> Result<bool, String> {
        let payload = DesktopAlertPayload::sanitized(native, heading, body, sound);
        let outcome = if self.dispatch_os {
            deliver_desktop_fallback(&payload)
        } else {
            FallbackDeliveryOutcome {
                channel: "in_memory_fallback",
                delivered: true,
                reason: None,
            }
        };
        let ok = outcome.delivered;
        let reason = outcome.reason.clone();
        if let Ok(mut guard) = self.recorded.lock() {
            if guard.len() >= 64 {
                guard.remove(0);
            }
            guard.push((payload, outcome));
        }
        if ok {
            Ok(true)
        } else if let Some(err) = reason {
            Err(err)
        } else {
            Ok(false)
        }
    }

    fn attended(&self, _key: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_notify_send_args_strip_control_chars_and_preserve_order() {
        let payload = DesktopAlertPayload::sanitized(
            "gitpulse.session.s1",
            "Claude\u{202E}Code",
            "Needs approval\x07\nfor edit",
            true,
        );
        let args = build_linux_notify_send_args(&payload);
        assert_eq!(args[0], "--app-name=Waylode");
        assert_eq!(args[1], "--urgency=normal");
        assert_eq!(args[2], "--transient");
        assert_eq!(args[3], "ClaudeCode");
        assert!(!args[4].contains('\x07'));
        assert!(args[4].contains("Needs approval"));
    }

    #[test]
    fn linux_desktop_session_detection_handles_headless_vs_gui() {
        assert!(!has_linux_desktop_session(None, None, None));
        assert!(!has_linux_desktop_session(Some(""), Some("  "), None));
        assert!(has_linux_desktop_session(Some(":0"), None, None));
        assert!(has_linux_desktop_session(None, Some("wayland-0"), None));
        assert!(has_linux_desktop_session(
            None,
            None,
            Some("unix:path=/run/user/1000/bus")
        ));
    }

    #[test]
    fn windows_toast_xml_escapes_hostile_markup_and_toggles_sound() {
        let payload = DesktopAlertPayload::sanitized(
            "gitpulse.session.s2",
            "Codex <script>",
            "Run `rm` & check \"output\" 'now'",
            false,
        );
        let xml = build_windows_toast_xml(&payload);
        assert!(xml.contains("&lt;script&gt;"), "{xml}");
        assert!(
            xml.contains("&amp; check &quot;output&quot; &apos;now&apos;"),
            "{xml}"
        );
        assert!(xml.contains("<audio silent=\"true\"/>"), "{xml}");

        let noisy = DesktopAlertPayload::sanitized("id", "Hi", "Done", true);
        assert!(build_windows_toast_xml(&noisy).contains("Notification.Default"));
    }

    #[test]
    fn fallback_alert_host_submits_and_records_bounded_history() {
        let host = FallbackAlertHost::new(false);
        assert_eq!(
            host.submit("gitpulse.session.t1", "Claude", "Finished", true),
            Ok(true)
        );
        let history = host.recorded();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].0.heading, "Claude");
        assert!(history[0].1.delivered);
    }
}
