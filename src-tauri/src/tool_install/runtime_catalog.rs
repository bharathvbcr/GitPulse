//! Unified runtime dependency catalog and confirmed package-manager installer.
//!
//! Unifies read-only detection for core VCS, build toolchains, Linux sandboxing,
//! and optional coding agent CLIs (`git`, `gh`, `cargo`, `c_compiler`, `go`,
//! `bwrap`, `claude`, `codex`) and maps each dependency to vetted, constant-defined
//! install plans per host OS.
//!
//! Guardrails:
//! - Every install execution requires explicit confirmation (`confirmed == true`)
//!   after reviewing the dry-run preview from [`install_plan`].
//! - Raw command strings are never accepted from IPC; argv is resolved solely
//!   from backend catalog constants.
//! - Installers never silently edit shell rc files (e.g. `rustup` is invoked
//!   with `--no-modify-path`).
//! - All probes and installs run with strict timeouts and output caps.

use crate::devmap::integrate::{probe_host_cli_with, IntegrationHost};
use crate::engine::git_cli::{git_preflight, GitPreflightStatus};
use crate::engine::process::{self, BoundedRun};
use crate::github::{gh_unavailable_reason, probe_gh_cli};
use crate::procguard::sandbox::{probe_sandbox_support, SandboxBackend};
use crate::tool_capability;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Wall-clock budget for package-manager / toolchain installs.
pub const RUNTIME_INSTALL_DEADLINE: Duration = Duration::from_secs(10 * 60);

/// Probe timeout for short read-only `--version` calls.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Output cap for short read-only `--version` probes.
const PROBE_OUTPUT_CAP: usize = 8 * 1024;

/// Core runtime dependency identifier managed by [`RuntimeDependencyCatalog`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
    /// Stable wire / progress-channel identifier.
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

    /// Human-readable display label shown in the onboarding preflight checklist.
    pub fn label(self) -> &'static str {
        match self {
            Self::Git => "Git",
            Self::Gh => "GitHub CLI",
            Self::Cargo => "Rust / Cargo",
            Self::CCompiler => "C compiler",
            Self::Go => "Go toolchain",
            Self::Bwrap => "Bubblewrap (bwrap)",
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
        }
    }

    /// Logical onboarding group for UI presentation.
    pub fn group(self) -> RuntimeDepGroup {
        match self {
            Self::Git | Self::Gh => RuntimeDepGroup::CoreVcs,
            Self::Cargo | Self::Go | Self::CCompiler => RuntimeDepGroup::BuildToolchains,
            Self::Bwrap => RuntimeDepGroup::Sandbox,
            Self::Claude | Self::Codex => RuntimeDepGroup::CodingAgents,
        }
    }

    /// Whether this dependency is optional for core VCS / build readiness.
    pub fn optional(self) -> bool {
        matches!(self, Self::Claude | Self::Codex)
    }

    /// Short explanation of why Waylode checks this dependency.
    pub fn purpose(self) -> &'static str {
        match self {
            Self::Git => "Required for repository operations and worktrees",
            Self::Gh => "Enables GitHub PRs, Actions, and issue workflows",
            Self::Cargo => "Required to build DevMap and analysis suite from source",
            Self::CCompiler => "Required to compile tree-sitter grammars for DevMap",
            Self::Go => "Required to build Manvi from source",
            Self::Bwrap => "Required for Linux process sandbox isolation",
            Self::Claude => "Optional coding agent CLI for MCP integration",
            Self::Codex => "Optional coding agent CLI for MCP integration",
        }
    }

    /// Catalog entries applicable to `os` (`"macos"`, `"linux"`, `"windows"`).
    pub fn catalog_for_os(os: &str) -> Vec<Self> {
        let mut items = vec![Self::Git, Self::Gh, Self::Cargo, Self::Go, Self::CCompiler];
        if os == "linux" {
            items.push(Self::Bwrap);
        }
        items.push(Self::Claude);
        items.push(Self::Codex);
        items
    }
}

/// UI grouping for runtime dependencies in the onboarding preflight step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeDepGroup {
    CoreVcs,
    BuildToolchains,
    Sandbox,
    CodingAgents,
}

/// Read-only status of a single runtime dependency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeDepStatus {
    pub id: RuntimeDepId,
    pub label: String,
    pub group: RuntimeDepGroup,
    pub optional: bool,
    pub found: bool,
    pub satisfies: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    pub note: Option<String>,
    /// Copyable fallback install command for the host OS (always populated when missing).
    pub copy_command: String,
    /// Clear PATH guidance when the binary resolves outside the inherited process `PATH`.
    pub path_guidance: Option<String>,
}

/// Unified preflight report returned by `cmd_runtime_deps_preflight`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeDepsPreflightReport {
    pub host_os: String,
    pub dependencies: Vec<RuntimeDepStatus>,
    /// True when all non-optional dependencies for this host OS satisfy checks.
    pub core_ready: bool,
}

/// Structured dry-run install plan returned by `cmd_runtime_dep_install_plan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeDepInstallPlan {
    pub dep: RuntimeDepId,
    pub label: String,
    pub host_os: String,
    /// Human-readable package manager or installer target (e.g. `"Homebrew"`, `"rustup"`, `"apt-get"`).
    pub package_manager: String,
    /// Exact constant-defined argv `[program, arg1, arg2, ...]` to execute when confirmed.
    pub argv: Vec<String>,
    /// Human-readable single-line command preview.
    pub display_command: String,
    /// Copyable fallback command for manual terminal execution.
    pub copy_command: String,
    /// True when the installer requires elevated privileges (e.g. `sudo` on Linux).
    pub requires_elevation: bool,
    /// True when the required package manager / installer binary is available to execute in-app.
    pub can_execute: bool,
    /// Explanation when `can_execute` is false (e.g. `brew` or `winget` not installed).
    pub unavailable_reason: Option<String>,
    /// Always true: Waylode's runtime installers never edit shell rc files.
    pub modifies_shell_rc: bool,
    /// Post-install PATH note (e.g. for `~/.cargo/bin` or `~/go/bin`).
    pub path_guidance: Option<String>,
}

/// Outcome returned by `cmd_runtime_dep_install_run` after execution and automatic re-probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeDepInstallOutcome {
    pub dep: RuntimeDepId,
    pub ok: bool,
    pub command: String,
    pub package_manager: String,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub cancelled: bool,
    pub reason: Option<String>,
    /// Freshly re-probed dependency status after installation exited.
    pub status: RuntimeDepStatus,
    /// Clear PATH guidance if the installed binary lives outside the inherited process `PATH`.
    pub path_guidance: Option<String>,
}

/// Unified catalog for probing and installing core runtime dependencies.
pub struct RuntimeDependencyCatalog;

static RUNTIME_INSTALL_ACTIVE: OnceLock<Mutex<Option<RuntimeDepId>>> = OnceLock::new();
static RUNTIME_INSTALL_CANCEL: OnceLock<AtomicBool> = OnceLock::new();

fn runtime_install_guard() -> &'static Mutex<Option<RuntimeDepId>> {
    RUNTIME_INSTALL_ACTIVE.get_or_init(|| Mutex::new(None))
}

fn runtime_cancel_flag() -> &'static AtomicBool {
    RUNTIME_INSTALL_CANCEL.get_or_init(|| AtomicBool::new(false))
}

/// Request best-effort cancellation of any in-flight runtime dependency install.
pub fn request_cancel() {
    runtime_cancel_flag().store(true, Ordering::SeqCst);
}

fn clear_cancel() {
    runtime_cancel_flag().store(false, Ordering::SeqCst);
}

fn is_cancelled() -> bool {
    runtime_cancel_flag().load(Ordering::SeqCst)
}

struct ActiveRuntimeInstallReset;
impl Drop for ActiveRuntimeInstallReset {
    fn drop(&mut self) {
        let mut guard = runtime_install_guard()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }
}

struct RuntimeInstallObserver {
    dep: RuntimeDepId,
    package_manager: String,
    lines: [Vec<u8>; 2],
}

impl process::ProcessObserver for RuntimeInstallObserver {
    fn cancelled(&self) -> bool {
        is_cancelled()
    }

    fn output(&mut self, stream: process::OutputStream, bytes: &[u8]) {
        let idx = match stream {
            process::OutputStream::Stdout => 0,
            process::OutputStream::Stderr => 1,
        };
        let line = &mut self.lines[idx];
        for &b in bytes {
            if b == b'\n' {
                super::emit_progress_for(
                    self.dep.as_str(),
                    &String::from_utf8_lossy(line),
                    Some(&self.package_manager),
                );
                line.clear();
            } else if b != b'\r' && line.len() < 500 {
                line.push(b);
            }
        }
    }
}

impl RuntimeDependencyCatalog {
    /// Run unified read-only preflight checks for all catalog dependencies on the host OS.
    pub fn preflight() -> RuntimeDepsPreflightReport {
        let host_os = std::env::consts::OS;
        let deps: Vec<RuntimeDepStatus> = RuntimeDepId::catalog_for_os(host_os)
            .into_iter()
            .map(Self::probe_one)
            .collect();
        let core_ready = deps.iter().filter(|d| !d.optional).all(|d| d.satisfies);
        RuntimeDepsPreflightReport {
            host_os: host_os.to_string(),
            dependencies: deps,
            core_ready,
        }
    }

    /// Probe a single runtime dependency using Waylode's existing detection seams.
    pub fn probe_one(dep: RuntimeDepId) -> RuntimeDepStatus {
        let host_os = std::env::consts::OS;
        let plan = Self::install_plan(dep);
        let process_path = std::env::var_os("PATH");
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));

        match dep {
            RuntimeDepId::Git => {
                let pf = git_preflight();
                let path = process::find_external_tool("git");
                let satisfies = pf.status == GitPreflightStatus::Ok;
                let found = path.is_some() || pf.status != GitPreflightStatus::Missing;
                let version = pf.version.as_deref().map(format_git_version);
                let note = if satisfies {
                    None
                } else {
                    pf.message.or_else(|| Some(dep.purpose().to_string()))
                };
                let path_guidance = path_guidance_for_resolved(
                    dep,
                    path.as_deref(),
                    process_path.as_deref(),
                    home.as_deref(),
                    host_os,
                );
                RuntimeDepStatus {
                    id: dep,
                    label: dep.label().into(),
                    group: dep.group(),
                    optional: dep.optional(),
                    found,
                    satisfies,
                    path,
                    version,
                    note,
                    copy_command: plan.copy_command,
                    path_guidance,
                }
            }
            RuntimeDepId::Gh => {
                let probe = probe_gh_cli();
                let path = process::find_external_tool("gh");
                let reason = gh_unavailable_reason(&probe);
                let (found, satisfies, version) = match &probe {
                    process::ToolProbe::Present(line) => {
                        (true, true, Some(format_gh_version(line)))
                    }
                    process::ToolProbe::NotFound(_) => (false, false, None),
                    process::ToolProbe::FoundButFailed(_) | process::ToolProbe::NotRun(_) => {
                        (path.is_some(), false, None)
                    }
                };
                let path_guidance = path_guidance_for_resolved(
                    dep,
                    path.as_deref(),
                    process_path.as_deref(),
                    home.as_deref(),
                    host_os,
                );
                RuntimeDepStatus {
                    id: dep,
                    label: dep.label().into(),
                    group: dep.group(),
                    optional: dep.optional(),
                    found,
                    satisfies,
                    path,
                    version,
                    note: if satisfies {
                        None
                    } else {
                        reason.or_else(|| Some(dep.purpose().to_string()))
                    },
                    copy_command: plan.copy_command,
                    path_guidance,
                }
            }
            RuntimeDepId::Cargo => {
                let path = process::find_external_tool("cargo");
                let version = path
                    .as_deref()
                    .and_then(|p| probe_version_line(p, &["--version"], "cargo"))
                    .map(|v| format_cargo_version(&v));
                let found = path.is_some();
                let satisfies = found;
                let path_guidance = path_guidance_for_resolved(
                    dep,
                    path.as_deref(),
                    process_path.as_deref(),
                    home.as_deref(),
                    host_os,
                );
                RuntimeDepStatus {
                    id: dep,
                    label: dep.label().into(),
                    group: dep.group(),
                    optional: dep.optional(),
                    found,
                    satisfies,
                    path,
                    version,
                    note: (!satisfies).then(|| dep.purpose().to_string()),
                    copy_command: plan.copy_command,
                    path_guidance,
                }
            }
            RuntimeDepId::CCompiler => {
                let path = process::find_external_tool("cc")
                    .or_else(|| process::find_external_tool("clang"))
                    .or_else(|| process::find_external_tool("gcc"));
                let version = path
                    .as_deref()
                    .and_then(|p| probe_version_line(p, &["--version"], "cc"))
                    .map(|v| format_cc_version(&v));
                let found = path.is_some();
                let satisfies = found;
                let path_guidance = path_guidance_for_resolved(
                    dep,
                    path.as_deref(),
                    process_path.as_deref(),
                    home.as_deref(),
                    host_os,
                );
                RuntimeDepStatus {
                    id: dep,
                    label: dep.label().into(),
                    group: dep.group(),
                    optional: dep.optional(),
                    found,
                    satisfies,
                    path,
                    version,
                    note: (!satisfies).then(|| dep.purpose().to_string()),
                    copy_command: plan.copy_command,
                    path_guidance,
                }
            }
            RuntimeDepId::Go => {
                let path = process::find_external_tool("go");
                let raw_ver = path
                    .as_deref()
                    .and_then(|p| probe_version_line(p, &["version"], "go"));
                let satisfies = raw_ver
                    .as_deref()
                    .map(|v| v.contains("go1.2") || v.contains("go1.3") || v.contains("devel"))
                    .unwrap_or(false);
                let version = raw_ver.as_deref().map(format_go_version);
                let found = path.is_some();
                let note = if satisfies {
                    None
                } else if found {
                    Some("Go toolchain is older than required; upgrade Go to build Manvi".into())
                } else {
                    Some(dep.purpose().to_string())
                };
                let path_guidance = path_guidance_for_resolved(
                    dep,
                    path.as_deref(),
                    process_path.as_deref(),
                    home.as_deref(),
                    host_os,
                );
                RuntimeDepStatus {
                    id: dep,
                    label: dep.label().into(),
                    group: dep.group(),
                    optional: dep.optional(),
                    found,
                    satisfies,
                    path,
                    version,
                    note,
                    copy_command: plan.copy_command,
                    path_guidance,
                }
            }
            RuntimeDepId::Bwrap => {
                let support = probe_sandbox_support();
                let found = support.backend == SandboxBackend::Bubblewrap && support.available;
                let version = support
                    .executable
                    .as_deref()
                    .and_then(|p| probe_version_line(p, &["--version"], "bwrap"))
                    .map(|v| format_simple_version(&v, "bubblewrap "));
                let path_guidance = path_guidance_for_resolved(
                    dep,
                    support.executable.as_deref(),
                    process_path.as_deref(),
                    home.as_deref(),
                    host_os,
                );
                RuntimeDepStatus {
                    id: dep,
                    label: dep.label().into(),
                    group: dep.group(),
                    optional: dep.optional(),
                    found,
                    satisfies: found,
                    path: support.executable,
                    version,
                    note: (!found).then_some(support.detail),
                    copy_command: plan.copy_command,
                    path_guidance,
                }
            }
            RuntimeDepId::Claude => {
                let host_status =
                    probe_host_cli_with(IntegrationHost::Claude, &process::find_external_tool);
                let path = host_status.program;
                let version = path
                    .as_deref()
                    .and_then(|p| probe_version_line(p, &["--version"], "claude"))
                    .map(|v| v.chars().take(48).collect());
                let found = path.is_some();
                let path_guidance = path_guidance_for_resolved(
                    dep,
                    path.as_deref(),
                    process_path.as_deref(),
                    home.as_deref(),
                    host_os,
                );
                RuntimeDepStatus {
                    id: dep,
                    label: dep.label().into(),
                    group: dep.group(),
                    optional: dep.optional(),
                    found,
                    satisfies: found,
                    path,
                    version,
                    note: (!found).then(|| dep.purpose().to_string()),
                    copy_command: plan.copy_command,
                    path_guidance,
                }
            }
            RuntimeDepId::Codex => {
                let host_status =
                    probe_host_cli_with(IntegrationHost::Codex, &process::find_external_tool);
                let path = host_status.program;
                let version = path
                    .as_deref()
                    .and_then(|p| probe_version_line(p, &["--version"], "codex"))
                    .map(|v| v.chars().take(48).collect());
                let found = path.is_some();
                let path_guidance = path_guidance_for_resolved(
                    dep,
                    path.as_deref(),
                    process_path.as_deref(),
                    home.as_deref(),
                    host_os,
                );
                RuntimeDepStatus {
                    id: dep,
                    label: dep.label().into(),
                    group: dep.group(),
                    optional: dep.optional(),
                    found,
                    satisfies: found,
                    path,
                    version,
                    note: (!found).then(|| dep.purpose().to_string()),
                    copy_command: plan.copy_command,
                    path_guidance,
                }
            }
        }
    }

    /// Build a vetted, constant-defined dry-run install plan for `dep` on the current host OS.
    pub fn install_plan(dep: RuntimeDepId) -> RuntimeDepInstallPlan {
        Self::plan_for_os(dep, std::env::consts::OS, &|tool| {
            process::find_external_tool(tool).is_some()
        })
    }

    /// Deterministic install plan resolver parameterized by `os` and package-manager availability.
    pub fn plan_for_os(
        dep: RuntimeDepId,
        os: &str,
        has_tool: &dyn Fn(&str) -> bool,
    ) -> RuntimeDepInstallPlan {
        match (os, dep) {
            // ── macOS ───────────────────────────────────────────────────────
            ("macos", RuntimeDepId::Git) => homebrew_plan(dep, os, "git", has_tool, None),
            ("macos", RuntimeDepId::Gh) => homebrew_plan(dep, os, "gh", has_tool, None),
            ("macos", RuntimeDepId::Go) => homebrew_plan(
                dep,
                os,
                "go",
                has_tool,
                Some("Ensure ~/go/bin is on your shell PATH if you install Go CLIs like Manvi."),
            ),
            ("macos", RuntimeDepId::Cargo) => rustup_unix_plan(dep, os, has_tool),
            ("macos", RuntimeDepId::CCompiler) => {
                let has_xcode_select = has_tool("xcode-select");
                RuntimeDepInstallPlan {
                    dep,
                    label: dep.label().into(),
                    host_os: os.into(),
                    package_manager: "Xcode Command Line Tools".into(),
                    argv: vec!["xcode-select".into(), "--install".into()],
                    display_command: "xcode-select --install".into(),
                    copy_command: "xcode-select --install".into(),
                    requires_elevation: false,
                    can_execute: has_xcode_select,
                    unavailable_reason: (!has_xcode_select).then(|| {
                        "`xcode-select` was not found on PATH. Install Xcode Command Line Tools from Apple Developer."
                            .into()
                    }),
                    modifies_shell_rc: false,
                    path_guidance: None,
                }
            }
            ("macos", RuntimeDepId::Bwrap) => RuntimeDepInstallPlan {
                dep,
                label: dep.label().into(),
                host_os: os.into(),
                package_manager: "Not required on macOS".into(),
                argv: Vec::new(),
                display_command: String::new(),
                copy_command: String::new(),
                requires_elevation: false,
                can_execute: false,
                unavailable_reason: Some(
                    "macOS uses built-in Seatbelt (/usr/bin/sandbox-exec); bubblewrap is Linux-only."
                        .into(),
                ),
                modifies_shell_rc: false,
                path_guidance: None,
            },
            ("macos", RuntimeDepId::Claude) => {
                npm_global_plan(dep, os, "@anthropic-ai/claude-code", has_tool)
            }
            ("macos", RuntimeDepId::Codex) => npm_global_plan(dep, os, "@openai/codex", has_tool),

            // ── Windows ─────────────────────────────────────────────────────
            ("windows", RuntimeDepId::Git) => winget_plan(dep, os, "Git.Git", has_tool, None),
            ("windows", RuntimeDepId::Gh) => winget_plan(dep, os, "GitHub.cli", has_tool, None),
            ("windows", RuntimeDepId::Cargo) => winget_plan(
                dep,
                os,
                "Rustlang.Rustup",
                has_tool,
                Some("Ensure %USERPROFILE%\\.cargo\\bin is on your PATH after rustup finishes."),
            ),
            ("windows", RuntimeDepId::CCompiler) => {
                winget_plan(dep, os, "LLVM.LLVM", has_tool, None)
            }
            ("windows", RuntimeDepId::Go) => winget_plan(
                dep,
                os,
                "GoLang.Go",
                has_tool,
                Some("Ensure %USERPROFILE%\\go\\bin is on your PATH after Go installs."),
            ),
            ("windows", RuntimeDepId::Bwrap) => RuntimeDepInstallPlan {
                dep,
                label: dep.label().into(),
                host_os: os.into(),
                package_manager: "Linux-only".into(),
                argv: Vec::new(),
                display_command: String::new(),
                copy_command: String::new(),
                requires_elevation: false,
                can_execute: false,
                unavailable_reason: Some("bubblewrap is only required on Linux hosts.".into()),
                modifies_shell_rc: false,
                path_guidance: None,
            },
            ("windows", RuntimeDepId::Claude) => {
                npm_global_plan(dep, os, "@anthropic-ai/claude-code", has_tool)
            }
            ("windows", RuntimeDepId::Codex) => {
                npm_global_plan(dep, os, "@openai/codex", has_tool)
            }

            // ── Linux ───────────────────────────────────────────────────────
            ("linux", RuntimeDepId::Cargo) => rustup_unix_plan(dep, os, has_tool),
            ("linux", RuntimeDepId::Claude) => {
                npm_global_plan(dep, os, "@anthropic-ai/claude-code", has_tool)
            }
            ("linux", RuntimeDepId::Codex) => npm_global_plan(dep, os, "@openai/codex", has_tool),
            ("linux", RuntimeDepId::Git) => linux_distro_plan(
                dep,
                LinuxPackages {
                    apt: "git",
                    dnf: "git",
                    pacman: "git",
                    zypper: "git",
                    apk: "git",
                    brew: Some("git"),
                },
                has_tool,
                None,
            ),
            ("linux", RuntimeDepId::Gh) => linux_distro_plan(
                dep,
                LinuxPackages {
                    apt: "gh",
                    dnf: "gh",
                    pacman: "github-cli",
                    zypper: "gh",
                    apk: "github-cli",
                    brew: Some("gh"),
                },
                has_tool,
                None,
            ),
            ("linux", RuntimeDepId::CCompiler) => linux_distro_plan(
                dep,
                LinuxPackages {
                    apt: "build-essential",
                    dnf: "gcc",
                    pacman: "base-devel",
                    zypper: "gcc",
                    apk: "build-base",
                    brew: None,
                },
                has_tool,
                None,
            ),
            ("linux", RuntimeDepId::Go) => linux_distro_plan(
                dep,
                LinuxPackages {
                    apt: "golang-go",
                    dnf: "golang",
                    pacman: "go",
                    zypper: "go",
                    apk: "go",
                    brew: Some("go"),
                },
                has_tool,
                Some("Ensure ~/go/bin is on your shell PATH if you install Go CLIs like Manvi."),
            ),
            ("linux", RuntimeDepId::Bwrap) => linux_distro_plan(
                dep,
                LinuxPackages {
                    apt: "bubblewrap",
                    dnf: "bubblewrap",
                    pacman: "bubblewrap",
                    zypper: "bubblewrap",
                    apk: "bubblewrap",
                    brew: None,
                },
                has_tool,
                None,
            ),

            // ── Other OS ────────────────────────────────────────────────────
            (other_os, _) => RuntimeDepInstallPlan {
                dep,
                label: dep.label().into(),
                host_os: other_os.into(),
                package_manager: "Manual".into(),
                argv: Vec::new(),
                display_command: String::new(),
                copy_command: String::new(),
                requires_elevation: false,
                can_execute: false,
                unavailable_reason: Some(format!(
                    "Automated installation is not configured for host OS `{other_os}`."
                )),
                modifies_shell_rc: false,
                path_guidance: None,
            },
        }
    }

    /// Execute the vetted install plan for `dep` after explicit user confirmation.
    ///
    /// Refuses execution if `confirmed` is `false` without spawning any subprocess.
    pub fn run_install(
        dep: RuntimeDepId,
        confirmed: bool,
    ) -> Result<RuntimeDepInstallOutcome, String> {
        if !confirmed {
            return Err(
                "Installation requires explicit user confirmation after reviewing the dry-run command preview."
                    .into(),
            );
        }

        let plan = Self::install_plan(dep);
        if !plan.can_execute || plan.argv.is_empty() {
            return Err(plan.unavailable_reason.unwrap_or_else(|| {
                format!(
                    "No automated installer is available for {} on {}. Use the copyable command instead.",
                    dep.label(),
                    plan.host_os
                )
            }));
        }

        {
            let mut guard = runtime_install_guard()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(active) = *guard {
                return Err(format!(
                    "Another runtime installation ({}) is already in progress.",
                    active.label()
                ));
            }
            *guard = Some(dep);
        }
        let _reset = ActiveRuntimeInstallReset;
        clear_cancel();

        let program = &plan.argv[0];
        let resolved_program =
            process::find_external_tool(program).unwrap_or_else(|| program.clone());
        let mut cmd = Command::new(&resolved_program);
        cmd.args(&plan.argv[1..]);

        // Extend child PATH with GUI fallback dirs so brew / cargo / npm helpers resolve.
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        if let Some(child_path) =
            process::extended_child_path(std::env::var_os("PATH").as_deref(), home.as_deref())
        {
            cmd.env("PATH", child_path);
        }

        super::emit_progress_for(
            dep.as_str(),
            &format!("Running: {}", plan.display_command),
            Some(&plan.package_manager),
        );

        let mut observer = RuntimeInstallObserver {
            dep,
            package_manager: plan.package_manager.clone(),
            lines: [Vec::new(), Vec::new()],
        };
        let label = format!("install {}", dep.as_str());
        let result = process::run_observed(
            &mut cmd,
            &label,
            RUNTIME_INSTALL_DEADLINE,
            None,
            super::INSTALL_STDOUT_CAP,
            &mut observer,
        );
        for line in &observer.lines {
            if !line.is_empty() {
                super::emit_progress_for(
                    dep.as_str(),
                    &String::from_utf8_lossy(line),
                    Some(&plan.package_manager),
                );
            }
        }

        // Always invalidate caches and re-probe immediately after installation exits.
        tool_capability::invalidate_all();
        super::invalidate_ladder_cache();
        let fresh_status = Self::probe_one(dep);
        let path_guidance = fresh_status
            .path_guidance
            .clone()
            .or(plan.path_guidance.clone());

        let outcome = match result {
            Ok(run) if run.cancelled => RuntimeDepInstallOutcome {
                dep,
                ok: false,
                command: plan.display_command,
                package_manager: plan.package_manager,
                exit_code: None,
                stdout: String::from_utf8_lossy(&run.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&run.stderr).into_owned(),
                timed_out: false,
                cancelled: true,
                reason: Some("Installation cancelled.".into()),
                status: fresh_status,
                path_guidance,
            },
            Ok(BoundedRun {
                stdout,
                stderr,
                success,
                status_code,
                ..
            }) => {
                let stdout_s = String::from_utf8_lossy(&stdout).into_owned();
                let stderr_s = String::from_utf8_lossy(&stderr).into_owned();
                let ok = success && fresh_status.satisfies;
                let reason = if ok {
                    None
                } else if !success {
                    Some(format!(
                        "{} installer exited with status {status_code}",
                        dep.label()
                    ))
                } else {
                    Some(format!(
                        "Installer completed, but {} did not resolve on disk yet. Check PATH guidance or restart Waylode.",
                        dep.label()
                    ))
                };
                RuntimeDepInstallOutcome {
                    dep,
                    ok,
                    command: plan.display_command,
                    package_manager: plan.package_manager,
                    exit_code: Some(status_code),
                    stdout: stdout_s,
                    stderr: stderr_s,
                    timed_out: false,
                    cancelled: false,
                    reason,
                    status: fresh_status,
                    path_guidance,
                }
            }
            Err(_) if is_cancelled() => RuntimeDepInstallOutcome {
                dep,
                ok: false,
                command: plan.display_command,
                package_manager: plan.package_manager,
                exit_code: None,
                stdout: String::new(),
                stderr: format!("{label} cancelled before completion"),
                timed_out: false,
                cancelled: true,
                reason: Some("Installation cancelled.".into()),
                status: fresh_status,
                path_guidance,
            },
            Err(error) => {
                let msg = error.into_message();
                let timed_out = msg.to_ascii_lowercase().contains("timed out");
                RuntimeDepInstallOutcome {
                    dep,
                    ok: false,
                    command: plan.display_command,
                    package_manager: plan.package_manager,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: msg.clone(),
                    timed_out,
                    cancelled: false,
                    reason: Some(msg),
                    status: fresh_status,
                    path_guidance,
                }
            }
        };

        Ok(outcome)
    }
}

struct LinuxPackages {
    apt: &'static str,
    dnf: &'static str,
    pacman: &'static str,
    zypper: &'static str,
    apk: &'static str,
    brew: Option<&'static str>,
}

fn homebrew_plan(
    dep: RuntimeDepId,
    os: &str,
    formula: &str,
    has_tool: &dyn Fn(&str) -> bool,
    path_guidance: Option<&str>,
) -> RuntimeDepInstallPlan {
    let has_brew = has_tool("brew");
    let cmd = format!("brew install {formula}");
    RuntimeDepInstallPlan {
        dep,
        label: dep.label().into(),
        host_os: os.into(),
        package_manager: "Homebrew".into(),
        argv: vec!["brew".into(), "install".into(), formula.into()],
        display_command: cmd.clone(),
        copy_command: cmd,
        requires_elevation: false,
        can_execute: has_brew,
        unavailable_reason: (!has_brew).then(|| {
            "Homebrew (`brew`) was not found on PATH. Install Homebrew from https://brew.sh or copy the command to run manually."
                .into()
        }),
        modifies_shell_rc: false,
        path_guidance: path_guidance.map(String::from),
    }
}

fn winget_plan(
    dep: RuntimeDepId,
    os: &str,
    package_id: &str,
    has_tool: &dyn Fn(&str) -> bool,
    path_guidance: Option<&str>,
) -> RuntimeDepInstallPlan {
    let has_winget = has_tool("winget");
    let cmd = format!("winget install --id {package_id} -e --source winget");
    RuntimeDepInstallPlan {
        dep,
        label: dep.label().into(),
        host_os: os.into(),
        package_manager: "winget".into(),
        argv: vec![
            "winget".into(),
            "install".into(),
            "--id".into(),
            package_id.into(),
            "-e".into(),
            "--source".into(),
            "winget".into(),
        ],
        display_command: cmd.clone(),
        copy_command: cmd,
        requires_elevation: false,
        can_execute: has_winget,
        unavailable_reason: (!has_winget).then(|| {
            "Windows Package Manager (`winget`) was not found on PATH. Install App Installer from Microsoft Store or install manually."
                .into()
        }),
        modifies_shell_rc: false,
        path_guidance: path_guidance.map(String::from),
    }
}

/// Rustup installer that explicitly passes `--no-modify-path` so shell rc files are never touched.
const RUSTUP_NO_RC_SCRIPT: &str =
    "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path";

fn rustup_unix_plan(
    dep: RuntimeDepId,
    os: &str,
    has_tool: &dyn Fn(&str) -> bool,
) -> RuntimeDepInstallPlan {
    let has_curl = has_tool("curl");
    let has_sh = has_tool("sh");
    let can_execute = has_curl && has_sh;
    let unavailable_reason = if !has_curl {
        Some(
            "`curl` was not found on PATH. Install curl first or visit https://rustup.rs to install Rust."
                .into(),
        )
    } else if !has_sh {
        Some("POSIX `sh` was not found on PATH.".into())
    } else {
        None
    };
    RuntimeDepInstallPlan {
        dep,
        label: dep.label().into(),
        host_os: os.into(),
        package_manager: "rustup".into(),
        argv: vec!["sh".into(), "-c".into(), RUSTUP_NO_RC_SCRIPT.into()],
        display_command: RUSTUP_NO_RC_SCRIPT.into(),
        copy_command: RUSTUP_NO_RC_SCRIPT.into(),
        requires_elevation: false,
        can_execute,
        unavailable_reason,
        modifies_shell_rc: false,
        path_guidance: Some(
            "Rustup installs binaries into ~/.cargo/bin without editing shell rc files. Add ~/.cargo/bin to your shell PATH if needed."
                .into(),
        ),
    }
}

fn npm_global_plan(
    dep: RuntimeDepId,
    os: &str,
    package_name: &str,
    has_tool: &dyn Fn(&str) -> bool,
) -> RuntimeDepInstallPlan {
    let has_npm = has_tool("npm");
    let cmd = format!("npm install -g {package_name}");
    RuntimeDepInstallPlan {
        dep,
        label: dep.label().into(),
        host_os: os.into(),
        package_manager: "npm".into(),
        argv: vec![
            "npm".into(),
            "install".into(),
            "-g".into(),
            package_name.into(),
        ],
        display_command: cmd.clone(),
        copy_command: cmd,
        requires_elevation: false,
        can_execute: has_npm,
        unavailable_reason: (!has_npm).then(|| {
            "`npm` (Node.js) was not found on PATH. Install Node.js first or copy the command to run in your terminal."
                .into()
        }),
        modifies_shell_rc: false,
        path_guidance: None,
    }
}

fn linux_distro_plan(
    dep: RuntimeDepId,
    pkgs: LinuxPackages,
    has_tool: &dyn Fn(&str) -> bool,
    path_guidance: Option<&str>,
) -> RuntimeDepInstallPlan {
    let has_sudo = has_tool("sudo");
    if has_tool("apt-get") {
        let cmd = format!("sudo apt-get install -y {}", pkgs.apt);
        return RuntimeDepInstallPlan {
            dep,
            label: dep.label().into(),
            host_os: "linux".into(),
            package_manager: "apt-get".into(),
            argv: vec![
                "sudo".into(),
                "apt-get".into(),
                "install".into(),
                "-y".into(),
                pkgs.apt.into(),
            ],
            display_command: cmd.clone(),
            copy_command: cmd,
            requires_elevation: true,
            can_execute: has_sudo,
            unavailable_reason: (!has_sudo).then(|| {
                "`sudo` was not found on PATH. Copy the command and run it as root.".into()
            }),
            modifies_shell_rc: false,
            path_guidance: path_guidance.map(String::from),
        };
    }
    if has_tool("dnf") {
        let cmd = format!("sudo dnf install -y {}", pkgs.dnf);
        return RuntimeDepInstallPlan {
            dep,
            label: dep.label().into(),
            host_os: "linux".into(),
            package_manager: "dnf".into(),
            argv: vec![
                "sudo".into(),
                "dnf".into(),
                "install".into(),
                "-y".into(),
                pkgs.dnf.into(),
            ],
            display_command: cmd.clone(),
            copy_command: cmd,
            requires_elevation: true,
            can_execute: has_sudo,
            unavailable_reason: (!has_sudo).then(|| {
                "`sudo` was not found on PATH. Copy the command and run it as root.".into()
            }),
            modifies_shell_rc: false,
            path_guidance: path_guidance.map(String::from),
        };
    }
    if has_tool("pacman") {
        let cmd = format!("sudo pacman -S --noconfirm {}", pkgs.pacman);
        return RuntimeDepInstallPlan {
            dep,
            label: dep.label().into(),
            host_os: "linux".into(),
            package_manager: "pacman".into(),
            argv: vec![
                "sudo".into(),
                "pacman".into(),
                "-S".into(),
                "--noconfirm".into(),
                pkgs.pacman.into(),
            ],
            display_command: cmd.clone(),
            copy_command: cmd,
            requires_elevation: true,
            can_execute: has_sudo,
            unavailable_reason: (!has_sudo).then(|| {
                "`sudo` was not found on PATH. Copy the command and run it as root.".into()
            }),
            modifies_shell_rc: false,
            path_guidance: path_guidance.map(String::from),
        };
    }
    if has_tool("zypper") {
        let cmd = format!("sudo zypper install -y {}", pkgs.zypper);
        return RuntimeDepInstallPlan {
            dep,
            label: dep.label().into(),
            host_os: "linux".into(),
            package_manager: "zypper".into(),
            argv: vec![
                "sudo".into(),
                "zypper".into(),
                "install".into(),
                "-y".into(),
                pkgs.zypper.into(),
            ],
            display_command: cmd.clone(),
            copy_command: cmd,
            requires_elevation: true,
            can_execute: has_sudo,
            unavailable_reason: (!has_sudo).then(|| {
                "`sudo` was not found on PATH. Copy the command and run it as root.".into()
            }),
            modifies_shell_rc: false,
            path_guidance: path_guidance.map(String::from),
        };
    }
    if has_tool("apk") {
        let cmd = format!("sudo apk add {}", pkgs.apk);
        return RuntimeDepInstallPlan {
            dep,
            label: dep.label().into(),
            host_os: "linux".into(),
            package_manager: "apk".into(),
            argv: vec!["sudo".into(), "apk".into(), "add".into(), pkgs.apk.into()],
            display_command: cmd.clone(),
            copy_command: cmd,
            requires_elevation: true,
            can_execute: has_sudo,
            unavailable_reason: (!has_sudo).then(|| {
                "`sudo` was not found on PATH. Copy the command and run it as root.".into()
            }),
            modifies_shell_rc: false,
            path_guidance: path_guidance.map(String::from),
        };
    }
    if let Some(formula) = pkgs.brew {
        if has_tool("brew") {
            return homebrew_plan(dep, "linux", formula, has_tool, path_guidance);
        }
    }

    // No supported Linux package manager detected: provide a valid copyable fallback command.
    let fallback_copy = format!("sudo apt-get install -y {}", pkgs.apt);
    RuntimeDepInstallPlan {
        dep,
        label: dep.label().into(),
        host_os: "linux".into(),
        package_manager: "Manual (Linux)".into(),
        argv: Vec::new(),
        display_command: fallback_copy.clone(),
        copy_command: fallback_copy,
        requires_elevation: true,
        can_execute: false,
        unavailable_reason: Some(
            "No supported Linux package manager (apt-get, dnf, pacman, zypper, apk) was detected. Install this tool using your distro's package manager."
                .into(),
        ),
        modifies_shell_rc: false,
        path_guidance: path_guidance.map(String::from),
    }
}

fn probe_version_line(program: &str, args: &[&str], label: &str) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    let run = process::run_bounded_capped(cmd, label, PROBE_TIMEOUT, None, PROBE_OUTPUT_CAP)
        .ok()
        .and_then(|r| r.require_complete(label).ok())
        .filter(|r| r.success)?;
    let stdout = String::from_utf8_lossy(&run.stdout);
    let first = stdout
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from);
    if first.is_some() {
        return first;
    }
    let stderr = String::from_utf8_lossy(&run.stderr);
    stderr
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().to_string())
}

fn format_git_version(line: &str) -> String {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("git version ") {
        return rest.split_whitespace().next().unwrap_or(rest).to_string();
    }
    trimmed.to_string()
}

fn format_gh_version(line: &str) -> String {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("gh version ") {
        return rest.split_whitespace().next().unwrap_or(rest).to_string();
    }
    trimmed.to_string()
}

fn format_cargo_version(line: &str) -> String {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("cargo ") {
        return rest.split_whitespace().next().unwrap_or(rest).to_string();
    }
    trimmed.to_string()
}

fn format_go_version(line: &str) -> String {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("go version ") {
        return rest.split_whitespace().next().unwrap_or(rest).to_string();
    }
    trimmed.to_string()
}

fn format_cc_version(line: &str) -> String {
    let trimmed = line.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("clang") {
        if let Some(idx) = lower.find("version ") {
            let ver = trimmed[idx + 8..].split_whitespace().next().unwrap_or("");
            if !ver.is_empty() {
                return format!("clang {ver}");
            }
        }
        return "clang".into();
    }
    if lower.contains("gcc") {
        if let Some(token) = trimmed
            .split_whitespace()
            .find(|t| t.chars().next().is_some_and(|c| c.is_ascii_digit()))
        {
            return format!("gcc {token}");
        }
        return "gcc".into();
    }
    trimmed.chars().take(40).collect()
}

fn format_simple_version(line: &str, prefix: &str) -> String {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix(prefix) {
        return rest.split_whitespace().next().unwrap_or(rest).to_string();
    }
    trimmed.to_string()
}

/// Returns clear PATH guidance when `resolved_path` is located inside a user
/// toolchain bin directory (such as `~/.cargo/bin` or `~/go/bin`) that is
/// missing from the inherited process `PATH`.
pub(crate) fn path_guidance_for_resolved(
    dep: RuntimeDepId,
    resolved_path: Option<&str>,
    process_path: Option<&OsStr>,
    home: Option<&OsStr>,
    host_os: &str,
) -> Option<String> {
    let resolved = resolved_path?;
    let bin_dir = Path::new(resolved).parent()?;
    if dir_is_on_path(bin_dir, process_path) {
        return None;
    }

    let home_dir = home.map(PathBuf::from);
    let display_dir = match home_dir.as_deref() {
        Some(h) if bin_dir == h.join(".cargo").join("bin") => {
            if host_os == "windows" {
                "%USERPROFILE%\\.cargo\\bin".to_string()
            } else {
                "~/.cargo/bin".to_string()
            }
        }
        Some(h) if bin_dir == h.join("go").join("bin") => {
            if host_os == "windows" {
                "%USERPROFILE%\\go\\bin".to_string()
            } else {
                "~/go/bin".to_string()
            }
        }
        _ => bin_dir.display().to_string(),
    };

    Some(format!(
        "{} was found at {resolved}, but {display_dir} is not in your process PATH. Add {display_dir} to your shell PATH manually (Waylode does not edit shell rc files).",
        dep.label()
    ))
}

fn dir_is_on_path(dir: &Path, process_path: Option<&OsStr>) -> bool {
    let Some(path_var) = process_path else {
        return false;
    };
    std::env::split_paths(path_var).any(|entry| entry == dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn catalog_includes_bwrap_only_on_linux() {
        let mac = RuntimeDepId::catalog_for_os("macos");
        assert_eq!(mac.len(), 7);
        assert!(!mac.contains(&RuntimeDepId::Bwrap));

        let win = RuntimeDepId::catalog_for_os("windows");
        assert_eq!(win.len(), 7);
        assert!(!win.contains(&RuntimeDepId::Bwrap));

        let linux = RuntimeDepId::catalog_for_os("linux");
        assert_eq!(linux.len(), 8);
        assert!(linux.contains(&RuntimeDepId::Bwrap));
    }

    #[test]
    fn macos_plans_use_homebrew_rustup_xcode_and_npm() {
        let all_present = |_: &str| true;

        let git = RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Git, "macos", &all_present);
        assert!(git.can_execute);
        assert_eq!(git.package_manager, "Homebrew");
        assert_eq!(git.argv, vec!["brew", "install", "git"]);
        assert!(!git.modifies_shell_rc);

        let go = RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Go, "macos", &all_present);
        assert!(go.can_execute);
        assert_eq!(go.display_command, "brew install go");
        assert!(!go.requires_elevation);

        let cargo =
            RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Cargo, "macos", &all_present);
        assert!(cargo.can_execute);
        assert_eq!(cargo.package_manager, "rustup");
        assert!(cargo.display_command.contains("--no-modify-path"));
        assert!(!cargo.modifies_shell_rc);

        let cc =
            RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::CCompiler, "macos", &all_present);
        assert_eq!(cc.argv, vec!["xcode-select", "--install"]);

        let claude =
            RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Claude, "macos", &all_present);
        assert_eq!(
            claude.argv,
            vec!["npm", "install", "-g", "@anthropic-ai/claude-code"]
        );

        let codex =
            RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Codex, "macos", &all_present);
        assert_eq!(codex.argv, vec!["npm", "install", "-g", "@openai/codex"]);
    }

    #[test]
    fn windows_plans_use_winget_and_detect_missing_winget() {
        let has_winget = |t: &str| t == "winget";
        let go = RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Go, "windows", &has_winget);
        assert!(go.can_execute);
        assert_eq!(go.package_manager, "winget");
        assert_eq!(
            go.display_command,
            "winget install --id GoLang.Go -e --source winget"
        );

        let no_tools = |_: &str| false;
        let missing =
            RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Git, "windows", &no_tools);
        assert!(!missing.can_execute);
        assert!(missing
            .unavailable_reason
            .as_deref()
            .unwrap()
            .contains("winget"));
        assert!(!missing.copy_command.is_empty());
    }

    #[test]
    fn linux_plans_provide_valid_go_and_bwrap_commands_across_distros() {
        let apt = |t: &str| matches!(t, "apt-get" | "sudo");
        let go_apt = RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Go, "linux", &apt);
        assert!(go_apt.can_execute);
        assert_eq!(go_apt.package_manager, "apt-get");
        assert_eq!(go_apt.copy_command, "sudo apt-get install -y golang-go");
        assert!(go_apt.requires_elevation);

        let bwrap_apt = RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Bwrap, "linux", &apt);
        assert!(bwrap_apt.can_execute);
        assert_eq!(
            bwrap_apt.argv,
            vec!["sudo", "apt-get", "install", "-y", "bubblewrap"]
        );

        let dnf = |t: &str| matches!(t, "dnf" | "sudo");
        let go_dnf = RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Go, "linux", &dnf);
        assert_eq!(go_dnf.package_manager, "dnf");
        assert_eq!(go_dnf.copy_command, "sudo dnf install -y golang");

        let pacman = |t: &str| matches!(t, "pacman" | "sudo");
        let gh_pacman = RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Gh, "linux", &pacman);
        assert_eq!(
            gh_pacman.copy_command,
            "sudo pacman -S --noconfirm github-cli"
        );

        let none = |_: &str| false;
        let go_fallback = RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Go, "linux", &none);
        assert!(!go_fallback.can_execute);
        assert!(go_fallback.unavailable_reason.is_some());
        assert!(!go_fallback.copy_command.is_empty());
    }

    #[test]
    fn missing_brew_on_macos_keeps_copy_command_and_disables_execution() {
        let none = |_: &str| false;
        let plan = RuntimeDependencyCatalog::plan_for_os(RuntimeDepId::Go, "macos", &none);
        assert!(!plan.can_execute);
        assert!(plan
            .unavailable_reason
            .as_deref()
            .unwrap()
            .contains("Homebrew"));
        assert_eq!(plan.copy_command, "brew install go");
    }

    #[test]
    fn run_install_refuses_without_explicit_confirmation() {
        let err = RuntimeDependencyCatalog::run_install(RuntimeDepId::Go, false)
            .expect_err("unconfirmed install must fail closed");
        assert!(err.contains("explicit user confirmation"));
    }

    #[test]
    fn path_guidance_triggers_when_cargo_or_go_bin_missing_from_process_path() {
        let home = OsString::from("/Users/alice");
        let path_without_cargo =
            std::env::join_paths([Path::new("/usr/bin"), Path::new("/bin")]).unwrap();

        let cargo_note = path_guidance_for_resolved(
            RuntimeDepId::Cargo,
            Some("/Users/alice/.cargo/bin/cargo"),
            Some(&path_without_cargo),
            Some(&home),
            "macos",
        );
        let msg = cargo_note.expect("expected PATH guidance for ~/.cargo/bin");
        assert!(msg.contains("~/.cargo/bin"));
        assert!(msg.contains("does not edit shell rc files"));

        let go_note = path_guidance_for_resolved(
            RuntimeDepId::Go,
            Some("/Users/alice/go/bin/go"),
            Some(&path_without_cargo),
            Some(&home),
            "linux",
        );
        assert!(go_note
            .expect("expected PATH guidance for ~/go/bin")
            .contains("~/go/bin"));

        let path_with_cargo =
            std::env::join_paths([Path::new("/Users/alice/.cargo/bin"), Path::new("/usr/bin")])
                .unwrap();
        let none = path_guidance_for_resolved(
            RuntimeDepId::Cargo,
            Some("/Users/alice/.cargo/bin/cargo"),
            Some(&path_with_cargo),
            Some(&home),
            "macos",
        );
        assert!(none.is_none());
    }

    #[test]
    fn version_formatters_extract_concise_versions() {
        assert_eq!(
            format_git_version("git version 2.47.1 (Apple Git-154)"),
            "2.47.1"
        );
        assert_eq!(
            format_gh_version("gh version 2.63.0 (2024-11-26)"),
            "2.63.0"
        );
        assert_eq!(
            format_cargo_version("cargo 1.85.0 (d73d2caf9 2024-12-31)"),
            "1.85.0"
        );
        assert_eq!(
            format_go_version("go version go1.24.2 darwin/arm64"),
            "go1.24.2"
        );
        assert_eq!(
            format_cc_version("Apple clang version 16.0.0 (clang-1600.0.26.4)"),
            "clang 16.0.0"
        );
    }
}
