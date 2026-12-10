//! Optional per-user launchd registration. No shell, privileged job or keep-alive.
//! Registration is a host concern; DevCouncil's policy stays portable.
#[cfg(target_os = "macos")]
use crate::desktop::launch_agent::Registration;
use crate::desktop::launch_agent_manager::{
    LaunchAgentDescriptor, LaunchAgentManager, SystemLaunchctl,
};
use crate::ipc_error::CommandError;

const LABEL: &str = "dev.vbcr.waylode.hygiene";
/// Labels before the Waylode rename. An agent still registered under either
/// would start the cleaner beside the new one, so both are retired when the
/// new agent is written, and on every disable.
const LEGACY_LABELS: [&str; 2] = ["dev.vbcr.gitpulse.hygiene", "com.gitpulse.hygiene"];
const OWNER: &str = "<!-- Waylode repository hygiene v1 -->";
const LEGACY_OWNER: &str = "<!-- GitPulse repository hygiene v1 -->";

/// LaunchAgent descriptor for closed-app repository hygiene cleaning.
pub const DESCRIPTOR: LaunchAgentDescriptor = LaunchAgentDescriptor {
    label: LABEL,
    owner_marker: OWNER,
    legacy_owner_markers: &[LEGACY_OWNER],
    legacy_labels: &LEGACY_LABELS,
    program_args: &["--cleaner-due"],
    start_interval_secs: 60,
    feature_name: "cleaner",
    requirement_subject: "Closed-app scheduling",
};

const fn manager() -> LaunchAgentManager<SystemLaunchctl> {
    LaunchAgentManager::system(DESCRIPTOR)
}

/// Re-registers the cleaner when its LaunchAgent starts something other than
/// the running app (moved, translocated, replaced), and says why when it does
/// not. Returns what it found. An absent agent is left absent: registering is
/// the user's choice in Settings.
#[cfg(target_os = "macos")]
pub fn refresh_if_stale() -> Result<Registration, CommandError> {
    manager().refresh_if_stale()
}

pub fn supported() -> bool {
    manager().supported()
}

pub fn configure(enable: bool) -> Result<(), CommandError> {
    manager().configure(enable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::launch_agent_manager::tests::FakeLaunchctl;
    // Only the macOS-only lint below spawns.
    #[cfg(target_os = "macos")]
    use crate::procguard::LockedSpawn;
    use std::path::Path;

    fn test_manager() -> LaunchAgentManager<FakeLaunchctl> {
        LaunchAgentManager::new(DESCRIPTOR, FakeLaunchctl::default())
    }

    fn plist(executable: &str) -> String {
        manager().plist_document(executable)
    }

    #[test]
    fn plist_escapes_paths_and_uses_only_explicit_headless_arguments() {
        let xml = plist("/Applications/A & <B> \"C\" 'D'.app/Contents/MacOS/gitpulse");
        assert!(xml.contains("A &amp; &lt;B&gt; &quot;C&quot; &apos;D&apos;"));
        assert!(xml.contains("<string>--cleaner-due</string>"));
        assert!(!xml.contains("/bin/sh"));
        assert!(!xml.contains("KeepAlive"));
        #[cfg(target_os = "macos")]
        {
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), xml).unwrap();
            assert!(std::process::Command::new("/usr/bin/plutil")
                .arg("-lint")
                .arg(file.path())
                .status_locked()
                .unwrap()
                .success());
        }
    }

    #[test]
    fn foreign_symlink_and_oversized_jobs_are_preserved_without_launchctl() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("job.plist");
        let mgr = test_manager();
        for text in ["foreign".to_string(), "x".repeat(16385)] {
            std::fs::write(&path, &text).unwrap();
            assert!(mgr
                .configure_at(&path, Some(&plist("app")), "gui/1")
                .is_err());
            assert!(mgr.runner().take_calls().is_empty());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
        #[cfg(unix)]
        {
            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(root.join("precious"), &path).unwrap();
            assert!(mgr.owned(&path).is_err());
        }
    }

    #[test]
    fn registration_and_disable_use_owned_path_and_propagate_failures() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("jobs/job.plist");
        let mgr = test_manager();
        mgr.configure_at(&path, Some(&plist("app")), "gui/1")
            .unwrap();
        assert_eq!(
            mgr.runner().take_calls(),
            vec![
                format!("print gui/1/{LABEL}"),
                format!("bootstrap gui/1 {}", path.display()),
            ]
        );
        assert!(mgr.owned(&path).unwrap());

        let failing = LaunchAgentManager::new(
            DESCRIPTOR,
            FakeLaunchctl {
                fail_print: true,
                ..FakeLaunchctl::default()
            },
        );
        assert!(failing
            .configure_at(&path, Some(&plist("new")), "gui/1")
            .is_err());

        mgr.runner()
            .loaded
            .borrow_mut()
            .insert(format!("gui/1/{LABEL}"));
        mgr.configure_at(&path, None, "gui/1").unwrap();
        assert_eq!(
            mgr.runner().take_calls(),
            vec![
                format!("print gui/1/{LABEL}"),
                format!("bootout gui/1/{LABEL}"),
            ]
        );
        assert!(!path.exists());
        mgr.configure_at(&path, None, "gui/1").unwrap();
        assert!(mgr.runner().take_calls().is_empty());
    }

    /// A plist GitPulse/Waylode wrote under a pre-rename label (optionally
    /// carrying the legacy `<!-- GitPulse repository hygiene v1 -->` header).
    fn legacy_plist(executable: &str, legacy_label: &str, legacy_owner: bool) -> String {
        let mut doc = plist(executable).replace(LABEL, legacy_label);
        if legacy_owner {
            doc = doc.replace(OWNER, LEGACY_OWNER);
        }
        doc
    }

    #[test]
    fn the_label_is_in_the_vbcr_namespace_and_both_old_ones_are_retired() {
        assert_eq!(LABEL, "dev.vbcr.waylode.hygiene");
        assert_eq!(
            LEGACY_LABELS,
            ["dev.vbcr.gitpulse.hygiene", "com.gitpulse.hygiene"]
        );
        assert!(plist("app").contains(&format!("<string>{LABEL}</string>")));
    }

    #[test]
    fn owned_as_accepts_both_waylode_and_legacy_gitpulse_owner_comments() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let mgr = test_manager();
        let p1 = root.join("v1.plist");
        let p2 = root.join("v2.plist");
        let p3 = root.join("v3.plist");
        std::fs::write(&p1, legacy_plist("app", "com.gitpulse.hygiene", true)).unwrap();
        std::fs::write(&p2, legacy_plist("app", "dev.vbcr.gitpulse.hygiene", true)).unwrap();
        std::fs::write(&p3, plist("app")).unwrap();
        assert!(mgr.owned_as(&p1, "com.gitpulse.hygiene").unwrap());
        assert!(mgr.owned_as(&p2, "dev.vbcr.gitpulse.hygiene").unwrap());
        assert!(mgr.owned_as(&p3, LABEL).unwrap());
    }

    #[test]
    fn a_loaded_pre_rename_agent_is_stopped_and_removed() {
        for (legacy_label, legacy_owner) in [
            ("dev.vbcr.gitpulse.hygiene", true),
            ("com.gitpulse.hygiene", true),
            ("dev.vbcr.gitpulse.hygiene", false),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
            let path = root.join("old.plist");
            std::fs::write(&path, legacy_plist("app", legacy_label, legacy_owner)).unwrap();
            let target = format!("gui/1/{legacy_label}");
            let mgr = LaunchAgentManager::new(DESCRIPTOR, FakeLaunchctl::with_loaded(&[&target]));
            let retired = mgr.retire_legacy_at(&path, legacy_label, "gui/1").unwrap();
            assert!(retired);
            assert_eq!(
                mgr.runner().take_calls(),
                [
                    format!("print gui/1/{legacy_label}"),
                    format!("bootout gui/1/{legacy_label}")
                ]
            );
            assert!(!path.exists());
            // Idempotent: nothing left to retire, and launchctl is not asked.
            assert!(!mgr.retire_legacy_at(&path, legacy_label, "gui/1").unwrap());
            assert!(mgr.runner().take_calls().is_empty());
        }
    }

    #[test]
    fn an_unloaded_pre_rename_agent_is_just_removed() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("old.plist");
        let legacy_label = LEGACY_LABELS[0];
        std::fs::write(&path, legacy_plist("app", legacy_label, true)).unwrap();
        let mgr = test_manager();
        assert!(mgr.retire_legacy_at(&path, legacy_label, "gui/1").unwrap());
        assert_eq!(
            mgr.runner().take_calls(),
            [format!("print gui/1/{legacy_label}")]
        );
        assert!(!path.exists());
    }

    #[test]
    fn a_pre_rename_agent_that_cannot_be_stopped_is_kept() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("old.plist");
        let legacy_label = LEGACY_LABELS[0];
        std::fs::write(&path, legacy_plist("app", legacy_label, true)).unwrap();
        let target = format!("gui/1/{legacy_label}");
        let mut fake = FakeLaunchctl::with_loaded(&[&target]);
        fake.fail_bootout = true;
        let mgr = LaunchAgentManager::new(DESCRIPTOR, fake);
        // `launchctl bootout` failing surfaces as an error, as in `configure`.
        assert!(mgr.retire_legacy_at(&path, legacy_label, "gui/1").is_err());
        assert!(path.exists(), "a running agent must keep its plist");
    }

    #[test]
    fn a_file_at_the_old_name_that_is_not_gitpulses_is_left_alone() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("old.plist");
        let legacy_label = LEGACY_LABELS[0];
        let mgr = test_manager();
        std::fs::write(&path, "foreign").unwrap();
        assert!(!mgr.retire_legacy_at(&path, legacy_label, "gui/1").unwrap());
        assert!(mgr.runner().take_calls().is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "foreign");
        // The new agent's own label is not the old one's.
        std::fs::write(&path, plist("app")).unwrap();
        assert!(!mgr.retire_legacy_at(&path, legacy_label, "gui/1").unwrap());
        assert!(mgr.runner().take_calls().is_empty());
    }

    #[test]
    fn debug_translocated_executables_and_foreign_loaded_labels_cannot_be_scheduled() {
        let mgr = test_manager();
        assert!(mgr.validate_executable(Path::new("/tmp/gitpulse")).is_err());

        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let translocated = root.join("AppTranslocation/ABCD/d/Waylode.app/Contents/MacOS/waylode");
        std::fs::create_dir_all(translocated.parent().unwrap()).unwrap();
        std::fs::write(&translocated, b"bin").unwrap();
        assert!(!mgr.supported_for_executable(&translocated));
        assert!(mgr.validate_executable(&translocated).is_err());

        let path = root.join("job.plist");
        let target = format!("gui/1/{LABEL}");
        let loaded_mgr =
            LaunchAgentManager::new(DESCRIPTOR, FakeLaunchctl::with_loaded(&[&target]));
        assert!(loaded_mgr
            .configure_at(&path, Some(&plist("app")), "gui/1")
            .unwrap_err()
            .contains("foreign"));
        assert!(!path.exists());
    }
}
