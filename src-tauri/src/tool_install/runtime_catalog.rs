// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The ordinary programs Waylode works with (git, gh, compilers, agent CLIs):
//! whether each is here, and how to install one that is not.
//!
//! Every command is a constant of this file; nothing the page sends becomes
//! part of one. Only four can be started from the app: `brew install`,
//! `npm install -g`, and Apple's `xcode-select --install`. Anything that needs
//! administrator rights, or that pipes a download into a shell, is shown to be
//! copied and never run.
//!
//! [`run_install`] asks through `confirm`, which in production is a dialog the
//! system draws and the page cannot answer (`desktop::confirm::native`). The
//! dialog shows the command with the program's full path, and exactly that runs.

use super::InstallRun;
use crate::devmap::integrate::IntegrationHost;
use crate::engine::git_cli::{git_preflight, GitPreflightStatus};
use crate::engine::process;
use crate::github::{gh_cli_reported_present, gh_unavailable_reason, probe_gh_cli};
use crate::procguard::sandbox::probe_sandbox_support;
use crate::tool_capability;
use serde::{Deserialize, Serialize};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Wall-clock budget for one package-manager install.
const INSTALL_DEADLINE: Duration = Duration::from_secs(10 * 60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_OUTPUT_CAP: usize = 8 * 1024;
/// The longest failure line handed to the page.
const REASON_MAX_CHARS: usize = 400;

/// Apart from the companion tools' own flag, so that starting or cancelling one
/// kind of install never reaches the other.
static CANCEL: AtomicBool = AtomicBool::new(false);

fn cancelled() -> bool {
    CANCEL.load(Ordering::SeqCst)
}

/// Stops the running [`run_install`], if there is one. Best-effort.
pub fn request_cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeDepId {
    Git,
    Gh,
    Cargo,
    CCompiler,
    Go,
    Bwrap,
    Claude,
    Codex,
}

impl RuntimeDepId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Gh => "gh",
            Self::Cargo => "cargo",
            Self::CCompiler => "c_compiler",
            Self::Go => "go",
            Self::Bwrap => "bwrap",
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Git => "Git",
            Self::Gh => "GitHub CLI",
            Self::Cargo => "Rust and Cargo",
            Self::CCompiler => "C compiler",
            Self::Go => "Go",
            Self::Bwrap => "Bubblewrap",
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
        }
    }

    /// What Waylode uses it for.
    pub fn purpose(self) -> &'static str {
        match self {
            Self::Git => "Everything Waylode does in a repository.",
            Self::Gh => "Pull requests, issues and Actions on GitHub.",
            Self::Cargo => "Building DevMap from source.",
            Self::CCompiler => "Building DevMap from source.",
            Self::Go => "Building Manvi from source.",
            Self::Bwrap => "Running agents in a sandbox on Linux.",
            Self::Claude => "Starting Claude Code sessions.",
            Self::Codex => "Starting Codex sessions.",
        }
    }

    /// The programs worth listing on `os` (`std::env::consts::OS`).
    pub fn for_os(os: &str) -> Vec<Self> {
        let mut deps = vec![Self::Git, Self::Gh, Self::Cargo, Self::CCompiler, Self::Go];
        if os == "linux" {
            deps.push(Self::Bwrap);
        }
        deps.extend([Self::Claude, Self::Codex]);
        deps
    }
}

/// How one program is installed on this system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeDepPlan {
    /// The command to run or copy; `None` when there is none to offer.
    pub command: Option<String>,
    /// Whether [`run_install`] may start it.
    pub runnable: bool,
    /// Why it is only to be copied; `None` exactly when `runnable`.
    pub manual_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeDepStatus {
    pub id: RuntimeDepId,
    pub label: String,
    pub purpose: String,
    /// False only when nothing by that name was found.
    pub found: bool,
    /// Found, and usable as far as was checked.
    pub satisfies: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    /// What is wrong with one that was found but does not satisfy.
    pub note: Option<String>,
    pub plan: RuntimeDepPlan,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeDepsPreflightReport {
    pub dependencies: Vec<RuntimeDepStatus>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeInstallResult {
    /// The installer finished and the program is found.
    Installed,
    /// Apple's own installer is open; what it does is not seen here.
    Opened,
    /// The person answered No, or the dialog couldn't be drawn.
    Declined,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeDepInstallOutcome {
    pub dep: RuntimeDepId,
    pub result: RuntimeInstallResult,
    /// What to tell the person; `None` when it was installed.
    pub reason: Option<String>,
    /// Probed again after an installer ran; `None` when none did.
    pub status: Option<RuntimeDepStatus>,
}

/// Who a runnable plan downloads from, as the dialog names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Homebrew,
    Npm,
    Apple,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Self::Homebrew => "Homebrew",
            Self::Npm => "npm",
            Self::Apple => "Apple",
        }
    }
}

/// A command this file may start: the program's bare name, then its arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Runnable {
    source: Source,
    program: &'static str,
    args: &'static [&'static str],
}

impl Runnable {
    fn text(&self) -> String {
        format!("{} {}", self.program, self.args.join(" "))
    }
}

/// A plan before it is put into words for the page.
enum Recipe {
    /// Started from the app when its program is here, copied otherwise.
    Run(Runnable),
    Copy {
        command: String,
        reason: &'static str,
    },
    Nothing {
        reason: &'static str,
    },
}

const fn brew(args: &'static [&'static str]) -> Recipe {
    Recipe::Run(Runnable {
        source: Source::Homebrew,
        program: "brew",
        args,
    })
}

const NEEDS_ADMIN: &str = "Needs administrator rights, so run it in a terminal yourself.";
const PIPES_TO_SHELL: &str =
    "Runs a downloaded script in a shell, so run it in a terminal yourself.";
const MAY_NEED_ADMIN: &str =
    "winget can ask for administrator rights, so run it in a terminal yourself.";

fn winget(id: &str) -> Recipe {
    Recipe::Copy {
        command: format!("winget install --id {id} -e"),
        reason: MAY_NEED_ADMIN,
    }
}

fn brew_recipe(dep: RuntimeDepId) -> Option<Recipe> {
    match dep {
        RuntimeDepId::Git => Some(brew(&["install", "git"])),
        RuntimeDepId::Gh => Some(brew(&["install", "gh"])),
        RuntimeDepId::Go => Some(brew(&["install", "go"])),
        _ => None,
    }
}

/// The package that brings `dep` with each Linux package manager:
/// apt, dnf, pacman, zypper, apk.
fn linux_packages(dep: RuntimeDepId) -> Option<[&'static str; 5]> {
    match dep {
        RuntimeDepId::Git => Some(["git"; 5]),
        RuntimeDepId::Gh => Some(["gh", "gh", "github-cli", "gh", "github-cli"]),
        RuntimeDepId::CCompiler => {
            Some(["build-essential", "gcc", "base-devel", "gcc", "build-base"])
        }
        RuntimeDepId::Go => Some(["golang-go", "golang", "go", "go", "go"]),
        RuntimeDepId::Bwrap => Some(["bubblewrap"; 5]),
        RuntimeDepId::Cargo | RuntimeDepId::Claude | RuntimeDepId::Codex => None,
    }
}

fn linux_recipe(dep: RuntimeDepId, has_tool: &dyn Fn(&str) -> bool) -> Recipe {
    const NO_MANAGER: Recipe = Recipe::Nothing {
        reason: "Waylode doesn't know this system's package manager. Install it with yours.",
    };
    let Some(packages) = linux_packages(dep) else {
        return NO_MANAGER;
    };
    let managers = [
        ("apt-get", "install -y"),
        ("dnf", "install -y"),
        ("pacman", "-S --noconfirm"),
        ("zypper", "install -y"),
        ("apk", "add"),
    ];
    for ((manager, verb), package) in managers.into_iter().zip(packages) {
        if has_tool(manager) {
            return Recipe::Copy {
                command: format!("sudo {manager} {verb} {package}"),
                reason: NEEDS_ADMIN,
            };
        }
    }
    match brew_recipe(dep) {
        Some(recipe) if has_tool("brew") => recipe,
        _ => NO_MANAGER,
    }
}

fn recipe_for_os(dep: RuntimeDepId, os: &str, has_tool: &dyn Fn(&str) -> bool) -> Recipe {
    match (os, dep) {
        ("macos" | "linux" | "windows", RuntimeDepId::Claude) => Recipe::Run(Runnable {
            source: Source::Npm,
            program: "npm",
            args: &["install", "-g", "@anthropic-ai/claude-code"],
        }),
        ("macos" | "linux" | "windows", RuntimeDepId::Codex) => Recipe::Run(Runnable {
            source: Source::Npm,
            program: "npm",
            args: &["install", "-g", "@openai/codex"],
        }),
        ("macos" | "linux", RuntimeDepId::Cargo) => Recipe::Copy {
            command: "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh".into(),
            reason: PIPES_TO_SHELL,
        },
        ("macos", RuntimeDepId::CCompiler) => Recipe::Run(Runnable {
            source: Source::Apple,
            program: "xcode-select",
            args: &["--install"],
        }),
        ("windows", RuntimeDepId::Git) => winget("Git.Git"),
        ("windows", RuntimeDepId::Gh) => winget("GitHub.cli"),
        ("windows", RuntimeDepId::Cargo) => winget("Rustlang.Rustup"),
        ("windows", RuntimeDepId::CCompiler) => winget("Microsoft.VisualStudio.2022.BuildTools"),
        ("windows", RuntimeDepId::Go) => winget("GoLang.Go"),
        ("linux", _) => linux_recipe(dep, has_tool),
        ("macos", _) => brew_recipe(dep).unwrap_or(Recipe::Nothing {
            reason: "Not used on this system.",
        }),
        _ => Recipe::Nothing {
            reason: "Waylode has no install command for this system.",
        },
    }
}

/// How `dep` is installed on `os`, given which programs `has_tool` finds.
pub fn plan_for_os(dep: RuntimeDepId, os: &str, has_tool: &dyn Fn(&str) -> bool) -> RuntimeDepPlan {
    match recipe_for_os(dep, os, has_tool) {
        Recipe::Run(runnable) if has_tool(runnable.program) => RuntimeDepPlan {
            command: Some(runnable.text()),
            runnable: true,
            manual_reason: None,
        },
        Recipe::Run(runnable) => RuntimeDepPlan {
            command: Some(runnable.text()),
            runnable: false,
            manual_reason: Some(match runnable.source {
                Source::Homebrew => {
                    "Needs Homebrew (brew.sh), which Waylode didn't find.".to_owned()
                }
                Source::Npm => {
                    "Needs npm, which comes with Node.js and which Waylode didn't find.".to_owned()
                }
                Source::Apple => format!("Waylode didn't find {}.", runnable.program),
            }),
        },
        Recipe::Copy { command, reason } => RuntimeDepPlan {
            command: Some(command),
            runnable: false,
            manual_reason: Some(reason.to_owned()),
        },
        Recipe::Nothing { reason } => RuntimeDepPlan {
            command: None,
            runnable: false,
            manual_reason: Some(reason.to_owned()),
        },
    }
}

/// A program of this catalog as a child: from a neutral folder, with a `PATH` its
/// own helpers (`node` for npm, `git` for brew) are found on, none of it inside a
/// repository.
fn command_for(program: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(std::env::temp_dir());
    if let Some(child_path) = process::companion_child_path() {
        cmd.env("PATH", child_path);
    }
    process::look_on_path_alone(&mut cmd);
    cmd
}

/// The first line `program args` prints, when it ran and said something.
fn probe_line(program: &str, args: &[&str]) -> Option<String> {
    let run = process::run_bounded_capped(
        command_for(program, args),
        "version check",
        PROBE_TIMEOUT,
        None,
        PROBE_OUTPUT_CAP,
    )
    .ok()?
    .require_complete("version check")
    .ok()?;
    if !run.success {
        return None;
    }
    String::from_utf8_lossy(&run.stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

/// `2.47.1` from `git version 2.47.1 (Apple Git-154)`, `1.24.2` from
/// `go version go1.24.2 linux/amd64`; the whole line when no word is a version.
fn short_version(line: &str) -> String {
    line.split_whitespace()
        .map(|word| word.strip_prefix("go").unwrap_or(word))
        .map(|word| word.strip_prefix('v').unwrap_or(word))
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()))
        .unwrap_or(line)
        .chars()
        .take(48)
        .collect()
}

/// Whether macOS has developer tools behind its `/usr/bin` compiler shims. The
/// shims are always there, and starting one without tools opens Apple's
/// installer, so `xcode-select -p` is asked instead.
fn compiler_is_a_shim_for_nothing(path: &str) -> bool {
    cfg!(target_os = "macos")
        && path.starts_with("/usr/bin/")
        && probe_line("/usr/bin/xcode-select", &["-p"]).is_none()
}

fn has_tool(name: &str) -> bool {
    process::find_external_tool(name).is_some()
}

/// Looks for one program and asks it for its version. Read-only.
pub fn probe_one(dep: RuntimeDepId) -> RuntimeDepStatus {
    let mut status = RuntimeDepStatus {
        id: dep,
        label: dep.label().into(),
        purpose: dep.purpose().into(),
        found: false,
        satisfies: false,
        path: None,
        version: None,
        note: None,
        plan: plan_for_os(dep, std::env::consts::OS, &has_tool),
    };
    // A program that is only a name and a version: here when it is found.
    let mut plain = |name: &str, args: &[&str]| {
        status.path = process::find_external_tool(name);
        status.found = status.path.is_some();
        status.satisfies = status.found;
        status.version = status
            .path
            .as_deref()
            .and_then(|path| probe_line(path, args))
            .map(|line| short_version(&line));
    };
    match dep {
        RuntimeDepId::Cargo => plain("cargo", &["--version"]),
        RuntimeDepId::Go => plain("go", &["version"]),
        RuntimeDepId::Claude => plain(IntegrationHost::Claude.cli_program(), &["--version"]),
        RuntimeDepId::Codex => plain(IntegrationHost::Codex.cli_program(), &["--version"]),
        RuntimeDepId::Git => {
            let git = git_preflight();
            status.found = git.status != GitPreflightStatus::Missing;
            status.satisfies = git.status == GitPreflightStatus::Ok;
            status.path = process::find_external_tool("git");
            status.version = git.version.as_deref().map(short_version);
            status.note = git.message.filter(|_| status.found);
        }
        RuntimeDepId::Gh => {
            let probe = probe_gh_cli();
            status.found = gh_cli_reported_present(&probe);
            status.path = process::find_external_tool("gh");
            status.note = gh_unavailable_reason(&probe).filter(|_| status.found);
            if let process::ToolProbe::Present(line) = &probe {
                status.satisfies = true;
                status.version = Some(short_version(line));
            }
        }
        RuntimeDepId::CCompiler => {
            status.path = super::find_c_compiler(
                cfg!(windows),
                &mut process::find_external_tool,
                &mut super::find_windows_cl_via_vswhere,
            )
            .filter(|path| !compiler_is_a_shim_for_nothing(path));
            status.found = status.path.is_some();
            status.satisfies = status.found;
        }
        RuntimeDepId::Bwrap => {
            // Installed is not the same as allowed: the sandbox check starts a
            // user namespace, and says why when the system refuses one.
            let support = probe_sandbox_support();
            status.path = support
                .executable
                .or_else(|| process::find_external_tool("bwrap"));
            status.found = status.path.is_some();
            status.satisfies = support.available && status.found;
            if status.satisfies {
                status.version = status
                    .path
                    .as_deref()
                    .and_then(|path| probe_line(path, &["--version"]))
                    .map(|line| short_version(&line));
            } else if status.found {
                status.note = Some(support.detail);
            }
        }
    }
    status
}

/// Looks for every program of this system. Read-only.
pub fn preflight() -> RuntimeDepsPreflightReport {
    RuntimeDepsPreflightReport {
        dependencies: RuntimeDepId::for_os(std::env::consts::OS)
            .into_iter()
            .map(probe_one)
            .collect(),
    }
}

/// Holds the one install slot, shared with the companion tools' installs.
struct InstallSlot;

impl InstallSlot {
    fn take(name: &'static str) -> Option<Self> {
        let mut guard = super::install_guard()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_some() {
            return None;
        }
        *guard = Some(name);
        Some(Self)
    }
}

impl Drop for InstallSlot {
    fn drop(&mut self) {
        *super::install_guard()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// A command as the dialog shows it. A word with a space in it is quoted, so
/// that the words are the arguments that run.
fn shown_command(program: &str, args: &[&str]) -> String {
    std::iter::once(program)
        .chain(args.iter().copied())
        .map(|word| {
            if word.contains(char::is_whitespace) {
                format!("\"{word}\"")
            } else {
                word.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Why an installer that ran did not work, in one line.
fn failure_line(source: Source, status_code: i32, stderr: &str) -> String {
    if source == Source::Npm && (stderr.contains("EACCES") || stderr.contains("EPERM")) {
        // npm's own last line here says to run it as root.
        return "npm isn't allowed to write to its global folder. Give npm a folder you own \
                (npm config set prefix), or run the command in a terminal yourself."
            .into();
    }
    stderr
        .lines()
        .map(str::trim)
        // npm ends every failure with where its log is.
        .rfind(|line| !line.is_empty() && !line.contains("complete log of this run"))
        .map(|line| line.chars().take(REASON_MAX_CHARS).collect())
        .unwrap_or_else(|| {
            format!(
                "{} stopped with status {status_code} and gave no reason.",
                source.name()
            )
        })
}

/// Installs `dep` after `confirm(title, message)` answers Yes.
///
/// `confirm` is the only consent: a caller cannot pass one in, and one that
/// cannot ask answers No. It runs while the install slot is held, so two
/// questions are never open at once.
pub fn run_install(
    dep: RuntimeDepId,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> RuntimeDepInstallOutcome {
    run_install_with(
        dep,
        std::env::consts::OS,
        &process::find_external_tool,
        &probe_one,
        confirm,
    )
}

fn run_install_with(
    dep: RuntimeDepId,
    os: &str,
    find_tool: &dyn Fn(&str) -> Option<String>,
    probe: &dyn Fn(RuntimeDepId) -> RuntimeDepStatus,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> RuntimeDepInstallOutcome {
    let ended = |result, reason: Option<String>, status| RuntimeDepInstallOutcome {
        dep,
        result,
        reason,
        status,
    };
    let Some(_slot) = InstallSlot::take(dep.as_str()) else {
        return ended(
            RuntimeInstallResult::Failed,
            Some("Another install is already running. Wait for it, or cancel it.".into()),
            None,
        );
    };
    CANCEL.store(false, Ordering::SeqCst);

    let recipe = recipe_for_os(dep, os, &|name| find_tool(name).is_some());
    let Recipe::Run(runnable) = recipe else {
        return ended(
            RuntimeInstallResult::Failed,
            Some("Waylode can't run this one. Copy the command and run it yourself.".into()),
            None,
        );
    };
    // The path the dialog shows is the path that runs, not a name looked up twice.
    let Some(program) = find_tool(runnable.program) else {
        return ended(
            RuntimeInstallResult::Failed,
            Some(format!("Waylode didn't find {}.", runnable.program)),
            None,
        );
    };

    let title = format!("Install {}?", dep.label());
    let message = format!(
        "Waylode will run:\n\n{}\n\nThis downloads and runs software from {}.",
        shown_command(&program, runnable.args),
        runnable.source.name()
    );
    if !confirm(&title, &message) {
        return ended(
            RuntimeInstallResult::Declined,
            Some("Nothing was installed.".into()),
            None,
        );
    }
    if cancelled() {
        return ended(
            RuntimeInstallResult::Cancelled,
            Some("Cancelled. Nothing was installed.".into()),
            None,
        );
    }

    // The person just said Yes, so the load gate must not defer it as it may a refresh.
    let (run, status) = process::run_as_user_action(|| {
        let run = super::run_install_process(
            &mut command_for(&program, runnable.args),
            &format!("install {}", dep.as_str()),
            dep.as_str(),
            None,
            INSTALL_DEADLINE,
            cancelled,
        );
        tool_capability::invalidate_all();
        super::invalidate_ladder_cache();
        (run, probe(dep))
    });

    let (result, reason) = match run {
        InstallRun::Cancelled { .. } => (
            RuntimeInstallResult::Cancelled,
            Some("Cancelled. Some of it may already be installed.".into()),
        ),
        InstallRun::Failed(error) if process::is_run_timeout(error.message()) => (
            RuntimeInstallResult::Failed,
            Some("It didn't finish in 10 minutes, so Waylode stopped it.".into()),
        ),
        InstallRun::Failed(error) => (
            RuntimeInstallResult::Failed,
            Some(process::for_a_person(error.into_message()).chars().take(REASON_MAX_CHARS).collect()),
        ),
        InstallRun::Finished(run) if !run.success => (
            RuntimeInstallResult::Failed,
            Some(failure_line(
                runnable.source,
                run.status_code,
                &String::from_utf8_lossy(&run.stderr),
            )),
        ),
        // xcode-select returns as soon as Apple's window is up.
        InstallRun::Finished(_) if runnable.source == Source::Apple => (
            RuntimeInstallResult::Opened,
            Some("Finish in Apple's window, then check again.".into()),
        ),
        InstallRun::Finished(_) if !status.found => (
            RuntimeInstallResult::Failed,
            Some(format!(
                "{} finished, but Waylode still doesn't find {}. Its folder may not be on your PATH.",
                runnable.source.name(),
                dep.label()
            )),
        ),
        InstallRun::Finished(_) => (RuntimeInstallResult::Installed, None),
    };
    ended(result, reason, Some(status))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [RuntimeDepId; 8] = [
        RuntimeDepId::Git,
        RuntimeDepId::Gh,
        RuntimeDepId::Cargo,
        RuntimeDepId::CCompiler,
        RuntimeDepId::Go,
        RuntimeDepId::Bwrap,
        RuntimeDepId::Claude,
        RuntimeDepId::Codex,
    ];

    fn command(dep: RuntimeDepId, os: &str, has: &dyn Fn(&str) -> bool) -> Option<String> {
        plan_for_os(dep, os, has).command
    }

    #[test]
    fn only_brew_npm_and_xcode_select_are_ever_runnable() {
        let linux_managers = ["apt-get", "dnf", "pacman", "zypper", "apk", "none"];
        for os in ["macos", "linux", "windows", "freebsd"] {
            for only in linux_managers {
                let has = |name: &str| !linux_managers.contains(&name) || name == only;
                for dep in ALL {
                    let plan = plan_for_os(dep, os, &has);
                    assert_eq!(
                        plan.runnable,
                        plan.manual_reason.is_none(),
                        "{os} {dep:?}: a copy-only plan says why, a runnable one doesn't"
                    );
                    let text = plan.command.unwrap_or_default();
                    if plan.runnable {
                        assert!(
                            text.starts_with("brew install ")
                                || text.starts_with("npm install -g @")
                                || text == "xcode-select --install",
                            "{os} {dep:?} would run: {text}"
                        );
                        assert!(!text.contains('|'), "{os} {dep:?}: {text}");
                    }
                    for never in ["sudo ", "curl ", "winget "] {
                        assert!(
                            !(plan.runnable && text.contains(never)),
                            "{os} {dep:?} would run: {text}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn each_system_gets_its_own_command() {
        let any = |_: &str| true;
        assert_eq!(
            command(RuntimeDepId::Git, "macos", &any).as_deref(),
            Some("brew install git")
        );
        assert_eq!(
            command(RuntimeDepId::CCompiler, "macos", &any).as_deref(),
            Some("xcode-select --install")
        );
        assert_eq!(
            command(RuntimeDepId::Gh, "windows", &any).as_deref(),
            Some("winget install --id GitHub.cli -e")
        );
        for (manager, expected) in [
            ("apt-get", "sudo apt-get install -y golang-go"),
            ("dnf", "sudo dnf install -y golang"),
            ("pacman", "sudo pacman -S --noconfirm go"),
            ("zypper", "sudo zypper install -y go"),
            ("apk", "sudo apk add go"),
            ("brew", "brew install go"),
        ] {
            let plan = plan_for_os(RuntimeDepId::Go, "linux", &|name| name == manager);
            assert_eq!(plan.command.as_deref(), Some(expected));
            assert_eq!(plan.runnable, manager == "brew", "{manager}");
        }
        assert_eq!(command(RuntimeDepId::Go, "linux", &|_| false), None);
        assert!(RuntimeDepId::for_os("linux").contains(&RuntimeDepId::Bwrap));
        assert!(!RuntimeDepId::for_os("macos").contains(&RuntimeDepId::Bwrap));
        assert!(!RuntimeDepId::for_os("windows").contains(&RuntimeDepId::Bwrap));
    }

    #[test]
    fn a_missing_package_manager_leaves_the_command_to_copy() {
        for (dep, os, needs) in [
            (RuntimeDepId::Git, "macos", "Homebrew"),
            (RuntimeDepId::Claude, "windows", "npm"),
        ] {
            let plan = plan_for_os(dep, os, &|_| false);
            assert!(!plan.runnable);
            assert!(plan.command.is_some());
            assert!(plan.manual_reason.is_some_and(|why| why.contains(needs)));
        }
    }

    #[test]
    fn versions_are_read_from_each_tools_own_wording() {
        for (line, version) in [
            ("git version 2.47.1 (Apple Git-154)", "2.47.1"),
            ("gh version 2.63.0 (2024-11-26)", "2.63.0"),
            ("cargo 1.85.0 (d73d2caf9 2024-12-31)", "1.85.0"),
            ("go version go1.24.2 linux/amd64", "1.24.2"),
            ("2.0.14 (Claude Code)", "2.0.14"),
            ("something else", "something else"),
        ] {
            assert_eq!(short_version(line), version);
        }
    }

    #[test]
    fn a_failure_is_one_line_that_says_what_to_do() {
        let npm = "npm error code E404\nnpm error 404 Not Found\n\
                   npm error A complete log of this run can be found in: /x/y.log\n";
        assert_eq!(failure_line(Source::Npm, 1, npm), "npm error 404 Not Found");
        let denied = failure_line(
            Source::Npm,
            243,
            "npm error code EACCES\nnpm error the command again as root/Administrator.\n",
        );
        assert!(denied.contains("global folder"), "{denied}");
        assert!(!denied.contains("root"), "{denied}");
        assert!(failure_line(Source::Homebrew, 7, " \n").contains("status 7"));
    }

    fn status_of(dep: RuntimeDepId, found: bool) -> RuntimeDepStatus {
        RuntimeDepStatus {
            id: dep,
            label: dep.label().into(),
            purpose: dep.purpose().into(),
            found,
            satisfies: found,
            path: None,
            version: None,
            note: None,
            plan: plan_for_os(dep, "linux", &|_| true),
        }
    }

    /// The one place an installer could be started without a person's Yes.
    #[test]
    fn a_no_starts_nothing_and_a_copy_only_plan_never_asks() {
        let _lock = crate::harness::sidecar::test_serial();
        let probe =
            |_: RuntimeDepId| -> RuntimeDepStatus { panic!("probed after nothing was installed") };
        let find = |name: &str| (name == "npm" || name == "apt-get").then(|| name.to_owned());
        let asked = std::cell::Cell::new(0);
        let (declined, spawned) = process::spawn_labels_during(|| {
            run_install_with(RuntimeDepId::Codex, "linux", &find, &probe, &|_, _| {
                asked.set(asked.get() + 1);
                false
            })
        });
        assert_eq!(declined.result, RuntimeInstallResult::Declined);
        assert_eq!(declined.reason.as_deref(), Some("Nothing was installed."));
        assert_eq!(asked.get(), 1);
        assert!(spawned.is_empty(), "{spawned:?}");

        let refused = run_install_with(RuntimeDepId::Git, "linux", &find, &probe, &|_, _| {
            panic!("asked about a command Waylode never runs")
        });
        assert_eq!(refused.result, RuntimeInstallResult::Failed);
        // Both gave the slot back.
        assert!(InstallSlot::take("test").is_some());
    }

    #[test]
    fn one_install_at_a_time_of_either_kind() {
        let _lock = crate::harness::sidecar::test_serial();
        let find = |name: &str| (name == "npm").then(|| name.to_owned());
        let probe = |dep: RuntimeDepId| status_of(dep, false);
        let inner = std::cell::RefCell::new(None);
        let companion = std::cell::RefCell::new(None);
        // While the question is open the slot is held, so both others are refused.
        let outer = run_install_with(RuntimeDepId::Codex, "linux", &find, &probe, &|_, _| {
            *inner.borrow_mut() = Some(run_install_with(
                RuntimeDepId::Claude,
                "linux",
                &find,
                &probe,
                &|_, _| panic!("asked a second question"),
            ));
            *companion.borrow_mut() =
                Some(super::super::install(super::super::ExternalTool::Manvi));
            false
        });
        assert_eq!(outer.result, RuntimeInstallResult::Declined);
        let inner = inner.into_inner().expect("the second install answered");
        assert_eq!(inner.result, RuntimeInstallResult::Failed);
        assert!(inner
            .reason
            .is_some_and(|why| why.contains("already running")));
        let companion = companion.into_inner().expect("the tool install answered");
        assert!(!companion.ok);
        assert!(companion
            .reason
            .is_some_and(|why| why.contains("already running")));
    }

    #[test]
    fn a_cancel_while_the_question_is_open_starts_nothing() {
        let _lock = crate::harness::sidecar::test_serial();
        let find = |name: &str| (name == "npm").then(|| name.to_owned());
        let probe =
            |_: RuntimeDepId| -> RuntimeDepStatus { panic!("probed after nothing was installed") };
        let outcome = run_install_with(RuntimeDepId::Codex, "linux", &find, &probe, &|_, _| {
            request_cancel();
            true
        });
        assert_eq!(outcome.result, RuntimeInstallResult::Cancelled);
    }

    /// A stand-in `npm` that runs `body`, and what `find_external_tool` would answer.
    #[cfg(unix)]
    fn fake_npm(dir: &std::path::Path, body: &str) -> String {
        let npm = dir.join("npm");
        crate::test_support::write_git_script(&npm, &format!("#!/bin/sh\n{body}\n"), true);
        npm.to_string_lossy().into_owned()
    }

    #[cfg(unix)]
    #[test]
    fn the_command_in_the_question_is_the_command_that_runs() {
        let _lock = crate::harness::sidecar::test_serial();
        let dir = tempfile::tempdir().unwrap();
        let ran = dir.path().join("ran");
        let npm = fake_npm(
            dir.path(),
            &format!(
                "printf '%s %s' \"$0\" \"$*\" > {}",
                crate::test_support::sh_quote(&ran)
            ),
        );
        let find = |name: &str| (name == "npm").then(|| npm.clone());
        let asked = std::cell::RefCell::new(String::new());
        let install = |found: bool| {
            run_install_with(
                RuntimeDepId::Claude,
                "linux",
                &find,
                &|dep| {
                    // A click's class: load on the machine cannot defer the install.
                    assert_eq!(
                        process::current_admission(),
                        process::Admission::Interactive
                    );
                    status_of(dep, found)
                },
                &|title, message| {
                    assert_eq!(title, "Install Claude Code?");
                    *asked.borrow_mut() = message.to_owned();
                    true
                },
            )
        };
        let done = install(true);
        assert_eq!(done.result, RuntimeInstallResult::Installed, "{done:?}");
        assert_eq!(done.reason, None);
        let ran = std::fs::read_to_string(&ran).unwrap();
        assert!(
            ran.ends_with("npm install -g @anthropic-ai/claude-code"),
            "{ran}"
        );
        assert!(
            asked.borrow().lines().any(|line| line == ran),
            "asked about {:?}, ran {ran:?}",
            asked.borrow()
        );
        assert!(asked
            .borrow()
            .contains("downloads and runs software from npm"));

        // It exited 0 and the program is still not there.
        let missing = install(false);
        assert_eq!(missing.result, RuntimeInstallResult::Failed);
        assert!(missing.reason.is_some_and(|why| why.contains("PATH")));
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_installer_says_why() {
        let _lock = crate::harness::sidecar::test_serial();
        let dir = tempfile::tempdir().unwrap();
        let npm = fake_npm(dir.path(), "echo 'npm error network is down' >&2; exit 3");
        let outcome = run_install_with(
            RuntimeDepId::Codex,
            "linux",
            &|name| (name == "npm").then(|| npm.clone()),
            // Found from before: an installer that failed still didn't install it.
            &|dep| status_of(dep, true),
            &|_, _| true,
        );
        assert_eq!(outcome.result, RuntimeInstallResult::Failed);
        assert_eq!(outcome.reason.as_deref(), Some("npm error network is down"));
    }

    #[cfg(unix)]
    #[test]
    fn a_running_install_can_be_cancelled() {
        let _lock = crate::harness::sidecar::test_serial();
        let dir = tempfile::tempdir().unwrap();
        let started = dir.path().join("started");
        let npm = fake_npm(
            dir.path(),
            &format!(
                ": > {}\nexec sleep 60",
                crate::test_support::sh_quote(&started)
            ),
        );
        let outcome = std::thread::scope(|scope| {
            scope.spawn(|| {
                crate::test_support::wait_until(Duration::from_secs(20), || started.exists());
                request_cancel();
            });
            run_install_with(
                RuntimeDepId::Codex,
                "linux",
                &|name| (name == "npm").then(|| npm.clone()),
                &|dep| status_of(dep, false),
                &|_, _| true,
            )
        });
        assert_eq!(
            outcome.result,
            RuntimeInstallResult::Cancelled,
            "{outcome:?}"
        );
        assert!(started.exists());
    }
}
