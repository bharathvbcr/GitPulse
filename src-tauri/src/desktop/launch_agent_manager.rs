//! Shared macOS per-user `LaunchAgent` lifecycle manager and `/bin/launchctl` runner.
//!
//! Unifies executable validation (including Gatekeeper `AppTranslocation`
//! rejection), XML plist generation, ownership verification, atomic writes,
//! `launchctl` sequencing (`print` -> `bootout` -> `write_atomic` -> `bootstrap`),
//! stale-registration refresh, and legacy label retirement behind a single
//! testable [`LaunchAgentManager`] parameterized by [`LaunchctlRunner`].

use crate::desktop::launch_agent::{inspect, is_translocated, Registration};
use crate::engine::process::{capture_command, CapturedOutput};
use crate::ipc_error::CommandError;
use std::path::Path;
#[cfg(any(target_os = "macos", test))]
use std::path::PathBuf;
use std::time::Duration;

/// Maximum byte size accepted when reading an existing LaunchAgent plist.
pub const MAX_PLIST_BYTES: u64 = 16 * 1024;

/// Timeout applied to every `/bin/launchctl` subprocess invocation.
const LAUNCHCTL_TIMEOUT: Duration = Duration::from_secs(5);

/// Abstraction over `/bin/launchctl` operations so LaunchAgent lifecycle logic
/// can be unit-tested without spawning subprocesses.
pub trait LaunchctlRunner {
    /// Checks whether `target` (e.g. `"gui/501/dev.vbcr.waylode.awake"`) is
    /// currently loaded in `launchd`. Returns `Ok(false)` when `launchd`
    /// explicitly reports `"Could not find service"`.
    fn print(&self, target: &str) -> Result<bool, CommandError>;

    /// Unloads a loaded service identified by `target`.
    fn bootout(&self, target: &str) -> Result<bool, CommandError>;

    /// Unloads a legacy plist by path (`launchctl bootout <domain> <plist>`),
    /// treating already-unloaded exit codes (3/5) and messages as `Ok(())`.
    fn bootout_plist(&self, domain: &str, plist: &Path) -> Result<(), CommandError>;

    /// Loads `plist` into `domain` (`launchctl bootstrap <domain> <plist>`).
    fn bootstrap(&self, domain: &str, plist: &Path) -> Result<bool, CommandError>;
}

/// Production [`LaunchctlRunner`] backed by `/bin/launchctl` via
/// [`crate::engine::process::capture_command`] with a 5-second timeout.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemLaunchctl;

impl SystemLaunchctl {
    fn run_checked(&self, args: &[&str]) -> Result<CapturedOutput, CommandError> {
        capture_command("/bin/launchctl", args, None, LAUNCHCTL_TIMEOUT, &[])
    }

    fn interpret_print_output(output: &CapturedOutput) -> Result<bool, CommandError> {
        if output.success {
            return Ok(true);
        }
        // launchctl identifies an absent service explicitly. Other failures
        // (permissions, invalid GUI domain, timeout) remain errors.
        if output.stderr_text().contains("Could not find service") {
            return Ok(false);
        }
        Err(format!(
            "launchctl failed: {}",
            output.stderr_text().chars().take(1024).collect::<String>()
        )
        .into())
    }

    fn interpret_mutation_output(output: &CapturedOutput) -> Result<bool, CommandError> {
        if output.success {
            return Ok(true);
        }
        Err(format!(
            "launchctl failed: {}",
            output.stderr_text().chars().take(1024).collect::<String>()
        )
        .into())
    }

    fn interpret_bootout_plist_output(
        plist: &Path,
        output: &CapturedOutput,
    ) -> Result<(), CommandError> {
        if output.success {
            return Ok(());
        }
        let stderr = output.stderr_text();
        let stdout = output.stdout_text();
        let combined = format!("{stderr} {stdout}");
        let lower = combined.to_ascii_lowercase();
        // launchctl returns exit 3 (ESRCH) or 5 (EIO) / "Could not find service"
        // when the plist exists on disk but is not currently loaded in launchd.
        if matches!(output.status_code, 3 | 5)
            || lower.contains("could not find service")
            || lower.contains("no such process")
        {
            return Ok(());
        }
        Err(format!(
            "launchctl bootout failed for {}: {}",
            plist.display(),
            combined.trim()
        )
        .into())
    }
}

impl LaunchctlRunner for SystemLaunchctl {
    fn print(&self, target: &str) -> Result<bool, CommandError> {
        let output = self.run_checked(&["print", target])?;
        Self::interpret_print_output(&output)
    }

    fn bootout(&self, target: &str) -> Result<bool, CommandError> {
        let output = self.run_checked(&["bootout", target])?;
        Self::interpret_mutation_output(&output)
    }

    fn bootout_plist(&self, domain: &str, plist: &Path) -> Result<(), CommandError> {
        let Some(path_str) = plist.to_str() else {
            return Err(
                format!("legacy plist path is not valid UTF-8: {}", plist.display()).into(),
            );
        };
        let output = self
            .run_checked(&["bootout", domain, path_str])
            .map_err(|e| {
                format!(
                    "launchctl bootout failed for {}: {}",
                    plist.display(),
                    e.message()
                )
            })?;
        Self::interpret_bootout_plist_output(plist, &output)
    }

    fn bootstrap(&self, domain: &str, plist: &Path) -> Result<bool, CommandError> {
        let path_str = plist.to_str().ok_or("Invalid LaunchAgent path")?;
        let output = self.run_checked(&["bootstrap", domain, path_str])?;
        Self::interpret_mutation_output(&output)
    }
}

/// Static configuration describing a per-user macOS LaunchAgent managed by Waylode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchAgentDescriptor {
    /// Reverse-DNS LaunchAgent label (e.g. `"dev.vbcr.waylode.awake"`).
    pub label: &'static str,
    /// Ownership XML comment embedded in newly generated plists.
    pub owner_marker: &'static str,
    /// Pre-rename ownership XML comments still accepted as owned by Waylode.
    pub legacy_owner_markers: &'static [&'static str],
    /// Pre-rename LaunchAgent labels to retire after installing or disabling.
    pub legacy_labels: &'static [&'static str],
    /// CLI arguments appended after the executable in `ProgramArguments`.
    pub program_args: &'static [&'static str],
    /// `StartInterval` in seconds.
    pub start_interval_secs: u64,
    /// Human-readable feature label for lifecycle error messages
    /// (e.g. `"Keep Awake backstop"` or `"cleaner"`).
    pub feature_name: &'static str,
    /// Subject phrase used in bundle/platform requirement error messages
    /// (e.g. `"Keep Awake backstop LaunchAgent"` or `"Closed-app scheduling"`).
    pub requirement_subject: &'static str,
}

/// Registration status for a managed LaunchAgent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LaunchAgentStatus {
    pub installed: bool,
    pub current: bool,
}

/// Lifecycle manager for a per-user macOS LaunchAgent.
#[derive(Debug, Clone, Copy)]
pub struct LaunchAgentManager<R: LaunchctlRunner> {
    descriptor: LaunchAgentDescriptor,
    runner: R,
}

impl LaunchAgentManager<SystemLaunchctl> {
    /// Creates a manager backed by the production [`SystemLaunchctl`] runner.
    pub const fn system(descriptor: LaunchAgentDescriptor) -> Self {
        Self {
            descriptor,
            runner: SystemLaunchctl,
        }
    }
}

impl<R: LaunchctlRunner> LaunchAgentManager<R> {
    /// Creates a manager with an explicit [`LaunchctlRunner`] (for tests or custom runners).
    pub const fn new(descriptor: LaunchAgentDescriptor, runner: R) -> Self {
        Self { descriptor, runner }
    }

    /// Returns the descriptor configured for this manager.
    pub const fn descriptor(&self) -> &LaunchAgentDescriptor {
        &self.descriptor
    }

    /// Returns a reference to the underlying [`LaunchctlRunner`].
    pub const fn runner(&self) -> &R {
        &self.runner
    }

    /// Returns the plist filename (`"{label}.plist"`).
    pub fn plist_filename(&self) -> String {
        format!("{}.plist", self.descriptor.label)
    }

    /// Escapes XML special characters for plist `<string>` values.
    fn xml_escape(value: &str) -> String {
        value
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    }

    /// Builds the `launchd` XML property list document for `executable`.
    pub fn plist_document(&self, executable: &str) -> String {
        let mut program_arguments = format!("<string>{}</string>", Self::xml_escape(executable));
        for arg in self.descriptor.program_args {
            program_arguments.push_str(&format!("<string>{}</string>", Self::xml_escape(arg)));
        }
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             {owner}\n\
             <plist version=\"1.0\"><dict>\n\
             <key>Label</key><string>{label}</string>\n\
             <key>ProgramArguments</key><array>{program_arguments}</array>\n\
             <key>StartInterval</key><integer>{interval}</integer>\n\
             <key>RunAtLoad</key><true/>\n\
             <key>ProcessType</key><string>Background</string>\n\
             </dict></plist>\n",
            owner = self.descriptor.owner_marker,
            label = self.descriptor.label,
            interval = self.descriptor.start_interval_secs,
        )
    }

    /// Validates that `path` is an installed, non-translocated, symlink-free
    /// macOS `.app` bundle executable suitable for LaunchAgent registration.
    pub fn validate_executable<'a>(&self, path: &'a Path) -> Result<&'a str, CommandError> {
        let text = path.to_str().ok_or("Application path is not UTF-8")?;
        if !path.is_absolute()
            || text.len() > 4096
            || text.chars().any(char::is_control)
            || is_translocated(path)
            || !path.parent().is_some_and(|p| p.ends_with("Contents/MacOS"))
            || !path
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
                .is_some_and(|p| p.extension().is_some_and(|e| e == "app"))
        {
            return Err(format!(
                "{} requires an installed macOS application bundle",
                self.descriptor.requirement_subject
            )
            .into());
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

    /// Returns whether `executable` is eligible for LaunchAgent registration.
    pub fn supported_for_executable(&self, executable: &Path) -> bool {
        self.validate_executable(executable).is_ok()
    }

    /// Checks whether `path` is a bounded regular plist owned by this manager
    /// under its primary label. Returns `Ok(false)` when absent and `Err` when
    /// a foreign, symlinked, or oversized file occupies `path`.
    pub fn owned(&self, path: &Path) -> Result<bool, CommandError> {
        self.owned_as(path, self.descriptor.label)
    }

    /// Checks whether `path` is a bounded regular plist owned by this manager
    /// (current or legacy owner marker) for `label`.
    pub fn owned_as(&self, path: &Path, label: &str) -> Result<bool, CommandError> {
        match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.to_string().into()),
            Ok(meta) => {
                if !meta.is_file() || meta.len() > MAX_PLIST_BYTES {
                    return Err(format!(
                        "{} LaunchAgent is not a bounded regular file",
                        self.descriptor.feature_name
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
                let has_owner = text.contains(self.descriptor.owner_marker)
                    || self
                        .descriptor
                        .legacy_owner_markers
                        .iter()
                        .any(|marker| text.contains(marker));
                if text.len() as u64 > MAX_PLIST_BYTES
                    || !has_owner
                    || !text.contains(&format!("<string>{label}</string>"))
                {
                    return Err(format!(
                        "Existing LaunchAgent is not owned by Waylode ({}); preserved it",
                        self.descriptor.feature_name
                    )
                    .into());
                }
                Ok(true)
            }
        }
    }

    /// Inspects whether the LaunchAgent in `launch_agents_dir` is installed
    /// and points at `current_exe`.
    pub fn status_in(
        &self,
        launch_agents_dir: &Path,
        current_exe: Option<&Path>,
    ) -> LaunchAgentStatus {
        let path = launch_agents_dir.join(self.plist_filename());
        let Ok(is_ours) = self.owned(&path) else {
            return LaunchAgentStatus {
                installed: path.exists(),
                current: false,
            };
        };
        if !is_ours {
            return LaunchAgentStatus::default();
        }
        let current =
            current_exe.and_then(|exe| inspect(&path, exe).ok()) == Some(Registration::Current);
        LaunchAgentStatus {
            installed: true,
            current,
        }
    }

    /// Installs/updates (`document = Some(_)`) or unloads/removes (`document = None`)
    /// the plist at `path` in `domain`, preserving foreign files and loaded services.
    pub fn configure_at(
        &self,
        path: &Path,
        document: Option<&str>,
        domain: &str,
    ) -> Result<(), CommandError> {
        let exists = self.owned(path)?;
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

        let target = format!("{domain}/{}", self.descriptor.label);
        if self.runner.print(&target)? {
            if !exists {
                return Err(format!(
                    "A foreign service uses the {} label; preserved it",
                    self.descriptor.feature_name
                )
                .into());
            }
            if !self.runner.bootout(&target)? {
                return Err(format!(
                    "{} LaunchAgent could not be stopped",
                    self.descriptor.feature_name
                )
                .into());
            }
        }
        if let Some(document) = document {
            devmap_query::write_atomic(path, document.as_bytes()).map_err(|e| e.to_string())?;
            if !self.runner.bootstrap(domain, path)? {
                return Err(format!(
                    "{} LaunchAgent could not be loaded",
                    self.descriptor.feature_name
                )
                .into());
            }
        } else {
            if !self.owned(path)? {
                return Err(format!(
                    "{} LaunchAgent changed during removal",
                    self.descriptor.feature_name
                )
                .into());
            }
            std::fs::remove_file(path).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Configures the agent inside `launch_agents_dir` and then retires any
    /// legacy labels declared on [`LaunchAgentDescriptor::legacy_labels`].
    pub fn configure_in(
        &self,
        launch_agents_dir: &Path,
        enable: bool,
        executable: &Path,
        domain: &str,
    ) -> Result<(), CommandError> {
        let path = launch_agents_dir.join(self.plist_filename());
        let document = if enable {
            Some(self.plist_document(self.validate_executable(executable)?))
        } else {
            None
        };
        self.configure_at(&path, document.as_deref(), domain)?;
        self.retire_legacy(launch_agents_dir, domain)?;
        Ok(())
    }

    /// Stops and removes a single legacy LaunchAgent plist at `path` if owned by
    /// Waylode/GitPulse under `legacy_label`. Foreign files are left untouched.
    pub fn retire_legacy_at(
        &self,
        path: &Path,
        legacy_label: &str,
        domain: &str,
    ) -> Result<bool, CommandError> {
        if !self.owned_as(path, legacy_label).unwrap_or(false) {
            return Ok(false);
        }
        let target = format!("{domain}/{legacy_label}");
        if self.runner.print(&target)? && !self.runner.bootout(&target)? {
            return Err("The pre-rename LaunchAgent could not be stopped".into());
        }
        if !self.owned_as(path, legacy_label)? {
            return Err("The pre-rename LaunchAgent changed during removal".into());
        }
        std::fs::remove_file(path).map_err(|e| e.to_string())?;
        Ok(true)
    }

    /// Retires all legacy LaunchAgent labels in `launch_agents_dir`, returning
    /// the number of legacy plists removed.
    pub fn retire_legacy(
        &self,
        launch_agents_dir: &Path,
        domain: &str,
    ) -> Result<usize, CommandError> {
        let mut retired = 0usize;
        for legacy in self.descriptor.legacy_labels {
            let legacy_path = launch_agents_dir.join(format!("{legacy}.plist"));
            if self.retire_legacy_at(&legacy_path, legacy, domain)? {
                retired += 1;
            }
        }
        Ok(retired)
    }

    /// Refreshes an already-installed LaunchAgent (or migrates a legacy-label
    /// agent) in `launch_agents_dir` if it points elsewhere than `current_exe`.
    pub fn refresh_if_stale_in(
        &self,
        launch_agents_dir: &Path,
        current_exe: &Path,
        domain: &str,
    ) -> Result<Registration, CommandError> {
        let has_legacy = self.descriptor.legacy_labels.iter().any(|legacy| {
            let p = launch_agents_dir.join(format!("{legacy}.plist"));
            self.owned_as(&p, legacy).unwrap_or(false)
        });
        if has_legacy {
            if is_translocated(current_exe) {
                return Err(format!(
                    "the pre-rename {} LaunchAgent is still registered, but this copy runs from a translocated path; move Waylode to Applications and reopen it",
                    self.descriptor.feature_name
                )
                .into());
            }
            self.configure_in(launch_agents_dir, true, current_exe, domain)?;
            return Ok(Registration::Current);
        }

        let path = launch_agents_dir.join(self.plist_filename());
        if !self.owned(&path)? {
            return Ok(Registration::Absent);
        }
        let found = inspect(&path, current_exe)?;
        if let Registration::Stale { registered } = &found {
            if is_translocated(current_exe) {
                return Err(format!(
                    "the {} LaunchAgent starts {registered:?}, but this copy runs from a translocated path; move Waylode to Applications and reopen it",
                    self.descriptor.feature_name
                )
                .into());
            }
            self.configure_in(launch_agents_dir, true, current_exe, domain)
                .map_err(|error| {
                    format!(
                        "the {} LaunchAgent starts {registered:?} and could not be re-registered: {}",
                        self.descriptor.feature_name,
                        error.message()
                    )
                })?;
        }
        Ok(found)
    }

    /// Whether the running executable is eligible to register this LaunchAgent on this OS.
    pub fn supported(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            std::env::current_exe().is_ok_and(|p| self.supported_for_executable(&p))
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    /// Inspects whether this LaunchAgent is installed and points at the running executable.
    pub fn status(&self) -> LaunchAgentStatus {
        #[cfg(target_os = "macos")]
        {
            let Ok(dir) = default_launch_agents_dir() else {
                return LaunchAgentStatus::default();
            };
            let exe = std::env::current_exe().ok();
            self.status_in(&dir, exe.as_deref())
        }
        #[cfg(not(target_os = "macos"))]
        {
            LaunchAgentStatus::default()
        }
    }

    /// Installs/loads (`enable = true`) or unloads/removes (`enable = false`) this LaunchAgent.
    pub fn configure(&self, enable: bool) -> Result<(), CommandError> {
        #[cfg(target_os = "macos")]
        {
            let dir = default_launch_agents_dir()?;
            let executable = std::env::current_exe().map_err(|e| e.to_string())?;
            let domain = current_gui_domain();
            self.configure_in(&dir, enable, &executable, &domain)
        }
        #[cfg(not(target_os = "macos"))]
        {
            if enable {
                Err(format!(
                    "{} is supported only on macOS",
                    self.descriptor.requirement_subject
                )
                .into())
            } else {
                Ok(())
            }
        }
    }

    /// Refreshes an already-installed LaunchAgent if the app moved on disk.
    pub fn refresh_if_stale(&self) -> Result<Registration, CommandError> {
        #[cfg(target_os = "macos")]
        {
            let dir = default_launch_agents_dir()?;
            let current = std::env::current_exe().map_err(|e| e.to_string())?;
            let domain = current_gui_domain();
            self.refresh_if_stale_in(&dir, &current, &domain)
        }
        #[cfg(not(target_os = "macos"))]
        {
            Ok(Registration::Absent)
        }
    }
}

#[cfg(target_os = "macos")]
fn default_launch_agents_dir() -> Result<PathBuf, CommandError> {
    let home = std::env::var_os("HOME").ok_or("Home directory unavailable")?;
    let home = PathBuf::from(home);
    if !home.is_absolute() {
        return Err("Home directory must be absolute".into());
    }
    crate::storage::hygiene::tree::no_symlinks(&home)?;
    Ok(home.join("Library/LaunchAgents"))
}

#[cfg(target_os = "macos")]
fn current_gui_domain() -> String {
    // SAFETY: `geteuid` has no preconditions or side effects.
    format!("gui/{}", unsafe { libc::geteuid() })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashSet;

    /// In-memory fake [`LaunchctlRunner`] for deterministic lifecycle unit tests.
    #[derive(Default)]
    pub(crate) struct FakeLaunchctl {
        pub calls: RefCell<Vec<String>>,
        pub loaded: RefCell<HashSet<String>>,
        pub fail_print: bool,
        pub fail_bootout: bool,
        pub bootout_returns_false: bool,
        pub fail_bootstrap: bool,
        pub bootstrap_returns_false: bool,
    }

    impl FakeLaunchctl {
        pub(crate) fn with_loaded(targets: &[&str]) -> Self {
            let fake = Self::default();
            for target in targets {
                fake.loaded.borrow_mut().insert((*target).to_string());
            }
            fake
        }

        pub(crate) fn take_calls(&self) -> Vec<String> {
            std::mem::take(&mut *self.calls.borrow_mut())
        }
    }

    impl LaunchctlRunner for FakeLaunchctl {
        fn print(&self, target: &str) -> Result<bool, CommandError> {
            self.calls.borrow_mut().push(format!("print {target}"));
            if self.fail_print {
                return Err("launchctl print failed".into());
            }
            Ok(self.loaded.borrow().contains(target))
        }

        fn bootout(&self, target: &str) -> Result<bool, CommandError> {
            self.calls.borrow_mut().push(format!("bootout {target}"));
            if self.fail_bootout {
                return Err("launchctl bootout failed".into());
            }
            if self.bootout_returns_false {
                return Ok(false);
            }
            self.loaded.borrow_mut().remove(target);
            Ok(true)
        }

        fn bootout_plist(&self, domain: &str, plist: &Path) -> Result<(), CommandError> {
            self.calls
                .borrow_mut()
                .push(format!("bootout_plist {domain} {}", plist.display()));
            if self.fail_bootout {
                return Err("launchctl bootout_plist failed".into());
            }
            Ok(())
        }

        fn bootstrap(&self, domain: &str, plist: &Path) -> Result<bool, CommandError> {
            self.calls
                .borrow_mut()
                .push(format!("bootstrap {domain} {}", plist.display()));
            if self.fail_bootstrap {
                return Err("launchctl bootstrap failed".into());
            }
            if self.bootstrap_returns_false {
                return Ok(false);
            }
            if let Some(stem) = plist.file_stem().and_then(|s| s.to_str()) {
                self.loaded.borrow_mut().insert(format!("{domain}/{stem}"));
            }
            Ok(true)
        }
    }

    const TEST_DESCRIPTOR: LaunchAgentDescriptor = LaunchAgentDescriptor {
        label: "dev.vbcr.waylode.hygiene",
        owner_marker: "<!-- Waylode repository hygiene v1 -->",
        legacy_owner_markers: &["<!-- GitPulse repository hygiene v1 -->"],
        legacy_labels: &["dev.vbcr.gitpulse.hygiene", "com.gitpulse.hygiene"],
        program_args: &["--cleaner-due"],
        start_interval_secs: 60,
        feature_name: "cleaner",
        requirement_subject: "Closed-app scheduling",
    };

    fn make_bundle_exe(root: &Path, relative_bundle: &str) -> PathBuf {
        let exe = root.join(relative_bundle).join("Contents/MacOS/waylode");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"#!/bin/sh\n").unwrap();
        exe
    }

    #[test]
    fn generated_plists_match_awake_and_hygiene_output_byte_for_byte() {
        let exe = "/Applications/Waylode & Co.app/Contents/MacOS/waylode";
        let awake_xml = crate::desktop::awake::backstop::plist_document(exe);
        let expected_awake = concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!-- Waylode awake backstop v1 -->\n",
            "<plist version=\"1.0\"><dict>\n",
            "<key>Label</key><string>dev.vbcr.waylode.awake</string>\n",
            "<key>ProgramArguments</key><array><string>/Applications/Waylode &amp; Co.app/Contents/MacOS/waylode</string><string>--awake-backstop</string></array>\n",
            "<key>StartInterval</key><integer>60</integer>\n",
            "<key>RunAtLoad</key><true/>\n",
            "<key>ProcessType</key><string>Background</string>\n",
            "</dict></plist>\n",
        );
        assert_eq!(awake_xml, expected_awake);

        let hygiene_xml =
            LaunchAgentManager::new(TEST_DESCRIPTOR, FakeLaunchctl::default()).plist_document(exe);
        let expected_hygiene = concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!-- Waylode repository hygiene v1 -->\n",
            "<plist version=\"1.0\"><dict>\n",
            "<key>Label</key><string>dev.vbcr.waylode.hygiene</string>\n",
            "<key>ProgramArguments</key><array><string>/Applications/Waylode &amp; Co.app/Contents/MacOS/waylode</string><string>--cleaner-due</string></array>\n",
            "<key>StartInterval</key><integer>60</integer>\n",
            "<key>RunAtLoad</key><true/>\n",
            "<key>ProcessType</key><string>Background</string>\n",
            "</dict></plist>\n",
        );
        assert_eq!(hygiene_xml, expected_hygiene);
    }

    #[test]
    fn validate_executable_accepts_installed_bundle_and_rejects_translocated_or_debug_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let mgr = LaunchAgentManager::new(TEST_DESCRIPTOR, FakeLaunchctl::default());

        let installed = make_bundle_exe(&root, "Applications/Waylode.app");
        assert!(mgr.supported_for_executable(&installed));

        let translocated = make_bundle_exe(
            &root,
            "private/var/folders/xx/AppTranslocation/ABCD/d/Waylode.app",
        );
        assert!(!mgr.supported_for_executable(&translocated));
        assert!(mgr.validate_executable(&translocated).is_err());

        let debug = root.join("target/debug/waylode");
        std::fs::create_dir_all(debug.parent().unwrap()).unwrap();
        std::fs::write(&debug, b"bin").unwrap();
        assert!(!mgr.supported_for_executable(&debug));
    }

    #[test]
    fn enable_reconfigure_disable_and_status_lifecycle_against_fake_runner() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let agents_dir = root.join("LaunchAgents");
        let exe_v1 = make_bundle_exe(&root, "Applications/Waylode.app");
        let exe_v2 = make_bundle_exe(&root, "Applications/Waylode-v2.app");
        let mgr = LaunchAgentManager::new(TEST_DESCRIPTOR, FakeLaunchctl::default());

        // Initially absent.
        assert_eq!(
            mgr.status_in(&agents_dir, Some(&exe_v1)),
            LaunchAgentStatus {
                installed: false,
                current: false,
            }
        );

        // Enable installs and bootstraps.
        mgr.configure_in(&agents_dir, true, &exe_v1, "gui/501")
            .unwrap();
        let plist_path = agents_dir.join("dev.vbcr.waylode.hygiene.plist");
        assert_eq!(
            mgr.runner.take_calls(),
            vec![
                "print gui/501/dev.vbcr.waylode.hygiene".to_string(),
                format!("bootstrap gui/501 {}", plist_path.display()),
            ]
        );
        assert_eq!(
            mgr.status_in(&agents_dir, Some(&exe_v1)),
            LaunchAgentStatus {
                installed: true,
                current: true,
            }
        );
        assert_eq!(
            mgr.status_in(&agents_dir, Some(&exe_v2)),
            LaunchAgentStatus {
                installed: true,
                current: false,
            }
        );

        // Stale refresh re-registers with bootout -> write_atomic -> bootstrap.
        let reg = mgr
            .refresh_if_stale_in(&agents_dir, &exe_v2, "gui/501")
            .unwrap();
        assert!(matches!(reg, Registration::Stale { .. }));
        assert_eq!(
            mgr.runner.take_calls(),
            vec![
                "print gui/501/dev.vbcr.waylode.hygiene".to_string(),
                "bootout gui/501/dev.vbcr.waylode.hygiene".to_string(),
                format!("bootstrap gui/501 {}", plist_path.display()),
            ]
        );
        assert_eq!(
            mgr.status_in(&agents_dir, Some(&exe_v2)),
            LaunchAgentStatus {
                installed: true,
                current: true,
            }
        );

        // Refresh when current is a no-op.
        assert_eq!(
            mgr.refresh_if_stale_in(&agents_dir, &exe_v2, "gui/501")
                .unwrap(),
            Registration::Current
        );
        assert!(mgr.runner.take_calls().is_empty());

        // Disable unloads and removes the plist.
        mgr.configure_in(&agents_dir, false, &exe_v2, "gui/501")
            .unwrap();
        assert_eq!(
            mgr.runner.take_calls(),
            vec![
                "print gui/501/dev.vbcr.waylode.hygiene".to_string(),
                "bootout gui/501/dev.vbcr.waylode.hygiene".to_string(),
            ]
        );
        assert!(!plist_path.exists());
    }

    #[test]
    fn refresh_if_stale_migrates_legacy_agent_and_rejects_translocated_copy() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(temp.path()).unwrap();
        let agents_dir = root.join("LaunchAgents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let exe = make_bundle_exe(&root, "Applications/Waylode.app");
        let translocated = make_bundle_exe(
            &root,
            "private/var/folders/aa/AppTranslocation/1234/d/Waylode.app",
        );

        let fake = FakeLaunchctl::with_loaded(&["gui/501/dev.vbcr.gitpulse.hygiene"]);
        let mgr = LaunchAgentManager::new(TEST_DESCRIPTOR, fake);

        let legacy_path = agents_dir.join("dev.vbcr.gitpulse.hygiene.plist");
        let legacy_doc = mgr
            .plist_document("/Applications/GitPulse.app/Contents/MacOS/gitpulse")
            .replace(TEST_DESCRIPTOR.label, "dev.vbcr.gitpulse.hygiene")
            .replace(
                TEST_DESCRIPTOR.owner_marker,
                TEST_DESCRIPTOR.legacy_owner_markers[0],
            );
        std::fs::write(&legacy_path, &legacy_doc).unwrap();

        // Translocated copy must refuse to migrate legacy agent.
        let err = mgr
            .refresh_if_stale_in(&agents_dir, &translocated, "gui/501")
            .unwrap_err();
        assert!(err.contains("translocated"));
        assert!(legacy_path.exists());

        // Installed copy installs the new agent first, then retires the legacy one.
        let reg = mgr
            .refresh_if_stale_in(&agents_dir, &exe, "gui/501")
            .unwrap();
        assert_eq!(reg, Registration::Current);
        let new_path = agents_dir.join("dev.vbcr.waylode.hygiene.plist");
        assert!(new_path.exists());
        assert!(!legacy_path.exists());
        assert_eq!(
            mgr.runner.take_calls(),
            vec![
                "print gui/501/dev.vbcr.waylode.hygiene".to_string(),
                format!("bootstrap gui/501 {}", new_path.display()),
                "print gui/501/dev.vbcr.gitpulse.hygiene".to_string(),
                "bootout gui/501/dev.vbcr.gitpulse.hygiene".to_string(),
            ]
        );
    }

    #[test]
    fn system_launchctl_bootout_plist_output_handles_unloaded_exit_codes_and_errors() {
        let plist = Path::new("/Users/test/Library/LaunchAgents/GitPulse.plist");
        let make_output =
            |success: bool, status_code: i32, stdout: &str, stderr: &str| CapturedOutput {
                success,
                status_code,
                stdout: stdout.as_bytes().to_vec(),
                stderr: stderr.as_bytes().to_vec(),
            };

        assert!(SystemLaunchctl::interpret_bootout_plist_output(
            plist,
            &make_output(true, 0, "", "")
        )
        .is_ok());
        assert!(SystemLaunchctl::interpret_bootout_plist_output(
            plist,
            &make_output(false, 3, "", "Boot-out failed: 3: No such process")
        )
        .is_ok());
        assert!(SystemLaunchctl::interpret_bootout_plist_output(
            plist,
            &make_output(false, 5, "", "Boot-out failed: 5: Input/output error")
        )
        .is_ok());
        assert!(SystemLaunchctl::interpret_bootout_plist_output(
            plist,
            &make_output(false, 113, "", "Could not find service")
        )
        .is_ok());
        assert!(SystemLaunchctl::interpret_bootout_plist_output(
            plist,
            &make_output(false, 1, "no such process", "")
        )
        .is_ok());

        let err = SystemLaunchctl::interpret_bootout_plist_output(
            plist,
            &make_output(false, 1, "", "Operation not permitted"),
        )
        .unwrap_err();
        assert!(err.contains("launchctl bootout failed"));
        assert!(err.contains("Operation not permitted"));
    }
}
