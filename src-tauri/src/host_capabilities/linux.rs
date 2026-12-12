//! Linux [`HostCapabilities`] implementation.

use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use super::unix_common;
use super::{
    dbus_output_has_notifications, BundleTrustProbe, CapabilityStatus, CliBinaryInspection,
    HostCapabilities, HostCapabilityCheck, NativeNotificationProbe, PathRegistrationOutcome,
    MAX_SECRET_BYTES, PROBE_TIMEOUT,
};
use crate::engine::process::{
    build_capture_command, capture_command, find_external_tool, run_bounded_capped,
};

pub struct LinuxCapabilities;

/// Probes whether `org.freedesktop.Notifications` is reachable on the session
/// D-Bus within the strict 2-second timeout.
fn probe_freedesktop_notifications() -> (bool, Option<String>) {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none()
        && std::env::var_os("XDG_RUNTIME_DIR").is_none()
    {
        return (
            false,
            Some("No D-Bus session bus detected in this environment.".into()),
        );
    }

    if let Some(dbus_send) = find_external_tool("dbus-send") {
        let cmd = build_capture_command(
            &dbus_send,
            &[
                "--session",
                "--print-reply",
                "--dest=org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus.ListNames",
            ],
            None,
            &[],
            None,
            None,
        );
        if let Ok(out) = run_bounded_capped(cmd, "dbus-send", PROBE_TIMEOUT, None, 64 * 1024) {
            if out.success {
                let text = String::from_utf8_lossy(&out.stdout);
                return (dbus_output_has_notifications(&text), None);
            }
        }
    }

    if let Some(gdbus) = find_external_tool("gdbus") {
        let cmd = build_capture_command(
            &gdbus,
            &[
                "call",
                "--session",
                "--dest",
                "org.freedesktop.DBus",
                "--object-path",
                "/org/freedesktop/DBus",
                "--method",
                "org.freedesktop.DBus.ListNames",
            ],
            None,
            &[],
            None,
            None,
        );
        if let Ok(out) = run_bounded_capped(cmd, "gdbus", PROBE_TIMEOUT, None, 64 * 1024) {
            if out.success {
                let text = String::from_utf8_lossy(&out.stdout);
                return (dbus_output_has_notifications(&text), None);
            }
        }
    }

    (
        false,
        Some("Install a desktop notification daemon (org.freedesktop.Notifications).".into()),
    )
}

fn probe_xdg_autostart(home: Option<&Path>) -> HostCapabilityCheck {
    let autostart_dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".config")))
        .map(|cfg| cfg.join("autostart"));

    let entry_exists = autostart_dir.as_ref().is_some_and(|dir| {
        dir.join("Waylode.desktop").is_file() || dir.join("waylode.desktop").is_file()
    });

    HostCapabilityCheck {
        id: "autostart".into(),
        title: "XDG Autostart".into(),
        status: if entry_exists {
            CapabilityStatus::Ready
        } else {
            CapabilityStatus::Optional
        },
        summary: if entry_exists {
            "Login autostart desktop entry is registered in ~/.config/autostart.".into()
        } else {
            "Optional. Enable Open at login in Settings to register an XDG autostart entry.".into()
        },
        code_snippet: None,
        action_id: None,
        action_label: None,
        detail: None,
    }
}

impl HostCapabilities for LinuxCapabilities {
    fn os_id(&self) -> &'static str {
        "linux"
    }

    fn os_label(&self) -> &'static str {
        "Linux"
    }

    fn verify_private_ownership(&self, path: &Path, what: &str) -> Result<(), String> {
        unix_common::verify_private_ownership_posix(path, what)
    }

    fn cli_bin_dir(&self, home: &Path) -> PathBuf {
        unix_common::unix_cli_bin_dir(home)
    }

    fn cli_bin_display_dir(&self) -> &'static str {
        "~/.local/bin"
    }

    fn inspect_cli_binary(&self, dest: &Path, source: &Path) -> CliBinaryInspection {
        unix_common::inspect_unix_cli_binary(dest, source)
    }

    fn install_cli_binary(&self, dest: &Path, source: &Path) -> Result<(), String> {
        unix_common::install_unix_cli_binary(dest, source)
    }

    fn is_cli_bin_on_user_path(&self, bin_dir: &Path) -> bool {
        unix_common::is_dir_on_posix_path(bin_dir)
    }

    fn register_cli_bin_on_user_path(
        &self,
        bin_dir: &Path,
    ) -> Result<PathRegistrationOutcome, String> {
        if self.is_cli_bin_on_user_path(bin_dir) {
            return Ok(PathRegistrationOutcome {
                added: false,
                already_present: true,
                detail: format!("{} is already on PATH.", self.cli_bin_display_dir()),
            });
        }
        Err(format!(
            "Add `export PATH=\"{}:$PATH\"` to your shell profile (~/.bashrc or ~/.profile).",
            self.cli_bin_display_dir()
        ))
    }

    fn unregister_cli_bin_from_user_path(&self, _bin_dir: &Path) -> Result<bool, String> {
        Ok(false)
    }

    fn read_secret(&self, service: &str, account: &str) -> Result<Option<Zeroizing<String>>, String> {
        super::validate_secret_field(service)?;
        super::validate_secret_field(account)?;

        let Some(tool) = find_external_tool("secret-tool") else {
            return Ok(None);
        };
        let cmd = build_capture_command(
            &tool,
            &["lookup", "service", service, "account", account],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "secret-tool", PROBE_TIMEOUT, None, MAX_SECRET_BYTES)
            .map_err(|e| format!("Secret service read failed: {}", e.into_message()))?;
        if !out.success {
            return Ok(None);
        }
        let secret = String::from_utf8(out.stdout)
            .map_err(|_| "Stored token is not valid UTF-8".to_string())?;
        let trimmed = secret.trim_end_matches(['\r', '\n']).to_string();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Zeroizing::new(trimmed)))
        }
    }

    fn open_system_settings(&self, pane: &str) -> Result<(), String> {
        let gnome_panel = match pane {
            "notifications" => "notifications",
            "privacy" | "files_and_folders" | "full_disk_access" | "automation" => "privacy",
            "login_items" => "applications",
            other => return Err(format!("Unsupported Linux settings pane: {other}")),
        };
        if let Some(gnome) = find_external_tool("gnome-control-center") {
            let out = capture_command(&gnome, &[gnome_panel], None, PROBE_TIMEOUT, &[])
                .map_err(|e| e.message().to_string())?;
            if out.success {
                return Ok(());
            }
        }
        let kde_module = match pane {
            "notifications" => "kcm_notifications",
            "login_items" => "kcm_autostart",
            _ => "kcm_notifications",
        };
        if let Some(kde) = find_external_tool("systemsettings") {
            let out = capture_command(&kde, &[kde_module], None, PROBE_TIMEOUT, &[])
                .map_err(|e| e.message().to_string())?;
            if out.success {
                return Ok(());
            }
        }
        Err("Open your desktop environment's Settings app to configure notifications.".into())
    }

    fn collect_capability_checks(
        &self,
        home: Option<&Path>,
        _native_notif: Option<NativeNotificationProbe<'_>>,
        _bundle: Option<BundleTrustProbe<'_>>,
    ) -> Vec<HostCapabilityCheck> {
        let mut checks = Vec::with_capacity(5);

        checks.push(HostCapabilityCheck {
            id: "inert_admission".into(),
            title: "Inert repository admission".into(),
            status: CapabilityStatus::Ready,
            summary: "POSIX ownership and mode verification active.".into(),
            code_snippet: None,
            action_id: None,
            action_label: None,
            detail: None,
        });

        let bin_dir = home.map(|h| self.cli_bin_dir(h));
        let linked = bin_dir
            .as_deref()
            .is_some_and(unix_common::has_linked_agent_binaries);
        let on_path = bin_dir
            .as_deref()
            .is_some_and(|d| self.is_cli_bin_on_user_path(d));
        let (path_status, path_summary, path_action_id, path_action_label) = if linked && on_path {
            (
                CapabilityStatus::Ready,
                "is linked and on PATH.".into(),
                None,
                None,
            )
        } else if !linked {
            (
                CapabilityStatus::ActionNeeded,
                "agent CLI links are not installed yet.".into(),
                Some("install_cli_links".into()),
                Some("Install CLI links".into()),
            )
        } else {
            (
                CapabilityStatus::Optional,
                "links are installed; add it to PATH in your shell profile.".into(),
                None,
                None,
            )
        };
        checks.push(HostCapabilityCheck {
            id: "agent_cli_path".into(),
            title: "Agent CLI PATH".into(),
            status: path_status,
            summary: path_summary,
            code_snippet: Some(self.cli_bin_display_dir().into()),
            action_id: path_action_id,
            action_label: path_action_label,
            detail: None,
        });

        let secret_tool_available = find_external_tool("secret-tool").is_some();
        checks.push(HostCapabilityCheck {
            id: "credential_storage".into(),
            title: "Secret Service (libsecret)".into(),
            status: if secret_tool_available {
                CapabilityStatus::Ready
            } else {
                CapabilityStatus::Optional
            },
            summary: if secret_tool_available {
                "Non-interactive token lookup via secret-tool is available.".into()
            } else {
                "Install libsecret-tools (`secret-tool`) for non-interactive token lookup.".into()
            },
            code_snippet: None,
            action_id: None,
            action_label: None,
            detail: None,
        });

        let (dbus_notif_ready, dbus_detail) = probe_freedesktop_notifications();
        let has_settings_launcher = find_external_tool("gnome-control-center").is_some()
            || find_external_tool("systemsettings").is_some();
        checks.push(HostCapabilityCheck {
            id: "desktop_notifications".into(),
            title: "Desktop notifications".into(),
            status: if dbus_notif_ready {
                CapabilityStatus::Ready
            } else {
                CapabilityStatus::Optional
            },
            summary: if dbus_notif_ready {
                "org.freedesktop.Notifications D-Bus service is active.".into()
            } else {
                "No D-Bus notification daemon detected.".into()
            },
            code_snippet: None,
            action_id: has_settings_launcher
                .then(|| "open_system_settings:notifications".into()),
            action_label: has_settings_launcher.then(|| "Open Desktop Settings".into()),
            detail: dbus_detail,
        });

        checks.push(probe_xdg_autostart(home));

        checks
    }
}
