//! Optional per-user launchd registration. No shell, privileged job or keep-alive.
//! Registration is a host concern; DevCouncil's policy stays portable.
use crate::ipc_error::CommandError;
#[cfg(any(target_os = "macos", test))]
use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;
#[cfg(any(target_os = "macos", test))]
const LABEL: &str = "dev.vbcr.waylode.hygiene";
/// Labels before the Waylode rename. An agent still registered under either
/// would start the cleaner beside the new one, so both are retired when the
/// new agent is written, and on every disable.
#[cfg(any(target_os = "macos", test))]
const LEGACY_LABELS: [&str; 2] = ["dev.vbcr.gitpulse.hygiene", "com.gitpulse.hygiene"];
#[cfg(any(target_os = "macos", test))]
const OWNER: &str = "<!-- Waylode repository hygiene v1 -->";
#[cfg(any(target_os = "macos", test))]
const LEGACY_OWNER: &str = "<!-- GitPulse repository hygiene v1 -->";

#[cfg(any(target_os = "macos", test))]
fn app_executable(path: &Path) -> Result<&str, CommandError> {
    let text = path.to_str().ok_or("Application path is not UTF-8")?;
    if !path.is_absolute()
        || text.len() > 4096
        || text.chars().any(char::is_control)
        || !path.parent().is_some_and(|p| p.ends_with("Contents/MacOS"))
        || !path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .is_some_and(|p| p.extension().is_some_and(|e| e == "app"))
    {
        return Err("Closed-app scheduling requires an installed macOS application bundle".into());
    }
    super::tree::no_symlinks(path)?;
    if !std::fs::metadata(path)
        .map_err(|e| e.to_string())?
        .is_file()
    {
        return Err("Application executable is not a regular file".into());
    }
    Ok(text)
}
#[cfg(any(target_os = "macos", test))]
fn plist(executable: &str) -> String {
    let escaped = executable
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;");
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{OWNER}\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>{LABEL}</string>\n<key>ProgramArguments</key><array><string>{escaped}</string><string>--cleaner-due</string></array>\n<key>StartInterval</key><integer>60</integer>\n<key>RunAtLoad</key><true/>\n<key>ProcessType</key><string>Background</string>\n</dict></plist>\n"
    )
}
#[cfg(any(target_os = "macos", test))]
fn owned(path: &Path) -> Result<bool, CommandError> {
    owned_as(path, LABEL)
}
#[cfg(any(target_os = "macos", test))]
fn owned_as(path: &Path, label: &str) -> Result<bool, CommandError> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string().into()),
        Ok(meta) => {
            if !meta.is_file() || meta.len() > 16384 {
                return Err("LaunchAgent is not a bounded regular file".into());
            }
            super::tree::no_symlinks(path)?;
            use std::io::Read;
            let mut text = String::new();
            std::fs::File::open(path)
                .map_err(|e| e.to_string())?
                .take(16385)
                .read_to_string(&mut text)
                .map_err(|e| e.to_string())?;
            let has_owner = text.contains(OWNER) || text.contains(LEGACY_OWNER);
            if text.len() > 16384
                || !has_owner
                || !text.contains(&format!("<string>{label}</string>"))
            {
                return Err("Existing LaunchAgent is not owned by Waylode; preserved it".into());
            }
            Ok(true)
        }
    }
}
#[cfg(target_os = "macos")]
fn location() -> Result<PathBuf, CommandError> {
    location_of(LABEL)
}
#[cfg(target_os = "macos")]
fn location_of(label: &str) -> Result<PathBuf, CommandError> {
    let home = std::env::var_os("HOME").ok_or("Home directory unavailable")?;
    let home = PathBuf::from(home);
    if !home.is_absolute() {
        return Err("Home directory must be absolute".into());
    }
    super::tree::no_symlinks(&home)?;
    Ok(home
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist")))
}
/// Stops and removes the agent registered under `legacy_label`, if Waylode/GitPulse
/// wrote it. Returns whether there was one. Same rules as [`configure_at`]:
/// a file that is not ours is preserved.
#[cfg(any(target_os = "macos", test))]
fn retire_legacy_at(
    path: &Path,
    legacy_label: &str,
    domain: &str,
    mut launch: impl FnMut(&[&str]) -> Result<bool, CommandError>,
) -> Result<bool, CommandError> {
    // A file at the old name that we did not write (or cannot read) is not
    // ours to stop or remove, and is no reason to fail the new agent.
    if !owned_as(path, legacy_label).unwrap_or(false) {
        return Ok(false);
    }
    let target = format!("{domain}/{legacy_label}");
    if launch(&["print", &target])? && !launch(&["bootout", &target])? {
        return Err("The pre-rename LaunchAgent could not be stopped".into());
    }
    if !owned_as(path, legacy_label)? {
        return Err("The pre-rename LaunchAgent changed during removal".into());
    }
    std::fs::remove_file(path).map_err(|e| e.to_string())?;
    Ok(true)
}
#[cfg(target_os = "macos")]
fn launchctl(args: &[&str]) -> Result<bool, CommandError> {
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
/// Re-registers the cleaner when its LaunchAgent starts something other than
/// the running app (moved, translocated, replaced), and says why when it does
/// not. Returns what it found. An absent agent is left absent: registering is
/// the user's choice in Settings.
#[cfg(target_os = "macos")]
pub fn refresh_if_stale() -> Result<crate::desktop::launch_agent::Registration, CommandError> {
    use crate::desktop::launch_agent::{inspect, is_translocated, Registration};
    if !crate::capability_supervisor::global()
        .is_enabled(crate::capability_supervisor::CAP_STORAGE_HYGIENE_BACKGROUND)
    {
        return Ok(Registration::Absent);
    }
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    // An agent from before the rename means the user turned closed-app
    // cleaning on: write the new one first, then retire the old ones, so a
    // failure leaves the cleaner running and never off.
    let has_legacy = LEGACY_LABELS
        .iter()
        .any(|legacy| location_of(legacy).is_ok_and(|p| owned_as(&p, legacy).unwrap_or(false)));
    if has_legacy {
        if is_translocated(&current) {
            return Err("the pre-rename cleaner LaunchAgent is still registered, but this copy runs from a translocated path; move Waylode to Applications and reopen it".into());
        }
        configure(true)?;
        return Ok(Registration::Current);
    }
    let path = location()?;
    if !owned(&path)? {
        return Ok(Registration::Absent);
    }
    let found = inspect(&path, &current)?;
    if let Registration::Stale { registered } = &found {
        if is_translocated(&current) {
            return Err(format!(
                "the cleaner LaunchAgent starts {registered:?}, but this copy runs from a translocated path; move Waylode to Applications and reopen it"
            ).into());
        }
        configure(true).map_err(|error| {
            format!("the cleaner LaunchAgent starts {registered:?} and could not be re-registered: {error}", error = error.message())
        })?;
    }
    Ok(found)
}

pub fn supported() -> bool {
    #[cfg(target_os = "macos")]
    {
        std::env::current_exe().is_ok_and(|p| app_executable(&p).is_ok())
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

pub fn configure(enable: bool) -> Result<(), CommandError> {
    #[cfg(target_os = "macos")]
    {
        let path = location()?;
        let executable = std::env::current_exe().map_err(|e| e.to_string())?;
        let document = if enable {
            Some(plist(app_executable(&executable)?))
        } else {
            None
        };
        // SAFETY: geteuid has no pointers or side effects.
        let domain = format!("gui/{}", unsafe { libc::geteuid() });
        configure_at(&path, document.as_deref(), &domain, launchctl)?;
        // Enabling or disabling both end with no agent under old labels:
        // two agents would run the cleaner twice, and a disabled cleaner must
        // not survive as an old one.
        for legacy in LEGACY_LABELS {
            retire_legacy_at(&location_of(legacy)?, legacy, &domain, launchctl)?;
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        if enable {
            Err("Closed-app scheduling is supported only on macOS".into())
        } else {
            Ok(())
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn configure_at(
    path: &Path,
    document: Option<&str>,
    domain: &str,
    mut launch: impl FnMut(&[&str]) -> Result<bool, CommandError>,
) -> Result<(), CommandError> {
    let exists = owned(path)?;
    if !exists && document.is_none() {
        return Ok(());
    }
    let parent = path.parent().ok_or("Missing LaunchAgent directory")?;
    for ancestor in parent.ancestors() {
        if ancestor.try_exists().map_err(|e| e.to_string())? {
            super::tree::no_symlinks(ancestor)?;
            break;
        }
    }
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    super::tree::no_symlinks(parent)?;
    let target = format!("{domain}/{LABEL}");
    if launch(&["print", &target])? {
        if !exists {
            return Err("A foreign service uses the cleaner label; preserved it".into());
        }
        if !launch(&["bootout", &target])? {
            return Err("LaunchAgent could not be stopped".into());
        }
    }
    if let Some(document) = document {
        devmap_query::write_atomic(path, document.as_bytes()).map_err(|e| e.to_string())?;
        if !launch(&[
            "bootstrap",
            domain,
            path.to_str().ok_or("Invalid LaunchAgent path")?,
        ])? {
            return Err("LaunchAgent could not be loaded".into());
        }
    } else {
        // Authority is already disabled in the saved policy before reaching here.
        if !owned(path)? {
            return Err("LaunchAgent changed during removal".into());
        }
        std::fs::remove_file(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    // Only the macOS-only lint below spawns.
    #[cfg(target_os = "macos")]
    use crate::procguard::LockedSpawn;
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
        for text in ["foreign".to_string(), "x".repeat(16385)] {
            std::fs::write(&path, &text).unwrap();
            assert!(
                configure_at(&path, Some(&plist("app")), "gui/1", |_| panic!(
                    "foreign job"
                ))
                .is_err()
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
        #[cfg(unix)]
        {
            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(root.join("precious"), &path).unwrap();
            assert!(owned(&path).is_err());
        }
    }
    #[test]
    fn registration_and_disable_use_owned_path_and_propagate_failures() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("jobs/job.plist");
        let mut calls = vec![];
        configure_at(&path, Some(&plist("app")), "gui/1", |args| {
            calls.push(args[0].to_string());
            Ok(args[0] != "print")
        })
        .unwrap();
        assert_eq!(calls, ["print", "bootstrap"]);
        assert!(owned(&path).unwrap());
        assert!(configure_at(&path, Some(&plist("new")), "gui/1", |_| Err(
            "launchctl unavailable".into()
        ))
        .is_err());
        calls.clear();
        configure_at(&path, None, "gui/1", |args| {
            calls.push(args[0].to_string());
            Ok(true)
        })
        .unwrap();
        assert_eq!(calls, ["print", "bootout"]);
        assert!(!path.exists());
        configure_at(&path, None, "gui/1", |_| panic!("already absent")).unwrap();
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
        let p1 = root.join("v1.plist");
        let p2 = root.join("v2.plist");
        let p3 = root.join("v3.plist");
        std::fs::write(&p1, legacy_plist("app", "com.gitpulse.hygiene", true)).unwrap();
        std::fs::write(&p2, legacy_plist("app", "dev.vbcr.gitpulse.hygiene", true)).unwrap();
        std::fs::write(&p3, plist("app")).unwrap();
        assert!(owned_as(&p1, "com.gitpulse.hygiene").unwrap());
        assert!(owned_as(&p2, "dev.vbcr.gitpulse.hygiene").unwrap());
        assert!(owned_as(&p3, LABEL).unwrap());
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
            let mut calls = vec![];
            let retired = retire_legacy_at(&path, legacy_label, "gui/1", |args| {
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
            // Idempotent: nothing left to retire, and launchctl is not asked.
            assert!(
                !retire_legacy_at(&path, legacy_label, "gui/1", |_| panic!("already gone"))
                    .unwrap()
            );
        }
    }
    #[test]
    fn an_unloaded_pre_rename_agent_is_just_removed() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("old.plist");
        let legacy_label = LEGACY_LABELS[0];
        std::fs::write(&path, legacy_plist("app", legacy_label, true)).unwrap();
        let mut calls = vec![];
        assert!(retire_legacy_at(&path, legacy_label, "gui/1", |args| {
            calls.push(args[0].to_string());
            Ok(false)
        })
        .unwrap());
        assert_eq!(calls, ["print"]);
        assert!(!path.exists());
    }
    #[test]
    fn a_pre_rename_agent_that_cannot_be_stopped_is_kept() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("old.plist");
        let legacy_label = LEGACY_LABELS[0];
        std::fs::write(&path, legacy_plist("app", legacy_label, true)).unwrap();
        // `launchctl bootout` failing surfaces as an error, as in `configure`.
        assert!(retire_legacy_at(&path, legacy_label, "gui/1", |args| {
            if args[0] == "bootout" {
                Err("launchctl failed".into())
            } else {
                Ok(true)
            }
        })
        .is_err());
        assert!(path.exists(), "a running agent must keep its plist");
    }
    #[test]
    fn a_file_at_the_old_name_that_is_not_gitpulses_is_left_alone() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("old.plist");
        let legacy_label = LEGACY_LABELS[0];
        std::fs::write(&path, "foreign").unwrap();
        assert!(
            !retire_legacy_at(&path, legacy_label, "gui/1", |_| panic!("foreign job")).unwrap()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "foreign");
        // The new agent's own label is not the old one's.
        std::fs::write(&path, plist("app")).unwrap();
        assert!(!retire_legacy_at(&path, legacy_label, "gui/1", |_| panic!(
            "not the old label"
        ))
        .unwrap());
    }
    #[test]
    fn debug_executables_and_foreign_loaded_labels_cannot_be_scheduled() {
        assert!(app_executable(Path::new("/tmp/gitpulse")).is_err());
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let path = root.join("job.plist");
        assert!(
            configure_at(&path, Some(&plist("app")), "gui/1", |_| Ok(true))
                .unwrap_err()
                .contains("foreign")
        );
        assert!(!path.exists());
    }
}
