//! Shared macOS per-user `launchd` LaunchAgent lifecycle engine.
//!
//! Both the Keep Awake backstop (`dev.vbcr.waylode.awake`) and the closed-app
//! repository hygiene cleaner (`dev.vbcr.waylode.hygiene`) share identical
//! security invariants: installed `.app` bundle validation, Gatekeeper
//! `AppTranslocation` rejection, symlink-free paths, 16 KiB bounded ownership
//! verification, foreign plist/label preservation, atomic plist writes, and
//! deterministic `/bin/launchctl` (`print` -> `bootout` -> `bootstrap`)
//! orchestration. Parameterising the lifecycle by [`LaunchAgentSpec`] keeps
//! those invariants in one place so fixes apply to every agent simultaneously.

use super::Registration;
use crate::ipc_error::CommandError;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;

/// Maximum size of a managed LaunchAgent plist file (16 KiB).
const MAX_PLIST_BYTES: u64 = 16 * 1024;

/// Declarative specification for a per-user macOS LaunchAgent managed by Waylode.
#[derive(Debug, Clone, Copy)]
pub struct LaunchAgentSpec {
    /// Primary `launchd` label (e.g. `"dev.vbcr.waylode.awake"`).
    pub label: &'static str,
    /// XML ownership marker comment written into the plist.
    pub owner_marker: &'static str,
    /// Pre-rename `launchd` labels to retire when configuring or migrating.
    pub legacy_labels: &'static [&'static str],
    /// Pre-rename XML ownership markers still accepted as Waylode-owned.
    pub legacy_owner_markers: &'static [&'static str],
    /// Single CLI flag passed after the executable in `ProgramArguments`.
    pub program_arg: &'static str,
    /// `StartInterval` in seconds.
    pub start_interval_secs: u64,
    /// Human-readable agent name used in lifecycle error messages.
    pub feature_name: &'static str,
    /// Short label descriptor used when a foreign service occupies the label.
    pub service_label_name: &'static str,
    /// Error message when the running executable is not an installed `.app` bundle.
    pub unsupported_bundle_msg: &'static str,
    /// Error message when enabling on a non-macOS platform.
    pub unsupported_os_msg: &'static str,
    /// Error message when an existing plist on disk is not owned by Waylode.
    pub foreign_owner_msg: &'static str,
}

/// Validates that `path` points to a regular executable inside an installed,
/// symlink-free, non-translocated macOS `.app` bundle (`.../Contents/MacOS/<bin>`).
pub fn app_executable<'a>(spec: &LaunchAgentSpec, path: &'a Path) -> Result<&'a str, CommandError> {
    let text = path.to_str().ok_or("Application path is not UTF-8")?;
    if !path.is_absolute()
        || text.len() > 4096
        || text.chars().any(char::is_control)
        || super::is_translocated(path)
        || !path.parent().is_some_and(|p| p.ends_with("Contents/MacOS"))
        || !path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .is_some_and(|p| p.extension().is_some_and(|e| e == "app"))
    {
        return Err(spec.unsupported_bundle_msg.into());
    }
    crate::storage::hygiene::tree::no_symlinks(path)?;
    if !std::fs::metadata(path)
        .map_err(|e| e.to_string())?
        .is_file()
    {
        return Err("Application executable is not a regular file".into());
    }
    Ok(text)
}

/// Builds the `launchd` property list XML for `spec` targeting `executable`.
pub fn plist_document(spec: &LaunchAgentSpec, executable: &str) -> String {
    let escaped = executable
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;");
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         {owner}\n\
         <plist version=\"1.0\"><dict>\n\
         <key>Label</key><string>{label}</string>\n\
         <key>ProgramArguments</key><array><string>{escaped}</string><string>{arg}</string></array>\n\
         <key>StartInterval</key><integer>{interval}</integer>\n\
         <key>RunAtLoad</key><true/>\n\
         <key>ProcessType</key><string>Background</string>\n\
         </dict></plist>\n",
        owner = spec.owner_marker,
        label = spec.label,
        arg = spec.program_arg,
        interval = spec.start_interval_secs,
    )
}

/// Returns `Ok(true)` if `path` exists and is a bounded, symlink-free regular
/// plist owned by `spec` under `label`, `Ok(false)` if absent, or `Err` if
/// foreign, oversized, or unsafe.
pub fn owned_as(spec: &LaunchAgentSpec, path: &Path, label: &str) -> Result<bool, CommandError> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string().into()),
        Ok(meta) => {
            if !meta.is_file() || meta.len() > MAX_PLIST_BYTES {
                return Err(format!(
                    "{} LaunchAgent is not a bounded regular file",
                    spec.feature_name
                )
                .into());
            }
            crate::storage::hygiene::tree::no_symlinks(path)?;
            use std::io::Read;
            let mut text = String::new();
            std::fs::File::open(path)
                .map_err(|e| e.to_string())?
                .take(MAX_PLIST_BYTES + 1)
                .read_to_string(&mut text)
                .map_err(|e| e.to_string())?;
            let has_owner = text.contains(spec.owner_marker)
                || spec
                    .legacy_owner_markers
                    .iter()
                    .any(|marker| text.contains(marker));
            if text.len() as u64 > MAX_PLIST_BYTES
                || !has_owner
                || !text.contains(&format!("<string>{label}</string>"))
            {
                return Err(spec.foreign_owner_msg.into());
            }
            Ok(true)
        }
    }
}

/// Convenience wrapper for [`owned_as`] using `spec.label`.
pub fn owned(spec: &LaunchAgentSpec, path: &Path) -> Result<bool, CommandError> {
    owned_as(spec, path, spec.label)
}

/// Resolves `~/Library/LaunchAgents/{label}.plist`, verifying that `$HOME` is
/// absolute and contains no symlinks.
#[cfg(target_os = "macos")]
pub fn plist_location(label: &str) -> Result<PathBuf, CommandError> {
    let home = std::env::var_os("HOME").ok_or("Home directory unavailable")?;
    let home = PathBuf::from(home);
    if !home.is_absolute() {
        return Err("Home directory must be absolute".into());
    }
    crate::storage::hygiene::tree::no_symlinks(&home)?;
    Ok(home
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist")))
}

/// Runs `/bin/launchctl` with a 5-second timeout. For `print`, "Could not find
/// service" is reported as `Ok(false)` while all other failures return `Err`.
#[cfg(target_os = "macos")]
pub fn launchctl(args: &[&str]) -> Result<bool, CommandError> {
    let output = crate::engine::process::capture_command(
        "/bin/launchctl",
        args,
        None,
        std::time::Duration::from_secs(5),
        &[],
    )?;
    if output.success {
        return Ok(true);
    }
    // launchctl identifies an absent service explicitly. Other failures
    // (permissions, invalid GUI domain, timeout) remain errors.
    if args.first() == Some(&"print") && output.stderr_text().contains("Could not find service") {
        return Ok(false);
    }
    Err(format!(
        "launchctl failed: {}",
        output.stderr_text().chars().take(1024).collect::<String>()
    )
    .into())
}

/// Installs/reloads (`document = Some`) or unloads/removes (`document = None`)
/// the plist at `path` for `spec` in `domain`, using `launch` to invoke
/// `launchctl`.
pub fn configure_at(
    spec: &LaunchAgentSpec,
    path: &Path,
    document: Option<&str>,
    domain: &str,
    mut launch: impl FnMut(&[&str]) -> Result<bool, CommandError>,
) -> Result<(), CommandError> {
    let exists = owned_as(spec, path, spec.label)?;
    if !exists && document.is_none() {
        return Ok(());
    }
    let parent = path.parent().ok_or("Missing LaunchAgent directory")?;
    for ancestor in parent.ancestors() {
        if ancestor.try_exists().map_err(|e| e.to_string())? {
            crate::storage::hygiene::tree::no_symlinks(ancestor)?;
            break;
        }
    }
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    crate::storage::hygiene::tree::no_symlinks(parent)?;

    let target = format!("{domain}/{}", spec.label);
    if launch(&["print", &target])? {
        if !exists {
            return Err(format!(
                "A foreign service uses the {} label; preserved it",
                spec.service_label_name
            )
            .into());
        }
        if !launch(&["bootout", &target])? {
            return Err(format!("{} LaunchAgent could not be stopped", spec.feature_name).into());
        }
    }
    if let Some(document) = document {
        devmap_query::write_atomic(path, document.as_bytes()).map_err(|e| e.to_string())?;
        if !launch(&[
            "bootstrap",
            domain,
            path.to_str().ok_or("Invalid LaunchAgent path")?,
        ])? {
            return Err(format!("{} LaunchAgent could not be loaded", spec.feature_name).into());
        }
    } else {
        if !owned_as(spec, path, spec.label)? {
            return Err(format!("{} LaunchAgent changed during removal", spec.feature_name).into());
        }
        std::fs::remove_file(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Stops and removes a pre-rename LaunchAgent registered under `legacy_label`,
/// if owned by `spec`. Returns whether one was retired. Foreign or unreadable
/// files are left untouched.
pub fn retire_legacy_at(
    spec: &LaunchAgentSpec,
    path: &Path,
    legacy_label: &str,
    domain: &str,
    mut launch: impl FnMut(&[&str]) -> Result<bool, CommandError>,
) -> Result<bool, CommandError> {
    // A file at the old name that we did not write (or cannot read) is not
    // ours to stop or remove, and is no reason to fail the new agent.
    if !owned_as(spec, path, legacy_label).unwrap_or(false) {
        return Ok(false);
    }
    let target = format!("{domain}/{legacy_label}");
    if launch(&["print", &target])? && !launch(&["bootout", &target])? {
        return Err("The pre-rename LaunchAgent could not be stopped".into());
    }
    if !owned_as(spec, path, legacy_label)? {
        return Err("The pre-rename LaunchAgent changed during removal".into());
    }
    std::fs::remove_file(path).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Whether the running executable is eligible to register `spec` on this host.
pub fn supported(spec: &LaunchAgentSpec) -> bool {
    #[cfg(target_os = "macos")]
    {
        std::env::current_exe().is_ok_and(|p| app_executable(spec, &p).is_ok())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = spec;
        false
    }
}

/// Installs/loads (`enable = true`) or unloads/removes (`enable = false`) the
/// LaunchAgent described by `spec`, then retires any configured `legacy_labels`.
pub fn configure(spec: &LaunchAgentSpec, enable: bool) -> Result<(), CommandError> {
    #[cfg(target_os = "macos")]
    {
        let path = plist_location(spec.label)?;
        let executable = std::env::current_exe().map_err(|e| e.to_string())?;
        let document = if enable {
            Some(plist_document(spec, app_executable(spec, &executable)?))
        } else {
            None
        };
        // SAFETY: `geteuid` has no preconditions or side effects.
        let domain = format!("gui/{}", unsafe { libc::geteuid() });
        configure_at(spec, &path, document.as_deref(), &domain, launchctl)?;
        // Enabling or disabling both end with no agent under old labels:
        // two agents would run the service twice, and a disabled agent must
        // not survive under an old label.
        for legacy in spec.legacy_labels {
            retire_legacy_at(spec, &plist_location(legacy)?, legacy, &domain, launchctl)?;
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        if enable {
            Err(spec.unsupported_os_msg.into())
        } else {
            Ok(())
        }
    }
}

/// Re-registers an already-installed LaunchAgent when it points at a moved or
/// replaced executable, and migrates any owned `legacy_labels` by writing the
/// primary agent before retiring the legacy ones. Never creates an absent agent
/// and never registers a Gatekeeper-translocated path.
pub fn refresh_if_stale(spec: &LaunchAgentSpec) -> Result<Registration, CommandError> {
    #[cfg(target_os = "macos")]
    {
        let current = std::env::current_exe().map_err(|e| e.to_string())?;
        // An agent from before a rename means the user enabled the service:
        // write the new one first, then retire the old ones, so a failure
        // leaves the service running rather than off.
        let has_legacy = spec.legacy_labels.iter().any(|legacy| {
            plist_location(legacy).is_ok_and(|p| owned_as(spec, &p, legacy).unwrap_or(false))
        });
        if has_legacy {
            if super::is_translocated(&current) {
                return Err(format!(
                    "the pre-rename {} LaunchAgent is still registered, but this copy runs from a translocated path; move Waylode to Applications and reopen it",
                    spec.feature_name
                )
                .into());
            }
            configure(spec, true)?;
            return Ok(Registration::Current);
        }
        let path = plist_location(spec.label)?;
        if !owned_as(spec, &path, spec.label)? {
            return Ok(Registration::Absent);
        }
        let found = super::inspect(&path, &current)?;
        if let Registration::Stale { registered } = &found {
            if super::is_translocated(&current) {
                return Err(format!(
                    "the {} LaunchAgent starts {registered:?}, but this copy runs from a translocated path; move Waylode to Applications and reopen it",
                    spec.feature_name
                )
                .into());
            }
            configure(spec, true).map_err(|error| {
                format!(
                    "the {} LaunchAgent starts {registered:?} and could not be re-registered: {}",
                    spec.feature_name,
                    error.message()
                )
            })?;
        }
        Ok(found)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = spec;
        Ok(Registration::Absent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    use crate::procguard::LockedSpawn;

    const TEST_SPEC: LaunchAgentSpec = LaunchAgentSpec {
        label: "dev.vbcr.waylode.test",
        owner_marker: "<!-- Waylode test agent v1 -->",
        legacy_labels: &["dev.vbcr.gitpulse.test", "com.gitpulse.test"],
        legacy_owner_markers: &["<!-- GitPulse test agent v1 -->"],
        program_arg: "--test-agent",
        start_interval_secs: 60,
        feature_name: "test agent",
        service_label_name: "test agent",
        unsupported_bundle_msg: "Test agent requires an installed macOS application bundle",
        unsupported_os_msg: "Test agent is supported only on macOS",
        foreign_owner_msg: "Existing LaunchAgent is not owned by Waylode; preserved it",
    };

    fn legacy_plist(executable: &str, legacy_label: &str, legacy_owner: bool) -> String {
        let mut doc = plist_document(&TEST_SPEC, executable).replace(TEST_SPEC.label, legacy_label);
        if legacy_owner {
            doc = doc.replace(TEST_SPEC.owner_marker, TEST_SPEC.legacy_owner_markers[0]);
        }
        doc
    }

    #[test]
    fn plist_escapes_xml_and_uses_explicit_headless_arguments() {
        let xml = plist_document(
            &TEST_SPEC,
            "/Applications/A & <B> \"C\" 'D'.app/Contents/MacOS/waylode",
        );
        assert!(xml.contains(TEST_SPEC.owner_marker));
        assert!(xml.contains("<string>dev.vbcr.waylode.test</string>"));
        assert!(xml.contains("A &amp; &lt;B&gt; &quot;C&quot; &apos;D&apos;"));
        assert!(xml.contains("<string>--test-agent</string>"));
        assert!(xml.contains("<key>StartInterval</key><integer>60</integer>"));
        assert!(xml.contains("<key>RunAtLoad</key><true/>"));
        assert!(xml.contains("<key>ProcessType</key><string>Background</string>"));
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
        for text in ["foreign".to_string(), "x".repeat(16385)] {
            std::fs::write(&path, &text).unwrap();
            assert!(configure_at(
                &TEST_SPEC,
                &path,
                Some(&plist_document(&TEST_SPEC, "app")),
                "gui/1",
                |_| panic!("foreign job")
            )
            .is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
        #[cfg(unix)]
        {
            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(root.join("precious"), &path).unwrap();
            assert!(owned(&TEST_SPEC, &path).is_err());
        }
    }

    #[test]
    fn configure_at_orders_print_bootout_bootstrap_and_propagates_failures() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("jobs/job.plist");
        let mut calls = vec![];
        configure_at(
            &TEST_SPEC,
            &path,
            Some(&plist_document(&TEST_SPEC, "app")),
            "gui/1",
            |args| {
                calls.push(args[0].to_string());
                Ok(args[0] != "print")
            },
        )
        .unwrap();
        assert_eq!(calls, ["print", "bootstrap"]);
        assert!(owned(&TEST_SPEC, &path).unwrap());

        // Reloading an already-loaded owned agent runs print -> bootout -> bootstrap.
        calls.clear();
        configure_at(
            &TEST_SPEC,
            &path,
            Some(&plist_document(&TEST_SPEC, "app-v2")),
            "gui/1",
            |args| {
                calls.push(args[0].to_string());
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(calls, ["print", "bootout", "bootstrap"]);

        // launchctl failure propagates cleanly.
        assert!(configure_at(
            &TEST_SPEC,
            &path,
            Some(&plist_document(&TEST_SPEC, "new")),
            "gui/1",
            |_| Err("launchctl unavailable".into())
        )
        .is_err());

        // Disable runs print -> bootout and removes the plist.
        calls.clear();
        configure_at(&TEST_SPEC, &path, None, "gui/1", |args| {
            calls.push(args[0].to_string());
            Ok(true)
        })
        .unwrap();
        assert_eq!(calls, ["print", "bootout"]);
        assert!(!path.exists());

        // Idempotent disable when already absent does not call launchctl.
        configure_at(&TEST_SPEC, &path, None, "gui/1", |_| {
            panic!("already absent")
        })
        .unwrap();
    }

    #[test]
    fn app_executable_rejects_debug_paths_and_app_translocation() {
        assert!(app_executable(&TEST_SPEC, Path::new("/tmp/waylode")).is_err());

        // Even a real regular file inside a valid .app/Contents/MacOS layout
        // must be rejected when located under Gatekeeper AppTranslocation.
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let translocated_bin =
            root.join("AppTranslocation/UUID/d/Waylode.app/Contents/MacOS/waylode");
        std::fs::create_dir_all(translocated_bin.parent().unwrap()).unwrap();
        std::fs::write(&translocated_bin, b"bin").unwrap();
        assert!(app_executable(&TEST_SPEC, &translocated_bin).is_err());

        // A regular file in a non-translocated .app/Contents/MacOS layout passes.
        let normal_bin = root.join("Applications/Waylode.app/Contents/MacOS/waylode");
        std::fs::create_dir_all(normal_bin.parent().unwrap()).unwrap();
        std::fs::write(&normal_bin, b"bin").unwrap();
        assert_eq!(
            app_executable(&TEST_SPEC, &normal_bin).unwrap(),
            normal_bin.to_str().unwrap()
        );
    }

    #[test]
    fn foreign_loaded_label_cannot_be_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("job.plist");
        assert!(configure_at(
            &TEST_SPEC,
            &path,
            Some(&plist_document(&TEST_SPEC, "app")),
            "gui/1",
            |_| Ok(true)
        )
        .unwrap_err()
        .contains("foreign"));
        assert!(!path.exists());
    }

    #[test]
    fn owned_as_accepts_current_and_legacy_owner_markers() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let p1 = root.join("v1.plist");
        let p2 = root.join("v2.plist");
        let p3 = root.join("v3.plist");
        std::fs::write(&p1, legacy_plist("app", "com.gitpulse.test", true)).unwrap();
        std::fs::write(&p2, legacy_plist("app", "dev.vbcr.gitpulse.test", true)).unwrap();
        std::fs::write(&p3, plist_document(&TEST_SPEC, "app")).unwrap();
        assert!(owned_as(&TEST_SPEC, &p1, "com.gitpulse.test").unwrap());
        assert!(owned_as(&TEST_SPEC, &p2, "dev.vbcr.gitpulse.test").unwrap());
        assert!(owned_as(&TEST_SPEC, &p3, TEST_SPEC.label).unwrap());
    }

    #[test]
    fn retire_legacy_stops_and_removes_owned_pre_rename_agents() {
        for (legacy_label, legacy_owner) in [
            ("dev.vbcr.gitpulse.test", true),
            ("com.gitpulse.test", true),
            ("dev.vbcr.gitpulse.test", false),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
            let path = root.join("old.plist");
            std::fs::write(&path, legacy_plist("app", legacy_label, legacy_owner)).unwrap();
            let mut calls = vec![];
            let retired = retire_legacy_at(&TEST_SPEC, &path, legacy_label, "gui/1", |args| {
                calls.push(args.join(" "));
                Ok(true)
            })
            .unwrap();
            assert!(retired);
            assert_eq!(
                calls,
                [
                    format!("print gui/1/{legacy_label}"),
                    format!("bootout gui/1/{legacy_label}")
                ]
            );
            assert!(!path.exists());
            assert!(
                !retire_legacy_at(&TEST_SPEC, &path, legacy_label, "gui/1", |_| {
                    panic!("already gone")
                })
                .unwrap()
            );
        }
    }

    #[test]
    fn retire_legacy_handles_unloaded_bootout_failure_and_foreign_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("old.plist");
        let legacy_label = TEST_SPEC.legacy_labels[0];

        // Unloaded legacy agent is removed without bootout.
        std::fs::write(&path, legacy_plist("app", legacy_label, true)).unwrap();
        let mut calls = vec![];
        assert!(
            retire_legacy_at(&TEST_SPEC, &path, legacy_label, "gui/1", |args| {
                calls.push(args[0].to_string());
                Ok(false)
            })
            .unwrap()
        );
        assert_eq!(calls, ["print"]);
        assert!(!path.exists());

        // Bootout failure preserves the plist on disk.
        std::fs::write(&path, legacy_plist("app", legacy_label, true)).unwrap();
        assert!(
            retire_legacy_at(&TEST_SPEC, &path, legacy_label, "gui/1", |args| {
                if args[0] == "bootout" {
                    Err("launchctl failed".into())
                } else {
                    Ok(true)
                }
            })
            .is_err()
        );
        assert!(path.exists(), "a running agent must keep its plist");

        // Foreign file at legacy path is preserved without invoking launchctl.
        std::fs::write(&path, "foreign").unwrap();
        assert!(
            !retire_legacy_at(&TEST_SPEC, &path, legacy_label, "gui/1", |_| {
                panic!("foreign job")
            })
            .unwrap()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "foreign");

        // Primary label plist is not treated as a legacy agent.
        std::fs::write(&path, plist_document(&TEST_SPEC, "app")).unwrap();
        assert!(
            !retire_legacy_at(&TEST_SPEC, &path, legacy_label, "gui/1", |_| {
                panic!("not the old label")
            })
            .unwrap()
        );
    }
}
