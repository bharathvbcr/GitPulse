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
    /// Whether agent turn checkpoints (hook-to-app mailbox + checkpoint writer)
    /// are compiled in on this host.
    pub turn_checkpoints: bool,
    /// Whether an OS-native credential store (macOS Keychain, Windows
    /// Credential Manager, or Linux Secret Service) is compiled in on this host.
    pub secret_store: bool,
    /// Whether the out-of-process persistent terminal host (`waylode-ptyd`) is
    /// compiled in on this host.
    pub persistent_terminals: bool,
}

impl HostPlatform {
    pub fn detect() -> Self {
        Self {
            os: std::env::consts::OS,
            dock_hiding: crate::desktop::DOCK_HIDING,
            browser_sessions: crate::browser::SUPPORTED,
            native_material: crate::desktop::NATIVE_MATERIAL,
            liquid_glass: crate::native_rendering::LIQUID_GLASS,
            high_refresh: crate::native_rendering::HIGH_REFRESH,
            turn_checkpoints: true,
            secret_store: true,
            persistent_terminals: true,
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

    /// The wire shape the frontend parses. Renaming a field silently turns the
    /// gate it feeds into `undefined`, which is falsy — a feature would vanish
    /// on every platform rather than fail loudly.
    #[test]
    fn serializes_the_fields_the_frontend_reads() {
        let json = serde_json::to_value(HostPlatform::detect()).unwrap();
        let object = json.as_object().expect("a JSON object");
        assert!(object.contains_key("os"), "missing os: {json}");
        assert!(
            object.contains_key("dock_hiding"),
            "missing dock_hiding: {json}"
        );
        assert!(
            object.contains_key("browser_sessions"),
            "missing browser_sessions: {json}"
        );
        assert!(
            object.contains_key("native_material"),
            "missing native_material: {json}"
        );
        assert!(
            object.contains_key("liquid_glass"),
            "missing liquid_glass: {json}"
        );
        assert!(
            object.contains_key("high_refresh"),
            "missing high_refresh: {json}"
        );
        assert!(
            object.contains_key("turn_checkpoints"),
            "missing turn_checkpoints: {json}"
        );
        assert!(
            object.contains_key("secret_store"),
            "missing secret_store: {json}"
        );
        assert!(
            object.contains_key("persistent_terminals"),
            "missing persistent_terminals: {json}"
        );
        assert_eq!(object.len(), 9, "unexpected extra fields: {json}");
    }

    #[test]
    fn cross_platform_parity_capabilities_are_enabled() {
        let platform = HostPlatform::detect();
        assert!(platform.turn_checkpoints);
        assert!(platform.secret_store);
        assert!(platform.persistent_terminals);
    }
}
