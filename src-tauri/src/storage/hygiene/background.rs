//! Optional per-user launchd registration. No shell, privileged job or keep-alive.
//! Registration is a host concern; DevCouncil's policy stays portable.

use crate::desktop::launch_agent::lifecycle::{self, LaunchAgentSpec};
use crate::ipc_error::CommandError;

const LABEL: &str = "dev.vbcr.waylode.hygiene";
/// Labels before the Waylode rename. An agent still registered under either
/// would start the cleaner beside the new one, so both are retired when the
/// new agent is written, and on every disable.
const LEGACY_LABELS: [&str; 2] = ["dev.vbcr.gitpulse.hygiene", "com.gitpulse.hygiene"];
const OWNER: &str = "<!-- Waylode repository hygiene v1 -->";
const LEGACY_OWNER: &str = "<!-- GitPulse repository hygiene v1 -->";

const SPEC: LaunchAgentSpec = LaunchAgentSpec {
    label: LABEL,
    owner_marker: OWNER,
    legacy_labels: &LEGACY_LABELS,
    legacy_owner_markers: &[LEGACY_OWNER],
    program_arg: "--cleaner-due",
    start_interval_secs: 60,
    feature_name: "cleaner",
    service_label_name: "cleaner",
    unsupported_bundle_msg: "Closed-app scheduling requires an installed macOS application bundle",
    unsupported_os_msg: "Closed-app scheduling is supported only on macOS",
    foreign_owner_msg: "Existing LaunchAgent is not owned by Waylode; preserved it",
};

/// Re-registers the cleaner when its LaunchAgent starts something other than
/// the running app (moved, translocated, replaced), and says why when it does
/// not. Returns what it found. An absent agent is left absent: registering is
/// the user's choice in Settings.
#[cfg(target_os = "macos")]
pub fn refresh_if_stale() -> Result<crate::desktop::launch_agent::Registration, CommandError> {
    lifecycle::refresh_if_stale(&SPEC)
}

pub fn supported() -> bool {
    lifecycle::supported(&SPEC)
}

pub fn configure(enable: bool) -> Result<(), CommandError> {
    lifecycle::configure(&SPEC, enable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn hygiene_spec_contract_and_byte_exact_plist() {
        assert_eq!(LABEL, "dev.vbcr.waylode.hygiene");
        assert_eq!(
            LEGACY_LABELS,
            ["dev.vbcr.gitpulse.hygiene", "com.gitpulse.hygiene"]
        );
        let xml =
            lifecycle::plist_document(&SPEC, "/Applications/Waylode.app/Contents/MacOS/waylode");
        assert_eq!(
            xml,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!-- Waylode repository hygiene v1 -->\n\
             <plist version=\"1.0\"><dict>\n\
             <key>Label</key><string>dev.vbcr.waylode.hygiene</string>\n\
             <key>ProgramArguments</key><array><string>/Applications/Waylode.app/Contents/MacOS/waylode</string><string>--cleaner-due</string></array>\n\
             <key>StartInterval</key><integer>60</integer>\n\
             <key>RunAtLoad</key><true/>\n\
             <key>ProcessType</key><string>Background</string>\n\
             </dict></plist>\n"
        );
    }

    #[test]
    fn hygiene_spec_rejects_app_translocation_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let translocated = root.join("AppTranslocation/UUID/d/Waylode.app/Contents/MacOS/waylode");
        std::fs::create_dir_all(translocated.parent().unwrap()).unwrap();
        std::fs::write(&translocated, b"bin").unwrap();
        assert!(lifecycle::app_executable(&SPEC, &translocated).is_err());
        assert!(lifecycle::app_executable(
            &SPEC,
            Path::new("/private/var/folders/xx/AppTranslocation/UUID/d/Waylode.app/Contents/MacOS/waylode"),
        )
        .is_err());
    }

    #[test]
    fn hygiene_spec_accepts_waylode_and_legacy_gitpulse_owner_comments() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let legacy_doc = |legacy_label: &str| {
            lifecycle::plist_document(&SPEC, "app")
                .replace(LABEL, legacy_label)
                .replace(OWNER, LEGACY_OWNER)
        };
        let p1 = root.join("v1.plist");
        let p2 = root.join("v2.plist");
        let p3 = root.join("v3.plist");
        std::fs::write(&p1, legacy_doc("com.gitpulse.hygiene")).unwrap();
        std::fs::write(&p2, legacy_doc("dev.vbcr.gitpulse.hygiene")).unwrap();
        std::fs::write(&p3, lifecycle::plist_document(&SPEC, "app")).unwrap();
        assert!(lifecycle::owned_as(&SPEC, &p1, "com.gitpulse.hygiene").unwrap());
        assert!(lifecycle::owned_as(&SPEC, &p2, "dev.vbcr.gitpulse.hygiene").unwrap());
        assert!(lifecycle::owned(&SPEC, &p3).unwrap());
    }
}
