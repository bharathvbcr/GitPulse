//! macOS [`HostCapabilities`] implementation.

use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use super::unix_common;
use super::{
    BundleTrustProbe, CapabilityStatus, CliBinaryInspection, HostCapabilities, HostCapabilityCheck,
    NativeNotificationProbe, PathRegistrationOutcome, MAX_SECRET_BYTES, PROBE_TIMEOUT,
};
use crate::engine::process::{build_capture_command, capture_command, run_bounded_capped};

pub struct MacOsCapabilities;

fn macos_settings_uri(pane: &str) -> Result<&'static str, String> {
    match pane {
        "privacy" => Ok("x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension"),
        "files_and_folders" => Ok(
            "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_FilesAndFolders",
        ),
        "full_disk_access" => {
            Ok("x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_AllFiles")
        }
        "automation" => {
            Ok("x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Automation")
        }
        "notifications" => Ok("x-apple.systempreferences:com.apple.Notifications-Settings.extension"),
        "login_items" => Ok("x-apple.systempreferences:com.apple.LoginItems-Settings.extension"),
        other => Err(format!("Unsupported System Settings pane: {other}")),
    }
}

impl HostCapabilities for MacOsCapabilities {
    fn os_id(&self) -> &'static str {
        "macos"
    }

    fn os_label(&self) -> &'static str {
        "macOS"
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
            "Add `export PATH=\"{}:$PATH\"` to your shell profile (~/.zshrc).",
            self.cli_bin_display_dir()
        ))
    }

    fn unregister_cli_bin_from_user_path(&self, _bin_dir: &Path) -> Result<bool, String> {
        Ok(false)
    }

    fn read_secret(&self, service: &str, account: &str) -> Result<Option<Zeroizing<String>>, String> {
        super::validate_secret_field(service)?;
        super::validate_secret_field(account)?;

        if crate::harness::login_keychain::refusal().is_some() {
            return Ok(None);
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Ok(None);
        }
        let cmd = build_capture_command(
            sec,
            &["find-generic-password", "-s", service, "-a", account, "-w"],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "security", PROBE_TIMEOUT, None, MAX_SECRET_BYTES)
            .map_err(|e| format!("Keychain read failed: {}", e.into_message()))?;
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
        let uri = macos_settings_uri(pane)?;
        let output = capture_command("/usr/bin/open", &[uri], None, PROBE_TIMEOUT, &[])
            .map_err(|e| e.message().to_string())?;
        if output.success {
            Ok(())
        } else {
            let err = output.stderr_text();
            let detail = err.trim();
            if detail.is_empty() {
                Err(format!("Could not open System Settings pane ({pane})."))
            } else {
                Err(format!(
                    "Could not open System Settings pane ({pane}): {detail}"
                ))
            }
        }
    }

    fn collect_capability_checks(
        &self,
        home: Option<&Path>,
        native_notif: Option<NativeNotificationProbe<'_>>,
        bundle: Option<BundleTrustProbe<'_>>,
    ) -> Vec<HostCapabilityCheck> {
        let mut checks = Vec::with_capacity(5);

        if let Some(bundle) = bundle {
            let (status, summary) = if bundle.translocated {
                (
                    CapabilityStatus::ActionNeeded,
                    "Running from a translocated DMG path — move Waylode.app to /Applications so system permissions persist.".into(),
                )
            } else if bundle.is_weak_signing {
                (
                    CapabilityStatus::Optional,
                    bundle.signing_detail.to_string(),
                )
            } else if bundle.is_bundled && bundle.in_applications {
                (
                    CapabilityStatus::Ready,
                    format!("{} in /Applications. Privacy grants persist across updates.", bundle.signing_kind_label),
                )
            } else {
                (
                    CapabilityStatus::Optional,
                    bundle.signing_detail.to_string(),
                )
            };
            checks.push(HostCapabilityCheck {
                id: "app_signing".into(),
                title: "App signing & location".into(),
                status,
                summary,
                code_snippet: None,
                action_id: None,
                action_label: None,
                detail: None,
            });
        }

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
                "is linked and available on PATH.".into(),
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
                "links are installed; ensure your shell PATH includes it.".into(),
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

        let keychain_ready = Path::new("/usr/bin/security").is_file()
            && crate::harness::login_keychain::refusal().is_none();
        checks.push(HostCapabilityCheck {
            id: "credential_storage".into(),
            title: "macOS Keychain".into(),
            status: if keychain_ready {
                CapabilityStatus::Ready
            } else {
                CapabilityStatus::Optional
            },
            summary: if keychain_ready {
                "Non-interactive token lookup available.".into()
            } else {
                "Login Keychain lookup is paused in this session.".into()
            },
            code_snippet: None,
            action_id: None,
            action_label: None,
            detail: None,
        });

        let (notif_status, notif_summary, notif_action_id, notif_action_label) =
            match native_notif {
                Some(probe) if probe.available && probe.authorization == "authorized" => (
                    CapabilityStatus::Ready,
                    "Notifications are allowed for Waylode.".into(),
                    None,
                    None,
                ),
                Some(probe) if probe.available && probe.authorization == "provisional" => (
                    CapabilityStatus::Ready,
                    "Provisional notifications are delivered quietly to Notification Center.".into(),
                    None,
                    None,
                ),
                Some(probe) if probe.available && probe.authorization == "not_determined" => (
                    CapabilityStatus::Optional,
                    "Not requested yet. Allow banners in-app or in System Settings.".into(),
                    Some("request_notifications".into()),
                    Some("Allow Notifications".into()),
                ),
                Some(probe) if probe.available && probe.authorization == "denied" => (
                    CapabilityStatus::ActionNeeded,
                    "Notifications are turned off in System Settings.".into(),
                    Some("open_system_settings:notifications".into()),
                    Some("Open System Settings".into()),
                ),
                _ => (
                    CapabilityStatus::Optional,
                    "Managed in macOS System Settings.".into(),
                    Some("open_system_settings:notifications".into()),
                    Some("Open System Settings".into()),
                ),
            };
        checks.push(HostCapabilityCheck {
            id: "desktop_notifications".into(),
            title: "Desktop notifications".into(),
            status: notif_status,
            summary: notif_summary,
            code_snippet: None,
            action_id: notif_action_id,
            action_label: notif_action_label,
            detail: native_notif.and_then(|p| p.error.map(str::to_string)),
        });

        checks
    }
}
