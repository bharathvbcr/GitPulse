//! What the host operating system is, and which natively-gated desktop
//! features this binary actually compiled in.
//!
//! The frontend previously inferred the platform from `navigator.platform`,
//! which answers only "Mac or not Mac" and says nothing about whether a
//! feature's implementation is present. That produced settings a reader could
//! toggle on a host where the code backing them does not exist.
//!
//! This module reports only capabilities that no other component already owns.
//! Native notification availability stays owned by the notification
//! coordinator (it is a runtime probe, not a compile-time fact) and closed-app
//! cleaner scheduling stays owned by the cleaner; duplicating either here
//! would create a second answer that can disagree with the first.

/// The host platform and its compile-time desktop capabilities.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct HostPlatform {
    /// `std::env::consts::OS` verbatim — "macos", "windows", "linux", …
    ///
    /// The compiled target, not a user-agent guess: a webview UA can be
    /// spoofed or reported oddly, and it cannot distinguish Windows from Linux
    /// in a way the backing code agrees with.
    pub os: &'static str,
    /// Whether GitPulse can hide its Dock/taskbar icon for menu-bar-only mode.
    ///
    /// See [`crate::desktop::DOCK_HIDING`] — the activation-policy path exists
    /// only on macOS, so every other host must not be offered the toggle.
    pub dock_hiding: bool,
    /// Whether browser sessions (a local dev server's page in the terminal
    /// dock) are compiled in. See [`crate::browser::SUPPORTED`]: the native
    /// hosting exists only on macOS so far.
    pub browser_sessions: bool,
    /// Whether the window is drawn on a native translucent material (macOS
    /// `NSVisualEffectView`) that the `html.macos` glass tokens sit on. See
    /// [`crate::desktop::NATIVE_MATERIAL`]. Windows and Linux paint an opaque
    /// window, so material intensity, float blur, the background field and
    /// the transparency preference would be dead knobs there.
    pub native_material: bool,
    /// Whether this binary can apply macOS Liquid Glass to the window. See
    /// [`crate::native_rendering::LIQUID_GLASS`]. Compile-time only, like the
    /// rest of this struct: the macOS *version* is a runtime fact, reported by
    /// the command that applies it (`cmd_native_rendering_apply`).
    pub liquid_glass: bool,
    /// Whether this binary can lift the webview's 60 Hz frame-rate cap. See
    /// [`crate::native_rendering::HIGH_REFRESH`]. Whether WebKit still has the
    /// switch is likewise answered when it is applied, with the reason.
    pub high_refresh: bool,
    /// Whether basic Keep Awake system sleep prevention is compiled in for
    /// this host (`IOPMAssertion` on macOS, `SetThreadExecutionState` on
    /// Windows, `systemd-inhibit` / D-Bus ScreenSaver on Linux).
    pub keep_awake_basic: bool,
    /// Whether macOS-exclusive lid-closed Keep Awake hardware controls
    /// (`pmset`, CoreAudio mute/restore, Keychain hotspot failover, App Nap)
    /// are compiled in.
    pub keep_awake_lid_closed: bool,
    /// Whether native desktop notification delivery is compiled in for this
    /// host (currently macOS `UNUserNotificationCenter`).
    pub desktop_notifications: bool,
    /// Whether the detached terminal host daemon (`waylode-ptyd`) is compiled
    /// in so interactive terminals survive app quit/crash (Unix only).
    pub terminal_host_daemon: bool,
    /// Whether automatic Claude Code pre-operation snapshot hook capture
    /// (`refs/gitpulse/ops`) is supported on this host (macOS only).
    pub agent_op_hooks: bool,
}

/// Alias highlighting `HostPlatform`'s role as the cross-platform capability registry.
pub type PlatformCapabilities = HostPlatform;

impl HostPlatform {
    pub fn detect() -> Self {
        Self {
            os: std::env::consts::OS,
            dock_hiding: crate::desktop::DOCK_HIDING,
            browser_sessions: crate::browser::SUPPORTED,
            native_material: crate::desktop::NATIVE_MATERIAL,
            liquid_glass: crate::native_rendering::LIQUID_GLASS,
            high_refresh: crate::native_rendering::HIGH_REFRESH,
            keep_awake_basic: crate::desktop::awake::BASIC_SUPPORTED,
            keep_awake_lid_closed: crate::desktop::awake::LID_CLOSED_SUPPORTED,
            desktop_notifications: cfg!(target_os = "macos"),
            terminal_host_daemon: cfg!(unix),
            agent_op_hooks: cfg!(target_os = "macos"),
        }
    }
}

#[tauri::command]
pub fn cmd_host_platform() -> HostPlatform {
    HostPlatform::detect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reported OS must be the compiled target. A hard-coded or inferred
    /// value here would defeat the entire point of asking the backend.
    #[test]
    fn reports_the_compiled_target_os() {
        let platform = HostPlatform::detect();
        assert_eq!(platform.os, std::env::consts::OS);
        assert!(
            !platform.os.is_empty(),
            "std::env::consts::OS is never empty"
        );
    }

    /// Dock hiding is advertised exactly where the activation-policy path is
    /// compiled. If `desktop::apply_dock_policy` is ever made portable, or its
    /// macOS gate is removed, this pins the capability report to follow.
    #[test]
    fn dock_hiding_tracks_the_macos_activation_policy_path() {
        assert_eq!(
            HostPlatform::detect().dock_hiding,
            cfg!(target_os = "macos")
        );
    }

    /// Browser sessions are advertised exactly where their native hosting is
    /// compiled (`browser::pane` is macOS-only).
    #[test]
    fn browser_sessions_track_the_macos_hosting_path() {
        assert_eq!(
            HostPlatform::detect().browser_sessions,
            cfg!(target_os = "macos")
        );
    }

    /// The material settings are offered exactly where the translucent window
    /// material is compiled in.
    #[test]
    fn native_material_tracks_the_macos_window_material() {
        assert_eq!(
            HostPlatform::detect().native_material,
            cfg!(target_os = "macos")
        );
    }

    /// The two native-rendering switches are advertised exactly where their
    /// macOS-only code is compiled.
    #[test]
    fn native_rendering_switches_track_the_macos_code_paths() {
        let platform = HostPlatform::detect();
        assert_eq!(platform.liquid_glass, cfg!(target_os = "macos"));
        assert_eq!(platform.high_refresh, cfg!(target_os = "macos"));
    }

    /// Cross-platform capability registry distinguishes portable adapters from
    /// macOS-exclusive hardware and hook features.
    #[test]
    fn capability_registry_separates_portable_and_macos_exclusive_features() {
        let caps = PlatformCapabilities::detect();
        assert_eq!(
            caps.keep_awake_basic,
            cfg!(any(
                target_os = "macos",
                target_os = "windows",
                target_os = "linux"
            ))
        );
        assert_eq!(caps.keep_awake_lid_closed, cfg!(target_os = "macos"));
        assert_eq!(caps.desktop_notifications, cfg!(target_os = "macos"));
        assert_eq!(caps.terminal_host_daemon, cfg!(unix));
        assert_eq!(caps.agent_op_hooks, cfg!(target_os = "macos"));
    }

    /// The wire shape the frontend parses. Renaming a field silently turns the
    /// gate it feeds into `undefined`, which is falsy — a feature would vanish
    /// on every platform rather than fail loudly.
    #[test]
    fn serializes_the_fields_the_frontend_reads() {
        let json = serde_json::to_value(HostPlatform::detect()).unwrap();
        let object = json.as_object().expect("a JSON object");
        for key in [
            "os",
            "dock_hiding",
            "browser_sessions",
            "native_material",
            "liquid_glass",
            "high_refresh",
            "keep_awake_basic",
            "keep_awake_lid_closed",
            "desktop_notifications",
            "terminal_host_daemon",
            "agent_op_hooks",
        ] {
            assert!(object.contains_key(key), "missing {key}: {json}");
        }
        assert_eq!(object.len(), 11, "unexpected extra fields: {json}");
    }
}
